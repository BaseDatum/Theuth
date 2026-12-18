//! The `media` format: audio/video containers.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, TextUnit};
use serde_json::{Value, json};

use crate::model::{MediaInfo, Picture, round3};
use crate::sniff::{Container, container, mpeg_sync};
use crate::{asf, audio, avi, mkv, mp4};

/// The `media` format.
pub struct Media;

static INFO: FormatInfo = FormatInfo {
    id: "media",
    name: "Audio/video containers (AIFF, CAF, M4B/MP4, Ogg/Opus, Matroska, AVI, ASF/WMA/WMV, WAV, FLAC, MP3)",
    family: "media",
    extensions: &[
        "m4b", "m4a", "mp4", "m4v", "mov", "oga", "ogg", "opus", "aiff", "aif", "aifc", "caf",
        "wma", "wmv", "asf", "mkv", "mka", "mk3d", "webm", "avi", "wav", "flac", "mp3",
    ],
    used_for: "Tracks, codecs, duration, bitrate, tags, chapters, cover art and subtitle tracks of audio/video files; \
               waveform render for decodable audio; cover art extraction. No video decode.",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert],
    convert_to: &["png", "jpg", "json"],
};

/// Probe `path` with the parser for its container.
pub fn probe(path: &Path, ctx: &Ctx) -> Result<MediaInfo, FmtError> {
    let head = formats::read_head(path)?;
    let c = container(&head)
        .or_else(|| (formats::ext_of(path) == "mp3" && mpeg_sync(&head)).then_some(Container::Mp3))
        .ok_or_else(|| FmtError::Parse("not a recognised audio/video container".into()))?;
    match c {
        Container::Avi => avi::probe(path, ctx),
        Container::Asf => asf::probe(path, ctx),
        Container::Matroska | Container::WebM => mkv::probe(path, c, ctx),
        _ => audio::probe(path, c, ctx),
    }
}

fn picture_bytes(path: &Path, p: &Picture) -> Result<Vec<u8>, FmtError> {
    if let Some(d) = &p.data {
        return Ok(d.clone());
    }
    match p.at {
        Some(at) if p.bytes as usize <= audio::MAX_PICTURE_BYTES => {
            let mut f = std::fs::File::open(path)?;
            f.seek(SeekFrom::Start(at))?;
            let mut b = vec![0u8; p.bytes as usize];
            f.read_exact(&mut b)?;
            Ok(b)
        }
        _ => Err(FmtError::TooLarge(format!(
            "picture of {} bytes is over the {} byte cap",
            p.bytes,
            audio::MAX_PICTURE_BYTES
        ))),
    }
}

