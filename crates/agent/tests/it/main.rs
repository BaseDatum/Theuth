//! Integration tests of `agent`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p agent --test it -- <name>::`.

mod notebooks_binding;
mod notebooks_block;
mod terminal_mesh_sync;
