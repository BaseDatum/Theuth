//! Windows named-pipe server (`\\.\pipe\<name>`) for `theuth-netcapd`
//! (design 251 C4, Part C FC3, lane `L3-netcapd-helper`).
//!
//! Frozen contract: lane `L3-netcapd-helper` owns this file.

use crate::server::CaptureBackend;

/// Listen on `\\.\pipe\<name>` (Windows) and serve authenticated clients one at a time.
/// On non-Windows targets returns `"--pipe is Windows only; use --socket or --stdio"`.
pub fn serve_pipe(name: &str, backend: &mut dyn CaptureBackend) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let _ = (name, backend);
        Err("--pipe is Windows only; use --socket or --stdio".into())
    }
    #[cfg(windows)]
    {
        windows_impl::serve_pipe_windows(name, backend)
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::{self, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::ptr;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, AddAccessAllowedAce, CreateWellKnownSid, GetLengthSid,
        GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor, SECURITY_ATTRIBUTES,
        SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl, TOKEN_QUERY, TOKEN_USER, TokenUser,
        WinLocalSystemSid,
    };
    use windows_sys::Win32::Storage::FileSystem::{FlushFileBuffers, PIPE_ACCESS_DUPLEX};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use crate::auth::{PeerCheck, SidCheck};
    use crate::server::{self, CaptureBackend};

    const SECURITY_DESCRIPTOR_REVISION: u32 = 1;
    const ACL_REVISION: u32 = 2;
    const GENERIC_ALL_ACCESS: u32 = 0x1000_0000;
    const PIPE_BUFFER_SIZE: u32 = 65_536;

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: valid owned Win32 handle.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    /// Backing storage for an owner-only (current user + LocalSystem) Win32 security descriptor.
    struct OwnerSecurity {
        _acl_buf: Vec<u32>,
        sd: SECURITY_DESCRIPTOR,
    }

    impl OwnerSecurity {
        fn new() -> Result<Self, String> {
            let mut tok_raw: HANDLE = ptr::null_mut();
            // SAFETY: querying current process token with `TOKEN_QUERY`.
            if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok_raw) } == 0 {
                return Err(format!(
                    "OpenProcessToken(self) failed: {}",
                    io::Error::last_os_error()
                ));
            }
            let tok = OwnedHandle(tok_raw);

            let mut needed: u32 = 0;
            // SAFETY: size query with null buffer.
            unsafe {
                GetTokenInformation(tok.0, TokenUser, ptr::null_mut(), 0, &mut needed);
            }
            if needed == 0 {
                return Err(format!(
                    "GetTokenInformation size failed: {}",
                    io::Error::last_os_error()
                ));
            }
            let mut user_buf = vec![0u8; needed as usize];
            // SAFETY: `user_buf` is `needed` bytes long.
            if unsafe {
                GetTokenInformation(
                    tok.0,
                    TokenUser,
                    user_buf.as_mut_ptr().cast(),
                    needed,
                    &mut needed,
                )
            } == 0
            {
                return Err(format!(
                    "GetTokenInformation failed: {}",
                    io::Error::last_os_error()
                ));
            }
            // SAFETY: `user_buf` holds a valid `TOKEN_USER`.
            let user_sid = unsafe { (*(user_buf.as_ptr().cast::<TOKEN_USER>())).User.Sid };
            if user_sid.is_null() {
                return Err("current process user SID is null".into());
            }

            // Build LocalSystem SID.
            let mut sys_sid = vec![0u8; 68];
            let mut sys_sid_len = sys_sid.len() as u32;
            // SAFETY: `sys_sid` has room for `SECURITY_MAX_SID_SIZE` (68) bytes.
            if unsafe {
                CreateWellKnownSid(
                    WinLocalSystemSid,
                    ptr::null_mut(),
                    sys_sid.as_mut_ptr().cast(),
                    &mut sys_sid_len,
                )
            } == 0
            {
                return Err(format!(
                    "CreateWellKnownSid(LocalSystem) failed: {}",
                    io::Error::last_os_error()
                ));
            }

            // SAFETY: `user_sid` and `sys_sid` are valid SIDs.
            let user_len = unsafe { GetLengthSid(user_sid) } as usize;
            let sys_len = unsafe { GetLengthSid(sys_sid.as_mut_ptr().cast()) } as usize;
            let raw_acl_size = std::mem::size_of::<ACL>()
                + 2 * std::mem::size_of::<ACCESS_ALLOWED_ACE>()
                + user_len
                + sys_len
                + 64;
            let acl_size = ((raw_acl_size + 3) & !3) as u32;
            let mut acl_buf = vec![0u32; (acl_size as usize) / 4];
            let acl_ptr = acl_buf.as_mut_ptr().cast::<ACL>();

            // SAFETY: initializing an ACL inside `acl_buf` and adding two ACEs (current user + SYSTEM).
            unsafe {
                if InitializeAcl(acl_ptr, acl_size, ACL_REVISION) == 0 {
                    return Err(format!(
                        "InitializeAcl failed: {}",
                        io::Error::last_os_error()
                    ));
                }
                if AddAccessAllowedAce(acl_ptr, ACL_REVISION, GENERIC_ALL_ACCESS, user_sid) == 0 {
                    return Err(format!(
                        "AddAccessAllowedAce(user) failed: {}",
                        io::Error::last_os_error()
                    ));
                }
                if AddAccessAllowedAce(
                    acl_ptr,
                    ACL_REVISION,
                    GENERIC_ALL_ACCESS,
                    sys_sid.as_mut_ptr().cast(),
                ) == 0
                {
                    return Err(format!(
                        "AddAccessAllowedAce(LocalSystem) failed: {}",
                        io::Error::last_os_error()
                    ));
                }
            }

            // SAFETY: zero-initialized `SECURITY_DESCRIPTOR` initialized immediately below.
            let mut sd: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
            let sd_ptr = (&mut sd as *mut SECURITY_DESCRIPTOR).cast();
            // SAFETY: `sd_ptr` and `acl_ptr` remain valid for the lifetime of `OwnerSecurity`.
            unsafe {
                if InitializeSecurityDescriptor(sd_ptr, SECURITY_DESCRIPTOR_REVISION) == 0 {
                    return Err(format!(
                        "InitializeSecurityDescriptor failed: {}",
                        io::Error::last_os_error()
                    ));
                }
                if SetSecurityDescriptorDacl(sd_ptr, 1, acl_ptr, 0) == 0 {
                    return Err(format!(
                        "SetSecurityDescriptorDacl failed: {}",
                        io::Error::last_os_error()
                    ));
                }
            }

            Ok(Self {
                _acl_buf: acl_buf,
                sd,
            })
        }

        fn as_attrs(&mut self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: (&mut self.sd as *mut SECURITY_DESCRIPTOR).cast(),
                bInheritHandle: 0,
            }
        }
    }

    /// Pipe writer wrapper that flushes and disconnects the server pipe cleanly on drop.
    struct PipeWriter(File);

    impl Write for PipeWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }

    impl Drop for PipeWriter {
        fn drop(&mut self) {
            let h = self.0.as_raw_handle() as HANDLE;
            // SAFETY: `h` is an open server-side named pipe handle.
            unsafe {
                FlushFileBuffers(h);
                DisconnectNamedPipe(h);
            }
        }
    }

    pub fn serve_pipe_windows(name: &str, backend: &mut dyn CaptureBackend) -> Result<(), String> {
        let pipe_path = if name.starts_with(r"\\.\pipe\") {
            name.to_string()
        } else {
            format!(r"\\.\pipe\{name}")
        };
        let wide_path: Vec<u16> = OsStr::new(&pipe_path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let mut sec = OwnerSecurity::new()?;
        let check = SidCheck::default();

        loop {
            let sa = sec.as_attrs();
            // SAFETY: valid NUL-terminated UTF-16 pipe name and owner-only `SECURITY_ATTRIBUTES`.
            let handle = unsafe {
                CreateNamedPipeW(
                    wide_path.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    PIPE_BUFFER_SIZE,
                    PIPE_BUFFER_SIZE,
                    0,
                    &sa,
                )
            };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return Err(format!(
                    "CreateNamedPipeW({pipe_path}) failed: {}",
                    io::Error::last_os_error()
                ));
            }

            // SAFETY: `handle` is an open server-side named pipe handle.
            let connected = unsafe { ConnectNamedPipe(handle, ptr::null_mut()) };
            if connected == 0 && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED {
                let err = io::Error::last_os_error();
                // SAFETY: closing failed pipe instance.
                unsafe {
                    CloseHandle(handle);
                }
                eprintln!("theuth-netcapd: ConnectNamedPipe({pipe_path}): {err}");
                continue;
            }

            // SAFETY: transferring ownership of `handle` into `File`.
            let file = unsafe { File::from_raw_handle(handle as _) };
            if let Err(e) = check.check(&file) {
                eprintln!("theuth-netcapd: {e}");
                // SAFETY: disconnecting rejected client before closing handle.
                unsafe {
                    DisconnectNamedPipe(file.as_raw_handle() as HANDLE);
                }
                continue;
            }

            let reader = match file.try_clone() {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("theuth-netcapd: pipe clone failed: {e}");
                    // SAFETY: disconnecting pipe before closing.
                    unsafe {
                        DisconnectNamedPipe(file.as_raw_handle() as HANDLE);
                    }
                    continue;
                }
            };
            let writer = PipeWriter(file);
            if let Err(e) = server::serve(reader, writer, backend) {
                eprintln!("theuth-netcapd: pipe session ended: {e}");
            }
        }
    }
}
