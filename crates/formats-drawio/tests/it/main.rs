//! Integration tests of `formats-drawio`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p formats-drawio --test it -- <name>::`.

mod drawio;
mod vsd;
mod vsdx;
