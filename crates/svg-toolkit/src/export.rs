//! Multi-format SVG exporter (`svg_export`): PNGs at requested sizes, multi-resolution `.ico`,
//! Apple `.icns`, true vector `.pdf` via `krilla` + `krilla-svg`, and complete favicon/app-icon packs.

use std::io::Cursor;
use std::path::PathBuf;

use anyhow::{Context as _, anyhow};
use krilla::Document;
use krilla::geom::Size;
use krilla::page::PageSettings;
use krilla_svg::{SurfaceExt as _, SvgSettings};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::io::{
    load_svg_input, parse_svg_tree, pick_stem, pixmap_to_rgba_image, render_tree_fit,
    session_out_dir, unique_stem, write_atomic,
};

/// Export target format for `svg_export`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// Raster PNG(s) at the requested `sizes` (default `[256]`).
    Png,
    /// Multi-resolution Windows/web `.ico` file (`ico` crate).
    Ico,
    /// Multi-resolution macOS `.icns` file (`icns` crate).
    Icns,
    /// True vector PDF (`krilla` + `krilla-svg`).
    Pdf,
    /// Complete web favicon pack (`favicon.ico`, `favicon.svg`, 16/32/180/192/512 PNGs,
    /// `site.webmanifest`, and `head-snippet.html`).
    FaviconPack,
    /// Complete desktop/mobile app icon pack (`.ico`, `.icns`, and 16..1024 PNGs).
    AppIconPack,
}

/// Arguments for the `svg_export` runtime tool.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SvgExportArgs {
    /// Absolute path to an `.svg` file (mutually exclusive with `svg`).
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Inline SVG markup (mutually exclusive with `path`).
    #[serde(default)]
    pub svg: Option<String>,
    /// Target export formats (e.g. `["png", "ico", "icns", "pdf", "favicon_pack"]`).
    pub formats: Vec<ExportFormat>,
    /// Pixel sizes for `png` export (default `[256]`, clamped `8..=4096`).
    #[serde(default)]
    pub sizes: Option<Vec<u32>>,
    /// Optional explicit `[width_pt, height_pt]` for PDF output (defaults to SVG intrinsic size).
    #[serde(default)]
    pub pdf_size_pt: Option<[f32; 2]>,
    /// Optional background hex color for raster exports (defaults to transparent).
    #[serde(default)]
    pub background: Option<String>,
    /// Optional output stem / directory name.
    #[serde(default)]
    pub name: Option<String>,
}

/// Metadata for a single file written by `svg_export`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ExportedFile {
    /// Export format / role label.
    pub format: String,
    /// Absolute path on disk.
    pub path: String,
    /// File size in bytes.
    pub bytes: usize,
    /// Optional pixel size (for PNG outputs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
}

/// Render an SVG tree to PNG bytes at exact `(size, size)` (or aspect-fit square).
pub fn render_svg_png(
    tree: &resvg::usvg::Tree,
    width: u32,
    height: u32,
    bg: Option<[u8; 4]>,
) -> anyhow::Result<Vec<u8>> {
    let pixmap = render_tree_fit(tree, width, height, bg)?;
    pixmap.encode_png().context("encode png")
}

/// Render an SVG tree into a multi-resolution `.ico` byte buffer.
pub fn encode_svg_ico(
    tree: &resvg::usvg::Tree,
    sizes: &[u32],
    bg: Option<[u8; 4]>,
) -> anyhow::Result<Vec<u8>> {
    let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
    for &sz in sizes {
        let sz = sz.clamp(16, 256);
        let pixmap = render_tree_fit(tree, sz, sz, bg)?;
        let rgba = pixmap_to_rgba_image(&pixmap);
        let img = ico::IconImage::from_rgba_data(sz, sz, rgba.into_raw());
        let entry = ico::IconDirEntry::encode(&img)
            .with_context(|| format!("encode ico entry {sz}x{sz}"))?;
        dir.add_entry(entry);
    }
    let mut buf = Vec::new();
    dir.write(&mut buf).context("write ico bytes")?;
    Ok(buf)
}

