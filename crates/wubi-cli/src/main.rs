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
use wubi_lex::mldict::{Dictionary, Metadata, FORMAT_MAJOR, FORMAT_MINOR};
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
  wubi mldict build <input.tsv> --out <file.mldict> --source NAME --license NAME
                    [--license-version VER] [--source-url URL] [--generated TEXT] [--language TAG]
  wubi mldict verify <file.mldict>
  wubi mldict query <file.mldict> <chinese>
  wubi mldict export <file.mldict> [--out PATH]

  mldict build/export never overwrite an existing output file.

  yaml table: `code: word1 word2 ...` or `code: [word1, word2]` or a block list of `- word`
              lines; candidate order = priority (first = default); code letters a-y, 1-4 long.
  default table: $WUBI_YAML (or $WUBI_TABLE), data/wubi.yaml, data/wubi.yml, wubi.yaml, wubi.yml;
                 if none exists, falls back to the installed Windows .lex read-only.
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

fn mldict_usage() -> &'static str {
    "usage:
  wubi mldict build <input.tsv> --out <file.mldict> --source NAME --license NAME
                    [--license-version VER] [--source-url URL] [--generated TEXT] [--language TAG]
  wubi mldict verify <file.mldict>
  wubi mldict query <file.mldict> <chinese>
  wubi mldict export <file.mldict> [--out PATH]

  TSV header: zh<TAB>en<TAB>pos<TAB>pinyin<TAB>wubi<TAB>frequency<TAB>ipa<TAB>example
  One row is one sense; rows with the same zh keep their order. Optional fields may be empty.
  build/export use create-new and refuse to overwrite an existing file."
}

fn run_mldict(args: &[String]) -> Result<(), String> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!("{}", mldict_usage());
        return Ok(());
    }
    match args[0].as_str() {
        "build" => mldict_build(&args[1..]),
        "verify" => mldict_verify(&args[1..]),
        "query" => mldict_query(&args[1..]),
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
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(need(args, i, "--out")?));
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
                    return Err("mldict build accepts one TSV input".to_string());
                }
                input = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }
    let input = input.ok_or_else(|| "mldict build requires <input.tsv>".to_string())?;
    let out = out.ok_or_else(|| "mldict build requires --out <file.mldict>".to_string())?;
    let source = source.ok_or_else(|| "mldict build requires --source NAME".to_string())?;
    let license = license.ok_or_else(|| "mldict build requires --license NAME".to_string())?;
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
    let dictionary = Dictionary::from_tsv_file(&input, metadata)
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

fn mldict_export(args: &[String]) -> Result<(), String> {
    let mut input: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(need(args, i, "--out")?));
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
    let input = input.ok_or_else(|| "mldict export requires <file.mldict>".to_string())?;
    let dictionary = Dictionary::open(&input)
        .map_err(|error| format!("{}: {error}", input.display()))?;
    match out {
        Some(path) => {
            dictionary
                .write_tsv_new(&path)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            eprintln!(
                "wrote {}: {} entries, {} senses",
                path.display(),
                dictionary.entry_count(),
                dictionary.sense_count()
            );
        }
        None => print!("{}", dictionary.to_tsv()),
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
