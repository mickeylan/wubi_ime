//! Parent/child control for the screenshot worker.
//!
//! The worker is the same executable started with `--screen-worker`. Its stdin
//! and stdout are anonymous inherited pipes owned by the AI service: only a
//! fixed command byte (plus two bounded bytes for a manual operation) crosses
//! them, and only a fixed reply crosses back. No pixels, path or user text is
//! part of this protocol.
//!
//! Status queries never start the worker. A manual load/test started by the
//! user may start it; the worker then loads the configured model on its own
//! inference thread, while screenshots keep using that same thread and cache.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ExitCode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use wubi_ai_proto::{
    ErrorCode, ManageAction, MemoryBasis, ModelState, Purpose, StatusNote, StatusSnapshot,
};

use crate::screen_job::{self, ImageStatus};
use crate::{screenshot, settings};

/// The one argument that turns this executable into the screenshot worker.
pub const WORKER_ARG: &str = "--screen-worker";
/// Status: read the inference thread's real cache, never start a process.
const CMD_STATUS: u8 = 0xE0;
/// Manage: followed by an action byte and a purpose byte.
const CMD_MANAGE: u8 = 0xE1;
/// Cancel the manual operation currently running, if any.
const CMD_CANCEL: u8 = 0xE2;
/// Connectivity check from the existing tray path.
const PING: u8 = 0xFF;

const REPLY_TAG: u8 = 0xB7;
const REPLY_KIND_STATUS: u8 = 0;
const REPLY_KIND_MANAGED: u8 = 1;
const HEADER: usize = 22;
const STATUS_TIMEOUT: Duration = Duration::from_secs(2);
const MANAGE_TIMEOUT: Duration = Duration::from_secs(122);

const FLAG_AI_ENABLED: u8 = 1 << 0;
const FLAG_OCR_CONFIGURED: u8 = 1 << 1;
const FLAG_VISION_CONFIGURED: u8 = 1 << 2;
const FLAG_HAS_BYTES: u8 = 1 << 3;
const FLAG_BUSY: u8 = 1 << 4;

/// One bounded management/status reply. `model` is a file name only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub kind: u8,
    pub purpose: Option<Purpose>,
    pub state: ModelState,
    pub error: Option<ErrorCode>,
    pub failure: Option<(Purpose, ErrorCode)>,
    pub model: Option<String>,
    pub model_bytes: Option<u64>,
    pub ai_enabled: bool,
    pub ocr_configured: bool,
    pub vision_configured: bool,
    pub busy: bool,
    pub elapsed_ms: u32,
}

fn error_byte(code: ErrorCode) -> u8 {
    match code {
        ErrorCode::NoModel => 1,
        ErrorCode::Busy => 2,
        ErrorCode::TooLong => 3,
        ErrorCode::Failed => 4,
        ErrorCode::BadRequest => 5,
        ErrorCode::Loading => 6,
        ErrorCode::Unsupported => 7,
    }
}

fn error_from_byte(value: u8) -> Option<ErrorCode> {
    Some(match value {
        0 => return None,
        1 => ErrorCode::NoModel,
        2 => ErrorCode::Busy,
        3 => ErrorCode::TooLong,
        4 => ErrorCode::Failed,
        5 => ErrorCode::BadRequest,
        6 => ErrorCode::Loading,
        7 => ErrorCode::Unsupported,
        _ => return None,
    })
}

fn purpose_byte(purpose: Purpose) -> u8 {
    match purpose {
        Purpose::Translation => 0,
        Purpose::General => 1,
        Purpose::Ocr => 2,
        Purpose::Vision => 3,
    }
}

fn purpose_from_byte(value: u8) -> Option<Purpose> {
    Purpose::ALL
        .iter()
        .copied()
        .find(|purpose| purpose_byte(*purpose) == value)
}

fn state_byte(state: ModelState) -> u8 {
    match state {
        ModelState::NotLoaded => 0,
        ModelState::Loading => 1,
        ModelState::Ready => 2,
        ModelState::Running => 3,
        ModelState::Unloading => 4,
        ModelState::Failed => 5,
    }
}

fn state_from_byte(value: u8) -> Option<ModelState> {
    Some(match value {
        0 => ModelState::NotLoaded,
        1 => ModelState::Loading,
        2 => ModelState::Ready,
        3 => ModelState::Running,
        4 => ModelState::Unloading,
        5 => ModelState::Failed,
        _ => return None,
    })
}

fn action_byte(action: ManageAction) -> u8 {
    match action {
        ManageAction::Load => 0,
        ManageAction::Unload => 1,
        ManageAction::Test => 2,
    }
}

fn action_from_byte(value: u8) -> Option<ManageAction> {
    Some(match value {
        0 => ManageAction::Load,
        1 => ManageAction::Unload,
        2 => ManageAction::Test,
        _ => return None,
    })
}

