//! End-to-end tests for `wubi mldict import`.
//!
//! All inputs and outputs live under `target/mldict-import-cli-tests`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const HEADER: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n";
const SAMPLE_V1: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\
词典\tdictionary\tn\tci dian\tynya\t1200\t\tA dictionary lists words.\n\
学习\tstudy\tv\txue xi\tipnu\t900\t\tWe study offline.\n";
const SAMPLE_V2: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\
词典\tlexicon\tn\tci dian\tynya\t1200\t\tA dictionary lists words.\n\
学习\tstudy\tv\txue xi\tipnu\t900\t\tWe study offline.\n\
输入\tinput\tn\tshu ru\tlwty\t700\t\tType the input.\n";

fn test_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/mldict-import-cli-tests")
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

fn backup_path(target: &Path) -> PathBuf {
    PathBuf::from(format!("{}.bak", target.display()))
}

fn temp_prefix(path: &Path) -> String {
    format!(
        ".{}.tmp-",
        path.file_name().expect("file name").to_string_lossy()
    )
}

fn assert_no_leftovers(path: &Path) {
    let lock = PathBuf::from(format!("{}.lock", path.display()));
    assert!(
        !lock.exists(),
        "lock file was not cleaned up: {}",
        lock.display()
    );
    let prefix = temp_prefix(path);
    let parent = path.parent().expect("test path has a parent");
    let leftovers: Vec<String> = fs::read_dir(parent)
        .expect("read test dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with(&prefix))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temporary files were not cleaned up: {leftovers:?}"
    );
}

fn cleanup(paths: &[&Path]) {
    for path in paths {
        let _ = fs::remove_file(path);
    }
}

