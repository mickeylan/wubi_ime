//! End-to-end tests for `wubi mldict inspect` and `wubi mldict restore`.
//!
//! All inputs and outputs live under `target/mldict-inspect-restore-tests`;
//! every test builds its own synthetic dictionary through the CLI.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const SAMPLE_TSV: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\
词典\tdictionary\tn\tci dian\tynya\t1200\tˈdɪkʃənəri\tA dictionary lists words.\n\
词典\tword list\tn\tci dian\tynya\t80\tˈdɪkʃənəri\tThis word list is short.\n\
学习\tstudy\tv\txue xi\tipnu\t900\tˈstʌdi\tWe study offline.\n\
学习\tlearn\tv\txue xi\tipnu\t800\tˈlɜːn\tLearn one word a day.\n";

const SAMPLE_V1: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\
词典\tdictionary\tn\tci dian\tynya\t1200\t\tA dictionary lists words.\n\
学习\tstudy\tv\txue xi\tipnu\t900\t\tWe study offline.\n";

const SAMPLE_V2: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n\
词典\tlexicon\tn\tci dian\tynya\t1200\t\tA dictionary lists words.\n\
学习\tstudy\tv\txue xi\tipnu\t900\t\tWe study offline.\n\
输入\tinput\tn\tshu ru\tlwty\t700\t\tType the input.\n";

fn test_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/mldict-inspect-restore-tests")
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

fn lock_path(target: &Path) -> PathBuf {
    PathBuf::from(format!("{}.lock", target.display()))
}

fn temp_prefix(path: &Path) -> String {
    format!(
        ".{}.tmp-",
        path.file_name().expect("file name").to_string_lossy()
    )
}

