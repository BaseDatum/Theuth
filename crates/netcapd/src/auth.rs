//! Who may talk to the helper (251 C4): on macOS a unix socket peer whose `LOCAL_PEERCRED` uid is the
//! `--allow-uid` recorded at install, root, console user, or `admin`/`access_bpf` member; on Linux a unix
//! socket peer verified via `SO_PEERCRED`; on Windows a named-pipe client whose token user SID is the
//! current user's or `LocalSystem` (re-checked through `GetNamedPipeClientProcessId`).
//!
//! Every check that is not implemented for this OS refuses with [`AuthError::NotImplemented`]: the helper never
//! serves an unchecked peer.

use std::fmt;

/// Why a peer was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// The peer check for this OS is not implemented in this build.
    NotImplemented(&'static str),
    /// The peer is not the allowed user.
    Denied(String),
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotImplemented(what) => {
                write!(f, "peer check not implemented on this OS: {what}")
            }
            Self::Denied(why) => write!(f, "peer refused: {why}"),
        }
    }
}

impl std::error::Error for AuthError {}

/// Checks one accepted connection before it is served.
pub trait PeerCheck {
    /// The accepted connection type.
    type Conn;
    /// `Ok` when `conn`'s peer may use the helper.
    fn check(&self, conn: &Self::Conn) -> Result<(), AuthError>;
}

/// Unix socket peers: the uid given with `--allow-uid`, root, or OS-specific permitted users.
#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
pub struct UidCheck {
    /// The uid recorded at install.
    pub allow_uid: Option<u32>,
}

#[cfg(target_os = "macos")]
impl PeerCheck for UidCheck {
    type Conn = std::os::unix::net::UnixStream;

    fn check(&self, conn: &Self::Conn) -> Result<(), AuthError> {
        use std::os::fd::AsRawFd;

        let mut euid: libc::uid_t = u32::MAX;
        let mut egid: libc::gid_t = u32::MAX;
        // SAFETY: `conn.as_raw_fd()` is an open Unix domain socket and both out-pointers are valid.
        let rc = unsafe { libc::getpeereid(conn.as_raw_fd(), &mut euid, &mut egid) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            return Err(AuthError::Denied(format!("getpeereid failed: {err}")));
        }

        if euid == 0 || self.allow_uid == Some(euid) {
            return Ok(());
        }
        if self.allow_uid.is_none()
            && (console_uid() == Some(euid)
                || uid_in_group(euid, "admin")
                || uid_in_group(euid, "access_bpf"))
        {
            return Ok(());
        }
        Err(AuthError::Denied(format!("uid {euid} is not permitted")))
    }
}

#[cfg(target_os = "macos")]
fn console_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata("/dev/console").ok()?.uid();
    (uid > 0).then_some(uid)
}

#[cfg(target_os = "macos")]
fn uid_in_group(uid: u32, group_name: &str) -> bool {
    use std::ffi::{CStr, CString, c_char};
    use std::ptr;

    let Ok(c_group) = CString::new(group_name) else {
        return false;
    };

    // Look up the user's passwd record to get their username and primary gid.
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut pbuf = vec![0u8; 16 * 1024];
    let mut presult: *mut libc::passwd = ptr::null_mut();
    // SAFETY: valid buffers and out-pointer passed to POSIX `getpwuid_r`.
    let prc = unsafe {
        libc::getpwuid_r(
            uid,
            &mut pwd,
            pbuf.as_mut_ptr().cast::<c_char>(),
            pbuf.len(),
            &mut presult,
        )
    };
    if prc != 0 || presult.is_null() || pwd.pw_name.is_null() {
        return false;
    }
    // SAFETY: `getpwuid_r` succeeded with a non-null NUL-terminated `pw_name`.
    let username = unsafe { CStr::from_ptr(pwd.pw_name) }.to_bytes().to_vec();
    let primary_gid = pwd.pw_gid;

    // Look up the target group record.
    let mut grp: libc::group = unsafe { std::mem::zeroed() };
    let mut gbuf = vec![0u8; 64 * 1024];
    let mut gresult: *mut libc::group = ptr::null_mut();
    // SAFETY: valid C string, buffers, and out-pointer passed to POSIX `getgrnam_r`.
    let grc = unsafe {
        libc::getgrnam_r(
            c_group.as_ptr(),
            &mut grp,
            gbuf.as_mut_ptr().cast::<c_char>(),
            gbuf.len(),
            &mut gresult,
        )
    };
    if grc != 0 || gresult.is_null() {
        return false;
    }
    if primary_gid == grp.gr_gid {
        return true;
    }

    let mut mem = grp.gr_mem;
    if mem.is_null() {
        return false;
    }
    // SAFETY: `gr_mem` is a NULL-terminated array of NUL-terminated C strings inside `gbuf`.
    unsafe {
        while !(*mem).is_null() {
            if CStr::from_ptr(*mem).to_bytes() == username.as_slice() {
                return true;
            }
            mem = mem.add(1);
        }
    }
    false
}

