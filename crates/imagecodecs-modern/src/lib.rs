//! Decoders for modern and layered image codecs, as RGBA8 pictures plus a JSON description:
//! JPEG XL (`jxl-oxide`), JPEG 2000 JP2/J2K/JPX (`hayro-jpeg2000`), AVIF (`avif-decode` over `rav1d`),
//! Photoshop PSD/PSB (in-house: layer table + merged composite), and GPU textures: DDS (BC1–BC7, uncompressed),
//! KTX 1, KTX 2 (plain, zstd, zlib, Basis) and `.basis` (`ktx2`, `texture2ddecoder`, `basisu`).
//!
//! A leaf crate so `tools` (`read_file`) and the formats registry (`file_inspect` …) share one decoder. Every entry
//! point is bounded: the declared pixel size is checked against [`MAX_SIDE`] and [`MAX_PIXELS`] before any pixel
//! buffer is allocated, and third-party decoders run under `catch_unwind`, so a hostile file is an error, never a
//! panic or an out-of-memory abort.

use std::panic::{AssertUnwindSafe, catch_unwind};

use image::RgbaImage;
use serde_json::Value;

mod avif;
mod jp2;
mod jxl;
mod psd;
mod texture;
pub use psd::{Layer, layer_image, layers};
pub use texture::{Surface, surfaces};

/// Longest side decoded (matches `tools::images`' fit limit).
pub const MAX_SIDE: u32 = 20_000;
/// Most pixels decoded: 64 Mpx is 256 MiB of RGBA8, the `read_file` decode allocation cap.
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;

/// A codec this crate decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// JPEG XL (bare codestream `FF 0A` or ISO-BMFF container).
    Jxl,
    /// JPEG 2000: JP2/JPX container or a raw J2K/J2C codestream.
    Jpeg2000,
    /// AVIF (ISO-BMFF `ftyp` brand `avif`/`avis`).
    Avif,
    /// Photoshop document (PSD, version 1).
    Psd,
    /// Photoshop large document (PSB, version 2).
    Psb,
    /// Khronos KTX 1.
    Ktx,
    /// Khronos KTX 2.
    Ktx2,
    /// Basis Universal `.basis`.
    Basis,
    /// DirectDraw Surface.
    Dds,
}

impl Kind {
    /// Display name.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Jxl => "JPEG XL",
            Kind::Jpeg2000 => "JPEG 2000",
            Kind::Avif => "AVIF",
            Kind::Psd => "PSD",
            Kind::Psb => "PSB",
            Kind::Ktx => "KTX",
            Kind::Ktx2 => "KTX2",
            Kind::Basis => "Basis Universal",
            Kind::Dds => "DDS",
        }
    }
}

/// The codec of `b`, from its magic bytes only.
pub fn sniff(b: &[u8]) -> Option<Kind> {
    const JXL_BOX: &[u8] = b"\0\0\0\x0cJXL \r\n\x87\n";
    const JP2_BOX: &[u8] = b"\0\0\0\x0cjP  \r\n\x87\n";
    if b.starts_with(&[0xFF, 0x0A]) || b.starts_with(JXL_BOX) {
        return Some(Kind::Jxl);
    }
    if b.starts_with(JP2_BOX) || b.starts_with(&[0xFF, 0x4F, 0xFF, 0x51]) {
        return Some(Kind::Jpeg2000);
    }
    if b.len() >= 12 && &b[4..8] == b"ftyp" {
        let brands = &b[8..b.len().min(64)];
        let major = &b[8..12];
        let compat = |want: &[u8]| brands.as_chunks::<4>().0.iter().any(|c| c == want);
        // A HEIC with an AVIF compatible brand stays HEIC; only the major brand or an AVIF-only file counts.
        if major == b"avif"
            || major == b"avis"
            || (compat(b"avif") && !compat(b"heic") && !compat(b"heix"))
        {
            return Some(Kind::Avif);
        }
        return None;
    }
    if b.len() >= 26 && b.starts_with(b"8BPS") && b[6..12] == [0; 6] {
        return match u16::from_be_bytes([b[4], b[5]]) {
            1 => Some(Kind::Psd),
            2 => Some(Kind::Psb),
            _ => None,
        };
    }
    if b.starts_with(b"\xABKTX 11\xBB\r\n\x1A\n") {
        return Some(Kind::Ktx);
    }
    if b.starts_with(b"\xABKTX 20\xBB\r\n\x1A\n") {
        return Some(Kind::Ktx2);
    }
    if b.len() >= 4 && b[0] == b's' && b[1] == b'B' {
        // .basis: u16 sig 0x4273 ('sB' little-endian) then u16 version 0x13 and u16 header size 77.
        if b.len() >= 6
            && u16::from_le_bytes([b[2], b[3]]) == 0x13
            && u16::from_le_bytes([b[4], b[5]]) == 77
        {
            return Some(Kind::Basis);
        }
    }
    if b.len() >= 128
        && b.starts_with(b"DDS ")
        && u32::from_le_bytes([b[4], b[5], b[6], b[7]]) == 124
    {
        return Some(Kind::Dds);
    }
    None
}

