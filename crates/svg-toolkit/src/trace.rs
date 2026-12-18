//! Raster-to-SVG vectorization (`svg_trace`) powered by `vtracer` 1.0 with presets (`logo`,
//! `illustration`, `photo`), color/binary modes, curve simplification, and a side-by-side
//! comparison PNG with SSIM/RMS metrics.

use std::path::PathBuf;

use anyhow::{Context as _, anyhow};
use image::{ImageBuffer, Rgba, RgbaImage};
use image_compare::Algorithm;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};
use vtracer::{Clustering, ColorImage, Config, FitMode, Hierarchical, Preset};

use crate::io::{
    load_raster_bytes, parse_svg_tree, pick_stem, pixmap_to_rgba_image, render_tree_fit,
    session_out_dir, unique_stem, write_atomic,
};

/// Tracing preset tuned for common input types.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TracePreset {
    /// Crisp logos, icons, and flat marks (spline curves, compact palette, clean simplification).
    #[default]
    Logo,
    /// Multi-color vector illustrations and posters.
    Illustration,
    /// Photographic raster inputs (heavier speckle filtering & layered gradients).
    Photo,
}

/// Clustering mode for tracing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TraceMode {
    /// Full-color hierarchical clustering.
    #[default]
    Color,
    /// Two-tone black-and-white foreground tracing.
    Binary,
}

/// Curve fitting mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TraceFitMode {
    /// Smooth cubic Bézier splines (default).
    Spline,
    /// Straight-edge Douglas-Peucker polygons.
    Polygon,
    /// Exact pixel-lattice outlines.
    Pixel,
}

/// Optional tracing configuration overrides.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct TraceOptions {
    /// High-level preset: `logo` (default), `illustration`, or `photo`.
    #[serde(default)]
    pub preset: TracePreset,
    /// Color or binary mode (default `color`).
    #[serde(default)]
    pub mode: TraceMode,
    /// Optional curve-fitting override (`spline`, `polygon`, `pixel`).
    #[serde(default)]
    pub fit_mode: Option<TraceFitMode>,
    /// Maximum palette colors in color mode (e.g. `8` for logos, `24` for illustrations).
    #[serde(default)]
    pub max_colors: Option<usize>,
    /// Speckle filter side length in px (regions smaller than `s*s` px are dropped).
    #[serde(default)]
    pub filter_speckle: Option<usize>,
    /// Significant bits per RGB channel (`1..=8`).
    #[serde(default)]
    pub color_precision: Option<i32>,
    /// Curve simplification tolerance in px (e.g. `1.5`; `0.0` disables).
    #[serde(default)]
    pub simplify: Option<f64>,
    /// Corner detection angle threshold in degrees.
    #[serde(default)]
    pub corner_threshold: Option<i32>,
    /// Binary threshold (`0..=255`) when `mode: "binary"` and `binary_adaptive` is false.
    #[serde(default)]
    pub binary_threshold: Option<u8>,
    /// Use Bradley-Roth adaptive thresholding in binary mode.
    #[serde(default)]
    pub binary_adaptive: Option<bool>,
    /// Use gapless mosaic cutout compositing instead of stacked painter layers.
    #[serde(default)]
    pub cutout: Option<bool>,
    /// Cap longest input edge before tracing (default `1024` px) to keep tracing fast and compact.
    #[serde(default)]
    pub max_input_edge: Option<u32>,
}

/// Arguments for the `svg_trace` runtime tool.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SvgTraceArgs {
    /// Absolute path to the input raster image (PNG, JPEG, WebP, GIF, ICO).
    pub image_path: PathBuf,
    /// Tracing preset, mode, and tuning options.
    #[serde(default)]
    pub options: TraceOptions,
    /// Optional output file stem.
    #[serde(default)]
    pub name: Option<String>,
}

