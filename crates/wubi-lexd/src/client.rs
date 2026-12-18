//! Client side of the lexicon service: current-user pipe connection, strict
//! owner check, short-timeout calls and background service start.

use std::fmt;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::protocol::{
    read_response, write_request, BatchResult, ErrorCode, ProtoError, QueryEnglish, QueryPage,
    QueryProbeResult, QuerySettings, Request, Response, VERSION,
};
use crate::win::{connect_named, CurrentUser};

/// Short budget for a lexicon query on the input hot path. The pipe server
/// answers from memory; a cold vocabulary load deliberately times out and
/// falls back locally while the service finishes loading in its own process.
pub const QUERY_TIMEOUT: Duration = Duration::from_millis(50);
/// How long `ensure_started` waits for a hello before deciding to spawn.
const START_PROBE_TIMEOUT: Duration = Duration::from_millis(80);
/// Avoid repeatedly spawning a missing or failing service.
const SPAWN_COOLDOWN: Duration = Duration::from_secs(3);
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_ACCESS_DENIED: i32 = 5;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static USER: OnceLock<CurrentUser> = OnceLock::new();
static LAST_SPAWN: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Debug)]
pub enum LexError {
    NotRunning,
    Denied,
    Timeout,
    VersionMismatch,
    UnexpectedResponse,
    Server(ErrorCode),
    Protocol(ProtoError),
    Io(io::Error),
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => f.write_str("lexicon service is not running"),
            Self::Denied => f.write_str("lexicon pipe access denied"),
            Self::Timeout => f.write_str("lexicon service timed out"),
            Self::VersionMismatch => f.write_str("lexicon service protocol version mismatch"),
            Self::UnexpectedResponse => f.write_str("unexpected lexicon service response"),
            Self::Server(code) => write!(f, "lexicon service error: {code}"),
            Self::Protocol(error) => write!(f, "lexicon protocol error: {error}"),
            Self::Io(error) => write!(f, "lexicon pipe I/O: {error}"),
        }
    }
}

impl std::error::Error for LexError {}

impl From<ProtoError> for LexError {
    fn from(error: ProtoError) -> Self {
        Self::Protocol(error)
    }
}

fn user() -> Result<&'static CurrentUser, LexError> {
    if let Some(user) = USER.get() {
        return Ok(user);
    }
    let user = CurrentUser::get().map_err(classify_io)?;
    let _ = USER.set(user);
    Ok(USER.get().expect("current user stored"))
}

fn classify_io(error: io::Error) -> LexError {
    if error.kind() == io::ErrorKind::TimedOut {
        return LexError::Timeout;
    }
    if error.kind() == io::ErrorKind::PermissionDenied {
        return LexError::Denied;
    }
    match error.raw_os_error() {
        Some(ERROR_FILE_NOT_FOUND) => LexError::NotRunning,
        Some(ERROR_ACCESS_DENIED) => LexError::Denied,
        _ => LexError::Io(error),
    }
}

fn call_with(
    name: &str,
    user: &CurrentUser,
    request: Request,
    timeout: Duration,
) -> Result<Response, LexError> {
    let started = Instant::now();
    let mut pipe = connect_named(name, user, timeout).map_err(classify_io)?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = write_request(&mut pipe, &request)
            .and_then(|()| read_response(&mut pipe))
            .map_err(LexError::Protocol);
        let _ = tx.send(result);
    });
    let left = timeout.saturating_sub(started.elapsed());
    if left.is_zero() {
        return Err(LexError::Timeout);
    }
    rx.recv_timeout(left).unwrap_or(Err(LexError::Timeout))
}

/// Sends one request to the current user's lexicon service.
pub fn call(request: Request, timeout: Duration) -> Result<Response, LexError> {
    let user = user()?;
    call_with(&user.pipe_name(), user, request, timeout)
}

#[cfg(test)]
pub(crate) fn call_named(
    name: &str,
    request: Request,
    timeout: Duration,
) -> Result<Response, LexError> {
    let user = user()?;
    call_with(name, user, request, timeout)
}

fn check_hello(response: Response) -> Result<u32, LexError> {
    match response {
        Response::Hello {
            version,
            capabilities,
        } if version == VERSION => Ok(capabilities),
        Response::Hello { .. } => Err(LexError::VersionMismatch),
        Response::Error(ErrorCode::VersionMismatch) => Err(LexError::VersionMismatch),
        Response::Error(code) => Err(LexError::Server(code)),
        _ => Err(LexError::UnexpectedResponse),
    }
}