fn valid_model_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= wubi_ai_proto::MAX_MODEL_NAME
        && !matches!(name, "." | "..")
        && !name
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\\' | '/'))
}

/// Encodes one reply with a strict upper bound. A malformed model name is
/// dropped rather than sent, so a status can never smuggle a path.
fn encode(reply: &Reply) -> io::Result<Vec<u8>> {
    let model = reply
        .model
        .as_deref()
        .filter(|name| valid_model_name(name))
        .unwrap_or("");
    if model.len() > u16::MAX as usize || HEADER + model.len() > wubi_ai_proto::MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "management reply is too large",
        ));
    }
    let mut bytes = Vec::with_capacity(HEADER + model.len());
    bytes.push(REPLY_TAG);
    bytes.push(reply.kind);
    bytes.push(reply.purpose.map_or(0, purpose_byte));
    bytes.push(state_byte(reply.state));
    bytes.push(reply.error.map_or(0, error_byte));
    let model_bytes = if model.is_empty() {
        None
    } else {
        reply.model_bytes
    };
    let mut flags = 0u8;
    flags |= if reply.ai_enabled { FLAG_AI_ENABLED } else { 0 };
    flags |= if reply.ocr_configured { FLAG_OCR_CONFIGURED } else { 0 };
    flags |= if reply.vision_configured { FLAG_VISION_CONFIGURED } else { 0 };
    flags |= if model_bytes.is_some() { FLAG_HAS_BYTES } else { 0 };
    flags |= if reply.busy { FLAG_BUSY } else { 0 };
    bytes.push(flags);
    bytes.extend_from_slice(&(model.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&model_bytes.unwrap_or(0).to_le_bytes());
    bytes.extend_from_slice(&reply.elapsed_ms.to_le_bytes());
    let (failure_purpose, failure_error) = reply
        .failure
        .map_or((0, 0), |(purpose, code)| (purpose_byte(purpose), error_byte(code)));
    bytes.push(failure_purpose);
    bytes.push(failure_error);
    bytes.extend_from_slice(model.as_bytes());
    Ok(bytes)
}

fn read_exact_bounded(r: &mut impl Read, len: usize) -> io::Result<Vec<u8>> {
    if len > HEADER + wubi_ai_proto::MAX_MODEL_NAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "management reply is too large",
        ));
    }
    let mut bytes = vec![0u8; len];
    r.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> io::Result<Reply> {
    if bytes.len() < HEADER || bytes[0] != REPLY_TAG {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad management reply header",
        ));
    }
    let kind = bytes[1];
    if !matches!(kind, REPLY_KIND_STATUS | REPLY_KIND_MANAGED) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown management reply kind",
        ));
    }
    let purpose = match bytes[2] {
        0 => None,
        value => Some(
            purpose_from_byte(value)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unknown purpose"))?,
        ),
    };
    let state = state_from_byte(bytes[3])
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unknown model state"))?;
    let error = if bytes[4] == 0 {
        None
    } else {
        Some(error_from_byte(bytes[4]).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "unknown error code")
        })?)
    };
    let flags = bytes[5];
    let model_len = u16::from_le_bytes([bytes[6], bytes[7]]) as usize;
    if model_len > wubi_ai_proto::MAX_MODEL_NAME || HEADER + model_len != bytes.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "management model length is invalid",
        ));
    }
    let model_bytes = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
    let elapsed_ms = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
    let failure = match bytes[20] {
        0 => None,
        value => {
            let purpose = purpose_from_byte(value).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "unknown failure purpose")
            })?;
            let code = error_from_byte(bytes[21]).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "unknown failure error")
            })?;
            Some((purpose, code))
        }
    };
    if bytes[20] == 0 && bytes[21] != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "failure error without a purpose",
        ));
    }
    let model = if model_len == 0 {
        None
    } else {
        let model = std::str::from_utf8(&bytes[HEADER..])
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "model name is not UTF-8"))?;
        if !valid_model_name(model) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid model name",
            ));
        }
        Some(model.to_owned())
    };
    if state == ModelState::Failed && error.is_none() && failure.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "failed state without an error",
        ));
    }
    Ok(Reply {
        kind,
        purpose,
        state,
        error,
        failure,
        model,
        model_bytes: (flags & FLAG_HAS_BYTES != 0).then_some(model_bytes),
        ai_enabled: flags & FLAG_AI_ENABLED != 0,
        ocr_configured: flags & FLAG_OCR_CONFIGURED != 0,
        vision_configured: flags & FLAG_VISION_CONFIGURED != 0,
        busy: flags & FLAG_BUSY != 0,
        elapsed_ms,
    })
}

fn write_reply(out: &mut impl Write, reply: &Reply) -> io::Result<()> {
    let bytes = encode(reply)?;
    out.write_all(&bytes)?;
    out.flush()
}

