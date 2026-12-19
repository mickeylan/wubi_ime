//! Optional per-candidate bilingual definitions.
//!
//! Optional local personal, industry and base `.mldict` layers are memory-mapped
//! and queried by exact Chinese headword in the configured priority order.
//! Nothing is read while the feature is disabled, and every miss yields an
//! empty annotation. The popup never reads a dictionary itself: the engine
//! passes it one annotation per visible item.

use std::path::{Path, PathBuf};

use wubi_lex::mldict::{Entry, Sense};
use wubi_lex::mldict_layered::{LayerKind, LayerOrder, LayerState, LayeredDictionary};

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

/// The requested layer paths and switches, kept so unchanged settings reuse the
/// live mappings instead of reopening the files.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LayerConfig {
    personal: Option<PathBuf>,
    industry: Option<PathBuf>,
    base: Option<PathBuf>,
    order: LayerOrder,
    enabled: [bool; 3],
}

/// Optional layered dictionaries and the configuration they were opened with.
pub struct Glossary {
    config: Option<LayerConfig>,
    dictionary: Option<LayeredDictionary>,
}

impl Glossary {
    pub fn new() -> Self {
        Self {
            config: None,
            dictionary: None,
        }
    }

    /// Apply the saved single-base setting. Kept for the base-only path and
    /// existing callers; it enables only the base layer in default order.
    pub fn apply(&mut self, enabled: bool, path: Option<&Path>) {
        self.apply_layers(
            enabled,
            None,
            None,
            path,
            LayerOrder::default(),
            [false, false, true],
        );
    }

