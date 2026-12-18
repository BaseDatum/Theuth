//! Photographs the OS or a pure-Rust codec must decode: HEIC/HEIF (`heif`) and camera RAW (`raw`: DNG, CR2, CR3,
//! NEF, ARW, ORF, RW2, PEF, SRW, RAF and other TIFF-based RAW). Decoding is `photocodecs` (ImageIO / WIC first,
//! heifer / flashraw as the fallback), the same decoder `read_file` uses. Ops: `inspect` (container, camera, EXIF
//! summary, colour, auxiliary images or sensor + previews), `query` (every EXIF field; embedded previews, one
//! extracted as is), `render` (a PNG picture fitted to an edge), `convert` (PNG/JPEG, full size by default; RAW
//! developed with white balance as shot, sRGB).

use std::io::Read;
use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry};
use photocodecs::{Backend, Kind, Mode, Request};
use serde_json::{Value, json};

/// Largest file read (a 100 MP RAW is ~250 MB).
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// `render`'s default long side (what `read_file` shows).
const RENDER_EDGE: u32 = 1568;
/// Default JPEG quality.
const JPEG_QUALITY: u8 = 90;

const OPS: &[Op] = &[Op::Inspect, Op::Query, Op::Render, Op::Convert];
const CONVERT_TO: &[&str] = &["png", "jpg", "jpeg"];

static HEIF: FormatInfo = FormatInfo {
    id: "heif",
    name: "HEIC / HEIF image (HEVC)",
    family: "image",
    extensions: &["heic", "heif", "hif", "heics", "heifs"],
    used_for: "iPhone/Android/camera photos in HEIF: size, depth, alpha, ICC, EXIF camera facts, depth/gain-map auxiliary images; render or convert to PNG/JPEG",
    ops: OPS,
    convert_to: CONVERT_TO,
};

static RAW: FormatInfo = FormatInfo {
    id: "raw",
    name: "Camera RAW (DNG, CR2, CR3, NEF, ARW, ORF, RW2, PEF, SRW, RAF)",
    family: "image",
    extensions: &[
        "dng", "cr2", "cr3", "nef", "nrw", "arw", "sr2", "srf", "orf", "rw2", "rwl", "pef", "srw",
        "raf", "3fr", "fff", "iiq", "mos", "kdc", "dcr", "mrw",
    ],
    used_for: "Camera RAW photos: make/model/lens/ISO/exposure, CFA and sensor size, orientation, embedded previews, EXIF; render the preview or a full develop (white balance as shot, sRGB) to PNG/JPEG",
    ops: OPS,
    convert_to: CONVERT_TO,
};

/// Register `heif` and `raw`.
pub fn register(reg: &mut Registry) {
    reg.add(Box::new(Photo {
        info: &HEIF,
        raw: false,
    }));
    reg.add(Box::new(Photo {
        info: &RAW,
        raw: true,
    }));
}

struct Photo {
    info: &'static FormatInfo,
    raw: bool,
}

impl Photo {
    fn read(&self, path: &Path) -> Result<(Vec<u8>, Kind), FmtError> {
        let f = std::fs::File::open(path)?;
        let size = f.metadata()?.len();
        if size > MAX_FILE_BYTES {
            return Err(FmtError::TooLarge(format!(
                "{size} bytes (limit {MAX_FILE_BYTES})"
            )));
        }
        let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
        f.take(MAX_FILE_BYTES).read_to_end(&mut bytes)?;
        let kind = photocodecs::sniff(&bytes)
            .ok_or_else(|| FmtError::Parse(format!("not a {} file", self.info.name)))?;
        if matches!(kind, Kind::Raw(_)) != self.raw {
            return Err(FmtError::Parse(format!(
                "this is {}, not {}; use format {:?}",
                kind.label(),
                self.info.name,
                if self.raw { "heif" } else { "raw" }
            )));
        }
        Ok((bytes, kind))
    }

