//! Chinese (full-width) punctuation used in Chinese input mode.
//!
//! The table is the replica's choice, modelled on the common Microsoft IME
//! mapping; exact parity with Microsoft Wubi is not established. Characters
//! without an entry (`@ # % & * + = - / |`) stay ASCII.

/// Full-width replacement for an unpaired punctuation character.
fn fixed(ch: char) -> Option<&'static str> {
    Some(match ch {
        ',' => "，",
        '.' => "。",
        ';' => "；",
        ':' => "：",
        '?' => "？",
        '!' => "！",
        '\\' => "、",
        '(' => "（",
        ')' => "）",
        '[' => "【",
        ']' => "】",
        '{' => "｛",
        '}' => "｝",
        '<' => "《",
        '>' => "》",
        '^' => "……",
        '_' => "——",
        '$' => "￥",
        '~' => "～",
        '`' => "·",
        _ => return None,
    })
}

/// Full-width (全角) form of a printable ASCII character: space becomes the
/// ideographic space U+3000, `!`..`~` map to U+FF01..U+FF5E. Anything else
/// is returned unchanged.
pub fn full_shape(ch: char) -> char {
    match ch {
        ' ' => '\u{3000}',
        '!'..='~' => char::from_u32(ch as u32 - 0x21 + 0xFF01).unwrap_or(ch),
        _ => ch,
    }
}

/// True when `ch` has a full-width replacement.
pub fn has_full_width(ch: char) -> bool {
    fixed(ch).is_some() || ch == '\'' || ch == '"'
}

/// Converts ASCII punctuation, alternating opening and closing quotes.
#[derive(Clone, Debug, Default)]
pub struct Punctuator {
    single_open: bool,
    double_open: bool,
}

impl Punctuator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Full-width text for `ch`, or `ch` itself when it has no replacement.
    pub fn convert(&mut self, ch: char) -> String {
        match ch {
            '\'' => {
                self.single_open = !self.single_open;
                if self.single_open { "‘" } else { "’" }.to_string()
            }
            '"' => {
                self.double_open = !self.double_open;
                if self.double_open { "“" } else { "”" }.to_string()
            }
            _ => fixed(ch)
                .map(str::to_string)
                .unwrap_or_else(|| ch.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_marks_become_full_width() {
        let mut p = Punctuator::new();
        let out: String = ",.;:?!\\".chars().map(|c| p.convert(c)).collect();
        assert_eq!(out, "，。；：？！、");
        assert_eq!(p.convert('^'), "……");
        assert_eq!(p.convert('<'), "《");
    }

    #[test]
    fn quotes_alternate_open_and_close() {
        let mut p = Punctuator::new();
        assert_eq!(p.convert('"'), "“");
        assert_eq!(p.convert('\''), "‘");
        assert_eq!(p.convert('\''), "’");
        assert_eq!(p.convert('"'), "”");
        assert_eq!(p.convert('"'), "“");
    }

    #[test]
    fn full_shape_maps_ascii_to_full_width_forms() {
        let out: String = "Ab1 @~".chars().map(full_shape).collect();
        assert_eq!(out, "Ａｂ１\u{3000}＠～");
        assert_eq!(full_shape('工'), '工');
        assert_eq!(full_shape('\n'), '\n');
    }

    #[test]
    fn unmapped_characters_stay_ascii() {
        let mut p = Punctuator::new();
        assert!(!has_full_width('@'));
        assert_eq!(p.convert('@'), "@");
        assert!(has_full_width('"'));
        assert!(has_full_width(','));
    }
}
