//! `wubi` command line tool: YAML code-table stats/query/dump, `imscwubi`
//! import, and a session simulator.
//!
//! The maintained code table format is YAML (`--yaml`); the Microsoft
//! `imscwubi` `.lex` format is supported read-only (`--lex`) for comparison
//! and for `import-lex`.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use wubi_ime_core::{EnterAction, Session, Settings};
use wubi_lex::mldict::{
    write_text_new, Dictionary, InputFormat, Metadata, OutputFormat, RimeCode, FORMAT_MAJOR,
    FORMAT_MINOR,
};
use wubi_lex::mldict_import::{
    ImportEvent, ImportFormat, ImportJob, ImportOutcome, ImportProgress, ImportRequest,
    ImportSummary,
};
use wubi_lex::learning::{
    escape_tsv_field, format_utc, AppCategory, LearningStore, RecordOutcome, RecordRequest,
    SortOrder, SourceType,
};
use wubi_lex::mldict_layered::{LayerState, LayeredDictionary, MappedDictionary};
use wubi_lex::mldict_store::{DictionaryFile, UpdateKind, WriteMode};
use wubi_lex::Lexicon;

const DEFAULT_NEW: &str = r"C:\Windows\InputMethod\CHS\ChsWubiNew.lex";
const DEFAULT_OLD: &str = r"C:\Windows\InputMethod\CHS\ChsWubi.lex";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::from(1)
        }
    }
}

fn usage() -> &'static str {
    "usage:
  wubi query <code> [--yaml PATH | --lex PATH] [--exact] [--limit N]
  wubi stats [--yaml PATH | --lex PATH]
  wubi dump <bucket> [--yaml PATH | --lex PATH] [--limit N]
  wubi sim <step>... [--yaml PATH | --lex PATH] [--max-candidates N] [--no-auto-finalize] [--enter raw|top]
  wubi import-lex <file.lex> [--out FILE]
  wubi learning --store PATH record <word> [--source lookup|candidate|gloss|favorite]
                    [--app office|browser|chat|editor|game|other|unknown]
                    [--now SECS] [--password | --excluded] [--enabled true|false]
  wubi learning --store PATH list [--query TEXT] [--sort recent|count|word] [--now SECS]
  wubi learning --store PATH favorite <word> [--on | --off] [--now SECS]
  wubi learning --store PATH master <word> [--on | --off] [--now SECS]
  wubi learning --store PATH export [--out PATH | -]
  wubi learning --store PATH clear [--word W | --before SECS | --all --yes]
  wubi learning --store PATH stats
  wubi mldict build <input> --out <file.mldict> --source NAME --license NAME
                    [--format tsv|csv|txt|rime|cedict]
                    [--license-version VER] [--source-url URL] [--generated TEXT] [--language TAG]
  wubi mldict import <input> --out <file.mldict> [--format tsv|csv|txt|mldict]
                    [--mode create|update]
                    [--source NAME --license NAME]
                    [--license-version VER] [--source-url URL] [--generated TEXT] [--language TAG]
  wubi mldict verify <file.mldict>
  wubi mldict inspect <file.mldict>
  wubi mldict restore <file.mldict>
  wubi mldict query <file.mldict> <chinese>
  wubi mldict layered-query <chinese> [--personal PATH] [--industry PATH] [--base PATH]
  wubi mldict export <file.mldict> [--out PATH]

  mldict build/export never overwrite an existing output file. import --mode create
  (the default) refuses an existing target; --mode update atomically replaces a
  valid existing target and keeps its previous bytes at <target>.bak.

  yaml table: `code: word1 word2 ...` or `code: [word1, word2]` or a block list of `- word`
              lines; candidate order = priority (first = default); code letters a-y, 1-4 long.
  default table: $WUBI_YAML (or $WUBI_TABLE), data/wubi.yaml, data/wubi.yml, wubi.yaml, wubi.yml;
                 if none exists, falls back to the installed Windows .lex read-only.
  learning store: only the explicit --store path is used; no APPDATA path is chosen.
                 Recording is off by default: record writes only with --enabled true.
                 Disabled, password and excluded contexts never write or increment a count.
                 Mastery is explicit only (master); exposure counts never imply it.
                 export refuses to overwrite an existing file; clear --all requires --yes.
  sim steps: letters (a-z), 1-9, type:<letters>, space, enter, esc, bs, up, down, pgup, pgdn"
}

