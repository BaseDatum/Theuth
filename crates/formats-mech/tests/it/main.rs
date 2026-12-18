//! Integration tests of `formats-mech`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p formats-mech --test it -- <name>::`.

mod dae;
mod fbx;
mod imports;
mod mech;
mod usd;
mod vtk;
