//! Integration tests of `tui`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p tui --test it -- <name>::`.

mod dependency_limit;
mod no_emoji;
