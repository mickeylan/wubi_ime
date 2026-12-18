//! Per-user named-pipe lexicon server.
//!
//! One process serves only the current user's pipe. The embedded English
//! vocabulary is loaded on the first batch query, never by hello/ping. Each
//! connection answers one bounded request and closes; malformed requests get a
//! protocol error and never terminate the server.

use std::fs::File;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use windows::core::HSTRING;
use windows::Win32::Foundation::{LocalFree, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use wubi_lex::english::EnglishLexicon;

use crate::protocol::{
    read_request, write_response, BatchResult, EnglishInfo, ErrorCode, ProtoError, Request,
    Response, ReverseHit, CAPABILITIES, MAX_REVERSE_LIMIT, VERSION,
};
use crate::win::CurrentUser;

const MAX_INSTANCES: u32 = 8;
const BUFFER: u32 = 64 * 1024;

fn pipe_sddl(sid: &str) -> String {
    format!("O:{sid}D:P(A;;GA;;;{sid})(A;;GA;;;SY)")
}

/// Lazily owns the embedded English vocabulary shared by all connections.
pub struct Service {
    english: OnceLock<EnglishLexicon>,
}

impl Service {
    pub fn new() -> Self {
        Self {
            english: OnceLock::new(),
        }
    }

    fn english(&self) -> &EnglishLexicon {
        self.english.get_or_init(EnglishLexicon::builtin)
    }

    pub fn handle(&self, request: Request) -> Response {
        match request {
            Request::Hello { version } => {
                if version == VERSION {
                    Response::Hello {
                        version: VERSION,
                        capabilities: CAPABILITIES,
                    }
                } else {
                    Response::Error(ErrorCode::VersionMismatch)
                }
            }
            Request::Ping => Response::Pong,
            Request::Batch {
                english,
                reverse,
                reverse_limit,
            } => {
                if reverse_limit > MAX_REVERSE_LIMIT {
                    return Response::Error(ErrorCode::BadRequest);
                }
                if english.is_empty() && reverse.is_empty() {
                    return Response::Batch(BatchResult::default());
                }
                let lexicon = self.english();
                let english = english
                    .iter()
                    .map(|word| EnglishInfo {
                        ipa: lexicon.ipa(word).map(str::to_owned),
                        gloss: lexicon.gloss(word).map(str::to_owned),
                    })
                    .collect();
                let reverse = reverse
                    .iter()
                    .map(|word| {
                        lexicon
                            .reverse_lookup(word, reverse_limit as usize)
                            .into_iter()
                            .map(|hit| ReverseHit {
                                spelling: hit.spelling.to_owned(),
                                pos: hit.pos.map(str::to_owned),
                                ipa: hit.ipa.map(str::to_owned),
                            })
                            .collect()
                    })
                    .collect();
                Response::Batch(BatchResult { english, reverse })
            }
        }
    }
}

impl Default for Service {
    fn default() -> Self {
        Self::new()
    }
}

fn handle_client(mut pipe: File, service: &Service) {
    let response = match read_request(&mut pipe) {
        Ok(request) => service.handle(request),
        // The client closed before sending a complete frame; no reply is useful.
        Err(ProtoError::Io(_)) => return,
        Err(ProtoError::UnsupportedVersion(_)) => Response::Error(ErrorCode::VersionMismatch),
        Err(ProtoError::TooLarge(_)) => Response::Error(ErrorCode::TooLarge),
        Err(_) => Response::Error(ErrorCode::BadRequest),
    };
    if write_response(&mut pipe, &response).is_err() {
        // A response that cannot be encoded is still answered with a small,
        // valid error frame so the client can fall back without hanging.
        let _ = write_response(&mut pipe, &Response::Error(ErrorCode::TooLarge));
    }
    let _ = unsafe { FlushFileBuffers(HANDLE(pipe.as_raw_handle())) };
}

pub fn serve() -> Result<(), String> {
    let user = CurrentUser::get().map_err(|e| format!("current user: {e}"))?;
    let name = user.pipe_name();
    serve_named(&name, &user.sid, None)
}

/// Serves `name` until `stop` is set (with `stop == None`, forever).
/// Exposed inside the crate for tests with a unique pipe name.
pub(crate) fn serve_named(
    name: &str,
    sid: &str,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    let sddl = pipe_sddl(sid);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(sddl.as_str()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .map_err(|e| format!("pipe security descriptor: {e}"))?;
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let service = Arc::new(Service::new());
    let mut first = true;
    let result = loop {
        if stop.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire)) {
            break Ok(());
        }
        let flags = if first {
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            PIPE_ACCESS_DUPLEX
        };
        let pipe = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(name),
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
            break Err(if first {
                format!("another wubi-lexd is already serving {name} ({err})")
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
        if stop.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire)) {
            drop(unsafe { File::from_raw_handle(pipe.0) });
            break Ok(());
        }
        let file = unsafe { File::from_raw_handle(pipe.0) };
        let service = Arc::clone(&service);
        std::thread::spawn(move || handle_client(file, &service));
    };
    unsafe { LocalFree(Some(HLOCAL(sd.0))) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::sync::atomic::AtomicU64;
    use std::time::{Duration, Instant};

    use crate::protocol::{read_response, write_request};

    static NEXT_PIPE: AtomicU64 = AtomicU64::new(1);

    fn unique_pipe(user: &CurrentUser) -> String {
        format!(
            r"\\.\pipe\WubiIME.Lex.test.{}.{}.{}",
            user.sid,
            std::process::id(),
            NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn open_pipe(name: &str) -> File {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match OpenOptions::new().read(true).write(true).open(name) {
                Ok(file) => return file,
                Err(error)
                    if error.raw_os_error() == Some(231) && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("open pipe {name}: {error}"),
            }
        }
    }

    fn start_server() -> (String, Arc<AtomicBool>, CurrentUser) {
        let user = CurrentUser::get().unwrap();
        let name = unique_pipe(&user);
        let stop = Arc::new(AtomicBool::new(false));
        let thread_name = name.clone();
        let thread_sid = user.sid.clone();
        let thread_stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            serve_named(&thread_name, &thread_sid, Some(thread_stop)).unwrap();
        });
        // Wait until the listening instance exists before opening it.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match OpenOptions::new().read(true).write(true).open(&name) {
                Ok(file) => {
                    drop(file);
                    break;
                }
                Err(error)
                    if (error.raw_os_error() == Some(231)
                        || error.kind() == std::io::ErrorKind::NotFound)
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("server did not start: {error}"),
            }
        }
        (name, stop, user)
    }

    fn stop_server(name: &str, stop: &Arc<AtomicBool>) {
        stop.store(true, Ordering::Release);
        // Wake the blocking ConnectNamedPipe so the loop can observe `stop`.
        let _ = OpenOptions::new().read(true).write(true).open(name);
    }

    fn request(name: &str, request: Request) -> Response {
        let mut pipe = open_pipe(name);
        write_request(&mut pipe, &request).unwrap();
        read_response(&mut pipe).unwrap()
    }

    #[test]
    fn private_pipe_passes_client_owner_check() {
        let user = CurrentUser::get().unwrap();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let name = unique_pipe(&user);
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(pipe_sddl(&user.sid)),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .unwrap();
            let attrs = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            };
            let handle = CreateNamedPipeW(
                &HSTRING::from(name.as_str()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                BUFFER,
                BUFFER,
                0,
                Some(&attrs),
            );
            LocalFree(Some(HLOCAL(sd.0)));
            assert!(!handle.is_invalid());
            let _server = File::from_raw_handle(handle.0);
            let client = OpenOptions::new().read(true).write(true).open(&name).unwrap();
            assert!(crate::win::owned_by(
                HANDLE(client.as_raw_handle()),
                &user
            ));
        }
    }

    #[test]
    fn hello_ping_and_batch_match_the_embedded_vocabulary() {
        let (name, stop, _user) = start_server();
        assert_eq!(
            request(&name, Request::Hello { version: VERSION }),
            Response::Hello {
                version: VERSION,
                capabilities: CAPABILITIES,
            }
        );
        assert_eq!(
            request(&name, Request::Hello { version: VERSION + 1 }),
            Response::Error(ErrorCode::VersionMismatch)
        );
        assert_eq!(request(&name, Request::Ping), Response::Pong);
        // Batch is the request that lazily loads the vocabulary.
        let response = request(
            &name,
            Request::Batch {
                english: vec!["computer".into(), "COMPUTER".into(), "zzzznotaword".into()],
                reverse: vec!["电脑".into(), "不存在的中文词".into()],
                reverse_limit: 1,
            },
        );
        let Response::Batch(batch) = response else {
            panic!("expected batch");
        };
        let lexicon = EnglishLexicon::builtin();
        assert_eq!(batch.english.len(), 3);
        assert_eq!(batch.english[0].ipa.as_deref(), lexicon.ipa("computer"));
        assert_eq!(batch.english[0].gloss.as_deref(), lexicon.gloss("computer"));
        assert_eq!(batch.english[1], batch.english[0]);
        assert_eq!(batch.english[2], EnglishInfo { ipa: None, gloss: None });
        assert_eq!(batch.reverse.len(), 2);
        let hit = &batch.reverse[0][0];
        let expected = lexicon.reverse_lookup("电脑", 1).into_iter().next().unwrap();
        assert_eq!(hit.spelling, expected.spelling);
        assert_eq!(hit.pos.as_deref(), expected.pos);
        assert_eq!(hit.ipa.as_deref(), expected.ipa);
        assert!(batch.reverse[1].is_empty());
        stop_server(&name, &stop);
    }

    #[test]
    fn malformed_requests_get_errors_and_do_not_stop_the_service() {
        let (name, stop, _user) = start_server();
        // Send a payload with bad magic directly.
        use std::io::Write;
        let mut pipe = open_pipe(&name);
        let payload = *b"XX\x01\x01";
        pipe.write_all(&(payload.len() as u32).to_le_bytes()).unwrap();
        pipe.write_all(&payload).unwrap();
        assert_eq!(
            read_response(&mut pipe).unwrap(),
            Response::Error(ErrorCode::BadRequest),
        );
        assert_eq!(request(&name, Request::Ping), Response::Pong);
        stop_server(&name, &stop);
    }

    #[test]
    fn hello_and_ping_do_not_load_the_vocabulary_and_batch_does() {
        let service = Service::new();
        assert!(service.english.get().is_none());
        assert_eq!(
            service.handle(Request::Hello { version: VERSION }),
            Response::Hello {
                version: VERSION,
                capabilities: CAPABILITIES,
            }
        );
        assert_eq!(service.handle(Request::Ping), Response::Pong);
        assert_eq!(
            service.handle(Request::Batch {
                english: Vec::new(),
                reverse: Vec::new(),
                reverse_limit: 1,
            }),
            Response::Batch(BatchResult::default())
        );
        assert!(service.english.get().is_none());
        let response = service.handle(Request::Batch {
            english: vec!["computer".into()],
            reverse: vec!["电脑".into()],
            reverse_limit: 1,
        });
        assert!(matches!(response, Response::Batch(_)));
        assert!(service.english.get().is_some());
    }

    #[test]
    fn client_call_round_trips_with_the_private_server() {
        let (name, stop, _user) = start_server();
        let response = crate::client::call_named(
            &name,
            Request::Batch {
                english: vec!["computer".into()],
                reverse: vec!["电脑".into()],
                reverse_limit: 1,
            },
            Duration::from_secs(2),
        )
        .unwrap();
        let Response::Batch(batch) = response else {
            panic!("expected batch");
        };
        let lexicon = EnglishLexicon::builtin();
        assert_eq!(batch.english[0].ipa.as_deref(), lexicon.ipa("computer"));
        assert_eq!(batch.english[0].gloss.as_deref(), lexicon.gloss("computer"));
        assert_eq!(
            batch.reverse[0][0].spelling,
            lexicon.reverse_lookup("电脑", 1)[0].spelling
        );
        let hello = crate::client::call_named(
            &name,
            Request::Hello { version: VERSION },
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(
            hello,
            Response::Hello {
                version: VERSION,
                capabilities: CAPABILITIES,
            }
        );
        stop_server(&name, &stop);
    }

    #[test]
    fn version_mismatch_frame_gets_error_response() {
        let (name, stop, _user) = start_server();
        use std::io::Write;
        let mut pipe = open_pipe(&name);
        let payload = [b'W', b'L', VERSION + 1, 1];
        pipe.write_all(&(payload.len() as u32).to_le_bytes()).unwrap();
        pipe.write_all(&payload).unwrap();
        assert_eq!(
            read_response(&mut pipe).unwrap(),
            Response::Error(ErrorCode::VersionMismatch)
        );
        // Still alive after the bad frame.
        assert_eq!(request(&name, Request::Ping), Response::Pong);
        stop_server(&name, &stop);
    }
}
