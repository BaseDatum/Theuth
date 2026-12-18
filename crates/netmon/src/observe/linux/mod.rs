//! Linux: `/proc/net` + sock_diag socket table, per-process bytes, interface counters (lane `observe`).
//!
//! All unprivileged (Part B §3.6 tier 0):
//! - [`ProcNetSockets`]: every socket of this network namespace from `/proc/net/{tcp,tcp6,udp,udp6}`, joined to its
//!   process through the `socket:[inode]` links in `/proc/<pid>/fd` (readable for the user's own processes only),
//!   with per-socket TCP byte counters from sock_diag `INET_DIAG_INFO` when netlink answers.
//! - [`SockDiagBytes`]: per-process bytes as the sum of `tcpi_bytes_received` / `tcpi_bytes_acked` deltas of the
//!   process's open TCP sockets, sampled each poll.
//! - [`ProcNetDev`]: `/proc/net/dev` counters.

use std::collections::HashMap;
use std::path::Path;

use super::Observers;
use crate::observe::{IfaceSource, MAX_SOCKETS, ProcBytesSource, SocketSource};
use crate::types::{IfaceCounters, ProcBytes, Proto, SocketRow};

mod bytes;
mod diag;
mod procnet;

#[cfg(test)]
mod tests;

/// Add this OS's socket, per-process byte and interface sources to `o`.
pub(super) fn add(o: &mut Observers) {
    o.sockets.push(Box::new(ProcNetSockets::default()));
    o.proc_bytes.push(Box::new(SockDiagBytes::default()));
    o.ifaces.push(Box::new(ProcNetDev));
}

const PROC: &str = "/proc";

/// Unix time in milliseconds.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// TCP byte counters of every TCP socket (v4 + v6) by inode: `(bytes_received, bytes_acked)`.
fn tcp_counters() -> std::io::Result<HashMap<u64, (u64, u64)>> {
    let mut socks = diag::dump(libc::AF_INET as u8, libc::IPPROTO_TCP as u8)?;
    // IPv6 may be disabled; IPv4 alone is still an answer.
    if let Ok(v6) = diag::dump(libc::AF_INET6 as u8, libc::IPPROTO_TCP as u8) {
        socks.extend(v6);
    }
    Ok(socks
        .into_iter()
        .filter(|s| s.inode != 0)
        .filter_map(|s| Some((s.inode, (s.bytes_received?, s.bytes_acked?))))
        .collect())
}

/// A `/proc/net` row with its `(bytes_received, bytes_acked)` (TCP only).
type DiagRow = (procnet::RawSock, Option<(u64, u64)>);

/// A sock_diag dump as `/proc/net` rows plus `(bytes_received, bytes_acked)` per inode (TCP only).
fn diag_table(family: i32, proto: Proto) -> std::io::Result<Vec<DiagRow>> {
    let p = if proto == Proto::Tcp {
        libc::IPPROTO_TCP
    } else {
        libc::IPPROTO_UDP
    };
    Ok(diag::dump(family as u8, p as u8)?
        .into_iter()
        .map(|s| {
            let remote =
                (s.remote.port() != 0 || !s.remote.ip().is_unspecified()).then_some(s.remote);
            let raw = procnet::RawSock {
                local: s.local,
                remote,
                state: (proto == Proto::Tcp).then(|| procnet::tcp_state(s.state)),
                inode: s.inode,
            };
            (raw, s.bytes_received.zip(s.bytes_acked))
        })
        .collect())
}

/// Socket table (`sock_diag`, falling back per table to `/proc/net` text as `proc_net`), joined to processes.
#[derive(Default)]
pub(super) struct ProcNetSockets {
    /// Sockets without a visible owner in the last snapshot.
    unowned: usize,
    /// Whether every table of the last snapshot came from sock_diag.
    diag: bool,
}

