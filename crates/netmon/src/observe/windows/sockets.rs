//! The Windows connection table (`iphlpapi`): `GetExtendedTcpTable` / `GetExtendedUdpTable` with owning pids, for
//! IPv4 and IPv6. Every process's sockets are listed to every user (no elevation); per-socket byte counts are not
//! (see [`IpHelperSockets::blind_spots`]).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
    MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};

use super::proc::{ProcTable, is_elevated};
use crate::observe::{MAX_SOCKETS, SocketSource};
use crate::types::{Proto, SocketRow};

/// Source name.
pub(super) const NAME: &str = "iphlpapi";

/// `MIB_TCP_STATE` (1–12) → the state name used in [`SocketRow::state`].
pub(super) fn tcp_state(state: u32) -> &'static str {
    match state {
        1 => "closed",
        2 => "listen",
        3 => "syn_sent",
        4 => "syn_received",
        5 => "established",
        6 => "fin_wait_1",
        7 => "fin_wait_2",
        8 => "close_wait",
        9 => "closing",
        10 => "last_ack",
        11 => "time_wait",
        12 => "delete_tcb",
        _ => "unknown",
    }
}

/// An IPv4 table address/port pair (address bytes in network order as stored; port in the low 16 bits, network order).
pub(super) fn v4(addr: u32, port: u32) -> SocketAddr {
    SocketAddr::new(
        IpAddr::V4(Ipv4Addr::from(addr.to_ne_bytes())),
        port_of(port),
    )
}

/// An IPv6 table address/scope/port triple.
pub(super) fn v6(addr: [u8; 16], scope: u32, port: u32) -> SocketAddr {
    SocketAddr::V6(SocketAddrV6::new(
        Ipv6Addr::from(addr),
        port_of(port),
        0,
        scope,
    ))
}

fn port_of(port: u32) -> u16 {
    u16::from_be((port & 0xffff) as u16)
}

/// The remote end, or `None` for the wildcard of listening and unconnected sockets.
pub(super) fn remote(sa: SocketAddr) -> Option<SocketAddr> {
    (!(sa.ip().is_unspecified() && sa.port() == 0)).then_some(sa)
}

pub(super) fn tcp4_row(r: &MIB_TCPROW_OWNER_PID) -> (SocketRow, u32) {
    let row = SocketRow {
        proto: Proto::Tcp,
        local: v4(r.dwLocalAddr, r.dwLocalPort),
        remote: remote(v4(r.dwRemoteAddr, r.dwRemotePort)),
        state: Some(tcp_state(r.dwState).to_owned()),
        proc_: None,
        bytes_in: None,
        bytes_out: None,
    };
    (row, r.dwOwningPid)
}

pub(super) fn tcp6_row(r: &MIB_TCP6ROW_OWNER_PID) -> (SocketRow, u32) {
    let row = SocketRow {
        proto: Proto::Tcp,
        local: v6(r.ucLocalAddr, r.dwLocalScopeId, r.dwLocalPort),
        remote: remote(v6(r.ucRemoteAddr, r.dwRemoteScopeId, r.dwRemotePort)),
        state: Some(tcp_state(r.dwState).to_owned()),
        proc_: None,
        bytes_in: None,
        bytes_out: None,
    };
    (row, r.dwOwningPid)
}

pub(super) fn udp4_row(r: &MIB_UDPROW_OWNER_PID) -> (SocketRow, u32) {
    let row = SocketRow {
        proto: Proto::Udp,
        local: v4(r.dwLocalAddr, r.dwLocalPort),
        remote: None,
        state: None,
        proc_: None,
        bytes_in: None,
        bytes_out: None,
    };
    (row, r.dwOwningPid)
}

pub(super) fn udp6_row(r: &MIB_UDP6ROW_OWNER_PID) -> (SocketRow, u32) {
    let row = SocketRow {
        proto: Proto::Udp,
        local: v6(r.ucLocalAddr, r.dwLocalScopeId, r.dwLocalPort),
        remote: None,
        state: None,
        proc_: None,
        bytes_in: None,
        bytes_out: None,
    };
    (row, r.dwOwningPid)
}

/// Which table to fetch.
#[derive(Clone, Copy)]
enum Table {
    Tcp(u32),
    Udp(u32),
}

