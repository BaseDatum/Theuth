//! Web archive storage, RPC methods, and agent tools (design doc 252 Phase 1).

pub mod rpc;
pub mod store;
pub mod tools;

/// Replicated SQLite table names attached via `replica::attach` (252 §6.4).
pub const REPLICATED_TABLES: &[&str] = &[
    "web_archives",
    "web_archive_tags",
    "web_archive_snapshots",
];

/// Bundled `web-archive` skill written to `<data_dir>/skills/web-archive.md` on startup (252 §7.6).
#[must_use]
pub fn skill() -> String {
    include_str!("../../web-archive.md").to_owned()
}
