//! YAML code-table reader/writer (zero-dependency subset).
//!
//! The maintained code table is a YAML document mapping each Wubi code to its
//! candidate list, in priority order:
//!
//! ```yaml
//! # comment
//! a: 工
//! aa: 式
//! aawt: [工作, 工伤, 芸芸众生]
//! wq:
//!   - 你
//!   - 您
//! ```
//!
//! Supported forms:
//! - mapping `code: word1 word2 ...` (whitespace-separated words);
//! - mapping `code: [word1, word2, ...]` (inline sequence);
//! - mapping `code:` followed by block sequence lines `- word`;
//! - single-quoted and double-quoted scalars;
//! - `#` comments, blank lines, optional `---` / `...` markers and a leading BOM.
//!
//! Candidate priority is the order of appearance in the document (later
//! entries get larger internal weights, so earlier lines win).

use crate::format::{Entry, LexError, Lexicon, BUCKET_COUNT};
use std::collections::BTreeMap;
use std::path::Path;

fn line_err(line: usize, reason: impl Into<String>) -> LexError {
    LexError::Line {
        line,
        reason: reason.into(),
    }
}

impl Lexicon {
    /// Read a YAML code table from disk.
    pub fn open_yaml(path: impl AsRef<Path>) -> Result<Self, LexError> {
        let text = std::fs::read_to_string(path.as_ref())?;
        Self::from_yaml(&text)
    }

    /// Parse a YAML code table (see module docs).
    pub fn from_yaml(text: &str) -> Result<Self, LexError> {
        let mut raw: Vec<u8> = Vec::new();
        let mut bucket_entries: Vec<Vec<Entry>> = vec![Vec::new(); BUCKET_COUNT];
        // Every valid code has 1-4 letters a-y: 25 + 625 + 15,625 + 390,625
        // possibilities. A fixed bitset avoids per-code strings and hashing.
        let mut seen_codes = vec![0u64; (SEEN_CODE_COUNT + 63) / 64];
        let mut weight_counter: u32 = 0;
        let mut pending: Option<Pending> = None;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);

        for (index, raw_line) in text.lines().enumerate() {
            let line_no = index + 1;
            let trimmed = strip_comment(raw_line).trim();
            if trimmed.is_empty() || trimmed == "---" || trimmed == "..." {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix('-') {
                if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                    let Some(state) = pending.as_mut() else {
                        return Err(line_err(
                            line_no,
                            "sequence item '-' without a preceding 'code:' key",
                        ));
                    };
                    let item = rest.trim();
                    if item.is_empty() {
                        return Err(line_err(line_no, "empty sequence item"));
                    }
                    let word = parse_single_scalar(item, line_no)?;
                    push_word(
                        &mut raw,
                        &mut bucket_entries,
                        &state.code,
                        state.code_len,
                        &word,
                        weight_counter,
                    );
                    weight_counter += 1;
                    state.count += 1;
                    continue;
                }
            }
            // Close pending block sequence, requiring at least one item.
            if let Some(state) = pending.take() {
                if state.count == 0 {
                    return Err(line_err(
                        line_no.saturating_sub(1),
                        format!(
                            "code '{}' has no candidates",
                            code_text(&state.code, state.code_len)
                        ),
                    ));
                }
            }
            let colon = find_colon(trimmed)
                .ok_or_else(|| line_err(line_no, "expected 'code: word ...'"))?;
            let key = trimmed[..colon].trim();
            let value = trimmed[colon + 1..].trim();
            let (code, code_len) = validate_code(key, line_no)?;
            if !mark_code(&mut seen_codes, &code[..code_len as usize]) {
                return Err(line_err(line_no, format!("duplicate code '{key}'")));
            }
            if value.is_empty() {
                pending = Some(Pending {
                    code,
                    code_len,
                    count: 0,
                });
                continue;
            }
            let words = parse_value_words(value, line_no)?;
            if words.is_empty() {
                return Err(line_err(line_no, "empty candidate list"));
            }
            for word in words {
                push_word(
                    &mut raw,
                    &mut bucket_entries,
                    &code,
                    code_len,
                    &word,
                    weight_counter,
                );
                weight_counter += 1;
            }
        }
        if let Some(state) = pending {
            if state.count == 0 {
                return Err(line_err(
                    text.lines().count().max(1),
                    format!(
                        "code '{}' has no candidates",
                        code_text(&state.code, state.code_len)
                    ),
                ));
            }
        }

