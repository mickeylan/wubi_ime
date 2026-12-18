//! Offline release benchmark for the local input session and the per-user
//! lexicon service. It never installs, registers or downloads anything.
//!
//! Examples:
//!   cargo run --release -p wubi-lexd --example bench --offline
//!   cargo run --release -p wubi-lexd --example bench --offline -- --iterations 50
//!   wubi-lexd-bench --hold local     (prints READY, loads local data, sleeps)
//!   wubi-lexd-bench --hold service   (prints READY, loads only base table, sleeps)

#[cfg(not(windows))]
fn main() {
    eprintln!("the lexicon service benchmark is only available on Windows");
}

#[cfg(windows)]
fn main() {
    win::run();
}

#[cfg(windows)]
mod win {
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use wubi_ime_core::{config::Config, Mix, Session, Settings};
    use wubi_lex::english::EnglishLexicon;
    use wubi_lex::{AssociationIndex, Lexicon, PinyinLexicon, ReverseIndex};
    use wubi_lexd::client;
    use wubi_lexd::protocol::{QueryEnglish, QuerySettings};

    const PINYIN_FILE: &str = r"InputMethod\CHS\ChsPinyin.lex";
    const VISIBLE_WINDOW: u32 = 36;
    const RECENT_WINDOW_US: Duration = Duration::from_millis(100);

    struct Options {
        table: PathBuf,
        pinyin: PathBuf,
        iterations: usize,
        hold: Option<String>,
        skip_local: bool,
        skip_pipe: bool,
    }