/// Fetch one `MIB_*TABLE_OWNER_PID` and return its rows (`R` must be the row type of that table).
fn fetch<R: Copy>(table: Table) -> anyhow::Result<Vec<R>> {
    // u64 storage keeps the rows aligned.
    let mut buf: Vec<u64> = Vec::new();
    let mut size = 0u32;
    for _ in 0..8 {
        let ptr = if buf.is_empty() {
            std::ptr::null_mut()
        } else {
            buf.as_mut_ptr().cast()
        };
        // SAFETY: `ptr` is null with size 0, or `buf` with at least `size` bytes.
        let rc = unsafe {
            match table {
                Table::Tcp(af) => {
                    GetExtendedTcpTable(ptr, &mut size, 0, af, TCP_TABLE_OWNER_PID_ALL, 0)
                }
                Table::Udp(af) => {
                    GetExtendedUdpTable(ptr, &mut size, 0, af, UDP_TABLE_OWNER_PID, 0)
                }
            }
        };
        if rc == ERROR_INSUFFICIENT_BUFFER {
            // The table can grow between calls: leave room.
            buf = vec![0u64; (size as usize + 4096).div_ceil(8)];
            size = (buf.len() * 8) as u32;
            continue;
        }
        if rc != NO_ERROR {
            anyhow::bail!(
                "iphlpapi table query failed: {}",
                std::io::Error::from_raw_os_error(rc as i32)
            );
        }
        if buf.is_empty() {
            return Ok(Vec::new());
        }
        // Layout: `dwNumEntries: u32`, then the rows at the row type's alignment.
        let n = buf[0] as u32 as usize;
        let offset = std::mem::align_of::<R>().max(4);
        let avail = (buf.len() * 8).saturating_sub(offset) / std::mem::size_of::<R>();
        let n = n.min(avail);
        // SAFETY: the API wrote `n` rows of `R` starting at `offset`; `n` is clamped to the buffer.
        let rows = unsafe {
            std::slice::from_raw_parts(buf.as_ptr().cast::<u8>().add(offset).cast::<R>(), n)
        };
        return Ok(rows.to_vec());
    }
    anyhow::bail!("iphlpapi table kept growing")
}

/// The `iphlpapi` socket source.
pub(super) struct IpHelperSockets {
    procs: ProcTable,
    elevated: bool,
}

impl IpHelperSockets {
    pub(super) fn new() -> Self {
        Self {
            procs: ProcTable::new(),
            elevated: is_elevated(),
        }
    }
}

impl SocketSource for IpHelperSockets {
    fn name(&self) -> &'static str {
        NAME
    }

    fn snapshot(&mut self) -> anyhow::Result<Vec<SocketRow>> {
        let mut rows: Vec<(SocketRow, u32)> = Vec::new();
        rows.extend(
            fetch::<MIB_TCPROW_OWNER_PID>(Table::Tcp(u32::from(AF_INET)))?
                .iter()
                .map(tcp4_row),
        );
        rows.extend(
            fetch::<MIB_TCP6ROW_OWNER_PID>(Table::Tcp(u32::from(AF_INET6)))?
                .iter()
                .map(tcp6_row),
        );
        rows.extend(
            fetch::<MIB_UDPROW_OWNER_PID>(Table::Udp(u32::from(AF_INET)))?
                .iter()
                .map(udp4_row),
        );
        rows.extend(
            fetch::<MIB_UDP6ROW_OWNER_PID>(Table::Udp(u32::from(AF_INET6)))?
                .iter()
                .map(udp6_row),
        );
        rows.truncate(MAX_SOCKETS);
        self.procs.refresh();
        Ok(rows
            .into_iter()
            .map(|(mut row, pid)| {
                row.proc_ = self.procs.get(pid);
                row
            })
            .collect())
    }

    fn blind_spots(&self) -> Vec<String> {
        let mut v = vec![
            "bytes per socket and per process: Windows has no unprivileged source (per-connection statistics must \
             be switched on by an administrator); they come with the capture helper (ETW Kernel-Network)"
                .to_owned(),
            "UDP peers (Windows lists UDP sockets by local address only) and sockets that open and close between \
             two polls"
                .to_owned(),
        ];
        if !self.elevated {
            v.push(
                "executable path and user of other users' and protected processes (listed by name only, theuth is \
                 not elevated)"
                    .to_owned(),
            );
        }
        v
    }
}
