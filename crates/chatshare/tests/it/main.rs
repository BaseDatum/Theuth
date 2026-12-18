//! Integration tests of `chatshare`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p chatshare --test it -- <name>::`.
//! The other `tests/*.rs` files stay separate binaries: they need a process of their own.

mod allowlist_fuzz;
#[path = "../common/mod.rs"]
mod common;
mod journey;
mod limits;