    fn parse_args() -> Options {
        let mut options = Options {
            table: PathBuf::from("data/wubi.yaml"),
            pinyin: std::env::var_os("WINDIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
                .join(PINYIN_FILE),
            iterations: 30,
            hold: None,
            skip_local: false,
            skip_pipe: false,
        };
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--table" => options.table = PathBuf::from(args.next().expect("--table PATH")),
                "--pinyin" => options.pinyin = PathBuf::from(args.next().expect("--pinyin PATH")),
                "--iterations" => {
                    options.iterations = args
                        .next()
                        .and_then(|value| value.parse().ok())
                        .expect("--iterations N")
                }
                "--hold" => options.hold = Some(args.next().expect("--hold local|service")),
                "--skip-local" => options.skip_local = true,
                "--skip-pipe" => options.skip_pipe = true,
                other => panic!("unknown option: {other}"),
            }
        }
        options
    }

    fn percentile(mut samples: Vec<Duration>, fraction: f64) -> Duration {
        assert!(!samples.is_empty());
        samples.sort();
        let index = ((samples.len() - 1) as f64 * fraction).round() as usize;
        samples[index]
    }

    fn format_duration(duration: Duration) -> String {
        let us = duration.as_secs_f64() * 1_000_000.0;
        if us >= 1_000.0 {
            format!("{:.2} ms", us / 1_000.0)
        } else {
            format!("{:.0} us", us)
        }
    }

    fn report(label: &str, samples: &[Duration]) {
        let p50 = percentile(samples.to_vec(), 0.50);
        let p95 = percentile(samples.to_vec(), 0.95);
        let max = samples.iter().max().copied().unwrap_or_default();
        println!(
            "{label:<36} n={:<4} p50={:<10} p95={:<10} max={}",
            samples.len(),
            format_duration(p50),
            format_duration(p95),
            format_duration(max)
        );
    }

    fn load_local(options: &Options) -> (Arc<Lexicon>, Arc<Mix>, Arc<EnglishLexicon>) {
        let started = Instant::now();
        let lex = Arc::new(Lexicon::open_yaml(&options.table).expect("open base YAML"));
        let yaml_time = started.elapsed();
        let started = Instant::now();
        let pinyin = PinyinLexicon::open(&options.pinyin).expect("open ChsPinyin.lex");
        let pinyin_time = started.elapsed();
        let started = Instant::now();
        let codes = ReverseIndex::new(&lex);
        let codes_time = started.elapsed();
        let started = Instant::now();
        let english = EnglishLexicon::builtin();
        let english_time = started.elapsed();
        println!(
            "local-load: yaml={} pinyin={} reverse={} english={}",
            format_duration(yaml_time),
            format_duration(pinyin_time),
            format_duration(codes_time),
            format_duration(english_time)
        );
        println!(
            "local-data: entries={} pinyin_words={} reverse_codes={} english_words={}",
            lex.entry_count(),
            pinyin.len(),
            codes.len(),
            english.len()
        );
        let mix = Arc::new(Mix { pinyin, codes });
        (lex, mix, Arc::new(english))
    }

    fn local_session(mix: &Arc<Mix>, config: &Config) -> Session {
        let settings = Settings {
            auto_finalize: false,
            auto_finalize_at_5th_key: false,
            auto_finalize_for_mix: false,
            ..Settings::default()
        };
        let mut session = Session::new(settings);
        session.configure_english(config, &[]);
        session.set_mix(Some(Arc::clone(mix)));
        session
    }

    fn local_bench(options: &Options) {
        let (lex, mix, _english) = load_local(options);
        let config = Config::default();

        // One untimed session primes any lazy process state; every measured
        // run below starts from a fresh composition.
        let warmup = local_session(&mix, &config);
        std::mem::drop(warmup);

        let mut first_key = Vec::with_capacity(options.iterations);
        let mut y_page = Vec::with_capacity(options.iterations);
        let mut sequence_total = Vec::with_capacity(options.iterations);
        let mut sequence_key = Vec::with_capacity(options.iterations);
        let mut backspace = Vec::with_capacity(options.iterations);
        for _ in 0..options.iterations {
            let mut session = local_session(&mix, &config);
            let started = Instant::now();
            session.type_letter('y', &lex);
            first_key.push(started.elapsed());

            for _ in 0..4 {
                let started = Instant::now();
                session.page(1);
                y_page.push(started.elapsed());
            }
            session.escape();

            let mut session = local_session(&mix, &config);
            let started = Instant::now();
            for ch in "shanghai".chars() {
                let key = Instant::now();
                session.type_letter(ch, &lex);
                sequence_key.push(key.elapsed());
            }
            sequence_total.push(started.elapsed());

            let mut session = local_session(&mix, &config);
            for ch in "shanghai".chars() {
                session.type_letter(ch, &lex);
            }
            for _ in 0..8 {
                let started = Instant::now();
                session.backspace(&lex);
                backspace.push(started.elapsed());
            }
        }
        report("local y first key", &first_key);
        report("local y page next", &y_page);
        report("local shanghai sequence total", &sequence_total);
        report("local shanghai per key", &sequence_key);
        report("local shanghai backspace", &backspace);

        // Loading the association index is lazy in the service; measure it
        // separately rather than adding it to key-path timings.
        let started = Instant::now();
        let association = AssociationIndex::new(&lex, Some(&mix.pinyin));
        println!(
            "local association-index: {} items in {}",
            association.len(),
            format_duration(started.elapsed())
        );
    }

    fn wire_settings() -> QuerySettings {
        QuerySettings {
            pinyin_mix: true,
            max_candidates: 5,
            candidate_order: 0,
            candidate_encoding: true,
            pinyin_hint: true,
            dedup_candidates: true,
            group_candidates: true,
        }
    }

    fn wire_english() -> QueryEnglish {
        let default = Config::default();
        QueryEnglish {
            enabled: default.english_enabled,
            raw: default.english_raw,
            candidates: default.english_candidates,
            protect: default.english_protect,
            learn: default.english_learn,
            space: default.english_space,
            customary_case: default.english_case,
            mode: default.english_mode,
            personal: Vec::new(),
        }
    }

    fn pipe_probe(session: u64, buffer: &str) -> Duration {
        let started = Instant::now();
        client::query_probe(session, buffer, RECENT_WINDOW_US).expect("query_probe");
        started.elapsed()
    }

    fn pipe_refresh(session: u64, buffer: &str, start: u32) -> Duration {
        let started = Instant::now();
        client::query_refresh(session, buffer, false, start, VISIBLE_WINDOW, RECENT_WINDOW_US)
            .expect("query_refresh");
        started.elapsed()
    }

    fn pipe_bench(options: &Options) {
        if client::hello(Duration::from_millis(200)).is_err() {
            println!("pipe: service unavailable; skipping");
            return;
        }
        let session = ((std::process::id() as u64) << 32) | 0xBE11;
        let started = Instant::now();
        let configured = client::query_configure(
            session,
            &wire_settings(),
            Some(&wire_english()),
            "",
            Duration::from_secs(2),
        );
        match configured {
            Ok(generation) => println!(
                "pipe-configure: generation={generation} in {}",
                format_duration(started.elapsed())
            ),
            Err(error) => {
                println!("pipe: configure failed ({error}); skipping");
                return;
            }
        }

        // Warm the service-side session once before timing steady-state keys.
        for buffer in ["y", "shanghai", "shangha", "shangh", "shang", "shan", "sha", "sh", "s"] {
            let _ = pipe_refresh(session, buffer, 0);
            let _ = pipe_probe(session, buffer);
        }
        let started = Instant::now();
        match client::associate(session, "中国", true, 8, Duration::from_secs(2)) {
            Ok(hits) => println!(
                "pipe-associate: hits={} in {}",
                hits.len(),
                format_duration(started.elapsed())
            ),
            Err(error) => println!("pipe-associate: failed ({error})"),
        }

        let mut y_key = Vec::with_capacity(options.iterations);
        let mut y_page = Vec::with_capacity(options.iterations);
        let mut sequence_key = Vec::with_capacity(options.iterations);
        let mut sequence_total = Vec::with_capacity(options.iterations);
        let mut backspace = Vec::with_capacity(options.iterations);
        let mut refresh_only = Vec::with_capacity(options.iterations);
        let mut probe_only = Vec::with_capacity(options.iterations);
        for _ in 0..options.iterations {
            let mut key_time = Duration::ZERO;
            let started = Instant::now();
            probe_only.push(pipe_probe(session, "y"));
            let probe_elapsed = started.elapsed();
            let refresh_elapsed = pipe_refresh(session, "y", 0);
            refresh_only.push(refresh_elapsed);
            key_time += probe_elapsed + refresh_elapsed;
            y_key.push(key_time);

            for page in 1..=4u32 {
                y_page.push(pipe_refresh(session, "y", page * 5));
            }

            let mut prefix = String::new();
            let started = Instant::now();
            for ch in "shanghai".chars() {
                prefix.push(ch);
                let probe = pipe_probe(session, &prefix);
                let refresh = pipe_refresh(session, &prefix, 0);
                sequence_key.push(probe + refresh);
            }
            sequence_total.push(started.elapsed());

            for buffer in ["shangha", "shangh", "shang", "shan", "sha", "sh", "s"] {
                backspace.push(pipe_refresh(session, buffer, 0));
            }
        }
        report("pipe y first key (probe+refresh)", &y_key);
        report("pipe y probe only", &probe_only);
        report("pipe y refresh only", &refresh_only);
        report("pipe y page next", &y_page);
        report("pipe shanghai sequence total", &sequence_total);
        report("pipe shanghai per key", &sequence_key);
        report("pipe shanghai backspace", &backspace);
        let _ = client::query_close(session, RECENT_WINDOW_US);
    }

    fn hold(mode: &str, options: &Options) {
        match mode {
            "local" => {
                let (lex, mix, _english) = load_local(options);
                let config = Config::default();
                let mut session = local_session(&mix, &config);
                session.type_letter('y', &lex);
                // Touch the English and association paths a local host uses.
                let _ = session.hint(&wubi_lex::Candidate {
                    word: "computer".into(),
                    code: String::new(),
                    weight: 0,
                    exact: true,
                    pinyin: false,
                    english: true,
                });
                let association = AssociationIndex::new(&lex, Some(&mix.pinyin));
                // Keep the loaded data alive while the parent measures memory.
                println!("READY");
                let _ = std::io::stdout().flush();
                std::thread::sleep(Duration::from_secs(60));
                drop(association);
                drop(session);
            }
            "service" => {
                let lex = Lexicon::open_yaml(&options.table).expect("open base YAML");
                println!("service-hold-table-entries={}", lex.entry_count());
                // Keep only the base table, mirroring a host that delegates
                // mixed input and English lookup to wubi-lexd.
                println!("READY");
                let _ = std::io::stdout().flush();
                std::thread::sleep(Duration::from_secs(60));
                drop(lex);
            }
            other => panic!("unknown --hold mode: {other}"),
        }
    }

    pub fn run() {
        let options = parse_args();
        if let Some(mode) = options.hold.as_deref() {
            hold(mode, &options);
            return;
        }
        if !options.skip_local {
            local_bench(&options);
        }
        if !options.skip_pipe {
            pipe_bench(&options);
        }
    }
}
