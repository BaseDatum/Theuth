//! Integration tests of `formats-pcf`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p formats-pcf --test it -- <name>::`.

mod pcf;
mod samples;
