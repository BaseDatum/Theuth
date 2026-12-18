//! Integration tests of `codeindex`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p codeindex --test it -- <name>::`.

mod codemap;
mod common;
mod index;
mod locate;
