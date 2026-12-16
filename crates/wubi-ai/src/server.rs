//! Per-user named pipe server. One worker thread owns the model; a request
//! that arrives while it is busy is answered `Busy` instead of queueing, so a
//! keystroke-driven client never waits behind an older translation.
//!
//! The model is loaded by the first translation rather than at startup, reused
//! for later ones, and freed again after [`IDLE_UNLOAD`] without a request, so
//! an idle IME holds no model memory or VRAM.

use std::fs::File;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::HSTRING;
use windows::Win32::Foundation::{LocalFree, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{FlushFileBuffers, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use wubi_ai_proto::win::CurrentUser;
use wubi_ai_proto::{read_request, write_response, ErrorCode, Request, Response, Target};

use crate::gpu::{self, GpuMemory};
use crate::settings;
use crate::translate::{TranslateError, Translator};

/// Longest a single translation may run before it is abandoned. The first
/// translation after an idle unload also loads the model out of this budget.
const JOB_DEADLINE: Duration = Duration::from_secs(60);
/// How often the worker re-reads the AI switch and model path, so a change in
/// the settings app swaps or frees the model without a restart.
const SETTINGS_POLL: Duration = Duration::from_secs(5);
/// A loaded model is freed (and its VRAM returned) after this long unused.
const IDLE_UNLOAD: Duration = Duration::from_secs(60);
const MAX_INSTANCES: u32 = 8;
const BUFFER: u32 = 64 * 1024;
/// How long the settings app waits for the release button to be acknowledged.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    /// AI is on and a usable model is configured, but nothing is loaded: the
    /// next translation loads it.
    Idle,
    Loading,
    Ready,
    NoModel,
}

/// The model configuration the settings currently ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TargetModel {
    path: PathBuf,
    /// `0` keeps every layer on the CPU, `-1` offloads all of them to the GPU.
    gpu_layers: i32,
}

/// Layers offloaded to the GPU: all of them unless the user chose CPU only.
pub(crate) fn gpu_layers(cpu_only: bool) -> i32 {
    if cpu_only { 0 } else { -1 }
}

fn target_model() -> TargetModel {
    TargetModel { path: settings::model_path(), gpu_layers: gpu_layers(settings::cpu_only()) }
}

/// Whether a model idle for `idle` should be freed.
fn idle_expired(idle: Duration) -> bool {
    idle >= IDLE_UNLOAD
}

/// A loaded model kept for the next translation. A resident model (large,
/// idle GPU) is never freed by the idle deadline.
struct Loaded {
    target: TargetModel,
    translator: Translator,
    last_used: Instant,
    resident: bool,
}

struct Shared {
    status: Mutex<Status>,
    busy: AtomicBool,
}

enum Msg {
    /// Re-read the settings; also retries a model that failed to load.
    Reload,
    Job { target: Target, text: String, reply: Sender<Result<String, ErrorCode>> },
    /// Free the model now; the next translation loads it again.
    Release { reply: Sender<()> },
}

/// Whether an idle model should be freed. Resident models wait for an explicit
/// release or a settings change instead.
fn unload_due(resident: bool, idle: Duration) -> bool {
    !resident && idle_expired(idle)
}

/// Whether the startup/reload path may load the model before it is needed.
fn may_preload(released: bool, allowed: bool) -> bool {
    !released && allowed
}

fn model_bytes(target: &TargetModel) -> u64 {
    std::fs::metadata(&target.path).map_or(0, |file| file.len())
}

fn load_model(api: &'static crate::llama::Api, want: &TargetModel, resident: bool) -> Option<Loaded> {
    match Translator::load(api, &want.path, want.gpu_layers) {
        Ok(translator) => Some(Loaded {
            target: want.clone(),
            translator,
            last_used: Instant::now(),
            resident,
        }),
        Err(e) => {
            eprintln!("{e}");
            None
        }
    }
}

// An elevated token may default to the Administrators group as owner. The
// client requires the exact user SID, independently of who has access.
fn pipe_sddl(sid: &str) -> String {
    format!("O:{sid}D:P(A;;GA;;;{sid})(A;;GA;;;SY)")
}

