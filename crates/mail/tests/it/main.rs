//! Integration tests of `mail`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p mail --test it -- <name>::`.

mod common;
mod imap_fake;
mod imap_live;
mod jmap;
mod jmap_live;
