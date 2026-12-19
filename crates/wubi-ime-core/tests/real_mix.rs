//! Mixed input against the real data. Runs only when the Microsoft Pinyin
//! lexicon and the local code table `data/wubi.yaml` both exist.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wubi_ime_core::{Mix, Session, Settings};
use wubi_lex::{Lexicon, PinyinLexicon, ReverseIndex};

const PINYIN: &str = r"C:\Windows\InputMethod\CHS\ChsPinyin.lex";
const TABLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/wubi.yaml");

fn load() -> Option<(Lexicon, Arc<Mix>)> {
    if !Path::new(PINYIN).is_file() || !Path::new(TABLE).is_file() {
        eprintln!("skip: {PINYIN} or {TABLE} not present");
        return None;
    }
    let lex = Lexicon::open_yaml(TABLE).expect("code table parses");
    let started = Instant::now();
    let mix = Mix {
        pinyin: PinyinLexicon::open(PINYIN).expect("pinyin parses"),
        codes: ReverseIndex::new(&lex),
    };
    eprintln!("mix load {:?}", started.elapsed());
    Some((lex, Arc::new(mix)))
}

fn typed(settings: Settings, lex: &Lexicon, mix: &Arc<Mix>, keys: &str) -> (Session, Vec<String>) {
    let mut s = Session::new(settings);
    s.set_mix(Some(Arc::clone(mix)));
    let commits = keys
        .chars()
        .filter_map(|ch| s.type_letter(ch, lex).commit)
        .collect();
    (s, commits)
}

/// Exercise the production-sized pinyin index even without the private YAML.
/// The Wubi side is an explicit fixture, not a claim of real Wubi-table parity.
#[test]
fn real_pinyin_sessions_without_local_yaml() {
    if !Path::new(PINYIN).is_file() {
        eprintln!("skip: {PINYIN} not present");
        return;
    }
    let lex = Lexicon::from_bytes(wubi_lex::build_lexicon(&[
        ("sh", 1, "五笔"),
        ("iphg", 2, "上海"),
        ("khgy", 3, "中国"),
    ]))
    .unwrap();
    let mix = Arc::new(Mix {
        pinyin: PinyinLexicon::open(PINYIN).expect("pinyin parses"),
        codes: ReverseIndex::new(&lex),
    });
    assert_eq!(mix.pinyin.len(), 528_262);
    for (input, word, initials) in [
        ("sh", "上海", "sh"),
        ("shanghai", "上海", "sh"),
        ("zg", "中国", "zg"),
        ("zhongguo", "中国", "zg"),
        ("zhongg", "中国", "zg"),
        ("zguo", "中国", "zg"),
        ("cq", "重庆", "cq"),
        ("cqing", "重庆", "cq"),
    ] {
        let (mut s, commits) = typed(Settings::default(), &lex, &mix, input);
        assert!(commits.is_empty(), "{input}");
        assert_eq!(s.buffer(), input);
        if input == "sh" {
            assert_eq!(s.candidates()[0].word, "五笔");
            assert!(!s.candidates()[0].pinyin);
        }
        let mut found = None;
        for _ in 0..=mix.pinyin.len().div_ceil(5) {
            if let Some(i) = s.candidates().iter().position(|c| c.word == word) {
                found = Some(i);
                break;
            }
            if !s.page(1).changed {
                break;
            }
        }
        let index = found.unwrap_or_else(|| panic!("{input} must reach {word}"));
        assert!(s.candidates()[index].pinyin);
        assert!(s.digit(index as u32 + 1).commit.is_none());
        assert!(s.learning().is_empty());
        assert_eq!(s.staged_text(), word);
        assert_eq!(s.space().commit.as_deref(), Some(word));
        let saved = s.learning().to_text();
        let mut restored = Session::new(Settings::default());
        restored.set_mix(Some(mix.clone()));
        *restored.learning_mut() = wubi_ime_core::Learning::parse(&saved);
        assert_eq!(restored.learning().phrases(initials), [(initials, word, 1)]);
    }
    let mut slowest = Duration::ZERO;
    for letter in 'a'..='z' {
        let started = Instant::now();
        let _ = typed(Settings::default(), &lex, &mix, &letter.to_string());
        slowest = slowest.max(started.elapsed());
    }
    eprintln!("real pinyin + fixture Wubi: slowest one-letter session {slowest:?}");
    if !cfg!(debug_assertions) {
        assert!(slowest < Duration::from_millis(100), "{slowest:?}");
    }
}