fn run(args: &[String]) -> Result<(), String> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!("{}", usage());
        return Ok(());
    }
    if args[0] == "mldict" {
        return run_mldict(&args[1..]);
    }
    if args[0] == "learning" {
        return run_learning(&args[1..]);
    }
    let cmd = args[0].as_str();
    let mut table_path: Option<PathBuf> = None;
    let mut lex_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut flags = Opts::default();
    let mut i = 1;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "--yaml" | "--table" => {
                i += 1;
                table_path = Some(PathBuf::from(need(args, i, "--yaml")?));
            }
            "--lex" => {
                i += 1;
                lex_path = Some(PathBuf::from(need(args, i, "--lex")?));
            }
            "--out" => {
                i += 1;
                out_path = Some(PathBuf::from(need(args, i, "--out")?));
            }
            "--exact" => flags.exact = true,
            "--limit" => {
                i += 1;
                flags.limit = Some(
                    need(args, i, "--limit")?
                        .parse::<usize>()
                        .map_err(|_| "invalid --limit value".to_string())?,
                );
            }
            "--max-candidates" => {
                i += 1;
                flags.max_candidates = Some(
                    need(args, i, "--max-candidates")?
                        .parse::<usize>()
                        .map_err(|_| "invalid --max-candidates value".to_string())?,
                );
            }
            "--no-auto-finalize" => flags.no_auto_finalize = true,
            "--enter" => {
                i += 1;
                flags.enter = Some(match need(args, i, "--enter")? {
                    "raw" => EnterAction::CommitRaw,
                    "top" => EnterAction::CommitTopCandidate,
                    other => return Err(format!("unknown --enter value: {other}")),
                });
            }
            other if other.starts_with("--") => return Err(format!("unknown option: {other}")),
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }
    if table_path.is_some() && lex_path.is_some() {
        return Err("use either --yaml or --lex, not both".to_string());
    }

    if cmd == "import-lex" {
        let src = lex_path
            .or_else(|| positionals.first().map(PathBuf::from))
            .ok_or_else(|| "import-lex requires <file.lex>".to_string())?;
        let lex = open_lex(&src)?;
        let yaml = lex.to_yaml();
        match out_path {
            Some(path) => {
                fs::write(&path, yaml).map_err(|e| format!("{}: {e}", path.display()))?;
                eprintln!("wrote {} entries to {}", lex.entry_count(), path.display());
            }
            None => print!("{yaml}"),
        }
        return Ok(());
    }

    let (lex, source_desc) = load_lexicon(table_path, lex_path)?;
    match cmd {
        "query" => {
            let code = positionals
                .first()
                .ok_or_else(|| "query requires <code>".to_string())?;
            let mut results = if flags.exact {
                lex.lookup_exact(code)
            } else {
                lex.lookup(code)
            };
            let limit = flags.limit.unwrap_or(results.len());
            results.truncate(limit);
            for (idx, c) in results.iter().enumerate() {
                println!(
                    "{}\t{}\t{}\t{}\tw={}",
                    idx + 1,
                    c.code,
                    c.word,
                    if c.exact { "exact" } else { "prefix" },
                    c.weight
                );
            }
        }
        "stats" => {
            let mut codes: HashSet<u64> = HashSet::new();
            for e in lex.entries() {
                codes.insert(pack_code(&e.code, e.code_len));
            }
            let weights: Vec<u32> = lex.entries().iter().map(|e| e.weight).collect();
            let min_w = weights.iter().min().copied().unwrap_or(0);
            let max_w = weights.iter().max().copied().unwrap_or(0);
            println!("source: {source_desc}");
            println!("bytes: {}", lex.raw_len());
            println!("format_version: 0x{:08x}", lex.format_version());
            println!("checksum: 0x{:08x}", lex.checksum());
            println!("records: {}", lex.entry_count());
            println!("unique_codes: {}", codes.len());
            println!("min_weight: {min_w}");
            println!("max_weight: {max_w}");
            let sizes = lex.bucket_sizes();
            for (b, n) in sizes.iter().enumerate() {
                println!("bucket {} ('{}'): {}", b, (b'a' + b as u8) as char, n);
            }
        }
        "dump" => {
            let bucket = positionals
                .first()
                .ok_or_else(|| "dump requires <bucket> (a..y)".to_string())?;
            let letter = bucket
                .chars()
                .next()
                .ok_or_else(|| "empty bucket".to_string())?
                .to_ascii_lowercase();
            if !(('a'..='y').contains(&letter)) {
                return Err("bucket must be a..y".to_string());
            }
            let entries = lex.bucket((letter as u8 - b'a') as usize);
            let limit = flags.limit.unwrap_or(entries.len());
            for e in entries.iter().take(limit) {
                println!("{}\t{}\tw={}", lex.code(e), lex.word(e), e.weight);
            }
        }
        "sim" => {
            let settings = Settings {
                max_candidates: flags.max_candidates.unwrap_or(5),
                auto_finalize: !flags.no_auto_finalize,
                enter_action: flags.enter.unwrap_or(EnterAction::CommitTopCandidate),
                ..Settings::default()
            };
            let mut session = Session::new(settings);
            if positionals.is_empty() {
                return Err("sim requires at least one step".to_string());
            }
            for token in &positionals {
                let mut steps: Vec<String> = Vec::new();
                if let Some(rest) = token.strip_prefix("type:") {
                    for ch in rest.chars() {
                        steps.push(ch.to_string());
                    }
                } else {
                    steps.push(token.clone());
                }
                for step in steps {
                    let out = match step.as_str() {
                        "space" => session.space(),
                        "enter" => session.enter(),
                        "esc" => session.escape(),
                        "bs" => session.backspace(&lex),
                        "up" => session.move_selection(-1),
                        "down" => session.move_selection(1),
                        "pgup" => session.page(-1),
                        "pgdn" => session.page(1),
                        t if t.len() == 1 && t.chars().next().unwrap().is_ascii_digit() => {
                            session.digit(t.parse::<u32>().unwrap_or(0))
                        }
                        t if t.len() == 1 && t.chars().next().unwrap().is_ascii_alphabetic() => {
                            let ch = t.chars().next().unwrap();
                            session.type_letter(ch, &lex)
                        }
                        other => return Err(format!("unknown sim step: {other}")),
                    };
                    let cands: Vec<String> = session
                        .candidates()
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            if i == session.selected() {
                                format!("[{}:{}]", i + 1, c.word)
                            } else {
                                format!("{}:{}", i + 1, c.word)
                            }
                        })
                        .collect();
                    println!(
                        "{} -> buffer={:?} composing={} candidates=[{}] consumed={} cancelled={} commit={:?}",
                        step,
                        session.buffer(),
                        session.is_composing(),
                        cands.join(" "),
                        out.consumed,
                        out.cancelled,
                        out.commit
                    );
                }
            }
        }
        other => return Err(format!("unknown command: {other}\n{}", usage())),
    }
    Ok(())
}

fn run_learning(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        println!("{}", usage());
        return Ok(());
    }
    if matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!("{}", usage());
        return Ok(());
    }
    let (store_path, rest) = learning_store_arg(args)?;
    let store = LearningStore::new(store_path);
    let Some(command) = rest.first() else {
        println!("{}", usage());
        return Ok(());
    };
    match command.as_str() {
        "record" => learning_record(&store, &rest[1..]),
        "list" => learning_list(&store, &rest[1..]),
        "favorite" => learning_favorite(&store, &rest[1..]),
        "master" => learning_master(&store, &rest[1..]),
        "export" => learning_export(&store, &rest[1..]),
        "clear" => learning_clear(&store, &rest[1..]),
        "stats" => learning_stats(&store, &rest[1..]),
        "-h" | "--help" | "help" => {
            println!("{}", usage());
            Ok(())
        }
        other => Err(format!("unknown learning command: {other}")),
    }
}

/// Split the learning command line into `--store PATH` and the remaining
/// command arguments. No default location is ever selected here.
fn learning_store_arg(args: &[String]) -> Result<(PathBuf, Vec<String>), String> {
    let mut store: Option<PathBuf> = None;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--store" {
            i += 1;
            if store.is_some() {
                return Err("--store may be given only once".to_string());
            }
            store = Some(PathBuf::from(need(args, i, "--store")?));
        } else {
            rest.push(args[i].clone());
        }
        i += 1;
    }
    let store = store.ok_or_else(|| "learning requires --store PATH".to_string())?;
    Ok((store, rest))
}

fn learning_record(store: &LearningStore, args: &[String]) -> Result<(), String> {
    let mut word: Option<String> = None;
    let mut source = SourceType::Lookup;
    let mut app = AppCategory::Unknown;
    let mut app_given = false;
    let mut now: Option<i64> = None;
    let mut enabled = false;
    let mut password = false;
    let mut excluded = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--source" => {
                i += 1;
                let value = need(args, i, "--source")?;
                source = SourceType::parse(value).ok_or_else(|| {
                    format!("unknown --source value: {value} (expected lookup, candidate, gloss or favorite)")
                })?;
            }
            "--app" => {
                i += 1;
                let value = need(args, i, "--app")?;
                app = AppCategory::parse(value).ok_or_else(|| {
                    format!("unknown --app value: {value} (expected office, browser, chat, editor, game, other or unknown)")
                })?;
                app_given = true;
            }
            "--now" => {
                i += 1;
                now = Some(parse_epoch(need(args, i, "--now")?, "--now")?);
            }
            "--password" => password = true,
            "--excluded" => excluded = true,
            "--enabled" => {
                i += 1;
                enabled = parse_bool_value(need(args, i, "--enabled")?, "--enabled")?;
            }
            "-h" | "--help" => {
                println!("{}", usage());
                return Ok(());
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown learning record option: {other}"));
            }
            other => {
                if word.is_some() {
                    return Err("learning record accepts one <word>".to_string());
                }
                word = Some(other.to_string());
            }
        }
        i += 1;
    }
    let word = word.ok_or_else(|| "learning record requires <word>".to_string())?;
    if excluded && app_given {
        return Err("use either --app or --excluded, not both".to_string());
    }
    let app = if excluded { AppCategory::Excluded } else { app };
    let now = now.unwrap_or_else(current_epoch_seconds);
    let outcome = store
        .record(RecordRequest {
            word: word.as_str(),
            source,
            app,
            now,
            enabled,
            password,
        })
        .map_err(|error| error.to_string())?;
    match outcome {
        RecordOutcome::Disabled => {
            println!("learning disabled: not recorded (pass --enabled true)")
        }
        RecordOutcome::SkippedPassword => println!("skipped: password context"),
        RecordOutcome::SkippedExcluded => println!("skipped: excluded application"),
        RecordOutcome::Recorded {
            word,
            count,
            new,
        } => {
            if new {
                println!("recorded {word}: new word (count {count})");
            } else {
                println!("recorded {word}: count {count}");
            }
        }
    }
    Ok(())
}

