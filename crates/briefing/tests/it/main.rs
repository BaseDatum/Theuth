//! Integration tests of `briefing`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p briefing --test it -- <name>::`.

mod acceptance;
mod e2e_scripted;
mod store;