    /// Apply all three layer paths, lookup order and per-layer switches. Order
    /// changes and enable/disable changes update the live snapshot without
    /// reopening unchanged files. Disabling the feature drops every mapping.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_layers(
        &mut self,
        enabled: bool,
        personal: Option<&Path>,
        industry: Option<&Path>,
        base: Option<&Path>,
        order: LayerOrder,
        enabled_layers: [bool; 3],
    ) {
        if !enabled {
            self.config = None;
            self.dictionary = None;
            return;
        }
        if personal.is_none() && industry.is_none() && base.is_none() {
            self.config = None;
            self.dictionary = None;
            return;
        }
        let config = LayerConfig {
            personal: personal.map(Path::to_path_buf),
            industry: industry.map(Path::to_path_buf),
            base: base.map(Path::to_path_buf),
            order,
            enabled: enabled_layers,
        };
        if self.config.as_ref() == Some(&config) && self.dictionary.is_some() {
            return;
        }
        let same_paths = self.config.as_ref().is_some_and(|current| {
            current.personal == config.personal
                && current.industry == config.industry
                && current.base == config.base
        });
        if same_paths {
            if let Some(dictionary) = self.dictionary.as_mut() {
                dictionary.set_order(order);
                for (layer, enabled) in LayerKind::ALL
                    .into_iter()
                    .zip(config.enabled)
                {
                    dictionary.set_enabled(layer, enabled);
                }
                if dictionary.statuses().iter().any(|status| {
                    matches!(status.state, LayerState::Active { .. })
                }) {
                    self.config = Some(config);
                    return;
                }
            }
        }
        let dictionary = LayeredDictionary::open_configured(
            config.personal.as_deref(),
            config.industry.as_deref(),
            config.base.as_deref(),
            order,
            enabled_layers,
        );
        let active = dictionary
            .statuses()
            .iter()
            .any(|status| matches!(status.state, LayerState::Active { .. }));
        for status in dictionary.statuses() {
            if !matches!(status.state, LayerState::Unconfigured) {
                trace!("glossary {}={:?} -> {:?}", status.layer.name(), status.path, status.state);
            }
        }
        self.config = Some(config);
        self.dictionary = active.then_some(dictionary);
    }

    pub fn is_active(&self) -> bool {
        self.dictionary.is_some()
    }

    #[cfg(test)]
    pub fn path(&self) -> Option<&Path> {
        self.config.as_ref()?.base.as_deref()
    }

    /// The layer that supplied the winning exact match, for diagnostics and
    /// tests. A disabled feature or a miss returns `None`.
    #[cfg(test)]
    pub fn matched_layer(&self, word: &str) -> Option<LayerKind> {
        let dictionary = self.dictionary.as_ref()?;
        dictionary.query_exact(word).ok().flatten().map(|hit| hit.layer)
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
        self.annotations_styled_with_ipa(words, style, true)
    }

    /// Styled annotations with an independent IPA switch. Turning IPA off
    /// leaves every other field and the style limit unchanged.
    pub fn annotations_styled_with_ipa(
        &self,
        words: &[String],
        style: GlossStyle,
        show_ipa: bool,
    ) -> Vec<String> {
        let Some(dictionary) = &self.dictionary else {
            return Vec::new();
        };
        words
            .iter()
            .map(|word| annotation(dictionary, word, style, show_ipa))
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
        let entry = match dictionary.query_exact(word) {
            Ok(Some(hit)) => hit.entry,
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

/// Exact query across active layers in configured priority order. Errors are
/// treated as a miss so a damaged snapshot never blocks typing.
fn annotation(
    dictionary: &LayeredDictionary,
    word: &str,
    style: GlossStyle,
    show_ipa: bool,
) -> String {
    if !is_chinese(word) {
        return String::new();
    }
    match dictionary.query_exact(word) {
        Ok(Some(hit)) => styled_annotation_text_with_ipa(&hit.entry, style, show_ipa),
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
#[cfg(test)]
pub fn annotation_text(entry: &Entry) -> String {
    styled_annotation_text(entry, GlossStyle::Concise)
}

/// First sense only, formatted for the selected style. Every field comes from
/// the stored sense and is skipped when blank; nothing is invented. Control
/// characters and whitespace runs are collapsed and the result is bounded to
/// [`GlossStyle::max_chars`].
#[cfg(test)]
pub fn styled_annotation_text(entry: &Entry, style: GlossStyle) -> String {
    styled_annotation_text_with_ipa(entry, style, true)
}

/// Styled annotation with an independent IPA switch.
pub fn styled_annotation_text_with_ipa(
    entry: &Entry,
    style: GlossStyle,
    show_ipa: bool,
) -> String {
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
                show_ipa.then(|| field(&sense.ipa)).flatten(),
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

/// Annotation for an English candidate from the embedded wordlist: stored IPA
/// first (next to the English word), then the stored Chinese gloss. Missing
/// fields are skipped, controls are flattened and the style limit applies.
/// The per-user lexicon service is asked first; a missing or failing service
/// falls back to this process's embedded copy.
#[cfg(test)]
pub fn english_annotation(word: &str, style: GlossStyle) -> String {
    english_annotations(&[word.to_owned()], style)
        .pop()
        .unwrap_or_default()
}

/// Batch form for the candidate window: one service round trip for all
/// visible English words, with the local embedded copy as fallback.
#[cfg(test)]
pub fn english_annotations(words: &[String], style: GlossStyle) -> Vec<String> {
    english_annotations_with_ipa(words, style, true)
}

#[cfg(test)]
pub fn english_annotations_with_ipa(
    words: &[String],
    style: GlossStyle,
    show_ipa: bool,
) -> Vec<String> {
    if words.is_empty() {
        return Vec::new();
    }
    if let Some(result) = service_batch(words, &[]) {
        if result.english.len() == words.len() {
            return result
                .english
                .iter()
                .map(|info| {
                    format_english_with_ipa(info.ipa.as_deref(), info.gloss.as_deref(), style, show_ipa)
                })
                .collect();
        }
    }
    words
        .iter()
        .map(|word| english_annotation_local_with_ipa(word, style, show_ipa))
        .collect()
}

/// English annotation for a Chinese candidate from the embedded reverse index:
/// the highest-frequency matching word with its stored part of speech and
/// stored IPA. Missing fields are skipped, controls are flattened and the
/// style limit applies. Nothing is invented on a miss.
#[cfg(test)]
pub fn chinese_english_annotation(word: &str, style: GlossStyle) -> String {
    chinese_english_annotations(&[word.to_owned()], style)
        .pop()
        .unwrap_or_default()
}

/// Batch form of the Chinese-to-English candidate annotation.
#[cfg(test)]
pub fn chinese_english_annotations(words: &[String], style: GlossStyle) -> Vec<String> {
    chinese_english_annotations_with_ipa(words, style, true)
}

#[cfg(test)]
pub fn chinese_english_annotations_with_ipa(
    words: &[String],
    style: GlossStyle,
    show_ipa: bool,
) -> Vec<String> {
    if words.is_empty() {
        return Vec::new();
    }
    if let Some(result) = service_batch(&[], words) {
        if result.reverse.len() == words.len() {
            return result
                .reverse
                .iter()
                .map(|hits| {
                    hits.first()
                        .map(|hit| {
                            format_reverse_with_ipa(
                                hit.pos.as_deref(),
                                &hit.spelling,
                                hit.ipa.as_deref(),
                                style,
                                show_ipa,
                            )
                        })
                        .unwrap_or_default()
                })
                .collect();
        }
    }
    words
        .iter()
        .map(|word| chinese_english_annotation_local_with_ipa(word, style, show_ipa))
        .collect()
}

/// One combined batch for the candidate window. `english[i]` selects the
/// English candidate annotation; otherwise an already present `.mldict`
/// annotation is kept and a missing one gets the Chinese-to-English reverse
/// annotation. One pipe round trip covers all visible words; failure falls
/// back to the local embedded copy without changing output.
#[cfg(test)]
pub fn bilingual_annotations(
    words: &[String],
    english: &[bool],
    existing: &[String],
    style: GlossStyle,
) -> Vec<String> {
    bilingual_annotations_with_ipa(words, english, existing, style, true)
}

pub fn bilingual_annotations_with_ipa(
    words: &[String],
    english: &[bool],
    existing: &[String],
    style: GlossStyle,
    show_ipa: bool,
) -> Vec<String> {
    let count = words.len();
    let mut out = vec![String::new(); count];
    let mut english_indices = Vec::new();
    let mut reverse_indices = Vec::new();
    for index in 0..count {
        if english.get(index).copied().unwrap_or(false) {
            english_indices.push(index);
        } else if let Some(note) = existing.get(index).filter(|note| !note.is_empty()) {
            out[index] = note.clone();
        } else {
            reverse_indices.push(index);
        }
    }
    let english_words: Vec<String> = english_indices
        .iter()
        .map(|&index| words[index].clone())
        .collect();
    let reverse_words: Vec<String> = reverse_indices
        .iter()
        .map(|&index| words[index].clone())
        .collect();
    if let Some(result) = service_batch(&english_words, &reverse_words) {
        if result.english.len() == english_words.len()
            && result.reverse.len() == reverse_words.len()
        {
            for (&index, info) in english_indices.iter().zip(result.english.iter()) {
                out[index] = format_english_with_ipa(
                    info.ipa.as_deref(),
                    info.gloss.as_deref(),
                    style,
                    show_ipa,
                );
            }
            for (&index, hits) in reverse_indices.iter().zip(result.reverse.iter()) {
                out[index] = hits
                    .first()
                    .map(|hit| {
                        format_reverse_with_ipa(
                            hit.pos.as_deref(),
                            &hit.spelling,
                            hit.ipa.as_deref(),
                            style,
                            show_ipa,
                        )
                    })
                    .unwrap_or_default();
            }
            return out;
        }
    }
    for &index in &english_indices {
        out[index] = english_annotation_local_with_ipa(&words[index], style, show_ipa);
    }
    for &index in &reverse_indices {
        out[index] = chinese_english_annotation_local_with_ipa(&words[index], style, show_ipa);
    }
    out
}

/// The first English spelling for a Chinese word, used when committing a
/// bilingual candidate. Service first, local embedded reverse index fallback.
pub fn chinese_english_translation(word: &str) -> Option<String> {
    let words = [word.to_owned()];
    if let Some(result) = service_batch(&[], &words) {
        if let Some(hits) = result.reverse.first() {
            return hits.first().map(|hit| hit.spelling.clone());
        }
    }
    let lexicon = wubi_lex::english::EnglishLexicon::builtin();
    lexicon
        .reverse_lookup(word, 1)
        .into_iter()
        .next()
        .map(|hit| hit.spelling.to_owned())
}

fn service_batch(
    english: &[String],
    reverse: &[String],
) -> Option<wubi_lexd::protocol::BatchResult> {
    use wubi_lexd::protocol::{MAX_WORDS, MAX_WORD_BYTES};
    if english.len() > MAX_WORDS
        || reverse.len() > MAX_WORDS
        || english.iter().any(|word| word.len() > MAX_WORD_BYTES)
        || reverse.iter().any(|word| word.len() > MAX_WORD_BYTES)
    {
        return None;
    }
    wubi_lexd::client::batch(english, reverse, 1, wubi_lexd::client::QUERY_TIMEOUT).ok()
}

#[cfg(test)]
fn english_annotation_local(word: &str, style: GlossStyle) -> String {
    english_annotation_local_with_ipa(word, style, true)
}

fn english_annotation_local_with_ipa(word: &str, style: GlossStyle, show_ipa: bool) -> String {
    let lexicon = wubi_lex::english::EnglishLexicon::builtin();
    format_english_with_ipa(
        show_ipa.then(|| lexicon.ipa(word)).flatten(),
        lexicon.gloss(word),
        style,
        show_ipa,
    )
}

#[cfg(test)]
fn chinese_english_annotation_local(word: &str, style: GlossStyle) -> String {
    chinese_english_annotation_local_with_ipa(word, style, true)
}

fn chinese_english_annotation_local_with_ipa(
    word: &str,
    style: GlossStyle,
    show_ipa: bool,
) -> String {
    let lexicon = wubi_lex::english::EnglishLexicon::builtin();
    let Some(hit) = lexicon.reverse_lookup(word, 1).into_iter().next() else {
        return String::new();
    };
    format_reverse_with_ipa(
        hit.pos,
        hit.spelling,
        show_ipa.then_some(hit.ipa).flatten(),
        style,
        show_ipa,
    )
}

#[cfg(test)]
fn format_english(ipa: Option<&str>, gloss: Option<&str>, style: GlossStyle) -> String {
    format_english_with_ipa(ipa, gloss, style, true)
}

fn format_english_with_ipa(
    ipa: Option<&str>,
    gloss: Option<&str>,
    style: GlossStyle,
    show_ipa: bool,
) -> String {
    let ipa = ipa
        .filter(|_| show_ipa)
        .map(clean)
        .filter(|text| !text.is_empty());
    let gloss = gloss.map(clean).filter(|text| !text.is_empty());
    let text = [ipa, gloss]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    shorten(text, style.max_chars())
}

#[cfg(test)]
fn format_reverse(
    pos: Option<&str>,
    spelling: &str,
    ipa: Option<&str>,
    style: GlossStyle,
) -> String {
    format_reverse_with_ipa(pos, spelling, ipa, style, true)
}

fn format_reverse_with_ipa(
    pos: Option<&str>,
    spelling: &str,
    ipa: Option<&str>,
    style: GlossStyle,
    show_ipa: bool,
) -> String {
    let head = [pos, Some(spelling)]
        .into_iter()
        .flatten()
        .map(clean)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if head.is_empty() {
        return String::new();
    }
    let ipa = ipa
        .filter(|_| show_ipa)
        .map(clean)
        .filter(|text| !text.is_empty());
    let text = [Some(head), ipa]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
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
    fn layered_order_and_switches_change_annotation_and_translation_sources() {
        let personal = write_dictionary(
            "layered-personal",
            &[("词典", "n.", "personal meaning"), ("个人", "n.", "personal only")],
        );
        let industry = write_dictionary(
            "layered-industry",
            &[("词典", "n.", "industry meaning"), ("学习", "v.", "industry study")],
        );
        let base = write_dictionary(
            "layered-base",
            &[("词典", "n.", "base meaning"), ("学习", "v.", "base study")],
        );
        let mut glossary = Glossary::new();
        glossary.apply_layers(
            true,
            Some(&personal),
            Some(&industry),
            Some(&base),
            LayerOrder::PersonalIndustryBase,
            [true, true, true],
        );
        assert_eq!(
            glossary.annotations(&words(&["词典", "学习", "个人", "缺失"])),
            ["n. personal meaning", "v. industry study", "n. personal only", ""]
        );
        assert_eq!(glossary.matched_layer("词典"), Some(LayerKind::Personal));
        assert_eq!(
            glossary.translation("词典", 0).as_deref(),
            Some("personal meaning")
        );

        glossary.apply_layers(
            true,
            Some(&personal),
            Some(&industry),
            Some(&base),
            LayerOrder::BaseIndustryPersonal,
            [true, true, true],
        );
        assert_eq!(glossary.matched_layer("词典"), Some(LayerKind::Base));
        assert_eq!(glossary.matched_layer("个人"), Some(LayerKind::Personal));
        assert_eq!(glossary.translation("学习", 0).as_deref(), Some("base study"));

        glossary.apply_layers(
            true,
            Some(&personal),
            Some(&industry),
            Some(&base),
            LayerOrder::BaseIndustryPersonal,
            [true, true, false],
        );
        assert_eq!(glossary.matched_layer("词典"), Some(LayerKind::Industry));
        assert_eq!(glossary.matched_layer("学习"), Some(LayerKind::Industry));
        assert_eq!(
            glossary.translation("词典", 0).as_deref(),
            Some("industry meaning")
        );

        glossary.apply_layers(
            true,
            Some(&personal),
            Some(&industry),
            Some(&base),
            LayerOrder::BaseIndustryPersonal,
            [true, false, false],
        );
        assert_eq!(glossary.matched_layer("词典"), Some(LayerKind::Personal));
        assert_eq!(glossary.matched_layer("学习"), None);

        glossary.apply_layers(
            true,
            Some(&personal),
            Some(&industry),
            Some(&base),
            LayerOrder::BaseIndustryPersonal,
            [false, false, false],
        );
        assert!(!glossary.is_active());
        assert!(glossary.annotations(&words(&["词典"])).is_empty());

        glossary.apply_layers(
            true,
            Some(&personal),
            Some(&industry),
            Some(&base),
            LayerOrder::PersonalBaseIndustry,
            [true, true, true],
        );
        assert_eq!(glossary.matched_layer("学习"), Some(LayerKind::Base));
        assert_eq!(
            glossary.annotations(&words(&["学习"])),
            ["v. base study"]
        );

        let _ = std::fs::remove_file(personal);
        let _ = std::fs::remove_file(industry);
        let _ = std::fs::remove_file(base);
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

    #[test]
    fn english_candidate_annotation_puts_embedded_ipa_before_the_gloss() {
        for style in [
            GlossStyle::Concise,
            GlossStyle::Standard,
            GlossStyle::Detailed,
            GlossStyle::Coding,
        ] {
            assert_eq!(
                english_annotation("computer", style),
                "/kəmˈpjutɚ/ · n. 电脑",
                "{style:?}"
            );
            assert_eq!(
                english_annotation("COMPUTER", style),
                "/kəmˈpjutɚ/ · n. 电脑",
                "{style:?}"
            );
            assert_eq!(
                english_annotation("hello", style),
                "/həˈloʊ/ · int. 你好",
                "{style:?}"
            );
        }
        // IPA is still shown when the data has no Chinese gloss for the word.
        assert_eq!(english_annotation("cynosure", GlossStyle::Concise), "/ˈsaɪnɔˌsɝ/");
        assert_eq!(english_annotation("chatgpt", GlossStyle::Concise), "");
        assert_eq!(english_annotation("zzzznotaword", GlossStyle::Detailed), "");
        assert!(english_annotation("hello", GlossStyle::Detailed).chars().count() <= 160);
    }

    #[test]
    fn batch_annotations_match_local_fallback_and_keep_mldict_notes() {
        let words = words(&["computer", "电脑", "工作", "不存在的中文词"]);
        let english = [true, false, false, false];
        let existing = [
            String::new(),
            String::new(),
            "n. local override".into(),
            String::new(),
        ];
        for style in [
            GlossStyle::Concise,
            GlossStyle::Standard,
            GlossStyle::Detailed,
            GlossStyle::Coding,
        ] {
            let notes = bilingual_annotations(&words, &english, &existing, style);
            assert_eq!(notes[0], english_annotation_local("computer", style));
            assert_eq!(notes[1], chinese_english_annotation_local("电脑", style));
            assert_eq!(notes[2], "n. local override");
            assert_eq!(notes[3], "");
        }
        assert_eq!(
            english_annotations(&words, GlossStyle::Concise),
            words
                .iter()
                .map(|word| english_annotation_local(word, GlossStyle::Concise))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            chinese_english_annotations(&words, GlossStyle::Concise),
            words
                .iter()
                .map(|word| chinese_english_annotation_local(word, GlossStyle::Concise))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            chinese_english_translation("电脑").as_deref(),
            Some("computer")
        );
        assert_eq!(chinese_english_translation("不存在的中文词"), None);
    }

    #[test]
    fn service_formatted_fields_are_cleaned_and_style_bounded() {
        assert_eq!(
            format_english(Some("/x/
"), Some("n.  work
	in progress"), GlossStyle::Concise),
            "/x/ · n. work in progress"
        );
        assert_eq!(
            format_reverse(Some("n."), "work", Some("/w/
"), GlossStyle::Detailed),
            "n. work · /w/"
        );
        assert_eq!(format_reverse(None, "", None, GlossStyle::Detailed), "");
        assert_eq!(format_english(None, None, GlossStyle::Detailed), "");
        assert_eq!(
            format_english(Some(&"i".repeat(400)), Some(&"g".repeat(400)), GlossStyle::Detailed)
                .chars()
                .count(),
            GlossStyle::Detailed.max_chars()
        );
    }

    #[test]
    fn independent_ipa_switch_only_removes_sound_fields() {
        for style in [
            GlossStyle::Concise,
            GlossStyle::Standard,
            GlossStyle::Detailed,
            GlossStyle::Coding,
        ] {
            assert_eq!(
                english_annotations_with_ipa(&words(&["computer"]), style, false),
                [if style == GlossStyle::Detailed {
                    "n. 电脑"
                } else {
                    "n. 电脑"
                }]
            );
            assert_eq!(
                chinese_english_annotations_with_ipa(&words(&["电脑"]), style, false),
                ["n. computer"]
            );
        }
        let words = words(&["computer", "电脑", "工作"]);
        let english = [true, false, false];
        let existing = [String::new(), String::new(), "n. local override".into()];
        let notes = bilingual_annotations_with_ipa(
            &words,
            &english,
            &existing,
            GlossStyle::Detailed,
            false,
        );
        assert_eq!(notes, ["n. 电脑", "n. computer", "n. local override"]);
        assert_eq!(
            format_english_with_ipa(Some("/x/"), Some("n. work"), GlossStyle::Concise, false),
            "n. work"
        );
        assert_eq!(
            format_reverse_with_ipa(Some("n."), "work", Some("/w/"), GlossStyle::Detailed, false),
            "n. work"
        );
    }

    #[test]
    fn chinese_candidate_annotation_appends_embedded_ipa_in_every_style() {
        for style in [
            GlossStyle::Concise,
            GlossStyle::Standard,
            GlossStyle::Detailed,
            GlossStyle::Coding,
        ] {
            assert_eq!(
                chinese_english_annotation("电脑", style),
                "n. computer · /kəmˈpjutɚ/",
                "{style:?}"
            );
        }
        assert_eq!(
            chinese_english_annotation("工作", GlossStyle::Concise),
            "n. work · /ˈwɝk/"
        );
        assert_eq!(chinese_english_annotation("一", GlossStyle::Concise), "a · /ə/");
        assert_eq!(
            chinese_english_annotation("中国", GlossStyle::Concise),
            "n. China · /ˈtʃaɪnə/"
        );
        assert_eq!(chinese_english_annotation("不存在的中文词", GlossStyle::Concise), "");
        assert_eq!(chinese_english_annotation("computer", GlossStyle::Concise), "");
        assert_eq!(
            chinese_english_annotation("电脑", GlossStyle::Detailed).chars().count() <= 160,
            true
        );
    }
}