        let mut entries: Vec<Entry> = Vec::new();
        let mut buckets: [std::ops::Range<usize>; BUCKET_COUNT] = std::array::from_fn(|_| 0..0);
        for (bucket, list) in bucket_entries.into_iter().enumerate() {
            let first = entries.len();
            entries.extend(list);
            buckets[bucket] = first..entries.len();
        }
        let code_order = crate::format::build_code_order(&entries);
        Ok(Lexicon {
            raw,
            entries,
            buckets,
            code_order,
            checksum: 0,
            format_version: 0,
        })
    }

    /// Serialize the table as a YAML mapping `code: [word, ...]` with codes
    /// sorted and words ordered by weight.
    pub fn to_yaml(&self) -> String {
        let mut grouped: BTreeMap<String, Vec<(u32, String)>> = BTreeMap::new();
        for bucket in 0..BUCKET_COUNT {
            for entry in self.bucket(bucket) {
                grouped
                    .entry(self.code(entry))
                    .or_default()
                    .push((entry.weight, self.word(entry)));
            }
        }
        let mut out = String::with_capacity(self.entries.len() * 6);
        out.push_str("# Wubi code table (YAML)\n");
        out.push_str(
            "# format: `code: word1 word2 ...` or `code: [word1, word2]` or a block list\n",
        );
        out.push_str(
            "# candidate order = priority (first = default); code letters a-y, length 1-4\n",
        );
        for (code, mut words) in grouped {
            words.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            out.push_str(&code);
            out.push_str(": [");
            for (i, (_, word)) in words.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&quote_if_needed(word));
            }
            out.push_str("]\n");
        }
        out
    }
}

struct Pending {
    code: [u8; 4],
    code_len: u8,
    count: usize,
}

fn push_word(
    raw: &mut Vec<u8>,
    bucket_entries: &mut [Vec<Entry>],
    code: &[u8; 4],
    code_len: u8,
    word: &str,
    weight: u32,
) {
    let word_len = word.encode_utf16().count();
    let word_off = raw.len() as u32;
    raw.reserve(word_len * 2);
    for unit in word.encode_utf16() {
        raw.extend_from_slice(&unit.to_le_bytes());
    }
    let bucket = (code[0] - b'a') as usize;
    bucket_entries[bucket].push(Entry {
        word_off,
        code: *code,
        code_len,
        weight,
        word_len: word_len as u16,
    });
}

const SEEN_CODE_COUNT: usize = 25 + 625 + 15_625 + 390_625;

fn mark_code(seen: &mut [u64], code: &[u8]) -> bool {
    let mut index = match code.len() {
        1 => 0,
        2 => 25,
        3 => 25 + 625,
        4 => 25 + 625 + 15_625,
        _ => return false,
    };
    let mut factor = 1usize;
    for &byte in code {
        if !(b'a'..=b'y').contains(&byte) {
            return false;
        }
        index += (byte - b'a') as usize * factor;
        factor *= 25;
    }
    let word = &mut seen[index / 64];
    let mask = 1u64 << (index % 64);
    let fresh = *word & mask == 0;
    *word |= mask;
    fresh
}

fn code_text(code: &[u8; 4], len: u8) -> &str {
    std::str::from_utf8(&code[..len as usize]).expect("validated code is ASCII")
}

fn validate_code(key: &str, line_no: usize) -> Result<([u8; 4], u8), LexError> {
    let key = key.trim();
    if key.starts_with('"') || key.starts_with('\'') {
        return Err(line_err(
            line_no,
            "code keys must be plain, unquoted scalars",
        ));
    }
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > 4 {
        return Err(line_err(
            line_no,
            format!("code '{key}' must have 1 to 4 letters"),
        ));
    }
    if !bytes.iter().all(|b| (b'a'..=b'y').contains(b)) {
        return Err(line_err(
            line_no,
            format!("code '{key}' must use lowercase letters a-y"),
        ));
    }
    let mut code = [0u8; 4];
    code[..bytes.len()].copy_from_slice(bytes);
    Ok((code, bytes.len() as u8))
}

