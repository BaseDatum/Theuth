//! Visual and structural verification for SVGs (`svg_verify`):
//! - Renders a contact sheet at 16, 24, 32, 64, and 128 px on light, dark, and checkerboard
//!   backgrounds using `resvg`.
//! - Runs structural lints via `roxmltree` + `svgtypes`.
//! - Optionally compares against a reference image using `image-compare` (SSIM + RMS).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, anyhow};
use image::{ImageBuffer, Rgba, RgbaImage};
use image_compare::Algorithm;
use resvg::tiny_skia::Pixmap;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::io::{
    load_raster_bytes, load_svg_input, parse_svg_tree, pick_stem, pixmap_to_rgba_image,
    render_tree_fit, session_out_dir, unique_stem, write_atomic,
};

/// Default contact-sheet preview sizes in pixels.
pub const DEFAULT_VERIFY_SIZES: [u32; 5] = [16, 24, 32, 64, 128];

/// Arguments for the `svg_verify` runtime tool.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SvgVerifyArgs {
    /// Inline SVG markup (mutually exclusive with `path`).
    #[serde(default)]
    pub svg: Option<String>,
    /// Absolute path to an `.svg` file (mutually exclusive with `svg`).
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Sizes in pixels to render on the contact sheet (default `[16, 24, 32, 64, 128]`).
    #[serde(default)]
    pub sizes: Option<Vec<u32>>,
    /// When `true`, enforce icon discipline checks (square viewBox, consistent strokes).
    #[serde(default)]
    pub icon: Option<bool>,
    /// When `true`, lint against hard-coded colors where `currentColor` is expected.
    #[serde(default)]
    pub expect_current_color: Option<bool>,
    /// Optional absolute path to a reference PNG/JPEG/WebP/SVG image to compare against (SSIM + RMS).
    #[serde(default)]
    pub compare_to: Option<PathBuf>,
    /// Optional output file stem for the contact sheet PNG.
    #[serde(default)]
    pub name: Option<String>,
}

/// Severity of a lint finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LintSeverity {
    /// Hard issue that breaks portability, safety, or spec compliance.
    Error,
    /// Advisory craft or consistency warning.
    Warning,
}

/// A single lint finding from `svg_verify`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct LintIssue {
    /// Machine-readable lint rule code.
    pub code: String,
    /// Severity level.
    pub severity: LintSeverity,
    /// Human-readable description and suggested fix.
    pub message: String,
}

/// Structured lint report returned by `svg_verify`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SvgLintReport {
    /// `true` when there are zero `error`-severity issues.
    pub ok: bool,
    /// Parsed `viewBox` `[x, y, w, h]`, if declared.
    pub view_box: Option<[f64; 4]>,
    /// Rendered intrinsic SVG size `[width, height]`.
    pub size: [f32; 2],
    /// Number of `<path>` elements (plus basic shapes).
    pub path_count: usize,
    /// Total XML element count.
    pub element_count: usize,
    /// Byte size of the SVG markup.
    pub file_size_bytes: usize,
    /// Distinct non-zero `stroke-width` values found in the document.
    pub stroke_widths: Vec<String>,
    /// Count of `<text>` / `<tspan>` elements not converted to outlines.
    pub unoutlined_text_count: usize,
    /// External (non-`#`, non-`data:`) `href` / `xlink:href` values detected.
    pub external_hrefs: Vec<String>,
    /// Hard-coded paint colors detected (populated when `expect_current_color` is set).
    pub hardcoded_colors: Vec<String>,
    /// Detailed lint issues.
    pub issues: Vec<LintIssue>,
}

