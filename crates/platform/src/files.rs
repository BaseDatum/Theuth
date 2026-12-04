//! Owner-only files and atomic replacement as portable primitives (58 §0.8):
//! mode `0600`/`0700` on Unix, a protected owner-only DACL on Windows.

use std::io;
use std::path::Path;

/// Write `bytes` to a unique `.<file name>.<pid>.<n>.tmp` readable by the owner
/// only, then rename it over `path`. On Windows the rename retries briefly when
/// an indexer or AV holds the destination (a sharing violation), instead of
/// failing.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let base = path.file_name().unwrap_or_default();

    for attempt in 0..8u32 {
        let mut name = std::ffi::OsString::from(".");
        name.push(base);
        name.push(format!(
            ".{pid}.{}.tmp",
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let tmp = path.with_file_name(name);
        match imp::create(&tmp, true, bytes) {
            Ok(()) => {
                return imp::rename(&tmp, path).inspect_err(|_| {
                    let _ = std::fs::remove_file(&tmp);
                });
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 7 => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique private temp file",
    ))
}

/// How [`clone_or_copy_private`] duplicated a file's contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloneMethod {
    /// Filesystem copy-on-write clone (APFS `clonefile`, Linux `FICLONE`).
    Reflink,
    /// Regular byte copy fallback (cross-mount, non-CoW filesystem, or unsupported OS).
    Copy,
}

/// Write `bytes` to a unique `.<file name>.<pid>.<n>.tmp` beside `path`, then
/// rename it over `path` (the same rename as [`write_private`]); the temp is
/// removed on error. No directory creation, no fsync, no chmod: the umask
/// default, as `fs::write` plus `rename`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_inner(path, bytes, false, None)
}

/// [`write_atomic`] with `sync_data` on the temp before the rename.
pub fn write_atomic_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_inner(path, bytes, true, None)
}

/// [`write_atomic`] setting `mode` (Unix permission bits, e.g. `0o600` or
/// `0o755`) on the temp file before renaming over `path`, so sensitive files
/// never briefly appear with looser umask permissions. `mode` is ignored on
/// Windows.
pub fn write_atomic_with_mode(path: &Path, bytes: &[u8], mode: Option<u32>) -> io::Result<()> {
    write_atomic_inner(path, bytes, false, mode)
}

fn write_atomic_inner(path: &Path, bytes: &[u8], sync: bool, mode: Option<u32>) -> io::Result<()> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = path.with_file_name(name);
    let written = (|| {
        let mut f = imp::create_temp(&tmp, mode)?;
        f.write_all(bytes)?;
        if sync {
            f.sync_data()?;
        }
        if let Some(m) = mode {
            imp::set_file_mode(&tmp, m)?;
        }
        Ok(())
    })();
    written
        .and_then(|()| imp::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

/// Duplicate `src` into a brand-new owner-only file at `dst` (which must not
/// already exist), using an OS copy-on-write clone where supported (APFS
/// `clonefile` on macOS, `FICLONE` on Linux) and falling back cleanly to a
/// regular copy on cross-mount or non-CoW filesystems.
pub fn clone_or_copy_private(src: &Path, dst: &Path) -> io::Result<CloneMethod> {
    imp::clone_or_copy_private(src, dst)
}

/// Unix permission bits (`mode & 0o7777`) of `path`; `None` on Windows.
pub fn file_mode(path: &Path) -> io::Result<Option<u32>> {
    imp::file_mode(path)
}

/// Create `path` owner-only with `bytes`; `AlreadyExists` when it is there
/// (the caller decides whose wins).
pub fn create_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    imp::create(path, true, bytes)
}

/// Make an existing file owner-only.
pub fn set_private(path: &Path) -> io::Result<()> {
    imp::restrict(path, false)
}

/// `create_dir_all`, the created directories owner-only.
pub fn private_dir(path: &Path) -> io::Result<()> {
    imp::private_dir(path)
}

/// Mark a fresh binary runnable (`0755`); nothing to do on Windows.
pub fn set_executable(path: &Path) -> io::Result<()> {
    imp::set_executable(path)
}

/// Move `new` over `dest`, where `dest` may be the running executable:
/// a rename on Unix (the old image stays mapped), `self-replace` on Windows
/// (a running `.exe` cannot be overwritten, only renamed aside; 58 §0.5).
pub fn replace_executable(new: &Path, dest: &Path) -> io::Result<()> {
    imp::replace_executable(new, dest)
}

