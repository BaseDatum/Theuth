//! The socket table of the user's processes from libproc (`PROC_PIDLISTFDS` + `PROC_PIDFDSOCKETINFO`).
//!
//! `struct socket_fdinfo` (`<sys/proc_info.h>`) is read as bytes at fixed offsets instead of being mirrored as
//! nested C unions; the offsets were measured with `offsetof` on macOS 26.7 (arm64) and are the same on
//! x86_64 (no pointer-sized fields before them).

use std::ffi::{c_int, c_void};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use super::proc::{self, ProcCache};
use crate::observe::{MAX_SOCKETS, SocketSource};
use crate::types::{Proto, SocketRow};

/// `sizeof(struct socket_fdinfo)`.
pub(super) const SOCKET_FDINFO_SIZE: usize = 792;
/// `PROC_PIDFDSOCKETINFO` (not in `libc`).
const PROC_PIDFDSOCKETINFO: c_int = 3;
/// `offsetof(struct socket_fdinfo, psi)`.
const PSI: usize = 24;
/// `socket_info.soi_protocol` / `soi_family` / `soi_kind` / `soi_proto`.
const SOI_PROTOCOL: usize = PSI + 156;
const SOI_FAMILY: usize = PSI + 160;
const SOI_KIND: usize = PSI + 232;
const SOI_PROTO: usize = PSI + 240;
/// `in_sockinfo` fields, relative to [`SOI_PROTO`] (`tcp_sockinfo` starts with an `in_sockinfo`).
const INSI_FPORT: usize = 0;
const INSI_LPORT: usize = 4;
const INSI_VFLAG: usize = 24;
const INSI_FADDR: usize = 32;
const INSI_LADDR: usize = 48;
/// `tcp_sockinfo.tcpsi_state`, relative to [`SOI_PROTO`].
const TCPSI_STATE: usize = 80;
/// `soi_kind` values.
const SOCKINFO_IN: i32 = 1;
const SOCKINFO_TCP: i32 = 2;
/// `insi_vflag` bits.
const INI_IPV4: u8 = 0x1;
const INI_IPV6: u8 = 0x2;
const AF_INET: i32 = 2;
const AF_INET6: i32 = 30;

/// One parsed socket: protocol, local, remote (`None` when unconnected) and TCP state.
pub(super) type ParsedSocket = (Proto, SocketAddr, Option<SocketAddr>, Option<&'static str>);

/// Parse one `struct socket_fdinfo`; `None` for non-IP sockets and protocols other than TCP/UDP.
pub(super) fn parse_socket_fdinfo(b: &[u8; SOCKET_FDINFO_SIZE]) -> Option<ParsedSocket> {
    let family = i32_at(b, SOI_FAMILY);
    let kind = i32_at(b, SOI_KIND);
    if !(family == AF_INET || family == AF_INET6) || !(kind == SOCKINFO_IN || kind == SOCKINFO_TCP)
    {
        return None;
    }
    let proto = match i32_at(b, SOI_PROTOCOL) {
        6 if kind == SOCKINFO_TCP => Proto::Tcp,
        17 => Proto::Udp,
        _ => return None,
    };
    let ini = SOI_PROTO;
    let vflag = b[ini + INSI_VFLAG];
    let addr = |at: usize| -> IpAddr {
        let a = &b[ini + at..ini + at + 16];
        if family == AF_INET || (vflag & INI_IPV6 == 0 && vflag & INI_IPV4 != 0) {
            IpAddr::V4(Ipv4Addr::new(a[12], a[13], a[14], a[15]))
        } else {
            let mut o = [0u8; 16];
            o.copy_from_slice(a);
            let v6 = Ipv6Addr::from(o);
            v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4)
        }
    };
    // Ports are `in_port_t` (network order) stored in an `int`: the first two bytes in memory.
    let port = |at: usize| u16::from_be_bytes([b[ini + at], b[ini + at + 1]]);
    let local = SocketAddr::new(addr(INSI_LADDR), port(INSI_LPORT));
    let (fip, fport) = (addr(INSI_FADDR), port(INSI_FPORT));
    let remote = (fport != 0 || !fip.is_unspecified()).then(|| SocketAddr::new(fip, fport));
    let state = match proto {
        Proto::Tcp => Some(tcp_state(i32_at(b, ini + TCPSI_STATE))),
        _ => None,
    };
    Some((proto, local, remote, state))
}