fn learning_list(store: &LearningStore, args: &[String]) -> Result<(), String> {
    let mut query = String::new();
    let mut sort = SortOrder::Recent;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--query" => {
                i += 1;
                query = need(args, i, "--query")?.to_string();
            }
            "--sort" => {
                i += 1;
                let value = need(args, i, "--sort")?;
                sort = SortOrder::parse(value).ok_or_else(|| {
                    format!("unknown --sort value: {value} (expected recent, count or word)")
                })?;
            }
            "--now" => {
                i += 1;
                // Accepted for a uniform test surface; list is read-only.
                need(args, i, "--now")?;
            }
            "-h" | "--help" => {
                println!("{}", usage());
                return Ok(());
            }
            other => return Err(format!("unknown learning list option: {other}")),
        }
        i += 1;
    }
    let entries = store
        .list(&query, sort)
        .map_err(|error| error.to_string())?;
    for entry in entries {
        println!(
            "{}\t{}\t{}\tfavorite={}\tmastered={}\tsource={}\tapp={}",
            escape_tsv_field(&entry.word),
            entry.count,
            format_utc(entry.last_seen),
            yes_no(entry.favorite),
            yes_no(entry.mastered),
            entry.last_source.as_str(),
            entry.last_app.as_str()
        );
    }
    Ok(())
}

fn learning_favorite(store: &LearningStore, args: &[String]) -> Result<(), String> {
    let mut word: Option<String> = None;
    let mut value: Option<bool> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--on" => {
                if value == Some(false) {
                    return Err("use either --on or --off, not both".to_string());
                }
                value = Some(true);
            }
            "--off" => {
                if value == Some(true) {
                    return Err("use either --on or --off, not both".to_string());
                }
                value = Some(false);
            }
            "--now" => {
                i += 1;
                // Accepted for a uniform test surface; favorites are not exposures.
                parse_epoch(need(args, i, "--now")?, "--now")?;
            }
            "-h" | "--help" => {
                println!("{}", usage());
                return Ok(());
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown learning favorite option: {other}"));
            }
            other => {
                if word.is_some() {
                    return Err("learning favorite accepts one <word>".to_string());
                }
                word = Some(other.to_string());
            }
        }
        i += 1;
    }
    let word = word.ok_or_else(|| "learning favorite requires <word>".to_string())?;
    let entry = store
        .set_favorite(&word, value)
        .map_err(|error| error.to_string())?;
    println!(
        "favorite {}: {}",
        entry.word,
        if entry.favorite { "on" } else { "off" }
    );
    Ok(())
}

fn learning_master(store: &LearningStore, args: &[String]) -> Result<(), String> {
    let mut word: Option<String> = None;
    let mut value: Option<bool> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--on" => {
                if value == Some(false) {
                    return Err("use either --on or --off, not both".to_string());
                }
                value = Some(true);
            }
            "--off" => {
                if value == Some(true) {
                    return Err("use either --on or --off, not both".to_string());
                }
                value = Some(false);
            }
            "--now" => {
                i += 1;
                // Accepted for a uniform test surface; mastery is not an exposure.
                parse_epoch(need(args, i, "--now")?, "--now")?;
            }
            "-h" | "--help" => {
                println!("{}", usage());
                return Ok(());
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown learning master option: {other}"));
            }
            other => {
                if word.is_some() {
                    return Err("learning master accepts one <word>".to_string());
                }
                word = Some(other.to_string());
            }
        }
        i += 1;
    }
    let word = word.ok_or_else(|| "learning master requires <word>".to_string())?;
    let entry = store
        .set_mastered(&word, value)
        .map_err(|error| error.to_string())?;
    println!(
        "mastered {}: {}",
        entry.word,
        if entry.mastered { "on" } else { "off" }
    );
    Ok(())
}

fn learning_export(store: &LearningStore, args: &[String]) -> Result<(), String> {
    let mut out: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(need(args, i, "--out")?));
            }
            "-h" | "--help" => {
                println!("{}", usage());
                return Ok(());
            }
            other => return Err(format!("unknown learning export option: {other}")),
        }
        i += 1;
    }
    let text = store.export_tsv().map_err(|error| error.to_string())?;
    match out {
        Some(path) if path != Path::new("-") => {
            write_text_new(&path, &text)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            println!("wrote {}", path.display());
        }
        _ => print!("{text}"),
    }
    Ok(())
}

fn learning_clear(store: &LearningStore, args: &[String]) -> Result<(), String> {
    let mut word: Option<String> = None;
    let mut before: Option<i64> = None;
    let mut all = false;
    let mut yes = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--word" => {
                i += 1;
                word = Some(need(args, i, "--word")?.to_string());
            }
            "--before" => {
                i += 1;
                before = Some(parse_epoch(need(args, i, "--before")?, "--before")?);
            }
            "--all" => all = true,
            "--yes" => yes = true,
            "-h" | "--help" => {
                println!("{}", usage());
                return Ok(());
            }
            other => return Err(format!("unknown learning clear option: {other}")),
        }
        i += 1;
    }
    let selectors =
        usize::from(word.is_some()) + usize::from(before.is_some()) + usize::from(all);
    if selectors != 1 {
        return Err("clear requires exactly one of --word, --before or --all".to_string());
    }
    if all && !yes {
        return Err("clear --all requires --yes".to_string());
    }
    if yes && !all {
        return Err("--yes is only valid with --all".to_string());
    }
    if let Some(word) = word {
        let removed = store.delete(&word).map_err(|error| error.to_string())?;
        if removed {
            println!("deleted {word}");
        } else {
            println!("not found: {word}");
        }
    } else if let Some(before) = before {
        let removed = store
            .clear_before(before)
            .map_err(|error| error.to_string())?;
        println!("cleared {removed} word(s) with last_seen before {before}");
    } else {
        store.clear_all().map_err(|error| error.to_string())?;
        println!("cleared all learning records");
    }
    Ok(())
}

