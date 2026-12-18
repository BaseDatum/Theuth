//! Raster image editing tool (`image_edit`) built on the `image` crate:
//! resize, crop, pad, rotate, flip, format convert (png/jpeg/webp/ico), color-key background
//! removal, compositing/overlay, contact-sheet grid of multiple images, and dominant-color
//! palette extraction.

use std::collections::VecDeque;
use std::io::Cursor;
use std::path::PathBuf;

use anyhow::{Context as _, anyhow};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ImageBuffer, Rgba, RgbaImage};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::io::{load_raster_bytes, pick_stem, session_out_dir, unique_stem, write_atomic};
use crate::palette_util::{parse_rgb, rgb_to_oklch};

/// Output raster image format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RasterFormat {
    /// Lossless PNG (default).
    #[default]
    Png,
    /// Lossy JPEG (alpha flattened onto white or specified background).
    Jpeg,
    /// Lossless WebP.
    Webp,
    /// Multi-size / single-size ICO (resizes to ≤256x256 if larger).
    Ico,
}

impl RasterFormat {
    fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Ico => "ico",
        }
    }
}

/// Resampling filter for `resize`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResizeFilter {
    /// Nearest-neighbor (crisp pixel art).
    Nearest,
    /// Bilinear triangle filter.
    Triangle,
    /// Cubic Catmull-Rom filter.
    CatmullRom,
    /// Gaussian filter.
    Gaussian,
    /// High-quality Lanczos3 filter (default).
    #[default]
    Lanczos3,
}

impl ResizeFilter {
    fn to_image(self) -> FilterType {
        match self {
            Self::Nearest => FilterType::Nearest,
            Self::Triangle => FilterType::Triangle,
            Self::CatmullRom => FilterType::CatmullRom,
            Self::Gaussian => FilterType::Gaussian,
            Self::Lanczos3 => FilterType::Lanczos3,
        }
    }
}

/// Flip axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FlipDirection {
    /// Mirror left-to-right.
    Horizontal,
    /// Mirror top-to-bottom.
    Vertical,
}

/// A single raster operation in `image_edit`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ImageOp {
    /// Resize to `width` and/or `height` (preserving aspect ratio by default when one is omitted
    /// or `preserve_aspect` is true).
    Resize {
        /// Target width in pixels.
        #[serde(default)]
        width: Option<u32>,
        /// Target height in pixels.
        #[serde(default)]
        height: Option<u32>,
        /// Preserve aspect ratio (default `true`).
        #[serde(default = "default_true")]
        preserve_aspect: bool,
        /// Resampling filter (default `"lanczos3"`).
        #[serde(default)]
        filter: ResizeFilter,
    },
    /// Crop rectangle `(x, y, width, height)`.
    Crop {
        /// Left pixel coordinate.
        x: u32,
        /// Top pixel coordinate.
        y: u32,
        /// Crop width.
        width: u32,
        /// Crop height.
        height: u32,
    },
    /// Add padding around the image (either uniform `all` or per-side `top`/`right`/`bottom`/`left`).
    Pad {
        /// Uniform padding on all 4 sides.
        #[serde(default)]
        all: Option<u32>,
        /// Top padding.
        #[serde(default)]
        top: Option<u32>,
        /// Right padding.
        #[serde(default)]
        right: Option<u32>,
        /// Bottom padding.
        #[serde(default)]
        bottom: Option<u32>,
        /// Left padding.
        #[serde(default)]
        left: Option<u32>,
        /// Padding color (hex/CSS; default transparent).
        #[serde(default)]
        color: Option<String>,
    },
    /// Rotate clockwise by `degrees` (exact lossless for 90/180/270; bilinear for arbitrary angles).
    Rotate {
        /// Clockwise rotation in degrees.
        degrees: f32,
    },
    /// Flip horizontally or vertically.
    Flip {
        /// Mirror axis (`"horizontal"` or `"vertical"`).
        direction: FlipDirection,
    },
    /// Remove background by color key (auto-samples corners if `color` is omitted).
    RemoveBackground {
        /// Key color (hex/CSS). When omitted, averages the 4 corner pixels.
        #[serde(default)]
        color: Option<String>,
        /// Euclidean RGB distance threshold (`0..=255`, default `28.0`).
        #[serde(default = "default_tolerance")]
        tolerance: f32,
        /// Soft alpha transition band beyond `tolerance` (default `10.0`).
        #[serde(default = "default_feather")]
        feather: f32,
        /// Only remove pixels connected to the image border (default `true`).
        #[serde(default = "default_true")]
        contiguous: bool,
    },
    /// Alpha-composite / overlay another raster image at `(x, y)`.
    #[serde(alias = "overlay")]
    Composite {
        /// Absolute path to the overlay image.
        overlay_path: PathBuf,
        /// Horizontal offset in pixels (may be negative).
        #[serde(default)]
        x: i64,
        /// Vertical offset in pixels (may be negative).
        #[serde(default)]
        y: i64,
        /// Overlay opacity multiplier (`0.0..=1.0`, default `1.0`).
        #[serde(default = "default_opacity")]
        opacity: f32,
        /// Optional uniform scale factor applied to the overlay before compositing.
        #[serde(default)]
        scale: Option<f32>,
    },
    /// Build a contact-sheet / grid from several image paths (replaces the active image buffer).
    #[serde(alias = "grid")]
    ContactSheet {
        /// Ordered absolute paths of images to tile into the grid.
        paths: Vec<PathBuf>,
        /// Number of columns (default: ceil(sqrt(n))).
        #[serde(default)]
        columns: Option<u32>,
        /// Cell width & height in pixels (default `256`).
        #[serde(default = "default_cell_size")]
        cell_size: u32,
        /// Spacing/padding between cells in pixels (default `12`).
        #[serde(default = "default_padding")]
        padding: u32,
        /// Background color (hex/CSS; default `"#f4f5f7"`).
        #[serde(default)]
        background: Option<String>,
    },
    /// Extract dominant colors from the current image (returns palette in structured output).
    Palette {
        /// Number of dominant colors to extract (default `6`, clamped `1..=16`).
        #[serde(default = "default_palette_count")]
        count: usize,
    },
}

