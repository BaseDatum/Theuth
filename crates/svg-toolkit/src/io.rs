//! Shared filesystem, font database, and headless `resvg` rendering utilities.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use anyhow::{Context as _, anyhow};
use resvg::tiny_skia::{Color, Pixmap, Transform};
use resvg::usvg::{self, ImageHrefResolver, Options, Tree};
use sha2::{Digest, Sha256};
use tools::ToolCx;

/// Maximum input SVG file size accepted by toolkit tools (4 MiB).
pub const MAX_SVG_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum input raster image size accepted by toolkit tools (32 MiB).
pub const MAX_RASTER_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum preview PNG long edge (pixels) for VLM attachments.
pub const MAX_PREVIEW_EDGE: u32 = 1568;
/// Maximum sanitized file stem length.
pub const MAX_STEM_LEN: usize = 60;

/// System font database loaded once for `<text>` outlining and rendering.
pub static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut db = usvg::fontdb::Database::new();
    db.load_system_fonts();
    Arc::new(db)
});

/// Default `usvg::Options` with system fonts loaded and remote/local file hrefs blocked.
pub fn safe_usvg_options() -> Options<'static> {
    Options {
        image_href_resolver: ImageHrefResolver {
            resolve_data: ImageHrefResolver::default_data_resolver(),
            resolve_string: Box::new(|_, _| None),
        },
        fontdb: FONTS.clone(),
        ..Options::default()
    }
}

/// Parse SVG bytes into a `usvg::Tree` with remote hrefs blocked and system fonts loaded.
pub fn parse_svg_tree(svg: &[u8]) -> anyhow::Result<Tree> {
    let opt = safe_usvg_options();
    Tree::from_data(svg, &opt).context("parse svg")
}

/// Render a parsed `usvg::Tree` into a `Pixmap` of exact `(width, height)`, preserving aspect
/// ratio and centering inside the target box.
pub fn render_tree_fit(
    tree: &Tree,
    width: u32,
    height: u32,
    bg: Option<[u8; 4]>,
) -> anyhow::Result<Pixmap> {
    let mut pixmap = Pixmap::new(width.max(1), height.max(1))
        .ok_or_else(|| anyhow!("unrenderable pixmap size {width}x{height}"))?;
    if let Some([r, g, b, a]) = bg {
        pixmap.fill(Color::from_rgba8(r, g, b, a));
    }
    let size = tree.size();
    if size.width() <= 0.0 || size.height() <= 0.0 {
        return Ok(pixmap);
    }
    let sx = width as f32 / size.width();
    let sy = height as f32 / size.height();
    let scale = sx.min(sy);
    let tx = (width as f32 - size.width() * scale) * 0.5;
    let ty = (height as f32 - size.height() * scale) * 0.5;
    let transform = Transform::from_scale(scale, scale).post_translate(tx, ty);
    resvg::render(tree, transform, &mut pixmap.as_mut());
    Ok(pixmap)
}

