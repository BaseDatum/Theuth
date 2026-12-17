//! Asset lookup and decoding: PNG and JPEG only, dimensions read without trusting the bytes.

use std::io::Cursor;

use crate::Asset;

/// A decoded picture ready to embed.
pub struct Picture {
    /// PNG bytes (JPEG is kept as JPEG only where the writer takes it: see [`Picture::jpeg`]).
    pub bytes: Vec<u8>,
    /// `true` when `bytes` are JPEG.
    pub jpeg: bool,
    pub width: u32,
    pub height: u32,
}

/// The asset `src` names: exact, then percent-decoded, then by file name.
pub fn find<'a>(assets: &'a [Asset<'a>], src: &str) -> Option<&'a Asset<'a>> {
    let decoded = percent_decode(src);
    let base = |s: &str| s.rsplit(['/', '\\']).next().unwrap_or(s).to_owned();
    assets
        .iter()
        .find(|a| a.name == src)
        .or_else(|| assets.iter().find(|a| a.name == decoded))
        .or_else(|| {
            let b = base(&decoded);
            assets.iter().find(|a| base(a.name) == b)
        })
}

/// Decode `bytes` (PNG or JPEG). `png_only` re-encodes JPEG as PNG (docx-rs names every
/// image part `.png`). `None` for anything else or unreadable bytes.
pub fn decode(bytes: &[u8], png_only: bool) -> Option<Picture> {
    let format = ::image::guess_format(bytes).ok()?;
    let jpeg = match format {
        ::image::ImageFormat::Png => false,
        ::image::ImageFormat::Jpeg => true,
        _ => return None,
    };
    let reader = ::image::ImageReader::with_format(Cursor::new(bytes), format);
    let (width, height) = reader.into_dimensions().ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    if jpeg && png_only {
        let img = ::image::load_from_memory_with_format(bytes, format).ok()?;
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), ::image::ImageFormat::Png)
            .ok()?;
        return Some(Picture {
            bytes: out,
            jpeg: false,
            width,
            height,
        });
    }
    Some(Picture {
        bytes: bytes.to_vec(),
        jpeg,
        width,
        height,
    })
}

/// Scale `(w, h)` to fit inside `(max_w, max_h)` keeping the aspect ratio (never upscales past
/// `max_w`; small pictures keep their natural size at 96 dpi).
pub fn fit(w_emu: u64, h_emu: u64, max_w: u64, max_h: u64) -> (u32, u32) {
    let (w, h) = (w_emu.max(1), h_emu.max(1));
    let scale = (max_w as f64 / w as f64)
        .min(max_h as f64 / h as f64)
        .min(1.0);
    let fw = ((w as f64 * scale).round() as u64).clamp(1, u64::from(u32::MAX));
    let fh = ((h as f64 * scale).round() as u64).clamp(1, u64::from(u32::MAX));
    (fw as u32, fh as u32)
}

/// EMU per CSS pixel at 96 dpi.
pub const EMU_PER_PX: u64 = 9525;

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}