fn default_true() -> bool {
    true
}
fn default_tolerance() -> f32 {
    28.0
}
fn default_feather() -> f32 {
    10.0
}
fn default_opacity() -> f32 {
    1.0
}
fn default_cell_size() -> u32 {
    256
}
fn default_padding() -> u32 {
    12
}
fn default_palette_count() -> usize {
    6
}

/// One dominant color extracted by the `palette` op.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ExtractedColor {
    /// Hex color string (`#rrggbb`).
    pub hex: String,
    /// RGB channels `[r, g, b]`.
    pub rgb: [u8; 3],
    /// Perceptual OKLCH `[l, c, h]`.
    pub oklch: [f32; 3],
    /// Percentage of non-transparent pixels represented (`0.0..=100.0`).
    pub percent: f64,
}

/// Arguments for the `image_edit` runtime tool.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ImageEditArgs {
    /// Absolute path to the input raster image (optional if the first op is `contact_sheet`).
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Ordered list of image editing operations to apply.
    #[serde(default)]
    pub ops: Vec<ImageOp>,
    /// Target output format: `png` (default), `jpeg`, `webp`, or `ico`.
    #[serde(default)]
    pub format: Option<RasterFormat>,
    /// JPEG quality (`1..=100`, default `90`).
    #[serde(default)]
    pub quality: Option<u8>,
    /// Optional output file stem.
    #[serde(default)]
    pub name: Option<String>,
}

/// Loaded extra raster payloads needed by `composite` / `contact_sheet` ops inside `spawn_blocking`.
pub struct LoadedImageAssets {
    /// Primary input image bytes, if `path` was provided.
    pub primary: Option<Vec<u8>>,
    /// Map from path string to raw bytes for any overlay or contact sheet paths.
    pub extras: std::collections::HashMap<String, Vec<u8>>,
}

/// Result of [`apply_image_ops`].
pub struct ImageEditOutcome {
    /// Final encoded output bytes in the requested format.
    pub encoded: Vec<u8>,
    /// Preview PNG bytes (for attaching to `ToolOutput::files`).
    pub preview_png: Vec<u8>,
    /// Output format actually written.
    pub format: RasterFormat,
    /// Final dimensions `[width, height]`.
    pub size: [u32; 2],
    /// Extracted dominant-color palette (if any `palette` op was requested).
    pub palette: Option<Vec<ExtractedColor>>,
}

