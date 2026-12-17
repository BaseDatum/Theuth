//! CPU rasteriser behind `mesh::render_png` / `mesh::render_points_png`.

use std::path::Path;

use crate::FmtError;
use crate::mesh::Mesh;

pub(crate) fn render_meshes(_m: &[Mesh], _out: &Path, _view: &str, _w: u32) -> Result<(), FmtError> {
    Err(FmtError::Unsupported("mesh rendering lands in the next formats commit".into()))
}

pub(crate) fn render_points(_p: &[[f32; 3]], _c: Option<&[[u8; 3]]>, _out: &Path, _view: &str, _w: u32) -> Result<(), FmtError> {
    Err(FmtError::Unsupported("point rendering lands in the next formats commit".into()))
}
