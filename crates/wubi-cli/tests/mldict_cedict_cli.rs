//! End-to-end tests for `wubi mldict build --format cedict`.
//!
//! Every input is a synthetic few-line sample; no external dictionary is read
//! or downloaded. Files live under `target/mldict-cedict-cli-tests`.

use std::fs::{self, File};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};
use wubi_lex::mldict::MAX_TSV_BYTES;

const SAMPLE_CEDICT: &str = "\u{feff}# CC-CEDICT (synthetic sample)\n\
#! version=1\n\
#! subversion=0\n\
#! entries=3\n\
#! date=2024-01-01\n\
詞 词 [ci2] /word; term/vocabulary/\n\
詞 词 [ci2] /phrase/\n\
詞典 词典 [ci2 dian3] /dictionary/\n";

fn test_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/mldict-cedict-cli-tests")
}

fn unique(name: &str) -> PathBuf {
    let dir = test_dir();
    fs::create_dir_all(&dir).expect("create test dir");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    dir.join(format!("{name}-{}-{stamp}", std::process::id()))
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
fn cli_cedict_build_query_export_and_no_overwrite() {
    let base = unique("cedict");
    let input = base.with_extension("cedict.u8");
    let mldict = base.with_extension("mldict");
    let exported = base.with_extension("out.tsv");
    for path in [&input, &mldict, &exported] {
        let _ = fs::remove_file(path);
    }
    fs::write(&input, SAMPLE_CEDICT).expect("write CC-CEDICT sample");
    let original = fs::read(&input).expect("read sample");

    let build = wubi(&[
        "mldict",
        "build",
        input.to_str().expect("UTF-8 path"),
        "--format",
        "cedict",
        "--out",
        mldict.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic CC-CEDICT sample",
        "--license",
        "CC0-1.0",
        "--license-version",
        "1.0",
    ]);
    assert!(build.status.success(), "build failed: {}", text(&build.stderr));
    assert!(text(&build.stdout).contains("2 entries, 4 senses"));
    let report = text(&build.stderr);
    assert!(report.contains("cedict: version 1.0"), "{report}");
    assert!(
        report.contains("header declares 3 entries, date 2024-01-01"),
        "{report}"
    );
    assert!(
        report.contains("parsed 3 data rows -> 2 entries, 4 senses"),
        "{report}"
    );
    assert!(report.contains("P2 incomplete"), "{report}");
    assert_eq!(fs::read(&input).expect("sample after build"), original);
    let binary = fs::read(&mldict).expect("read mldict");

    let verify = wubi(&["mldict", "verify", mldict.to_str().expect("UTF-8 path")]);
    assert!(verify.status.success(), "verify failed: {}", text(&verify.stderr));
    let verify_out = text(&verify.stdout);
    assert!(verify_out.contains("entries: 2"), "{verify_out}");
    assert!(verify_out.contains("senses: 4"), "{verify_out}");
    assert!(verify_out.contains("source: synthetic CC-CEDICT sample"));
    assert!(verify_out.contains("license: CC0-1.0 (1.0)"));
    assert!(
        verify_out.contains("coverage: wubi=0 pinyin=2 frequency=0 pos=0 ipa=0 examples=0"),
        "{verify_out}"
    );

    let query = wubi(&["mldict", "query", mldict.to_str().expect("UTF-8 path"), "词"]);
    assert!(query.status.success(), "query failed: {}", text(&query.stderr));
    let query_out = text(&query.stdout);
    let semicolon = query_out.find("word; term").expect("first sense");
    let vocabulary = query_out.find("vocabulary").expect("second sense");
    let phrase = query_out.find("phrase").expect("third sense");
    assert!(
        semicolon < vocabulary && vocabulary < phrase,
        "senses kept in file order: {query_out}"
    );
    assert!(query_out.contains("ci2"), "{query_out}");
    assert!(!query_out.contains("dictionary"), "exact query only: {query_out}");

    let export = wubi(&[
        "mldict",
        "export",
        mldict.to_str().expect("UTF-8 path"),
        "--out",
        exported.to_str().expect("UTF-8 path"),
    ]);
    assert!(export.status.success(), "export failed: {}", text(&export.stderr));
    let tsv = fs::read_to_string(&exported).expect("read TSV export");
    assert!(
        tsv.contains("词\tword; term\t\tci2\t\t\t\t\n"),
        "semicolon stays in one sense: {tsv}"
    );
    assert!(tsv.contains("词\tvocabulary\t\tci2\t\t\t\t\n"), "{tsv}");
    assert!(tsv.contains("词\tphrase\t\tci2\t\t\t\t\n"), "{tsv}");
    assert!(
        tsv.contains("词典\tdictionary\t\tci2 dian3\t\t\t\t\n"),
        "{tsv}"
    );

    let overwrite = wubi(&[
        "mldict",
        "build",
        input.to_str().expect("UTF-8 path"),
        "--format",
        "cedict",
        "--out",
        mldict.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic CC-CEDICT sample",
        "--license",
        "CC0-1.0",
    ]);
    assert!(!overwrite.status.success(), "overwrite must fail");
    assert!(
        text(&overwrite.stderr).contains("refusing to overwrite"),
        "{}",
        text(&overwrite.stderr)
    );
    assert_eq!(fs::read(&mldict).expect("mldict unchanged"), binary);
    assert_eq!(fs::read(&input).expect("sample unchanged"), original);

    for path in [&input, &mldict, &exported] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn cli_cedict_rejects_bad_lines_and_missing_metadata() {
    let base = unique("cedict-neg");
    let bad = base.with_extension("bad.u8");
    let bad_version = base.with_extension("bad-version.u8");
    let good = base.with_extension("good.u8");
    let out = base.with_extension("out.mldict");
    let missing_meta_out = base.with_extension("missing-meta.mldict");
    for path in [&bad, &bad_version, &good, &out, &missing_meta_out] {
        let _ = fs::remove_file(path);
    }

    fs::write(&bad, "#! version=1\n詞 词 /dictionary/\n").expect("bad line");
    let bad_build = wubi(&[
        "mldict",
        "build",
        bad.to_str().expect("UTF-8 path"),
        "--format",
        "cedict",
        "--out",
        out.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic",
        "--license",
        "CC0-1.0",
    ]);
    assert!(!bad_build.status.success());
    let bad_error = text(&bad_build.stderr);
    assert!(bad_error.contains("CEDICT line 2"), "{bad_error}");
    assert!(bad_error.contains("missing `[pinyin]`"), "{bad_error}");
    assert!(!out.exists(), "failed build must not leave a file");

    fs::write(&bad_version, "#! version=3\n词典 [ci2] /dictionary/\n").expect("bad version");
    let version_build = wubi(&[
        "mldict",
        "build",
        bad_version.to_str().expect("UTF-8 path"),
        "--format",
        "cedict",
        "--out",
        out.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic",
        "--license",
        "CC0-1.0",
    ]);
    assert!(!version_build.status.success());
    let version_error = text(&version_build.stderr);
    assert!(version_error.contains("CEDICT line 1"), "{version_error}");
    assert!(version_error.contains("unsupported version 3"), "{version_error}");
    assert!(!out.exists());

    fs::write(&good, SAMPLE_CEDICT).expect("good sample");
    let no_license = wubi(&[
        "mldict",
        "build",
        good.to_str().expect("UTF-8 path"),
        "--format",
        "cedict",
        "--out",
        missing_meta_out.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic",
    ]);
    assert!(!no_license.status.success());
    assert!(
        text(&no_license.stderr).contains("--license"),
        "{}",
        text(&no_license.stderr)
    );
    assert!(!missing_meta_out.exists());

    let no_source = wubi(&[
        "mldict",
        "build",
        good.to_str().expect("UTF-8 path"),
        "--format",
        "cedict",
        "--out",
        missing_meta_out.to_str().expect("UTF-8 path"),
        "--license",
        "CC0-1.0",
    ]);
    assert!(!no_source.status.success());
    assert!(
        text(&no_source.stderr).contains("--source"),
        "{}",
        text(&no_source.stderr)
    );
    assert!(!missing_meta_out.exists());

    for path in [&bad, &bad_version, &good, &out, &missing_meta_out] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn cli_cedict_rejects_files_over_the_limit_before_reading() {
    let base = unique("cedict-large");
    let input = base.with_extension("large.u8");
    let out = base.with_extension("out.mldict");
    for path in [&input, &out] {
        let _ = fs::remove_file(path);
    }
    let file = File::create(&input).expect("create sparse input");
    file.set_len(MAX_TSV_BYTES as u64 + 1)
        .expect("extend sparse input");
    drop(file);

    let build = wubi(&[
        "mldict",
        "build",
        input.to_str().expect("UTF-8 path"),
        "--format",
        "cedict",
        "--out",
        out.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic",
        "--license",
        "CC0-1.0",
    ]);
    assert!(!build.status.success());
    let error = text(&build.stderr);
    assert!(error.contains("CC-CEDICT input too large"), "{error}");
    assert!(!out.exists());

    for path in [&input, &out] {
        let _ = fs::remove_file(path);
    }
}