pub fn hello(timeout: Duration) -> Result<u32, LexError> {
    check_hello(call(Request::Hello { version: VERSION }, timeout)?)
}

#[cfg(test)]
fn hello_named(name: &str, timeout: Duration) -> Result<u32, LexError> {
    check_hello(call_named(
        name,
        Request::Hello { version: VERSION },
        timeout,
    )?)
}

pub fn ping(timeout: Duration) -> Result<(), LexError> {
    match call(Request::Ping, timeout)? {
        Response::Pong => Ok(()),
        Response::Error(code) => Err(LexError::Server(code)),
        _ => Err(LexError::UnexpectedResponse),
    }
}

/// Batch query for English annotations and Chinese-to-English reverse hits.
/// The response preserves input order and lengths; a malformed or mismatched
/// response is rejected so the caller can fall back locally.
pub fn batch(
    english: &[String],
    reverse: &[String],
    reverse_limit: u32,
    timeout: Duration,
) -> Result<BatchResult, LexError> {
    if english.is_empty() && reverse.is_empty() {
        return Ok(BatchResult::default());
    }
    let response = call(
        Request::Batch {
            english: english.to_vec(),
            reverse: reverse.to_vec(),
            reverse_limit,
        },
        timeout,
    )?;
    match response {
        Response::Batch(result)
            if result.english.len() == english.len()
                && result.reverse.len() == reverse.len() =>
        {
            Ok(result)
        }
        Response::Batch(_) => Err(LexError::UnexpectedResponse),
        Response::Error(code) => Err(LexError::Server(code)),
        _ => Err(LexError::UnexpectedResponse),
    }
}

pub fn query_configure(
    session: u64,
    settings: &QuerySettings,
    english: Option<&QueryEnglish>,
    learning: &str,
    timeout: Duration,
) -> Result<u64, LexError> {
    let response = call(
        Request::QueryConfigure {
            session,
            settings: settings.clone(),
            english: english.cloned(),
            learning: learning.to_owned(),
        },
        timeout,
    )?;
    match response {
        Response::QueryConfigured { generation } => Ok(generation),
        Response::Error(code) => Err(LexError::Server(code)),
        _ => Err(LexError::UnexpectedResponse),
    }
}

pub fn query_refresh(
    session: u64,
    buffer: &str,
    staged_nonempty: bool,
    start: u32,
    limit: u32,
    timeout: Duration,
) -> Result<QueryPage, LexError> {
    let response = call(
        Request::QueryRefresh {
            session,
            buffer: buffer.to_owned(),
            staged_nonempty,
            start,
            limit,
        },
        timeout,
    )?;
    match response {
        Response::QueryPage(page) if page.candidates.len() <= limit as usize => Ok(page),
        Response::QueryPage(_) => Err(LexError::UnexpectedResponse),
        Response::Error(code) => Err(LexError::Server(code)),
        _ => Err(LexError::UnexpectedResponse),
    }
}

pub fn query_probe(
    session: u64,
    buffer: &str,
    timeout: Duration,
) -> Result<QueryProbeResult, LexError> {
    let response = call(
        Request::QueryProbe {
            session,
            buffer: buffer.to_owned(),
        },
        timeout,
    )?;
    match response {
        Response::QueryProbed(result) => Ok(result),
        Response::Error(code) => Err(LexError::Server(code)),
        _ => Err(LexError::UnexpectedResponse),
    }
}

pub fn associate(
    session: u64,
    prefix: &str,
    allow_single: bool,
    limit: u32,
    timeout: Duration,
) -> Result<Vec<String>, LexError> {
    let response = call(
        Request::Associate {
            session,
            prefix: prefix.to_owned(),
            allow_single,
            limit,
        },
        timeout,
    )?;
    match response {
        Response::Associations(hits) if hits.len() <= limit as usize => Ok(hits),
        Response::Associations(_) => Err(LexError::UnexpectedResponse),
        Response::Error(code) => Err(LexError::Server(code)),
        _ => Err(LexError::UnexpectedResponse),
    }
}

pub fn query_close(session: u64, timeout: Duration) -> Result<(), LexError> {
    let response = call(Request::QueryClose { session }, timeout)?;
    match response {
        Response::Closed => Ok(()),
        Response::Error(code) => Err(LexError::Server(code)),
        _ => Err(LexError::UnexpectedResponse),
    }
}

fn service_exe(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join("wubi-lexd.exe");
    if direct.is_file() {
        return Some(direct);
    }
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let beside_exe = exe_dir.join("wubi-lexd.exe");
    beside_exe.is_file().then_some(beside_exe)
}