#[test]
fn private_pipe_passes_client_owner_check() {
    let user = CurrentUser::get().unwrap();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let name = format!("{}.test.{}", user.pipe_name(), std::process::id());
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(pipe_sddl(&user.sid)), SDDL_REVISION_1, &mut sd, None,
        ).unwrap();
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let handle = CreateNamedPipeW(
            &HSTRING::from(name.as_str()), PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1, BUFFER, BUFFER, 0, Some(&attrs),
        );
        LocalFree(Some(HLOCAL(sd.0)));
        assert!(!handle.is_invalid());
        let _server = File::from_raw_handle(handle.0);
        let client = File::options().read(true).write(true).open(name).unwrap();
        assert!(wubi_ai_proto::win::owned_by(HANDLE(client.as_raw_handle()), &user));
    }
}

pub fn serve(dll_dir: PathBuf) -> Result<(), String> {
    let user = CurrentUser::get().map_err(|e| format!("current user: {e}"))?;
    let name = user.pipe_name();
    // Only this user and SYSTEM may open the pipe; P blocks inherited ACEs.
    let sddl = pipe_sddl(&user.sid);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&HSTRING::from(sddl), SDDL_REVISION_1, &mut sd, None) }
        .map_err(|e| format!("pipe security descriptor: {e}"))?;
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };

    let shared = Arc::new(Shared { status: Mutex::new(Status::Idle), busy: AtomicBool::new(false) });
    let (tx, rx) = mpsc::channel();
    {
        let shared = shared.clone();
        std::thread::spawn(move || worker(dll_dir, shared, rx));
    }
    let _ = tx.send(Msg::Reload);

    // The page watcher shares this process and its local model; it keeps
    // running when AI is switched off and simply shows nothing then.
    crate::browser::start();

    let mut first = true;
    loop {
        let flags = if first { PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE } else { PIPE_ACCESS_DUPLEX };
        let pipe = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(name.as_str()),
                flags,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                MAX_INSTANCES,
                BUFFER,
                BUFFER,
                0,
                Some(&attrs),
            )
        };
        if pipe.is_invalid() {
            let err = windows::core::Error::from_win32();
            unsafe { LocalFree(Some(HLOCAL(sd.0))) };
            return Err(if first {
                format!("another wubi-ai is already serving {name} ({err})")
            } else {
                format!("CreateNamedPipe: {err}")
            });
        }
        first = false;
        match unsafe { ConnectNamedPipe(pipe, None) } {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            Err(_) => {
                drop(unsafe { File::from_raw_handle(pipe.0) });
                continue;
            }
        }
        let file = unsafe { File::from_raw_handle(pipe.0) };
        let (shared, tx) = (shared.clone(), tx.clone());
        std::thread::spawn(move || handle_client(file, &shared, &tx));
    }
}

/// Answers one request, then closes the connection.
fn handle_client(mut pipe: File, shared: &Shared, tx: &Sender<Msg>) {
    let response = match read_request(&mut pipe) {
        Ok(Request::Ping) => Response::Pong { model_ready: *shared.status.lock().unwrap() == Status::Ready },
        Ok(Request::Translate { id, target, text }) => match translate(shared, tx, target, text) {
            Ok(text) => Response::Text { id, text },
            Err(code) => Response::Error { id, code },
        },
        Ok(Request::Release) => release(shared, tx),
        Err(wubi_ai_proto::ProtoError::TooLarge(_)) => Response::Error { id: 0, code: ErrorCode::TooLong },
        Err(_) => Response::Error { id: 0, code: ErrorCode::BadRequest },
    };
    if write_response(&mut pipe, &response).is_ok() {
        // Wait until the client has read the reply before the handle closes.
        let _ = unsafe { FlushFileBuffers(HANDLE(pipe.as_raw_handle())) };
    }
}