/// `TSI_S_*` → the lower-case state names every OS backend uses.
pub(super) fn tcp_state(s: i32) -> &'static str {
    match s {
        0 => "closed",
        1 => "listen",
        2 => "syn_sent",
        3 => "syn_received",
        4 => "established",
        5 => "close_wait",
        6 => "fin_wait_1",
        7 => "closing",
        8 => "last_ack",
        9 => "fin_wait_2",
        10 => "time_wait",
        _ => "unknown",
    }
}

fn i32_at(b: &[u8], at: usize) -> i32 {
    i32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// libproc socket table (`socket_table`).
#[derive(Default)]
pub(super) struct LibprocSockets {
    /// Processes whose descriptors the kernel refused in the last snapshot (other users, root).
    denied: usize,
}

impl SocketSource for LibprocSockets {
    fn name(&self) -> &'static str {
        "socket_table"
    }

    fn snapshot(&mut self) -> anyhow::Result<Vec<SocketRow>> {
        let mut rows = Vec::new();
        let mut cache = ProcCache::default();
        self.denied = 0;
        for pid in proc::list_pids() {
            let Some(fds) = list_fds(pid) else {
                self.denied += 1;
                continue;
            };
            for fd in fds
                .iter()
                .filter(|f| f.proc_fdtype == libc::PROX_FDTYPE_SOCKET as u32)
            {
                let Some((proto, local, remote, state)) = socket_info(pid, fd.proc_fd) else {
                    continue;
                };
                rows.push(SocketRow {
                    proto,
                    local,
                    remote,
                    state: state.map(str::to_owned),
                    proc_: Some(cache.get(pid as u32, None)),
                    bytes_in: None,
                    bytes_out: None,
                });
                if rows.len() >= MAX_SOCKETS {
                    return Ok(rows);
                }
            }
        }
        Ok(rows)
    }

    fn blind_spots(&self) -> Vec<String> {
        let others = if self.denied > 0 {
            format!(
                "sockets of {} processes owned by other users or root (macOS shows a user only their own processes' sockets; the capture helper sees all)",
                self.denied
            )
        } else {
            "sockets of processes owned by other users or root (macOS shows a user only their own processes' sockets; the capture helper sees all)".to_owned()
        };
        vec![
            others,
            "short-lived connections and UDP exchanges that open and close between two snapshots"
                .to_owned(),
            "per-socket byte counts (per-process bytes come from nettop)".to_owned(),
        ]
    }
}

/// The descriptors of `pid`; `None` when the kernel refuses (another user's process) or the pid is gone.
fn list_fds(pid: i32) -> Option<Vec<libc::proc_fdinfo>> {
    // SAFETY: a null buffer asks for the needed size.
    let need =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if need <= 0 {
        return None;
    }
    let cap = need as usize / size_of::<libc::proc_fdinfo>() + 16;
    let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(cap);
    let bytes = (cap * size_of::<libc::proc_fdinfo>()) as c_int;
    // SAFETY: `fds` has capacity for `bytes` bytes of `proc_fdinfo`; the kernel fills `got` bytes.
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            fds.as_mut_ptr().cast::<c_void>(),
            bytes,
        )
    };
    if got <= 0 {
        return None;
    }
    // SAFETY: the kernel wrote `got` bytes of whole `proc_fdinfo` records.
    unsafe { fds.set_len(got as usize / size_of::<libc::proc_fdinfo>()) };
    Some(fds)
}

fn socket_info(pid: i32, fd: i32) -> Option<ParsedSocket> {
    let mut buf = [0u8; SOCKET_FDINFO_SIZE];
    // SAFETY: `buf` is writable for `SOCKET_FDINFO_SIZE` bytes.
    let n = unsafe {
        libc::proc_pidfdinfo(
            pid,
            fd,
            PROC_PIDFDSOCKETINFO,
            buf.as_mut_ptr().cast::<c_void>(),
            SOCKET_FDINFO_SIZE as c_int,
        )
    };
    if n as usize != SOCKET_FDINFO_SIZE {
        return None;
    }
    parse_socket_fdinfo(&buf)
}