/// Render an SVG tree into a multi-resolution Apple `.icns` byte buffer.
pub fn encode_svg_icns(
    tree: &resvg::usvg::Tree,
    sizes: &[u32],
    bg: Option<[u8; 4]>,
) -> anyhow::Result<Vec<u8>> {
    let mut family = icns::IconFamily::new();
    for &sz in sizes {
        let icon_type = match sz {
            16 => icns::IconType::RGBA32_16x16,
            32 => icns::IconType::RGBA32_32x32,
            64 => icns::IconType::RGBA32_32x32_2x,
            128 => icns::IconType::RGBA32_128x128,
            256 => icns::IconType::RGBA32_256x256,
            512 => icns::IconType::RGBA32_512x512,
            1024 => icns::IconType::RGBA32_512x512_2x,
            _ => continue,
        };
        let png = render_svg_png(tree, sz, sz, bg)?;
        let img = icns::Image::read_png(Cursor::new(png))
            .with_context(|| format!("decode png for icns {sz}x{sz}"))?;
        family
            .add_icon_with_type(&img, icon_type)
            .with_context(|| format!("add icns icon {sz}x{sz}"))?;
    }
    let mut buf = Vec::new();
    family.write(&mut buf).context("write icns bytes")?;
    Ok(buf)
}

/// Convert a parsed `usvg::Tree` to true vector PDF bytes via `krilla` + `krilla-svg`.
pub fn encode_svg_pdf(
    tree: &resvg::usvg::Tree,
    size_pt: Option<[f32; 2]>,
) -> anyhow::Result<Vec<u8>> {
    let [w, h] = size_pt.unwrap_or_else(|| {
        let s = tree.size();
        [s.width().max(1.0), s.height().max(1.0)]
    });
    let page_size =
        Size::from_wh(w, h).ok_or_else(|| anyhow!("invalid PDF page dimensions {w}x{h}"))?;
    let mut doc = Document::new();
    let mut page = doc.start_page_with(PageSettings::from_wh(w, h).unwrap());
    let mut surface = page.surface();
    let settings = SvgSettings {
        embed_text: false,
        filter_scale: 4.0,
    };
    surface
        .draw_svg(tree, page_size, settings)
        .ok_or_else(|| anyhow!("krilla-svg failed to draw SVG onto PDF surface"))?;
    surface.finish();
    page.finish();
    doc.finish()
        .map_err(|e| anyhow!("krilla PDF finish failed: {e:?}"))
}

/// Compute aspect-preserving target `(width, height)` for a requested long edge `sz`.
fn fit_dimensions(tree: &resvg::usvg::Tree, sz: u32) -> (u32, u32) {
    let s = tree.size();
    let w = s.width().max(1.0);
    let h = s.height().max(1.0);
    if (w - h).abs() / w.max(h) < 0.01 {
        (sz, sz)
    } else if w >= h {
        (sz, ((h / w) * sz as f32).round().max(1.0) as u32)
    } else {
        (((w / h) * sz as f32).round().max(1.0) as u32, sz)
    }
}

/// The `svg_export` runtime tool.
pub struct SvgExportTool;

#[async_trait::async_trait]
impl Tool for SvgExportTool {
    const NAME: &'static str = "svg_export";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = false;
    const CONSUMES_SECRETS: bool = false;
    type Args = SvgExportArgs;

    fn description(&self) -> String {
        "Export an SVG to PNG (at one or more sizes), multi-resolution `.ico`, Apple `.icns`, \
         vector `.pdf` (via krilla-svg), `favicon_pack` (favicon.ico, SVG, 16/32/180/192/512 PNGs, \
         site.webmanifest, head-snippet.html), or `app_icon_pack` (.ico, .icns, 16..1024 PNGs). \
         Writes all outputs under the session artifacts directory."
            .to_owned()
    }

