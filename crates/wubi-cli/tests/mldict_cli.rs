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

const SAMPLE_CSV: &str = "zh,en,pos,pinyin,wubi,frequency,ipa,example\n\
词典,\"dictionary, abridged\",n,ci dian,ynya,1200,,\"A \"\"dictionary\"\" lists words.\"\n\
学习,study,v,xue xi,ipnu,900,,We study offline.\n";

const SAMPLE_TXT: &str = "# synthetic TXT\n\
词典\tdictionary\n\
学习\tstudy\txue xi\tipnu\t900\n";

const BILINGUAL_TSV: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\
词典\tdictionary\tn\tci dian\t\t\t\tA dictionary lists words.\n\
学习\tstudy\tv\txue xi\t\t\t\tWe study offline.\n";

const RIME_WUBI: &str = "---\n\
name: wubi86\n\
columns:\n  - text\n  - code\n  - weight\n\
import_tables:\n  - ../never-read\n\
...\n\
词典\tynma\t1200\n\
学习\tipnu\t900\n\
未收录\tabcd\t10\n";

#[test]
fn cli_builds_csv_and_txt_and_exports_them() {
    let base = unique("formats");
    let csv = base.with_extension("csv");
    let txt = base.with_extension("txt");
    let csv_mldict = base.with_extension("csv.mldict");
    let txt_mldict = base.with_extension("txt.mldict");
    let csv_out = base.with_extension("roundtrip.csv");
    let txt_out = base.with_extension("roundtrip.txt");
    let tsv_out = base.with_extension("roundtrip.tsv");
    for path in [&csv, &txt, &csv_mldict, &txt_mldict, &csv_out, &txt_out, &tsv_out] {
        let _ = fs::remove_file(path);
    }
    fs::write(&csv, SAMPLE_CSV).expect("write CSV");
    fs::write(&txt, SAMPLE_TXT).expect("write TXT");

    let build_csv = wubi(&[
        "mldict",
        "build",
        csv.to_str().expect("UTF-8 path"),
        "--format",
        "csv",
        "--out",
        csv_mldict.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic CSV",
        "--license",
        "CC0-1.0",
    ]);
    assert!(build_csv.status.success(), "{}", text(&build_csv.stderr));
    assert!(text(&build_csv.stdout).contains("2 entries, 2 senses"));
    let export_tsv = wubi(&[
        "mldict",
        "export",
        csv_mldict.to_str().expect("UTF-8 path"),
        "--out",
        tsv_out.to_str().expect("UTF-8 path"),
    ]);
    assert!(export_tsv.status.success(), "{}", text(&export_tsv.stderr));
    let tsv = fs::read_to_string(&tsv_out).expect("read TSV");
    assert!(tsv.contains("dictionary, abridged"), "{tsv}");
    assert!(tsv.contains("A \"dictionary\" lists words."), "{tsv}");

    let export_csv = wubi(&[
        "mldict",
        "export",
        csv_mldict.to_str().expect("UTF-8 path"),
        "--format",
        "csv",
        "--out",
        csv_out.to_str().expect("UTF-8 path"),
    ]);
    assert!(export_csv.status.success(), "{}", text(&export_csv.stderr));
    let exported_csv = fs::read_to_string(&csv_out).expect("read CSV export");
    assert!(exported_csv.starts_with("zh,en,pos,pinyin,wubi,frequency,ipa,example\n"));
    assert!(exported_csv.contains("\"dictionary, abridged\""));
    assert!(exported_csv.contains("\"A \"\"dictionary\"\" lists words.\""));

    let build_txt = wubi(&[
        "mldict",
        "build",
        txt.to_str().expect("UTF-8 path"),
        "--format",
        "txt",
        "--out",
        txt_mldict.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic TXT",
        "--license",
        "CC0-1.0",
    ]);
    assert!(build_txt.status.success(), "{}", text(&build_txt.stderr));
    let export_txt = wubi(&[
        "mldict",
        "export",
        txt_mldict.to_str().expect("UTF-8 path"),
        "--format",
        "txt",
        "--out",
        txt_out.to_str().expect("UTF-8 path"),
    ]);
    assert!(export_txt.status.success(), "{}", text(&export_txt.stderr));
    assert_eq!(
        fs::read_to_string(&txt_out).expect("read TXT export"),
        "词典\tdictionary\t\t\t\n学习\tstudy\txue xi\tipnu\t900\n"
    );

    let overwrite = wubi(&[
        "mldict",
        "build",
        csv.to_str().expect("UTF-8 path"),
        "--format",
        "csv",
        "--out",
        csv_mldict.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic CSV",
        "--license",
        "CC0-1.0",
    ]);
    assert!(!overwrite.status.success());
    assert!(text(&overwrite.stderr).contains("refusing to overwrite"));

    let _ = fs::remove_file(&csv);
    let _ = fs::remove_file(&txt);
    let _ = fs::remove_file(&csv_mldict);
    let _ = fs::remove_file(&txt_mldict);
    let _ = fs::remove_file(&csv_out);
    let _ = fs::remove_file(&txt_out);
    let _ = fs::remove_file(&tsv_out);
}

