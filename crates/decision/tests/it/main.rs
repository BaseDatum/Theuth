//! Integration tests of `decision`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p decision --test it -- <name>::`.
//! The other `tests/*.rs` files stay separate binaries: they need a process of their own
//! (`model.rs` measures the process memory footprint).

mod embed_actor;
mod gliner;
