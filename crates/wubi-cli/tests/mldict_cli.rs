//! End-to-end tests for the `wubi mldict` subcommands.
//!
//! All inputs and outputs live under `target/mldict-cli-tests`.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const SAMPLE_TSV: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\
词典\tdictionary\tn\tci dian\tynya\t1200\tˈdɪkʃənəri\tA dictionary lists words.\n\
词典\tword list\tn\tci dian\tynya\t80\tˈdɪkʃənəri\tThis word list is short.\n\
学习\tstudy\tv\txue xi\tipnu\t900\tˈstʌdi\tWe study offline.\n\
学习\tlearn\tv\txue xi\tipnu\t800\tˈlɜːn\tLearn one word a day.\n";

fn test_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/mldict-cli-tests")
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
fn cli_build_verify_query_export_roundtrip_and_no_overwrite() {
    let base = unique("roundtrip");
    let tsv = base.with_extension("tsv");
    let mldict = base.with_extension("mldict");
    let exported = base.with_extension("out.tsv");
    let _ = fs::remove_file(&tsv);
    let _ = fs::remove_file(&mldict);
    let _ = fs::remove_file(&exported);
    fs::write(&tsv, SAMPLE_TSV).expect("write TSV");

    let build = wubi(&[
        "mldict",
        "build",
        tsv.to_str().expect("UTF-8 path"),
        "--out",
        mldict.to_str().expect("UTF-8 path"),
        "--source",
        "hand-written test sample",
        "--license",
        "CC0-1.0",
        "--license-version",
        "1.0",
    ]);
    assert!(build.status.success(), "build failed: {}", text(&build.stderr));
    assert!(text(&build.stdout).contains("2 entries, 4 senses"));
    let binary = fs::read(&mldict).expect("read mldict");

    let verify = wubi(&["mldict", "verify", mldict.to_str().expect("UTF-8 path")]);
    assert!(verify.status.success(), "verify failed: {}", text(&verify.stderr));
    let verify_out = text(&verify.stdout);
    assert!(verify_out.contains("entries: 2"), "{verify_out}");
    assert!(verify_out.contains("senses: 4"), "{verify_out}");
    assert!(verify_out.contains("source: hand-written test sample"));
    assert!(verify_out.contains("license: CC0-1.0 (1.0)"));
    assert!(verify_out.contains("coverage: wubi=2 pinyin=2 frequency=2 pos=2 ipa=2 examples=2"));

    let query = wubi(&["mldict", "query", mldict.to_str().expect("UTF-8 path"), "词典"]);
    assert!(query.status.success(), "query failed: {}", text(&query.stderr));
    let query_out = text(&query.stdout);
    let first = query_out.find("dictionary").expect("first sense");
    let second = query_out.find("word list").expect("second sense");
    assert!(first < second, "senses kept in order: {query_out}");
    assert!(!query_out.contains("study"), "exact query only: {query_out}");

    let export = wubi(&[
        "mldict",
        "export",
        mldict.to_str().expect("UTF-8 path"),
        "--out",
        exported.to_str().expect("UTF-8 path"),
    ]);
    assert!(export.status.success(), "export failed: {}", text(&export.stderr));
    assert_eq!(fs::read_to_string(&exported).expect("read export"), SAMPLE_TSV);

    let overwrite = wubi(&[
        "mldict",
        "build",
        tsv.to_str().expect("UTF-8 path"),
        "--out",
        mldict.to_str().expect("UTF-8 path"),
        "--source",
        "hand-written test sample",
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

    let _ = fs::remove_file(tsv);
    let _ = fs::remove_file(mldict);
    let _ = fs::remove_file(exported);
}

#[test]
fn cli_rejects_bad_inputs_and_corrupt_files() {
    let base = unique("reject");
    let bad_tsv = base.with_extension("bad.tsv");
    let bad_mldict = base.with_extension("bad.mldict");
    let good_tsv = base.with_extension("good.tsv");
    let good_mldict = base.with_extension("good.mldict");
    let corrupt = base.with_extension("corrupt.mldict");
    let truncated = base.with_extension("truncated.mldict");
    let wrong_version = base.with_extension("v2.mldict");
    let existing = base.with_extension("existing.tsv");
    for path in [
        &bad_tsv,
        &bad_mldict,
        &good_tsv,
        &good_mldict,
        &corrupt,
        &truncated,
        &wrong_version,
        &existing,
    ] {
        let _ = fs::remove_file(path);
    }

    fs::write(&bad_tsv, b"zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\xff").expect("bad TSV");
    let build_bad = wubi(&[
        "mldict",
        "build",
        bad_tsv.to_str().expect("UTF-8 path"),
        "--out",
        bad_mldict.to_str().expect("UTF-8 path"),
        "--source",
        "sample",
        "--license",
        "CC0-1.0",
    ]);
    assert!(!build_bad.status.success());
    assert!(text(&build_bad.stderr).contains("invalid UTF-8"));
    assert!(!bad_mldict.exists(), "failed build must not leave a file");

    fs::write(&good_tsv, SAMPLE_TSV).expect("good TSV");
    let build_good = wubi(&[
        "mldict",
        "build",
        good_tsv.to_str().expect("UTF-8 path"),
        "--out",
        good_mldict.to_str().expect("UTF-8 path"),
        "--source",
        "sample",
        "--license",
        "CC0-1.0",
    ]);
    assert!(build_good.status.success(), "{}", text(&build_good.stderr));
    let bytes = fs::read(&good_mldict).expect("read mldict");

    let mut damaged = bytes.clone();
    let last = damaged.len() - 1;
    damaged[last] ^= 0xff;
    fs::write(&corrupt, &damaged).expect("write corrupt");
    let verify_corrupt = wubi(&["mldict", "verify", corrupt.to_str().expect("UTF-8 path")]);
    assert!(!verify_corrupt.status.success());
    assert!(text(&verify_corrupt.stderr).contains("hash mismatch"));

    fs::write(&truncated, &bytes[..160]).expect("write truncated");
    let verify_truncated = wubi(&["mldict", "verify", truncated.to_str().expect("UTF-8 path")]);
    assert!(!verify_truncated.status.success());
    assert!(text(&verify_truncated.stderr).contains("truncated"));

    let mut v2 = bytes.clone();
    v2[8..12].copy_from_slice(&2u32.to_le_bytes());
    fs::write(&wrong_version, &v2).expect("write v2");
    let verify_v2 = wubi(&["mldict", "verify", wrong_version.to_str().expect("UTF-8 path")]);
    assert!(!verify_v2.status.success());
    assert!(text(&verify_v2.stderr).contains("unsupported format version 2.0"));

    fs::write(&existing, "keep me").expect("existing TSV");
    let export_overwrite = wubi(&[
        "mldict",
        "export",
        good_mldict.to_str().expect("UTF-8 path"),
        "--out",
        existing.to_str().expect("UTF-8 path"),
    ]);
    assert!(!export_overwrite.status.success());
    assert!(text(&export_overwrite.stderr).contains("refusing to overwrite"));
    assert_eq!(fs::read_to_string(&existing).expect("existing unchanged"), "keep me");

    for path in [
        &bad_tsv,
        &bad_mldict,
        &good_tsv,
        &good_mldict,
        &corrupt,
        &truncated,
        &wrong_version,
        &existing,
    ] {
        let _ = fs::remove_file(path);
    }
}
