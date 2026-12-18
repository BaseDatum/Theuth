//! Integration tests of `document`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p document --test it -- <name>::`.
//! The other `tests/*.rs` files stay separate binaries: they need a process of their own.

mod cite_check_links;
mod ingest_audio;
mod replicate;