/// Execute the raster op pipeline and encode the output + PNG preview.
pub fn apply_image_ops(
    assets: &LoadedImageAssets,
    ops: &[ImageOp],
    format: RasterFormat,
    quality: u8,
) -> anyhow::Result<ImageEditOutcome> {
    let mut img: Option<RgbaImage> = match &assets.primary {
        Some(bytes) => Some(
            image::load_from_memory(bytes)
                .context("decode input image")?
                .to_rgba8(),
        ),
        None => None,
    };

    let mut extracted_palette: Option<Vec<ExtractedColor>> = None;

    for op in ops {
        match op {
            ImageOp::ContactSheet {
                paths,
                columns,
                cell_size,
                padding,
                background,
            } => {
                if paths.is_empty() {
                    return Err(anyhow!("contact_sheet requires at least one image path"));
                }
                let mut imgs = Vec::with_capacity(paths.len());
                for p in paths {
                    let key = p.display().to_string();
                    let bytes = assets
                        .extras
                        .get(&key)
                        .ok_or_else(|| anyhow!("missing loaded image for {key}"))?;
                    let im = image::load_from_memory(bytes)
                        .with_context(|| format!("decode {key}"))?
                        .to_rgba8();
                    imgs.push(im);
                }
                let bg = parse_rgba_or(background.as_deref(), [244, 245, 247, 255])?;
                img = Some(build_contact_sheet(
                    &imgs,
                    *columns,
                    (*cell_size).clamp(16, 1024),
                    (*padding).min(128),
                    bg,
                ));
            }
            ImageOp::Resize {
                width,
                height,
                preserve_aspect,
                filter,
            } => {
                let cur = img
                    .as_ref()
                    .ok_or_else(|| anyhow!("resize requires an input image"))?;
                let (cw, ch) = (cur.width().max(1), cur.height().max(1));
                let (tw, th) = match (*width, *height) {
                    (Some(w), Some(h)) if !*preserve_aspect => (w.max(1), h.max(1)),
                    (Some(w), Some(h)) => {
                        let s = (w as f32 / cw as f32).min(h as f32 / ch as f32);
                        (
                            (cw as f32 * s).round().max(1.0) as u32,
                            (ch as f32 * s).round().max(1.0) as u32,
                        )
                    }
                    (Some(w), None) => {
                        let s = w as f32 / cw as f32;
                        (w.max(1), (ch as f32 * s).round().max(1.0) as u32)
                    }
                    (None, Some(h)) => {
                        let s = h as f32 / ch as f32;
                        ((cw as f32 * s).round().max(1.0) as u32, h.max(1))
                    }
                    (None, None) => return Err(anyhow!("resize requires `width` and/or `height`")),
                };
                img = Some(image::imageops::resize(cur, tw, th, filter.to_image()));
            }
            ImageOp::Crop {
                x,
                y,
                width,
                height,
            } => {
                let cur = img
                    .as_ref()
                    .ok_or_else(|| anyhow!("crop requires an input image"))?;
                if *x >= cur.width() || *y >= cur.height() || *width == 0 || *height == 0 {
                    return Err(anyhow!(
                        "crop ({x},{y},{width}x{height}) out of bounds for {}x{}",
                        cur.width(),
                        cur.height()
                    ));
                }
                let w = (*width).min(cur.width() - *x);
                let h = (*height).min(cur.height() - *y);
                img = Some(image::imageops::crop_imm(cur, *x, *y, w, h).to_image());
            }
            ImageOp::Pad {
                all,
                top,
                right,
                bottom,
                left,
                color,
            } => {
                let cur = img
                    .as_ref()
                    .ok_or_else(|| anyhow!("pad requires an input image"))?;
                let d = all.unwrap_or(0);
                let t = top.unwrap_or(d);
                let r = right.unwrap_or(d);
                let b = bottom.unwrap_or(d);
                let l = left.unwrap_or(d);
                let bg = parse_rgba_or(color.as_deref(), [0, 0, 0, 0])?;
                let mut canvas =
                    ImageBuffer::from_pixel(cur.width() + l + r, cur.height() + t + b, Rgba(bg));
                image::imageops::overlay(&mut canvas, cur, l as i64, t as i64);
                img = Some(canvas);
            }
            ImageOp::Rotate { degrees } => {
                let cur = img
                    .as_ref()
                    .ok_or_else(|| anyhow!("rotate requires an input image"))?;
                let norm = degrees.rem_euclid(360.0);
                img = Some(if (norm - 90.0).abs() < 0.01 {
                    image::imageops::rotate90(cur)
                } else if (norm - 180.0).abs() < 0.01 {
                    image::imageops::rotate180(cur)
                } else if (norm - 270.0).abs() < 0.01 {
                    image::imageops::rotate270(cur)
                } else if norm < 0.01 || (norm - 360.0).abs() < 0.01 {
                    cur.clone()
                } else {
                    rotate_bilinear(cur, norm)
                });
            }
            ImageOp::Flip { direction } => {
                let cur = img
                    .as_ref()
                    .ok_or_else(|| anyhow!("flip requires an input image"))?;
                img = Some(match direction {
                    FlipDirection::Horizontal => image::imageops::flip_horizontal(cur),
                    FlipDirection::Vertical => image::imageops::flip_vertical(cur),
                });
            }
            ImageOp::RemoveBackground {
                color,
                tolerance,
                feather,
                contiguous,
            } => {
                let cur = img
                    .as_mut()
                    .ok_or_else(|| anyhow!("remove_background requires an input image"))?;
                let key_rgb = match color.as_deref() {
                    Some(c) => parse_rgb(c)
                        .ok_or_else(|| anyhow!("remove_background: cannot parse color '{c}'"))?,
                    None => sample_corner_rgb(cur),
                };
                remove_background_in_place(cur, key_rgb, *tolerance, *feather, *contiguous);
            }
            ImageOp::Composite {
                overlay_path,
                x,
                y,
                opacity,
                scale,
            } => {
                let cur = img
                    .as_mut()
                    .ok_or_else(|| anyhow!("composite requires a base image"))?;
                let key = overlay_path.display().to_string();
                let bytes = assets
                    .extras
                    .get(&key)
                    .ok_or_else(|| anyhow!("missing loaded overlay image {key}"))?;
                let mut ov = image::load_from_memory(bytes)
                    .with_context(|| format!("decode overlay {key}"))?
                    .to_rgba8();
                if let Some(sc) = scale
                    && (*sc - 1.0).abs() > 1e-4
                {
                    let nw = (ov.width() as f32 * *sc).round().max(1.0) as u32;
                    let nh = (ov.height() as f32 * *sc).round().max(1.0) as u32;
                    ov = image::imageops::resize(&ov, nw, nh, FilterType::Lanczos3);
                }
                composite_with_opacity(cur, &ov, *x, *y, opacity.clamp(0.0, 1.0));
            }
            ImageOp::Palette { count } => {
                let cur = img
                    .as_ref()
                    .ok_or_else(|| anyhow!("palette requires an input image"))?;
                extracted_palette = Some(extract_dominant_palette(cur, (*count).clamp(1, 16)));
            }
        }
    }

    let final_img = img.ok_or_else(|| anyhow!("image_edit: no image produced"))?;
    let size = [final_img.width(), final_img.height()];
    let encoded = encode_raster(&final_img, format, quality)?;
    let preview_png = if format == RasterFormat::Png {
        encoded.clone()
    } else {
        encode_raster(&final_img, RasterFormat::Png, 90)?
    };

    Ok(ImageEditOutcome {
        encoded,
        preview_png,
        format,
        size,
        palette: extracted_palette,
    })
}