/// Rasterize SVG bytes to a preview PNG, scaling up small SVGs (e.g. 24x24 icons) to a crisp
/// preview size while capping the long edge at `max_edge`.
pub fn rasterize_preview_png(svg: &[u8], max_edge: u32) -> anyhow::Result<(Vec<u8>, u32, u32)> {
    let tree = parse_svg_tree(svg)?;
    let size = tree.size();
    let long = size.width().max(size.height()).max(1.0);
    let target_long = if long < 256.0 {
        256.0_f32.min(max_edge as f32)
    } else {
        (long * 2.0).min(max_edge as f32)
    };
    let scale = target_long / long;
    let w = (size.width() * scale).round().max(1.0) as u32;
    let h = (size.height() * scale).round().max(1.0) as u32;
    let mut pixmap = Pixmap::new(w, h).ok_or_else(|| anyhow!("unrenderable size {w}x{h}"))?;
    resvg::render(
        &tree,
        Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let png = pixmap.encode_png().context("encode preview png")?;
    Ok((png, w, h))
}

/// Convert a premultiplied `tiny_skia::Pixmap` to an unpremultiplied `image::RgbaImage`.
pub fn pixmap_to_rgba_image(pixmap: &Pixmap) -> image::RgbaImage {
    let w = pixmap.width();
    let h = pixmap.height();
    let mut out = image::RgbaImage::new(w, h);
    for (dst, src) in out.pixels_mut().zip(pixmap.pixels()) {
        let c = src.demultiply();
        *dst = image::Rgba([c.red(), c.green(), c.blue(), c.alpha()]);
    }
    out
}

/// Session-scoped artifacts output directory (`<resources>/artifacts/svg/<session>`).
pub fn session_out_dir(cx: &ToolCx) -> PathBuf {
    cx.resources
        .dir("artifacts")
        .join("svg")
        .join(cx.session.to_string())
}

/// Load SVG markup from either an inline string or an absolute file path (mutually exclusive).
pub async fn load_svg_input(
    svg: Option<String>,
    path: Option<PathBuf>,
    tool_name: &str,
) -> Result<(String, Option<PathBuf>), String> {
    match (svg, path) {
        (Some(_), Some(_)) => Err(format!(
            "{tool_name}: pass either `svg` or `path`, not both"
        )),
        (None, None) => Err(format!("{tool_name}: pass either `svg` or `path`")),
        (Some(s), None) => {
            if s.trim().is_empty() {
                Err(format!("{tool_name}: `svg` is empty"))
            } else {
                Ok((s, None))
            }
        }
        (None, Some(p)) => {
            if !p.is_absolute() {
                return Err(format!(
                    "{tool_name}: `path` must be absolute (got {})",
                    p.display()
                ));
            }
            let meta = tokio::fs::metadata(&p)
                .await
                .map_err(|e| format!("{tool_name}: {}: {e}", p.display()))?;
            if meta.len() > MAX_SVG_BYTES {
                return Err(format!(
                    "{tool_name}: {} is {} bytes (limit {MAX_SVG_BYTES})",
                    p.display(),
                    meta.len()
                ));
            }
            let text = tokio::fs::read_to_string(&p)
                .await
                .map_err(|e| format!("{tool_name}: {}: {e}", p.display()))?;
            if text.trim().is_empty() {
                return Err(format!("{tool_name}: {} is empty", p.display()));
            }
            Ok((text, Some(p)))
        }
    }
}

/// Validate an absolute raster file path and read its bytes under `MAX_RASTER_BYTES`.
pub async fn load_raster_bytes(path: &Path, tool_name: &str) -> Result<Vec<u8>, String> {
    if !path.is_absolute() {
        return Err(format!(
            "{tool_name}: path must be absolute (got {})",
            path.display()
        ));
    }
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|e| format!("{tool_name}: {}: {e}", path.display()))?;
    if meta.len() > MAX_RASTER_BYTES {
        return Err(format!(
            "{tool_name}: {} is {} bytes (limit {MAX_RASTER_BYTES})",
            path.display(),
            meta.len()
        ));
    }
    tokio::fs::read(path)
        .await
        .map_err(|e| format!("{tool_name}: {}: {e}", path.display()))
}

/// Pick a sanitized file stem from an optional caller-supplied name or short SHA-256 hash.
pub fn pick_stem(name: Option<&str>, seed: &[u8], fallback_prefix: &str) -> String {
    if let Some(raw) = name {
        let cleaned: String = raw
            .trim()
            .chars()
            .map(|c| {
                let lc = c.to_ascii_lowercase();
                if lc.is_ascii_alphanumeric() || lc == '-' || lc == '_' {
                    lc
                } else {
                    '-'
                }
            })
            .collect();
        let trimmed = cleaned.trim_matches('-');
        if !trimmed.is_empty() {
            return trimmed.chars().take(MAX_STEM_LEN).collect();
        }
    }
    let digest = Sha256::digest(seed);
    format!("{fallback_prefix}-{}", hex::encode(&digest[..5]))
}

/// Find a non-colliding stem inside `out_dir` for the given set of file extensions.
pub async fn unique_stem(out_dir: &Path, stem: &str, exts: &[&str]) -> String {
    let mut candidate = stem.to_owned();
    let mut idx = 2u32;
    loop {
        let mut collides = false;
        for ext in exts {
            if tokio::fs::try_exists(out_dir.join(format!("{candidate}.{ext}")))
                .await
                .unwrap_or(false)
            {
                collides = true;
                break;
            }
        }
        if !collides {
            return candidate;
        }
        candidate = format!("{stem}-{idx}");
        idx += 1;
    }
}

/// Write bytes atomically via a temporary sibling file and rename.
pub async fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp-{}",
        path.extension().and_then(|s| s.to_str()).unwrap_or("bin"),
        std::process::id()
    ));
    tokio::fs::write(&tmp, bytes).await?;
    tokio::fs::rename(&tmp, path).await?;
    Ok(())
}