#[cfg(target_os = "linux")]
impl PeerCheck for UidCheck {
    type Conn = std::os::unix::net::UnixStream;

    fn check(&self, conn: &Self::Conn) -> Result<(), AuthError> {
        use std::os::fd::AsRawFd;

        let mut cred = libc::ucred {
            pid: 0,
            uid: u32::MAX,
            gid: u32::MAX,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `conn.as_raw_fd()` is an open Unix domain socket; `cred` and `len` are valid.
        let rc = unsafe {
            libc::getsockopt(
                conn.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
                &mut len,
            )
        };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            return Err(AuthError::Denied(format!(
                "getsockopt(SO_PEERCRED) failed: {err}"
            )));
        }
        // SAFETY: `geteuid` has no preconditions.
        let self_euid = unsafe { libc::geteuid() };
        if cred.uid == 0
            || self.allow_uid == Some(cred.uid)
            || (self.allow_uid.is_none() && cred.uid == self_euid)
        {
            return Ok(());
        }
        Err(AuthError::Denied(format!(
            "uid {} is not permitted",
            cred.uid
        )))
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
impl PeerCheck for UidCheck {
    type Conn = std::os::unix::net::UnixStream;

    fn check(&self, _conn: &Self::Conn) -> Result<(), AuthError> {
        let _ = self.allow_uid;
        Err(AuthError::NotImplemented(
            "unix socket peer credentials (LOCAL_PEERCRED / SO_PEERCRED)",
        ))
    }
}

/// Named-pipe clients: the current user's SID or `LocalSystem`.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, Default)]
pub struct SidCheck;

#[cfg(windows)]
impl PeerCheck for SidCheck {
    type Conn = std::fs::File;

    fn check(&self, conn: &Self::Conn) -> Result<(), AuthError> {
        use std::os::windows::io::AsRawHandle;
        use std::ptr;

        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Security::{
            EqualSid, GetTokenInformation, IsWellKnownSid, TOKEN_QUERY, TOKEN_USER, TokenUser,
            WinLocalSystemSid,
        };
        use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        struct OwnedHandle(HANDLE);
        impl Drop for OwnedHandle {
            fn drop(&mut self) {
                if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                    // SAFETY: owned valid Win32 handle.
                    unsafe {
                        CloseHandle(self.0);
                    }
                }
            }
        }

        fn token_user_buf(token: HANDLE) -> Result<Vec<u8>, String> {
            let mut needed: u32 = 0;
            // SAFETY: querying required buffer size with null output pointer.
            unsafe {
                GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed);
            }
            if needed == 0 {
                return Err(format!(
                    "GetTokenInformation size query failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let mut buf = vec![0u8; needed as usize];
            // SAFETY: `buf` has at least `needed` bytes.
            let ok = unsafe {
                GetTokenInformation(
                    token,
                    TokenUser,
                    buf.as_mut_ptr().cast(),
                    needed,
                    &mut needed,
                )
            };
            if ok == 0 {
                return Err(format!(
                    "GetTokenInformation failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(buf)
        }

        let mut client_pid: u32 = 0;
        let pipe_handle = conn.as_raw_handle() as HANDLE;
        // SAFETY: `pipe_handle` is an open named pipe handle and `client_pid` is writable.
        if unsafe { GetNamedPipeClientProcessId(pipe_handle, &mut client_pid) } == 0 {
            return Err(AuthError::Denied(format!(
                "GetNamedPipeClientProcessId failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        // SAFETY: opening client process with least-privilege query access.
        let proc_raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, client_pid) };
        if proc_raw.is_null() || proc_raw == INVALID_HANDLE_VALUE {
            return Err(AuthError::Denied(format!(
                "OpenProcess({client_pid}) failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        let proc_handle = OwnedHandle(proc_raw);

        let mut client_tok_raw: HANDLE = ptr::null_mut();
        // SAFETY: `proc_handle.0` is an open process handle.
        if unsafe { OpenProcessToken(proc_handle.0, TOKEN_QUERY, &mut client_tok_raw) } == 0 {
            return Err(AuthError::Denied(format!(
                "OpenProcessToken({client_pid}) failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        let client_tok = OwnedHandle(client_tok_raw);

        let client_buf = token_user_buf(client_tok.0).map_err(AuthError::Denied)?;
        if client_buf.len() < std::mem::size_of::<TOKEN_USER>() {
            return Err(AuthError::Denied("truncated client TOKEN_USER".into()));
        }
        // SAFETY: `client_buf` holds a valid `TOKEN_USER` filled by `GetTokenInformation`.
        let client_sid = unsafe { (*(client_buf.as_ptr().cast::<TOKEN_USER>())).User.Sid };
        if client_sid.is_null() {
            return Err(AuthError::Denied("null client SID".into()));
        }

        // Allow LocalSystem.
        // SAFETY: `client_sid` points to a valid SID inside `client_buf`.
        if unsafe { IsWellKnownSid(client_sid, WinLocalSystemSid) } != 0 {
            return Ok(());
        }

        // Compare against current process user SID.
        let mut self_tok_raw: HANDLE = ptr::null_mut();
        // SAFETY: `GetCurrentProcess()` returns a valid pseudo-handle.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut self_tok_raw) } == 0 {
            return Err(AuthError::Denied(format!(
                "OpenProcessToken(self) failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        let self_tok = OwnedHandle(self_tok_raw);
        let self_buf = token_user_buf(self_tok.0).map_err(AuthError::Denied)?;
        if self_buf.len() < std::mem::size_of::<TOKEN_USER>() {
            return Err(AuthError::Denied("truncated self TOKEN_USER".into()));
        }
        // SAFETY: `self_buf` holds a valid `TOKEN_USER` filled by `GetTokenInformation`.
        let self_sid = unsafe { (*(self_buf.as_ptr().cast::<TOKEN_USER>())).User.Sid };
        if !self_sid.is_null() && unsafe { EqualSid(client_sid, self_sid) } != 0 {
            return Ok(());
        }

        Err(AuthError::Denied(format!(
            "client pid {client_pid} SID is not permitted"
        )))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn uid_check_allows_matching_uid_and_denies_other_uid() {
        // SAFETY: `geteuid` has no preconditions.
        let current_euid = unsafe { libc::geteuid() };
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();

        assert_eq!(
            UidCheck {
                allow_uid: Some(current_euid),
            }
            .check(&a),
            Ok(())
        );

        if current_euid != 0 {
            let other_uid = current_euid.wrapping_add(1).max(1);
            let err = UidCheck {
                allow_uid: Some(other_uid),
            }
            .check(&a)
            .unwrap_err();
            assert!(matches!(err, AuthError::Denied(_)));
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    #[test]
    fn unimplemented_check_refuses() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let e = UidCheck {
            allow_uid: Some(501),
        }
        .check(&a)
        .unwrap_err();
        assert!(matches!(e, AuthError::NotImplemented(_)));
        assert!(
            e.to_string()
                .starts_with("peer check not implemented on this OS")
        );
    }
}