fn parse_rgba_or(spec: Option<&str>, default: [u8; 4]) -> anyhow::Result<[u8; 4]> {
    match spec {
        None => Ok(default),
        Some(s) if s.trim().eq_ignore_ascii_case("transparent") => Ok([0, 0, 0, 0]),
        Some(s) => {
            let rgb = parse_rgb(s).ok_or_else(|| anyhow!("cannot parse color '{s}'"))?;
            Ok([rgb[0], rgb[1], rgb[2], 255])
        }
    }
}

fn sample_corner_rgb(img: &RgbaImage) -> [u8; 3] {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return [255, 255, 255];
    }
    let coords = [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)];
    let mut sum = [0u32; 3];
    for (x, y) in coords {
        let p = img.get_pixel(x, y);
        sum[0] += p[0] as u32;
        sum[1] += p[1] as u32;
        sum[2] += p[2] as u32;
    }
    [(sum[0] / 4) as u8, (sum[1] / 4) as u8, (sum[2] / 4) as u8]
}

fn color_dist(p: &Rgba<u8>, key: [u8; 3]) -> f32 {
    let dr = p[0] as f32 - key[0] as f32;
    let dg = p[1] as f32 - key[1] as f32;
    let db = p[2] as f32 - key[2] as f32;
    (dr * dr + dg * dg + db * db).sqrt()
}