/// Writes the single completion/connectivity marker and flushes it. Stdout is
/// line buffered, so a one-byte marker without a newline stays in the buffer
/// and the parent blocks in `read_exact` until this process exits. Every marker
/// path (ping, completed screenshot, refused screenshot while busy) goes
/// through here so none of them can forget the flush.
fn write_ack(out: &mut impl Write) -> io::Result<()> {
    out.write_all(b"!")?;
    out.flush()
}

fn read_reply(input: &mut impl Read) -> io::Result<Reply> {
    let header = read_exact_bounded(input, HEADER)?;
    if header[0] != REPLY_TAG {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad management reply tag",
        ));
    }
    let model_len = u16::from_le_bytes([header[6], header[7]]) as usize;
    let model = read_exact_bounded(input, model_len)?;
    let mut bytes = header;
    bytes.extend_from_slice(&model);
    decode(&bytes)
}

/// Everything the parent sends. Bounded to three bytes; no text or path.
fn command_status() -> [u8; 1] {
    [CMD_STATUS]
}

fn command_manage(action: ManageAction, purpose: Purpose) -> [u8; 3] {
    [CMD_MANAGE, action_byte(action), purpose_byte(purpose)]
}

// ---------------------------------------------------------------------------
// Worker side
// ---------------------------------------------------------------------------

fn worker_flags() -> (bool, bool, bool) {
    (
        settings::enabled(),
        screen_job::configured_paths(Purpose::Ocr).is_some(),
        screen_job::configured_paths(Purpose::Vision).is_some(),
    )
}

fn reply_from_status(status: &ImageStatus) -> Reply {
    let (ai_enabled, ocr_configured, vision_configured) = worker_flags();
    let mut error = status.error;
    if status.state == ModelState::Failed && error.is_none() && status.failure.is_none() {
        error = Some(ErrorCode::Failed);
    }
    Reply {
        kind: REPLY_KIND_STATUS,
        purpose: status.purpose,
        state: status.state,
        error,
        failure: status.failure,
        model: status.model.clone(),
        model_bytes: status.model_bytes,
        ai_enabled,
        ocr_configured,
        vision_configured,
        busy: screen_job::busy(),
        elapsed_ms: 0,
    }
}

/// The child process's command loop. It keeps the existing screenshot sessions
/// and adds bounded management; a manual operation runs on its own thread so a
/// cancel byte can still be read while the inference thread is busy.
pub fn service() -> ExitCode {
    use std::io::{stdin, stdout};

    let dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(PathBuf::from))
        .unwrap_or_default();
    let mut input = stdin().lock();
    let out = Arc::new(Mutex::new(stdout()));
    let session_out = out.clone();
    let mut management: Option<std::thread::JoinHandle<()>> = None;
    let mut cancel = Arc::new(AtomicBool::new(false));
    let mut command = [0u8; 1];
    while input.read_exact(&mut command).is_ok() {
        if management.as_ref().is_some_and(|handle| handle.is_finished()) {
            if let Some(handle) = management.take() {
                let _ = handle.join();
            }
        }
        match command[0] {
            PING => (),
            mode @ 0..=4 => {
                // The parent serializes modes, so this cannot overlap a manual
                // operation. Keep the old marker even if it somehow does.
                let Some(task) = crate::SCREEN_MODES.get(mode as usize) else {
                    return ExitCode::FAILURE;
                };
                if management.is_some() {
                    if let Ok(mut output) = session_out.lock() {
                        if write_ack(&mut *output).is_err() {
                            break;
                        }
                    }
                    continue;
                }
                let task = task.to_string();
                let dir = dir.clone();
                let session = std::thread::spawn(move || screenshot::run(&task, dir));
                match session.join() {
                    Ok(Ok(())) => (),
                    Ok(Err(message)) => unsafe {
                        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
                        MessageBoxW(
                            None,
                            &windows::core::HSTRING::from(message),
                            windows::core::w!("牧龙截图"),
                            MB_ICONERROR,
                        );
                    },
                    Err(_) => return ExitCode::FAILURE,
                }
            }
            CMD_STATUS => {
                let reply = reply_from_status(&screen_job::image_status());
                if let Ok(mut output) = out.lock() {
                    if write_reply(&mut *output, &reply).is_err() {
                        break;
                    }
                }
            }
            CMD_MANAGE => {
                let mut extra = [0u8; 2];
                if input.read_exact(&mut extra).is_err() {
                    break;
                }
                let Some(action) = action_from_byte(extra[0]) else {
                    return ExitCode::FAILURE;
                };
                let Some(purpose) = purpose_from_byte(extra[1]) else {
                    return ExitCode::FAILURE;
                };
                if management.is_some() || screen_job::busy() {
                    let mut reply = reply_from_status(&screen_job::image_status());
                    reply.kind = REPLY_KIND_MANAGED;
                    reply.purpose = Some(purpose);
                    reply.error = Some(ErrorCode::Busy);
                    if let Ok(mut output) = out.lock() {
                        if write_reply(&mut *output, &reply).is_err() {
                            break;
                        }
                    }
                    continue;
                }
                let started = Instant::now();
                let flag = Arc::new(AtomicBool::new(false));
                cancel = flag.clone();
                let output = out.clone();
                let dir = dir.clone();
                management = Some(std::thread::spawn(move || {
                    let report = screen_job::image_manage(purpose, action, flag, &dir);
                    let status = screen_job::image_status();
                    let mut reply = reply_from_status(&status);
                    reply.kind = REPLY_KIND_MANAGED;
                    reply.purpose = Some(purpose);
                    reply.state = report.state;
                    reply.error = report.error;
                    reply.elapsed_ms =
                        started.elapsed().as_millis().min(u32::MAX as u128) as u32;
                    if let Ok(mut output) = output.lock() {
                        let _ = write_reply(&mut *output, &reply);
                    }
                }));
            }
            CMD_CANCEL => cancel.store(true, Ordering::Release),
            _ => return ExitCode::FAILURE,
        }
        // A ping and a finished screenshot answer with the same marker. Status
        // and management already sent a framed reply, and cancel never answers;
        // an unknown command returned above. A refused screenshot (worker busy)
        // sent its marker in its own arm and continued.
        if command[0] == PING || matches!(command[0], 0..=4) {
            if let Ok(mut output) = out.lock() {
                if write_ack(&mut *output).is_err() {
                    break;
                }
            }
        }
    }
    cancel.store(true, Ordering::Release);
    if let Some(handle) = management.take() {
        let _ = handle.join();
    }
    ExitCode::SUCCESS
}