    fn request(
        ctx: &Ctx,
        args: &Value,
        default_mode: Mode,
        default_edge: Option<u32>,
    ) -> Result<Request, FmtError> {
        let mode = match args.get("mode").and_then(Value::as_str) {
            Some(s) => Mode::parse(s).ok_or_else(|| {
                FmtError::Args(format!("mode {s:?}: expected auto, preview or develop"))
            })?,
            None => default_mode,
        };
        let backend = match args.get("backend").and_then(Value::as_str) {
            Some(s) => Backend::parse(s).ok_or_else(|| {
                FmtError::Args(format!("backend {s:?}: expected auto, os or rust"))
            })?,
            None => Backend::Auto,
        };
        let max_edge = match args.get("max_edge") {
            None | Some(Value::Null) => default_edge,
            Some(v) => Some(
                v.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|n| *n >= 16)
                    .ok_or_else(|| FmtError::Args("max_edge must be an integer ≥ 16".into()))?,
            ),
        };
        Ok(Request {
            max_edge,
            mode,
            backend,
            deadline: Some(ctx.deadline),
            ..Request::default()
        })
    }

    fn decode(
        &self,
        ctx: &Ctx,
        bytes: &[u8],
        kind: Kind,
        req: &Request,
    ) -> Result<photocodecs::Picture, FmtError> {
        ctx.check_deadline()?;
        photocodecs::decode(bytes, kind, req).map_err(|e| match e {
            photocodecs::Error::Timeout => FmtError::Timeout,
            photocodecs::Error::TooLarge(m) => FmtError::TooLarge(m),
            photocodecs::Error::Unsupported(m) => FmtError::Unsupported(m),
            photocodecs::Error::Decode(m) => FmtError::Parse(m),
        })
    }
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("photo")
        .to_string()
}

fn picture_summary(pic: &photocodecs::Picture) -> Value {
    json!({
        "decoder": pic.decoder,
        "source_width": pic.source.0,
        "source_height": pic.source.1,
        "width": pic.image.width(),
        "height": pic.image.height(),
        "notes": pic.notes,
    })
}

fn decode_props() -> Value {
    json!({
        "mode": {"type": "string", "enum": ["auto", "preview", "develop"], "description": "RAW: `preview` = largest embedded JPEG preview (fast, camera's own rendering), `develop` = demosaic the sensor data (white balance as shot, sRGB), `auto` = the preview when it is big enough, else develop. HEIF ignores it."},
        "backend": {"type": "string", "enum": ["auto", "os", "rust"], "description": "`auto` = OS codec (ImageIO on macOS/iOS, WIC on Windows) then pure Rust; `os` / `rust` = only that one."},
        "max_edge": {"type": "integer", "minimum": 16, "description": "Scale the long side down to this many pixels."}
    })
}

