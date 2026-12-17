//! End-to-end tests for `wubi mldict layered-query`.
//!
//! All fixtures live under `target/mldict-layered-cli-tests`; the test only
//! uses synthetic dictionaries.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const HEADER: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n";

fn test_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/mldict-layered-cli-tests")
}

fn unique(name: &str) -> PathBuf {
    let dir = test_dir();
    fs::create_dir_all(&dir).expect("create test dir");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    dir.join(format!("{name}-{}-{stamp}.mldict", std::process::id()))
}

fn write_dictionary(path: &Path, rows: &[(&str, &str)]) {
    let mut tsv = String::from(HEADER);
    for (zh, en) in rows {
        tsv.push_str(zh);
        tsv.push('\t');
        tsv.push_str(en);
        tsv.push_str("\t\t\t\t\t\t\n");
    }
    let dictionary = wubi_lex::mldict::Dictionary::from_tsv_bytes(
        tsv.as_bytes(),
        wubi_lex::mldict::Metadata::new("synthetic layered", "CC0-1.0", "1.0"),
    )
    .expect("synthetic dictionary");
    fs::write(path, dictionary.to_bytes().expect("serialize")).expect("write dictionary");
}

fn wubi(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_wubi"))
        .args(args)
        .output()
        .expect("run wubi")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn layered_query_reports_priority_and_quarantines_a_corrupt_layer() {
    let personal = unique("personal");
    let industry = unique("industry");
    let base = unique("base");
    write_dictionary(&personal, &[("词典", "personal meaning")]);
    write_dictionary(
        &industry,
        &[("词典", "industry meaning"), ("学习", "industry study")],
    );
    write_dictionary(
        &base,
        &[("词典", "base meaning"), ("专业", "base major")],
    );

    let query = wubi(&[
        "mldict",
        "layered-query",
        "词典",
        "--personal",
        personal.to_str().expect("UTF-8 path"),
        "--industry",
        industry.to_str().expect("UTF-8 path"),
        "--base",
        base.to_str().expect("UTF-8 path"),
    ]);
    assert!(query.status.success(), "{}", text(&query.stderr));
    let stdout = text(&query.stdout);
    let first_line = stdout.lines().next().expect("one hit line");
    assert!(first_line.starts_with("personal\t1\t词典\tpersonal meaning"), "{stdout}");
    let stderr = text(&query.stderr);
    assert!(stderr.contains("layer personal: active"), "{stderr}");
    assert!(stderr.contains("layer industry: active"), "{stderr}");
    assert!(stderr.contains("layer base: active"), "{stderr}");
    #[cfg(windows)]
    assert!(stderr.contains("memory_mapped=true"), "{stderr}");

    let industry_only = wubi(&[
        "mldict",
        "layered-query",
        "学习",
        "--personal",
        personal.to_str().expect("UTF-8 path"),
        "--industry",
        industry.to_str().expect("UTF-8 path"),
        "--base",
        base.to_str().expect("UTF-8 path"),
    ]);
    assert!(industry_only.status.success(), "{}", text(&industry_only.stderr));
    assert!(
        text(&industry_only.stdout).starts_with("industry\t1\t学习\tindustry study"),
        "{}",
        text(&industry_only.stdout)
    );

    // Corrupt the personal layer; the command still succeeds from industry/base.
    fs::write(&personal, vec![0u8; 168]).expect("corrupt personal layer");
    let isolated = wubi(&[
        "mldict",
        "layered-query",
        "词典",
        "--personal",
        personal.to_str().expect("UTF-8 path"),
        "--industry",
        industry.to_str().expect("UTF-8 path"),
        "--base",
        base.to_str().expect("UTF-8 path"),
    ]);
    assert!(isolated.status.success(), "{}", text(&isolated.stderr));
    assert!(
        text(&isolated.stdout).starts_with("industry\t1\t词典\tindustry meaning"),
        "{}",
        text(&isolated.stdout)
    );
    let isolated_err = text(&isolated.stderr);
    assert!(isolated_err.contains("layer personal: failed:"), "{isolated_err}");
    assert!(isolated_err.contains("bad magic"), "{isolated_err}");

    let base_hit = wubi(&[
        "mldict",
        "layered-query",
        "专业",
        "--personal",
        personal.to_str().expect("UTF-8 path"),
        "--industry",
        industry.to_str().expect("UTF-8 path"),
        "--base",
        base.to_str().expect("UTF-8 path"),
    ]);
    assert!(base_hit.status.success(), "{}", text(&base_hit.stderr));
    assert!(
        text(&base_hit.stdout).starts_with("base\t1\t专业\tbase major"),
        "{}",
        text(&base_hit.stdout)
    );

    // A miss stays a successful, empty query.
    let miss = wubi(&[
        "mldict",
        "layered-query",
        "缺失",
        "--base",
        base.to_str().expect("UTF-8 path"),
    ]);
    assert!(miss.status.success(), "{}", text(&miss.stderr));
    assert!(text(&miss.stdout).is_empty());

    for path in [&personal, &industry, &base] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn layered_query_requires_a_word_and_at_least_one_layer() {
    let missing_word = wubi(&["mldict", "layered-query", "--base", "missing.mldict"]);
    assert!(!missing_word.status.success());
    assert!(
        text(&missing_word.stderr).contains("requires <chinese>"),
        "{}",
        text(&missing_word.stderr)
    );

    let missing_layer = wubi(&["mldict", "layered-query", "词典"]);
    assert!(!missing_layer.status.success());
    assert!(
        text(&missing_layer.stderr).contains("at least one of --personal, --industry, --base"),
        "{}",
        text(&missing_layer.stderr)
    );
}