fn spawn_allowed() -> bool {
    let mut last = LAST_SPAWN.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if last.is_some_and(|previous| now.duration_since(previous) < SPAWN_COOLDOWN) {
        return false;
    }
    *last = Some(now);
    true
}

/// Background helper called from `Activate`: if the service answers hello it
/// is left alone; otherwise start `wubi-lexd.exe` beside the DLL without
/// waiting or blocking the caller. Repeated attempts are rate limited.
pub fn ensure_started(dir: &Path) -> bool {
    if hello(START_PROBE_TIMEOUT).is_ok() {
        return true;
    }
    if !spawn_allowed() {
        return false;
    }
    let Some(path) = service_exe(dir) else {
        return false;
    };
    Command::new(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{read_request, write_response};
    use crate::win::pipe_name_for;
    use std::fs::File;
    use std::os::windows::io::FromRawHandle;
    use std::sync::atomic::{AtomicU64, Ordering};
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{HANDLE, LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    static NEXT: AtomicU64 = AtomicU64::new(1);

    fn unique_name() -> String {
        let user = CurrentUser::get().unwrap();
        format!(
            r"\\.\pipe\WubiIME.Lex.clienttest.{}.{}.{}",
            user.sid,
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn create_private_pipe(name: &str) -> HANDLE {
        let user = CurrentUser::get().unwrap();
        let sddl = format!("O:{}D:P(A;;GA;;;{})(A;;GA;;;SY)", user.sid, user.sid);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(sddl.as_str()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .unwrap();
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let handle = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(name),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                0,
                Some(&attrs),
            )
        };
        unsafe { LocalFree(Some(HLOCAL(sd.0))) };
        assert!(!handle.is_invalid());
        handle
    }

    /// Starts a one-connection pipe that accepts and then blocks without
    /// answering, to exercise the client timeout.
    fn start_stalled_server(name: String) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let handle = create_private_pipe(&name);
            unsafe {
                let _ = ConnectNamedPipe(handle, None);
            }
            std::thread::sleep(Duration::from_millis(150));
        })
    }

    /// Starts a one-connection pipe that reads a request and writes a fixed
    /// response, used for version-mismatch checks.
    fn start_canned_server(
        name: String,
        response: Response,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let handle = create_private_pipe(&name);
            unsafe {
                let _ = ConnectNamedPipe(handle, None);
            }
            let mut file = unsafe { File::from_raw_handle(handle.0) };
            let _ = read_request(&mut file);
            let _ = write_response(&mut file, &response);
            std::thread::sleep(Duration::from_millis(20));
        })
    }

    #[test]
    fn calling_without_a_server_fails_fast() {
        let started = Instant::now();
        let err = call_named(&unique_name(), Request::Ping, Duration::from_secs(2)).unwrap_err();
        assert!(matches!(err, LexError::NotRunning), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn hello_rejects_a_different_protocol_version() {
        let name = unique_name();
        let server = start_canned_server(
            name.clone(),
            Response::Hello {
                version: VERSION + 1,
                capabilities: 0,
            },
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        let result = loop {
            match hello_named(&name, Duration::from_millis(200)) {
                Err(LexError::NotRunning) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                other => break other,
            }
        };
        assert!(matches!(result, Err(LexError::VersionMismatch)), "{result:?}");
        let _ = server.join();
    }

    #[test]
    fn stalled_server_times_out_without_hanging() {
        let name = unique_name();
        let server = start_stalled_server(name.clone());
        let started = Instant::now();
        let deadline = Instant::now() + Duration::from_secs(2);
        let result = loop {
            match call_named(&name, Request::Ping, Duration::from_millis(30)) {
                Err(LexError::NotRunning) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                other => break other,
            }
        };
        assert!(matches!(result, Err(LexError::Timeout)), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(1));
        let _ = server.join();
    }

    #[test]
    fn ensure_started_does_not_fail_when_binary_is_missing() {
        let dir = std::env::temp_dir().join(format!("wubi-lexd-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // The production pipe is absent in the test environment; a missing
        // binary must yield false rather than panic or hang.
        let result = ensure_started(&dir);
        assert!(!result || hello(Duration::from_millis(100)).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pipe_name_helper_does_not_use_ai_pipe() {
        let name = pipe_name_for("S-1-5-21-test");
        assert_eq!(name, r"\\.\pipe\WubiIME.Lex.S-1-5-21-test");
    }
}