fn learning_stats(store: &LearningStore, args: &[String]) -> Result<(), String> {
    if let Some(flag) = args.first() {
        if args.len() == 1 && matches!(flag.as_str(), "-h" | "--help") {
            println!("{}", usage());
            return Ok(());
        }
        return Err(format!("unknown learning stats option: {flag}"));
    }
    let stats = store.stats().map_err(|error| error.to_string())?;
    println!("words: {}", stats.words);
    println!("exposures: {}", stats.exposures);
    println!("favorites: {}", stats.favorites);
    println!("mastered: {}", stats.mastered);
    Ok(())
}

fn parse_epoch(value: &str, flag: &str) -> Result<i64, String> {
    value
        .parse::<i64>()
        .map_err(|_| format!("invalid {flag} value: {value} (expected epoch seconds)"))
}

fn parse_bool_value(value: &str, flag: &str) -> Result<bool, String> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("invalid {flag} value: {value} (expected true or false)")),
    }
}

fn current_epoch_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn mldict_usage() -> &'static str {
    "usage:
  wubi mldict build <input> --out <file.mldict> --source NAME --license NAME
                    [--format tsv|csv|txt|rime|cedict]
                    [--license-version VER] [--source-url URL] [--generated TEXT] [--language TAG]
                    [--rime-code wubi|pinyin] [--bilingual PATH] [--bilingual-format tsv|csv|txt]
  wubi mldict import <input> --out <file.mldict> [--format tsv|csv|txt|mldict]
                    [--mode create|update]
                    [--source NAME --license NAME]
                    [--license-version VER] [--source-url URL] [--generated TEXT] [--language TAG]
  wubi mldict verify <file.mldict>
  wubi mldict inspect <file.mldict>
  wubi mldict restore <file.mldict>
  wubi mldict query <file.mldict> <chinese>
  wubi mldict layered-query <chinese> [--personal PATH] [--industry PATH] [--base PATH]
  wubi mldict export <file.mldict> [--out PATH]
                    [--format tsv|csv|txt|rime|yaml] [--rime-code wubi|pinyin] [--name NAME]

  build --format defaults to tsv. TSV/CSV: 8 columns with the header
  zh,en,pos,pinyin,wubi,frequency,ipa,example (CSV supports commas and \"\" quotes).
  TXT: no header, 2-5 tab columns zh,en,pinyin,wubi,frequency; # starts a comment.
  Rime: reads only the local dict.yaml header and data rows, never import_tables.
        Rime has no English, so --bilingual (matched by exact Chinese) is required;
        --rime-code chooses whether `code` fills wubi or pinyin.
  CC-CEDICT: reads only a local UTF-8 export; nothing is downloaded. The `#!`
        version/subversion/entries/date values are reported as read. Each `/sense/`
        becomes its own en, `;` stays inside that sense, pinyin keeps tone digits
        (never IPA), and pos/ipa/example stay empty (P2 incomplete). --source and
        --license must be supplied by you; CC-BY-SA is never assumed.
  layered-query: read-only mapped .mldict layers, personal > industry > base.
  A corrupt/unloaded layer is reported on stderr and skipped; stdout is
  layer<TAB>rank<TAB>zh<TAB>en... for the winning entry only.
  export --format defaults to tsv. yaml writes a wubi code table and drops all fields
  except code+word; rime keeps text, the chosen code and weight=frequency (0 if absent).
  inspect opens a read-only mapping (no whole-file copy) and prints the stored
        metadata, entry/sense counts, coverage ratios and both hashes. Fields the
        container does not store (name) are shown as 未知; absent optional fields
        (source_url, generated) as 空.
  restore replaces <file.mldict> with its validated <file.mldict>.bak atomically.
        Both the existing target (if present) and the backup must be valid
        .mldict files; the backup is left unchanged, so the restored version can
        be inspected or queried again. The replaced target bytes are not saved
        separately (DictionaryFile::restore semantics). A missing, corrupt or
        non-regular backup/target aborts before any rename and leaves both files
        as they were.
  import --format defaults to the source extension. TSV/CSV/TXT require --source and
  --license; a .mldict source is validated and copied, so its metadata is optional.
  import --mode create (default) requires an absent target; --mode update requires a
  valid existing target, backs its bytes up to <target>.bak and replaces it atomically.
  import prints stage/byte progress on stderr and one success line on stdout. A
  failure or cooperative cancellation leaves the old target bytes unchanged and
  removes temporary/lock files; the CLI does not install a Ctrl+C handler, so this
  build does not claim Ctrl+C as a cooperative cancel.
  build/export use create-new and refuse to overwrite an existing file."
}

fn run_mldict(args: &[String]) -> Result<(), String> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!("{}", mldict_usage());
        return Ok(());
    }
    match args[0].as_str() {
        "build" => mldict_build(&args[1..]),
        "import" => mldict_import(&args[1..]),
        "verify" => mldict_verify(&args[1..]),
        "inspect" => mldict_inspect(&args[1..]),
        "restore" => mldict_restore(&args[1..]),
        "query" => mldict_query(&args[1..]),
        "layered-query" => mldict_layered_query(&args[1..]),
        "export" => mldict_export(&args[1..]),
        other => Err(format!("unknown mldict command: {other}\n{}", mldict_usage())),
    }
}