#[test]
fn cli_rejects_malformed_csv_and_txt_with_line_numbers() {
    let base = unique("badformats");
    let bad_csv = base.with_extension("bad.csv");
    let bad_txt = base.with_extension("bad.txt");
    let csv_out = base.with_extension("bad.csv.mldict");
    let txt_out = base.with_extension("bad.txt.mldict");
    for path in [&bad_csv, &bad_txt, &csv_out, &txt_out] {
        let _ = fs::remove_file(path);
    }
    fs::write(
        &bad_csv,
        "zh,en,pos,pinyin,wubi,frequency,ipa,example\n词典,\"unterminated\n",
    )
    .expect("bad CSV");
    let csv_build = wubi(&[
        "mldict",
        "build",
        bad_csv.to_str().expect("UTF-8 path"),
        "--format",
        "csv",
        "--out",
        csv_out.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic",
        "--license",
        "CC0-1.0",
    ]);
    assert!(!csv_build.status.success());
    let csv_error = text(&csv_build.stderr);
    assert!(csv_error.contains("CSV line 2"), "{csv_error}");
    assert!(csv_error.contains("unterminated"), "{csv_error}");
    assert!(!csv_out.exists());

    fs::write(&bad_txt, "词典\n").expect("bad TXT");
    let txt_build = wubi(&[
        "mldict",
        "build",
        bad_txt.to_str().expect("UTF-8 path"),
        "--format",
        "txt",
        "--out",
        txt_out.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic",
        "--license",
        "CC0-1.0",
    ]);
    assert!(!txt_build.status.success());
    let txt_error = text(&txt_build.stderr);
    assert!(txt_error.contains("TXT line 1"), "{txt_error}");
    assert!(txt_error.contains("2 to 5"), "{txt_error}");
    assert!(!txt_out.exists());

    let _ = fs::remove_file(&bad_csv);
    let _ = fs::remove_file(&bad_txt);
}

