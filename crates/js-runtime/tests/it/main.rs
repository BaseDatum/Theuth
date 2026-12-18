//! Integration tests of `js-runtime`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p js-runtime --test it -- <name>::`.

mod apps_golden;
mod documents_golden;
mod mermaid_golden;