// ---------------------------------------------------------------------------
// Parent side
// ---------------------------------------------------------------------------

struct Worker {
    child: Child,
}

#[derive(Default)]
struct Manager {
    worker: Option<Worker>,
}

fn manager() -> &'static Mutex<Manager> {
    static MANAGER: OnceLock<Mutex<Manager>> = OnceLock::new();
    MANAGER.get_or_init(|| Mutex::new(Manager::default()))
}

fn busy_flag() -> &'static AtomicBool {
    static BUSY: AtomicBool = AtomicBool::new(false);
    &BUSY
}

/// Whether this service currently owns a live worker child. It is updated
/// whenever the manager drops or creates one, so a busy status can avoid
/// presenting a stale cache as a running worker's state.
fn worker_present() -> &'static AtomicBool {
    static PRESENT: AtomicBool = AtomicBool::new(false);
    &PRESENT
}

fn last_reply() -> &'static Mutex<Option<Reply>> {
    static LAST: OnceLock<Mutex<Option<Reply>>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new(None))
}

fn active_manage() -> &'static Mutex<Option<(u32, Arc<AtomicBool>, Purpose, ManageAction)>> {
    static ACTIVE: OnceLock<Mutex<Option<(u32, Arc<AtomicBool>, Purpose, ManageAction)>>> =
        OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(None))
}

/// The manual operation that currently owns the worker, if any. Status uses it
/// to show that purpose's real phase instead of a generic "worker busy" note;
/// the operation itself is not queried, so this never blocks a screenshot.
fn active_operation() -> Option<(Purpose, ManageAction)> {
    active_manage().lock().ok().and_then(|active| {
        active
            .as_ref()
            .map(|(_, _, purpose, action)| (*purpose, *action))
    })
}

fn remember(reply: &Reply) {
    if let Ok(mut last) = last_reply().lock() {
        *last = Some(reply.clone());
    }
}

fn forget_reply() {
    if let Ok(mut last) = last_reply().lock() {
        *last = None;
    }
}

#[cfg(not(test))]
fn spawn_worker() -> Option<Child> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent().map(PathBuf::from)?;
    std::process::Command::new(exe)
        .arg(WORKER_ARG)
        .current_dir(dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()
}

/// Unit tests never start a real process: mapping and protocol tests are pure,
/// and the server's tests only need the deterministic "not running" answer.
#[cfg(test)]
fn spawn_worker() -> Option<Child> {
    None
}

fn child_alive(child: &mut Child) -> bool {
    child.try_wait().ok().flatten().is_none()
}

enum ExchangeError {
    Unavailable,
    Timeout,
    Failed,
}

