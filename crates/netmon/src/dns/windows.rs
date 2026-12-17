//! Windows DNS source: the `Microsoft-Windows-DNS-Client` ETW provider (event 3008), through the helper when
//! not elevated (lane `win`).

use crate::observe::Observers;

/// Add the Windows DNS sources to `o`.
pub(super) fn add(o: &mut Observers) {
    let _ = o;
}
