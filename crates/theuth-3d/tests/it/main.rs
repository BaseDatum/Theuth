//! Integration tests of `theuth-3d`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p theuth-3d --test it -- <name>::`.

mod boolean_corpus;
mod conformance;
mod forma_v046;
mod fuzz_scene3d;
mod p0_p1;
mod step_io;