/// Whether this process may create and rename entries in `dir`.
pub fn writable(dir: &Path) -> bool {
    imp::writable(dir)
}

#[cfg(unix)]
mod imp {
    use std::io::{self, Write as _};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
    use std::path::Path;

    use super::CloneMethod;

    pub fn create(path: &Path, new: bool, bytes: &[u8]) -> io::Result<()> {
        let mut open = std::fs::OpenOptions::new();
        open.write(true).mode(0o600);
        if new {
            open.create_new(true);
        } else {
            open.create(true).truncate(true);
        }
        open.open(path)?.write_all(bytes)
    }

    pub fn create_temp(path: &Path, mode: Option<u32>) -> io::Result<std::fs::File> {
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create_new(true);
        if let Some(m) = mode {
            open.mode(m & 0o777);
        }
        open.open(path)
    }

    pub fn file_mode(path: &Path) -> io::Result<Option<u32>> {
        Ok(Some(std::fs::metadata(path)?.permissions().mode() & 0o7777))
    }

    pub fn set_file_mode(path: &Path, mode: u32) -> io::Result<()> {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o7777))
    }

    #[cfg(not(target_os = "linux"))]
    fn copy_private(src: &Path, dst: &Path) -> io::Result<CloneMethod> {
        let mut s = std::fs::File::open(src)?;
        let mut d = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dst)?;
        if let Err(e) = io::copy(&mut s, &mut d) {
            drop(d);
            let _ = std::fs::remove_file(dst);
            return Err(e);
        }
        Ok(CloneMethod::Copy)
    }

    #[cfg(target_os = "macos")]
    pub fn clone_or_copy_private(src: &Path, dst: &Path) -> io::Result<CloneMethod> {
        let (Ok(src_c), Ok(dst_c)) = (
            std::ffi::CString::new(src.as_os_str().as_bytes()),
            std::ffi::CString::new(dst.as_os_str().as_bytes()),
        ) else {
            return copy_private(src, dst);
        };
        // SAFETY: both paths are valid NUL-terminated C strings.
        if unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), 0) } == 0 {
            if let Err(e) = restrict(dst, false) {
                let _ = std::fs::remove_file(dst);
                return Err(e);
            }
            return Ok(CloneMethod::Reflink);
        }
        let err = io::Error::last_os_error();
        if matches!(
            err.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::AlreadyExists
        ) {
            return Err(err);
        }
        copy_private(src, dst)
    }

    #[cfg(target_os = "linux")]
    pub fn clone_or_copy_private(src: &Path, dst: &Path) -> io::Result<CloneMethod> {
        use std::os::fd::AsRawFd as _;

        // `_IOW(0x94, 9, int)` on Linux (x86_64, aarch64, riscv64, etc.).
        const FICLONE: libc::c_ulong = 0x4004_9409;

        let mut s = std::fs::File::open(src)?;
        let mut d = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dst)?;
        // SAFETY: both file descriptors are valid and open for the duration of the ioctl.
        let rc = unsafe { libc::ioctl(d.as_raw_fd(), FICLONE as _, s.as_raw_fd()) };
        if rc == 0 {
            return Ok(CloneMethod::Reflink);
        }
        if let Err(e) = io::copy(&mut s, &mut d) {
            drop(d);
            let _ = std::fs::remove_file(dst);
            return Err(e);
        }
        Ok(CloneMethod::Copy)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub fn clone_or_copy_private(src: &Path, dst: &Path) -> io::Result<CloneMethod> {
        copy_private(src, dst)
    }

    pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    pub fn restrict(path: &Path, dir: bool) -> io::Result<()> {
        let mode = if dir { 0o700 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }

    pub fn private_dir(path: &Path) -> io::Result<()> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
    }

    pub fn set_executable(path: &Path) -> io::Result<()> {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
    }

    pub fn replace_executable(new: &Path, dest: &Path) -> io::Result<()> {
        std::fs::rename(new, dest)
    }

    pub fn writable(dir: &Path) -> bool {
        let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `c` is a valid NUL-terminated path.
        unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
    }
}

