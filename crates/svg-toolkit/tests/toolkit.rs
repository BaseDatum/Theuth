//! End-to-end unit & integration tests for every tool in `svg-toolkit`:
//! `svg_build`, `svg_verify`, `svg_export`, `svg_trace`, `svg_animate`, `svg_frames` (SVG + Lottie CPU),
//! and `image_edit`, plus skill metadata validation.

use std::path::{Path, PathBuf};

use image::{ImageBuffer, Rgba, RgbaImage};
use runtime::SessionId;
use svg_toolkit::animate::{SvgAnimateArgs, SvgAnimateTool};
use svg_toolkit::build::{SvgBuildArgs, SvgBuildTool};
use svg_toolkit::export::{ExportFormat, SvgExportArgs, SvgExportTool};
use svg_toolkit::frames::{SvgFramesArgs, SvgFramesTool};
use svg_toolkit::image_edit::{ImageEditArgs, ImageEditTool};
use svg_toolkit::trace::{SvgTraceArgs, SvgTraceTool};
use svg_toolkit::verify::{SvgVerifyArgs, SvgVerifyTool};
use tempfile::TempDir;
use tools::{Risk, SessionResources, Tool, ToolCx};

fn test_cx(dir: &Path, call_id: &str) -> ToolCx {
    ToolCx {
        session: SessionId::new(),
        call_id: call_id.to_owned(),
        quiet: false,
        resources: SessionResources::durable_arc(dir),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    }
}

#[tokio::test]
async fn svg_build_shapes_booleans_stroke_outline_text_and_palette() {
    assert_eq!(SvgBuildTool::RISK, Risk::ReadOnly);
    const { assert!(!SvgBuildTool::DIRECT) };

    let dir = TempDir::new().unwrap();
    let args: SvgBuildArgs = serde_json::from_value(serde_json::json!({
        "name": "brand-badge",
        "spec": {
            "view_box": [0, 0, 120, 120],
            "palette": {
                "brand": { "l": 0.52, "c": 0.20, "h": 258.0 },
                "surface": "#ffffff",
                "ink": { "l": 0.20, "c": 0.02, "h": 260.0 }
            },
            "contrast_checks": [
                { "fg": "$brand", "bg": "$surface", "label": "brand-on-white" },
                { "fg": "$ink", "bg": "$surface", "label": "ink-on-white" }
            ],
            "gradients": [
                {
                    "kind": "linear",
                    "id": "bg-grad",
                    "x1": 0, "y1": 0, "x2": 1, "y2": 1,
                    "stops": [
                        { "offset": 0.0, "color": "$brand" },
                        { "offset": 1.0, "color": "#1e3a8a" }
                    ]
                }
            ],
            "clip_paths": [
                {
                    "id": "badge-clip",
                    "shapes": [
                        { "kind": "rect", "x": 4, "y": 4, "width": 112, "height": 112, "rx": 20 }
                    ]
                }
            ],
            "elements": [
                {
                    "kind": "rect",
                    "x": 4, "y": 4, "width": 112, "height": 112, "rx": 20,
                    "fill": "url(#bg-grad)"
                },
                {
                    "kind": "boolean",
                    "op": "difference",
                    "fill": "$surface",
                    "clip_path": "badge-clip",
                    "shapes": [
                        { "kind": "circle", "cx": 60, "cy": 48, "r": 26 },
                        { "kind": "star", "cx": 60, "cy": 48, "outer_r": 14, "inner_r": 6, "points": 5 }
                    ]
                },
                {
                    "kind": "arc",
                    "cx": 60, "cy": 48, "rx": 34,
                    "start_angle_deg": -150, "sweep_angle_deg": 120,
                    "stroke": "$surface",
                    "stroke_width": 4,
                    "stroke_linecap": "round",
                    "stroke_to_outline": true
                },
                {
                    "kind": "regular_polygon",
                    "cx": 22, "cy": 22, "r": 6, "sides": 6,
                    "fill": "$surface",
                    "opacity": 0.7
                },
                {
                    "kind": "text",
                    "content": "TH",
                    "x": 60, "y": 102,
                    "font_size": 18,
                    "font_family": "sans-serif",
                    "font_weight": "700",
                    "text_anchor": "middle",
                    "fill": "$surface",
                    "to_outlines": true
                }
            ]
        }
    }))
    .unwrap();

    let out = SvgBuildTool
        .call(args, test_cx(dir.path(), "build-1"))
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.files.len(), 1);
    assert!(out.files[0].is_file());

    let st = out.structured.unwrap();
    let svg_path = PathBuf::from(st["svg_path"].as_str().unwrap());
    let svg_text = std::fs::read_to_string(&svg_path).unwrap();
    assert!(svg_text.contains("<svg"));
    assert!(svg_text.contains("<path"));
    // Text was flattened to outlines (or system fonts unavailable — on macOS Helvetica/sans-serif is present).
    assert!(!svg_text.contains("<text"), "expected outlined text paths");

    // Verify WCAG contrast checks were evaluated.
    let checks = st["contrast_checks"].as_array().unwrap();
    assert_eq!(checks.len(), 2);
    assert!(checks[0]["ratio"].as_f64().unwrap() > 4.5);
    assert_eq!(checks[0]["aa_normal"].as_bool(), Some(true));
    assert!(checks[1]["ratio"].as_f64().unwrap() > 7.0);
    assert_eq!(checks[1]["aaa_normal"].as_bool(), Some(true));

    // Preview PNG decodes cleanly.
    let preview_bytes = std::fs::read(&out.files[0]).unwrap();
    let img = image::load_from_memory(&preview_bytes).unwrap();
    assert!(img.width() >= 120 && img.height() >= 120);
}

