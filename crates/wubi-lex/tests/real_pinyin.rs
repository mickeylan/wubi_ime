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
        lex.lookup(input, limit).into_iter().map(|c| c.word).collect()
    };
    assert_eq!(words("ni", 3), ["你", "尼", "拟"]);
    assert_eq!(words("shi", 3), ["是", "时", "十"]);
    assert_eq!(words("gongzuo", 1), ["工作"]);
    assert_eq!(words("women", 1), ["我们"]);
    assert_eq!(words("lv", 2), ["率", "吕"]);
    assert!(lex.has_prefix("zhongg"));
    assert!(!lex.has_prefix("xq"));
}