/// Similarity metrics against a reference image (`compare_to`).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ImageCompareReport {
    /// Path to the reference image.
    pub reference_path: String,
    /// Comparison dimensions `[width, height]`.
    pub compared_size: [u32; 2],
    /// Grayscale MSSIM score (`1.0` = identical).
    pub ssim: f64,
    /// RGB RMS similarity score (`1.0` = identical, `0.0` = maximally different).
    pub rms_similarity: f64,
    /// Hybrid RGB similarity score (`image-compare::rgb_hybrid_compare`).
    pub rgb_hybrid: f64,
}

/// Output of [`verify_svg`].
#[derive(Clone, Debug)]
pub struct VerifyOutcome {
    /// Contact sheet PNG bytes.
    pub sheet_png: Vec<u8>,
    /// Contact sheet width in pixels.
    pub sheet_width: u32,
    /// Contact sheet height in pixels.
    pub sheet_height: u32,
    /// Structured lint report.
    pub report: SvgLintReport,
    /// Optional image comparison scores.
    pub comparison: Option<ImageCompareReport>,
}

/// Run lints, render the multi-size/multi-background contact sheet, and optionally compare to a
/// reference image.
pub fn verify_svg(
    svg: &str,
    sizes: &[u32],
    icon: bool,
    expect_current_color: bool,
    compare_ref: Option<(&Path, &[u8])>,
) -> anyhow::Result<VerifyOutcome> {
    let tree = parse_svg_tree(svg.as_bytes())?;
    let intrinsic = [tree.size().width(), tree.size().height()];
    let report = lint_svg(svg, intrinsic, icon, expect_current_color)?;

    let clean_sizes: Vec<u32> = if sizes.is_empty() {
        DEFAULT_VERIFY_SIZES.to_vec()
    } else {
        sizes.iter().map(|s| (*s).clamp(8, 512)).collect()
    };

    let sheet_img = render_contact_sheet(&tree, &clean_sizes)?;
    let sheet_width = sheet_img.width();
    let sheet_height = sheet_img.height();
    let mut sheet_png = Vec::new();
    {
        let mut cursor = std::io::Cursor::new(&mut sheet_png);
        sheet_img
            .write_to(&mut cursor, image::ImageFormat::Png)
            .context("encode contact sheet png")?;
    }

    let comparison = if let Some((ref_path, ref_bytes)) = compare_ref {
        Some(compare_tree_to_reference(&tree, ref_path, ref_bytes)?)
    } else {
        None
    };

    Ok(VerifyOutcome {
        sheet_png,
        sheet_width,
        sheet_height,
        report,
        comparison,
    })
}

