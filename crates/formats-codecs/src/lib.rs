//! Modern and layered image codecs for the formats registry, over the `imagecodecs-modern` decoders (the same ones
//! `read_file` uses): JPEG XL, JPEG 2000 (JP2/J2K/J2C/JPF/JPX), AVIF, Photoshop PSD/PSB (layer table, per-layer
//! render, stored composite) and GPU textures (DDS, KTX, KTX2, Basis: format, mip levels, faces, layers,
//! supercompression, mip contact sheet). Ops: inspect, render (PNG), convert (PNG/JPEG). Read-only.

use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry};
use image::{RgbaImage, imageops::FilterType};
use imagecodecs_modern::{self as codecs, Kind};
use serde_json::{Value, json};

const OPS: &[Op] = &[Op::Inspect, Op::Render, Op::Convert];
const CONVERT_TO: &[&str] = &["png", "jpg"];
/// Largest input read (the decoders bound pixels separately).
const MAX_FILE: u64 = 512 * 1024 * 1024;
/// Default long side of a render.
const RENDER_EDGE: u32 = 1568;

static JXL: FormatInfo = FormatInfo {
    id: "jxl",
    name: "JPEG XL",
    family: "image",
    extensions: &["jxl"],
    used_for: "JPEG XL photos and graphics: dimensions, bit depth, colour, alpha, animation frames, HDR; render or convert to PNG/JPEG",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static JPEG2000: FormatInfo = FormatInfo {
    id: "jpeg2000",
    name: "JPEG 2000 (JP2/JPX container or J2K/J2C codestream)",
    family: "image",
    extensions: &["jp2", "j2k", "j2c", "jpf", "jpx", "jpc"],
    used_for: "JPEG 2000 imagery (scans, medical, satellite, cinema): dimensions, bit depth, colour space; render or convert to PNG/JPEG (huge images decode at a reduced resolution level)",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static AVIF: FormatInfo = FormatInfo {
    id: "avif",
    name: "AVIF (AV1 Image File Format)",
    family: "image",
    extensions: &["avif"],
    used_for: "AVIF stills: dimensions, bit depth, chroma subsampling, alpha, HDR metadata; render or convert to PNG/JPEG",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static PSD: FormatInfo = FormatInfo {
    id: "psd",
    name: "Photoshop document (PSD / PSB)",
    family: "image",
    extensions: &["psd", "psb"],
    used_for: "Photoshop files: layer table (name, kind, group, bbox, blend, opacity, visibility), colour mode and depth; render the stored composite or a layer sheet; convert the composite or one layer to PNG/JPEG",
    ops: OPS,
    convert_to: CONVERT_TO,
};
static TEXTURE: FormatInfo = FormatInfo {
    id: "gpu_texture",
    name: "GPU texture (DDS, KTX, KTX2, Basis Universal)",
    family: "image",
    extensions: &["dds", "ktx", "ktx2", "basis"],
    used_for: "Game/3D textures: pixel format (BCn, ETC, ASTC, PVRTC, Basis), mip levels, cube faces, array layers, supercompression; render mip 0 or a mip contact sheet; convert a level to PNG/JPEG",
    ops: OPS,
    convert_to: CONVERT_TO,
};

/// One registry entry over a set of codec kinds.
struct Codec {
    info: &'static FormatInfo,
    kinds: &'static [Kind],
}

/// Register jxl, jpeg2000, avif, psd and gpu_texture.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(Codec {
        info: &JXL,
        kinds: &[Kind::Jxl],
    }));
    reg.add(Box::new(Codec {
        info: &JPEG2000,
        kinds: &[Kind::Jpeg2000],
    }));
    reg.add(Box::new(Codec {
        info: &AVIF,
        kinds: &[Kind::Avif],
    }));
    reg.add(Box::new(Codec {
        info: &PSD,
        kinds: &[Kind::Psd, Kind::Psb],
    }));
    reg.add(Box::new(Codec {
        info: &TEXTURE,
        kinds: &[Kind::Dds, Kind::Ktx, Kind::Ktx2, Kind::Basis],
    }));
}

fn err(e: codecs::Error) -> FmtError {
    match e {
        codecs::Error::Unsupported(m) => FmtError::Unsupported(m),
        codecs::Error::Parse(m) => FmtError::Parse(m),
        codecs::Error::TooLarge(m) => FmtError::TooLarge(m),
    }
}

fn u32_arg(args: &Value, key: &str) -> Result<Option<u32>, FmtError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| FmtError::Args(format!("`{key}` must be a non-negative integer"))),
    }
}

fn save_png(img: &RgbaImage, path: &Path) -> Result<(), FmtError> {
    let png = codecs::encode_png(img).map_err(err)?;
    std::fs::write(path, png)?;
    Ok(())
}

