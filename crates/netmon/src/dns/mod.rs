//! DNS sources per OS (`DnsSource` impls), the "fishy" heuristics ([`heuristics`], Part B §2.5) and the
//! registrable-domain helper. Lane `dns` owns this module except `windows*.rs` (lane `win`).

use crate::observe::Observers;

pub mod heuristics;
#[cfg(target_os = "windows")]
mod windows;

/// Add this OS's DNS sources to `o` (called by [`crate::observe::platform`]).
pub(crate) fn add_sources(o: &mut Observers) {
    #[cfg(target_os = "windows")]
    windows::add(o);
    let _ = o;
}
