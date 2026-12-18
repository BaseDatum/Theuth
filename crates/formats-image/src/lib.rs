//! Raster images: one `image` format over `imagecodecs` for every raster the engine decodes (BMP/DIB, ICO, CUR,
//! ANI, TIFF, TGA, DDS incl. BCn, Radiance HDR, OpenEXR, PBM/PGM/PPM/PAM, PFM, QOI, farbfeld, PCX, SGI, Sun
//! raster, XBM, XPM, WBMP, ICNS, PNG/APNG, JPEG, GIF, WebP) plus gzip-compressed SVG. `inspect` reports
//! dimensions, colour layout and bit depth, frames/pages, icon sizes, EXR layers, EXIF and ICC presence;
//! `render` draws the picture (HDR tone-mapped) or a contact sheet of every frame, page or icon size; `convert`
//! writes one frame as PNG or JPEG.

use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry};
use imagecodecs::Kind;
use imagecodecs::image::{DynamicImage, imageops::FilterType};
use serde_json::{Value, json};

/// Largest file read whole.
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Default long edge of a rendered/converted picture.
const DEFAULT_EDGE: u32 = 2048;

static INFO: FormatInfo = FormatInfo {
    id: "image",
    name: "Raster image (TIFF, BMP, ICO/CUR/ANI, TGA, DDS, HDR, EXR, PNM/PFM, QOI, PCX, SGI, Sun, XBM, XPM, WBMP, ICNS, APNG, svgz, …)",
    family: "image",
    extensions: imagecodecs::EXTENSIONS,
    used_for: "Pictures in any raster format: dimensions, colour layout and bit depth, frames/pages/icon sizes, EXR layers, EXIF and ICC; contact sheets of animations, multi-page TIFFs and icon sets; HDR tone-mapping; conversion to PNG/JPEG",
    ops: &[Op::Inspect, Op::Render, Op::Convert],
    convert_to: &["png", "jpeg"],
};

/// The `image` format.
pub struct RasterImage;

/// Register the `image` format.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(RasterImage));
}

fn read(path: &Path) -> Result<(Vec<u8>, Kind), FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_FILE_BYTES {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes (limit {} MB)",
            MAX_FILE_BYTES >> 20
        )));
    }
    let bytes = std::fs::read(path)?;
    let ext = formats::ext_of(path);
    let kind = imagecodecs::detect(&bytes, Some(ext.as_str()))
        .ok_or_else(|| FmtError::Parse("not a raster image this build decodes".into()))?;
    Ok((bytes, kind))
}

fn parse(e: String) -> FmtError {
    FmtError::Parse(e)
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("image")
        .to_owned()
}

fn arg_u32(args: &Value, key: &str, default: u32, max: u32) -> u32 {
    args.get(key)
        .and_then(Value::as_u64)
        .map_or(default, |v| v.clamp(1, u64::from(max)) as u32)
}

fn fit_edge(img: DynamicImage, edge: u32) -> DynamicImage {
    if img.width().max(img.height()) > edge {
        img.resize(edge, edge, FilterType::Triangle)
    } else {
        img
    }
}

fn write(ctx: &Ctx, name: &str, ext: &str, bytes: &[u8]) -> Result<std::path::PathBuf, FmtError> {
    let out = ctx.out_path(name, ext);
    std::fs::write(&out, bytes)?;
    Ok(out)
}

/// The SVG of an svgz, rasterised to a PNG of `width` px.
fn svgz_png(ctx: &Ctx, path: &Path, bytes: &[u8], width: u32) -> Result<OpResult, FmtError> {
    let svg = imagecodecs::gunzip_svg(bytes).map_err(parse)?;
    let svg =
        String::from_utf8(svg).map_err(|_| FmtError::Parse("svgz: SVG is not UTF-8".into()))?;
    let out = ctx.out_path(&stem(path), "png");
    formats::render::svg_to_png(&svg, &out, width)?;
    Ok(OpResult {
        summary: json!({"format": "svgz", "svg_bytes": svg.len(), "png": out.display().to_string()}),
        outputs: vec![Output::file(out)],
        truncated: false,
    })
}

