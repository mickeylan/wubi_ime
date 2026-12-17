//! `wubi-ai.exe`: the IME's local AI process. It hosts llama.cpp so that the
//! text service DLL stays small and a model crash never reaches the host app.
//!
//! Without arguments it serves the per-user pipe (started from the HKCU Run
//! key). Test modes:
//! - `--translate <text>`: load the model in-process and translate twice;
//! - `--ask <text>` / `--ping`: send a request to the running server.
//!
//! Common options: `--to <语言>`, `--model <gguf>`, `--dll-dir <dir>`, `--cpu`, `--verbose`.

#![windows_subsystem = "windows"]

// The popup is the same source the TSF DLL shows: one no-activate, buffered
// panel for both selection paths. Each process registers its own window class.
#[path = "../../wubi-tsf/src/ai_panel.rs"]
mod ai_panel;
mod browser;
#[path = "../../wubi-tsf/src/fullscreen.rs"]
mod fullscreen;
mod general;
mod gpu;
mod llama;
mod ocr;
mod screen_job;
mod screen_png;
mod screenshot;
mod screenshot_table;
mod server;
mod settings;
mod translate;
#[path = "../../wubi-tsf/src/ui_theme.rs"]
mod ui_theme;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use wubi_ai_proto::{win, Request, Response, Target};

enum Mode {
    Serve,
    Screen(String),
    Translate(String),
    Ask(String),
    Ping,
}

struct Args {
    mode: Mode,
    target: Target,
    model: Option<PathBuf>,
    dll_dir: PathBuf,
    gpu_layers: i32,
    verbose: bool,
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        mode: Mode::Serve,
        target: Target::Auto,
        model: None,
        dll_dir: exe_dir(),
        gpu_layers: -1,
        verbose: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--translate" => args.mode = Mode::Translate(value("--translate")?),
            "--ask" => args.mode = Mode::Ask(value("--ask")?),
            "--screen" => args.mode = Mode::Screen(value("--screen")?),
            "--ping" => args.mode = Mode::Ping,
            "--to" => args.target = Target::Lang(value("--to")?),
            "--model" => args.model = Some(value("--model")?.into()),
            "--dll-dir" => args.dll_dir = value("--dll-dir")?.into(),
            "--cpu" => args.gpu_layers = 0,
            "--verbose" => args.verbose = true,
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    Ok(args)
}

// Anonymous inherited pipes carry only a fixed command byte and completion marker.
// Give each session a fresh Win32 message queue, retaining only the inference thread.
const SCREEN_MODES: [&str; 5] = ["unified", "clipboard", "ocr", "translate", "table"];
fn screen_worker() -> ExitCode {
    use std::io::{Read, Write};
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut command = [0];
    while input.read_exact(&mut command).is_ok() {
        if command[0] != 255 { // connectivity check without creating a window
            let Some(&mode) = SCREEN_MODES.get(command[0] as usize) else { return ExitCode::FAILURE; };
            let session = std::thread::spawn(move || screenshot::run(mode, exe_dir()));
            match session.join() {
                Ok(Ok(())) => (),
                Ok(Err(message)) => unsafe {
                    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
                    MessageBoxW(None, &windows::core::HSTRING::from(message), windows::core::w!("牧龙截图"), MB_ICONERROR);
                },
                Err(_) => return ExitCode::FAILURE,
            }
        }
        if output.write_all(b"!").and_then(|_| output.flush()).is_err() { break; }
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    // A GUI-subsystem exe has no console; borrow the caller's for the test
    // modes. Redirected handles (pipes, files) are inherited regardless.
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--screen-worker")) {
        return screen_worker();
    }
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    let args = match parse_args() {
        Ok(args) => args,
        Err(e) => {
            eprintln!(
                "{e}\nusage: wubi-ai [--translate <text> | --ask <text> | --ping | --screen unified|clipboard|ocr|translate|table] [--to <语言>] [--model <gguf>] [--dll-dir <dir>] [--cpu] [--verbose]"
            );
            return ExitCode::from(2);
        }
    };
    llama::set_verbose(args.verbose);
    match &args.mode {
        Mode::Screen(task) => match screenshot::run(task, args.dll_dir.clone()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
                unsafe {
                    MessageBoxW(
                        None,
                        &windows::core::HSTRING::from(e),
                        windows::core::w!("牧龙截图"),
                        MB_ICONERROR,
                    );
                }
                ExitCode::from(1)
            }
        },
        Mode::Serve => match server::serve(args.dll_dir.clone()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::from(1)
            }
        },
        Mode::Translate(text) => translate_locally(&args, text),
        Mode::Ask(text) => ask(Request::Translate {
            id: 1,
            target: args.target.clone(),
            text: text.clone(),
        }),
        Mode::Ping => ask(Request::Ping),
    }
}

fn ask(request: Request) -> ExitCode {
    let started = Instant::now();
    let result = win::call(request, Duration::from_secs(90));
    eprintln!("{} ms", started.elapsed().as_millis());
    match result {
        Ok(Response::Text { text, .. }) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Ok(Response::Pong { model_ready }) => {
            println!("pong model_ready={model_ready}");
            ExitCode::SUCCESS
        }
        Ok(Response::Released { .. }) => {
            println!("released");
            ExitCode::SUCCESS
        }
        Ok(Response::Error { code, .. }) => {
            eprintln!("server error: {code:?}");
            ExitCode::from(6)
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(7)
        }
    }
}

fn translate_locally(args: &Args, text: &str) -> ExitCode {
    let started = Instant::now();
    let api = match llama::load(&args.dll_dir) {
        Ok(api) => api,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(3);
        }
    };
    for (name, desc, cpu) in llama::devices(api) {
        eprintln!("device: {name} ({desc}){}", if cpu { " [cpu]" } else { "" });
    }
    let model = args.model.clone().unwrap_or_else(settings::model_path);
    // `--cpu` wins; otherwise the saved CPU-only option decides.
    let gpu_layers = if args.gpu_layers >= 0 {
        args.gpu_layers
    } else {
        server::gpu_layers(settings::cpu_only())
    };
    let mut translator = match translate::Translator::load(api, &model, gpu_layers) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(4);
        }
    };
    eprintln!("model ready in {} ms", started.elapsed().as_millis());

    // Run twice: the first call includes one-off GPU warm-up.
    for round in 0..2 {
        let begin = Instant::now();
        match translator.translate(
            &args.target,
            text,
            begin + Duration::from_secs(120),
            &std::sync::atomic::AtomicBool::new(false),
        ) {
            Ok(out) => {
                eprintln!("round {round}: {} ms", begin.elapsed().as_millis());
                if round == 1 {
                    println!("{out}");
                }
            }
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(5);
            }
        }
    }
    ExitCode::SUCCESS
}