fn assert_no_leftovers(path: &Path) {
    assert!(
        !lock_path(path).exists(),
        "lock file was not cleaned up: {}",
        lock_path(path).display()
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

fn build(tsv: &Path, out: &Path, extra: &[&str]) {
    let mut args = vec![
        "mldict",
        "build",
        tsv.to_str().expect("UTF-8 path"),
        "--out",
        out.to_str().expect("UTF-8 path"),
        "--source",
        "synthetic inspect/restore test",
        "--license",
        "CC0-1.0",
        "--license-version",
        "1.0",
    ];
    args.extend_from_slice(extra);
    let output = wubi(&args);
    assert!(output.status.success(), "build failed: {}", text(&output.stderr));
}

fn update(tsv: &Path, target: &Path) {
    let output = wubi(&[
        "mldict",
        "import",
        tsv.to_str().expect("UTF-8 path"),
        "--out",
        target.to_str().expect("UTF-8 path"),
        "--mode",
        "update",
        "--source",
        "synthetic inspect/restore test",
        "--license",
        "CC0-1.0",
    ]);
    assert!(
        output.status.success(),
        "update failed: {}",
        text(&output.stderr)
    );
}

fn inspect(target: &Path) -> Output {
    wubi(&["mldict", "inspect", target.to_str().expect("UTF-8 path")])
}

fn restore(target: &Path) -> Output {
    wubi(&["mldict", "restore", target.to_str().expect("UTF-8 path")])
}

fn query(target: &Path, word: &str) -> String {
    let output = wubi(&["mldict", "query", target.to_str().expect("UTF-8 path"), word]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    text(&output.stdout)
}

#[test]
fn cli_inspect_reports_metadata_coverage_hashes_and_size() {
    let base = unique("inspect");
    let tsv = base.with_extension("tsv");
    let target = base.with_extension("mldict");
    let _ = fs::remove_file(&tsv);
    let _ = fs::remove_file(&target);
    fs::write(&tsv, SAMPLE_TSV).expect("write TSV");

    build(
        &tsv,
        &target,
        &[
            "--source-url",
            "https://example.invalid/dict",
            "--generated",
            "2026-12-17",
        ],
    );
    let before = fs::read(&target).expect("read mldict");

    let output = inspect(&target);
    assert!(output.status.success(), "inspect failed: {}", text(&output.stderr));
    let stdout = text(&output.stdout);
    let size = fs::metadata(&target).expect("metadata").len();
    for expected in [
        format!("size: {size} bytes"),
        "name: 未知".to_string(),
        "version: 1.0".to_string(),
        "license: CC0-1.0".to_string(),
        "license_version: 1.0".to_string(),
        "source: synthetic inspect/restore test".to_string(),
        "source_url: https://example.invalid/dict".to_string(),
        "generated: 2026-12-17".to_string(),
        "language: zh-Hans".to_string(),
        "entries: 2".to_string(),
        "senses: 4".to_string(),
        "coverage: wubi=2/2 (100.0%) pinyin=2/2 (100.0%) frequency=2/2 (100.0%) \
         pos=2/2 (100.0%) ipa=2/2 (100.0%) examples=2/2 (100.0%)"
            .to_string(),
    ] {
        assert!(stdout.contains(&expected), "missing {expected:?} in {stdout}");
    }
    assert!(
        stdout.contains("metadata_hash: 0x") && !stdout.contains("metadata_hash: 0x0000000000000000"),
        "metadata hash must be printed: {stdout}"
    );
    assert!(
        stdout.contains("body_hash: 0x") && !stdout.contains("body_hash: 0x0000000000000000"),
        "body hash must be printed: {stdout}"
    );
    assert_eq!(fs::read(&target).expect("read after inspect"), before);
    assert!(!backup_path(&target).exists(), "inspect must not create a backup");
    assert_no_leftovers(&target);

    let _ = fs::remove_file(&tsv);
    let _ = fs::remove_file(&target);
}

#[test]
fn cli_inspect_marks_absent_optional_fields_instead_of_guessing() {
    let base = unique("inspect-absent");
    let tsv = base.with_extension("tsv");
    let target = base.with_extension("mldict");
    let _ = fs::remove_file(&tsv);
    let _ = fs::remove_file(&target);
    fs::write(&tsv, SAMPLE_V1).expect("write TSV");

    build(&tsv, &target, &[]);
    let output = inspect(&target);
    assert!(output.status.success(), "inspect failed: {}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(stdout.contains("name: 未知"), "{stdout}");
    assert!(stdout.contains("source_url: 空"), "{stdout}");
    assert!(stdout.contains("generated: 空"), "{stdout}");
    // The sample leaves ipa and example empty; the ratio shows the real count.
    assert!(stdout.contains("ipa=0/2 (0.0%)"), "{stdout}");
    assert!(stdout.contains("examples=2/2 (100.0%)"), "{stdout}");

    let _ = fs::remove_file(&tsv);
    let _ = fs::remove_file(&target);
}

#[test]
fn cli_inspect_rejects_corrupt_and_foreign_files_without_modifying_them() {
    let base = unique("inspect-bad");
    let tsv = base.with_extension("tsv");
    let target = base.with_extension("mldict");
    let corrupt = base.with_extension("corrupt.mldict");
    let foreign = base.with_extension("foreign.mldict");
    for path in [&tsv, &target, &corrupt, &foreign] {
        let _ = fs::remove_file(path);
    }
    fs::write(&tsv, SAMPLE_V1).expect("write TSV");
    build(&tsv, &target, &[]);

    let bytes = fs::read(&target).expect("read mldict");
    let mut damaged = bytes.clone();
    let last = damaged.len() - 1;
    damaged[last] ^= 0xff;
    fs::write(&corrupt, &damaged).expect("write corrupt mldict");

    let corrupt_output = inspect(&corrupt);
    assert!(!corrupt_output.status.success(), "corrupt inspect must fail");
    assert!(
        text(&corrupt_output.stderr).contains("hash mismatch"),
        "{}",
        text(&corrupt_output.stderr)
    );
    assert_eq!(
        fs::read(&corrupt).expect("read corrupt after inspect"),
        damaged,
        "a failed inspect must not modify the file"
    );
    assert!(!backup_path(&corrupt).exists());
    assert_no_leftovers(&corrupt);

    let foreign_bytes = vec![b'x'; 256];
    fs::write(&foreign, &foreign_bytes).expect("write foreign file");
    let foreign_output = inspect(&foreign);
    assert!(!foreign_output.status.success(), "foreign inspect must fail");
    assert!(
        text(&foreign_output.stderr).contains("bad magic"),
        "{}",
        text(&foreign_output.stderr)
    );
    assert_eq!(
        fs::read(&foreign).expect("read foreign after inspect"),
        foreign_bytes
    );
    assert!(!backup_path(&foreign).exists());
    assert_no_leftovers(&foreign);

    for path in [&tsv, &target, &corrupt, &foreign] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn cli_restore_recovers_the_previous_version_and_keeps_it_queryable() {
    let base = unique("restore");
    let v1 = base.with_extension("v1.tsv");
    let v2 = base.with_extension("v2.tsv");
    let target = base.with_extension("mldict");
    let backup = backup_path(&target);
    for path in [&v1, &v2, &target, &backup] {
        let _ = fs::remove_file(path);
    }
    fs::write(&v1, SAMPLE_V1).expect("write v1 TSV");
    fs::write(&v2, SAMPLE_V2).expect("write v2 TSV");

    build(&v1, &target, &[]);
    update(&v2, &target);
    assert!(backup.exists(), "update must keep the previous version");
    let backup_bytes = fs::read(&backup).expect("read backup");
    let updated_bytes = fs::read(&target).expect("read updated target");
    assert_ne!(updated_bytes, backup_bytes);
    assert!(query(&target, "词典").contains("lexicon"));

    let output = restore(&target);
    assert!(output.status.success(), "restore failed: {}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(stdout.contains("restored "), "{stdout}");
    assert!(stdout.contains("2 entries, 2 senses"), "{stdout}");
    assert!(stdout.contains("replaced 3 entries, 3 senses"), "{stdout}");
    assert!(
        stdout.contains(&format!("backup: {} (unchanged)", backup.display())),
        "{stdout}"
    );
    assert_eq!(
        fs::read(&target).expect("read restored target"),
        backup_bytes,
        "restore must write exactly the backup bytes"
    );
    assert_eq!(
        fs::read(&backup).expect("read backup after restore"),
        backup_bytes,
        "restore must leave the backup untouched"
    );
    assert_no_leftovers(&target);

    // The restored snapshot can be queried and inspected again.
    let recovered = query(&target, "词典");
    assert!(recovered.contains("dictionary"), "{recovered}");
    assert!(!recovered.contains("lexicon"), "{recovered}");
    let inspect_output = inspect(&target);
    assert!(
        inspect_output.status.success(),
        "inspect after restore failed: {}",
        text(&inspect_output.stderr)
    );
    assert!(text(&inspect_output.stdout).contains("entries: 2"));

    for path in [&v1, &v2, &target, &backup] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn cli_restore_fails_safely_without_a_valid_backup() {
    let base = unique("restore-bad");
    let tsv = base.with_extension("tsv");
    let target = base.with_extension("mldict");
    let backup = backup_path(&target);
    for path in [&tsv, &target, &backup] {
        let _ = fs::remove_file(path);
    }
    fs::write(&tsv, SAMPLE_V1).expect("write TSV");
    build(&tsv, &target, &[]);
    let before = fs::read(&target).expect("read target");

    let missing = restore(&target);
    assert!(!missing.status.success(), "restore without .bak must fail");
    let missing_error = text(&missing.stderr);
    assert!(missing_error.contains("restore failed"), "{missing_error}");
    assert!(missing_error.contains("does not exist"), "{missing_error}");
    assert_eq!(fs::read(&target).expect("read target after failure"), before);
    assert!(!backup.exists(), "a failed restore must not create a backup");
    assert_no_leftovers(&target);

    fs::write(&backup, b"not a dictionary backup").expect("write corrupt backup");
    let corrupt = restore(&target);
    assert!(!corrupt.status.success(), "restore with a corrupt .bak must fail");
    let corrupt_error = text(&corrupt.stderr);
    assert!(corrupt_error.contains("restore failed"), "{corrupt_error}");
    assert!(
        corrupt_error.contains("backup is not a valid .mldict file"),
        "{corrupt_error}"
    );
    assert_eq!(fs::read(&target).expect("read target after failure"), before);
    assert_eq!(
        fs::read(&backup).expect("read corrupt backup after failure"),
        b"not a dictionary backup",
        "a failed restore must not rewrite the backup"
    );
    assert_no_leftovers(&target);

    for path in [&tsv, &target, &backup] {
        let _ = fs::remove_file(path);
    }
}

#[test]
fn cli_restore_refuses_an_invalid_target_or_directory() {
    let base = unique("restore-target");
    let v1 = base.with_extension("v1.tsv");
    let v2 = base.with_extension("v2.tsv");
    let target = base.with_extension("mldict");
    let backup = backup_path(&target);
    let dir_target = base.with_extension("dir");
    let dir_backup = backup_path(&dir_target);
    for path in [&v1, &v2, &target, &backup, &dir_backup] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir(&dir_target);
    fs::write(&v1, SAMPLE_V1).expect("write v1 TSV");
    fs::write(&v2, SAMPLE_V2).expect("write v2 TSV");

    // A valid backup must not replace a target that is not a valid .mldict.
    build(&v1, &target, &[]);
    update(&v2, &target);
    let backup_bytes = fs::read(&backup).expect("read backup");
    fs::write(&target, b"corrupted target bytes").expect("corrupt target");
    let invalid = restore(&target);
    assert!(!invalid.status.success(), "restore must refuse an invalid target");
    assert!(
        text(&invalid.stderr).contains("existing target is not a valid .mldict file"),
        "{}",
        text(&invalid.stderr)
    );
    assert_eq!(
        fs::read(&target).expect("read target after refusal"),
        b"corrupted target bytes"
    );
    assert_eq!(fs::read(&backup).expect("read backup after refusal"), backup_bytes);
    assert_no_leftovers(&target);

    // A directory target is refused even when the backup is valid.
    fs::create_dir(&dir_target).expect("create directory target");
    fs::write(&dir_backup, &backup_bytes).expect("write valid backup for directory");
    let directory = restore(&dir_target);
    assert!(!directory.status.success(), "restore must refuse a directory");
    assert!(
        text(&directory.stderr).contains("non-regular file"),
        "{}",
        text(&directory.stderr)
    );
    assert!(dir_target.is_dir(), "the directory target must survive");
    assert_eq!(
        fs::read(&dir_backup).expect("read backup after refusal"),
        backup_bytes
    );
    assert_no_leftovers(&dir_target);

    for path in [&v1, &v2, &target, &backup, &dir_backup] {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir(&dir_target);
}