#[test]
fn real_mixed_input() {
    let Some((lex, mix)) = load() else {
        return;
    };
    // ni is not a full Wubi word list on its own: 你 shows with its code.
    let (s, _) = typed(Settings::default(), &lex, &mix, "ni");
    let ni = s
        .candidates()
        .iter()
        .find(|c| c.word == "你")
        .expect("你 offered for ni");
    assert!(ni.pinyin);
    assert_eq!(ni.code, "wqiy");

    // Wubi words show their pinyin (编码互查).
    let (s, _) = typed(Settings::default(), &lex, &mix, "a");
    let gong = s
        .candidates()
        .iter()
        .find(|c| c.word == "工")
        .expect("工 offered for a");
    assert_eq!(s.hint(gong).as_deref(), Some("gong"));
    let (s, _) = typed(Settings::default(), &lex, &mix, "wq");
    let ni = s
        .candidates()
        .iter()
        .find(|c| c.word == "你")
        .expect("你 offered for wq");
    assert_eq!(s.hint(ni).as_deref(), Some("ni"));

    // A real four-code collision must wait, even with automatic commit enabled.
    let (mut s, commits) = typed(Settings::default(), &lex, &mix, "aawt");
    assert!(commits.is_empty());
    let items = s.candidates();
    assert!(items[..4].iter().all(|c| c.exact && !c.pinyin));
    assert_eq!(items[..4].iter().map(|c| c.word.as_str()).collect::<Vec<_>>(),
               ["工作", "工伤", "芸芸众生", "工余"]);
    assert_eq!(s.digit(4).commit.as_deref(), Some("工余"));

    // Microsoft default: the 4th letter of gong commits the Wubi word for
    // code gong, so gongzuo cannot be finished as pinyin.
    let (_, commits) = typed(Settings::default(), &lex, &mix, "gong");
    assert_eq!(commits.len(), 1);

    // With WubiAutoFinalizeForMix off, pinyin runs on.
    let off = Settings {
        auto_finalize_for_mix: false,
        ..Settings::default()
    };
    let (s, commits) = typed(off.clone(), &lex, &mix, "gongzuo");
    assert!(commits.is_empty());
    assert_eq!(s.candidates()[0].word, "工作");
    assert_eq!(s.candidates()[0].code, "aawt");
    let (s, _) = typed(off, &lex, &mix, "xiang");
    assert!(s.candidates().iter().any(|c| c.word == "想"));

    // Top-N service query windows must match the full pool exactly.
    for input in ["y", "sh"] {
        let mut full = Session::new(Settings::default());
        full.set_mix(Some(Arc::clone(&mix)));
        full.query_build(&lex, input, false);
        let mut partial = Session::new(Settings::default());
        partial.set_mix(Some(Arc::clone(&mix)));
        assert!(partial.query_build_window(&lex, input, false, 72));
        assert_eq!(partial.query_total(), full.query_total(), "{input}");
        assert_eq!(partial.query_has_wubi(), full.query_has_wubi(), "{input}");
        assert_eq!(partial.query_top_pinyin(), full.query_top_pinyin(), "{input}");
        let compare = 72.min(full.query_total());
        assert_eq!(
            partial.query_candidates(0, compare),
            full.query_candidates(0, compare),
            "{input}"
        );
    }

    // One keystroke must stay fast, even for the widest one-letter prefix.
    let mut slowest = Duration::ZERO;
    for letter in 'a'..='z' {
        let started = Instant::now();
        let _ = typed(Settings::default(), &lex, &mix, &letter.to_string());
        slowest = slowest.max(started.elapsed());
    }
    let mut wubi_only = Duration::ZERO;
    let mut pinyin_only = Duration::ZERO;
    for letter in 'a'..='z' {
        let input = letter.to_string();
        let started = Instant::now();
        let _ = lex.lookup(&input);
        wubi_only = wubi_only.max(started.elapsed());
        let started = Instant::now();
        let _ = mix.pinyin.lookup(&input, 5);
        pinyin_only = pinyin_only.max(started.elapsed());
    }
    eprintln!("slowest one-letter lookup {slowest:?} (wubi {wubi_only:?}, pinyin {pinyin_only:?})");
    // The DLL ships optimized; unoptimized test builds are several times slower.
    if !cfg!(debug_assertions) {
        assert!(slowest < Duration::from_millis(100), "{slowest:?}");
    }
}