fn remove_background_in_place(
    img: &mut RgbaImage,
    key: [u8; 3],
    tolerance: f32,
    feather: f32,
    contiguous: bool,
) {
    let (w, h) = (img.width() as usize, img.height() as usize);
    if w == 0 || h == 0 {
        return;
    }
    let tol = tolerance.max(0.0);
    let max_d = tol + feather.max(0.0);

    if !contiguous {
        for px in img.pixels_mut() {
            let d = color_dist(px, key);
            if d <= tol {
                px[3] = 0;
            } else if d < max_d && feather > 0.0 {
                let factor = (d - tol) / feather;
                px[3] = (px[3] as f32 * factor).round().clamp(0.0, 255.0) as u8;
            }
        }
        return;
    }

    // Edge-seeded flood fill for contiguous background removal.
    let mut visited = vec![false; w * h];
    let mut queue = VecDeque::new();
    let try_push = |img: &RgbaImage,
                    x: usize,
                    y: usize,
                    visited: &mut [bool],
                    q: &mut VecDeque<(usize, usize)>| {
        let idx = y * w + x;
        if !visited[idx] {
            let d = color_dist(img.get_pixel(x as u32, y as u32), key);
            if d <= max_d {
                visited[idx] = true;
                q.push_back((x, y));
            }
        }
    };
    for x in 0..w {
        try_push(img, x, 0, &mut visited, &mut queue);
        try_push(img, x, h - 1, &mut visited, &mut queue);
    }
    for y in 0..h {
        try_push(img, 0, y, &mut visited, &mut queue);
        try_push(img, w - 1, y, &mut visited, &mut queue);
    }

    while let Some((x, y)) = queue.pop_front() {
        let d = {
            let px = img.get_pixel_mut(x as u32, y as u32);
            let d = color_dist(px, key);
            if d <= tol {
                px[3] = 0;
            } else if feather > 0.0 {
                let factor = ((d - tol) / feather).clamp(0.0, 1.0);
                px[3] = (px[3] as f32 * factor).round().clamp(0.0, 255.0) as u8;
            }
            d
        };
        if d <= tol + feather * 0.5 {
            if x > 0 {
                try_push(img, x - 1, y, &mut visited, &mut queue);
            }
            if x + 1 < w {
                try_push(img, x + 1, y, &mut visited, &mut queue);
            }
            if y > 0 {
                try_push(img, x, y - 1, &mut visited, &mut queue);
            }
            if y + 1 < h {
                try_push(img, x, y + 1, &mut visited, &mut queue);
            }
        }
    }
}

