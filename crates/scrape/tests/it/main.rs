//! Integration tests of `scrape`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p scrape --test it -- <name>::`.
//! The other `tests/*.rs` files stay separate binaries: they need a process of their own.

mod engine;
mod live;