    async fn call(&self, args: SvgExportArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if args.formats.is_empty() {
            return Ok(ToolOutput::err(
                "svg_export: `formats` must contain at least one format",
            ));
        }

        let (svg, src_path) = match load_svg_input(args.svg, args.path, "svg_export").await {
            Ok(v) => v,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        let bg: Option<[u8; 4]> = if let Some(ref bg_str) = args.background {
            match crate::palette_util::parse_rgb(bg_str) {
                Some([r, g, b]) => Some([r, g, b, 255]),
                None => {
                    return Ok(ToolOutput::err(format!(
                        "svg_export: cannot parse background color '{bg_str}'"
                    )));
                }
            }
        } else {
            None
        };

        let out_dir = session_out_dir(&cx);
        let fallback_name = src_path
            .as_ref()
            .and_then(|p| p.file_stem())
            .and_then(|s| s.to_str())
            .map(ToOwned::to_owned);
        let stem = pick_stem(
            args.name.as_deref().or(fallback_name.as_deref()),
            svg.as_bytes(),
            "export",
        );
        let unique = unique_stem(&out_dir, &stem, &["png", "ico", "icns", "pdf"]).await;

        let formats = args.formats;
        let sizes = args
            .sizes
            .unwrap_or_else(|| vec![256])
            .into_iter()
            .map(|s| s.clamp(8, 4096))
            .collect::<Vec<_>>();
        let pdf_size_pt = args.pdf_size_pt;
        let svg_clone = svg.clone();
        let out_dir_clone = out_dir.clone();
        let unique_clone = unique.clone();

        // Perform CPU-heavy rendering & encoding in spawn_blocking, returning (path, bytes, format, size).
        let generated = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<(PathBuf, Vec<u8>, String, Option<u32>)>> {
            let tree = parse_svg_tree(svg_clone.as_bytes())?;
            let mut items = Vec::new();

            for fmt in formats {
                match fmt {
                    ExportFormat::Png => {
                        for &sz in &sizes {
                            let (w, h) = fit_dimensions(&tree, sz);
                            let png = render_svg_png(&tree, w, h, bg)?;
                            let filename = if sizes.len() == 1 {
                                format!("{unique_clone}.png")
                            } else {
                                format!("{unique_clone}-{sz}.png")
                            };
                            items.push((out_dir_clone.join(filename), png, "png".to_owned(), Some(sz)));
                        }
                    }
                    ExportFormat::Ico => {
                        let ico_bytes = encode_svg_ico(&tree, &[16, 32, 48, 64, 128, 256], bg)?;
                        items.push((
                            out_dir_clone.join(format!("{unique_clone}.ico")),
                            ico_bytes,
                            "ico".to_owned(),
                            None,
                        ));
                    }
                    ExportFormat::Icns => {
                        let icns_bytes =
                            encode_svg_icns(&tree, &[16, 32, 64, 128, 256, 512, 1024], bg)?;
                        items.push((
                            out_dir_clone.join(format!("{unique_clone}.icns")),
                            icns_bytes,
                            "icns".to_owned(),
                            None,
                        ));
                    }
                    ExportFormat::Pdf => {
                        let pdf_bytes = encode_svg_pdf(&tree, pdf_size_pt)?;
                        items.push((
                            out_dir_clone.join(format!("{unique_clone}.pdf")),
                            pdf_bytes,
                            "pdf".to_owned(),
                            None,
                        ));
                    }
                    ExportFormat::FaviconPack => {
                        let pack_dir = out_dir_clone.join(format!("{unique_clone}-favicons"));
                        items.push((
                            pack_dir.join("favicon.svg"),
                            svg_clone.as_bytes().to_vec(),
                            "favicon_svg".to_owned(),
                            None,
                        ));
                        items.push((
                            pack_dir.join("favicon.ico"),
                            encode_svg_ico(&tree, &[16, 32, 48], bg)?,
                            "favicon_ico".to_owned(),
                            None,
                        ));
                        for (fname, sz) in [
                            ("favicon-16x16.png", 16u32),
                            ("favicon-32x32.png", 32u32),
                            ("apple-touch-icon.png", 180u32),
                            ("android-chrome-192x192.png", 192u32),
                            ("android-chrome-512x512.png", 512u32),
                        ] {
                            let png = render_svg_png(&tree, sz, sz, bg)?;
                            items.push((pack_dir.join(fname), png, "favicon_png".to_owned(), Some(sz)));
                        }
                        let manifest = serde_json::json!({
                            "name": unique_clone,
                            "short_name": unique_clone,
                            "icons": [
                                { "src": "/android-chrome-192x192.png", "sizes": "192x192", "type": "image/png" },
                                { "src": "/android-chrome-512x512.png", "sizes": "512x512", "type": "image/png" }
                            ],
                            "display": "standalone"
                        });
                        items.push((
                            pack_dir.join("site.webmanifest"),
                            serde_json::to_vec_pretty(&manifest)?,
                            "webmanifest".to_owned(),
                            None,
                        ));
                        let html = r#"<link rel="icon" href="/favicon.ico" sizes="32x32">
<link rel="icon" href="/favicon.svg" type="image/svg+xml">
<link rel="apple-touch-icon" href="/apple-touch-icon.png">
<link rel="manifest" href="/site.webmanifest">
"#;
                        items.push((
                            pack_dir.join("head-snippet.html"),
                            html.as_bytes().to_vec(),
                            "html_snippet".to_owned(),
                            None,
                        ));
                    }
                    ExportFormat::AppIconPack => {
                        let pack_dir = out_dir_clone.join(format!("{unique_clone}-app-icons"));
                        items.push((
                            pack_dir.join("icon.ico"),
                            encode_svg_ico(&tree, &[16, 32, 48, 64, 128, 256], bg)?,
                            "app_ico".to_owned(),
                            None,
                        ));
                        items.push((
                            pack_dir.join("icon.icns"),
                            encode_svg_icns(&tree, &[16, 32, 64, 128, 256, 512, 1024], bg)?,
                            "app_icns".to_owned(),
                            None,
                        ));
                        for sz in [16u32, 32, 64, 128, 256, 512, 1024] {
                            let png = render_svg_png(&tree, sz, sz, bg)?;
                            items.push((
                                pack_dir.join(format!("icon-{sz}x{sz}.png")),
                                png,
                                "app_png".to_owned(),
                                Some(sz),
                            ));
                        }
                    }
                }
            }
            Ok(items)
        })
        .await
        .context("svg_export worker failed")?;

        let generated = match generated {
            Ok(g) => g,
            Err(e) => return Ok(ToolOutput::err(format!("svg_export: {e:#}"))),
        };

        let mut exported_files = Vec::with_capacity(generated.len());
        let mut attach_png: Option<PathBuf> = None;

        for (path, bytes, format, size) in generated {
            write_atomic(&path, &bytes).await?;
            if attach_png.is_none()
                && path.extension().and_then(|s| s.to_str()) == Some("png")
                && size.unwrap_or(256) <= 1024
            {
                attach_png = Some(path.clone());
            }
            exported_files.push(ExportedFile {
                format,
                path: path.display().to_string(),
                bytes: bytes.len(),
                size,
            });
        }

        let summary = format!(
            "svg_export ok · wrote {} file(s) under {}",
            exported_files.len(),
            out_dir.display()
        );
        let structured = serde_json::json!({
            "count": exported_files.len(),
            "files": exported_files,
        });

        Ok(ToolOutput {
            content: summary,
            is_error: false,
            structured: Some(structured),
            files: attach_png.into_iter().collect(),
        })
    }
}
