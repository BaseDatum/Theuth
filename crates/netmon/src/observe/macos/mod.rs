//! macOS: libproc socket table, `nettop` per-process bytes, interface counters (lane `observe`).
//!
//! Everything here runs as the user (Part B §3.6 tier 0):
//! - [`sockets::LibprocSockets`]: `proc_listallpids` + `proc_pidinfo(PROC_PIDLISTFDS)` +
//!   `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)`. The kernel answers only for the user's own processes, so other
//!   users' and root daemons' sockets are invisible (a blind spot, not an error).
//! - [`nettop::NettopSource`]: back-to-back one-shot `nettop -P -L 1 -x -J bytes_in,bytes_out` samples (one every
//!   ~5 s; a continuous nettop costs most of a core), cumulative bytes for every process including root daemons.
//! - [`ifaces::IfList2`]: `sysctl(NET_RT_IFLIST2)` 64-bit interface counters.

use super::Observers;

mod ifaces;
mod nettop;
mod proc;
mod sockets;

#[cfg(test)]
mod tests;

/// Add this OS's socket, per-process byte and interface sources to `o`. Nothing starts until polled: the
/// `nettop` child is spawned on the first [`super::ProcBytesSource::poll`].
pub(super) fn add(o: &mut Observers) {
    o.sockets.push(Box::new(sockets::LibprocSockets::default()));
    o.proc_bytes.push(Box::new(nettop::NettopSource::default()));
    o.ifaces.push(Box::new(ifaces::IfList2));
}

/// Unix time in milliseconds.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}
