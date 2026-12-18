//! Integration tests of `formats-firmware`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p formats-firmware --test it -- <name>::`.

mod devicetree;
mod firmware;
mod waveforms;
