//! JPEG XL through `jxl-oxide` (pure Rust): header first, size check, then the first keyframe as RGBA8.

use image::RgbaImage;
use jxl_oxide::{AllocTracker, InitializeResult, JxlImage, PixelFormat};
use serde_json::{Value, json};

use crate::{Decoded, Error, Result, check_size, guarded};

/// Decoder working-memory cap (frame buffers, groups): four times the RGBA8 cap.
const ALLOC_LIMIT: usize = 1024 * 1024 * 1024;

fn err(e: impl std::fmt::Display) -> Error {
    Error::Parse(format!("JPEG XL: {e}"))
}

/// Parse the header, check the size, then feed the rest of the file.
fn open(bytes: &[u8], load_frames: bool) -> Result<JxlImage> {
    let mut un = JxlImage::builder()
        .alloc_tracker(AllocTracker::with_limit(ALLOC_LIMIT))
        .build_uninit();
    let consumed = un.feed_bytes(bytes).map_err(err)?;
    let mut img = match un.try_init().map_err(err)? {
        InitializeResult::Initialized(i) => i,
        InitializeResult::NeedMoreData(_) => {
            return Err(Error::Parse("JPEG XL: truncated header".into()));
        }
    };
    check_size(img.width(), img.height())?;
    if load_frames {
        let mut rest = &bytes[consumed.min(bytes.len())..];
        while !rest.is_empty() {
            let n = img.feed_bytes(rest).map_err(err)?;
            if n == 0 {
                break;
            }
            rest = &rest[n.min(rest.len())..];
        }
        img.finalize().map_err(err)?;
    }
    Ok(img)
}

fn pixel_format(p: PixelFormat) -> &'static str {
    match p {
        PixelFormat::Gray => "gray",
        PixelFormat::Graya => "gray+alpha",
        PixelFormat::Rgb => "rgb",
        PixelFormat::Rgba => "rgba",
        PixelFormat::Cmyk => "cmyk",
        PixelFormat::Cmyka => "cmyk+alpha",
    }
}

pub(crate) fn inspect(bytes: &[u8]) -> Result<Value> {
    guarded("JPEG XL", || {
        let img = open(bytes, true)?;
        let h = img.image_header();
        let md = &h.metadata;
        let bit_depth = match md.bit_depth {
            jxl_oxide::image::BitDepth::IntegerSample { bits_per_sample } => {
                json!({"integer_bits": bits_per_sample})
            }
            jxl_oxide::image::BitDepth::FloatSample {
                bits_per_sample,
                exp_bits,
            } => {
                json!({"float_bits": bits_per_sample, "exponent_bits": exp_bits})
            }
        };
        let extra: Vec<Value> = md
            .ec_info
            .iter()
            .map(|e| json!(format!("{:?}", e.ty)))
            .collect();
        Ok(json!({
            "width": img.width(),
            "height": img.height(),
            "pixel_format": pixel_format(img.pixel_format()),
            "alpha": img.pixel_format().has_alpha(),
            "bit_depth": bit_depth,
            "xyb_encoded": md.xyb_encoded,
            "orientation": md.orientation,
            "animated": md.animation.is_some(),
            "frames": img.num_loaded_keyframes(),
            "extra_channels": extra,
            "icc_profile_bytes": img.original_icc().map(<[u8]>::len),
            "hdr": img.hdr_type().map(|t| format!("{t:?}")),
            "jpeg_reconstruction": format!("{:?}", img.jpeg_reconstruction_status()),
        }))
    })
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Decoded> {
    guarded("JPEG XL", || {
        let img = open(bytes, true)?;
        let frames = img.num_loaded_keyframes();
        if frames == 0 {
            return Err(Error::Parse("JPEG XL: no complete frame".into()));
        }
        let fmt = img.pixel_format();
        let render = img.render_frame(0).map_err(err)?;
        let mut stream = render.stream();
        let (w, h, c) = (stream.width(), stream.height(), stream.channels() as usize);
        check_size(w, h)?;
        let mut buf = vec![0u8; w as usize * h as usize * c];
        stream.write_to_buffer(&mut buf);
        let mut out = RgbaImage::new(w, h);
        let has_black = fmt.has_black();
        for (px, s) in out.pixels_mut().zip(buf.chunks_exact(c)) {
            px.0 = match (c, has_black) {
                (1, _) => [s[0], s[0], s[0], 255],
                (2, _) => [s[0], s[0], s[0], s[1]],
                (3, _) => [s[0], s[1], s[2], 255],
                // CMYK: jxl-oxide hands out CMY + K; a naive conversion (no CMS).
                (4, true) | (5, true) => {
                    let k = u16::from(s[3]);
                    let ch = |v: u8| ((u16::from(v) * k) / 255) as u8;
                    [
                        ch(s[0]),
                        ch(s[1]),
                        ch(s[2]),
                        if c == 5 { s[4] } else { 255 },
                    ]
                }
                _ => [s[0], s[1], s[2], s[3]],
            };
        }
        let mut notes = Vec::new();
        if frames > 1 {
            notes.push(format!("first of {frames} frames"));
        }
        if has_black {
            notes.push("CMYK converted without colour management (approximate)".into());
        }
        Ok(Decoded { image: out, notes })
    })
}
