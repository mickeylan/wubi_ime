//! Integration tests against the real Windows Wubi lexicons.
//! They run only when the files exist on the machine (Windows 10 CHS IME).

use std::path::Path;
use wubi_lex::Lexicon;

const OLD_PATH: &str = r"C:\Windows\InputMethod\CHS\ChsWubi.lex";
const NEW_PATH: &str = r"C:\Windows\InputMethod\CHS\ChsWubiNew.lex";

fn open_if_present(path: &str) -> Option<Lexicon> {
    if !Path::new(path).is_file() {
        eprintln!("skip: {path} not present");
        return None;
    }
    Some(Lexicon::open(path).expect("real lexicon parses"))
}

#[test]
fn old_lexicon_counts_and_samples() {
    let Some(lex) = open_if_present(OLD_PATH) else {
        return;
    };
    assert_eq!(lex.raw_len(), 1_808_326);
    assert_eq!(lex.entry_count(), 87_514);
    assert_eq!(lex.checksum(), 0x51bec457);
    let mut codes: Vec<(String, u8)> = lex
        .entries()
        .iter()
        .map(|e| (lex.code(e), e.code_len))
        .collect();
    codes.sort();
    codes.dedup();
    assert_eq!(codes.len(), 73_723);

    let a = lex.lookup_exact("a");
    assert!(!a.is_empty());
    assert_eq!(a[0].word, "工");
    assert_eq!(a[0].weight, 17066);

    let q = lex.lookup_exact("q");
    assert_eq!(q[0].word, "我");
    assert_eq!(q[0].weight, 1850);

    let w = lex.lookup_exact("w");
    assert_eq!(w[0].word, "人");
    assert_eq!(w[0].weight, 7936);

    let g = lex.lookup_exact("g");
    assert_eq!(g[0].word, "一");
    assert_eq!(g[0].weight, 8545);

    let aa = lex.lookup_exact("aa");
    assert!(aa.iter().any(|c| c.word == "式" && c.weight == 14023));

    let wq = lex.lookup_exact("wq");
    assert!(wq.iter().any(|c| c.word == "你" && c.weight == 2661));

    let aawt = lex.lookup_exact("aawt");
    let words: Vec<&str> = aawt.iter().map(|c| c.word.as_str()).collect();
    assert_eq!(words, vec!["工作", "工伤", "芸芸众生"]);
    assert_eq!(aawt[0].weight, 8951);

    // wildcard: second letter any key -> all 2-letter w? codes, includes 你 (wq)
    let wz = lex.lookup_exact("wz");
    assert!(!wz.is_empty());
    assert!(wz
        .iter()
        .all(|c| c.code.len() == 2 && c.code.starts_with('w')));
    assert!(wz.iter().any(|c| c.word == "你"));

    // invalid inputs
    assert!(lex.lookup("z").is_empty());
    assert!(lex.lookup("aaaaa").is_empty());

    // case-insensitive
    let upper = lex.lookup_exact("AAWT");
    assert_eq!(upper, aawt);

    // combined lookup returns each word once
    let a_all = lex.lookup("a");
    let mut words: Vec<&str> = a_all.iter().map(|c| c.word.as_str()).collect();
    let before = words.len();
    words.sort_unstable();
    words.dedup();
    assert_eq!(words.len(), before, "lookup output must not repeat words");
}

#[test]
fn new_lexicon_counts_and_samples() {
    let Some(lex) = open_if_present(NEW_PATH) else {
        return;
    };
    assert_eq!(lex.entry_count(), 534_113);
    let mut codes: Vec<(String, u8)> = lex
        .entries()
        .iter()
        .map(|e| (lex.code(e), e.code_len))
        .collect();
    codes.sort();
    codes.dedup();
    assert_eq!(codes.len(), 199_405);

    let a = lex.lookup_exact("a");
    assert_eq!(a[0].word, "工");
    assert_eq!(a[0].weight, 19829);

    let aawt = lex.lookup_exact("aawt");
    let words: Vec<&str> = aawt.iter().map(|c| c.word.as_str()).collect();
    assert_eq!(words, vec!["工作", "工伤", "芸芸众生", "工余"]);

    let aaaa = lex.lookup_exact("aaaa");
    assert_eq!(aaaa.len(), 14, "new lexicon has 14 phrases for aaaa");
    assert!(aaaa.iter().any(|c| c.word == "工"));
}

#[test]
fn yaml_roundtrip_preserves_every_code_and_order() {
    use std::collections::{BTreeMap, HashSet};

    let Some(lex) = open_if_present(OLD_PATH) else {
        return;
    };
    let yaml = lex.to_yaml();
    assert!(yaml.starts_with("# Wubi code table"), "to_yaml header");
    let parsed = Lexicon::from_yaml(&yaml).expect("re-parse generated YAML");

    // Original table: for every code, words ranked by (weight, word) with
    // duplicate words removed (the lookup contract).
    let mut original: BTreeMap<String, Vec<(u32, String)>> = BTreeMap::new();
    for entry in lex.entries() {
        original
            .entry(lex.code(entry))
            .or_default()
            .push((entry.weight, lex.word(entry)));
    }
    let mut expected: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (code, mut words) in original {
        words.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let mut seen = HashSet::new();
        let ordered = words
            .into_iter()
            .map(|(_, word)| word)
            .filter(|word| seen.insert(word.clone()))
            .collect();
        expected.insert(code, ordered);
    }

    // Round-tripped table: to_yaml writes codes sorted and words in weight
    // order, so the parsed document order is the ranked order per code.
    let mut roundtripped: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for entry in parsed.entries() {
        roundtripped
            .entry(parsed.code(entry))
            .or_default()
            .push(parsed.word(entry));
    }
    for words in roundtripped.values_mut() {
        let mut seen = HashSet::new();
        words.retain(|word| seen.insert(word.clone()));
    }
    assert_eq!(roundtripped.len(), expected.len(), "same code set");
    for (code, words) in &expected {
        assert_eq!(
            roundtripped.get(code),
            Some(words),
            "ranked words for {code}"
        );
    }
    assert_eq!(
        parsed.entry_count(),
        lex.entry_count(),
        "every record preserved"
    );

    // Exact-code lookups agree in ranked order. Wildcard queries can only be
    // compared as sets: YAML weights are assigned in document order, so
    // cross-code priority depends on the YAML line layout.
    for code in ["a", "aa", "q", "w", "g", "wq", "aawt", "aaaa"] {
        let left: Vec<String> = lex.lookup_exact(code).into_iter().map(|c| c.word).collect();
        let right: Vec<String> = parsed
            .lookup_exact(code)
            .into_iter()
            .map(|c| c.word)
            .collect();
        assert_eq!(right, left, "lookup_exact({code})");
    }
    let mut left_wz: Vec<String> = lex.lookup_exact("wz").into_iter().map(|c| c.word).collect();
    let mut right_wz: Vec<String> = parsed
        .lookup_exact("wz")
        .into_iter()
        .map(|c| c.word)
        .collect();
    left_wz.sort();
    right_wz.sort();
    assert_eq!(right_wz, left_wz, "wildcard word set");
}