/// Frees the model on the owning worker thread. A running translation cannot be
/// interrupted, so it is reported as busy instead of queued behind it.
fn release(shared: &Shared, tx: &Sender<Msg>) -> Response {
    {
        let status = *shared.status.lock().unwrap();
        if shared.busy.load(Ordering::Acquire) || status == Status::Loading {
            return Response::Error { id: 0, code: ErrorCode::Busy };
        }
    }
    let (reply, answer) = mpsc::channel();
    if tx.send(Msg::Release { reply }).is_err() {
        return Response::Error { id: 0, code: ErrorCode::Failed };
    }
    match answer.recv_timeout(RELEASE_TIMEOUT) {
        Ok(()) => Response::Released { model_ready: false },
        Err(_) => Response::Error { id: 0, code: ErrorCode::Failed },
    }
}

fn translate(shared: &Shared, tx: &Sender<Msg>, target: Target, text: String) -> Result<String, ErrorCode> {
    match *shared.status.lock().unwrap() {
        // Both mean "a job may be started now": Idle loads the model on the way.
        Status::Ready | Status::Idle => {}
        Status::Loading => return Err(ErrorCode::Loading),
        Status::NoModel => {
            // The user may have fixed the model path in settings since.
            let _ = tx.send(Msg::Reload);
            return Err(ErrorCode::NoModel);
        }
    }
    if shared.busy.swap(true, Ordering::AcqRel) {
        return Err(ErrorCode::Busy);
    }
    let (reply, answer) = mpsc::channel();
    if tx.send(Msg::Job { target, text, reply }).is_err() {
        shared.busy.store(false, Ordering::Release);
        return Err(ErrorCode::Failed);
    }
    answer.recv_timeout(JOB_DEADLINE + Duration::from_secs(5)).unwrap_or(Err(ErrorCode::Failed))
}