/// Sends one fixed command and waits for one fixed reply. While waiting, a
/// cancellation flag is forwarded to the worker so its inference can stop; the
/// same loop enforces the timeout and never blocks the caller's UI thread.
fn exchange(
    command: &[u8],
    timeout: Duration,
    cancel: Option<Arc<AtomicBool>>,
    may_start: bool,
) -> Result<Reply, ExchangeError> {
    let mut guard = manager().lock().map_err(|_| ExchangeError::Failed)?;
    if guard
        .worker
        .as_mut()
        .is_some_and(|worker| !child_alive(&mut worker.child))
    {
        guard.worker = None;
        worker_present().store(false, Ordering::Release);
    }
    if guard.worker.is_none() {
        if !may_start {
            return Err(ExchangeError::Unavailable);
        }
        let child = spawn_worker().ok_or(ExchangeError::Unavailable)?;
        guard.worker = Some(Worker { child });
        worker_present().store(true, Ordering::Release);
        forget_reply();
    }
    let worker = guard.worker.as_mut().ok_or(ExchangeError::Unavailable)?;
    let stdin = worker
        .child
        .stdin
        .as_mut()
        .ok_or(ExchangeError::Failed)?;
    if stdin.write_all(command).and_then(|_| stdin.flush()).is_err() {
        guard.worker = None;
        worker_present().store(false, Ordering::Release);
        return Err(ExchangeError::Failed);
    }
    let stdout = worker.child.stdout.take().ok_or(ExchangeError::Failed)?;
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut stdout = stdout;
        let result = read_reply(&mut stdout);
        let _ = tx.send((stdout, result));
    });
    let deadline = Instant::now() + timeout;
    let mut cancelled = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok((stdout, result)) => {
                if let Some(worker) = guard.worker.as_mut() {
                    worker.child.stdout = Some(stdout);
                }
                let _ = reader.join();
                return match result {
                    Ok(reply) => {
                        remember(&reply);
                        Ok(reply)
                    }
                    Err(_) => {
                        guard.worker = None;
                        worker_present().store(false, Ordering::Release);
                        Err(ExchangeError::Failed)
                    }
                };
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !cancelled && cancel.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire))
                {
                    cancelled = true;
                    if let Some(stdin) = worker.child.stdin.as_mut() {
                        let _ = stdin.write_all(&[CMD_CANCEL]).and_then(|_| stdin.flush());
                    }
                }
                if Instant::now() >= deadline {
                    let _ = worker.child.kill();
                    let _ = worker.child.wait();
                    guard.worker = None;
                    worker_present().store(false, Ordering::Release);
                    return Err(ExchangeError::Timeout);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                guard.worker = None;
                worker_present().store(false, Ordering::Release);
                return Err(ExchangeError::Failed);
            }
        }
    }
}

fn cached_reply() -> Option<Reply> {
    last_reply().lock().ok().and_then(|last| last.clone())
}

/// Real cache status from the screenshot worker. It never starts the worker:
/// no running process is reported as `ScreenshotWorkerNotRunning`.
pub fn status(ai_enabled: bool) -> ScreenStatus {
    if busy_flag().swap(true, Ordering::AcqRel) {
        return status_from_operation(
            cached_reply().as_ref(),
            ai_enabled,
            worker_present().load(Ordering::Acquire),
            true,
            active_operation(),
        );
    }
    let result = exchange(
        &command_status(),
        STATUS_TIMEOUT,
        None,
        false,
    );
    busy_flag().store(false, Ordering::Release);
    match result {
        Ok(reply) => status_from(Some(&reply), ai_enabled, true, reply.busy),
        Err(ExchangeError::Unavailable) => {
            status_from(cached_reply().as_ref(), ai_enabled, false, false)
        }
        Err(_) => status_from_operation(
            cached_reply().as_ref(),
            ai_enabled,
            worker_present().load(Ordering::Acquire),
            true,
            active_operation(),
        ),
    }
}

/// A manual operation. Load/test may start the worker because the user asked
/// explicitly; unload never starts one. A screenshot in flight returns Busy
/// immediately instead of queueing behind pixels.
pub fn manage(purpose: Purpose, action: ManageAction, id: u32) -> ScreenOutcome {
    let started = Instant::now();
    if busy_flag().swap(true, Ordering::AcqRel) {
        return ScreenOutcome::busy(purpose, started);
    }
    let flag = Arc::new(AtomicBool::new(false));
    if let Ok(mut active) = active_manage().lock() {
        *active = Some((id, flag.clone(), purpose, action));
    }
    let method = match action {
        ManageAction::Load | ManageAction::Test => true,
        ManageAction::Unload => false,
    };
    let result = exchange(
        &command_manage(action, purpose),
        MANAGE_TIMEOUT,
        Some(flag),
        method,
    );
    if let Ok(mut active) = active_manage().lock() {
        if active
            .as_ref()
            .is_some_and(|(active_id, _, _, _)| *active_id == id)
        {
            *active = None;
        }
    }
    busy_flag().store(false, Ordering::Release);
    match result {
        Ok(reply) if reply.kind == REPLY_KIND_MANAGED => ScreenOutcome {
            state: reply.state,
            error: reply.error,
            elapsed_ms: reply.elapsed_ms.max(
                started.elapsed().as_millis().min(u32::MAX as u128) as u32,
            ),
        },
        Ok(reply) => ScreenOutcome {
            state: reply.state,
            error: Some(ErrorCode::Failed),
            elapsed_ms: started.elapsed().as_millis().min(u32::MAX as u128) as u32,
        },
        Err(ExchangeError::Unavailable) if action == ManageAction::Unload => ScreenOutcome {
            state: ModelState::NotLoaded,
            error: None,
            elapsed_ms: started.elapsed().as_millis().min(u32::MAX as u128) as u32,
        },
        Err(ExchangeError::Unavailable) => ScreenOutcome {
            state: ModelState::NotLoaded,
            error: Some(ErrorCode::Failed),
            elapsed_ms: started.elapsed().as_millis().min(u32::MAX as u128) as u32,
        },
        Err(_) => ScreenOutcome {
            state: ModelState::NotLoaded,
            error: Some(ErrorCode::Failed),
            elapsed_ms: started.elapsed().as_millis().min(u32::MAX as u128) as u32,
        },
    }
}