#[tokio::test]
async fn svg_verify_contact_sheet_lints_and_compare_to() {
    let dir = TempDir::new().unwrap();

    // Clean 24x24 currentColor icon.
    let clean_icon = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">
  <circle cx="12" cy="12" r="9" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>
  <polyline points="9,12 11,14 15,10" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"##;

    // Render a reference PNG of the exact same icon so compare_to yields SSIM ~ 1.0.
    let tree = svg_toolkit::io::parse_svg_tree(clean_icon.as_bytes()).unwrap();
    let ref_png = svg_toolkit::export::render_svg_png(&tree, 128, 128, None).unwrap();
    let ref_path = dir.path().join("ref.png");
    std::fs::write(&ref_path, &ref_png).unwrap();

    let out = SvgVerifyTool
        .call(
            SvgVerifyArgs {
                svg: Some(clean_icon.to_owned()),
                path: None,
                sizes: None,
                icon: Some(true),
                expect_current_color: Some(true),
                compare_to: Some(ref_path),
                name: Some("clean-check".to_owned()),
            },
            test_cx(dir.path(), "verify-1"),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.files.len(), 1);

    let st = out.structured.unwrap();
    assert_eq!(st["report"]["ok"].as_bool(), Some(true));
    assert_eq!(st["report"]["issues"].as_array().unwrap().len(), 0);
    assert_eq!(st["report"]["path_count"].as_u64(), Some(2));
    assert!(st["comparison"]["ssim"].as_f64().unwrap() > 0.99);
    assert!(st["comparison"]["rms_similarity"].as_f64().unwrap() > 0.99);

    let sheet_img = image::open(&out.files[0]).unwrap();
    assert!(sheet_img.width() > 300 && sheet_img.height() > 350);

    // Dirty SVG triggering every lint rule.
    let dirty_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 24" width="40" height="24">
  <rect x="2" y="2" width="10" height="10" fill="#ff0000" stroke="#00ff00" stroke-width="1"/>
  <line x1="20" y1="2" x2="36" y2="20" stroke="#0000ff" stroke-width="3"/>
  <text x="5" y="18" font-size="10">Raw</text>
  <image href="https://example.com/evil.png" width="10" height="10"/>
</svg>"##;

    let dirty_out = SvgVerifyTool
        .call(
            SvgVerifyArgs {
                svg: Some(dirty_svg.to_owned()),
                path: None,
                sizes: Some(vec![16, 32]),
                icon: Some(true),
                expect_current_color: Some(true),
                compare_to: None,
                name: Some("dirty-check".to_owned()),
            },
            test_cx(dir.path(), "verify-2"),
        )
        .await
        .unwrap();
    assert!(!dirty_out.is_error);
    let dirty_st = dirty_out.structured.unwrap();
    assert_eq!(dirty_st["report"]["ok"].as_bool(), Some(false));
    let codes: Vec<&str> = dirty_st["report"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"unoutlined_text"), "{codes:?}");
    assert!(codes.contains(&"external_href"), "{codes:?}");
    assert!(codes.contains(&"non_square_viewbox"), "{codes:?}");
    assert!(codes.contains(&"inconsistent_stroke_widths"), "{codes:?}");
    assert!(codes.contains(&"hardcoded_color"), "{codes:?}");
}