fn mldict_build(args: &[String]) -> Result<(), String> {
    let mut input: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut source: Option<String> = None;
    let mut source_url: Option<String> = None;
    let mut license: Option<String> = None;
    let mut license_version: Option<String> = None;
    let mut generated: Option<String> = None;
    let mut language: Option<String> = None;
    let mut input_format = InputFormat::Tsv;
    let mut rime_code: Option<RimeCode> = None;
    let mut bilingual: Option<PathBuf> = None;
    let mut bilingual_format: Option<InputFormat> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(need(args, i, "--out")?));
            }
            "--format" => {
                i += 1;
                let value = need(args, i, "--format")?;
                input_format = InputFormat::parse(value).ok_or_else(|| {
                    format!(
                        "unknown --format value: {value} (expected tsv, csv, txt, rime or cedict)"
                    )
                })?;
            }
            "--rime-code" => {
                i += 1;
                let value = need(args, i, "--rime-code")?;
                rime_code = Some(RimeCode::parse(value).ok_or_else(|| {
                    format!("unknown --rime-code value: {value} (expected wubi or pinyin)")
                })?);
            }
            "--bilingual" => {
                i += 1;
                bilingual = Some(PathBuf::from(need(args, i, "--bilingual")?));
            }
            "--bilingual-format" => {
                i += 1;
                let value = need(args, i, "--bilingual-format")?;
                bilingual_format = Some(InputFormat::parse(value).ok_or_else(|| {
                    format!(
                        "unknown --bilingual-format value: {value} (expected tsv, csv or txt)"
                    )
                })?);
            }
            "--source" => {
                i += 1;
                source = Some(need(args, i, "--source")?.to_string());
            }
            "--source-url" => {
                i += 1;
                source_url = Some(need(args, i, "--source-url")?.to_string());
            }
            "--license" => {
                i += 1;
                license = Some(need(args, i, "--license")?.to_string());
            }
            "--license-version" => {
                i += 1;
                license_version = Some(need(args, i, "--license-version")?.to_string());
            }
            "--generated" => {
                i += 1;
                generated = Some(need(args, i, "--generated")?.to_string());
            }
            "--language" => {
                i += 1;
                language = Some(need(args, i, "--language")?.to_string());
            }
            "-h" | "--help" => {
                println!("{}", mldict_usage());
                return Ok(());
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown mldict build option: {other}"));
            }
            other => {
                if input.is_some() {
                    return Err("mldict build accepts one input".to_string());
                }
                input = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }
    let input = input.ok_or_else(|| "mldict build requires <input>".to_string())?;
    let out = out.ok_or_else(|| "mldict build requires --out <file.mldict>".to_string())?;
    let source = source.ok_or_else(|| "mldict build requires --source NAME".to_string())?;
    let license = license.ok_or_else(|| "mldict build requires --license NAME".to_string())?;
    if input_format != InputFormat::Rime
        && (rime_code.is_some() || bilingual.is_some() || bilingual_format.is_some())
    {
        return Err(
            "--rime-code, --bilingual and --bilingual-format require --format rime".to_string(),
        );
    }
    if matches!(
        bilingual_format,
        Some(InputFormat::Rime | InputFormat::Cedict)
    ) {
        return Err("--bilingual-format must be tsv, csv or txt".to_string());
    }

    let mut metadata = Metadata::new(
        source,
        license,
        license_version.unwrap_or_else(|| "unspecified".to_string()),
    );
    metadata.source_url = source_url;
    metadata.generated = generated;
    if let Some(language) = language {
        metadata.language = language;
    }
    let dictionary = match input_format {
        InputFormat::Tsv => Dictionary::from_tsv_file(&input, metadata),
        InputFormat::Csv => Dictionary::from_csv_file(&input, metadata),
        InputFormat::Txt => Dictionary::from_txt_file(&input, metadata),
        InputFormat::Rime => {
            let code = rime_code.ok_or_else(|| {
                "mldict build --format rime requires --rime-code wubi|pinyin".to_string()
            })?;
            let bilingual_path = bilingual.ok_or_else(|| {
                "Rime dictionaries carry no English; pass --bilingual <tsv|csv|txt> \
                 with English senses matched by exact Chinese"
                    .to_string()
            })?;
            let format = bilingual_format.unwrap_or_else(|| wordlist_format(&bilingual_path));
            let entries = Dictionary::parse_wordlist_file(&bilingual_path, format)
                .map_err(|error| format!("{}: {error}", bilingual_path.display()))?;
            let build = Dictionary::from_rime_file(&input, metadata, code, &entries)
                .map_err(|error| format!("{}: {error}", input.display()))?;
            eprintln!(
                "rime: {} matched, {} without English, {} duplicate rows (of {})",
                build.report.matched_headwords,
                build.report.skipped_no_english,
                build.report.skipped_duplicate_headwords,
                build.report.data_rows
            );
            if build.report.ignored_import_tables {
                eprintln!("rime: note: `import_tables` was ignored (never opened)");
            }
            if !build.report.samples.is_empty() {
                eprintln!(
                    "rime: unmatched/duplicate sample: {}",
                    build.report.samples.join(", ")
                );
            }
            Ok(build.dictionary)
        }
        InputFormat::Cedict => {
            let build = Dictionary::from_cedict_file(&input, metadata)
                .map_err(|error| format!("{}: {error}", input.display()))?;
            let report = &build.report;
            let version = match (report.version, report.subversion) {
                (Some(version), Some(subversion)) => format!("{version}.{subversion}"),
                (Some(version), None) => format!("{version}.?"),
                _ => "unknown (no `#! version` header)".to_string(),
            };
            let declared = report
                .declared_entries
                .map(|entries| entries.to_string())
                .unwrap_or_else(|| "unknown".to_string());
            eprintln!(
                "cedict: version {version}; header declares {declared} entries, date {}",
                report.date.as_deref().unwrap_or("unknown")
            );
            eprintln!(
                "cedict: parsed {} data rows -> {} entries, {} senses",
                report.data_rows, report.entries, report.senses
            );
            eprintln!(
                "cedict: pinyin keeps tone digits; pos/ipa/example and wubi are empty (P2 incomplete)"
            );
            Ok(build.dictionary)
        }
    }
    .map_err(|error| format!("{}: {error}", input.display()))?;
    dictionary
        .write_new(&out)
        .map_err(|error| format!("{}: {error}", out.display()))?;
    println!(
        "wrote {}: {} entries, {} senses",
        out.display(),
        dictionary.entry_count(),
        dictionary.sense_count()
    );
    Ok(())
}

fn mldict_import(args: &[String]) -> Result<(), String> {
    let mut input: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut format: Option<ImportFormat> = None;
    let mut mode = WriteMode::Create;
    let mut source: Option<String> = None;
    let mut source_url: Option<String> = None;
    let mut license: Option<String> = None;
    let mut license_version: Option<String> = None;
    let mut generated: Option<String> = None;
    let mut language: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(need(args, i, "--out")?));
            }
            "--format" => {
                i += 1;
                format = Some(parse_import_format(need(args, i, "--format")?)?);
            }
            "--mode" => {
                i += 1;
                let value = need(args, i, "--mode")?;
                mode = match value {
                    "create" => WriteMode::Create,
                    "update" => WriteMode::Update,
                    other => {
                        return Err(format!(
                            "unknown --mode value: {other} (expected create or update)"
                        ))
                    }
                };
            }
            "--source" => {
                i += 1;
                source = Some(need(args, i, "--source")?.to_string());
            }
            "--source-url" => {
                i += 1;
                source_url = Some(need(args, i, "--source-url")?.to_string());
            }
            "--license" => {
                i += 1;
                license = Some(need(args, i, "--license")?.to_string());
            }
            "--license-version" => {
                i += 1;
                license_version = Some(need(args, i, "--license-version")?.to_string());
            }
            "--generated" => {
                i += 1;
                generated = Some(need(args, i, "--generated")?.to_string());
            }
            "--language" => {
                i += 1;
                language = Some(need(args, i, "--language")?.to_string());
            }
            "-h" | "--help" => {
                println!("{}", mldict_usage());
                return Ok(());
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown mldict import option: {other}"));
            }
            other => {
                if input.is_some() {
                    return Err("mldict import accepts one input".to_string());
                }
                input = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }
    let input = input.ok_or_else(|| "mldict import requires <input>".to_string())?;
    let out = out.ok_or_else(|| "mldict import requires --out <file.mldict>".to_string())?;

    let metadata = match (source, license) {
        (Some(source), Some(license)) => {
            let mut metadata = Metadata::new(
                source,
                license,
                license_version.unwrap_or_else(|| "unspecified".to_string()),
            );
            metadata.source_url = source_url;
            metadata.generated = generated;
            if let Some(language) = language {
                metadata.language = language;
            }
            Some(metadata)
        }
        (None, None) => None,
        (Some(_), None) => {
            return Err("mldict import requires --license when --source is given".to_string())
        }
        (None, Some(_)) => {
            return Err("mldict import requires --source when --license is given".to_string())
        }
    };

    let request = match format {
        Some(format) => ImportRequest::new(input.clone(), out, format, mode, metadata),
        None => ImportRequest::detect(&input, out, mode, metadata)
            .map_err(|error| format!("{}: {error}", input.display()))?,
    };
    let summary = drive_import(request, |_, event| {
        if let ImportEvent::Progress(progress) = event {
            print_import_progress(progress);
        }
    })?;
    print_import_summary(&summary);
    Ok(())
}

