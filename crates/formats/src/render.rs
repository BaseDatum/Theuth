//! SVG rasterisation and simple charts.

use std::path::Path;
use std::sync::{Arc, LazyLock};

use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{self, ImageHrefResolver, Options, Tree};

use crate::FmtError;

/// System fonts for `<text>`, loaded once.
static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut db = usvg::fontdb::Database::new();
    db.load_system_fonts();
    Arc::new(db)
});

/// Longest edge accepted for a raster output.
const MAX_EDGE: u32 = 16384;

/// Rasterise `svg` to a PNG at `out`, `width_px` wide (height keeps the aspect ratio). `<image href>` resolves only
/// `data:` URLs; no files or network are read.
pub fn svg_to_png(svg: &str, out: &Path, width_px: u32) -> Result<(), FmtError> {
    let opt = Options {
        image_href_resolver: ImageHrefResolver {
            resolve_data: ImageHrefResolver::default_data_resolver(),
            resolve_string: Box::new(|_, _| None),
        },
        fontdb: FONTS.clone(),
        ..Options::default()
    };
    let tree = Tree::from_str(svg, &opt).map_err(|e| FmtError::Parse(format!("svg: {e}")))?;
    let size = tree.size();
    let w = width_px.clamp(1, MAX_EDGE);
    let scale = w as f32 / size.width().max(1e-3);
    let h = ((size.height() * scale).ceil() as u32).clamp(1, MAX_EDGE);
    let mut pixmap = Pixmap::new(w, h).ok_or_else(|| FmtError::TooLarge(format!("{w}x{h} raster")))?;
    resvg::render(&tree, Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let png = pixmap.encode_png().map_err(|e| FmtError::Other(format!("png encode: {e}")))?;
    std::fs::write(out, png)?;
    Ok(())
}

/// A line, bar or scatter chart as SVG. Spec:
/// `{"kind":"line"|"bar"|"scatter","title","x_label","y_label","x":[...],"series":[{"name","values":[...]}]}`.
pub fn chart_svg(spec: &serde_json::Value) -> Result<String, FmtError> {
    crate::chart::chart_svg(spec)
}
