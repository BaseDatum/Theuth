//! Integration tests of `formats-pointcloud`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p formats-pointcloud --test it -- <name>::`.

mod copc;
mod pointcloud;
mod text;
