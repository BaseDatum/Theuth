//! Integration tests of `meeting`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p meeting --test it -- <name>::`.
//! The other `tests/*.rs` files stay separate binaries: they need a process of their own.

mod measure_158;
mod webgpu_concurrency;
