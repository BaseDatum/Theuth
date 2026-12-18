//! Integration tests of `formats-tools`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p formats-tools --test it -- <name>::`.

mod grep_documents;
mod live;
mod office_conformance;
mod office_tool;
