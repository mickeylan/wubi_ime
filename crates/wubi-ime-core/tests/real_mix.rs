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
    let commits = keys.chars().filter_map(|ch| s.type_letter(ch, lex).commit).collect();
    (s, commits)
}

#[test]
fn real_mixed_input() {
    let Some((lex, mix)) = load() else {
        return;
    };
    // ni is not a full Wubi word list on its own: 你 shows with its code.
    let (s, _) = typed(Settings::default(), &lex, &mix, "ni");
    let ni = s.candidates().iter().find(|c| c.word == "你").expect("你 offered for ni");
    assert!(ni.pinyin);
    assert_eq!(ni.code, "wqiy");

    // Wubi words show their pinyin (编码互查).
    let (s, _) = typed(Settings::default(), &lex, &mix, "a");
    let gong = s.candidates().iter().find(|c| c.word == "工").expect("工 offered for a");
    assert_eq!(s.hint(gong).as_deref(), Some("gong"));
    let (s, _) = typed(Settings::default(), &lex, &mix, "wq");
    let ni = s.candidates().iter().find(|c| c.word == "你").expect("你 offered for wq");
    assert_eq!(s.hint(ni).as_deref(), Some("ni"));

    // Wubi stays first and unchanged.
    let (_, commits) = typed(Settings::default(), &lex, &mix, "aawt");
    assert_eq!(commits, ["工作"]);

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
