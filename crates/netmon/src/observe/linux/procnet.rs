//! `/proc/net/{tcp,tcp6,udp,udp6,dev}` parsing and the `/proc/<pid>/fd` inode → process join.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;

use crate::types::{IfaceCounters, ProcRef, Proto};

/// One line of `/proc/net/{tcp,udp}{,6}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RawSock {
    pub local: SocketAddr,
    /// `None` when the remote is `0.0.0.0:0` / `[::]:0` (listening, unconnected UDP).
    pub remote: Option<SocketAddr>,
    /// TCP state name; `None` for UDP.
    pub state: Option<&'static str>,
    /// Socket inode (`0` for sockets without one, e.g. `time_wait`).
    pub inode: u64,
}

/// Parse a `/proc/net/{tcp,udp}{,6}` table (header line skipped, bad lines ignored).
pub(super) fn parse_proc_net(text: &str, proto: Proto) -> Vec<RawSock> {
    text.lines()
        .skip(1)
        .filter_map(|l| parse_line(l, proto))
        .collect()
}

fn parse_line(line: &str, proto: Proto) -> Option<RawSock> {
    let f: Vec<&str> = line.split_whitespace().collect();
    // sl local rem st tx:rx tr:when retrnsmt uid timeout inode …
    if f.len() < 10 || !f[0].ends_with(':') {
        return None;
    }
    let local = parse_addr(f[1])?;
    let remote = parse_addr(f[2])?;
    let st = u8::from_str_radix(f[3], 16).ok()?;
    let remote = (remote.port() != 0 || !remote.ip().is_unspecified()).then_some(remote);
    Some(RawSock {
        local,
        remote,
        state: matches!(proto, Proto::Tcp).then(|| tcp_state(st)),
        inode: f[9].parse().ok()?,
    })
}

/// `0100007F:0035` (IPv4) or 32 hex digits `:port` (IPv6): each 32-bit word in host byte order.
pub(super) fn parse_addr(s: &str) -> Option<SocketAddr> {
    let (a, p) = s.split_once(':')?;
    let port = u16::from_str_radix(p, 16).ok()?;
    let word = |i: usize| {
        u32::from_str_radix(a.get(i * 8..i * 8 + 8)?, 16)
            .ok()
            .map(u32::to_ne_bytes)
    };
    let ip = match a.len() {
        8 => IpAddr::V4(Ipv4Addr::from(word(0)?)),
        32 => {
            let mut o = [0u8; 16];
            for i in 0..4 {
                o[i * 4..i * 4 + 4].copy_from_slice(&word(i)?);
            }
            let v6 = Ipv6Addr::from(o);
            v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4)
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

/// Kernel `TCP_*` state numbers → the lower-case names every OS backend uses.
pub(super) fn tcp_state(st: u8) -> &'static str {
    match st {
        0x01 => "established",
        0x02 => "syn_sent",
        0x03 => "syn_received",
        0x04 => "fin_wait_1",
        0x05 => "fin_wait_2",
        0x06 => "time_wait",
        0x07 => "closed",
        0x08 => "close_wait",
        0x09 => "last_ack",
        0x0A => "listen",
        0x0B => "closing",
        0x0C => "syn_received",
        _ => "unknown",
    }
}

/// `socket:[inode]` links of every readable `<root>/<pid>/fd/*` → the owning process (first pid wins).
pub(super) fn inode_owners(root: &Path) -> HashMap<u64, ProcRef> {
    let mut map = HashMap::new();
    let Ok(dir) = std::fs::read_dir(root) else {
        return map;
    };
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(fds) = std::fs::read_dir(e.path().join("fd")) else {
            continue;
        };
        let mut proc_: Option<ProcRef> = None;
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let Some(inode) = socket_inode(&target.to_string_lossy()) else {
                continue;
            };
            let p = proc_.get_or_insert_with(|| proc_ref(&e.path(), pid));
            map.entry(inode).or_insert_with(|| p.clone());
        }
    }
    map
}

/// `socket:[123]` → 123.
pub(super) fn socket_inode(link: &str) -> Option<u64> {
    link.strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

/// The process at `<root>/<pid>`: name from `comm`, path from the `exe` link.
fn proc_ref(dir: &Path, pid: u32) -> ProcRef {
    let path = std::fs::read_link(dir.join("exe"))
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let name = std::fs::read_to_string(dir.join("comm"))
        .ok()
        .map(|s| s.trim_end().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            path.as_deref()
                .and_then(|p| p.rsplit('/').next())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| format!("pid {pid}"));
    ProcRef {
        pid,
        name,
        path,
        user: None,
    }
}

/// `/proc/net/dev` → counters (`rx bytes`, `rx packets` are columns 0–1, `tx bytes`, `tx packets` 8–9).
pub(super) fn parse_proc_net_dev(text: &str, ts: i64) -> Vec<IfaceCounters> {
    text.lines()
        .filter_map(|l| {
            let (name, rest) = l.split_once(':')?;
            let n: Vec<u64> = rest
                .split_whitespace()
                .filter_map(|x| x.parse().ok())
                .collect();
            if n.len() < 10 {
                return None;
            }
            Some(IfaceCounters {
                ts,
                name: name.trim().to_owned(),
                bytes_in: n[0],
                packets_in: n[1],
                bytes_out: n[8],
                packets_out: n[9],
            })
        })
        .collect()
}
