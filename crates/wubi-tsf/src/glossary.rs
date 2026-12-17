//! Optional per-candidate bilingual definitions.
//!
//! One local `.mldict` base layer is memory-mapped and queried by exact Chinese
//! headword. Nothing is read while the feature is disabled, no other layer is
//! consulted, and every miss yields an empty annotation. The popup never reads
//! a dictionary itself: the engine passes it one annotation per visible item.

use std::path::{Path, PathBuf};

use wubi_lex::mldict::{Entry, Sense};
use wubi_lex::mldict_layered::{LayerKind, LayerState, LayeredDictionary};

use crate::trace::trace;

/// Longest concise annotation, ellipsis included.
pub const MAX_ANNOTATION_CHARS: usize = 40;

/// How much of the first sense the candidate annotation shows. The stored
/// DWORD is mapped with [`GlossStyle::from_u32`]; unknown values are concise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GlossStyle {
    /// Part of speech and English, as before this option existed.
    #[default]
    Concise,
    /// Pinyin and the English definition.
    Standard,
    /// Pinyin, part of speech and English, IPA and an example.
    Detailed,
    /// Wubi code and pinyin, for learning the code.
    Coding,
}

impl GlossStyle {
    pub const fn from_u32(value: u32) -> Self {
        match value {
            1 => GlossStyle::Standard,
            2 => GlossStyle::Detailed,
            3 => GlossStyle::Coding,
            _ => GlossStyle::Concise,
        }
    }

    pub const fn as_u32(self) -> u32 {
        match self {
            GlossStyle::Concise => 0,
            GlossStyle::Standard => 1,
            GlossStyle::Detailed => 2,
            GlossStyle::Coding => 3,
        }
    }

    /// Longest annotation this style may paint, ellipsis included.
    pub const fn max_chars(self) -> usize {
        match self {
            GlossStyle::Concise => MAX_ANNOTATION_CHARS,
            GlossStyle::Standard => 64,
            GlossStyle::Detailed => 160,
            GlossStyle::Coding => 48,
        }
    }
}

/// One optional base dictionary, with the path it was opened from.
pub struct Glossary {
    /// The requested path; `None` while disabled. Keeping it lets an unchanged
    /// setting reuse the live mapping instead of reopening the file.
    path: Option<PathBuf>,
    dictionary: Option<LayeredDictionary>,
}

impl Glossary {
    pub fn new() -> Self {
        Self {
            path: None,
            dictionary: None,
        }
    }

    /// Apply the saved setting. Disabling drops the mapping immediately; the
    /// same path with a live mapping is reused, and only a changed path is
    /// opened again. A failed open leaves the feature quietly off.
    pub fn apply(&mut self, enabled: bool, path: Option<&Path>) {
        if !enabled {
            self.path = None;
            self.dictionary = None;
            return;
        }
        let Some(path) = path else {
            self.path = None;
            self.dictionary = None;
            return;
        };
        if self.path.as_deref() == Some(path) && self.dictionary.is_some() {
            return;
        }
        self.path = Some(path.to_path_buf());
        self.dictionary = open_base(path);
    }

    pub fn is_active(&self) -> bool {
        self.dictionary.is_some()
    }

    #[cfg(test)]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// One concise annotation per word, in the same order. An empty string
    /// means no definition; an inactive glossary returns an empty list.
    pub fn annotations(&self, words: &[String]) -> Vec<String> {
        self.annotations_styled(words, GlossStyle::Concise)
    }

    /// One annotation per word in the requested display style, in the same
    /// order. The style only changes the text; a miss is still an empty string
    /// and an inactive glossary still returns an empty list.
    pub fn annotations_styled(&self, words: &[String], style: GlossStyle) -> Vec<String> {
        let Some(dictionary) = &self.dictionary else {
            return Vec::new();
        };
        words
            .iter()
            .map(|word| annotation(dictionary, word, style))
            .collect()
    }