/// Output of [`trace_raster_to_svg`].
#[derive(Clone, Debug)]
pub struct TraceOutcome {
    /// Traced and simplified SVG markup.
    pub svg: String,
    /// Side-by-side comparison PNG (left: original, right: traced SVG rendered by resvg).
    pub comparison_png: Vec<u8>,
    /// Comparison image dimensions `[width, height]`.
    pub comparison_size: [u32; 2],
    /// Input raster dimensions used for tracing `[width, height]`.
    pub traced_size: [u32; 2],
    /// Number of `<path>` elements in the traced SVG.
    pub path_count: usize,
    /// Grayscale MSSIM similarity between original and traced render.
    pub ssim: f64,
    /// RGB RMS similarity between original and traced render.
    pub rms_similarity: f64,
}

/// Vectorize raster image bytes to SVG using `vtracer` and build a side-by-side comparison PNG.
pub fn trace_raster_to_svg(
    image_bytes: &[u8],
    opts: &TraceOptions,
) -> anyhow::Result<TraceOutcome> {
    let decoded = image::load_from_memory(image_bytes)
        .context("decode input raster image")?
        .to_rgba8();

    let max_edge = opts.max_input_edge.unwrap_or(1024).clamp(32, 2048);
    let working = if decoded.width().max(decoded.height()) > max_edge {
        let scale = max_edge as f32 / decoded.width().max(decoded.height()) as f32;
        let nw = (decoded.width() as f32 * scale).round().max(1.0) as u32;
        let nh = (decoded.height() as f32 * scale).round().max(1.0) as u32;
        image::imageops::resize(&decoded, nw, nh, image::imageops::FilterType::Lanczos3)
    } else {
        decoded
    };

    let (w, h) = (working.width(), working.height());
    let color_img = ColorImage {
        pixels: working.as_raw().clone(),
        width: w as usize,
        height: h as usize,
    };

    let mut cfg = match opts.preset {
        TracePreset::Logo => {
            let mut c = Config::from_preset(Preset::Poster);
            c.color_precision = 6;
            c.filter_speckle = 4;
            c.max_colors = Some(8);
            c.simplify = Some(1.5);
            c.optimize = 2;
            c
        }
        TracePreset::Illustration => {
            let mut c = Config::from_preset(Preset::Poster);
            c.max_colors = Some(24);
            c.simplify = Some(1.2);
            c.optimize = 2;
            c
        }
        TracePreset::Photo => {
            let mut c = Config::from_preset(Preset::Photo);
            c.simplify = Some(2.0);
            c.optimize = 2;
            c
        }
    };

    match opts.mode {
        TraceMode::Color => {
            cfg.clustering = Clustering::ColorCluster;
        }
        TraceMode::Binary => {
            cfg.clustering = Clustering::Binary;
            cfg.max_colors = None;
            if let Some(t) = opts.binary_threshold {
                cfg.binary_threshold = t;
            }
            if let Some(ad) = opts.binary_adaptive {
                cfg.binary_adaptive = ad;
            }
        }
    }

    if let Some(fm) = opts.fit_mode {
        cfg.mode = match fm {
            TraceFitMode::Spline => FitMode::Spline,
            TraceFitMode::Polygon => FitMode::Polygon,
            TraceFitMode::Pixel => FitMode::Pixel,
        };
    }
    if let Some(mc) = opts.max_colors {
        cfg.max_colors = Some(mc.clamp(2, 256));
    }
    if let Some(fs) = opts.filter_speckle {
        cfg.filter_speckle = fs;
    }
    if let Some(cp) = opts.color_precision {
        cfg.color_precision = cp.clamp(1, 8);
    }
    if let Some(ct) = opts.corner_threshold {
        cfg.corner_threshold = ct.clamp(1, 180);
    }
    if let Some(simp) = opts.simplify {
        cfg.simplify = if simp <= 0.0 { None } else { Some(simp) };
    }
    if let Some(cutout) = opts.cutout {
        cfg.hierarchical = if cutout {
            Hierarchical::Cutout
        } else {
            Hierarchical::Stacked
        };
    }

    let pipeline = cfg
        .build()
        .map_err(|e| anyhow!("vtracer config invalid: {e}"))?;
    let svg = pipeline
        .to_svg(&color_img)
        .map_err(|e| anyhow!("vtracer vectorization failed: {e}"))?;

    let path_count = svg.matches("<path").count();

    // Render traced SVG back at matching dimensions for comparison & similarity scoring.
    let tree = parse_svg_tree(svg.as_bytes()).context("re-parse traced svg")?;
    let rendered_pixmap = render_tree_fit(&tree, w, h, None)?;
    let rendered = pixmap_to_rgba_image(&rendered_pixmap);

    // Flatten both onto white for SSIM / RMS comparison.
    let orig_rgb = flatten_on_white(&working);
    let traced_rgb = flatten_on_white(&rendered);
    let orig_luma = image::DynamicImage::ImageRgb8(orig_rgb.clone()).to_luma8();
    let traced_luma = image::DynamicImage::ImageRgb8(traced_rgb.clone()).to_luma8();

    let ssim = if w >= 8 && h >= 8 {
        image_compare::gray_similarity_structure(&Algorithm::MSSIMSimple, &orig_luma, &traced_luma)
            .map(|r| (r.score * 10000.0).round() / 10000.0)
            .unwrap_or(0.0)
    } else {
        1.0
    };
    let rms_similarity = image_compare::rgb_similarity_structure(
        &Algorithm::RootMeanSquared,
        &orig_rgb,
        &traced_rgb,
    )
    .map(|r| (r.score * 10000.0).round() / 10000.0)
    .unwrap_or(0.0);

    // Compose side-by-side comparison PNG (cap each panel to <= 640px wide so total <= 1340px).
    let panel_scale = (640.0 / w.max(h) as f32).min(1.0);
    let pw = (w as f32 * panel_scale).round().max(1.0) as u32;
    let ph = (h as f32 * panel_scale).round().max(1.0) as u32;
    let left = if pw != w || ph != h {
        image::imageops::resize(&working, pw, ph, image::imageops::FilterType::Lanczos3)
    } else {
        working
    };
    let right = if pw != w || ph != h {
        image::imageops::resize(&rendered, pw, ph, image::imageops::FilterType::Lanczos3)
    } else {
        rendered
    };

    let pad = 16u32;
    let gap = 16u32;
    let total_w = pad * 2 + pw * 2 + gap;
    let total_h = pad * 2 + ph;
    let mut sheet = ImageBuffer::from_pixel(total_w, total_h, Rgba([242, 244, 247, 255]));
    blit_on_checker(&mut sheet, &left, pad, pad);
    blit_on_checker(&mut sheet, &right, pad + pw + gap, pad);

    let mut comparison_png = Vec::new();
    {
        let mut cursor = std::io::Cursor::new(&mut comparison_png);
        sheet
            .write_to(&mut cursor, image::ImageFormat::Png)
            .context("encode comparison png")?;
    }

    Ok(TraceOutcome {
        svg,
        comparison_png,
        comparison_size: [total_w, total_h],
        traced_size: [w, h],
        path_count,
        ssim,
        rms_similarity,
    })
}