fn save_jpeg(img: &RgbaImage, path: &Path) -> Result<(), FmtError> {
    // JPEG has no alpha: flatten onto white.
    let rgb = image::RgbImage::from_fn(img.width(), img.height(), |x, y| {
        let [r, g, b, a] = img.get_pixel(x, y).0;
        let a = u16::from(a);
        let mix = |c: u8| ((u16::from(c) * a + 255 * (255 - a)) / 255) as u8;
        image::Rgb([mix(r), mix(g), mix(b)])
    });
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 90)
        .encode_image(&rgb)
        .map_err(|e| FmtError::Other(format!("jpeg encode: {e}")))?;
    Ok(())
}

fn fit(img: RgbaImage, edge: u32) -> RgbaImage {
    if img.width().max(img.height()) <= edge {
        return img;
    }
    image::DynamicImage::ImageRgba8(img)
        .resize(edge, edge, FilterType::Triangle)
        .to_rgba8()
}

/// Tiles left to right in rows no wider than `max_w`, on a checkerboard so alpha shows. Returns the sheet and each
/// tile's (x, y, w, h).
fn sheet(tiles: &[RgbaImage], max_w: u32) -> (RgbaImage, Vec<[u32; 4]>) {
    const GAP: u32 = 8;
    let (mut x, mut y, mut row_h, mut w) = (GAP, GAP, 0u32, 0u32);
    let mut pos = Vec::new();
    for t in tiles {
        if x > GAP && x + t.width() + GAP > max_w {
            x = GAP;
            y += row_h + GAP;
            row_h = 0;
        }
        pos.push([x, y, t.width(), t.height()]);
        x += t.width() + GAP;
        w = w.max(x);
        row_h = row_h.max(t.height());
    }
    let h = y + row_h + GAP;
    let mut out = RgbaImage::from_fn(w.max(1), h.max(1), |px, py| {
        let c = if ((px / 8) + (py / 8)) % 2 == 0 {
            230
        } else {
            200
        };
        image::Rgba([c, c, c, 255])
    });
    for (t, p) in tiles.iter().zip(&pos) {
        for (tx, ty, px) in t.enumerate_pixels() {
            let dst = out.get_pixel_mut(p[0] + tx, p[1] + ty);
            let a = u16::from(px.0[3]);
            for c in 0..3 {
                dst.0[c] = ((u16::from(px.0[c]) * a + u16::from(dst.0[c]) * (255 - a)) / 255) as u8;
            }
        }
    }
    (out, pos)
}

impl Codec {
    fn read(&self, ctx: &Ctx, path: &Path) -> Result<(Vec<u8>, Kind), FmtError> {
        ctx.check_deadline()?;
        let len = std::fs::metadata(path)?.len();
        if len > MAX_FILE {
            return Err(FmtError::TooLarge(format!(
                "{len} bytes (limit {MAX_FILE})"
            )));
        }
        let bytes = std::fs::read(path)?;
        let kind = codecs::sniff(&bytes)
            .filter(|k| self.kinds.contains(k))
            .ok_or_else(|| {
                FmtError::Parse(format!(
                    "not a {} file (magic bytes do not match)",
                    self.info.name
                ))
            })?;
        Ok((bytes, kind))
    }

    fn is_texture(&self) -> bool {
        self.info.id == TEXTURE.id
    }

    fn is_psd(&self) -> bool {
        self.info.id == PSD.id
    }

    /// The picture `convert`/`render` start from: the composite, one PSD layer, or one texture level.
    fn picture(
        &self,
        bytes: &[u8],
        kind: Kind,
        args: &Value,
    ) -> Result<(RgbaImage, Vec<String>), FmtError> {
        if let Some(layer) = u32_arg(args, "layer")?.filter(|_| self.is_psd()) {
            let img = codecs::layer_image(bytes, layer as usize)
                .map_err(err)?
                .ok_or_else(|| {
                    FmtError::Args(format!("layer {layer} has no pixels (group or empty)"))
                })?;
            return Ok((img, vec![format!("layer {layer}")]));
        }
        if let Some(level) = u32_arg(args, "level")?.filter(|_| self.is_texture()) {
            let s = codecs::surfaces(bytes, kind, level as usize + 1).map_err(err)?;
            let s = s
                .into_iter()
                .find(|s| s.level == level)
                .ok_or_else(|| FmtError::Args(format!("no mip level {level}")))?;
            return Ok((s.image, vec![format!("mip level {level}")]));
        }
        let d = codecs::decode(bytes, kind).map_err(err)?;
        Ok((d.image, d.notes))
    }
}

