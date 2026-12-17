//! Network monitoring as native theuth tools (design 251): the `net_*` tools, the [`NetmonActor`] that polls
//! the OS observers once a second, enrichment (geo/ASN, threat lists, services), DNS findings, live capture
//! through the `theuth-netcapd` helper, and watch rules for the `net_watch.py` sensor.
//!
//! Everything compiles on every target. On iOS (no observer, no capture) every tool answers the structured
//! "not available on iOS" result ([`tools::ios_unavailable`]); the iOS story is asking another engine.
//!
//! The tool module is `crate::tools`; the tool framework crate is reached as `::tools` everywhere in this crate.

pub mod actor;
pub mod capture;
pub mod cards;
pub mod dns;
pub mod enrich;
pub mod observe;
pub mod plugin;
pub mod store;
pub mod tools;
pub mod types;
pub mod watch;

pub use actor::NetmonActor;
pub use plugin::NetmonPlugin;

/// `<data_dir>/netmon/`: everything netmon keeps on disk (251 C7).
pub fn netmon_dir(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("netmon")
}
