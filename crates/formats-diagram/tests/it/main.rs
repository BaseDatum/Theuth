//! Integration tests of `formats-diagram`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p formats-diagram --test it -- <name>::`.

mod common;
mod d2;
mod dot;
mod mermaid;
mod plantuml;