#[tokio::test]
async fn svg_export_png_ico_icns_pdf_and_packs() {
    let dir = TempDir::new().unwrap();
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64">
  <rect x="4" y="4" width="56" height="56" rx="12" fill="#2563eb"/>
  <circle cx="32" cy="32" r="16" fill="#ffffff"/>
</svg>"##;

    let out = SvgExportTool
        .call(
            SvgExportArgs {
                path: None,
                svg: Some(svg.to_owned()),
                formats: vec![
                    ExportFormat::Png,
                    ExportFormat::Ico,
                    ExportFormat::Icns,
                    ExportFormat::Pdf,
                    ExportFormat::FaviconPack,
                    ExportFormat::AppIconPack,
                ],
                sizes: Some(vec![32, 128]),
                pdf_size_pt: None,
                background: None,
                name: Some("appmark".to_owned()),
            },
            test_cx(dir.path(), "export-1"),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);

    let st = out.structured.unwrap();
    let files = st["files"].as_array().unwrap();
    // 2 PNG + 1 ICO + 1 ICNS + 1 PDF + 9 favicon_pack + 9 app_icon_pack = 23 files.
    assert_eq!(files.len(), 23, "{files:?}");

    let find_path = |fmt: &str| -> PathBuf {
        files
            .iter()
            .find(|f| f["format"].as_str() == Some(fmt))
            .map(|f| PathBuf::from(f["path"].as_str().unwrap()))
            .unwrap_or_else(|| panic!("missing exported format {fmt}"))
    };

    // PNG header
    let png_bytes = std::fs::read(find_path("png")).unwrap();
    assert_eq!(&png_bytes[..8], b"\x89PNG\r\n\x1a\n");

    // ICO header (00 00 01 00)
    let ico_bytes = std::fs::read(find_path("ico")).unwrap();
    assert_eq!(&ico_bytes[..4], &[0, 0, 1, 0]);

    // ICNS header ("icns")
    let icns_bytes = std::fs::read(find_path("icns")).unwrap();
    assert_eq!(&icns_bytes[..4], b"icns");

    // PDF header ("%PDF-")
    let pdf_bytes = std::fs::read(find_path("pdf")).unwrap();
    assert!(pdf_bytes.starts_with(b"%PDF-"));

    // Webmanifest valid JSON
    let manifest_text = std::fs::read_to_string(find_path("webmanifest")).unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&manifest_text).unwrap();
    assert_eq!(manifest["icons"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn svg_trace_color_and_binary_modes() {
    let dir = TempDir::new().unwrap();

    // Synthesize a crisp 128x128 two-color geometric logo PNG.
    let mut img: RgbaImage = ImageBuffer::from_pixel(128, 128, Rgba([255u8, 255, 255, 255]));
    for y in 24..104 {
        for x in 24..104 {
            let dx = x as f32 - 64.0;
            let dy = y as f32 - 64.0;
            if dx * dx + dy * dy <= 36.0 * 36.0 {
                img.put_pixel(x, y, Rgba([37, 99, 235, 255]));
            }
        }
    }
    let src_png = dir.path().join("logo.png");
    img.save(&src_png).unwrap();

    // Color logo preset
    let out = SvgTraceTool
        .call(
            serde_json::from_value::<SvgTraceArgs>(serde_json::json!({
                "image_path": src_png.display().to_string(),
                "options": {
                    "preset": "logo",
                    "mode": "color",
                    "max_colors": 4,
                    "simplify": 1.5
                }
            }))
            .unwrap(),
            test_cx(dir.path(), "trace-1"),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.files.len(), 1);

    let st = out.structured.unwrap();
    let svg_text = std::fs::read_to_string(st["svg_path"].as_str().unwrap()).unwrap();
    assert!(svg_text.contains("<svg"));
    assert!(svg_text.contains("<path"));
    assert!(st["path_count"].as_u64().unwrap() >= 1);
    assert!(st["ssim"].as_f64().unwrap() > 0.85, "ssim={}", st["ssim"]);

    // Binary mode
    let bin_out = SvgTraceTool
        .call(
            serde_json::from_value::<SvgTraceArgs>(serde_json::json!({
                "image_path": src_png.display().to_string(),
                "options": {
                    "preset": "logo",
                    "mode": "binary",
                    "binary_threshold": 160
                }
            }))
            .unwrap(),
            test_cx(dir.path(), "trace-2"),
        )
        .await
        .unwrap();
    assert!(!bin_out.is_error, "{}", bin_out.content);
    let bin_st = bin_out.structured.unwrap();
    assert!(bin_st["path_count"].as_u64().unwrap() >= 1);
}

#[tokio::test]
async fn svg_animate_and_svg_frames_for_svg_and_lottie_cpu() {
    let dir = TempDir::new().unwrap();

    // 1. Animate an SVG with CSS draw_on + stagger + rotate.
    let base_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64">
  <circle id="ring" cx="32" cy="32" r="22" fill="none" stroke="#2563eb" stroke-width="4"/>
  <path id="bar1" d="M 20 32 L 44 32" fill="none" stroke="#10b981" stroke-width="4" stroke-linecap="round"/>
  <path id="bar2" d="M 32 20 L 32 44" fill="none" stroke="#10b981" stroke-width="4" stroke-linecap="round"/>
</svg>"##;

    let anim_out = SvgAnimateTool
        .call(
            serde_json::from_value::<SvgAnimateArgs>(serde_json::json!({
                "svg": base_svg,
                "name": "spinner",
                "spec": {
                    "mode": "css",
                    "tracks": [
                        {
                            "target": "#ring",
                            "kind": "draw_on",
                            "duration_ms": 800,
                            "easing": "ease-out",
                            "iterations": 1
                        },
                        {
                            "target": "path",
                            "kind": "fade",
                            "from": 0.1,
                            "to": 1.0,
                            "duration_ms": 500,
                            "stagger_ms": 150,
                            "iterations": 1
                        }
                    ]
                }
            }))
            .unwrap(),
            test_cx(dir.path(), "anim-1"),
        )
        .await
        .unwrap();
    assert!(!anim_out.is_error, "{}", anim_out.content);
    let anim_st = anim_out.structured.unwrap();
    assert_eq!(anim_st["bound_count"].as_u64(), Some(3));
    let anim_svg_path = PathBuf::from(anim_st["svg_path"].as_str().unwrap());
    let anim_svg_text = std::fs::read_to_string(&anim_svg_path).unwrap();
    assert!(anim_svg_text.contains("@keyframes"));
    assert!(anim_svg_text.contains("stroke-dasharray"));
    assert!(anim_svg_text.contains("theuth-anim-spec"));

    // 2. SMIL path_morph between two compatible 4-point closed paths.
    let morph_base = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40" width="40" height="40">
  <path id="blob" d="M 6 6 L 34 6 L 34 34 L 6 34 Z" fill="#f59e0b"/>
</svg>"##;
    let morph_out = SvgAnimateTool
        .call(
            serde_json::from_value::<SvgAnimateArgs>(serde_json::json!({
                "svg": morph_base,
                "name": "morph-smil",
                "spec": {
                    "mode": "smil",
                    "tracks": [
                        {
                            "target": "#blob",
                            "kind": "path_morph",
                            "paths": [
                                "M 6 6 L 34 6 L 34 34 L 6 34 Z",
                                "M 20 2 L 38 20 L 20 38 L 2 20 Z"
                            ],
                            "duration_ms": 600,
                            "iterations": 1
                        }
                    ]
                }
            }))
            .unwrap(),
            test_cx(dir.path(), "anim-2"),
        )
        .await
        .unwrap();
    assert!(!morph_out.is_error, "{}", morph_out.content);
    let morph_svg =
        std::fs::read_to_string(morph_out.structured.unwrap()["svg_path"].as_str().unwrap())
            .unwrap();
    assert!(morph_svg.contains(r#"<animate attributeName="d""#));

    // Incompatible path_morph is rejected cleanly.
    let bad_morph = SvgAnimateTool
        .call(
            serde_json::from_value::<SvgAnimateArgs>(serde_json::json!({
                "svg": morph_base,
                "spec": {
                    "mode": "smil",
                    "tracks": [
                        {
                            "target": "#blob",
                            "kind": "path_morph",
                            "paths": [
                                "M 0 0 L 10 0 Z",
                                "M 0 0 L 10 0 L 10 10 L 0 10 Z"
                            ]
                        }
                    ]
                }
            }))
            .unwrap(),
            test_cx(dir.path(), "anim-bad"),
        )
        .await
        .unwrap();
    assert!(bad_morph.is_error);

    // 3. Render 6 frames + GIF + filmstrip of the animated SVG.
    let frames_out = SvgFramesTool
        .call(
            SvgFramesArgs {
                svg: None,
                path: Some(anim_svg_path),
                lottie_json: None,
                lottie_path: None,
                frames: Some(6),
                duration_ms: None,
                size: Some(128),
                fps: Some(10),
                write_pngs: Some(true),
                write_gif: Some(true),
                write_filmstrip: Some(true),
                background: None,
                name: Some("spinner-frames".to_owned()),
            },
            test_cx(dir.path(), "frames-svg"),
        )
        .await
        .unwrap();
    assert!(!frames_out.is_error, "{}", frames_out.content);
    let fst = frames_out.structured.unwrap();
    assert_eq!(fst["frame_count"].as_u64(), Some(6));
    let frame_paths: Vec<String> = serde_json::from_value(fst["frame_paths"].clone()).unwrap();
    assert_eq!(frame_paths.len(), 6);
    let f0 = std::fs::read(&frame_paths[0]).unwrap();
    let f5 = std::fs::read(&frame_paths[5]).unwrap();
    assert_ne!(f0, f5, "animated SVG frames must evolve over time");

    let gif_bytes = std::fs::read(fst["gif_path"].as_str().unwrap()).unwrap();
    assert!(gif_bytes.starts_with(b"GIF89a") || gif_bytes.starts_with(b"GIF87a"));
    assert_eq!(frames_out.files.len(), 1);
    let strip = image::open(&frames_out.files[0]).unwrap();
    assert!(strip.width() >= 4 * 128);

    // 4. Headless CPU Lottie validation & frame rendering via velato + vello_cpu.
    let lottie_json = serde_json::json!({
        "v": "5.7.4",
        "fr": 30,
        "ip": 0,
        "op": 30,
        "w": 100,
        "h": 100,
        "nm": "sliding-box",
        "ddd": 0,
        "assets": [],
        "layers": [
            {
                "ddd": 0,
                "ind": 1,
                "ty": 4,
                "nm": "Square",
                "sr": 1,
                "ks": {
                    "o": { "a": 0, "k": 100 },
                    "r": { "a": 0, "k": 0 },
                    "p": {
                        "a": 1,
                        "k": [
                            { "t": 0, "s": [25, 50, 0], "e": [75, 50, 0] },
                            { "t": 30, "s": [75, 50, 0] }
                        ]
                    },
                    "a": { "a": 0, "k": [0, 0, 0] },
                    "s": { "a": 0, "k": [100, 100, 100] }
                },
                "ao": 0,
                "shapes": [
                    {
                        "ty": "gr",
                        "nm": "RectGroup",
                        "it": [
                            {
                                "ty": "rc",
                                "d": 1,
                                "s": { "a": 0, "k": [30, 30] },
                                "p": { "a": 0, "k": [0, 0] },
                                "r": { "a": 0, "k": 4 }
                            },
                            {
                                "ty": "fl",
                                "c": { "a": 0, "k": [0.15, 0.39, 0.92, 1] },
                                "o": { "a": 0, "k": 100 }
                            },
                            {
                                "ty": "tr",
                                "p": { "a": 0, "k": [0, 0] },
                                "a": { "a": 0, "k": [0, 0] },
                                "s": { "a": 0, "k": [100, 100] },
                                "r": { "a": 0, "k": 0 },
                                "o": { "a": 0, "k": 100 }
                            }
                        ]
                    }
                ],
                "ip": 0,
                "op": 30,
                "st": 0
            }
        ]
    })
    .to_string();

    let lottie_out = SvgFramesTool
        .call(
            SvgFramesArgs {
                svg: None,
                path: None,
                lottie_json: Some(lottie_json),
                lottie_path: None,
                frames: Some(4),
                duration_ms: None,
                size: Some(100),
                fps: Some(12),
                write_pngs: Some(true),
                write_gif: Some(true),
                write_filmstrip: Some(true),
                background: Some("#ffffff".to_owned()),
                name: Some("lottie-test".to_owned()),
            },
            test_cx(dir.path(), "frames-lottie"),
        )
        .await
        .unwrap();
    assert!(!lottie_out.is_error, "{}", lottie_out.content);
    let lst = lottie_out.structured.unwrap();
    assert_eq!(lst["source_kind"].as_str(), Some("lottie"));
    assert_eq!(lst["lottie"]["width"].as_u64(), Some(100));
    assert_eq!(lst["lottie"]["layer_count"].as_u64(), Some(1));
    let lframes: Vec<String> = serde_json::from_value(lst["frame_paths"].clone()).unwrap();
    assert_eq!(lframes.len(), 4);
    let lf0 = std::fs::read(&lframes[0]).unwrap();
    let lf3 = std::fs::read(&lframes[3]).unwrap();
    assert_ne!(lf0, lf3, "Lottie CPU frames should reflect motion");
}

#[tokio::test]
async fn image_edit_pipeline_composite_grid_palette_and_formats() {
    let dir = TempDir::new().unwrap();

    // Base 64x64 image: white background with a red center square.
    let mut base: RgbaImage = ImageBuffer::from_pixel(64, 64, Rgba([255u8, 255, 255, 255]));
    for y in 16..48 {
        for x in 16..48 {
            base.put_pixel(x, y, Rgba([220, 38, 38, 255]));
        }
    }
    let base_path = dir.path().join("base.png");
    base.save(&base_path).unwrap();

    // Small 16x16 blue badge overlay.
    let badge: RgbaImage = ImageBuffer::from_pixel(16, 16, Rgba([37u8, 99, 235, 255]));
    let badge_path = dir.path().join("badge.png");
    badge.save(&badge_path).unwrap();

    // Pipeline: remove white bg → crop → pad → rotate 90 → flip → composite → resize → palette → PNG.
    let out = ImageEditTool
        .call(
            serde_json::from_value::<ImageEditArgs>(serde_json::json!({
                "path": base_path.display().to_string(),
                "ops": [
                    { "op": "remove_background", "tolerance": 20.0, "feather": 4.0, "contiguous": true },
                    { "op": "crop", "x": 8, "y": 8, "width": 48, "height": 48 },
                    { "op": "pad", "all": 8, "color": "transparent" },
                    { "op": "rotate", "degrees": 90 },
                    { "op": "flip", "direction": "horizontal" },
                    { "op": "composite", "overlay_path": badge_path.display().to_string(), "x": 4, "y": 4, "opacity": 0.9 },
                    { "op": "resize", "width": 128, "preserve_aspect": true },
                    { "op": "palette", "count": 4 }
                ],
                "format": "png",
                "name": "edited-png"
            }))
            .unwrap(),
            test_cx(dir.path(), "img-1"),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let st = out.structured.unwrap();
    assert_eq!(st["width"].as_u64(), Some(128));
    assert_eq!(st["height"].as_u64(), Some(128));
    let pal = st["palette"].as_array().unwrap();
    assert!(pal.len() >= 2, "expected red + blue in palette: {pal:?}");

    // Corner pixel (0, 0) should be transparent after background removal + transparent pad.
    let edited = image::open(st["path"].as_str().unwrap())
        .unwrap()
        .to_rgba8();
    assert_eq!(edited.get_pixel(0, 0)[3], 0);

    // Format conversions: JPEG, WebP, ICO.
    for (fmt, magic) in [
        ("jpeg", &[0xFFu8, 0xD8, 0xFF][..]),
        ("webp", b"RIFF"),
        ("ico", &[0u8, 0, 1, 0][..]),
    ] {
        let conv = ImageEditTool
            .call(
                serde_json::from_value::<ImageEditArgs>(serde_json::json!({
                    "path": base_path.display().to_string(),
                    "ops": [],
                    "format": fmt,
                    "name": format!("conv-{fmt}")
                }))
                .unwrap(),
                test_cx(dir.path(), &format!("img-{fmt}")),
            )
            .await
            .unwrap();
        assert!(!conv.is_error, "{fmt}: {}", conv.content);
        let bytes = std::fs::read(conv.structured.unwrap()["path"].as_str().unwrap()).unwrap();
        assert!(bytes.starts_with(magic), "{fmt} magic mismatch");
    }

    // Contact sheet / grid of 2 images.
    let grid = ImageEditTool
        .call(
            serde_json::from_value::<ImageEditArgs>(serde_json::json!({
                "ops": [
                    {
                        "op": "contact_sheet",
                        "paths": [base_path.display().to_string(), badge_path.display().to_string()],
                        "columns": 2,
                        "cell_size": 64,
                        "padding": 8
                    }
                ],
                "format": "png",
                "name": "grid-test"
            }))
            .unwrap(),
            test_cx(dir.path(), "img-grid"),
        )
        .await
        .unwrap();
    assert!(!grid.is_error, "{}", grid.content);
    let gst = grid.structured.unwrap();
    assert_eq!(gst["width"].as_u64(), Some(8 + 2 * (64 + 8)));
    assert_eq!(gst["height"].as_u64(), Some(8 + (64 + 8)));
}

#[test]
fn bundled_svg_craft_skill_has_frontmatter_and_all_tools() {
    let skill = svg_toolkit::SVG_CRAFT_SKILL;
    assert!(skill.starts_with("---\nname: svg-craft\n"));
    for tool in [
        "svg_build",
        "svg_verify",
        "svg_export",
        "svg_trace",
        "svg_animate",
        "svg_frames",
        "image_edit",
        "currentColor",
        "24×24",
    ] {
        assert!(skill.contains(tool), "skill missing '{tool}'");
    }
}
