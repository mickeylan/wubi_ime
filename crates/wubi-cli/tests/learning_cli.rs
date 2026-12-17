//! End-to-end CLI tests for `wubi learning`. Every fixture lives under
//! `target/learning-cli-tests`; no APPDATA path is read or written.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Temp {
    dir: PathBuf,
}

impl Temp {
    fn new() -> Self {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/learning-cli-tests");
        fs::create_dir_all(&root).expect("create test root");
        loop {
            let dir = root.join(format!(
                "{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&dir) {
                Ok(()) => return Self { dir },
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("{error}"),
            }
        }
    }

    fn store(&self) -> PathBuf {
        self.dir.join("learning.json")
    }

    fn backup(&self) -> PathBuf {
        self.dir.join("learning.json.bak")
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn wubi(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_wubi"))
        .args(args)
        .output()
        .expect("spawn wubi")
}

fn learning(temp: &Temp, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_wubi"))
        .arg("learning")
        .arg("--store")
        .arg(temp.store())
        .args(args)
        .output()
        .expect("spawn wubi learning")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_ok(output: &Output) {
    assert!(
        output.status.success(),
        "expected success, got {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        stdout(output),
        stderr(output)
    );
}

fn assert_err(output: &Output) {
    assert_eq!(
        output.status.code(),
        Some(1),
        "expected exit code 1\nstdout:\n{}\nstderr:\n{}",
        stdout(output),
        stderr(output)
    );
}

fn field(line: &str, index: usize) -> &str {
    line.split('\t')
        .nth(index)
        .unwrap_or_else(|| panic!("no field {index} in {line:?}"))
}

fn row_for<'a>(text: &'a str, word: &str) -> &'a str {
    text.lines()
        .find(|line| field(line, 0) == word)
        .unwrap_or_else(|| panic!("no row for {word:?} in:\n{text}"))
}

fn stats_word_count(temp: &Temp) -> String {
    let output = learning(temp, &["stats"]);
    assert_ok(&output);
    let text = stdout(&output);
    text.lines()
        .find_map(|line| line.strip_prefix("words: "))
        .unwrap_or_else(|| panic!("no words stat in {text:?}"))
        .to_string()
}

#[test]
fn recording_is_off_by_default_and_sensitive_contexts_skip_without_writing() {
    let temp = Temp::new();

    let output = learning(&temp, &["record", "中国", "--now", "1000"]);
    assert_ok(&output);
    assert!(stdout(&output).contains("disabled"), "{}", stdout(&output));
    assert!(!temp.store().exists());
    assert!(!temp.backup().exists());

    let output = learning(
        &temp,
        &["record", "秘密", "--enabled", "true", "--password", "--now", "1000"],
    );
    assert_ok(&output);
    assert!(stdout(&output).contains("password"), "{}", stdout(&output));
    assert!(!temp.store().exists());

    let output = learning(
        &temp,
        &["record", "秘密", "--enabled", "true", "--excluded", "--now", "1000"],
    );
    assert_ok(&output);
    assert!(stdout(&output).contains("excluded"), "{}", stdout(&output));
    assert!(!temp.store().exists());
    assert!(!temp.backup().exists());

    let output = learning(
        &temp,
        &[
            "record",
            "中国",
            "--enabled",
            "true",
            "--source",
            "candidate",
            "--app",
            "chat",
            "--now",
            "1000",
        ],
    );
    assert_ok(&output);
    assert!(stdout(&output).contains("new word"), "{}", stdout(&output));
    assert!(temp.store().exists());

    let output = learning(
        &temp,
        &["record", "中国", "--enabled", "true", "--password", "--now", "2000"],
    );
    assert_ok(&output);
    let output = learning(
        &temp,
        &["record", "中国", "--enabled", "true", "--excluded", "--now", "3000"],
    );
    assert_ok(&output);

    let output = learning(&temp, &["list"]);
    assert_ok(&output);
    let text = stdout(&output);
    assert_eq!(field(row_for(&text, "中国"), 1), "1");
    assert!(row_for(&text, "中国").contains("source=candidate"));
    assert!(row_for(&text, "中国").contains("app=chat"));

    // A read-only list on an empty store does not create one.
    let empty = Temp::new();
    let output = learning(&empty, &["list"]);
    assert_ok(&output);
    assert!(stdout(&output).is_empty());
    assert!(!empty.store().exists());
}

#[test]
fn favorite_and_mastery_are_explicit_not_derived_from_exposures() {
    let temp = Temp::new();
    for now in ["100", "200", "300"] {
        assert_ok(&learning(
            &temp,
            &["record", "中国", "--enabled", "true", "--now", now],
        ));
    }

    let output = learning(&temp, &["list"]);
    assert_ok(&output);
    let text = stdout(&output);
    let row = row_for(&text, "中国");
    assert_eq!(field(row, 1), "3");
    assert!(row.contains("favorite=no"));
    assert!(row.contains("mastered=no"), "exposures must not imply mastery");

    let output = learning(&temp, &["favorite", "中国", "--on", "--now", "999"]);
    assert_ok(&output);
    assert!(stdout(&output).contains("on"));
    let output = learning(&temp, &["favorite", "中国", "--off"]);
    assert_ok(&output);
    assert!(stdout(&output).contains("off"));
    assert_ok(&learning(&temp, &["favorite", "中国", "--on"]));

    let output = learning(&temp, &["master", "中国", "--on", "--now", "999"]);
    assert_ok(&output);
    assert!(stdout(&output).contains("on"));
    let output = learning(&temp, &["master", "中国", "--off"]);
    assert_ok(&output);
    assert!(stdout(&output).contains("off"));
    assert_ok(&learning(&temp, &["master", "中国", "--on"]));

    let output = learning(&temp, &["list"]);
    assert_ok(&output);
    let text = stdout(&output);
    let row = row_for(&text, "中国");
    assert_eq!(field(row, 1), "3", "favorite/master must not count as exposure");
    assert!(row.contains("favorite=yes"));
    assert!(row.contains("mastered=yes"));

    assert_ok(&learning(
        &temp,
        &["record", "中国", "--enabled", "true", "--now", "400"],
    ));
    let output = learning(&temp, &["list"]);
    assert_ok(&output);
    let text = stdout(&output);
    let row = row_for(&text, "中国");
    assert_eq!(field(row, 1), "4");
    assert!(row.contains("mastered=yes"));
}

#[test]
fn search_sort_export_and_append_only_output() {
    let temp = Temp::new();
    assert_ok(&learning(
        &temp,
        &["record", "中国", "--enabled", "true", "--now", "100"],
    ));
    assert_ok(&learning(
        &temp,
        &["record", "中国人", "--enabled", "true", "--now", "300"],
    ));
    assert_ok(&learning(
        &temp,
        &["record", "人民", "--enabled", "true", "--now", "200"],
    ));
    assert_ok(&learning(
        &temp,
        &["record", "中国", "--enabled", "true", "--now", "400"],
    ));

    let output = learning(&temp, &["list", "--sort", "word"]);
    assert_ok(&output);
    let text = stdout(&output);
    let words: Vec<&str> = text.lines().map(|line| field(line, 0)).collect();
    assert_eq!(words, ["中国", "中国人", "人民"]);

    let output = learning(&temp, &["list", "--query", "中国"]);
    assert_ok(&output);
    let text = stdout(&output);
    let words: Vec<&str> = text.lines().map(|line| field(line, 0)).collect();
    assert_eq!(words, ["中国", "中国人"]);

    let output = learning(&temp, &["list", "--sort", "count"]);
    assert_ok(&output);
    let first = stdout(&output).lines().next().unwrap().to_string();
    assert_eq!(field(&first, 0), "中国");
    assert_eq!(field(&first, 1), "2");

    // `--now` is accepted and ignored for list.
    assert_ok(&learning(&temp, &["list", "--now", "0"]));

    assert_ok(&learning(&temp, &["favorite", "中国", "--on"]));
    assert_ok(&learning(&temp, &["master", "中国", "--on"]));
    assert_ok(&learning(
        &temp,
        &[
            "record", "零", "--enabled", "true", "--source", "gloss", "--app", "editor",
            "--now", "0",
        ],
    ));

    let output = learning(&temp, &["export"]);
    assert_ok(&output);
    let exported = stdout(&output);
    assert!(
        exported.starts_with(
            "word\tfirst_seen_utc\tlast_seen_utc\texposures\tfavorite\tmastered\tsource\n"
        ),
        "{exported}"
    );
    let zero = row_for(&exported, "零");
    assert_eq!(
        zero,
        "零\t1970-01-01 00:00:00 UTC\t1970-01-01 00:00:00 UTC\t1\tno\tno\tgloss"
    );
    let china = row_for(&exported, "中国");
    assert!(!china.contains("favorite=yes"), "TSV has bare values");
    assert!(china.contains("\tyes\tyes\t"), "{china}");
    assert!(!exported.contains("editor"), "app category must not be exported");

    let output = learning(&temp, &["export", "--out", "-"]);
    assert_ok(&output);
    assert_eq!(stdout(&output), exported);

    let existing = temp.dir.join("existing.tsv");
    fs::write(&existing, "keep").unwrap();
    let existing_arg = existing.to_string_lossy().into_owned();
    let output = learning(&temp, &["export", "--out", &existing_arg]);
    assert_err(&output);
    assert!(
        stderr(&output).contains("refusing to overwrite"),
        "{}",
        stderr(&output)
    );
    assert_eq!(fs::read_to_string(&existing).unwrap(), "keep");

    let created = temp.dir.join("export.tsv");
    let created_arg = created.to_string_lossy().into_owned();
    let output = learning(&temp, &["export", "--out", &created_arg]);
    assert_ok(&output);
    assert_eq!(fs::read_to_string(&created).unwrap(), exported);
}

#[test]
fn clear_by_word_time_and_all_confirmation() {
    let temp = Temp::new();
    assert_ok(&learning(
        &temp,
        &["record", "甲", "--enabled", "true", "--now", "100"],
    ));
    assert_ok(&learning(
        &temp,
        &["record", "乙", "--enabled", "true", "--now", "200"],
    ));
    assert_ok(&learning(
        &temp,
        &["record", "丙", "--enabled", "true", "--now", "300"],
    ));
    assert_ok(&learning(
        &temp,
        &["record", "甲", "--enabled", "true", "--now", "150"],
    ));
    assert!(temp.backup().exists(), "a second save should keep a backup");
    assert_eq!(stats_word_count(&temp), "3");

    let output = learning(&temp, &["clear", "--before", "200"]);
    assert_ok(&output);
    assert!(stdout(&output).contains("cleared 1"), "{}", stdout(&output));
    let output = learning(&temp, &["list", "--sort", "word"]);
    assert_ok(&output);
    let text = stdout(&output);
    let words: Vec<&str> = text.lines().map(|line| field(line, 0)).collect();
    assert_eq!(words, ["丙", "乙"]);
    assert_eq!(stats_word_count(&temp), "2");

    let output = learning(&temp, &["clear", "--word", "乙"]);
    assert_ok(&output);
    assert!(stdout(&output).contains("deleted"));
    let output = learning(&temp, &["clear", "--word", "乙"]);
    assert_ok(&output);
    assert!(stdout(&output).contains("not found"));
    assert_eq!(stats_word_count(&temp), "1");

    let output = learning(&temp, &["clear", "--all"]);
    assert_err(&output);
    assert!(stderr(&output).contains("--yes"), "{}", stderr(&output));
    assert!(temp.store().exists(), "unconfirmed clear must not delete data");

    let output = learning(&temp, &["clear", "--all", "--yes"]);
    assert_ok(&output);
    assert!(!temp.store().exists());
    assert!(!temp.backup().exists());
    assert_eq!(stats_word_count(&temp), "0");
    assert!(!temp.store().exists(), "stats must not recreate a cleared store");
}

#[test]
fn corrupt_main_recovers_from_backup_but_fails_safely_without_one() {
    let temp = Temp::new();
    assert_ok(&learning(
        &temp,
        &["record", "中国", "--enabled", "true", "--now", "100"],
    ));
    assert_ok(&learning(
        &temp,
        &["record", "中国", "--enabled", "true", "--now", "200"],
    ));
    assert!(temp.backup().exists());
    fs::write(temp.store(), b"not json").unwrap();

    let output = learning(&temp, &["list"]);
    assert_ok(&output);
    let text = stdout(&output);
    let row = row_for(&text, "中国");
    assert_eq!(field(row, 1), "1", "backup holds the previous revision");
    let repaired = fs::read_to_string(temp.store()).unwrap();
    assert!(repaired.contains("\"version\": 1"), "{repaired}");

    let broken = Temp::new();
    fs::write(broken.store(), b"not json").unwrap();
    let before = fs::read(broken.store()).unwrap();
    let output = learning(&broken, &["list"]);
    assert_err(&output);
    assert!(stderr(&output).contains("corrupt"), "{}", stderr(&output));
    assert_eq!(fs::read(broken.store()).unwrap(), before);
    assert!(!broken.backup().exists());
}

#[test]
fn invalid_arguments_exit_one_with_a_readable_message() {
    let temp = Temp::new();
    for (args, needle) in [
        (vec!["bogus"], "unknown learning command"),
        (vec!["record", "--enabled", "true"], "requires <word>"),
        (vec!["record", "x", "--source", "nope"], "unknown --source"),
        (vec!["record", "x", "--enabled", "maybe"], "invalid --enabled"),
        (vec!["record", "x", "--app", "desktop"], "unknown --app"),
        (vec!["list", "--sort", "sideways"], "unknown --sort"),
        (
            vec!["clear", "--all", "--yes", "--word", "x"],
            "exactly one",
        ),
        (vec!["clear", "--word", "x", "--yes"], "--yes"),
        (vec!["clear"], "exactly one"),
        (vec!["favorite", "x", "--on", "--off"], "either --on or --off"),
        (vec!["export", "--out"], "requires a value"),
    ] {
        let output = learning(&temp, &args);
        assert_err(&output);
        assert!(
            stderr(&output).contains(needle),
            "args {args:?}: expected {needle:?} in {:?}",
            stderr(&output)
        );
    }

    let output = wubi(&["learning", "stats"]);
    assert_err(&output);
    assert!(
        stderr(&output).contains("requires --store"),
        "{}",
        stderr(&output)
    );

    let output = learning(&temp, &["favorite", "缺失", "--on"]);
    assert_err(&output);
    assert!(stderr(&output).contains("no learning record"), "{}", stderr(&output));
}
