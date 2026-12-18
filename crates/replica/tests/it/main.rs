//! Integration tests of `replica`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p replica --test it -- <name>::`.

mod spike_session_ext;
mod sync_loopback;
