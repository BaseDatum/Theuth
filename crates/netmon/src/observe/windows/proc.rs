//! Windows process names, paths and users for [`ProcRef`]s (also compiled into `dns/windows.rs` with `#[path]`,
//! since `observe::windows` is private to `observe`).
//!
//! Names come from a Toolhelp process snapshot, which lists every process to every user; the full image path
//! (`QueryFullProcessImageNameW`) and the owning user (token → `LookupAccountSidW`) need
//! `PROCESS_QUERY_LIMITED_INFORMATION`, which an unelevated user does not get for other users' and some protected
//! processes: those keep their name and lose path and user.

use std::collections::HashMap;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::{
    GetTokenInformation, LookupAccountSidW, SID_NAME_USE, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER,
    TokenElevation, TokenUser,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

use crate::types::ProcRef;

/// Process lookups with a per-pid cache, invalidated when the pid's image name changes (pid reuse) or it exits.
#[derive(Debug, Default)]
pub(crate) struct ProcTable {
    names: HashMap<u32, String>,
    details: HashMap<u32, ProcRef>,
}

impl ProcTable {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Re-read the process list (one Toolhelp snapshot).
    pub(crate) fn refresh(&mut self) {
        let Some(names) = process_names() else { return };
        self.details
            .retain(|pid, p| names.get(pid).is_some_and(|n| *n == p.name));
        self.names = names;
    }

    /// The process `pid` as of the last [`ProcTable::refresh`]; `None` for pid 0 (idle / unowned sockets).
    pub(crate) fn get(&mut self, pid: u32) -> Option<ProcRef> {
        if pid == 0 {
            return None;
        }
        if let Some(p) = self.details.get(&pid) {
            return Some(p.clone());
        }
        let name = self.names.get(&pid).cloned();
        let (path, user) = open_details(pid);
        let name = name
            .or_else(|| {
                path.as_deref()
                    .and_then(|p| p.rsplit('\\').next())
                    .map(short_name)
            })
            .unwrap_or_else(|| format!("pid {pid}"));
        let p = ProcRef {
            pid,
            name,
            path,
            user,
        };
        if self.names.contains_key(&pid) {
            self.details.insert(pid, p.clone());
        }
        Some(p)
    }
}

/// pid → short name (`firefox`, as `Get-Process` shows it) of every running process.
fn process_names() -> Option<HashMap<u32, String>> {
    // SAFETY: plain FFI call; the handle is closed below.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return None;
    }
    let _close = OwnedHandle(snap);
    let mut out = HashMap::new();
    // SAFETY: PROCESSENTRY32W is plain data; all-zero is valid before setting dwSize.
    let mut e: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: `snap` is a process snapshot and `e` has its size set.
    let mut ok = unsafe { Process32FirstW(snap, &mut e) };
    while ok != 0 {
        out.insert(e.th32ProcessID, short_name(&from_wide(&e.szExeFile)));
        // SAFETY: as above.
        ok = unsafe { Process32NextW(snap, &mut e) };
    }
    Some(out)
}

/// Full image path and `DOMAIN\user` of `pid`, when this user may open it.
fn open_details(pid: u32) -> (Option<String>, Option<String>) {
    // SAFETY: plain FFI call; the handle is closed below.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return (None, None);
    }
    let h = OwnedHandle(h);
    (image_path(h.0), token_user(h.0))
}

fn image_path(h: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` UTF-16 units.
    let ok =
        unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) };
    (ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

fn token_user(process: HANDLE) -> Option<String> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `token` receives a handle we close below.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let token = OwnedHandle(token);
    // TOKEN_USER plus the SID it points into; u64 for alignment.
    let mut buf = [0u64; 64];
    let mut len = 0u32;
    // SAFETY: `buf` is writable for its byte size.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buf.as_mut_ptr().cast(),
            std::mem::size_of_val(&buf) as u32,
            &mut len,
        )
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: on success `buf` starts with a TOKEN_USER whose SID points inside `buf`.
    let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut name = [0u16; 256];
    let mut domain = [0u16; 256];
    let (mut nl, mut dl) = (name.len() as u32, domain.len() as u32);
    let mut use_: SID_NAME_USE = 0;
    // SAFETY: buffers and their lengths match; `sid` is valid while `buf` lives.
    let ok = unsafe {
        LookupAccountSidW(
            std::ptr::null(),
            sid,
            name.as_mut_ptr(),
            &mut nl,
            domain.as_mut_ptr(),
            &mut dl,
            &mut use_,
        )
    };
    if ok == 0 {
        return None;
    }
    let (name, domain) = (from_wide(&name), from_wide(&domain));
    Some(if domain.is_empty() {
        name
    } else {
        format!("{domain}\\{name}")
    })
}

/// Whether this process runs with an elevated (administrator) token.
pub(crate) fn is_elevated() -> bool {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `token` receives a handle we close below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let token = OwnedHandle(token);
    let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut len = 0u32;
    // SAFETY: `e` is a TOKEN_ELEVATION and we pass its size.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            (&mut e as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    };
    ok != 0 && e.TokenIsElevated != 0
}

/// UTF-16 up to the first NUL.
pub(crate) fn from_wide(s: &[u16]) -> String {
    let end = s.iter().position(|c| *c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

/// The image file name without a trailing `.exe` (`firefox.exe` → `firefox`); the full path stays in `path`.
pub(crate) fn short_name(image: &str) -> String {
    let n = image.len();
    if n > 4 && image.is_char_boundary(n - 4) && image[n - 4..].eq_ignore_ascii_case(".exe") {
        image[..n - 4].to_owned()
    } else {
        image.to_owned()
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: a handle we opened, closed once.
        unsafe { CloseHandle(self.0) };
    }
}
