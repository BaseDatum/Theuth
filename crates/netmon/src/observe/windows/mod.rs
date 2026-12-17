//! Windows observation without capture (lane `win`), all unelevated:
//!
//! - sockets: `GetExtendedTcpTable` / `GetExtendedUdpTable` with owning pids ([`sockets`], source `iphlpapi`),
//!   processes named from a Toolhelp snapshot, path and user where this user may open the process ([`proc`]);
//! - interfaces: `GetIfTable2` counters ([`ifaces`]).
//!
//! Per-process bytes have no unprivileged source on Windows (measured on build 26200: `GetPerTcpConnectionEStats`
//! returns collection-disabled rows and enabling collection, `SetPerTcpConnectionEStats`, fails with access denied
//! unelevated). They come in phase 2 from the helper's `etw_net` stream (`Microsoft-Windows-Kernel-Network`, 251
//! C4 `kind 3` Records): that source is a `ProcBytesSource` pushed here next to the socket source, attributing by
//! the record's pid, so nothing in this module changes shape.

use super::Observers;

mod ifaces;
pub(crate) mod proc;
mod sockets;

/// Add this OS's socket, per-process byte and interface sources to `o`.
pub(super) fn add(o: &mut Observers) {
    o.sockets.push(Box::new(sockets::IpHelperSockets::new()));
    o.ifaces.push(Box::new(ifaces::IfTable));
}

/// Now, unix ms.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests;