impl Format for Media {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        match container(head) {
            Some(Container::Mp3) => 70,
            Some(Container::Mp4) => 80,
            Some(_) => 90,
            None if formats::ext_of(path) == "mp3" && mpeg_sync(head) => 40,
            None => 0,
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        match op {
            Op::Query => json!({"type": "object", "properties": {
                "what": {"type": "string", "enum": ["tracks", "tags", "chapters", "pictures"], "default": "tags",
                         "description": "Which list to return in full (inspect caps long tag values at 200 characters)."}
            }}),
            Op::Render => json!({"type": "object", "properties": {
                "width": {"type": "integer", "default": 1200, "description": "PNG width in pixels."},
                "height": {"type": "integer", "default": 240},
                "max_seconds": {"type": "number", "default": 900, "description": "Decode at most this much audio."}
            }}),
            Op::Convert => json!({"type": "object", "properties": {
                "picture": {"type": "integer", "default": 0, "description": "Index in inspect's `pictures` (to png/jpg)."}
            }, "description": "png/jpg: extract embedded cover art or an image attachment (png re-encodes; jpg keeps JPEG bytes as-is). json: the full probe."}),
            _ => json!({"type": "object"}),
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        let info = probe(path, ctx)?;
        let (mut summary, truncated) = info.to_json(ctx.max_rows, 200);
        summary["size_bytes"] = json!(std::fs::metadata(path)?.len());
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let info = probe(path, ctx)?;
        let what = args.get("what").and_then(Value::as_str).unwrap_or("tags");
        let (full, cut) = info.to_json(ctx.max_rows, usize::MAX);
        let rows = match what {
            "tracks" | "tags" | "chapters" | "pictures" => full[what].clone(),
            other => {
                return Err(FmtError::Args(format!(
                    "unknown `what` {other:?}; use tracks, tags, chapters or pictures"
                )));
            }
        };
        let mut s = serde_json::to_string(&rows).unwrap_or_default();
        let capped = ctx.cap_text(&mut s);
        let summary = if capped {
            json!({"what": what, "text": s})
        } else {
            json!({"what": what, "rows": rows})
        };
        Ok(OpResult {
            summary,
            outputs: vec![],
            truncated: cut || capped,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let width = args
            .get("width")
            .and_then(Value::as_u64)
            .unwrap_or(1200)
            .clamp(200, 4000) as u32;
        let height = args
            .get("height")
            .and_then(Value::as_u64)
            .unwrap_or(240)
            .clamp(60, 2000) as u32;
        let max_s = args
            .get("max_seconds")
            .and_then(Value::as_f64)
            .unwrap_or(900.0)
            .max(1.0);
        let head = formats::read_head(path)?;
        if matches!(
            container(&head),
            Some(Container::Avi | Container::Asf | Container::Matroska | Container::WebM)
        ) {
            return Err(FmtError::Unsupported(
                "render draws an audio waveform; this container's audio is not decoded here (inspect lists its tracks)".into(),
            ));
        }
        let (peaks, secs, rate) = audio::waveform(path, width as usize, max_s, ctx)?;
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("audio");
        let svg = waveform_svg(&peaks, width, height, secs, name);
        let out = ctx.out_path(
            &format!(
                "{}-waveform",
                path.file_stem().and_then(|s| s.to_str()).unwrap_or("audio")
            ),
            "png",
        );
        formats::render::svg_to_png(&svg, &out, width)?;
        Ok(OpResult {
            summary: json!({"decoded_seconds": round3(secs), "sample_rate": rate, "columns": peaks.len(),
                            "complete": secs < max_s}),
            outputs: vec![Output::file(out).with_role("waveform")],
            truncated: secs >= max_s,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let info = probe(path, ctx)?;
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("media")
            .to_string();
        match to {
            "json" => {
                let (v, _) = info.to_json(usize::MAX, usize::MAX);
                let out = ctx.out_path(&stem, "json");
                std::fs::write(&out, serde_json::to_vec_pretty(&v).unwrap_or_default())?;
                Ok(OpResult {
                    summary: json!({"written": out}),
                    outputs: vec![Output::file(out)],
                    truncated: false,
                })
            }
            "png" | "jpg" | "jpeg" => {
                let idx = args.get("picture").and_then(Value::as_u64).unwrap_or(0) as usize;
                let images: Vec<&Picture> = info
                    .pictures
                    .iter()
                    .filter(|p| p.mime.starts_with("image/"))
                    .collect();
                let pic = info
                    .pictures
                    .get(idx)
                    .filter(|p| p.mime.starts_with("image/"))
                    .or(images.first().copied())
                    .ok_or_else(|| {
                        FmtError::Unsupported(format!(
                            "no embedded picture{}",
                            if matches!(info.container, Container::Avi) {
                                " (AVI has no cover art; no video decoder for a poster frame)"
                            } else {
                                ""
                            }
                        ))
                    })?;
                let bytes = picture_bytes(path, pic)?;
                let is_jpeg = bytes.starts_with(&[0xFF, 0xD8, 0xFF]);
                let out = if to == "png" {
                    let out = ctx.out_path(&format!("{stem}-cover"), "png");
                    if bytes.starts_with(b"\x89PNG") {
                        std::fs::write(&out, &bytes)?;
                    } else {
                        let img = image::load_from_memory(&bytes)
                            .map_err(|e| FmtError::Parse(format!("cover art: {e}")))?;
                        img.save_with_format(&out, image::ImageFormat::Png)
                            .map_err(|e| FmtError::Other(format!("png: {e}")))?;
                    }
                    out
                } else {
                    let out = ctx.out_path(&format!("{stem}-cover"), "jpg");
                    if is_jpeg {
                        std::fs::write(&out, &bytes)?;
                    } else {
                        let img = image::load_from_memory(&bytes)
                            .map_err(|e| FmtError::Parse(format!("cover art: {e}")))?;
                        img.to_rgb8()
                            .save_with_format(&out, image::ImageFormat::Jpeg)
                            .map_err(|e| FmtError::Other(format!("jpeg: {e}")))?;
                    }
                    out
                };
                Ok(OpResult {
                    summary: json!({"picture": {"role": pic.role, "mime": pic.mime, "bytes": pic.bytes}, "written": out}),
                    outputs: vec![Output::file(out).with_role("cover")],
                    truncated: false,
                })
            }
            other => Err(FmtError::Unsupported(format!(
                "convert to {other:?}; supported: png, jpg, json"
            ))),
        }
    }

    fn has_text(&self) -> bool {
        true
    }

    /// Cues of text subtitle tracks (Matroska/WebM `S_TEXT/*`, MP4 `tx3g`/`text`/`wvtt`) as `track N HH:MM:SS.mmm`.
    /// Other containers carry no text tracks: empty.
    fn text(&self, ctx: &Ctx, path: &Path) -> Result<Vec<TextUnit>, FmtError> {
        match container(&formats::read_head(path)?) {
            Some(Container::Matroska | Container::WebM) => mkv::text(path, ctx),
            Some(Container::Mp4) => mp4::text(path, ctx),
            _ => Ok(Vec::new()),
        }
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn waveform_svg(peaks: &[[f32; 2]], w: u32, h: u32, secs: f64, name: &str) -> String {
    let top = 24.0;
    let plot_h = f64::from(h) - top - 18.0;
    let mid = top + plot_h / 2.0;
    let col = f64::from(w) / peaks.len().max(1) as f64;
    let mut s = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}' viewBox='0 0 {w} {h}'>\
         <rect width='100%' height='100%' fill='#ffffff'/>\
         <text x='8' y='16' font-family='sans-serif' font-size='13' fill='#333'>{} · {:.2} s</text>\
         <line x1='0' y1='{mid:.1}' x2='{w}' y2='{mid:.1}' stroke='#ccc' stroke-width='1'/><path fill='#2a6fdb' d='",
        esc(name),
        secs
    );
    for (i, p) in peaks.iter().enumerate() {
        let x = i as f64 * col;
        let y0 = mid - f64::from(p[1]) * plot_h / 2.0;
        let y1 = mid - f64::from(p[0]) * plot_h / 2.0;
        let hgt = (y1 - y0).max(1.0);
        s.push_str(&format!(
            "M{x:.1} {y0:.1}h{:.2}v{hgt:.1}h-{:.2}z",
            col.max(0.6),
            col.max(0.6)
        ));
    }
    s.push_str("'/>");
    // Time ticks.
    if secs > 0.0 {
        let step = [
            0.1, 0.5, 1.0, 5.0, 10.0, 30.0, 60.0, 300.0, 600.0, 1800.0, 3600.0,
        ]
        .into_iter()
        .find(|st| secs / st <= 12.0)
        .unwrap_or(7200.0);
        let mut t = 0.0;
        while t <= secs + 1e-9 {
            let x = t / secs * f64::from(w);
            s.push_str(&format!(
                "<text x='{:.1}' y='{}' font-family='sans-serif' font-size='10' fill='#666'>{}</text>",
                x.min(f64::from(w) - 30.0),
                h - 4,
                fmt_time(t)
            ));
            t += step;
        }
    }
    s.push_str("</svg>");
    s
}

/// `m:ss.s` / `h:mm:ss`.
pub fn fmt_time(t: f64) -> String {
    if t >= 3600.0 {
        format!(
            "{}:{:02}:{:02}",
            (t / 3600.0) as u64,
            ((t % 3600.0) / 60.0) as u64,
            (t % 60.0) as u64
        )
    } else if t >= 60.0 || t.fract() == 0.0 {
        format!("{}:{:02}", (t / 60.0) as u64, (t % 60.0) as u64)
    } else {
        format!("{t:.1}s")
    }
}