fn parse_import_format(value: &str) -> Result<ImportFormat, String> {
    match value.to_ascii_lowercase().as_str() {
        "tsv" => Ok(ImportFormat::Tsv),
        "csv" => Ok(ImportFormat::Csv),
        "txt" => Ok(ImportFormat::Txt),
        "mldict" => Ok(ImportFormat::Mldict),
        _ => Err(format!(
            "unknown --format value: {value} (expected tsv, csv, txt or mldict)"
        )),
    }
}

/// Run one background import, forwarding every event to `on_event`.
///
/// The callback also receives the live [`ImportJob`], so a caller (or a test)
/// can request cancellation through the job's own flag. The CLI passes a
/// progress printer and never cancels; no Ctrl+C handler is installed.
fn drive_import(
    request: ImportRequest,
    mut on_event: impl FnMut(&ImportJob, &ImportEvent),
) -> Result<ImportSummary, String> {
    let job = ImportJob::spawn(request).map_err(|error| format!("cannot start import: {error}"))?;
    loop {
        match job.recv() {
            Ok(event) => {
                let terminal = matches!(
                    event,
                    ImportEvent::Finished(_) | ImportEvent::Failed(_) | ImportEvent::Cancelled(_)
                );
                on_event(&job, &event);
                if terminal {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    match job.wait() {
        ImportOutcome::Finished(summary) => Ok(summary),
        ImportOutcome::Failed(failure) => Err(format!(
            "import failed at {}: {}",
            failure.stage.name(),
            failure.message
        )),
        ImportOutcome::Cancelled(stage) => Err(format!("import cancelled at {}", stage.name())),
        ImportOutcome::Panicked(message) => Err(format!("import worker panicked: {message}")),
    }
}

fn print_import_progress(progress: &ImportProgress) {
    let total = match progress.bytes_total {
        Some(total) => format!(" / {}", format_bytes(total)),
        None => String::new(),
    };
    let percent = match progress.bytes_total {
        Some(total) if total > 0 => {
            format!(" ({:.0}%)", progress.bytes as f64 / total as f64 * 100.0)
        }
        _ => String::new(),
    };
    eprintln!(
        "import: {} {}{}{}",
        progress.stage.name(),
        format_bytes(progress.bytes),
        total,
        percent
    );
}

fn print_import_summary(summary: &ImportSummary) {
    let kind = match summary.update.kind {
        UpdateKind::Created => "created",
        UpdateKind::Updated => "updated",
        UpdateKind::Restored => "restored",
    };
    let mut line = format!(
        "{kind} {}: {} entries, {} senses ({} source, {} read)",
        summary.target.display(),
        summary.entries,
        summary.senses,
        summary.format.name(),
        format_bytes(summary.bytes_read)
    );
    if let Some(previous) = &summary.update.previous {
        line.push_str(&format!(
            "; previous {} entries, {} senses",
            previous.entries, previous.senses
        ));
    }
    if let Some(backup) = &summary.update.backup {
        line.push_str(&format!("; backup {}", backup.display()));
    }
    println!("{line}");
}

fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

fn mldict_verify(args: &[String]) -> Result<(), String> {
    let paths = mldict_paths(args, 1, "mldict verify")?;
    let path = &paths[0];
    let dictionary = Dictionary::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let metadata = dictionary.metadata();
    let coverage = dictionary.coverage();
    println!("ok: {}", path.display());
    println!("format_version: {FORMAT_MAJOR}.{FORMAT_MINOR}");
    println!("entries: {}", dictionary.entry_count());
    println!("senses: {}", dictionary.sense_count());
    println!("source: {}", metadata.source);
    if let Some(url) = &metadata.source_url {
        println!("source_url: {url}");
    }
    println!("license: {} ({})", metadata.license, metadata.license_version);
    if let Some(generated) = &metadata.generated {
        println!("generated: {generated}");
    }
    println!("language: {}", metadata.language);
    println!("body_hash: 0x{:016x}", dictionary.body_hash());
    println!("metadata_hash: 0x{:016x}", dictionary.metadata_hash());
    println!(
        "coverage: wubi={} pinyin={} frequency={} pos={} ipa={} examples={}",
        coverage.with_wubi,
        coverage.with_pinyin,
        coverage.with_frequency,
        coverage.with_pos,
        coverage.with_ipa,
        coverage.with_examples
    );
    Ok(())
}

fn mldict_inspect(args: &[String]) -> Result<(), String> {
    let paths = mldict_paths(args, 1, "mldict inspect")?;
    let path = &paths[0];
    let file_meta =
        fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if !file_meta.is_file() {
        return Err(format!(
            "{}: refusing to inspect a non-regular file",
            path.display()
        ));
    }
    // Read-only mapping; the body is validated in place and never copied whole.
    let dictionary =
        MappedDictionary::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let metadata = dictionary.metadata();
    let coverage = dictionary.coverage();
    let entries = dictionary.entry_count();

    println!("path: {}", path.display());
    println!("size: {} bytes", file_meta.len());
    // .mldict v1 metadata has no name field; report that instead of inventing one.
    println!("name: 未知 (not stored in .mldict metadata)");
    println!("version: {FORMAT_MAJOR}.{FORMAT_MINOR}");
    println!("license: {}", metadata.license);
    println!("license_version: {}", metadata.license_version);
    println!("source: {}", metadata.source);
    println!("source_url: {}", optional_text(metadata.source_url.as_deref()));
    println!("generated: {}", optional_text(metadata.generated.as_deref()));
    println!("language: {}", metadata.language);
    println!("entries: {entries}");
    println!("senses: {}", dictionary.sense_count());
    println!(
        "coverage: wubi={} pinyin={} frequency={} pos={} ipa={} examples={}",
        coverage_count(coverage.with_wubi, entries),
        coverage_count(coverage.with_pinyin, entries),
        coverage_count(coverage.with_frequency, entries),
        coverage_count(coverage.with_pos, entries),
        coverage_count(coverage.with_ipa, entries),
        coverage_count(coverage.with_examples, entries)
    );
    println!("metadata_hash: 0x{:016x}", dictionary.metadata_hash());
    println!("body_hash: 0x{:016x}", dictionary.body_hash());
    Ok(())
}

fn optional_text(value: Option<&str>) -> &str {
    match value {
        Some(text) if !text.is_empty() => text,
        _ => "空",
    }
}

fn coverage_count(count: u64, entries: usize) -> String {
    if entries == 0 {
        return format!("{count}/0 (0.0%)");
    }
    let percent = 100.0 * count as f64 / entries as f64;
    format!("{count}/{entries} ({percent:.1}%)")
}

fn mldict_restore(args: &[String]) -> Result<(), String> {
    let paths = mldict_paths(args, 1, "mldict restore")?;
    let path = &paths[0];
    let file = DictionaryFile::new(path.clone())
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let report = file
        .restore()
        .map_err(|error| format!("{}: restore failed: {error}", path.display()))?;
    let mut line = format!(
        "restored {}: {} entries, {} senses from {}",
        report.path.display(),
        report.new.entries,
        report.new.senses,
        file.backup_path().display()
    );
    match &report.previous {
        Some(previous) => line.push_str(&format!(
            "; replaced {} entries, {} senses",
            previous.entries, previous.senses
        )),
        None => line.push_str("; the target did not exist"),
    }
    println!("{line}");
    println!("backup: {} (unchanged)", file.backup_path().display());
    Ok(())
}

fn mldict_query(args: &[String]) -> Result<(), String> {
    if args.len() != 2 {
        return Err("mldict query expects <file.mldict> <chinese>".to_string());
    }
    let path = Path::new(&args[0]);
    let dictionary = Dictionary::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if let Some(entry) = dictionary.query_exact(&args[1]) {
        for (index, sense) in entry.senses.iter().enumerate() {
            let frequency = sense
                .frequency
                .map(|value| value.to_string())
                .unwrap_or_default();
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                index + 1,
                entry.zh,
                sense.en,
                sense.pos,
                sense.pinyin,
                sense.wubi,
                frequency,
                sense.ipa,
                sense.example
            );
        }
    }
    Ok(())
}

fn mldict_layered_query(args: &[String]) -> Result<(), String> {
    let mut personal: Option<PathBuf> = None;
    let mut industry: Option<PathBuf> = None;
    let mut base: Option<PathBuf> = None;
    let mut word: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--personal" => {
                i += 1;
                personal = Some(PathBuf::from(need(args, i, "--personal")?));
            }
            "--industry" => {
                i += 1;
                industry = Some(PathBuf::from(need(args, i, "--industry")?));
            }
            "--base" => {
                i += 1;
                base = Some(PathBuf::from(need(args, i, "--base")?));
            }
            "-h" | "--help" => {
                println!("{}", mldict_usage());
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown mldict layered-query option: {other}"));
            }
            other => {
                if word.is_some() {
                    return Err("mldict layered-query accepts one <chinese>".to_string());
                }
                word = Some(other.to_string());
            }
        }
        i += 1;
    }
    let word = word.ok_or_else(|| "mldict layered-query requires <chinese>".to_string())?;
    if personal.is_none() && industry.is_none() && base.is_none() {
        return Err(
            "mldict layered-query requires at least one of --personal, --industry, --base"
                .to_string(),
        );
    }

    let layers = LayeredDictionary::open(
        personal.as_deref(),
        industry.as_deref(),
        base.as_deref(),
    );
    for status in layers.statuses() {
        match &status.state {
            LayerState::Unconfigured => {}
            LayerState::Active {
                entries,
                senses,
                memory_mapped,
            } => eprintln!(
                "layer {}: active (entries={entries}, senses={senses}, memory_mapped={memory_mapped})",
                status.layer.name()
            ),
            LayerState::Failed { reason } => {
                eprintln!("layer {}: failed: {reason}", status.layer.name())
            }
            LayerState::Unloaded => eprintln!("layer {}: unloaded", status.layer.name()),
        }
    }

    let hit = layers
        .query_exact(&word)
        .map_err(|error| format!("layered query: {error}"))?;
    if let Some(hit) = hit {
        for (index, sense) in hit.entry.senses.iter().enumerate() {
            let frequency = sense
                .frequency
                .map(|value| value.to_string())
                .unwrap_or_default();
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                hit.layer.name(),
                index + 1,
                hit.entry.zh,
                sense.en,
                sense.pos,
                sense.pinyin,
                sense.wubi,
                frequency,
                sense.ipa,
                sense.example
            );
        }
    }
    Ok(())
}

