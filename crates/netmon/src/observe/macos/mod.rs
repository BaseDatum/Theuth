//! macOS: libproc socket table, `nettop` per-process bytes, interface counters (lane `observe`).

use super::Observers;

/// Add this OS's socket, per-process byte and interface sources to `o`.
pub(super) fn add(o: &mut Observers) {
    let _ = o;
}