impl Format for RasterImage {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = formats::ext_of(path);
        match imagecodecs::detect(head, Some(ext.as_str())) {
            None => 0,
            // A GeoTIFF (GeoKeyDirectory tag 34735 in the head) belongs to the gis family's `geotiff`.
            Some(Kind::Tiff)
                if head
                    .windows(2)
                    .any(|w| w == [0xAF, 0x87] || w == [0x87, 0xAF]) =>
            {
                20
            }
            Some(Kind::Tiff) => 60,
            Some(_) => 90,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Render => json!({"type": "object", "properties": {
                "max_frames": {"type": "integer", "minimum": 1, "maximum": 64, "default": 16, "description": "Frames, pages or icon sizes drawn on the contact sheet"},
                "cell": {"type": "integer", "minimum": 16, "maximum": 1024, "default": 256, "description": "Contact-sheet cell size in px (frames are scaled down to fit, never up)"},
                "max_edge": {"type": "integer", "minimum": 16, "maximum": 8000, "default": DEFAULT_EDGE, "description": "Long edge of a single-image render"}
            }}),
            Op::Convert => json!({"type": "object", "properties": {
                "frame": {"type": "integer", "minimum": 0, "default": 0, "description": "0-based frame, page or icon size (in inspect's order) to convert"},
                "max_edge": {"type": "integer", "minimum": 16, "maximum": 20000, "description": "Scale down to this long edge (default: full size)"},
                "quality": {"type": "integer", "minimum": 1, "maximum": 100, "default": 90, "description": "JPEG quality"}
            }}),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let (bytes, kind) = read(path)?;
        if kind == Kind::Svgz {
            let svg = imagecodecs::gunzip_svg(&bytes).map_err(parse)?;
            return Ok(OpResult {
                summary: json!({"format": "svgz", "mime": kind.mime(), "file_bytes": bytes.len(), "svg_bytes": svg.len(),
                    "notes": ["gzip-compressed SVG: read_file returns the SVG source; render rasterises it"]}),
                ..OpResult::default()
            });
        }
        ctx.check_deadline()?;
        let d = imagecodecs::decode(&bytes, kind).map_err(parse)?;
        let i = &d.info;
        let mut truncated = false;
        let mut subs: Vec<Value> = i
            .subimages
            .iter()
            .map(|s| json!({"width": s.width, "height": s.height, "label": s.label}))
            .collect();
        if subs.len() > ctx.max_rows {
            subs.truncate(ctx.max_rows);
            truncated = true;
        }
        let exif: serde_json::Map<String, Value> = i
            .exif
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        let summary = json!({
            "format": kind.id(),
            "name": kind.name(),
            "mime": kind.mime(),
            "file_bytes": bytes.len(),
            "width": i.width,
            "height": i.height,
            "color": i.color,
            "channels": i.channels,
            "bits_per_channel": i.bits_per_channel,
            "float": i.float,
            "alpha": i.alpha,
            "frames": i.frames,
            "subimages": subs,
            "layers": i.layers,
            "icc_profile_bytes": i.icc_bytes,
            "exif": exif,
            "orientation_applied": i.orientation,
            "notes": i.notes,
            "summary": i.summary(),
        });
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (bytes, kind) = read(path)?;
        let edge = arg_u32(args, "max_edge", DEFAULT_EDGE, 8000);
        if kind == Kind::Svgz {
            return svgz_png(ctx, path, &bytes, edge);
        }
        let d = imagecodecs::decode(&bytes, kind).map_err(parse)?;
        ctx.check_deadline()?;
        let multi = d.info.frames > 1 || d.info.subimages.len() > 1;
        if !multi {
            let img = fit_edge(d.image, edge);
            let png = imagecodecs::to_png(&img).map_err(FmtError::Other)?;
            let out = write(ctx, &stem(path), "png", &png)?;
            return Ok(OpResult {
                summary: json!({"format": kind.id(), "width": img.width(), "height": img.height(), "source": d.info.summary()}),
                outputs: vec![Output::file(out)],
                truncated: false,
            });
        }
        let max = arg_u32(args, "max_frames", 16, imagecodecs::MAX_FRAMES as u32) as usize;
        let cell = arg_u32(args, "cell", 256, 1024).max(16);
        let frames = imagecodecs::frames(&bytes, kind, max).map_err(parse)?;
        ctx.check_deadline()?;
        let sheet = imagecodecs::contact_sheet(&frames, cell);
        let png = imagecodecs::to_png(&DynamicImage::ImageRgba8(sheet)).map_err(FmtError::Other)?;
        let out = write(ctx, &format!("{}.sheet", stem(path)), "png", &png)?;
        let total = d.info.frames.max(d.info.subimages.len() as u32);
        let labels: Vec<&str> = frames.iter().map(|(l, _)| l.as_str()).collect();
        Ok(OpResult {
            summary: json!({"format": kind.id(), "contact_sheet": true, "tiles": labels, "total": total, "source": d.info.summary(),
                "order": "row-major, left to right"}),
            outputs: vec![Output::file(out).with_role("contact-sheet")],
            truncated: (frames.len() as u32) < total,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let to = to.trim_start_matches('.').to_ascii_lowercase();
        if !matches!(to.as_str(), "png" | "jpeg" | "jpg") {
            return Err(FmtError::Unsupported(format!(
                "convert to {to} (png, jpeg)"
            )));
        }
        let (bytes, kind) = read(path)?;
        if kind == Kind::Svgz {
            if to != "png" {
                return Err(FmtError::Unsupported("svgz converts to png only".into()));
            }
            return svgz_png(
                ctx,
                path,
                &bytes,
                arg_u32(args, "max_edge", DEFAULT_EDGE, 20_000),
            );
        }
        let frame = args.get("frame").and_then(Value::as_u64).unwrap_or(0) as usize;
        let img = if frame == 0 {
            imagecodecs::decode(&bytes, kind).map_err(parse)?.image
        } else {
            let mut all = imagecodecs::frames(&bytes, kind, frame + 1).map_err(parse)?;
            if frame >= all.len() {
                return Err(FmtError::Args(format!(
                    "frame {frame}: the file has {} (0-based)",
                    all.len()
                )));
            }
            all.swap_remove(frame).1
        };
        ctx.check_deadline()?;
        let img = match args.get("max_edge").and_then(Value::as_u64) {
            Some(e) => fit_edge(img, e.clamp(16, 20_000) as u32),
            None => img,
        };
        let (data, ext) = if to == "png" {
            (imagecodecs::to_png(&img).map_err(FmtError::Other)?, "png")
        } else {
            let q = args
                .get("quality")
                .and_then(Value::as_u64)
                .unwrap_or(90)
                .clamp(1, 100) as u8;
            (
                imagecodecs::to_jpeg(&img, q).map_err(FmtError::Other)?,
                "jpg",
            )
        };
        let out = write(ctx, &stem(path), ext, &data)?;
        Ok(OpResult {
            summary: json!({"format": kind.id(), "to": ext, "frame": frame, "width": img.width(), "height": img.height(), "bytes": data.len()}),
            outputs: vec![Output::file(out)],
            truncated: false,
        })
    }
}