fn flatten_on_white(img: &RgbaImage) -> image::RgbImage {
    let mut out = image::RgbImage::new(img.width(), img.height());
    for (dst, src) in out.pixels_mut().zip(img.pixels()) {
        let a = src[3] as f32 / 255.0;
        let inv = 1.0 - a;
        *dst = image::Rgb([
            (src[0] as f32 * a + 255.0 * inv).round().clamp(0.0, 255.0) as u8,
            (src[1] as f32 * a + 255.0 * inv).round().clamp(0.0, 255.0) as u8,
            (src[2] as f32 * a + 255.0 * inv).round().clamp(0.0, 255.0) as u8,
        ]);
    }
    out
}

fn blit_on_checker(dst: &mut RgbaImage, src: &RgbaImage, ox: u32, oy: u32) {
    let (w, h) = (src.width(), src.height());
    for y in 0..h {
        for x in 0..w {
            let bg = if ((x / 8) + (y / 8)).is_multiple_of(2) {
                [255.0, 255.0, 255.0]
            } else {
                [232.0, 235.0, 240.0]
            };
            let px = src.get_pixel(x, y);
            let a = px[3] as f32 / 255.0;
            let inv = 1.0 - a;
            let r = (px[0] as f32 * a + bg[0] * inv).round().clamp(0.0, 255.0) as u8;
            let g = (px[1] as f32 * a + bg[1] * inv).round().clamp(0.0, 255.0) as u8;
            let b = (px[2] as f32 * a + bg[2] * inv).round().clamp(0.0, 255.0) as u8;
            dst.put_pixel(ox + x, oy + y, Rgba([r, g, b, 255]));
        }
    }
}