/// Marks a matching manual operation for cancellation. The manage wait loop
/// forwards one cancel byte to the worker, so its inference stops promptly.
pub fn cancel(id: u32) {
    if let Ok(active) = active_manage().lock() {
        if let Some((active_id, flag, _, _)) = active.as_ref() {
            if *active_id == id {
                flag.store(true, Ordering::Release);
            }
        }
    }
}

/// Runs one screenshot mode on the shared worker process. The caller waits for
/// the existing completion marker; management is refused while this holds the
/// worker, so a screenshot is never delayed by a status or manual operation.
pub fn run_mode(mode: usize) -> bool {
    // A status query or a finishing manual operation can hold the flag for a
    // moment. The screenshot waits briefly for those bounded operations, but
    // never queues behind a long manual load or another screenshot.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if !busy_flag().swap(true, Ordering::AcqRel) {
            break;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let ok = run_mode_locked(mode);
    busy_flag().store(false, Ordering::Release);
    ok
}

fn run_mode_locked(mode: usize) -> bool {
    let Ok(mut guard) = manager().lock() else {
        return false;
    };
    if guard
        .worker
        .as_mut()
        .is_some_and(|worker| !child_alive(&mut worker.child))
    {
        guard.worker = None;
        worker_present().store(false, Ordering::Release);
    }
    if guard.worker.is_none() {
        let Some(child) = spawn_worker() else {
            worker_present().store(false, Ordering::Release);
            return false;
        };
        guard.worker = Some(Worker { child });
        worker_present().store(true, Ordering::Release);
        forget_reply();
    }
    let Some(worker) = guard.worker.as_mut() else {
        worker_present().store(false, Ordering::Release);
        return false;
    };
    let Some(stdin) = worker.child.stdin.as_mut() else {
        guard.worker = None;
        worker_present().store(false, Ordering::Release);
        return false;
    };
    if stdin.write_all(&[mode as u8]).and_then(|_| stdin.flush()).is_err() {
        guard.worker = None;
        worker_present().store(false, Ordering::Release);
        return false;
    }
    let Some(mut stdout) = worker.child.stdout.take() else {
        guard.worker = None;
        worker_present().store(false, Ordering::Release);
        return false;
    };
    let mut done = [0u8];
    let okay = stdout.read_exact(&mut done).is_ok() && done == *b"!";
    if let Some(worker) = guard.worker.as_mut() {
        worker.child.stdout = Some(stdout);
    }
    if !okay {
        guard.worker = None;
        worker_present().store(false, Ordering::Release);
    }
    okay
}

/// The two image purposes as ordinary status snapshots, suitable for merging
/// into the service's four-purpose response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenStatus {
    pub snapshots: [StatusSnapshot; 2],
    pub worker_running: bool,
    pub busy: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenOutcome {
    pub state: ModelState,
    pub error: Option<ErrorCode>,
    pub elapsed_ms: u32,
}

impl ScreenOutcome {
    fn busy(purpose: Purpose, started: Instant) -> Self {
        let state = status(false)
            .snapshots
            .into_iter()
            .find(|snapshot| snapshot.purpose == purpose)
            .map_or(ModelState::NotLoaded, |snapshot| snapshot.state);
        Self {
            state,
            error: Some(ErrorCode::Busy),
            elapsed_ms: started.elapsed().as_millis().min(u32::MAX as u128) as u32,
        }
    }
}

fn snapshot(
    purpose: Purpose,
    state: ModelState,
    note: StatusNote,
    error: Option<ErrorCode>,
    model: Option<String>,
    model_bytes: Option<u64>,
) -> StatusSnapshot {
    StatusSnapshot {
        purpose,
        state,
        note,
        error,
        memory_basis: MemoryBasis::Unavailable,
        model,
        model_bytes,
        process_vram: None,
        adapter_total: None,
    }
}

fn status_from(
    reply: Option<&Reply>,
    ai_enabled: bool,
    worker_running: bool,
    busy: bool,
) -> ScreenStatus {
    status_from_operation(reply, ai_enabled, worker_running, busy, None)
}