/// Run structural and craft lints on raw SVG markup.
pub fn lint_svg(
    svg: &str,
    intrinsic_size: [f32; 2],
    icon: bool,
    expect_current_color: bool,
) -> anyhow::Result<SvgLintReport> {
    let doc = roxmltree::Document::parse(svg).context("parse svg xml")?;
    let root = doc.root_element();

    let view_box = root.attribute("viewBox").and_then(parse_view_box);
    let mut path_count = 0usize;
    let mut element_count = 0usize;
    let mut unoutlined_text_count = 0usize;
    let mut external_hrefs = Vec::new();
    let mut stroke_widths_set: BTreeSet<String> = BTreeSet::new();
    let mut hardcoded_colors_set: BTreeSet<String> = BTreeSet::new();

    for node in doc.descendants().filter(|n| n.is_element()) {
        element_count += 1;
        let tag = node.tag_name().name();
        if matches!(
            tag,
            "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon"
        ) {
            path_count += 1;
        }
        if matches!(tag, "text" | "tspan" | "textPath") {
            unoutlined_text_count += 1;
        }

        // Check href / xlink:href attributes for external links.
        for attr in node.attributes() {
            let name = attr.name();
            let val = attr.value().trim();
            if (name == "href" || name == "xlink:href")
                && !val.is_empty()
                && !val.starts_with('#')
                && !val.starts_with("data:")
            {
                external_hrefs.push(val.to_owned());
            }
            if name == "stroke-width"
                && let Some(norm) = normalize_stroke_width(val)
            {
                stroke_widths_set.insert(norm);
            }
            if expect_current_color
                && matches!(name, "fill" | "stroke" | "stop-color")
                && is_hardcoded_paint(val)
            {
                hardcoded_colors_set.insert(val.to_owned());
            }
            if name == "style" {
                inspect_inline_style(
                    val,
                    expect_current_color,
                    &mut stroke_widths_set,
                    &mut hardcoded_colors_set,
                );
            }
        }
    }

    let mut issues = Vec::new();

    if unoutlined_text_count > 0 {
        issues.push(LintIssue {
            code: "unoutlined_text".to_owned(),
            severity: LintSeverity::Warning,
            message: format!(
                "Found {unoutlined_text_count} <text>/<tspan> element(s) not converted to vector outlines; convert with `to_outlines: true` for font-independent rendering."
            ),
        });
    }

    if !external_hrefs.is_empty() {
        issues.push(LintIssue {
            code: "external_href".to_owned(),
            severity: LintSeverity::Error,
            message: format!(
                "Found {} external href(s) ({}); remote and file hrefs are blocked by resvg and break self-contained SVGs.",
                external_hrefs.len(),
                external_hrefs.join(", ")
            ),
        });
    }

    let effective_vb =
        view_box.unwrap_or([0.0, 0.0, intrinsic_size[0] as f64, intrinsic_size[1] as f64]);
    let inferred_icon =
        icon || (effective_vb[2].max(effective_vb[3]) <= 64.0 && expect_current_color);
    if inferred_icon {
        let ratio = (effective_vb[2] / effective_vb[3].max(1e-6) - 1.0).abs();
        if ratio > 0.01 {
            issues.push(LintIssue {
                code: "non_square_viewbox".to_owned(),
                severity: LintSeverity::Warning,
                message: format!(
                    "Icon viewBox is non-square ({:.2}x{:.2}); icons should use a square grid (e.g. 0 0 24 24).",
                    effective_vb[2], effective_vb[3]
                ),
            });
        }
    }

    let stroke_widths: Vec<String> = stroke_widths_set.into_iter().collect();
    if stroke_widths.len() > 1 {
        issues.push(LintIssue {
            code: "inconsistent_stroke_widths".to_owned(),
            severity: LintSeverity::Warning,
            message: format!(
                "Found {} distinct stroke widths ({}); keep a uniform stroke width (e.g. 2 px on a 24x24 grid) for visual harmony.",
                stroke_widths.len(),
                stroke_widths.join(", ")
            ),
        });
    }

    let hardcoded_colors: Vec<String> = hardcoded_colors_set.into_iter().collect();
    if expect_current_color && !hardcoded_colors.is_empty() {
        issues.push(LintIssue {
            code: "hardcoded_color".to_owned(),
            severity: LintSeverity::Warning,
            message: format!(
                "Expected `currentColor` but found hard-coded paint color(s): {}.",
                hardcoded_colors.join(", ")
            ),
        });
    }

    if path_count == 0 && unoutlined_text_count == 0 {
        issues.push(LintIssue {
            code: "empty_svg".to_owned(),
            severity: LintSeverity::Error,
            message: "SVG contains no drawable shapes or paths.".to_owned(),
        });
    }

    if svg.len() > 100 * 1024 {
        issues.push(LintIssue {
            code: "large_svg".to_owned(),
            severity: LintSeverity::Warning,
            message: format!(
                "SVG is {} bytes (>100 KB); consider simplifying paths or reducing anchor count.",
                svg.len()
            ),
        });
    }

    let ok = !issues.iter().any(|i| i.severity == LintSeverity::Error);

    Ok(SvgLintReport {
        ok,
        view_box,
        size: intrinsic_size,
        path_count,
        element_count,
        file_size_bytes: svg.len(),
        stroke_widths,
        unoutlined_text_count,
        external_hrefs,
        hardcoded_colors,
        issues,
    })
}

