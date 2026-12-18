//! Integration tests of `formats-office`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p formats-office --test it -- <name>::`.

mod docx;
mod pptx;
mod xlsx;
