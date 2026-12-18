//! `wubi-lexd.exe`: per-user lexicon service. Without arguments it serves the
//! current user's `\\.\pipe\WubiIME.Lex.<SID>` pipe. It loads the embedded
//! English vocabulary lazily on the first batch query and never logs words.

#![windows_subsystem = "windows"]

use std::process::ExitCode;

fn main() -> ExitCode {
    match std::env::args().skip(1).next().as_deref() {
        None => match wubi_lexd::server::serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::from(1)
            }
        },
        Some("--ping") => match wubi_lexd::client::ping(std::time::Duration::from_millis(500)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        },
        Some("--version") => ExitCode::SUCCESS,
        Some(_) => ExitCode::from(2),
    }
}
