//! Win32 side of the per-user lexicon pipe: current user identity, secure
//! pipe naming, owner verification and bounded client connection.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::time::{Duration, Instant};

use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT};
use windows::Win32::Security::{
    EqualSid, GetTokenInformation, TokenUser, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const ERROR_PIPE_BUSY: i32 = 231;
/// `SECURITY_IDENTIFICATION`: the server may identify the client but never impersonate it.
const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;

/// Name prefix of the lexicon pipe, followed by the current user's string SID.
pub const PIPE_PREFIX: &str = r"\\.\pipe\WubiIME.Lex.";

pub fn pipe_name_for(user_sid: &str) -> String {
    format!("{PIPE_PREFIX}{user_sid}")
}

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
            let got = GetTokenInformation(
                token,
                TokenUser,
                Some(token_user.as_mut_ptr() as *mut c_void),
                len,
                &mut len,
            );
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
        pipe_name_for(&self.sid)
    }
}

/// True when the kernel object behind `handle` is owned by `user`.
pub fn owned_by(handle: HANDLE, user: &CurrentUser) -> bool {
    unsafe {
        let mut owner = PSID(std::ptr::null_mut());
        let mut sd = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
        let rc = GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut sd),
        );
        if rc != ERROR_SUCCESS {
            return false;
        }
        let same = EqualSid(owner, user.psid()).is_ok();
        LocalFree(Some(HLOCAL(sd.0)));
        same
    }
}

/// Opens the lexicon pipe of the current user, waiting up to `timeout` while
/// all instances are busy. A pipe owned by anyone else is refused, so another
/// account cannot squat on the name and read dictionary queries.
pub fn connect(user: &CurrentUser, timeout: Duration) -> io::Result<File> {
    connect_named(&user.pipe_name(), user, timeout)
}

pub fn connect_named(name: &str, user: &CurrentUser, timeout: Duration) -> io::Result<File> {
    let deadline = Instant::now() + timeout;
    loop {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(name)
        {
            Ok(file) => {
                if !owned_by(HANDLE(file.as_raw_handle() as *mut c_void), user) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "lexicon pipe is not owned by the current user",
                    ));
                }
                return Ok(file);
            }
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let _ = unsafe {
                    WaitNamedPipeW(
                        &HSTRING::from(name),
                        left.as_millis().min(u32::MAX as u128) as u32,
                    )
                };
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_user_has_a_string_sid_and_lex_pipe_name() {
        let user = CurrentUser::get().unwrap();
        assert!(user.sid.starts_with("S-1-"), "{}", user.sid);
        let name = user.pipe_name();
        assert!(name.starts_with(PIPE_PREFIX));
        assert!(name.ends_with(&user.sid));
        assert!(!name.contains("WubiIME.AI"));
    }

    #[test]
    fn calling_without_a_server_fails_fast() {
        let user = CurrentUser::get().unwrap();
        let name = format!("{}.test-missing.{}", pipe_name_for(&user.sid), std::process::id());
        let started = Instant::now();
        let err = connect_named(&name, &user, Duration::from_secs(5)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn invalid_handle_is_not_owned_by_current_user() {
        let user = CurrentUser::get().unwrap();
        assert!(!owned_by(HANDLE::default(), &user));
    }
}
