//! libproc process helpers: pid list, full name, executable path, CPU time.

use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::sync::LazyLock;

use crate::types::ProcRef;

/// Every pid on the system (`proc_listallpids`).
pub(super) fn list_pids() -> Vec<i32> {
    // SAFETY: a null buffer asks for the current count only.
    let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if n <= 0 {
        return Vec::new();
    }
    // Room for processes started between the two calls.
    let mut pids = vec![0i32; n as usize + 64];
    let bytes = (pids.len() * size_of::<i32>()) as c_int;
    // SAFETY: `pids` holds `bytes` bytes of `c_int`.
    let got = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast::<c_void>(), bytes) };
    pids.truncate(got.max(0) as usize);
    pids.retain(|&p| p > 0);
    pids
}

/// The process name (`proc_name`, up to 32 bytes; longer than `ps`/`nettop`'s 15).
pub(super) fn name(pid: i32) -> Option<String> {
    let mut buf = [0u8; 64];
    // SAFETY: `buf` is writable for its length.
    let n = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast::<c_void>(), buf.len() as u32) };
    (n > 0)
        .then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
        .filter(|s| !s.is_empty())
}

/// The executable path (`proc_pidpath`).
pub(super) fn path(pid: i32) -> Option<String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is writable for its length.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast::<c_void>(), buf.len() as u32) };
    (n > 0)
        .then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
        .filter(|s| !s.is_empty())
}

/// User + system CPU time of `pid` in nanoseconds (`PROC_PIDTASKINFO`; mach ticks converted with the
/// timebase, which is not 1:1 on Apple silicon).
pub(super) fn cpu_ns(pid: i32) -> Option<u64> {
    let mut ti: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = size_of::<libc::proc_taskinfo>() as c_int;
    // SAFETY: `ti` is a writable `proc_taskinfo` of `size` bytes.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            (&raw mut ti).cast::<c_void>(),
            size,
        )
    };
    if n != size {
        return None;
    }
    let (numer, denom) = timebase();
    let ticks = ti.pti_total_user.saturating_add(ti.pti_total_system) as u128;
    Some((ticks * numer as u128 / denom.max(1) as u128) as u64)
}

#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    // Declared here: libc's binding is deprecated in favour of the `mach2` crate.
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> c_int;
}

/// Mach tick → nanosecond ratio.
static TIMEBASE: LazyLock<(u32, u32)> = LazyLock::new(|| {
    let mut tb = MachTimebaseInfo { numer: 1, denom: 1 };
    // SAFETY: `tb` is a writable `mach_timebase_info`.
    if unsafe { mach_timebase_info(&mut tb) } != 0 || tb.denom == 0 {
        return (1, 1);
    }
    (tb.numer, tb.denom)
});

fn timebase() -> (u32, u32) {
    *TIMEBASE
}

/// pid → [`ProcRef`] for one snapshot or one sampler run; `fallback` names a process the kernel will not name.
#[derive(Default)]
pub(super) struct ProcCache {
    map: HashMap<u32, ProcRef>,
}

impl ProcCache {
    /// The process `pid`, named by `proc_name` (else `fallback`), with its path when readable.
    pub(super) fn get(&mut self, pid: u32, fallback: Option<&str>) -> ProcRef {
        self.map
            .entry(pid)
            .or_insert_with(|| {
                let p = pid as i32;
                let path = path(p);
                let name = name(p)
                    .or_else(|| fallback.map(str::to_owned))
                    .or_else(|| {
                        path.as_deref()
                            .and_then(|x| x.rsplit('/').next())
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| format!("pid {pid}"));
                ProcRef {
                    pid,
                    name,
                    path,
                    user: None,
                }
            })
            .clone()
    }

    /// Forget pids not in `alive` (pid reuse).
    pub(super) fn retain(&mut self, alive: impl Fn(u32) -> bool) {
        self.map.retain(|&pid, _| alive(pid));
    }
}