fn rotate_bilinear(src: &RgbaImage, degrees_cw: f32) -> RgbaImage {
    let (sw, sh) = (src.width() as f32, src.height() as f32);
    let rad = degrees_cw.to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let nw = (sw * cos_a.abs() + sh * sin_a.abs()).ceil().max(1.0) as u32;
    let nh = (sw * sin_a.abs() + sh * cos_a.abs()).ceil().max(1.0) as u32;
    let mut dst = ImageBuffer::from_pixel(nw, nh, Rgba([0, 0, 0, 0]));
    let cx = sw * 0.5;
    let cy = sh * 0.5;
    let ncx = nw as f32 * 0.5;
    let ncy = nh as f32 * 0.5;

    for y in 0..nh {
        for x in 0..nw {
            let dx = x as f32 - ncx;
            let dy = y as f32 - ncy;
            // Inverse clockwise rotation.
            let sx = dx * cos_a + dy * sin_a + cx;
            let sy = -dx * sin_a + dy * cos_a + cy;
            if sx >= 0.0 && sy >= 0.0 && sx < sw - 1.0 && sy < sh - 1.0 {
                let x0 = sx.floor() as u32;
                let y0 = sy.floor() as u32;
                let fx = sx - x0 as f32;
                let fy = sy - y0 as f32;
                let p00 = src.get_pixel(x0, y0);
                let p10 = src.get_pixel(x0 + 1, y0);
                let p01 = src.get_pixel(x0, y0 + 1);
                let p11 = src.get_pixel(x0 + 1, y0 + 1);
                let mut out = [0u8; 4];
                for c in 0..4 {
                    let top = p00[c] as f32 * (1.0 - fx) + p10[c] as f32 * fx;
                    let bot = p01[c] as f32 * (1.0 - fx) + p11[c] as f32 * fx;
                    out[c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
                }
                dst.put_pixel(x, y, Rgba(out));
            }
        }
    }
    dst
}

fn composite_with_opacity(dst: &mut RgbaImage, ov: &RgbaImage, ox: i64, oy: i64, opacity: f32) {
    let (dw, dh) = (dst.width() as i64, dst.height() as i64);
    for y in 0..ov.height() {
        let dy = oy + y as i64;
        if dy < 0 || dy >= dh {
            continue;
        }
        for x in 0..ov.width() {
            let dx = ox + x as i64;
            if dx < 0 || dx >= dw {
                continue;
            }
            let src = ov.get_pixel(x, y);
            let sa = (src[3] as f32 / 255.0) * opacity;
            if sa <= 0.0 {
                continue;
            }
            let base = dst.get_pixel(dx as u32, dy as u32);
            let da = base[3] as f32 / 255.0;
            let out_a = sa + da * (1.0 - sa);
            if out_a <= 1e-6 {
                continue;
            }
            let blend = |sc: u8, dc: u8| -> u8 {
                let v = (sc as f32 * sa + dc as f32 * da * (1.0 - sa)) / out_a;
                v.round().clamp(0.0, 255.0) as u8
            };
            dst.put_pixel(
                dx as u32,
                dy as u32,
                Rgba([
                    blend(src[0], base[0]),
                    blend(src[1], base[1]),
                    blend(src[2], base[2]),
                    (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
                ]),
            );
        }
    }
}

fn build_contact_sheet(
    images: &[RgbaImage],
    columns: Option<u32>,
    cell_size: u32,
    padding: u32,
    bg: [u8; 4],
) -> RgbaImage {
    let n = images.len() as u32;
    let cols = columns
        .unwrap_or_else(|| (n as f32).sqrt().ceil() as u32)
        .clamp(1, n.max(1));
    let rows = n.div_ceil(cols);
    let total_w = padding + cols * (cell_size + padding);
    let total_h = padding + rows * (cell_size + padding);
    let mut sheet = ImageBuffer::from_pixel(total_w, total_h, Rgba(bg));

    for (idx, im) in images.iter().enumerate() {
        let col = (idx as u32) % cols;
        let row = (idx as u32) / cols;
        let cx = padding + col * (cell_size + padding);
        let cy = padding + row * (cell_size + padding);

        // Aspect-fit into `cell_size x cell_size`.
        let scale = (cell_size as f32 / im.width().max(1) as f32)
            .min(cell_size as f32 / im.height().max(1) as f32);
        let tw = (im.width() as f32 * scale).round().max(1.0) as u32;
        let th = (im.height() as f32 * scale).round().max(1.0) as u32;
        let resized = image::imageops::resize(im, tw, th, FilterType::Lanczos3);
        let ox = cx + (cell_size - tw) / 2;
        let oy = cy + (cell_size - th) / 2;
        composite_with_opacity(&mut sheet, &resized, ox as i64, oy as i64, 1.0);
    }
    sheet
}

/// Extract `k` dominant colors via deterministic k-means clustering over subsampled opaque pixels.
pub fn extract_dominant_palette(img: &RgbaImage, k: usize) -> Vec<ExtractedColor> {
    let total_px = (img.width() as usize) * (img.height() as usize);
    let step = (total_px / 8192).max(1);
    let mut samples: Vec<[f32; 3]> = Vec::new();
    for (i, px) in img.pixels().enumerate() {
        if i % step == 0 && px[3] >= 128 {
            samples.push([px[0] as f32, px[1] as f32, px[2] as f32]);
        }
    }
    if samples.is_empty() {
        return Vec::new();
    }

    // Deterministic farthest-point initialization for reproducible results.
    let k = k.min(samples.len()).max(1);
    let mut centroids: Vec<[f32; 3]> = Vec::with_capacity(k);
    centroids.push(samples[0]);
    while centroids.len() < k {
        let mut best_idx = 0usize;
        let mut best_dist = -1.0_f32;
        for (i, s) in samples.iter().enumerate() {
            let min_d = centroids
                .iter()
                .map(|c| {
                    let dr = s[0] - c[0];
                    let dg = s[1] - c[1];
                    let db = s[2] - c[2];
                    dr * dr + dg * dg + db * db
                })
                .fold(f32::MAX, f32::min);
            if min_d > best_dist {
                best_dist = min_d;
                best_idx = i;
            }
        }
        if best_dist <= 1.0 {
            break;
        }
        centroids.push(samples[best_idx]);
    }

    let mut counts = vec![0usize; centroids.len()];
    for _ in 0..10 {
        let mut sums = vec![[0.0_f32; 3]; centroids.len()];
        counts.fill(0);
        for s in &samples {
            let mut best = 0usize;
            let mut best_d = f32::MAX;
            for (ci, c) in centroids.iter().enumerate() {
                let dr = s[0] - c[0];
                let dg = s[1] - c[1];
                let db = s[2] - c[2];
                let d = dr * dr + dg * dg + db * db;
                if d < best_d {
                    best_d = d;
                    best = ci;
                }
            }
            sums[best][0] += s[0];
            sums[best][1] += s[1];
            sums[best][2] += s[2];
            counts[best] += 1;
        }
        for (ci, c) in centroids.iter_mut().enumerate() {
            if counts[ci] > 0 {
                let n = counts[ci] as f32;
                c[0] = sums[ci][0] / n;
                c[1] = sums[ci][1] / n;
                c[2] = sums[ci][2] / n;
            }
        }
    }

    let total_samples = samples.len() as f64;
    let mut ranked: Vec<(usize, [u8; 3])> = centroids
        .into_iter()
        .zip(counts)
        .filter(|(_, cnt)| *cnt > 0)
        .map(|(c, cnt)| {
            (
                cnt,
                [
                    c[0].round().clamp(0.0, 255.0) as u8,
                    c[1].round().clamp(0.0, 255.0) as u8,
                    c[2].round().clamp(0.0, 255.0) as u8,
                ],
            )
        })
        .collect();
    ranked.sort_by_key(|a| std::cmp::Reverse(a.0));

    ranked
        .into_iter()
        .map(|(cnt, rgb)| {
            let (l, c, h) = rgb_to_oklch(rgb);
            ExtractedColor {
                hex: format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]),
                rgb,
                oklch: [l, c, h],
                percent: ((cnt as f64 / total_samples) * 1000.0).round() / 10.0,
            }
        })
        .collect()
}