impl Format for Photo {
    fn info(&self) -> &'static FormatInfo {
        self.info
    }

    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        match photocodecs::sniff(head) {
            Some(Kind::Raw(_)) if self.raw => 95,
            Some(Kind::Heif) if !self.raw => 95,
            _ => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Query => json!({
                "type": "object",
                "properties": {
                    "what": {"type": "string", "enum": ["exif", "previews"], "description": "`exif` = every EXIF field (directory, tag, value); `previews` = the embedded previews (RAW only), largest first."},
                    "extract": {"type": "integer", "minimum": 0, "description": "With what=previews: write preview number N (as listed) to a file unchanged (JPEG/HEIC/JXL bytes)."},
                    "tag": {"type": "string", "description": "With what=exif: only fields whose tag name contains this (case-insensitive)."}
                },
                "required": ["what"]
            }),
            Op::Render => {
                let mut p = decode_props();
                p["max_edge"]["description"] =
                    json!(format!("Long side of the picture (default {RENDER_EDGE})."));
                json!({"type": "object", "properties": p})
            }
            Op::Convert => {
                let mut p = decode_props();
                p["quality"] = json!({"type": "integer", "minimum": 1, "maximum": 100, "description": "JPEG quality (default 90)."});
                p["mode"]["description"] = json!(
                    "RAW: `develop` (default) demosaics the sensor data (white balance as shot, sRGB); `preview` writes the embedded preview decoded; `auto` = preview when big enough. HEIF ignores it."
                );
                json!({"type": "object", "properties": p})
            }
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let (bytes, kind) = self.read(path)?;
        ctx.check_deadline()?;
        Ok(OpResult {
            summary: photocodecs::inspect(&bytes, kind),
            ..OpResult::default()
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (bytes, kind) = self.read(path)?;
        let what = args.get("what").and_then(Value::as_str).unwrap_or("exif");
        match what {
            "exif" => {
                let needle = args
                    .get("tag")
                    .and_then(Value::as_str)
                    .map(str::to_ascii_lowercase);
                let all: Vec<_> = photocodecs::exif_fields(&bytes, kind)
                    .into_iter()
                    .filter(|f| {
                        needle
                            .as_ref()
                            .is_none_or(|n| f.tag.to_ascii_lowercase().contains(n))
                    })
                    .collect();
                let total = all.len();
                let rows: Vec<Value> = all
                    .iter()
                    .take(ctx.max_rows)
                    .map(photocodecs::ExifField::to_json)
                    .collect();
                Ok(OpResult {
                    summary: json!({"total": total, "fields": rows}),
                    truncated: total > ctx.max_rows,
                    ..OpResult::default()
                })
            }
            "previews" => {
                if !self.raw {
                    return Err(FmtError::Unsupported("previews are listed for camera RAW only; HEIF thumbnails show in inspect's auxiliary images".into()));
                }
                let list = photocodecs::previews(&bytes);
                let rows: Vec<Value> = list
                    .iter()
                    .enumerate()
                    .map(|(n, (_, w, h, enc, b))| json!({"n": n, "width": w, "height": h, "encoding": enc, "bytes": b.len()}))
                    .collect();
                let mut res = OpResult {
                    summary: json!({"previews": rows}),
                    ..OpResult::default()
                };
                if let Some(n) = args.get("extract") {
                    let n = n
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or_else(|| FmtError::Args("extract must be an integer".into()))?;
                    let (_, _, _, enc, data) = list.get(n).ok_or_else(|| {
                        FmtError::Args(format!("no preview {n}; there are {}", list.len()))
                    })?;
                    let ext = if *enc == "jpeg" { "jpg" } else { enc };
                    let out = ctx.out_path(&format!("{}-preview-{n}", stem(path)), ext);
                    std::fs::write(&out, data)?;
                    res.outputs.push(Output::file(out).with_role("preview"));
                }
                Ok(res)
            }
            other => Err(FmtError::Args(format!(
                "what {other:?}: expected exif or previews"
            ))),
        }
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let (bytes, kind) = self.read(path)?;
        let req = Self::request(ctx, args, Mode::Auto, Some(RENDER_EDGE))?;
        let pic = self.decode(ctx, &bytes, kind, &req)?;
        let png =
            photocodecs::encode_png(&pic.image).map_err(|e| FmtError::Other(e.to_string()))?;
        let out = ctx.out_path(&stem(path), "png");
        std::fs::write(&out, png)?;
        Ok(OpResult {
            summary: picture_summary(&pic),
            outputs: vec![Output::file(out).with_role("picture")],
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
        let to = to.trim().trim_start_matches('.').to_ascii_lowercase();
        if !CONVERT_TO.contains(&to.as_str()) {
            return Err(FmtError::Unsupported(format!(
                "convert to {to:?}; supported: png, jpg"
            )));
        }
        let (bytes, kind) = self.read(path)?;
        let req = Self::request(ctx, args, Mode::Develop, None)?;
        let pic = self.decode(ctx, &bytes, kind, &req)?;
        ctx.check_deadline()?;
        let (data, ext) = if to == "png" {
            (photocodecs::encode_png(&pic.image), "png")
        } else {
            let q = match args.get("quality") {
                None | Some(Value::Null) => JPEG_QUALITY,
                Some(v) => v
                    .as_u64()
                    .and_then(|q| u8::try_from(q).ok())
                    .filter(|q| (1..=100).contains(q))
                    .ok_or_else(|| FmtError::Args("quality must be 1–100".into()))?,
            };
            (photocodecs::encode_jpeg(&pic.image, q), "jpg")
        };
        let data = data.map_err(|e| FmtError::Other(e.to_string()))?;
        let out = ctx.out_path(&stem(path), ext);
        std::fs::write(&out, data)?;
        Ok(OpResult {
            summary: picture_summary(&pic),
            outputs: vec![Output::file(out)],
            truncated: false,
        })
    }
}
