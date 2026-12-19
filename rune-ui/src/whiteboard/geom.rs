//! World/screen geometry, hit-testing, Bezier routing, and alignment snap helpers.
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

use super::model::Viewport;

pub fn screen_to_world(vp: Viewport, sx: f64, sy: f64) -> (f64, f64) {
    ((sx - vp.x) / vp.zoom, (sy - vp.y) / vp.zoom)
}

pub fn world_to_screen(vp: Viewport, wx: f64, wy: f64) -> (f64, f64) {
    (wx * vp.zoom + vp.x, wy * vp.zoom + vp.y)
}