/// Remove a trailing `#` comment that is outside quotes. A `#` only starts a
/// comment at the start of the line or after whitespace (YAML rule).
fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let (mut single, mut double) = (false, false);
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !double => {
                if single && i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                single = !single;
            }
            b'"' if !single => {
                if double {
                    let mut backslashes = 0usize;
                    let mut j = i;
                    while j > 0 && bytes[j - 1] == b'\\' {
                        backslashes += 1;
                        j -= 1;
                    }
                    if backslashes % 2 == 0 {
                        double = false;
                    }
                } else {
                    double = true;
                }
            }
            b'#' if !single && !double && (i == 0 || bytes[i - 1].is_ascii_whitespace()) => {
                return &line[..i];
            }
            _ => {}
        }
        i += 1;
    }
    line
}

fn find_colon(trimmed: &str) -> Option<usize> {
    let bytes = trimmed.as_bytes();
    let (mut single, mut double) = (false, false);
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !double => single = !single,
            b'"' if !single => double = !double,
            b':' if !single && !double => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// Parse the value part after `code:` into one or more words.
fn parse_value_words(value: &str, line_no: usize) -> Result<Vec<String>, LexError> {
    let value = value.trim();
    if let Some(inner) = value.strip_prefix('[') {
        let Some(inner) = inner.strip_suffix(']') else {
            return Err(line_err(line_no, "unterminated inline list (missing ']')"));
        };
        let inner = inner.trim();
        if inner.is_empty() {
            return Ok(Vec::new());
        }
        let mut words = Vec::new();
        for item in split_top_level(inner, ',') {
            let item = item.trim();
            if item.is_empty() {
                return Err(line_err(line_no, "empty item in inline list"));
            }
            words.push(parse_single_scalar(item, line_no)?);
        }
        return Ok(words);
    }
    if value.starts_with('{') {
        return Err(line_err(line_no, "flow mappings are not supported"));
    }
    // Whitespace-separated scalars, with quotes able to hold spaces.
    let mut words = Vec::new();
    for token in tokenize_scalars(value) {
        words.push(parse_single_scalar(token, line_no)?);
    }
    Ok(words)
}

fn split_top_level(s: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let (mut single, mut double) = (false, false);
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '\'' if !double => {
                if single {
                    if let Some(&(_, '\'')) = chars.peek() {
                        chars.next();
                        continue;
                    }
                }
                single = !single;
            }
            '"' if !single => {
                if double {
                    let prev = s[..i].chars().rev().take_while(|&ch| ch == '\\').count();
                    if prev % 2 == 0 {
                        double = false;
                    }
                } else {
                    double = true;
                }
            }
            c if c == sep && !single && !double => {
                parts.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

fn tokenize_scalars(value: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start: Option<usize> = None;
    let mut chars = value.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if start.is_none() {
            if c.is_whitespace() {
                continue;
            }
            start = Some(i);
        }
        match c {
            '\'' => {
                // copy a single-quoted scalar through its closing quote
                while let Some((_, ch)) = chars.next() {
                    if ch == '\'' {
                        if let Some(&(_, '\'')) = chars.peek() {
                            chars.next();
                        } else {
                            break;
                        }
                    }
                }
            }
            '"' => {
                while let Some((_, ch)) = chars.next() {
                    if ch == '\\' {
                        chars.next();
                    } else if ch == '"' {
                        break;
                    }
                }
            }
            _ => {}
        }
        if let Some(st) = start {
            // close token when next char is whitespace
            if let Some(&(next_i, next_c)) = chars.peek() {
                if next_c.is_whitespace() {
                    tokens.push(&value[st..next_i]);
                    start = None;
                }
            } else {
                tokens.push(&value[st..]);
                start = None;
            }
        }
    }
    tokens
}

fn parse_single_scalar(s: &str, line_no: usize) -> Result<String, LexError> {
    let s = s.trim();
    if s.is_empty() {
        return Err(line_err(line_no, "empty scalar"));
    }
    if let Some(rest) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => {
                    if !chars.as_str().trim().is_empty() {
                        return Err(line_err(line_no, "unexpected text after closing quote"));
                    }
                    return Ok(out);
                }
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        return Err(line_err(
                            line_no,
                            format!("unsupported escape '\\{other}' in quoted word"),
                        ))
                    }
                    None => return Err(line_err(line_no, "dangling escape in quoted word")),
                },
                other => out.push(other),
            }
        }
        return Err(line_err(line_no, "unterminated double-quoted word"));
    }
    if let Some(rest) = s.strip_prefix('\'') {
        let mut out = String::new();
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    out.push('\'');
                } else {
                    let rest: String = chars.collect();
                    if !rest.trim().is_empty() {
                        return Err(line_err(line_no, "unexpected text after closing quote"));
                    }
                    return Ok(out);
                }
            } else {
                out.push(c);
            }
        }
        return Err(line_err(line_no, "unterminated single-quoted word"));
    }
    if s.starts_with('[') || s.starts_with(']') || s.starts_with('{') || s.starts_with('}') {
        return Err(line_err(line_no, "unexpected flow indicator in scalar"));
    }
    Ok(s.to_string())
}