impl ProcNetSockets {
    /// The snapshot over a `/proc`-shaped tree; `use_diag` asks netlink first (tests read fixture files only).
    fn snapshot_at(&mut self, root: &Path, use_diag: bool) -> Vec<SocketRow> {
        let owners = procnet::inode_owners(root);
        let mut rows = Vec::new();
        self.unowned = 0;
        self.diag = use_diag;
        let tables = [
            ("tcp", libc::AF_INET, Proto::Tcp),
            ("tcp6", libc::AF_INET6, Proto::Tcp),
            ("udp", libc::AF_INET, Proto::Udp),
            ("udp6", libc::AF_INET6, Proto::Udp),
        ];
        for (file, family, proto) in tables {
            let socks = match use_diag.then(|| diag_table(family, proto)) {
                Some(Ok(s)) => s,
                other => {
                    if let Some(Err(e)) = other {
                        tracing::debug!(
                            "netmon: sock_diag {file} unavailable, reading /proc/net: {e}"
                        );
                    }
                    self.diag = false;
                    let Ok(text) = std::fs::read_to_string(root.join("net").join(file)) else {
                        continue;
                    };
                    procnet::parse_proc_net(&text, proto)
                        .into_iter()
                        .map(|s| (s, None))
                        .collect()
                }
            };
            for (s, counters) in socks {
                let proc_ = (s.inode != 0)
                    .then(|| owners.get(&s.inode).cloned())
                    .flatten();
                if proc_.is_none() {
                    self.unowned += 1;
                }
                rows.push(SocketRow {
                    proto,
                    local: s.local,
                    remote: s.remote,
                    state: s.state.map(str::to_owned),
                    proc_,
                    bytes_in: counters.map(|c| c.0),
                    bytes_out: counters.map(|c| c.1),
                });
                if rows.len() >= MAX_SOCKETS {
                    return rows;
                }
            }
        }
        rows
    }
}

impl SocketSource for ProcNetSockets {
    fn name(&self) -> &'static str {
        if self.diag { "sock_diag" } else { "proc_net" }
    }

    fn snapshot(&mut self) -> anyhow::Result<Vec<SocketRow>> {
        Ok(self.snapshot_at(Path::new(PROC), true))
    }

    fn blind_spots(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.unowned > 0 {
            v.push(format!(
                "the process of {} sockets owned by other users or root (listed without a process: /proc/<pid>/fd is readable only for the user's own processes)",
                self.unowned
            ));
        }
        v.push(
            "short-lived connections and UDP exchanges that open and close between two snapshots"
                .to_owned(),
        );
        v.push("sockets of other network namespaces (containers)".to_owned());
        if !self.diag {
            v.push("per-socket TCP byte counts (sock_diag did not answer)".to_owned());
        }
        v
    }
}

/// Per-process TCP bytes from sock_diag `INET_DIAG_INFO` (`sock_diag`).
#[derive(Default)]
pub(super) struct SockDiagBytes {
    accum: bytes::ByteAccum,
}

impl ProcBytesSource for SockDiagBytes {
    fn name(&self) -> &'static str {
        "sock_diag"
    }

    fn poll(&mut self) -> anyhow::Result<Vec<ProcBytes>> {
        let counters = tcp_counters()?;
        let owners = procnet::inode_owners(Path::new(PROC));
        Ok(self
            .accum
            .update(&counters, |inode| owners.get(&inode).cloned(), now_ms()))
    }

    fn blind_spots(&self) -> Vec<String> {
        vec![
            "UDP bytes (sock_diag has no UDP byte counters; per-process bytes count TCP only)"
                .to_owned(),
            "bytes of TCP connections that opened and closed between two polls".to_owned(),
            "bytes of other users' processes (their sockets have no visible process)".to_owned(),
        ]
    }
}

/// `/proc/net/dev` interface counters.
pub(super) struct ProcNetDev;

impl IfaceSource for ProcNetDev {
    fn poll(&mut self) -> anyhow::Result<Vec<IfaceCounters>> {
        let text = std::fs::read_to_string(Path::new(PROC).join("net/dev"))?;
        Ok(procnet::parse_proc_net_dev(&text, now_ms()))
    }
}
