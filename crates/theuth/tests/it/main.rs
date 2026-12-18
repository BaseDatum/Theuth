//! Integration tests of `theuth`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p theuth --test it -- <name>::`.

mod wire_exposure;
mod wire_schema_snapshot;