// ponytail: unverified on Windows — step 5's check: `icacls` on
// `secrets.key`, `link/identity` and the rpc token shows the user only.
#[cfg(windows)]
mod imp {
    use std::io::{self, Write as _};
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_SHARING_VIOLATION, ERROR_SUCCESS, HANDLE,
    };
    use windows_sys::Win32::Security::Authorization::{SE_FILE_OBJECT, SetNamedSecurityInfoW};
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAceEx, CONTAINER_INHERIT_ACE,
        DACL_SECURITY_INFORMATION, GetLengthSid, GetTokenInformation, InitializeAcl,
        OBJECT_INHERIT_ACE, PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    fn check(ok: windows_sys::core::BOOL) -> io::Result<()> {
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// The current user's SID as `TOKEN_USER` bytes (the SID points into them).
    fn user_sid() -> io::Result<Vec<u8>> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: the pseudo-handle needs no close; `token` is a valid out pointer.
        check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) })?;
        let mut len = 0u32;
        // SAFETY: a size query; the buffer-too-small error is expected.
        unsafe {
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &raw mut len);
        }
        let mut buf = vec![0u8; len as usize];
        // SAFETY: `buf` has the length the first call asked for.
        let ok = unsafe {
            GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &raw mut len)
        };
        // SAFETY: `token` came from OpenProcessToken above.
        unsafe {
            CloseHandle(token);
        }
        check(ok)?;
        Ok(buf)
    }

    /// Replace `path`'s DACL with one ACE: the current user, full control,
    /// no inheritance from the parent (`PROTECTED`). Directories pass the
    /// ACE on to what is created inside them.
    pub fn restrict(path: &Path, dir: bool) -> io::Result<()> {
        let user = user_sid()?;
        // SAFETY: `user` holds a TOKEN_USER whose SID pointer targets the same buffer.
        let sid = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        // SAFETY: `sid` is a valid SID from the token.
        let sid_len = unsafe { GetLengthSid(sid) } as usize;
        let acl_len = std::mem::size_of::<ACL>() + std::mem::size_of::<ACCESS_ALLOWED_ACE>()
            - std::mem::size_of::<u32>()
            + sid_len;
        let mut acl = vec![0u8; acl_len];
        let flags = if dir {
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
        } else {
            0
        };
        // SAFETY: `acl` is `acl_len` zeroed bytes, sized for one ACE with this SID.
        unsafe {
            check(InitializeAcl(
                acl.as_mut_ptr().cast(),
                acl_len as u32,
                ACL_REVISION,
            ))?;
            check(AddAccessAllowedAceEx(
                acl.as_mut_ptr().cast(),
                ACL_REVISION,
                flags,
                FILE_ALL_ACCESS,
                sid,
            ))?;
        }
        let name = wide(path);
        // SAFETY: `name` is NUL-terminated; `acl` is an initialised ACL.
        let err = unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                acl.as_ptr().cast(),
                std::ptr::null(),
            )
        };
        if err == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(err as i32))
        }
    }

    pub fn create(path: &Path, new: bool, bytes: &[u8]) -> io::Result<()> {
        let mut open = std::fs::OpenOptions::new();
        open.write(true);
        if new {
            open.create_new(true);
        } else {
            open.create(true).truncate(true);
        }
        let mut f = open.open(path)?;
        // Restricted before the contents land; the empty file was briefly inherited-ACL.
        restrict(path, false)?;
        f.write_all(bytes)
    }

    pub fn create_temp(path: &Path, _mode: Option<u32>) -> io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
    }

    pub fn file_mode(_: &Path) -> io::Result<Option<u32>> {
        Ok(None)
    }

    pub fn set_file_mode(_: &Path, _mode: u32) -> io::Result<()> {
        Ok(())
    }

    pub fn clone_or_copy_private(src: &Path, dst: &Path) -> io::Result<super::CloneMethod> {
        let mut s = std::fs::File::open(src)?;
        let mut d = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dst)?;
        if let Err(e) = restrict(dst, false).and_then(|()| io::copy(&mut s, &mut d).map(|_| ())) {
            drop(d);
            let _ = std::fs::remove_file(dst);
            return Err(e);
        }
        Ok(super::CloneMethod::Copy)
    }

    /// `MoveFileExW(REPLACE_EXISTING)` under the hood; a destination held
    /// open by an indexer or AV is a sharing violation for a moment.
    pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
        let mut tries = 0;
        loop {
            match std::fs::rename(from, to) {
                Err(e)
                    if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) && tries < 10 =>
                {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(20));
                }
                r => return r,
            }
        }
    }

    pub fn private_dir(path: &Path) -> io::Result<()> {
        std::fs::create_dir_all(path)?;
        restrict(path, true)
    }

    pub fn set_executable(_: &Path) -> io::Result<()> {
        Ok(())
    }

    pub fn replace_executable(new: &Path, dest: &Path) -> io::Result<()> {
        let running = std::env::current_exe()
            .ok()
            .and_then(|e| e.canonicalize().ok());
        if dest.canonicalize().ok() == running && running.is_some() {
            self_replace::self_replace(new)?;
            std::fs::remove_file(new)
        } else {
            rename(new, dest)
        }
    }

    /// Probe real NTFS write access instead of `FILE_ATTRIBUTE_READONLY`,
    /// which on Windows directories is an Explorer metadata flag, not an ACL check.
    pub fn writable(dir: &Path) -> bool {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        if !dir.is_dir() {
            return false;
        }
        let probe = dir.join(format!(
            ".theuth-write-probe-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(file) => {
                drop(file);
                let _ = std::fs::remove_file(&probe);
                true
            }
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("platform-files-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn write_private_replaces_and_leaves_no_temp() {
        let d = scratch("write");
        private_dir(&d).unwrap();
        let p = d.join("secret");
        write_private(&p, b"one").unwrap();
        write_private(&p, b"two").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&p), 0o600);
            assert_eq!(mode(&d), 0o700);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn write_private_concurrent_writers_never_collide() {
        let d = scratch("write-private-race");
        private_dir(&d).unwrap();
        let p = d.join("secret.json");
        let handles: Vec<_> = (*b"abcd")
            .into_iter()
            .map(|c| {
                let p = p.clone();
                std::thread::spawn(move || {
                    for _ in 0..40 {
                        write_private(&p, &vec![c; 2048]).unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let got = std::fs::read(&p).unwrap();
        assert_eq!(got.len(), 2048);
        assert!(got.iter().all(|b| *b == got[0]));
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        #[cfg(unix)]
        {
            assert_eq!(file_mode(&p).unwrap(), Some(0o600));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn write_atomic_replaces_and_leaves_no_temp() {
        let d = scratch("atomic");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("f.json");
        write_atomic(&p, b"one").unwrap();
        write_atomic_synced(&p, b"two").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn write_atomic_concurrent_writers_never_tear() {
        let d = scratch("atomic-race");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("f");
        let handles: Vec<_> = (*b"ab")
            .into_iter()
            .map(|c| {
                let p = p.clone();
                std::thread::spawn(move || {
                    for _ in 0..50 {
                        write_atomic(&p, &vec![c; 4096]).unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let got = std::fs::read(&p).unwrap();
        assert_eq!(got.len(), 4096);
        assert!(got.iter().all(|b| *b == got[0]));
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn create_private_refuses_an_existing_file() {
        let d = scratch("create");
        private_dir(&d).unwrap();
        let p = d.join("key");
        create_private(&p, b"first").unwrap();
        let e = create_private(&p, b"second").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&p).unwrap(), b"first");
        assert!(writable(&d));
    }

    #[test]
    fn writable_probes_dir_and_rejects_missing_path() {
        let d = scratch("writable");
        assert!(!writable(&d), "non-existent path must not be writable");
        std::fs::create_dir_all(&d).unwrap();
        assert!(writable(&d), "fresh temp dir must be writable");
        assert_eq!(
            std::fs::read_dir(&d).unwrap().count(),
            0,
            "writable probe must leave no stray files"
        );
        assert!(
            !writable(&d.join("missing")),
            "missing child path must not be writable"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn clone_or_copy_private_clones_bytes_is_owner_only_and_refuses_overwrite() {
        let d = scratch("clone");
        private_dir(&d).unwrap();
        let src = d.join("src.conf");
        std::fs::write(&src, b"Host prod\n  User deploy\n").unwrap();
        let dst = d.join("dst.blob");
        let _method = clone_or_copy_private(&src, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"Host prod\n  User deploy\n");
        // Modifying src after clone must not mutate dst (independent copy or CoW).
        std::fs::write(&src, b"changed").unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"Host prod\n  User deploy\n");
        // Refuses to overwrite an existing destination.
        let err = clone_or_copy_private(&src, &dst).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        #[cfg(unix)]
        {
            assert_eq!(file_mode(&dst).unwrap(), Some(0o600));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn write_atomic_with_mode_preserves_explicit_unix_mode() {
        let d = scratch("mode");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("script.sh");
        write_atomic_with_mode(&p, b"#!/bin/sh\necho hi\n", Some(0o750)).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"#!/bin/sh\necho hi\n");
        #[cfg(unix)]
        {
            assert_eq!(file_mode(&p).unwrap(), Some(0o750));
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
