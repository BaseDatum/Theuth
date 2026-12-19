//! Level-of-detail (LOD) thresholds for Whiteboard cards (`Full`, `Compact`, `Schematic`).
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LodLevel {
    Full,
    Compact,
    Schematic,
}

pub fn lod_for_zoom(zoom: f64) -> LodLevel {
    if zoom >= 0.55 {
        LodLevel::Full
    } else if zoom >= 0.25 {
        LodLevel::Compact
    } else {
        LodLevel::Schematic
    }
}