    /// The English text of one sense of `word`, for committing instead of the
    /// Chinese candidate. Only an exact Chinese headword matches, `pos` is not
    /// part of the result, and no sense is invented: a missing sense, a
    /// non-Chinese word, or an inactive glossary returns `None`. The result is
    /// cleaned but not shortened, because this text is committed, not painted.
    pub fn translation(&self, word: &str, sense_index: usize) -> Option<String> {
        let dictionary = self.dictionary.as_ref()?;
        if !is_chinese(word) {
            return None;
        }
        let base = dictionary.layer(LayerKind::Base)?;
        let entry = match base.query_exact(word) {
            Ok(Some(entry)) => entry,
            Ok(None) => return None,
            Err(error) => {
                trace!("glossary translation -> {error}");
                return None;
            }
        };
        entry.senses.get(sense_index).and_then(translation_text)
    }
}

impl Default for Glossary {
    fn default() -> Self {
        Self::new()
    }
}

fn open_base(path: &Path) -> Option<LayeredDictionary> {
    let dictionary = LayeredDictionary::open(None, None, Some(path));
    match dictionary.status(LayerKind::Base).state {
        LayerState::Active { entries, .. } => {
            trace!("glossary base={} entries={entries}", path.display());
            Some(dictionary)
        }
        ref state => {
            trace!("glossary base={} -> {state:?}", path.display());
            None
        }
    }
}

/// Exact query against the base layer only. Errors are treated as a miss so a
/// damaged snapshot never blocks typing.
fn annotation(dictionary: &LayeredDictionary, word: &str, style: GlossStyle) -> String {
    if !is_chinese(word) {
        return String::new();
    }
    let Some(base) = dictionary.layer(LayerKind::Base) else {
        return String::new();
    };
    match base.query_exact(word) {
        Ok(Some(entry)) => styled_annotation_text(&entry, style),
        Ok(None) => String::new(),
        Err(error) => {
            trace!("glossary query -> {error}");
            String::new()
        }
    }
}

