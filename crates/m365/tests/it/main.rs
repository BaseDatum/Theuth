//! Integration tests of `m365`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p m365 --test it -- <name>::`.
//! The other `tests/*.rs` files stay separate binaries: they need a process of their own.

mod client;
#[path = "../common/mod.rs"]
mod common;
mod files;
mod host;
mod mail;
mod people;
mod teams;
