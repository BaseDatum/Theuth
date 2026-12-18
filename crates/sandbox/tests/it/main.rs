//! Integration tests of `sandbox`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p sandbox --test it -- <name>::`.

mod docker;
mod ssh;
mod vm;