/// `manual` is the operation that currently owns the worker. While it runs the
/// live cache cannot be sampled, so showing the generic "worker busy" note
/// would hide the very transition the user just asked for. The targeted
/// purpose instead shows `Loading` (load/test) or `Unloading` (unload); the
/// other purpose keeps the explicit "could not sample" note.
fn status_from_operation(
    reply: Option<&Reply>,
    ai_enabled: bool,
    worker_running: bool,
    busy: bool,
    manual: Option<(Purpose, ManageAction)>,
) -> ScreenStatus {
    let snapshots = std::array::from_fn(|index| {
        let purpose = [Purpose::Ocr, Purpose::Vision][index];
        let configured = reply.is_some_and(|reply| {
            if purpose == Purpose::Ocr {
                reply.ocr_configured
            } else {
                reply.vision_configured
            }
        });
        let (mut state, mut error, mut model, mut model_bytes) =
            (ModelState::NotLoaded, None, None, None);
        if let Some(reply) = reply {
            if reply.purpose == Some(purpose) {
                state = reply.state;
                error = reply.error;
                model = reply.model.clone();
                model_bytes = reply.model_bytes;
            } else if let Some((_, code)) =
                reply.failure.filter(|(failed, _)| *failed == purpose)
            {
                state = ModelState::Failed;
                error = Some(code);
            }
        }
        if !worker_running {
            state = ModelState::NotLoaded;
            error = None;
            model = None;
            model_bytes = None;
        }
        let manual_state = manual
            .filter(|(target, _)| *target == purpose && worker_running && busy)
            .map(|(_, action)| match action {
                ManageAction::Unload => ModelState::Unloading,
                ManageAction::Load | ManageAction::Test => ModelState::Loading,
            });
        if let Some(manual) = manual_state {
            // The file name belongs to the previous cache, not to the file the
            // operation is working on, so it must not be shown as fact here.
            state = manual;
            error = None;
            model = None;
            model_bytes = None;
        }
        if state == ModelState::Failed && error.is_none() {
            error = Some(ErrorCode::Failed);
        }
        if state != ModelState::Failed {
            error = None;
        }
        if model.is_none() {
            model_bytes = None;
        }
        let note = if !ai_enabled {
            StatusNote::AiDisabled
        } else if !worker_running {
            StatusNote::ScreenshotWorkerNotRunning
        } else if manual_state.is_some() {
            StatusNote::None
        } else if busy {
            StatusNote::ScreenshotWorkerBusy
        } else if state == ModelState::NotLoaded && !configured {
            StatusNote::NoModelConfigured
        } else if error == Some(ErrorCode::NoModel) {
            StatusNote::NoModelConfigured
        } else {
            StatusNote::None
        };
        snapshot(purpose, state, note, error, model, model_bytes)
    });
    ScreenStatus {
        snapshots,
        worker_running,
        busy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply() -> Reply {
        Reply {
            kind: REPLY_KIND_STATUS,
            purpose: Some(Purpose::Vision),
            state: ModelState::Ready,
            error: None,
            failure: None,
            model: Some("mmproj.gguf".into()),
            model_bytes: Some(1 << 20),
            ai_enabled: true,
            ocr_configured: true,
            vision_configured: true,
            busy: false,
            elapsed_ms: 0,
        }
    }

    #[test]
    fn bounded_replies_round_trip_and_never_carry_paths() {
        let encoded = encode(&reply()).unwrap();
        assert!(encoded.len() <= HEADER + wubi_ai_proto::MAX_MODEL_NAME);
        let decoded = decode(&encoded).unwrap();
        assert_eq!(decoded, reply());

        let mut path = reply();
        path.model = Some(r"C:\models\x.gguf".into());
        let encoded = encode(&path).unwrap();
        assert_eq!(decode(&encoded).unwrap().model, None);
    }

    /// The OS-visible side of the child's stdout: it records only the bytes
    /// that actually left the line buffer.
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn repeated_acks_are_visible_right_away_without_exiting() {
        let sink = Sink::default();
        // stdout is line buffered; a marker without a newline is only visible
        // to the waiting parent once it is flushed, not when the process ends.
        let mut out = io::LineWriter::new(sink.clone());
        for expected in 1..=3 {
            write_ack(&mut out).expect("a marker write must succeed");
            let seen = sink.0.lock().unwrap().clone();
            assert_eq!(seen.len(), expected, "marker must be visible immediately");
            assert!(seen.iter().all(|byte| *byte == b'!'));
        }
        // The writer is still alive: visibility above never depended on exit.
        assert_eq!(sink.0.lock().unwrap().len(), 3);
    }

    #[test]
    fn malformed_replies_are_refused_without_panicking() {
        let good = encode(&reply()).unwrap();
        for bad in [&good[..HEADER - 1], &good[1..], &good[..HEADER]] {
            assert!(read_reply(&mut &bad[..]).is_err() || decode(bad).is_err());
        }
        let mut too_long = good.clone();
        too_long[6..8].copy_from_slice(&(u16::MAX).to_le_bytes());
        assert!(decode(&too_long).is_err());
    }

    #[test]
    fn image_snapshots_reflect_running_cache_and_missing_worker() {
        let status = status_from(Some(&reply()), true, true, false);
        assert_eq!(status.snapshots[0].purpose, Purpose::Ocr);
        assert_eq!(status.snapshots[0].state, ModelState::NotLoaded);
        assert_eq!(status.snapshots[1].purpose, Purpose::Vision);
        assert_eq!(status.snapshots[1].state, ModelState::Ready);
        assert_eq!(status.snapshots[1].model.as_deref(), Some("mmproj.gguf"));

        let stopped = status_from(None, true, false, false);
        for snapshot in &stopped.snapshots {
            assert_eq!(snapshot.state, ModelState::NotLoaded);
            assert_eq!(snapshot.note, StatusNote::ScreenshotWorkerNotRunning);
            assert_eq!(snapshot.memory_basis, MemoryBasis::Unavailable);
        }
        assert!(!stopped.worker_running);

        let disabled = status_from(Some(&reply()), false, true, false);
        for snapshot in &disabled.snapshots {
            assert_eq!(snapshot.note, StatusNote::AiDisabled);
        }
    }

    #[test]
    fn a_busy_worker_reports_busy_without_inventing_a_cache() {
        let status = status_from(None, true, true, true);
        for snapshot in &status.snapshots {
            assert_eq!(snapshot.note, StatusNote::ScreenshotWorkerBusy);
        }
        assert!(status.busy);
    }

    #[test]
    fn a_manual_operation_shows_its_own_phase_and_not_a_screenshot_busy_note() {
        let load = status_from_operation(
            Some(&reply()),
            true,
            true,
            true,
            Some((Purpose::Ocr, ManageAction::Load)),
        );
        // The target purpose is loading; the cached file name belongs to the
        // previous cache and must not be presented as the file in flight.
        assert_eq!(load.snapshots[0].state, ModelState::Loading);
        assert_eq!(load.snapshots[0].note, StatusNote::None);
        assert_eq!(load.snapshots[0].error, None);
        assert_eq!(load.snapshots[0].model, None);
        // The other purpose still cannot be sampled.
        assert_eq!(load.snapshots[1].note, StatusNote::ScreenshotWorkerBusy);

        let unload = status_from_operation(
            Some(&reply()),
            true,
            true,
            true,
            Some((Purpose::Vision, ManageAction::Unload)),
        );
        assert_eq!(unload.snapshots[1].state, ModelState::Unloading);
        assert_eq!(unload.snapshots[1].note, StatusNote::None);

        // Without a live worker there is nothing to operate on, so the explicit
        // "not running" fact wins over an optimistic phase.
        let stopped = status_from_operation(
            None,
            true,
            false,
            true,
            Some((Purpose::Ocr, ManageAction::Load)),
        );
        assert_eq!(
            stopped.snapshots[0].note,
            StatusNote::ScreenshotWorkerNotRunning
        );
    }

    #[test]
    fn status_normalization_keeps_protocol_invariants() {
        let mut odd = reply();
        odd.state = ModelState::Ready;
        odd.error = Some(ErrorCode::NoModel);
        odd.model = None;
        odd.model_bytes = Some(99);
        let status = status_from(Some(&odd), true, true, false);
        let vision = &status.snapshots[1];
        assert_eq!(vision.state, ModelState::Ready);
        assert_eq!(vision.error, None, "ready must not carry a failure code");
        assert_eq!(vision.model_bytes, None, "size without a model is invalid");

        let mut failed = reply();
        failed.state = ModelState::Failed;
        failed.error = None;
        failed.model = None;
        failed.model_bytes = None;
        let status = status_from(Some(&failed), true, true, false);
        assert_eq!(status.snapshots[1].state, ModelState::Failed);
        assert_eq!(status.snapshots[1].error, Some(ErrorCode::Failed));
    }

    #[test]
    fn missing_configuration_and_failed_purposes_stay_explicit() {
        let mut failed = reply();
        failed.purpose = None;
        failed.state = ModelState::NotLoaded;
        failed.model = None;
        failed.model_bytes = None;
        failed.failure = Some((Purpose::Ocr, ErrorCode::NoModel));
        let status = status_from(Some(&failed), true, true, false);
        assert_eq!(status.snapshots[0].state, ModelState::Failed);
        assert_eq!(status.snapshots[0].error, Some(ErrorCode::NoModel));
        assert_eq!(status.snapshots[0].note, StatusNote::NoModelConfigured);

        let mut absent = reply();
        absent.purpose = None;
        absent.state = ModelState::NotLoaded;
        absent.model = None;
        absent.model_bytes = None;
        absent.ocr_configured = false;
        let status = status_from(Some(&absent), true, true, false);
        assert_eq!(status.snapshots[0].note, StatusNote::NoModelConfigured);
    }
}
