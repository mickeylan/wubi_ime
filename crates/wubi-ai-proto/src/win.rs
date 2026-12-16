//! Win32 side of the pipe shared by both ends: who the current user is, and a
//! client call that only talks to a pipe owned by that same user.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT};
use windows::Win32::Security::{
    EqualSid, GetTokenInformation, TokenUser, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::{pipe_name, read_response, write_request, ProtoError, Request, Response};

const ERROR_PIPE_BUSY: i32 = 231;
/// `SECURITY_IDENTIFICATION`: the server may identify the client but never impersonate it.
const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;

/// The user the current process runs as.
pub struct CurrentUser {
    token_user: Vec<u64>,
    pub sid: String,
}

impl CurrentUser {
    pub fn get() -> io::Result<Self> {
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(io::Error::other)?;
            let mut len = 0u32;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
            let mut token_user = vec![0u64; (len as usize).div_ceil(8).max(1)];
            let got = GetTokenInformation(token, TokenUser, Some(token_user.as_mut_ptr() as *mut c_void), len, &mut len);
            let _ = CloseHandle(token);
            got.map_err(io::Error::other)?;
            let sid = (*(token_user.as_ptr() as *const TOKEN_USER)).User.Sid;
            let mut text = PWSTR::null();
            ConvertSidToStringSidW(sid, &mut text).map_err(io::Error::other)?;
            let string = text.to_string().unwrap_or_default();
            LocalFree(Some(HLOCAL(text.0 as *mut c_void)));
            Ok(Self { token_user, sid: string })
        }
    }

    fn psid(&self) -> PSID {
        unsafe { (*(self.token_user.as_ptr() as *const TOKEN_USER)).User.Sid }
    }

    pub fn pipe_name(&self) -> String {
        pipe_name(&self.sid)
    }
}

/// True when the kernel object behind `handle` is owned by `user`.
pub fn owned_by(handle: HANDLE, user: &CurrentUser) -> bool {
    unsafe {
        let mut owner = PSID(std::ptr::null_mut());
        let mut sd = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
        let rc = GetSecurityInfo(handle, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION, Some(&mut owner), None, None, None, Some(&mut sd));
        if rc != ERROR_SUCCESS {
            return false;
        }
        let same = EqualSid(owner, user.psid()).is_ok();
        LocalFree(Some(HLOCAL(sd.0)));
        same
    }
}

/// Opens the AI pipe of the current user, waiting up to `timeout` while all
/// instances are busy. A pipe owned by anyone else is refused, so another
/// account cannot squat on the name and read the user's selections.
pub fn connect(user: &CurrentUser, timeout: Duration) -> io::Result<File> {
    let name = user.pipe_name();
    let deadline = Instant::now() + timeout;
    loop {
        match OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION).open(&name) {
            Ok(file) => {
                if !owned_by(HANDLE(file.as_raw_handle() as *mut c_void), user) {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "AI pipe is not owned by the current user"));
                }
                return Ok(file);
            }
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let _ = unsafe { WaitNamedPipeW(&HSTRING::from(name.as_str()), left.as_millis().min(u32::MAX as u128) as u32) };
            }
            Err(e) => return Err(e),
        }
    }
}

/// Sends one request and waits at most `timeout` for the answer. The pipe I/O
/// runs on a helper thread, so a stuck server costs that thread, not the caller.
pub fn call(request: Request, timeout: Duration) -> Result<Response, ProtoError> {
    let started = Instant::now();
    let user = CurrentUser::get()?;
    let mut pipe = connect(&user, timeout)?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = write_request(&mut pipe, &request).and_then(|()| read_response(&mut pipe));
        let _ = tx.send(result);
    });
    rx.recv_timeout(timeout.saturating_sub(started.elapsed()))
        .unwrap_or_else(|_| Err(ProtoError::Io(io::ErrorKind::TimedOut.into())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_user_has_a_string_sid() {
        let user = CurrentUser::get().unwrap();
        assert!(user.sid.starts_with("S-1-"), "{}", user.sid);
        assert!(user.pipe_name().ends_with(&user.sid));
    }

    #[test]
    fn calling_without_a_server_fails_fast() {
        // A name nobody serves: the open fails with "not found", not a hang.
        let user = CurrentUser { token_user: CurrentUser::get().unwrap().token_user, sid: "S-1-0-0-wubi-test".into() };
        let started = Instant::now();
        let err = connect(&user, Duration::from_secs(5)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