fn parse_view_box(raw: &str) -> Option<[f64; 4]> {
    let nums: Vec<f64> = raw
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f64>().ok())
        .collect();
    if nums.len() == 4 {
        Some([nums[0], nums[1], nums[2], nums[3]])
    } else {
        None
    }
}

fn normalize_stroke_width(val: &str) -> Option<String> {
    let trimmed = val.trim().trim_end_matches("px").trim();
    let v: f64 = trimmed.parse().ok()?;
    if v <= 0.0 {
        return None;
    }
    Some(crate::build::fmt_num(v))
}

fn is_hardcoded_paint(val: &str) -> bool {
    let v = val.trim();
    if v.is_empty()
        || v.eq_ignore_ascii_case("none")
        || v.eq_ignore_ascii_case("transparent")
        || v.eq_ignore_ascii_case("currentcolor")
        || v.eq_ignore_ascii_case("inherit")
        || v.starts_with("url(")
    {
        return false;
    }
    true
}

fn inspect_inline_style(
    style: &str,
    expect_current_color: bool,
    stroke_widths: &mut BTreeSet<String>,
    hardcoded_colors: &mut BTreeSet<String>,
) {
    for decl in style.split(';') {
        if let Some((prop, val)) = decl.split_once(':') {
            let prop = prop.trim();
            let val = val.trim();
            if prop == "stroke-width"
                && let Some(norm) = normalize_stroke_width(val)
            {
                stroke_widths.insert(norm);
            }
            if expect_current_color
                && matches!(prop, "fill" | "stroke" | "stop-color")
                && is_hardcoded_paint(val)
            {
                hardcoded_colors.insert(val.to_owned());
            }
        }
    }
}

/// Render a 3-row (light, dark, checkerboard) × N-column (sizes) contact sheet.
fn render_contact_sheet(tree: &resvg::usvg::Tree, sizes: &[u32]) -> anyhow::Result<RgbaImage> {
    let pad: u32 = 16;
    let gap: u32 = 14;
    let max_size = sizes.iter().copied().max().unwrap_or(128);
    let cell_h = max_size + 16;

    // Each column is at least 36px wide so 16/24px icons have clear visual breathing room.
    let col_widths: Vec<u32> = sizes.iter().map(|&s| (s + 16).max(40)).collect();
    let total_w =
        pad * 2 + col_widths.iter().sum::<u32>() + gap * (sizes.len().saturating_sub(1) as u32);
    let total_h = pad * 2 + cell_h * 3 + gap * 2;

    let mut sheet = ImageBuffer::from_pixel(total_w, total_h, Rgba([244, 245, 247, 255]));

    #[derive(Clone, Copy)]
    enum BgKind {
        Light,
        Dark,
        Checker,
    }
    let rows = [BgKind::Light, BgKind::Dark, BgKind::Checker];

    for (row_idx, bg_kind) in rows.iter().enumerate() {
        let row_y = pad + (row_idx as u32) * (cell_h + gap);
        let mut cur_x = pad;

        for (&sz, &col_w) in sizes.iter().zip(col_widths.iter()) {
            // Paint cell background & 1px border.
            for dy in 0..cell_h {
                for dx in 0..col_w {
                    let is_border = dx == 0 || dy == 0 || dx + 1 == col_w || dy + 1 == cell_h;
                    let px = if is_border {
                        Rgba([196, 200, 208, 255])
                    } else {
                        match bg_kind {
                            BgKind::Light => Rgba([255, 255, 255, 255]),
                            BgKind::Dark => Rgba([18, 20, 26, 255]),
                            BgKind::Checker => {
                                let tile = 8;
                                if ((dx / tile) + (dy / tile)).is_multiple_of(2) {
                                    Rgba([230, 232, 236, 255])
                                } else {
                                    Rgba([202, 206, 214, 255])
                                }
                            }
                        }
                    };
                    sheet.put_pixel(cur_x + dx, row_y + dy, px);
                }
            }

            // Render SVG at exact `sz x sz` and alpha-composite centered inside cell.
            let pixmap: Pixmap = render_tree_fit(tree, sz, sz, None)?;
            let rendered = pixmap_to_rgba_image(&pixmap);
            let off_x = cur_x + (col_w - sz) / 2;
            let off_y = row_y + (cell_h - sz) / 2;
            for y in 0..sz {
                for x in 0..sz {
                    let src = rendered.get_pixel(x, y);
                    if src[3] == 0 {
                        continue;
                    }
                    let dst = sheet.get_pixel(off_x + x, off_y + y);
                    let blended = alpha_over(*dst, *src);
                    sheet.put_pixel(off_x + x, off_y + y, blended);
                }
            }

            cur_x += col_w + gap;
        }
    }

    Ok(sheet)
}