/// The `svg_trace` runtime tool.
pub struct SvgTraceTool;

#[async_trait::async_trait]
impl Tool for SvgTraceTool {
    const NAME: &'static str = "svg_trace";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = false;
    const CONSUMES_SECRETS: bool = false;
    type Args = SvgTraceArgs;

    fn description(&self) -> String {
        "Vectorize a raster image (PNG, JPEG, WebP, GIF, ICO) into a simplified SVG using vtracer \
         with `color` or `binary` modes and `logo`, `illustration`, or `photo` presets. Writes the \
         `.svg` and a side-by-side comparison PNG (original left, traced right) with SSIM/RMS \
         scores, attaching the comparison PNG for visual inspection."
            .to_owned()
    }

    async fn call(&self, args: SvgTraceArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let bytes = match load_raster_bytes(&args.image_path, "svg_trace").await {
            Ok(b) => b,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        let opts = args.options;
        let outcome = tokio::task::spawn_blocking(move || trace_raster_to_svg(&bytes, &opts))
            .await
            .context("svg_trace worker failed")?;

        let outcome = match outcome {
            Ok(o) => o,
            Err(e) => return Ok(ToolOutput::err(format!("svg_trace: {e:#}"))),
        };

        let out_dir = session_out_dir(&cx);
        let fallback_name = args
            .image_path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| format!("{s}-traced"));
        let stem = pick_stem(
            args.name.as_deref().or(fallback_name.as_deref()),
            outcome.svg.as_bytes(),
            "trace",
        );
        let unique = unique_stem(&out_dir, &stem, &["svg", "png"]).await;
        let svg_path = out_dir.join(format!("{unique}.svg"));
        let cmp_path = out_dir.join(format!("{unique}.compare.png"));

        write_atomic(&svg_path, outcome.svg.as_bytes()).await?;
        write_atomic(&cmp_path, &outcome.comparison_png).await?;

        let structured = serde_json::json!({
            "svg_path": svg_path.display().to_string(),
            "comparison_path": cmp_path.display().to_string(),
            "bytes": outcome.svg.len(),
            "path_count": outcome.path_count,
            "traced_size": outcome.traced_size,
            "comparison_size": outcome.comparison_size,
            "ssim": outcome.ssim,
            "rms_similarity": outcome.rms_similarity,
        });

        let summary = format!(
            "svg_trace ok · {} ({} paths, {} bytes) · SSIM {:.4}, RMS {:.4} · comparison {}",
            svg_path.display(),
            outcome.path_count,
            outcome.svg.len(),
            outcome.ssim,
            outcome.rms_similarity,
            cmp_path.display()
        );

        Ok(ToolOutput {
            content: summary,
            is_error: false,
            structured: Some(structured),
            files: vec![cmp_path],
        })
    }
}