fn encode_raster(img: &RgbaImage, format: RasterFormat, quality: u8) -> anyhow::Result<Vec<u8>> {
    let mut buf = Vec::new();
    match format {
        RasterFormat::Png => {
            img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
                .context("encode png")?;
        }
        RasterFormat::Jpeg => {
            let mut rgb = image::RgbImage::new(img.width(), img.height());
            for (dst, src) in rgb.pixels_mut().zip(img.pixels()) {
                let a = src[3] as f32 / 255.0;
                let inv = 1.0 - a;
                *dst = image::Rgb([
                    (src[0] as f32 * a + 255.0 * inv).round().clamp(0.0, 255.0) as u8,
                    (src[1] as f32 * a + 255.0 * inv).round().clamp(0.0, 255.0) as u8,
                    (src[2] as f32 * a + 255.0 * inv).round().clamp(0.0, 255.0) as u8,
                ]);
            }
            let mut enc = JpegEncoder::new_with_quality(&mut buf, quality.clamp(1, 100));
            enc.encode_image(&rgb).context("encode jpeg")?;
        }
        RasterFormat::Webp => {
            img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::WebP)
                .context("encode webp")?;
        }
        RasterFormat::Ico => {
            let fitted = if img.width() > 256 || img.height() > 256 {
                let s = 256.0 / img.width().max(img.height()) as f32;
                let nw = (img.width() as f32 * s).round().max(1.0) as u32;
                let nh = (img.height() as f32 * s).round().max(1.0) as u32;
                image::imageops::resize(img, nw, nh, FilterType::Lanczos3)
            } else {
                img.clone()
            };
            let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
            let icon_img =
                ico::IconImage::from_rgba_data(fitted.width(), fitted.height(), fitted.into_raw());
            dir.add_entry(ico::IconDirEntry::encode(&icon_img).context("encode ico")?);
            dir.write(&mut buf).context("write ico")?;
        }
    }
    Ok(buf)
}

