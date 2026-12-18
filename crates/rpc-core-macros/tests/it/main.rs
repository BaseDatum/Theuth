//! Integration tests of `rpc-core-macros`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p rpc-core-macros --test it -- <name>::`.

mod dependency_limit;
mod descriptors;