fn query(entry: &Path, word: &str) -> String {
    let output = wubi(&["mldict", "query", entry.to_str().expect("UTF-8 path"), word]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    text(&output.stdout)
}

#[test]
fn cli_import_creates_updates_and_copies_a_compiled_dictionary() {
    let base = unique("import");
    let v1 = base.with_extension("v1.tsv");
    let v2 = base.with_extension("v2.tsv");
    let target = base.with_extension("mldict");
    let copy = base.with_extension("copy.mldict");
    let backup = backup_path(&target);
    cleanup(&[&v1, &v2, &target, &copy, &backup]);
    fs::write(&v1, SAMPLE_V1).expect("write v1 TSV");

    let create = wubi(&[
        "mldict",
        "import",
        v1.to_str().expect("UTF-8 path"),
        "--out",
        target.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic import",
        "--license",
        "CC0-1.0",
        "--generated",
        "2026-12-17",
    ]);
    assert!(create.status.success(), "{}", text(&create.stderr));
    let create_out = text(&create.stdout);
    assert!(create_out.contains("created "), "{create_out}");
    assert!(create_out.contains("2 entries, 2 senses"), "{create_out}");
    assert!(create_out.contains("(tsv source,"), "{create_out}");
    let create_err = text(&create.stderr);
    for stage in [
        "import: reading ",
        "import: parsing ",
        "import: writing ",
        "import: committing ",
    ] {
        assert!(
            create_err.contains(stage),
            "missing {stage:?} in {create_err}"
        );
    }
    assert!(create_err.contains("100%"), "{create_err}");
    assert!(query(&target, "词典").contains("dictionary"));
    let created_bytes = fs::read(&target).expect("read created target");
    assert!(!backup.exists());
    assert_no_leftovers(&target);

    // A compiled source needs no metadata and skips the text stages.
    let compiled = wubi(&[
        "mldict",
        "import",
        target.to_str().expect("UTF-8 path"),
        "--out",
        copy.to_str().expect("UTF-8 path"),
        "--format",
        "mldict",
    ]);
    assert!(compiled.status.success(), "{}", text(&compiled.stderr));
    let compiled_out = text(&compiled.stdout);
    assert!(compiled_out.contains("created "), "{compiled_out}");
    assert!(compiled_out.contains("(mldict source,"), "{compiled_out}");
    let compiled_err = text(&compiled.stderr);
    assert!(compiled_err.contains("import: reading "), "{compiled_err}");
    assert!(
        compiled_err.contains("import: committing "),
        "{compiled_err}"
    );
    assert!(!compiled_err.contains("import: parsing "), "{compiled_err}");
    assert_eq!(fs::read(&copy).expect("read copy"), created_bytes);
    assert_no_leftovers(&copy);

    fs::write(&v2, SAMPLE_V2).expect("write v2 TSV");
    let update = wubi(&[
        "mldict",
        "import",
        v2.to_str().expect("UTF-8 path"),
        "--out",
        target.to_str().expect("UTF-8 path"),
        "--mode",
        "update",
        "--source",
        "synthetic import",
        "--license",
        "CC0-1.0",
    ]);
    assert!(update.status.success(), "{}", text(&update.stderr));
    let update_out = text(&update.stdout);
    assert!(update_out.contains("updated "), "{update_out}");
    assert!(update_out.contains("3 entries, 3 senses"), "{update_out}");
    assert!(
        update_out.contains("previous 2 entries, 2 senses"),
        "{update_out}"
    );
    assert!(
        update_out.contains(&format!("backup {}", backup.display())),
        "{update_out}"
    );
    assert!(backup.exists(), "update must keep the previous bytes");
    assert!(query(&target, "词典").contains("lexicon"));
    assert!(query(&target, "输入").contains("input"));
    assert!(query(&backup, "词典").contains("dictionary"));
    assert!(!query(&backup, "词典").contains("lexicon"));
    assert_no_leftovers(&target);

    // create (the default mode) must refuse an existing target unchanged.
    let replaced_bytes = fs::read(&target).expect("read target before create");
    let create_again = wubi(&[
        "mldict",
        "import",
        v2.to_str().expect("UTF-8 path"),
        "--out",
        target.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic import",
        "--license",
        "CC0-1.0",
    ]);
    assert!(!create_again.status.success(), "create must not overwrite");
    let error = text(&create_again.stderr);
    assert!(error.contains("import failed at committing"), "{error}");
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(
        fs::read(&target).expect("read target after refusal"),
        replaced_bytes
    );
    assert_no_leftovers(&target);

    cleanup(&[&v1, &v2, &target, &copy, &backup]);
}

#[test]
fn cli_import_rejects_malformed_quoted_csv_without_touching_the_target() {
    let base = unique("import-bad");
    let seed = base.with_extension("seed.tsv");
    let bad = base.with_extension("bad.csv");
    let target = base.with_extension("mldict");
    let fresh = base.with_extension("fresh.mldict");
    let backup = backup_path(&target);
    cleanup(&[&seed, &bad, &target, &fresh, &backup]);
    fs::write(&seed, SAMPLE_V1).expect("write seed TSV");
    fs::write(&bad, format!("{HEADER}词典,\"unterminated\n")).expect("write malformed CSV");

    let seeded = wubi(&[
        "mldict",
        "import",
        seed.to_str().expect("UTF-8 path"),
        "--out",
        target.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic import",
        "--license",
        "CC0-1.0",
    ]);
    assert!(seeded.status.success(), "{}", text(&seeded.stderr));
    let before = fs::read(&target).expect("read seeded target");

    let update = wubi(&[
        "mldict",
        "import",
        bad.to_str().expect("UTF-8 path"),
        "--format",
        "csv",
        "--mode",
        "update",
        "--out",
        target.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic import",
        "--license",
        "CC0-1.0",
    ]);
    assert!(!update.status.success(), "malformed CSV must fail");
    let error = text(&update.stderr);
    assert!(error.contains("import failed at parsing"), "{error}");
    assert!(error.contains("CSV line 2"), "{error}");
    assert!(error.contains("unterminated"), "{error}");
    assert_eq!(fs::read(&target).expect("read target"), before);
    assert!(!backup.exists(), "a failed update must not write a backup");
    assert_no_leftovers(&target);
    assert!(query(&target, "词典").contains("dictionary"));

    // The same rejected input must not create a new target either.
    let create = wubi(&[
        "mldict",
        "import",
        bad.to_str().expect("UTF-8 path"),
        "--format",
        "csv",
        "--out",
        fresh.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic import",
        "--license",
        "CC0-1.0",
    ]);
    assert!(
        !create.status.success(),
        "malformed CSV must not create a target"
    );
    let create_error = text(&create.stderr);
    assert!(
        create_error.contains("import failed at parsing"),
        "{create_error}"
    );
    assert!(!fresh.exists(), "a failed create must leave no target");
    assert_no_leftovers(&fresh);

    cleanup(&[&seed, &bad, &target, &fresh, &backup]);
}