pub(crate) fn quote_if_needed(word: &str) -> String {
    let needs_quote = word.is_empty()
        || word.starts_with('-')
        || word.starts_with('?')
        || word.starts_with('#')
        || word.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '#' | ':'
                        | ','
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | '"'
                        | '\''
                        | '&'
                        | '*'
                        | '!'
                        | '|'
                        | '>'
                        | '%'
                        | '@'
                        | '`'
                )
        });
    if !needs_quote {
        return word.to_string();
    }
    let mut out = String::with_capacity(word.len() + 2);
    out.push('"');
    for c in word.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_supported_yaml_forms() {
        let yaml = "\u{feff}# comment\n\
            a: 工 # trailing comment\n\
            aa: 式\n\
            aawt: [工作, 工伤, 芸芸众生]\n\
            wq:\n\
              - 你\n\
              - 您\n\
            w: 人\n";
        let lex = Lexicon::from_yaml(yaml).expect("yaml parses");
        assert_eq!(lex.entry_count(), 1 + 1 + 3 + 2 + 1);
        let a = lex.lookup_exact("a");
        assert_eq!(a[0].word, "工");
        let aawt: Vec<String> = lex
            .lookup_exact("aawt")
            .into_iter()
            .map(|c| c.word)
            .collect();
        // Inline list order is preserved (weights 2, 3, 4).
        assert_eq!(aawt, vec!["工作", "工伤", "芸芸众生"]);
        let wq: Vec<String> = lex.lookup_exact("wq").into_iter().map(|c| c.word).collect();
        assert_eq!(wq, vec!["你", "您"]);
        // weight follows document order
        assert_eq!(lex.lookup_exact("w")[0].weight, 7);
    }

    #[test]
    fn quoted_words_and_escapes() {
        let yaml = "ab: [\"工 作\", 'it''s']\ncd:\n  - \"a\\\"b\"\n";
        let lex = Lexicon::from_yaml(yaml).expect("quoted yaml parses");
        let ab: Vec<String> = lex.lookup_exact("ab").into_iter().map(|c| c.word).collect();
        assert_eq!(ab, vec!["工 作", "it's"]);
        let cd: Vec<String> = lex.lookup_exact("cd").into_iter().map(|c| c.word).collect();
        assert_eq!(cd, vec!["a\"b"]);
    }

    #[test]
    fn rejects_bad_tables() {
        assert!(Lexicon::from_yaml("a: 工\na: 式\n").is_err()); // duplicate code
        assert!(Lexicon::from_yaml("z: 工\n").is_err()); // z not allowed
        assert!(Lexicon::from_yaml("A: 工\n").is_err()); // uppercase
        assert!(Lexicon::from_yaml("aaaaa: 工\n").is_err()); // too long
        assert!(Lexicon::from_yaml("abc\n").is_err()); // missing colon
        assert!(Lexicon::from_yaml("ab: []\n").is_err()); // empty list
        assert!(Lexicon::from_yaml("ab:\ncd: 工\n").is_err()); // key without words
        assert!(Lexicon::from_yaml("- 工\n").is_err()); // item without key
    }

    #[test]
    fn to_yaml_roundtrip() {
        let yaml = "a: 工\naa: 式\naawt: [工作, 工伤]\n";
        let lex = Lexicon::from_yaml(yaml).unwrap();
        let exported = lex.to_yaml();
        assert!(exported.contains("aawt: [工作, 工伤]"));
        let back = Lexicon::from_yaml(&exported).unwrap();
        assert_eq!(back.entry_count(), lex.entry_count());
        assert_eq!(
            back.lookup("aawt")
                .iter()
                .map(|c| c.word.clone())
                .collect::<Vec<_>>(),
            lex.lookup("aawt")
                .iter()
                .map(|c| c.word.clone())
                .collect::<Vec<_>>()
        );
    }
}
