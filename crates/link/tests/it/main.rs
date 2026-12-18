//! Integration tests of `link`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p link --test it -- <name>::`.

mod link2;
mod link3;