#[test]
fn cli_builds_rime_with_bilingual_and_projects_yaml_and_rime() {
    let base = unique("rime");
    let bilingual = base.with_extension("bilingual.tsv");
    let rime = base.with_extension("dict.yaml");
    let mldict = base.with_extension("mldict");
    let exported_yaml = base.with_extension("yaml");
    let exported_rime = base.with_extension("out.dict.yaml");
    let roundtrip = base.with_extension("roundtrip.mldict");
    for path in [
        &bilingual,
        &rime,
        &mldict,
        &exported_yaml,
        &exported_rime,
        &roundtrip,
    ] {
        let _ = fs::remove_file(path);
    }
    fs::write(&bilingual, BILINGUAL_TSV).expect("bilingual TSV");
    fs::write(&rime, RIME_WUBI).expect("Rime dictionary");

    let build = wubi(&[
        "mldict",
        "build",
        rime.to_str().expect("UTF-8 path"),
        "--format",
        "rime",
        "--rime-code",
        "wubi",
        "--bilingual",
        bilingual.to_str().expect("UTF-8 path"),
        "--out",
        mldict.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic Rime",
        "--license",
        "CC0-1.0",
    ]);
    assert!(build.status.success(), "{}", text(&build.stderr));
    let report = text(&build.stderr);
    assert!(report.contains("rime: 2 matched, 1 without English"), "{report}");
    assert!(report.contains("import_tables"), "{report}");
    assert!(report.contains("未收录"), "{report}");

    let verify = wubi(&["mldict", "verify", mldict.to_str().expect("UTF-8 path")]);
    assert!(verify.status.success(), "{}", text(&verify.stderr));
    assert!(text(&verify.stdout).contains("coverage: wubi=2"));

    let query = wubi(&["mldict", "query", mldict.to_str().expect("UTF-8 path"), "词典"]);
    assert!(query.status.success(), "{}", text(&query.stderr));
    let query_out = text(&query.stdout);
    assert!(query_out.contains("ynma"), "{query_out}");
    assert!(query_out.contains("1200"), "{query_out}");

    let export_yaml = wubi(&[
        "mldict",
        "export",
        mldict.to_str().expect("UTF-8 path"),
        "--format",
        "yaml",
        "--out",
        exported_yaml.to_str().expect("UTF-8 path"),
    ]);
    assert!(export_yaml.status.success(), "{}", text(&export_yaml.stderr));
    assert!(text(&export_yaml.stderr).contains("keeps only wubi code + word"));
    let yaml = fs::read_to_string(&exported_yaml).expect("read YAML");
    assert!(yaml.contains("ynma: [词典]"), "{yaml}");
    assert!(yaml.contains("ipnu: [学习]"), "{yaml}");
    let table_query = wubi(&[
        "query",
        "ynma",
        "--yaml",
        exported_yaml.to_str().expect("UTF-8 path"),
    ]);
    assert!(table_query.status.success(), "{}", text(&table_query.stderr));
    assert!(text(&table_query.stdout).contains("词典"), "{}", text(&table_query.stdout));

    let export_rime = wubi(&[
        "mldict",
        "export",
        mldict.to_str().expect("UTF-8 path"),
        "--format",
        "rime",
        "--rime-code",
        "wubi",
        "--name",
        "cli-test",
        "--out",
        exported_rime.to_str().expect("UTF-8 path"),
    ]);
    assert!(export_rime.status.success(), "{}", text(&export_rime.stderr));
    assert!(text(&export_rime.stderr).contains("wubi code + weight"));
    let projected = fs::read_to_string(&exported_rime).expect("read Rime export");
    assert!(projected.contains("name: cli-test"), "{projected}");
    assert!(projected.contains("columns:\n  - text\n  - code\n  - weight"));
    assert!(!projected.contains("import_tables"));
    assert!(projected.contains("词典\tynma\t1200"), "{projected}");

    let rebuild = wubi(&[
        "mldict",
        "build",
        exported_rime.to_str().expect("UTF-8 path"),
        "--format",
        "rime",
        "--rime-code",
        "wubi",
        "--bilingual",
        bilingual.to_str().expect("UTF-8 path"),
        "--out",
        roundtrip.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic Rime roundtrip",
        "--license",
        "CC0-1.0",
    ]);
    assert!(rebuild.status.success(), "{}", text(&rebuild.stderr));
    let verify_roundtrip = wubi(&[
        "mldict",
        "verify",
        roundtrip.to_str().expect("UTF-8 path"),
    ]);
    assert!(verify_roundtrip.status.success(), "{}", text(&verify_roundtrip.stderr));
    assert!(text(&verify_roundtrip.stdout).contains("coverage: wubi=2"));

    let overwrite = wubi(&[
        "mldict",
        "export",
        mldict.to_str().expect("UTF-8 path"),
        "--format",
        "yaml",
        "--out",
        exported_yaml.to_str().expect("UTF-8 path"),
    ]);
    assert!(!overwrite.status.success());
    assert!(text(&overwrite.stderr).contains("refusing to overwrite"));

    for path in [
        &bilingual,
        &rime,
        &mldict,
        &exported_yaml,
        &exported_rime,
        &roundtrip,
    ] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn cli_rime_requires_explicit_code_and_bilingual_and_reports_bad_weight() {
    let base = unique("rime-neg");
    let bilingual = base.with_extension("bilingual.tsv");
    let rime = base.with_extension("dict.yaml");
    let bad_weight = base.with_extension("bad-weight.dict.yaml");
    let mldict = base.with_extension("mldict");
    let bad_out = base.with_extension("bad.mldict");
    for path in [&bilingual, &rime, &bad_weight, &mldict, &bad_out] {
        let _ = fs::remove_file(path);
    }
    fs::write(&bilingual, BILINGUAL_TSV).expect("bilingual TSV");
    fs::write(&rime, RIME_WUBI).expect("Rime dictionary");

    let no_code = wubi(&[
        "mldict",
        "build",
        rime.to_str().expect("UTF-8 path"),
        "--format",
        "rime",
        "--bilingual",
        bilingual.to_str().expect("UTF-8 path"),
        "--out",
        mldict.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic",
        "--license",
        "CC0-1.0",
    ]);
    assert!(!no_code.status.success());
    assert!(text(&no_code.stderr).contains("requires --rime-code"));

    let no_bilingual = wubi(&[
        "mldict",
        "build",
        rime.to_str().expect("UTF-8 path"),
        "--format",
        "rime",
        "--rime-code",
        "wubi",
        "--out",
        mldict.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic",
        "--license",
        "CC0-1.0",
    ]);
    assert!(!no_bilingual.status.success());
    assert!(text(&no_bilingual.stderr).contains("carry no English"));

    fs::write(
        &bad_weight,
        "---\ncolumns: [text, code, weight]\n...\n词典\tynma\tmany\n",
    )
    .expect("bad weight");
    let bad = wubi(&[
        "mldict",
        "build",
        bad_weight.to_str().expect("UTF-8 path"),
        "--format",
        "rime",
        "--rime-code",
        "wubi",
        "--bilingual",
        bilingual.to_str().expect("UTF-8 path"),
        "--out",
        bad_out.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic",
        "--license",
        "CC0-1.0",
    ]);
    assert!(!bad.status.success());
    let bad_error = text(&bad.stderr);
    assert!(bad_error.contains("Rime line 4"), "{bad_error}");
    assert!(bad_error.contains("weight"), "{bad_error}");
    assert!(!bad_out.exists());

    for path in [&bilingual, &rime, &bad_weight, &mldict, &bad_out] {
        let _ = fs::remove_file(path);
    }
}