/// The `image_edit` runtime tool.
pub struct ImageEditTool;

#[async_trait::async_trait]
impl Tool for ImageEditTool {
    const NAME: &'static str = "image_edit";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = false;
    const CONSUMES_SECRETS: bool = false;
    type Args = ImageEditArgs;

    fn description(&self) -> String {
        "Edit or convert raster images in-process: `resize`, `crop`, `pad`, `rotate`, `flip`, \
         `remove_background` (color key with tolerance & feather), `composite`/`overlay`, \
         `contact_sheet`/`grid` of multiple images, dominant-color `palette` extraction, and \
         format conversion (`png`, `jpeg`, `webp`, `ico`). Writes the result under the session \
         artifacts directory and attaches a preview PNG."
            .to_owned()
    }

    async fn call(&self, args: ImageEditArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let primary = if let Some(ref p) = args.path {
            match load_raster_bytes(p, "image_edit").await {
                Ok(b) => Some(b),
                Err(msg) => return Ok(ToolOutput::err(msg)),
            }
        } else {
            None
        };

        let mut extras = std::collections::HashMap::new();
        for op in &args.ops {
            match op {
                ImageOp::Composite { overlay_path, .. } => {
                    let key = overlay_path.display().to_string();
                    if let std::collections::hash_map::Entry::Vacant(e) = extras.entry(key) {
                        match load_raster_bytes(overlay_path, "image_edit").await {
                            Ok(b) => {
                                e.insert(b);
                            }
                            Err(msg) => return Ok(ToolOutput::err(msg)),
                        }
                    }
                }
                ImageOp::ContactSheet { paths, .. } => {
                    for p in paths {
                        let key = p.display().to_string();
                        if let std::collections::hash_map::Entry::Vacant(e) = extras.entry(key) {
                            match load_raster_bytes(p, "image_edit").await {
                                Ok(b) => {
                                    e.insert(b);
                                }
                                Err(msg) => return Ok(ToolOutput::err(msg)),
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        let format = args.format.unwrap_or(RasterFormat::Png);
        let quality = args.quality.unwrap_or(90);
        let ops = args.ops;
        let assets = LoadedImageAssets { primary, extras };

        let outcome =
            tokio::task::spawn_blocking(move || apply_image_ops(&assets, &ops, format, quality))
                .await
                .context("image_edit worker failed")?;

        let outcome = match outcome {
            Ok(o) => o,
            Err(e) => return Ok(ToolOutput::err(format!("image_edit: {e:#}"))),
        };

        let out_dir = session_out_dir(&cx);
        let fallback_name = args
            .path
            .as_ref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .map(|s| format!("{s}-edited"));
        let stem = pick_stem(
            args.name.as_deref().or(fallback_name.as_deref()),
            &outcome.encoded,
            "img",
        );
        let ext = outcome.format.ext();
        let unique = unique_stem(&out_dir, &stem, &[ext, "png"]).await;
        let out_path = out_dir.join(format!("{unique}.{ext}"));
        write_atomic(&out_path, &outcome.encoded).await?;

        let preview_path = if outcome.format == RasterFormat::Png {
            out_path.clone()
        } else {
            let p = out_dir.join(format!("{unique}.preview.png"));
            write_atomic(&p, &outcome.preview_png).await?;
            p
        };

        let mut structured = serde_json::json!({
            "path": out_path.display().to_string(),
            "preview_path": preview_path.display().to_string(),
            "format": ext,
            "width": outcome.size[0],
            "height": outcome.size[1],
            "bytes": outcome.encoded.len(),
        });
        if let Some(ref pal) = outcome.palette {
            structured["palette"] = serde_json::to_value(pal)?;
        }

        let pal_note = outcome
            .palette
            .as_ref()
            .map(|p| format!(" · {} palette colors", p.len()))
            .unwrap_or_default();
        let summary = format!(
            "image_edit ok · {} ({}x{}, {}, {} bytes){pal_note}",
            out_path.display(),
            outcome.size[0],
            outcome.size[1],
            ext,
            outcome.encoded.len()
        );

        Ok(ToolOutput {
            content: summary,
            is_error: false,
            structured: Some(structured),
            files: vec![preview_path],
        })
    }
}