fn worker(dll_dir: PathBuf, shared: Arc<Shared>, rx: Receiver<Msg>) {
    let set_status = |s| *shared.status.lock().unwrap() = s;
    let api = match crate::llama::load(&dll_dir) {
        Ok(api) => Some(api),
        Err(e) => {
            eprintln!("{e}");
            None
        }
    };
    // A small or unknown GPU keeps the on-demand path: nothing is loaded until
    // the first translation, and an idle model is dropped after a minute. A
    // large, idle GPU preloads the model and keeps it resident instead.
    let mut model: Option<Loaded> = None;
    // A configuration that failed to load is retried only on request, not every poll.
    let mut failed: Option<TargetModel> = None;
    // Set by the settings app's release button; the next translation clears it.
    let mut released = false;
    // Backend and VRAM are stable for the process lifetime; a new GPU package
    // or driver change restarts wubi-ai.
    let gpu_backend = api.is_some_and(|api| crate::llama::devices(api).iter().any(|device| !device.2));
    let gpu: Option<GpuMemory> = api.and_then(|_| gpu::detect());
    loop {
        // Wake up no later than the idle deadline of the loaded model.
        let wait = match &model {
            Some(loaded) if loaded.resident => SETTINGS_POLL,
            Some(loaded) => IDLE_UNLOAD.saturating_sub(loaded.last_used.elapsed()).min(SETTINGS_POLL),
            None => SETTINGS_POLL,
        };
        let (msg, polled) = match rx.recv_timeout(wait.max(Duration::from_millis(50))) {
            Ok(msg) => (msg, false),
            Err(mpsc::RecvTimeoutError::Timeout) => (Msg::Reload, true),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        // Freeing the model here, on the worker thread that owns it, returns
        // its weights and context memory to the driver.
        if model.as_ref().is_some_and(|loaded| unload_due(loaded.resident, loaded.last_used.elapsed())) {
            model = None;
            set_status(Status::Idle);
        }
        match msg {
            Msg::Reload => {
                if !settings::enabled() {
                    // Frees the VRAM while AI features are off.
                    model = None;
                    failed = None;
                    set_status(Status::NoModel);
                    continue;
                }
                // Without the llama.cpp DLLs no model can load, at any time.
                if api.is_none() {
                    model = None;
                    failed = None;
                    set_status(Status::NoModel);
                    continue;
                }
                let want = target_model();
                if model.as_ref().is_some_and(|loaded| loaded.target == want) {
                    set_status(Status::Ready);
                    continue;
                }
                // Another file, or another CPU/GPU choice: free the old model
                // before deciding whether to preload the new one.
                model = None;
                if polled && failed.as_ref() == Some(&want) {
                    set_status(Status::NoModel);
                    continue;
                }
                failed = None;
                if may_preload(
                    released,
                    gpu::preload_allowed(settings::cpu_only(), gpu_backend, gpu, model_bytes(&want)),
                ) {
                    // Loading here keeps the first translation fast. A request
                    // arriving meanwhile is answered `Loading`, not queued.
                    set_status(Status::Loading);
                    let loaded = api.and_then(|api| load_model(api, &want, true));
                    failed = loaded.is_none().then(|| want.clone());
                    model = loaded;
                    set_status(if model.is_some() { Status::Ready } else { Status::NoModel });
                } else {
                    set_status(Status::Idle);
                }
            }
            Msg::Job { target, text, reply } => {
                let deadline = Instant::now() + JOB_DEADLINE;
                released = false;
                let want = target_model();
                if model.as_ref().is_none_or(|loaded| loaded.target != want) {
                    // Free the previous model before the new one claims memory.
                    drop(model.take());
                    set_status(Status::Loading);
                    // On a large, idle GPU keep the model resident again;
                    // otherwise the idle deadline frees it.
                    let resident =
                        gpu::preload_allowed(settings::cpu_only(), gpu_backend, gpu, model_bytes(&want));
                    let loaded = api.and_then(|api| load_model(api, &want, resident));
                    failed = loaded.is_none().then(|| want.clone());
                    model = loaded;
                    set_status(if model.is_some() { Status::Ready } else { Status::NoModel });
                }
                let result = match model.as_mut() {
                    Some(loaded) => {
                        let result = loaded.translator.translate(&target, &text, deadline).map_err(|e| match e {
                            TranslateError::TooLong => ErrorCode::TooLong,
                            TranslateError::Failed(_) => ErrorCode::Failed,
                        });
                        // A failed call still counts as use: keep the model for
                        // the retry instead of reloading it.
                        loaded.last_used = Instant::now();
                        result
                    }
                    None => Err(ErrorCode::NoModel),
                };
                drop(text);
                shared.busy.store(false, Ordering::Release);
                let _ = reply.send(result);
            }
            Msg::Release { reply } => {
                // Drop on this thread so llama.cpp returns the VRAM here.
                model = None;
                failed = None;
                released = true;
                set_status(if settings::enabled() && api.is_some() {
                    Status::Idle
                } else {
                    Status::NoModel
                });
                let _ = reply.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_only_keeps_every_layer_off_the_gpu() {
        assert_eq!(gpu_layers(true), 0, "pure CPU mode must not offload a layer");
        assert_eq!(gpu_layers(false), -1, "the default offloads every layer");
    }

    #[test]
    fn a_model_is_freed_only_once_it_has_been_idle_a_minute() {
        assert!(!idle_expired(Duration::from_secs(59)));
        assert!(idle_expired(IDLE_UNLOAD));
        assert!(idle_expired(Duration::from_secs(61)));
    }

    #[test]
    fn resident_models_wait_for_release_or_a_settings_change() {
        assert!(unload_due(false, Duration::from_secs(61)), "on-demand model expires");
        assert!(!unload_due(true, Duration::from_secs(3600)), "preloaded model stays");
        assert!(!unload_due(false, Duration::from_secs(59)));
    }

    #[test]
    fn a_manual_release_blocks_the_next_preload_until_translation() {
        assert!(may_preload(false, true));
        assert!(!may_preload(true, true), "release suppresses auto-load");
        assert!(!may_preload(false, false), "policy refuses this GPU");
    }

    #[test]
    fn a_model_loads_only_for_the_configured_file_and_backend() {
        let gpu = TargetModel { path: PathBuf::from("a.gguf"), gpu_layers: gpu_layers(false) };
        let cpu = TargetModel { path: PathBuf::from("a.gguf"), gpu_layers: gpu_layers(true) };
        let other = TargetModel { path: PathBuf::from("b.gguf"), gpu_layers: gpu_layers(false) };
        assert_eq!(gpu, TargetModel { path: PathBuf::from("a.gguf"), gpu_layers: -1 });
        assert_ne!(gpu, cpu, "switching to CPU only must reload the model");
        assert_ne!(gpu, other, "switching the file must reload the model");
    }
}