fn mldict_export(args: &[String]) -> Result<(), String> {
    let mut input: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut output_format = OutputFormat::Tsv;
    let mut rime_code: Option<RimeCode> = None;
    let mut name: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(need(args, i, "--out")?));
            }
            "--format" => {
                i += 1;
                let value = need(args, i, "--format")?;
                output_format = OutputFormat::parse(value).ok_or_else(|| {
                    format!(
                        "unknown --format value: {value} (expected tsv, csv, txt, rime or yaml)"
                    )
                })?;
            }
            "--rime-code" => {
                i += 1;
                let value = need(args, i, "--rime-code")?;
                rime_code = Some(RimeCode::parse(value).ok_or_else(|| {
                    format!("unknown --rime-code value: {value} (expected wubi or pinyin)")
                })?);
            }
            "--name" => {
                i += 1;
                name = Some(need(args, i, "--name")?.to_string());
            }
            "-h" | "--help" => {
                println!("{}", mldict_usage());
                return Ok(());
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown mldict export option: {other}"));
            }
            other => {
                if input.is_some() {
                    return Err("mldict export accepts one .mldict input".to_string());
                }
                input = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }
    if output_format != OutputFormat::Rime && (rime_code.is_some() || name.is_some()) {
        return Err("--rime-code and --name require --format rime".to_string());
    }
    let input = input.ok_or_else(|| "mldict export requires <file.mldict>".to_string())?;
    let dictionary = Dictionary::open(&input)
        .map_err(|error| format!("{}: {error}", input.display()))?;
    let mut used_code: Option<RimeCode> = None;
    let (text, projection) = match output_format {
        OutputFormat::Tsv => (dictionary.to_tsv(), None),
        OutputFormat::Csv => (dictionary.to_csv(), None),
        OutputFormat::Txt => (dictionary.to_txt(), None),
        OutputFormat::Rime => {
            let code = rime_code.ok_or_else(|| {
                "mldict export --format rime requires --rime-code wubi|pinyin".to_string()
            })?;
            used_code = Some(code);
            let (text, report) =
                dictionary.to_rime(code, name.as_deref().unwrap_or("mldict"));
            (text, Some(report))
        }
        OutputFormat::Yaml => {
            let (text, report) = dictionary.to_table_yaml();
            (text, Some(report))
        }
    };
    match &out {
        Some(path) => {
            write_text_new(path, &text)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            eprintln!(
                "wrote {}: {} entries, {} senses",
                path.display(),
                dictionary.entry_count(),
                dictionary.sense_count()
            );
        }
        None => print!("{text}"),
    }
    if let Some(report) = projection {
        match output_format {
            OutputFormat::Rime => {
                let code = used_code.expect("rime export records its code");
                eprintln!(
                    "rime: wrote {} rows; skipped {} senses without a {} code; {} duplicates",
                    report.exported_rows,
                    report.skipped_missing_code,
                    code.name(),
                    report.skipped_duplicate
                );
                eprintln!(
                    "note: Rime keeps text + {} code + weight (frequency, 0 if absent); \
                     lost: en, pos, the other code, ipa, example, metadata.",
                    code.name()
                );
            }
            OutputFormat::Yaml => {
                eprintln!(
                    "yaml: wrote {} code/word rows; skipped {} senses without a wubi code; {} duplicates",
                    report.exported_rows, report.skipped_missing_code, report.skipped_duplicate
                );
                eprintln!(
                    "note: YAML keeps only wubi code + word; \
                     lost: en, pos, pinyin, frequency, ipa, example, metadata."
                );
            }
            _ => {}
        }
    }
    Ok(())
}

