//! Integration tests of `rpc-core`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p rpc-core --test it -- <name>::`.

mod catalog;
mod dependency_limit;
mod discovery;