fn alpha_over(dst: Rgba<u8>, src: Rgba<u8>) -> Rgba<u8> {
    let sa = src[3] as f32 / 255.0;
    let inv = 1.0 - sa;
    let r = (src[0] as f32 * sa + dst[0] as f32 * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    let g = (src[1] as f32 * sa + dst[1] as f32 * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    let b = (src[2] as f32 * sa + dst[2] as f32 * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    Rgba([r, g, b, 255])
}

fn flatten_rgba_on_white(img: &RgbaImage) -> image::RgbImage {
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
    rgb
}

fn compare_tree_to_reference(
    tree: &resvg::usvg::Tree,
    ref_path: &Path,
    ref_bytes: &[u8],
) -> anyhow::Result<ImageCompareReport> {
    let is_svg = ref_path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("svg"))
        .unwrap_or(false);

    let ref_rgba: RgbaImage = if is_svg {
        let ref_tree = parse_svg_tree(ref_bytes)?;
        let w = ref_tree.size().width().round().clamp(64.0, 512.0) as u32;
        let h = ref_tree.size().height().round().clamp(64.0, 512.0) as u32;
        pixmap_to_rgba_image(&render_tree_fit(&ref_tree, w, h, None)?)
    } else {
        image::load_from_memory(ref_bytes)
            .context("decode compare_to image")?
            .to_rgba8()
    };

    let (w, h) = (ref_rgba.width().max(8), ref_rgba.height().max(8));
    let ref_rgba = if ref_rgba.width() != w || ref_rgba.height() != h {
        image::imageops::resize(&ref_rgba, w, h, image::imageops::FilterType::Lanczos3)
    } else {
        ref_rgba
    };

    let cand_pixmap = render_tree_fit(tree, w, h, None)?;
    let cand_rgba = pixmap_to_rgba_image(&cand_pixmap);

    let ref_rgb = flatten_rgba_on_white(&ref_rgba);
    let cand_rgb = flatten_rgba_on_white(&cand_rgba);
    let ref_luma = image::DynamicImage::ImageRgb8(ref_rgb.clone()).to_luma8();
    let cand_luma = image::DynamicImage::ImageRgb8(cand_rgb.clone()).to_luma8();

    let ssim =
        image_compare::gray_similarity_structure(&Algorithm::MSSIMSimple, &ref_luma, &cand_luma)
            .map_err(|e| anyhow!("ssim compare failed: {e}"))?
            .score;
    let rms =
        image_compare::rgb_similarity_structure(&Algorithm::RootMeanSquared, &ref_rgb, &cand_rgb)
            .map_err(|e| anyhow!("rms compare failed: {e}"))?
            .score;
    let hybrid = image_compare::rgb_hybrid_compare(&ref_rgb, &cand_rgb)
        .map_err(|e| anyhow!("rgb hybrid compare failed: {e}"))?
        .score;

    Ok(ImageCompareReport {
        reference_path: ref_path.display().to_string(),
        compared_size: [w, h],
        ssim: (ssim * 10000.0).round() / 10000.0,
        rms_similarity: (rms * 10000.0).round() / 10000.0,
        rgb_hybrid: (hybrid * 10000.0).round() / 10000.0,
    })
}

/// The `svg_verify` runtime tool.
pub struct SvgVerifyTool;

#[async_trait::async_trait]
impl Tool for SvgVerifyTool {
    const NAME: &'static str = "svg_verify";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = false;
    const CONSUMES_SECRETS: bool = false;
    type Args = SvgVerifyArgs;

    fn description(&self) -> String {
        "Render a multi-size contact sheet (default 16, 24, 32, 64, 128 px on light, dark, and \
         checkerboard backgrounds) via resvg, run SVG craft & safety lints (unoutlined text, \
         external hrefs, non-square icon viewBox, inconsistent stroke widths, hard-coded colors, \
         path count and byte size), and optionally compute SSIM/RMS similarity against a \
         `compare_to` reference image. Attaches the contact sheet PNG for visual inspection."
            .to_owned()
    }

    async fn call(&self, args: SvgVerifyArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let (svg, src_path) = match load_svg_input(args.svg, args.path, "svg_verify").await {
            Ok(v) => v,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        let compare_loaded: Option<(PathBuf, Vec<u8>)> = if let Some(ref p) = args.compare_to {
            match load_raster_bytes(p, "svg_verify").await {
                Ok(bytes) => Some((p.clone(), bytes)),
                Err(msg) => return Ok(ToolOutput::err(msg)),
            }
        } else {
            None
        };

        let sizes = args.sizes.unwrap_or_else(|| DEFAULT_VERIFY_SIZES.to_vec());
        let icon = args.icon.unwrap_or(false);
        let expect_cc = args.expect_current_color.unwrap_or(false);
        let svg_clone = svg.clone();

        let outcome = tokio::task::spawn_blocking(move || {
            let cmp = compare_loaded
                .as_ref()
                .map(|(p, b)| (p.as_path(), b.as_slice()));
            verify_svg(&svg_clone, &sizes, icon, expect_cc, cmp)
        })
        .await
        .context("svg_verify worker failed")?;

        let outcome = match outcome {
            Ok(o) => o,
            Err(e) => return Ok(ToolOutput::err(format!("svg_verify: {e:#}"))),
        };

        let out_dir = session_out_dir(&cx);
        let fallback_name = src_path
            .as_ref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .map(|s| format!("{s}-verify"));
        let stem = pick_stem(
            args.name.as_deref().or(fallback_name.as_deref()),
            svg.as_bytes(),
            "verify",
        );
        let unique = unique_stem(&out_dir, &stem, &["png"]).await;
        let sheet_path = out_dir.join(format!("{unique}.png"));
        write_atomic(&sheet_path, &outcome.sheet_png).await?;

        let mut structured = serde_json::json!({
            "sheet_path": sheet_path.display().to_string(),
            "sheet_width": outcome.sheet_width,
            "sheet_height": outcome.sheet_height,
            "report": outcome.report,
        });
        if let Some(cmp) = &outcome.comparison {
            structured["comparison"] = serde_json::to_value(cmp)?;
        }

        let cmp_note = outcome
            .comparison
            .as_ref()
            .map(|c| format!(" · SSIM {:.4}, RMS {:.4}", c.ssim, c.rms_similarity))
            .unwrap_or_default();
        let status = if outcome.report.ok { "ok" } else { "issues" };
        let content = format!(
            "svg_verify {status} · {} paths · {} bytes · {} lint(s){cmp_note} · sheet {}",
            outcome.report.path_count,
            outcome.report.file_size_bytes,
            outcome.report.issues.len(),
            sheet_path.display()
        );

        Ok(ToolOutput {
            content,
            is_error: false,
            structured: Some(structured),
            files: vec![sheet_path],
        })
    }
}