/// Why a decode failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A valid file using a feature these decoders do not implement.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// A malformed file.
    #[error("malformed: {0}")]
    Parse(String),
    /// Declared size over [`MAX_SIDE`] / [`MAX_PIXELS`].
    #[error("too large: {0}")]
    TooLarge(String),
}

/// Result alias.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A decoded picture.
#[derive(Debug)]
pub struct Decoded {
    /// RGBA8, straight alpha, sRGB-ish (colour management is best effort: see `notes`).
    pub image: RgbaImage,
    /// What `image` shows when the file holds more (first frame of N, mip 0 of N, composite of N layers, …).
    pub notes: Vec<String>,
}

/// Refuse a declared size over the limits.
pub(crate) fn check_size(w: u32, h: u32) -> Result<()> {
    if w == 0 || h == 0 {
        return Err(Error::Parse(format!("empty image {w}\u{d7}{h}")));
    }
    if w.max(h) > MAX_SIDE || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(Error::TooLarge(format!(
            "{w}\u{d7}{h} is over the decode limit ({MAX_SIDE} px side, {} Mpx)",
            MAX_PIXELS >> 20
        )));
    }
    Ok(())
}

/// Run a third-party decoder; a panic in it is a parse error, not a crash.
pub(crate) fn guarded<T>(what: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(Error::Parse(format!("{what} decoder failed"))))
}

/// Decode `bytes` (of `kind`, from [`sniff`]) to its main picture: the first frame, the PSD composite, mip 0 of
/// face 0 / layer 0 of a texture.
pub fn decode(bytes: &[u8], kind: Kind) -> Result<Decoded> {
    match kind {
        Kind::Jxl => jxl::decode(bytes),
        Kind::Jpeg2000 => jp2::decode(bytes),
        Kind::Avif => avif::decode(bytes),
        Kind::Psd | Kind::Psb => psd::decode(bytes),
        Kind::Ktx | Kind::Ktx2 | Kind::Basis | Kind::Dds => texture::decode(bytes, kind),
    }
}

/// Header-level description of `bytes` without decoding pixels where the format allows: dimensions, bit depth,
/// colour, alpha, frames; PSD layers; texture format, levels, faces, layers, supercompression.
pub fn inspect(bytes: &[u8], kind: Kind) -> Result<Value> {
    let mut v = match kind {
        Kind::Jxl => jxl::inspect(bytes)?,
        Kind::Jpeg2000 => jp2::inspect(bytes)?,
        Kind::Avif => avif::inspect(bytes)?,
        Kind::Psd | Kind::Psb => psd::inspect(bytes)?,
        Kind::Ktx | Kind::Ktx2 | Kind::Basis | Kind::Dds => texture::inspect(bytes, kind)?,
    };
    if let Value::Object(m) = &mut v {
        m.insert("codec".into(), kind.name().into());
        m.insert("file_bytes".into(), bytes.len().into());
    }
    Ok(v)
}

/// [`decode`] then encode as PNG: what `read_file` attaches. Returns the PNG and the decode notes.
pub fn to_png(bytes: &[u8], kind: Kind) -> Result<(Vec<u8>, Decoded)> {
    let d = decode(bytes, kind)?;
    let png = encode_png(&d.image)?;
    Ok((png, d))
}

/// PNG bytes of an RGBA image (alpha dropped when fully opaque).
pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    let opaque = img.pixels().all(|p| p.0[3] == 255);
    let res = if opaque {
        image::DynamicImage::ImageRgba8(img.clone())
            .to_rgb8()
            .write_to(&mut out, image::ImageFormat::Png)
    } else {
        img.write_to(&mut out, image::ImageFormat::Png)
    };
    res.map_err(|e| Error::Parse(format!("png encode: {e}")))?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests;
