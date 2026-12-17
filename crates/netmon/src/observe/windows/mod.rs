//! Windows: `GetExtendedTcpTable`/`GetExtendedUdpTable`, ETW Kernel-Network bytes, interface counters (lane `win`).

use super::Observers;

/// Add this OS's socket, per-process byte and interface sources to `o`.
pub(super) fn add(o: &mut Observers) {
    let _ = o;
}
