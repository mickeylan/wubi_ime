//! Integration test against the real Microsoft Pinyin lexicon. It runs only
//! when the file exists on the machine (Windows 10 CHS IME).

use std::path::Path;
use wubi_lex::PinyinLexicon;

const PATH: &str = r"C:\Windows\InputMethod\CHS\ChsPinyin.lex";

#[test]
fn chs_pinyin_counts_and_samples() {
    if !Path::new(PATH).is_file() {
        eprintln!("skip: {PATH} not present");
        return;
    }
    let lex = PinyinLexicon::open(PATH).expect("ChsPinyin.lex parses");
    assert_eq!(lex.len(), 528_262);

    let words = |input: &str, limit: usize| -> Vec<String> {
        lex.lookup(input, limit)
            .into_iter()
            .map(|c| c.word)
            .collect()
    };
    assert_eq!(words("ni", 3), ["你", "尼", "拟"]);
    assert_eq!(words("shi", 3), ["是", "时", "十"]);
    assert_eq!(words("gongzuo", 1), ["工作"]);
    assert_eq!(words("women", 1), ["我们"]);
    assert_eq!(words("lv", 2), ["率", "吕"]);
    // xq is now a valid syllable-initial abbreviation, not invalid pinyin.
    assert!(lex.has_prefix("xq"));
    assert!(lex.lookup("xq", 1)[0].exact);
    assert!(!lex.has_prefix("xq1"));
    for (input, word, initials) in [
        ("sh", "上海", "sh"),
        ("zg", "中国", "zg"),
        ("zhongg", "中国", "zg"),
        ("zguo", "中国", "zg"),
    ] {
        assert!(lex.has_prefix(input), "{input}");
        let found = lex.lookup_with_initials(input, usize::MAX);
        let (candidate, reading) = found
            .iter()
            .find(|(c, _)| c.word == word)
            .unwrap_or_else(|| panic!("{input} should recall {word}"));
        assert!(candidate.exact);
        assert_eq!(reading, initials);
    }
}