fn is_chinese(word: &str) -> bool {
    word.chars()
        .any(|ch| matches!(ch, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}'))
}

/// One sense's English text alone: no part of speech, control characters and
/// whitespace runs collapsed, and no display truncation.
pub fn translation_text(sense: &Sense) -> Option<String> {
    let text = clean(sense.en.trim());
    (!text.is_empty()).then_some(text)
}

/// First sense only, keeping its part of speech, with control characters and
/// newlines flattened and the result bounded to [`MAX_ANNOTATION_CHARS`].
pub fn annotation_text(entry: &Entry) -> String {
    styled_annotation_text(entry, GlossStyle::Concise)
}

/// First sense only, formatted for the selected style. Every field comes from
/// the stored sense and is skipped when blank; nothing is invented. Control
/// characters and whitespace runs are collapsed and the result is bounded to
/// [`GlossStyle::max_chars`].
pub fn styled_annotation_text(entry: &Entry, style: GlossStyle) -> String {
    let Some(sense) = entry.senses.first() else {
        return String::new();
    };
    let (parts, separator) = match style {
        GlossStyle::Concise => (vec![field(&sense.pos), field(&sense.en)], " "),
        GlossStyle::Standard => (vec![field(&sense.pinyin), field(&sense.en)], " "),
        GlossStyle::Detailed => (
            vec![
                field(&sense.pinyin),
                definition(sense),
                field(&sense.ipa),
                field(&sense.example),
            ],
            " · ",
        ),
        GlossStyle::Coding => (vec![field(&sense.wubi), field(&sense.pinyin)], " "),
    };
    let text = parts
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(separator);
    shorten(text, style.max_chars())
}

/// The part of speech and English definition of one sense, either one alone
/// when the other is blank.
fn definition(sense: &Sense) -> Option<String> {
    let parts = [field(&sense.pos), field(&sense.en)];
    let text = parts.into_iter().flatten().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

/// One stored field, cleaned; a blank field is absent so separators never
/// stand alone.
fn field(text: &str) -> Option<String> {
    let text = clean(text.trim());
    (!text.is_empty()).then_some(text)
}

/// Collapse every control or whitespace run into one space.
fn clean(text: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for ch in text.chars() {
        if ch.is_control() || ch.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(ch);
    }
    out
}

fn shorten(text: String, max: usize) -> String {
    if text.chars().count() <= max {
        return text;
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
pub(crate) fn write_dictionary(name: &str, rows: &[(&str, &str, &str)]) -> PathBuf {
    use std::time::{SystemTime, UNIX_EPOCH};
    use wubi_lex::mldict::{Dictionary, Metadata};

    let dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(|manifest| PathBuf::from(manifest).join("../../target/glossary-tests"))
        .unwrap_or_else(|| PathBuf::from("target/glossary-tests"));
    std::fs::create_dir_all(&dir).expect("create glossary test dir");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = dir.join(format!("{name}-{}-{stamp}.mldict", std::process::id()));

    let mut tsv = String::from("zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n");
    for (zh, pos, en) in rows {
        tsv.push_str(zh);
        tsv.push('\t');
        tsv.push_str(en);
        tsv.push('\t');
        tsv.push_str(pos);
        // pinyin, wubi, frequency, ipa, example
        tsv.push_str("\t\t\t\t\t\n");
    }
    let dictionary =
        Dictionary::from_tsv_bytes(tsv.as_bytes(), Metadata::new("synthetic", "CC0-1.0", "1.0"))
            .expect("synthetic dictionary");
    std::fs::write(&path, dictionary.to_bytes().expect("serialize"))
        .expect("write dictionary");
    path
}

#[cfg(test)]
pub(crate) fn write_dictionary_with_fields(
    name: &str,
    rows: &[(&str, &str, &str, &str, &str, &str, &str)],
) -> PathBuf {
    use std::time::{SystemTime, UNIX_EPOCH};
    use wubi_lex::mldict::{Dictionary, Metadata};

    let dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(|manifest| PathBuf::from(manifest).join("../../target/glossary-tests"))
        .unwrap_or_else(|| PathBuf::from("target/glossary-tests"));
    std::fs::create_dir_all(&dir).expect("create glossary test dir");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = dir.join(format!("{name}-{}-{stamp}.mldict", std::process::id()));

    let mut tsv = String::from("zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n");
    for (zh, en, pos, pinyin, wubi, ipa, example) in rows {
        tsv.push_str(&format!(
            "{zh}\t{en}\t{pos}\t{pinyin}\t{wubi}\t\t{ipa}\t{example}\n"
        ));
    }
    let dictionary =
        Dictionary::from_tsv_bytes(tsv.as_bytes(), Metadata::new("synthetic", "CC0-1.0", "1.0"))
            .expect("synthetic dictionary");
    std::fs::write(&path, dictionary.to_bytes().expect("serialize"))
        .expect("write dictionary");
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use wubi_lex::mldict::Sense;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|word| word.to_string()).collect()
    }

    fn full_sense() -> Sense {
        Sense {
            en: "work\n\tin progress".into(),
            pos: "n.".into(),
            pinyin: "gōngzuò".into(),
            wubi: "awu".into(),
            frequency: None,
            ipa: "/ɡɒn/".into(),
            example: "I work\tthere".into(),
        }
    }

    #[test]
    fn disabled_does_not_open_or_read_the_configured_path() {
        let path = write_dictionary("disabled", &[("工作", "n.", "work")]);
        let mut glossary = Glossary::new();
        glossary.apply(false, Some(&path));
        assert!(!glossary.is_active());
        assert_eq!(
            glossary.path(),
            None,
            "a disabled setting must not even keep the path, let alone open it"
        );
        assert!(glossary.annotations(&words(&["工作"])).is_empty());

        glossary.apply(true, Some(&path));
        assert!(glossary.is_active());
        assert_eq!(glossary.annotations(&words(&["工作"])), ["n. work"]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn exact_query_uses_the_first_sense_and_misses_are_empty() {
        let path = write_dictionary(
            "query",
            &[
                ("工作", "n.", "work"),
                ("学习", "", "study"),
                ("长词", "", "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJ"),
            ],
        );
        let mut glossary = Glossary::new();
        glossary.apply(true, Some(&path));
        let notes = glossary.annotations(&words(&["工作", "学习", "长词", "缺失"]));
        assert_eq!(notes[0], "n. work");
        assert_eq!(notes[1], "study");
        assert_eq!(notes[3], "");
        assert_eq!(notes[2].chars().count(), MAX_ANNOTATION_CHARS);
        assert!(notes[2].ends_with('…'));
        // A valid file but a non-Chinese query never reaches the dictionary.
        assert_eq!(glossary.annotations(&words(&["work"])), [""]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn annotation_text_keeps_pos_drops_controls_and_limits_length() {
        let entry = Entry {
            zh: "工作".into(),
            senses: vec![
                Sense {
                    en: "work\n\tin\tprogress".into(),
                    pos: "n.".into(),
                    pinyin: String::new(),
                    wubi: String::new(),
                    frequency: None,
                    ipa: String::new(),
                    example: String::new(),
                },
                Sense {
                    en: "second sense is never shown".into(),
                    pos: String::new(),
                    pinyin: String::new(),
                    wubi: String::new(),
                    frequency: None,
                    ipa: String::new(),
                    example: String::new(),
                },
            ],
        };
        let text = annotation_text(&entry);
        assert_eq!(text, "n. work in progress");
        assert!(!text.chars().any(char::is_control));
        let long = Entry {
            zh: "长".into(),
            senses: vec![Sense {
                en: "x".repeat(100),
                ..entry.senses[0].clone()
            }],
        };
        let text = annotation_text(&long);
        assert_eq!(text.chars().count(), MAX_ANNOTATION_CHARS);
        assert!(text.ends_with('…'));
    }

    #[test]
    fn styles_map_stored_values_and_keep_concise_as_the_fallback() {
        for (value, style) in [
            (0, GlossStyle::Concise),
            (1, GlossStyle::Standard),
            (2, GlossStyle::Detailed),
            (3, GlossStyle::Coding),
            (4, GlossStyle::Concise),
            (99, GlossStyle::Concise),
            (u32::MAX, GlossStyle::Concise),
        ] {
            assert_eq!(GlossStyle::from_u32(value), style);
            assert_eq!(GlossStyle::from_u32(style.as_u32()), style);
        }
        assert_eq!(GlossStyle::default(), GlossStyle::Concise);
        assert_eq!(
            [
                GlossStyle::Concise,
                GlossStyle::Standard,
                GlossStyle::Detailed,
                GlossStyle::Coding,
            ]
            .map(GlossStyle::max_chars),
            [40, 64, 160, 48]
        );
    }

    #[test]
    fn each_style_formats_only_the_stored_sense_fields() {
        let entry = Entry {
            zh: "工作".into(),
            senses: vec![full_sense()],
        };
        assert_eq!(annotation_text(&entry), "n. work in progress");
        assert_eq!(
            styled_annotation_text(&entry, GlossStyle::Concise),
            "n. work in progress"
        );
        assert_eq!(
            styled_annotation_text(&entry, GlossStyle::Standard),
            "gōngzuò work in progress"
        );
        assert_eq!(
            styled_annotation_text(&entry, GlossStyle::Detailed),
            "gōngzuò · n. work in progress · /ɡɒn/ · I work there"
        );
        assert_eq!(
            styled_annotation_text(&entry, GlossStyle::Coding),
            "awu gōngzuò"
        );

        // Missing fields are skipped instead of leaving stray separators or
        // guessed values.
        let entry = Entry {
            zh: "学习".into(),
            senses: vec![Sense {
                en: "study".into(),
                pos: String::new(),
                pinyin: String::new(),
                wubi: String::new(),
                frequency: None,
                ipa: String::new(),
                example: String::new(),
            }],
        };
        assert_eq!(annotation_text(&entry), "study");
        assert_eq!(
            styled_annotation_text(&entry, GlossStyle::Standard),
            "study"
        );
        assert_eq!(
            styled_annotation_text(&entry, GlossStyle::Detailed),
            "study"
        );
        assert_eq!(styled_annotation_text(&entry, GlossStyle::Coding), "");
        let coding_only = Entry {
            senses: vec![Sense {
                en: String::new(),
                pos: String::new(),
                pinyin: String::new(),
                wubi: "awu".into(),
                frequency: None,
                ipa: String::new(),
                example: String::new(),
            }],
            ..entry
        };
        assert_eq!(
            styled_annotation_text(&coding_only, GlossStyle::Coding),
            "awu"
        );
        assert_eq!(
            styled_annotation_text(&coding_only, GlossStyle::Detailed),
            ""
        );
        let no_senses = Entry {
            zh: "空".into(),
            senses: Vec::new(),
        };
        for style in [
            GlossStyle::Concise,
            GlossStyle::Standard,
            GlossStyle::Detailed,
            GlossStyle::Coding,
        ] {
            assert_eq!(styled_annotation_text(&no_senses, style), "");
        }
    }

    #[test]
    fn styled_annotations_clean_controls_and_respect_each_length_limit() {
        let sense = full_sense();
        assert!(styled_annotation_text(
            &Entry {
                zh: "工作".into(),
                senses: vec![sense.clone()],
            },
            GlossStyle::Detailed
        )
        .chars()
        .all(|ch| !ch.is_control()));

        let long = Sense {
            en: "x".repeat(400),
            pos: "n.".into(),
            pinyin: "p".repeat(400),
            wubi: "w".repeat(400),
            frequency: None,
            ipa: "i".repeat(400),
            example: "e".repeat(400),
        };
        let entry = Entry {
            zh: "长".into(),
            senses: vec![long],
        };
        for style in [
            GlossStyle::Concise,
            GlossStyle::Standard,
            GlossStyle::Detailed,
            GlossStyle::Coding,
        ] {
            let text = styled_annotation_text(&entry, style);
            assert_eq!(text.chars().count(), style.max_chars(), "{style:?}");
            assert!(text.ends_with('…'), "{style:?}");
            assert!(!text.chars().any(char::is_control), "{style:?}");
        }
    }

    #[test]
    fn styled_annotations_read_the_dictionary_and_default_stays_concise() {
        let path = write_dictionary_with_fields(
            "styled",
            &[(
                "工作", "work", "n.", "gōngzuò", "awu", "/ɡɒn/", "I work",
            )],
        );
        let mut glossary = Glossary::new();
        glossary.apply(true, Some(&path));
        let words = words(&["工作"]);
        assert_eq!(glossary.annotations(&words), ["n. work"]);
        assert_eq!(
            glossary.annotations_styled(&words, GlossStyle::Concise),
            ["n. work"]
        );
        assert_eq!(
            glossary.annotations_styled(&words, GlossStyle::Standard),
            ["gōngzuò work"]
        );
        assert_eq!(
            glossary.annotations_styled(&words, GlossStyle::Detailed),
            ["gōngzuò · n. work · /ɡɒn/ · I work"]
        );
        assert_eq!(
            glossary.annotations_styled(&words, GlossStyle::Coding),
            ["awu gōngzuò"]
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn translation_returns_one_sense_without_pos_and_misses_cleanly() {
        let path = write_dictionary(
            "translation",
            &[
                ("工作", "n.", "work"),
                ("工作", "v.", "do work"),
                ("学习", "", "study"),
            ],
        );
        let mut glossary = Glossary::new();
        glossary.apply(true, Some(&path));
        assert_eq!(glossary.translation("工作", 0).as_deref(), Some("work"));
        assert_eq!(glossary.translation("工作", 1).as_deref(), Some("do work"));
        // No sense is invented beyond what the dictionary stores.
        assert_eq!(glossary.translation("工作", 2), None);
        // A sense without pos keeps only its English text.
        assert_eq!(glossary.translation("学习", 0).as_deref(), Some("study"));
        // Misses and non-Chinese words never fall back to a guess.
        assert_eq!(glossary.translation("缺失", 0), None);
        assert_eq!(glossary.translation("work", 0), None);
        // An inactive glossary reads nothing.
        glossary.apply(false, Some(&path));
        assert_eq!(glossary.translation("工作", 0), None);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn translation_text_drops_controls_and_pos_but_keeps_the_full_text() {
        let sense = Sense {
            en: "  work\n\tin\tprogress  ".into(),
            pos: "n.".into(),
            pinyin: String::new(),
            wubi: String::new(),
            frequency: None,
            ipa: String::new(),
            example: String::new(),
        };
        assert_eq!(
            translation_text(&sense).as_deref(),
            Some("work in progress"),
            "committed text is cleaned but never carries the part of speech"
        );
        let long = Sense {
            en: "x".repeat(100),
            ..sense.clone()
        };
        assert_eq!(
            translation_text(&long).map(|text| text.chars().count()),
            Some(100),
            "committed text is not cut to the popup's annotation width"
        );
        let blank = Sense {
            en: " \n\t ".into(),
            ..sense
        };
        assert_eq!(translation_text(&blank), None);
    }

    #[test]
    fn disabling_drops_the_mapping_and_a_new_path_reloads() {
        let first = write_dictionary("first", &[("词典", "", "first meaning")]);
        let second = write_dictionary("second", &[("词典", "", "second meaning")]);
        let mut glossary = Glossary::new();
        glossary.apply(true, Some(&first));
        assert_eq!(
            glossary.annotations(&words(&["词典"])),
            ["first meaning"]
        );

        glossary.apply(false, Some(&first));
        assert!(!glossary.is_active());
        assert!(glossary.annotations(&words(&["词典"])).is_empty());

        // Re-enabling the same path after a disable opens it again.
        glossary.apply(true, Some(&first));
        assert_eq!(
            glossary.annotations(&words(&["词典"])),
            ["first meaning"]
        );

        glossary.apply(true, Some(&second));
        assert_eq!(
            glossary.annotations(&words(&["词典"])),
            ["second meaning"]
        );

        // The same configured path is reused, not reopened: an unreadable
        // replacement cannot change what the live snapshot answers.
        let corrupt = second.with_extension("corrupt");
        std::fs::write(&corrupt, vec![0u8; 144]).expect("write corrupt image");
        std::fs::rename(&corrupt, &second).expect("atomic replace");
        glossary.apply(true, Some(&second));
        assert_eq!(
            glossary.annotations(&words(&["词典"])),
            ["second meaning"],
            "an unchanged path keeps the previous mapping"
        );

        // A changed path is opened again from disk.
        glossary.apply(true, Some(&first));
        assert_eq!(
            glossary.annotations(&words(&["词典"])),
            ["first meaning"]
        );
        let _ = std::fs::remove_file(first);
        let _ = std::fs::remove_file(second);
    }

    #[test]
    fn a_missing_or_broken_file_leaves_the_feature_off() {
        let missing = PathBuf::from("target/glossary-tests/does-not-exist.mldict");
        let mut glossary = Glossary::new();
        glossary.apply(true, Some(&missing));
        assert!(!glossary.is_active());
        assert!(glossary.annotations(&words(&["工作"])).is_empty());

        let broken = write_dictionary("broken", &[("工作", "", "work")]);
        std::fs::write(&broken, vec![0u8; 144]).expect("corrupt image");
        let mut glossary = Glossary::new();
        glossary.apply(true, Some(&broken));
        assert!(!glossary.is_active());
        assert!(glossary.annotations(&words(&["工作"])).is_empty());
        let _ = std::fs::remove_file(broken);
    }

    #[test]
    fn a_failed_open_is_retried_when_the_file_appears() {
        let path = write_dictionary("retry", &[("工作", "", "work")]);
        std::fs::remove_file(&path).expect("remove initial file");
        let mut glossary = Glossary::new();
        glossary.apply(true, Some(&path));
        assert!(!glossary.is_active());

        let fresh = write_dictionary("retry-ready", &[("工作", "n.", "work")]);
        std::fs::rename(&fresh, &path).expect("move dictionary into place");
        glossary.apply(true, Some(&path));
        assert!(glossary.is_active());
        assert_eq!(glossary.annotations(&words(&["工作"])), ["n. work"]);
        let _ = std::fs::remove_file(path);
    }
}