fn mldict_paths(
    args: &[String],
    expected: usize,
    action: &str,
) -> Result<Vec<PathBuf>, String> {
    let mut paths = Vec::new();
    for arg in args {
        if arg.starts_with('-') {
            return Err(format!("{action} does not accept option {arg}"));
        }
        paths.push(PathBuf::from(arg));
    }
    if paths.len() != expected {
        return Err(format!("{action} expects {expected} path(s)"));
    }
    Ok(paths)
}

#[derive(Default)]
struct Opts {
    exact: bool,
    limit: Option<usize>,
    max_candidates: Option<usize>,
    no_auto_finalize: bool,
    enter: Option<EnterAction>,
}

fn need<'a>(args: &'a [String], index: usize, flag: &str) -> Result<&'a str, String> {
    args.get(index)
        .map(String::as_str)
        .ok_or_else(|| format!("{flag} requires a value"))
}

/// Bilingual word-list format inferred from the extension; TSV otherwise.
fn wordlist_format(path: &Path) -> InputFormat {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .as_deref()
    {
        Some("csv") => InputFormat::Csv,
        Some("txt") => InputFormat::Txt,
        _ => InputFormat::Tsv,
    }
}

fn load_lexicon(table: Option<PathBuf>, lex: Option<PathBuf>) -> Result<(Lexicon, String), String> {
    if let Some(path) = table {
        let lex = open_yaml(&path)?;
        return Ok((lex, path.display().to_string()));
    }
    if let Some(path) = lex {
        let lex = open_lex(&path)?;
        return Ok((lex, path.display().to_string()));
    }
    for env_name in ["WUBI_YAML", "WUBI_TABLE"] {
        if let Ok(path) = env::var(env_name) {
            let p = PathBuf::from(&path);
            if p.is_file() {
                let lex = open_yaml(&p)?;
                return Ok((lex, p.display().to_string()));
            }
        }
    }
    for candidate in ["data/wubi.yaml", "data/wubi.yml", "wubi.yaml", "wubi.yml"] {
        let p = PathBuf::from(candidate);
        if p.is_file() {
            let lex = open_yaml(&p)?;
            return Ok((lex, p.display().to_string()));
        }
    }
    eprintln!(
        "note: no YAML code table found; falling back to installed Windows lexicon (read-only).\n\
         Create one with: wubi import-lex \"{DEFAULT_NEW}\" --out data/wubi.yaml"
    );
    for candidate in [DEFAULT_NEW, DEFAULT_OLD] {
        let p = PathBuf::from(candidate);
        if p.is_file() {
            let lex = open_lex(&p)?;
            return Ok((lex, p.display().to_string()));
        }
    }
    Err(
        "no code table or lexicon file found (use --table PATH, --lex PATH or WUBI_TABLE)"
            .to_string(),
    )
}

fn open_lex(path: &Path) -> Result<Lexicon, String> {
    Lexicon::open(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn open_yaml(path: &Path) -> Result<Lexicon, String> {
    Lexicon::open_yaml(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn pack_code(code: &[u8; 4], len: u8) -> u64 {
    let mut v = 0u64;
    for (i, &b) in code.iter().enumerate().take(len as usize) {
        v |= u64::from(b) << (8 * i as u64);
    }
    v | (u64::from(len) << 48)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    use wubi_lex::mldict_import::ImportStage;
    use wubi_lex::mldict_store::DictionaryFile;

    const HEADER: &str = "zh\ten\tpos\tpinyin\twubi\tfrequency\tipa\texample\n";

    fn metadata() -> Metadata {
        Metadata::new("synthetic", "CC0-1.0", "1.0")
    }

    fn unique(name: &str, extension: &str) -> PathBuf {
        let dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/wubi-cli-import-tests");
        fs::create_dir_all(&dir).expect("create test dir");
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        dir.join(format!("{name}-{}-{stamp}.{extension}", std::process::id()))
    }

    fn temp_prefix(path: &Path) -> String {
        format!(
            ".{}.tmp-",
            path.file_name().expect("file name").to_string_lossy()
        )
    }

    fn assert_no_leftovers(path: &Path) {
        let handle = DictionaryFile::new(path).expect("handle");
        assert!(
            !handle.lock_path().exists(),
            "lock file was not cleaned up: {}",
            handle.lock_path().display()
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

    fn cleanup(path: &Path) {
        if let Ok(handle) = DictionaryFile::new(path) {
            let _ = fs::remove_file(handle.backup_path());
            let _ = fs::remove_file(handle.lock_path());
        }
        let prefix = temp_prefix(path);
        if let Some(parent) = path.parent() {
            if let Ok(entries) = fs::read_dir(parent) {
                for entry in entries.flatten() {
                    if entry.file_name().to_string_lossy().starts_with(&prefix) {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
        let _ = fs::remove_file(path);
    }

    #[test]
    fn cancelled_import_keeps_the_existing_target_and_leaves_no_temporary_files() {
        let seed_source = unique("seed", "tsv");
        let source = unique("cancel-source", "tsv");
        let target = unique("cancel-target", "mldict");
        cleanup(&target);
        fs::write(&seed_source, format!("{HEADER}词典\told\t\t\t\t\t\t\n"))
            .expect("write seed TSV");

        let seeded = drive_import(
            ImportRequest::new(
                &seed_source,
                &target,
                ImportFormat::Tsv,
                WriteMode::Create,
                Some(metadata()),
            ),
            |_, _| {},
        )
        .expect("seed target");
        assert_eq!(seeded.entries, 1);
        let before = fs::read(&target).expect("read seeded target");

        let mut text = String::from(HEADER);
        let mut index = 0u64;
        while text.len() < 4 * 1024 * 1024 {
            text.push_str(&format!("词{index}\tword{index}\t\t\t\t\t\t\n"));
            index += 1;
        }
        fs::write(&source, text.as_bytes()).expect("write large TSV");

        let mut cancelled = false;
        let result = drive_import(
            ImportRequest::new(
                &source,
                &target,
                ImportFormat::Tsv,
                WriteMode::Update,
                Some(metadata()),
            ),
            |job, event| {
                if !cancelled {
                    if let ImportEvent::Progress(progress) = event {
                        if progress.stage == ImportStage::Reading {
                            job.cancel();
                            cancelled = true;
                        }
                    }
                }
            },
        );
        let error = result.expect_err("the cancelled import must not commit");
        assert!(error.contains("cancelled at"), "{error}");
        assert!(cancelled, "the test must cancel through ImportJob::cancel");
        assert_eq!(fs::read(&target).expect("read target"), before);
        assert!(!DictionaryFile::new(&target)
            .expect("handle")
            .backup_path()
            .exists());
        assert_no_leftovers(&target);

        cleanup(&target);
        let _ = fs::remove_file(&seed_source);
        let _ = fs::remove_file(&source);
    }
}