impl Format for Codec {
    fn info(&self) -> &'static FormatInfo {
        self.info
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        match codecs::sniff(head) {
            Some(k) if self.kinds.contains(&k) => 95,
            _ => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        let mut props = serde_json::Map::new();
        if matches!(op, Op::Render | Op::Convert) && self.is_psd() {
            props.insert(
                "layer".into(),
                json!({"type": "integer", "minimum": 0, "description": "Layer `index` from file_inspect: that layer's own pixels instead of the composite"}),
            );
        }
        if matches!(op, Op::Render | Op::Convert) && self.is_texture() {
            props.insert(
                "level".into(),
                json!({"type": "integer", "minimum": 0, "description": "Mip level (0 = full size) of face 0 / layer 0"}),
            );
        }
        if op == Op::Render {
            props.insert(
                "max_edge".into(),
                json!({"type": "integer", "minimum": 16, "maximum": 8000, "default": RENDER_EDGE, "description": "Longest side of the PNG"}),
            );
            if self.is_psd() {
                props.insert(
                    "layers".into(),
                    json!({"type": "boolean", "default": false, "description": "Also render a sheet of every pixel layer (bottom-most first)"}),
                );
            }
            if self.is_texture() {
                props.insert(
                    "mips".into(),
                    json!({"type": "boolean", "default": false, "description": "Render a contact sheet of every mip level instead of mip 0"}),
                );
            }
        }
        json!({"type": "object", "properties": Value::Object(props), "additionalProperties": false})
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let (bytes, kind) = self.read(ctx, path)?;
        let mut summary = codecs::inspect(&bytes, kind).map_err(err)?;
        let mut truncated = false;
        for key in ["layers", "levels"] {
            if let Some(Value::Array(a)) = summary.get_mut(key)
                && a.len() > ctx.max_rows
            {
                a.truncate(ctx.max_rows);
                truncated = true;
            }
        }
        ctx.check_deadline()?;
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (bytes, kind) = self.read(ctx, path)?;
        let edge = u32_arg(args, "max_edge")?
            .unwrap_or(RENDER_EDGE)
            .clamp(16, 8000);
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("image");
        let mut outputs = Vec::new();
        let mut summary = serde_json::Map::new();
        if self.is_texture() && args.get("mips").and_then(Value::as_bool) == Some(true) {
            let surfaces = codecs::surfaces(&bytes, kind, 16).map_err(err)?;
            ctx.check_deadline()?;
            let tiles: Vec<RgbaImage> = surfaces
                .iter()
                .map(|s| fit(s.image.clone(), edge))
                .collect();
            let (img, pos) = sheet(&tiles, edge.max(256));
            let out = ctx.out_path(&format!("{stem}-mips"), "png");
            save_png(&fit(img, edge), &out)?;
            outputs.push(Output::file(out).with_role("mips"));
            summary.insert(
                "tiles".into(),
                surfaces.iter().zip(&pos).map(|(s, p)| json!({"level": s.level, "width": s.width, "height": s.height, "at": p})).collect(),
            );
        } else {
            let (img, notes) = self.picture(&bytes, kind, args)?;
            ctx.check_deadline()?;
            let (w, h) = img.dimensions();
            let img = fit(img, edge);
            let out = ctx.out_path(stem, "png");
            save_png(&img, &out)?;
            outputs.push(Output::file(out).with_role("image"));
            summary.insert("source_size".into(), json!([w, h]));
            summary.insert("rendered_size".into(), json!([img.width(), img.height()]));
            summary.insert("notes".into(), json!(notes));
        }
        if self.is_psd() && args.get("layers").and_then(Value::as_bool) == Some(true) {
            let layers = codecs::layers(&bytes).map_err(err)?;
            let mut tiles = Vec::new();
            let mut listed = Vec::new();
            for l in layers.iter().take(ctx.max_rows.min(64)) {
                ctx.check_deadline()?;
                if let Ok(Some(img)) = codecs::layer_image(&bytes, l.index) {
                    tiles.push(fit(img, 256));
                    listed.push(json!({"index": l.index, "name": l.name}));
                }
            }
            if !tiles.is_empty() {
                let (img, pos) = sheet(&tiles, edge.max(512));
                let out = ctx.out_path(&format!("{stem}-layers"), "png");
                save_png(&fit(img, edge), &out)?;
                outputs.push(Output::file(out).with_role("layers"));
                for (v, p) in listed.iter_mut().zip(pos) {
                    v["at"] = json!(p);
                }
            }
            summary.insert("layer_tiles".into(), Value::Array(listed));
        }
        Ok(OpResult {
            summary: Value::Object(summary),
            outputs,
            truncated: false,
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
        let (bytes, kind) = self.read(ctx, path)?;
        let (img, notes) = self.picture(&bytes, kind, args)?;
        ctx.check_deadline()?;
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("image");
        let out = match to.as_str() {
            "png" => {
                let out = ctx.out_path(stem, "png");
                save_png(&img, &out)?;
                out
            }
            "jpg" | "jpeg" => {
                let out = ctx.out_path(stem, "jpg");
                save_jpeg(&img, &out)?;
                out
            }
            other => {
                return Err(FmtError::Unsupported(format!(
                    "convert to {other} (png, jpg)"
                )));
            }
        };
        Ok(OpResult {
            summary: json!({"width": img.width(), "height": img.height(), "to": to, "notes": notes}),
            outputs: vec![Output::file(out)],
            truncated: false,
        })
    }
}

#[cfg(test)]
mod tests;
