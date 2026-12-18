//! Integration tests of `share-edge`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p share-edge --test it -- <name>::`.

mod admin;
mod certs;
mod common;
mod mesh;
mod visitor;
