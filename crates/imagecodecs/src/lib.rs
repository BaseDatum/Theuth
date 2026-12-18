//! Raster images theuth can look at: content sniffing ([`detect`]) and bounded decoding ([`decode`]) of every
//! raster format `read_file`, `show` and the `image` file format handle, to an 8-bit picture: HDR/EXR/PFM are
//! tone-mapped, 16-bit samples reduced, animations and multi-image files give their first frame (and
//! [`frames`] the rest, for a contact sheet). Pure Rust (the `image` crate's codecs, `image-extras`, `ico`,
//! `icns`, `exr`, `tiff`, `kamadak-exif`) plus in-house Sun raster, PFM and ANI readers.
//!
//! Every decode is bounded: sides of at most [`MAX_SIDE`] and a pixel buffer of at most [`MAX_ALLOC`] bytes,
//! checked from the header before any buffer exists. Colour management is not applied: an embedded ICC
//! profile is reported ([`Info::icc_bytes`]) and the samples are shown as sRGB.

mod ani;
mod pfm;
mod sun;

use std::io::{Cursor, Read};

/// The `image` crate these decoders produce, so callers name the same `DynamicImage`.
pub use image;

use image::metadata::Orientation;
use image::{
    DynamicImage, ExtendedColorType, GenericImageView, ImageDecoder, ImageFormat, Limits, RgbaImage,
};

/// Largest side decoded.
pub const MAX_SIDE: u32 = 20_000;
/// Largest decoded pixel buffer (an RGBA 8000×8000 is 256 MiB).
pub const MAX_ALLOC: u64 = 256 * 1024 * 1024;
/// Most frames [`frames`] returns.
pub const MAX_FRAMES: usize = 64;
/// Largest decompressed SVG [`gunzip_svg`] returns.
pub const MAX_SVGZ_BYTES: u64 = 32 * 1024 * 1024;

/// A raster format, sniffed from the bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// PNG (APNG when it carries `acTL`).
    Png,
    /// JPEG / JFIF.
    Jpeg,
    /// GIF.
    Gif,
    /// WebP.
    WebP,
    /// Windows bitmap (BMP/DIB).
    Bmp,
    /// Windows icon.
    Ico,
    /// Windows cursor.
    Cur,
    /// Windows animated cursor (RIFF `ACON`).
    Ani,
    /// TIFF (classic or BigTIFF).
    Tiff,
    /// Truevision TGA.
    Tga,
    /// DirectDraw Surface.
    Dds,
    /// Radiance RGBE.
    Hdr,
    /// OpenEXR.
    Exr,
    /// farbfeld.
    Farbfeld,
    /// Quite OK Image.
    Qoi,
    /// Netpbm PBM/PGM/PPM/PAM.
    Pnm,
    /// Portable float map.
    Pfm,
    /// ZSoft PCX.
    Pcx,
    /// SGI image (rgb, rgba, bw, int, inta).
    Sgi,
    /// Sun raster.
    Sun,
    /// X bitmap (C source).
    Xbm,
    /// X pixmap (C source).
    Xpm,
    /// Wireless bitmap.
    Wbmp,
    /// Apple icon family.
    Icns,
    /// gzip-compressed SVG (vector: see [`gunzip_svg`]).
    Svgz,
}

/// Every extension a [`Kind`] is usually stored under (lowercase, no dot).
pub const EXTENSIONS: &[&str] = &[
    "png", "apng", "jpg", "jpeg", "jpe", "jfif", "gif", "webp", "bmp", "dib", "ico", "cur", "ani",
    "tif", "tiff", "tga", "targa", "icb", "vda", "vst", "dds", "hdr", "rgbe", "exr", "ff", "qoi",
    "pnm", "pbm", "pgm", "ppm", "pam", "pfm", "pcx", "sgi", "rgb", "rgba", "bw", "int", "inta",
    "iris", "ras", "sun", "xbm", "xpm", "wbmp", "icns", "svgz",
];

impl Kind {
    /// Short id (`"tiff"`, `"sun-raster"`).
    pub fn id(self) -> &'static str {
        match self {
            Kind::Png => "png",
            Kind::Jpeg => "jpeg",
            Kind::Gif => "gif",
            Kind::WebP => "webp",
            Kind::Bmp => "bmp",
            Kind::Ico => "ico",
            Kind::Cur => "cur",
            Kind::Ani => "ani",
            Kind::Tiff => "tiff",
            Kind::Tga => "tga",
            Kind::Dds => "dds",
            Kind::Hdr => "hdr",
            Kind::Exr => "exr",
            Kind::Farbfeld => "farbfeld",
            Kind::Qoi => "qoi",
            Kind::Pnm => "pnm",
            Kind::Pfm => "pfm",
            Kind::Pcx => "pcx",
            Kind::Sgi => "sgi",
            Kind::Sun => "sun-raster",
            Kind::Xbm => "xbm",
            Kind::Xpm => "xpm",
            Kind::Wbmp => "wbmp",
            Kind::Icns => "icns",
            Kind::Svgz => "svgz",
        }
    }

    /// Human name (`"TIFF"`, `"Sun raster"`).
    pub fn name(self) -> &'static str {
        match self {
            Kind::Png => "PNG",
            Kind::Jpeg => "JPEG",
            Kind::Gif => "GIF",
            Kind::WebP => "WebP",
            Kind::Bmp => "BMP",
            Kind::Ico => "ICO",
            Kind::Cur => "CUR",
            Kind::Ani => "ANI",
            Kind::Tiff => "TIFF",
            Kind::Tga => "TGA",
            Kind::Dds => "DDS",
            Kind::Hdr => "Radiance HDR",
            Kind::Exr => "OpenEXR",
            Kind::Farbfeld => "farbfeld",
            Kind::Qoi => "QOI",
            Kind::Pnm => "Netpbm",
            Kind::Pfm => "PFM",
            Kind::Pcx => "PCX",
            Kind::Sgi => "SGI",
            Kind::Sun => "Sun raster",
            Kind::Xbm => "XBM",
            Kind::Xpm => "XPM",
            Kind::Wbmp => "WBMP",
            Kind::Icns => "ICNS",
            Kind::Svgz => "SVGZ",
        }
    }

    /// MIME type of the source format.
    pub fn mime(self) -> &'static str {
        match self {
            Kind::Png => "image/png",
            Kind::Jpeg => "image/jpeg",
            Kind::Gif => "image/gif",
            Kind::WebP => "image/webp",
            Kind::Bmp => "image/bmp",
            Kind::Ico => "image/x-icon",
            Kind::Cur => "image/x-win-bitmap",
            Kind::Ani => "application/x-navi-animation",
            Kind::Tiff => "image/tiff",
            Kind::Tga => "image/x-tga",
            Kind::Dds => "image/vnd-ms.dds",
            Kind::Hdr => "image/vnd.radiance",
            Kind::Exr => "image/x-exr",
            Kind::Farbfeld => "image/x-farbfeld",
            Kind::Qoi => "image/qoi",
            Kind::Pnm => "image/x-portable-anymap",
            Kind::Pfm => "image/x-portable-floatmap",
            Kind::Pcx => "image/x-pcx",
            Kind::Sgi => "image/x-sgi",
            Kind::Sun => "image/x-sun-raster",
            Kind::Xbm => "image/x-xbitmap",
            Kind::Xpm => "image/x-xpixmap",
            Kind::Wbmp => "image/vnd.wap.wbmp",
            Kind::Icns => "image/icns",
            Kind::Svgz => "image/svg+xml",
        }
    }

    /// PNG, JPEG, GIF or WebP: every provider and web view takes these as they are.
    pub fn web_native(self) -> bool {
        matches!(self, Kind::Png | Kind::Jpeg | Kind::Gif | Kind::WebP)
    }

    fn image_format(self) -> Option<ImageFormat> {
        Some(match self {
            Kind::Png => ImageFormat::Png,
            Kind::Jpeg => ImageFormat::Jpeg,
            Kind::Gif => ImageFormat::Gif,
            Kind::WebP => ImageFormat::WebP,
            Kind::Bmp => ImageFormat::Bmp,
            Kind::Ico | Kind::Cur => ImageFormat::Ico,
            Kind::Tiff => ImageFormat::Tiff,
            Kind::Tga => ImageFormat::Tga,
            Kind::Hdr => ImageFormat::Hdr,
            Kind::Exr => ImageFormat::OpenExr,
            Kind::Farbfeld => ImageFormat::Farbfeld,
            Kind::Qoi => ImageFormat::Qoi,
            Kind::Pnm => ImageFormat::Pnm,
            _ => return None,
        })
    }
}

fn u16le(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn u32le(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn u32be(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// The raster format of `bytes` (a whole file or at least its first 8 KiB), from its content. `ext` (lowercase,
/// no dot) only decides formats without a signature: TGA and WBMP need their extension and a sane header; every
/// other format is recognised by its bytes alone, whatever the name.
pub fn detect(bytes: &[u8], ext: Option<&str>) -> Option<Kind> {
    let b = bytes;
    let at = |i: usize, m: &[u8]| b.get(i..i + m.len()) == Some(m);
    if at(0, b"\x89PNG\r\n\x1a\n") {
        return Some(Kind::Png);
    }
    if at(0, b"\xff\xd8\xff") {
        return Some(Kind::Jpeg);
    }
    if at(0, b"GIF87a") || at(0, b"GIF89a") {
        return Some(Kind::Gif);
    }
    if at(0, b"RIFF") && at(8, b"WEBP") {
        return Some(Kind::WebP);
    }
    if at(0, b"RIFF") && at(8, b"ACON") {
        return Some(Kind::Ani);
    }
    if at(0, b"II*\0") || at(0, b"MM\0*") || at(0, b"II+\0") || at(0, b"MM\0+") {
        return Some(Kind::Tiff);
    }
    if at(0, b"BM")
        && at(6, b"\0\0\0\0")
        && matches!(u32le(b, 14), Some(12 | 40 | 52 | 56 | 64 | 108 | 124))
    {
        return Some(Kind::Bmp);
    }
    if let Some(k) = ico_like(b) {
        return Some(k);
    }
    if at(0, b"DDS ") && u32le(b, 4) == Some(124) {
        return Some(Kind::Dds);
    }
    if at(0, b"#?RADIANCE") || at(0, b"#?RGBE") {
        return Some(Kind::Hdr);
    }
    if at(0, b"\x76\x2f\x31\x01") {
        return Some(Kind::Exr);
    }
    if at(0, b"farbfeld") {
        return Some(Kind::Farbfeld);
    }
    if at(0, b"qoif") {
        return Some(Kind::Qoi);
    }
    if (at(0, b"PF") || at(0, b"Pf")) && b.get(2).is_some_and(u8::is_ascii_whitespace) {
        return Some(Kind::Pfm);
    }
    if b.first() == Some(&b'P')
        && b.get(1).is_some_and(|c| (b'1'..=b'7').contains(c))
        && b.get(2).is_some_and(u8::is_ascii_whitespace)
    {
        return Some(Kind::Pnm);
    }
    if at(0, b"\x59\xa6\x6a\x95") {
        return Some(Kind::Sun);
    }
    if at(0, b"\x01\xda")
        && b.get(2).is_some_and(|c| *c <= 1)
        && b.get(3).is_some_and(|c| matches!(c, 1 | 2))
    {
        return Some(Kind::Sgi);
    }
    if at(0, b"icns") && u32be(b, 4).is_some_and(|n| n >= 8) {
        return Some(Kind::Icns);
    }
    if b.first() == Some(&0x0a)
        && b.get(1).is_some_and(|v| matches!(v, 0 | 2 | 3 | 4 | 5))
        && b.get(2).is_some_and(|e| *e <= 1)
        && b.get(3).is_some_and(|d| matches!(d, 1 | 2 | 4 | 8))
        && b.len() >= 128
    {
        return Some(Kind::Pcx);
    }
    if at(0, b"/* XPM */") {
        return Some(Kind::Xpm);
    }
    if is_xbm(b) {
        return Some(Kind::Xbm);
    }
    if at(0, b"\x1f\x8b") && (ext == Some("svgz") || gzip_peek_is_svg(b)) {
        return Some(Kind::Svgz);
    }
    if b.len() >= 26 && at(b.len() - 18, b"TRUEVISION-XFILE.\0") {
        return Some(Kind::Tga);
    }
    match ext {
        Some("tga" | "targa" | "icb" | "vda" | "vst") if tga_header_ok(b) => Some(Kind::Tga),
        Some("wbmp") if at(0, b"\0\0") && b.len() > 4 => Some(Kind::Wbmp),
        _ => None,
    }
}

/// ICO (type 1) or CUR (type 2): reserved 0, a non-zero count, the first entry's reserved byte 0 and its data
/// offset past the directory.
fn ico_like(b: &[u8]) -> Option<Kind> {
    if u16le(b, 0)? != 0 {
        return None;
    }
    let kind = match u16le(b, 2)? {
        1 => Kind::Ico,
        2 => Kind::Cur,
        _ => return None,
    };
    let count = u16le(b, 4)?;
    if count == 0 || *b.get(9)? != 0 {
        return None;
    }
    if kind == Kind::Ico && u16le(b, 10)? > 1 {
        return None;
    }
    let offset = u32le(b, 18)?;
    (offset >= 6 + 16 * u32::from(count)).then_some(kind)
}

fn is_xbm(b: &[u8]) -> bool {
    let head = &b[..b.len().min(1024)];
    let Ok(text) =
        std::str::from_utf8(head).or_else(|e| std::str::from_utf8(&head[..e.valid_up_to()]))
    else {
        return false;
    };
    let t = text.trim_start();
    let t = match t.strip_prefix("/*") {
        Some(rest) => rest.split_once("*/").map_or("", |(_, r)| r).trim_start(),
        None => t,
    };
    t.starts_with("#define") && t.contains("_width") && t.contains("_height")
}

fn tga_header_ok(b: &[u8]) -> bool {
    b.len() > 18
        && b[1] <= 1
        && matches!(b[2], 1 | 2 | 3 | 9 | 10 | 11)
        && matches!(b[16], 8 | 15 | 16 | 24 | 32)
        && u16le(b, 12).is_some_and(|w| w > 0)
        && u16le(b, 14).is_some_and(|h| h > 0)
}

fn gzip_peek_is_svg(b: &[u8]) -> bool {
    let mut out = Vec::with_capacity(4096);
    let _ = flate2::read::GzDecoder::new(b)
        .take(4096)
        .read_to_end(&mut out);
    let s = String::from_utf8_lossy(&out);
    s.contains("<svg")
}

/// The SVG inside an `.svgz` (gzip): at most [`MAX_SVGZ_BYTES`] decompressed, so a gzip bomb stops there.
pub fn gunzip_svg(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes)
        .take(MAX_SVGZ_BYTES + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("svgz: {e}"))?;
    if out.len() as u64 > MAX_SVGZ_BYTES {
        return Err(format!(
            "svgz: decompresses past {} MB",
            MAX_SVGZ_BYTES >> 20
        ));
    }
    if !String::from_utf8_lossy(&out[..out.len().min(65_536)]).contains("<svg") {
        return Err("svgz: the gzip stream holds no <svg> element".into());
    }
    Ok(out)
}

/// One sub-image of a multi-image file (an icon size, an ICNS element).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubImage {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// What it is: `"32bpp BMP"`, `"PNG"`, `"ic10 (1024×1024 @2x)"`, a cursor hotspot.
    pub label: String,
}

/// What a decode learned about the file.
#[derive(Clone, Debug)]
pub struct Info {
    /// The source format.
    pub kind: Kind,
    /// Width of the first frame/page/largest icon, after EXIF orientation.
    pub width: u32,
    /// Height, as `width`.
    pub height: u32,
    /// Source colour layout (`"Rgb16"`, `"La8"`, `"Rgba32F"`, ...).
    pub color: String,
    /// Bits per channel of the source (1, 8, 16, 32...).
    pub bits_per_channel: u16,
    /// Channels of the source.
    pub channels: u8,
    /// Floating-point (HDR) samples.
    pub float: bool,
    /// The source has an alpha channel.
    pub alpha: bool,
    /// Animation frames (APNG, ANI, GIF) or pages (TIFF); 1 for a still image.
    pub frames: u32,
    /// Sizes of a multi-image icon (ICO, CUR, ICNS) or ANI frames.
    pub subimages: Vec<SubImage>,
    /// EXR parts/layers with their channels.
    pub layers: Vec<String>,
    /// Size of the embedded ICC profile (not applied).
    pub icc_bytes: Option<usize>,
    /// EXIF fields worth showing (tag, value), when the file carries EXIF.
    pub exif: Vec<(String, String)>,
    /// EXIF orientation applied to the pixels, when it was not the identity.
    pub orientation: Option<String>,
    /// HDR samples were tone-mapped (Reinhard, sRGB) for display.
    pub tone_mapped: bool,
    /// Anything else the reader should know (first frame shown, ICC ignored, ...).
    pub notes: Vec<String>,
}

impl Info {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            width: 0,
            height: 0,
            color: String::new(),
            bits_per_channel: 8,
            channels: 0,
            float: false,
            alpha: false,
            frames: 1,
            subimages: Vec::new(),
            layers: Vec::new(),
            icc_bytes: None,
            exif: Vec::new(),
            orientation: None,
            tone_mapped: false,
            notes: Vec::new(),
        }
    }

    /// `"TIFF 64×48 Rgb16, 3 pages; ICC profile (3144 B) not applied"`: one line for a tool header.
    pub fn summary(&self) -> String {
        let mut s = format!(
            "{} {}\u{d7}{} {}",
            self.kind.name(),
            self.width,
            self.height,
            self.color
        );
        if self.frames > 1 {
            let unit = if self.kind == Kind::Tiff {
                "pages"
            } else {
                "frames"
            };
            s.push_str(&format!(", {} {unit} (first shown)", self.frames));
        }
        if self.subimages.len() > 1 && self.frames <= 1 {
            s.push_str(&format!(", {} sizes (largest shown)", self.subimages.len()));
        }
        if self.tone_mapped {
            s.push_str(", HDR tone-mapped");
        } else if self.bits_per_channel > 8 {
            s.push_str(&format!(", {}-bit reduced to 8", self.bits_per_channel));
        }
        if let Some(o) = &self.orientation {
            s.push_str(&format!(", EXIF orientation {o} applied"));
        }
        if let Some(n) = self.icc_bytes {
            s.push_str(&format!("; ICC profile ({n} B) not applied"));
        }
        s
    }
}

/// A decoded picture: 8 bits per channel, ready to encode as PNG.
#[derive(Debug)]
pub struct Decoded {
    /// The first frame/page (largest icon), 8-bit.
    pub image: DynamicImage,
    /// What the decode learned.
    pub info: Info,
}

fn limits() -> Limits {
    let mut l = Limits::default();
    l.max_image_width = Some(MAX_SIDE);
    l.max_image_height = Some(MAX_SIDE);
    l.max_alloc = Some(MAX_ALLOC);
    l
}

fn check_size(w: u32, h: u32, need: u64) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err("image has no pixels".into());
    }
    if w > MAX_SIDE || h > MAX_SIDE {
        return Err(format!("{w}\u{d7}{h} is over the {MAX_SIDE} px side limit"));
    }
    if need > MAX_ALLOC {
        return Err(format!(
            "would need {} MB to decode (limit {} MB)",
            need >> 20,
            MAX_ALLOC >> 20
        ));
    }
    Ok(())
}

fn color_facts(info: &mut Info, ct: ExtendedColorType) {
    info.color = format!("{ct:?}");
    info.channels = ct.channel_count();
    info.bits_per_channel = ct.bits_per_pixel() / u16::from(ct.channel_count().max(1));
    info.float = matches!(ct, ExtendedColorType::Rgb32F | ExtendedColorType::Rgba32F);
    info.alpha = matches!(
        ct,
        ExtendedColorType::La1
            | ExtendedColorType::La2
            | ExtendedColorType::La4
            | ExtendedColorType::La8
            | ExtendedColorType::La16
            | ExtendedColorType::Rgba1
            | ExtendedColorType::Rgba2
            | ExtendedColorType::Rgba4
            | ExtendedColorType::Rgba8
            | ExtendedColorType::Rgba16
            | ExtendedColorType::Rgba32F
            | ExtendedColorType::Bgra8
    );
}

/// Decode with a ready decoder: size checks, orientation, ICC, EXIF, then [`normalise`].
fn run<D: ImageDecoder>(mut d: D, mut info: Info) -> Result<Decoded, String> {
    let (w, h) = d.dimensions();
    check_size(w, h, d.total_bytes())?;
    color_facts(&mut info, d.original_color_type());
    let orientation = d.orientation().unwrap_or(Orientation::NoTransforms);
    if let Ok(Some(icc)) = d.icc_profile() {
        info.icc_bytes = Some(icc.len());
    }
    if let Ok(Some(raw)) = d.exif_metadata() {
        info.exif = exif_fields_raw(raw);
    }
    let mut img = DynamicImage::from_decoder(d).map_err(|e| e.to_string())?;
    if orientation != Orientation::NoTransforms {
        img.apply_orientation(orientation);
        info.orientation = Some(format!("{orientation:?}"));
    }
    let (img, tone_mapped) = normalise(img);
    info.tone_mapped = tone_mapped;
    (info.width, info.height) = img.dimensions();
    Ok(Decoded { image: img, info })
}

/// 8 bits per channel: float images tone-mapped ([`tone_map`]), 16-bit ones reduced.
pub fn normalise(img: DynamicImage) -> (DynamicImage, bool) {
    match img {
        DynamicImage::ImageRgb32F(_) | DynamicImage::ImageRgba32F(_) => (tone_map(&img), true),
        DynamicImage::ImageRgb16(_) => (DynamicImage::ImageRgb8(img.to_rgb8()), false),
        DynamicImage::ImageRgba16(_) => (DynamicImage::ImageRgba8(img.to_rgba8()), false),
        DynamicImage::ImageLuma16(_) => (DynamicImage::ImageLuma8(img.to_luma8()), false),
        DynamicImage::ImageLumaA16(_) => (DynamicImage::ImageLumaA8(img.to_luma_alpha8()), false),
        DynamicImage::ImageRgb8(_)
        | DynamicImage::ImageRgba8(_)
        | DynamicImage::ImageLuma8(_)
        | DynamicImage::ImageLumaA8(_) => (img, false),
        other => (DynamicImage::ImageRgba8(other.to_rgba8()), false),
    }
}

/// Linear float samples to 8-bit sRGB: exposure from the log-average luminance (key 0.18), then Reinhard
/// `c/(1+c)` per channel and the sRGB transfer curve. Alpha is clamped.
pub fn tone_map(img: &DynamicImage) -> DynamicImage {
    let has_alpha = img.color().has_alpha();
    let f = img.to_rgba32f();
    let n = f.pixels().len().max(1);
    let step = (n / 65_536).max(1);
    let (mut sum, mut count) = (0f64, 0usize);
    for p in f.pixels().step_by(step) {
        let l = 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
        if l.is_finite() {
            sum += f64::from(l.max(0.0) + 1e-4).ln();
            count += 1;
        }
    }
    let avg = if count == 0 {
        0.18
    } else {
        (sum / count as f64).exp() as f32
    };
    let scale = if avg > 0.0 { 0.18 / avg } else { 1.0 };
    let enc = |c: f32| -> u8 {
        let c = if c.is_finite() {
            (c * scale).max(0.0)
        } else {
            0.0
        };
        let c = c / (1.0 + c);
        let s = if c <= 0.003_130_8 {
            12.92 * c
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        (s.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    let out = RgbaImage::from_fn(f.width(), f.height(), |x, y| {
        let p = f.get_pixel(x, y);
        let a = if p[3].is_finite() {
            (p[3].clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            255
        };
        image::Rgba([enc(p[0]), enc(p[1]), enc(p[2]), a])
    });
    if has_alpha {
        DynamicImage::ImageRgba8(out)
    } else {
        DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(out).to_rgb8())
    }
}

/// Decode `bytes` (a whole file of `kind`, from [`detect`]) to its first frame, page or largest icon.
pub fn decode(bytes: &[u8], kind: Kind) -> Result<Decoded, String> {
    let info = Info::new(kind);
    let named = |e: String| format!("{}: {e}", kind.name());
    let mut out =
        match kind {
            Kind::Svgz => {
                return Err("svgz is a vector image: rasterise the SVG from gunzip_svg".into());
            }
            Kind::Ani => {
                let a = ani::parse(bytes).map_err(named)?;
                let first = a.frames.first().ok_or_else(|| named("no frames".into()))?;
                let inner = ico_like(first).unwrap_or(Kind::Ico);
                let mut d = decode(first, inner).map_err(|e| format!("ANI frame 1: {e}"))?;
                d.info.kind = Kind::Ani;
                d.info.frames = a.steps.max(a.frames.len() as u32);
                d.info.subimages = a
                    .frames
                    .iter()
                    .enumerate()
                    .map(|(i, f)| ani_sub(i, f))
                    .collect();
                if let Some(r) = a.rate_jiffies {
                    d.info.notes.push(format!(
                        "default frame time {} ms",
                        u64::from(r) * 1000 / 60
                    ));
                }
                d.info.notes.extend(a.title.map(|t| format!("title: {t}")));
                d.info
                    .notes
                    .extend(a.author.map(|t| format!("author: {t}")));
                return Ok(d);
            }
            Kind::Sun => {
                let img = sun::decode(bytes).map_err(named)?;
                let mut info = info;
                let ct = img.color().into();
                color_facts(&mut info, ct);
                (info.width, info.height) = img.dimensions();
                Decoded { image: img, info }
            }
            Kind::Pfm => {
                let img = pfm::decode(bytes).map_err(named)?;
                let mut info = info;
                let grey = bytes.starts_with(b"Pf");
                info.color = if grey { "L32F".into() } else { "Rgb32F".into() };
                info.channels = if grey { 1 } else { 3 };
                info.bits_per_channel = 32;
                info.float = true;
                let (img, tm) = normalise(img);
                info.tone_mapped = tm;
                (info.width, info.height) = img.dimensions();
                Decoded { image: img, info }
            }
            Kind::Icns => icns_decode(bytes, info).map_err(named)?,
            Kind::Dds => extras(image_extras::dds::DdsDecoder::new(Cursor::new(bytes)), info)
                .map_err(named)?,
            Kind::Pcx => extras(image_extras::pcx::PCXDecoder::new(Cursor::new(bytes)), info)
                .map_err(named)?,
            Kind::Sgi => extras(image_extras::sgi::SgiDecoder::new(Cursor::new(bytes)), info)
                .map_err(named)?,
            Kind::Xbm => extras(image_extras::xbm::XbmDecoder::new(Cursor::new(bytes)), info)
                .map_err(named)?,
            Kind::Xpm => extras(image_extras::xpm::XpmDecoder::new(Cursor::new(bytes)), info)
                .map_err(named)?,
            Kind::Wbmp => extras(
                image_extras::wbmp::WbmpDecoder::new(Cursor::new(bytes)),
                info,
            )
            .map_err(named)?,
            _ => {
                let format = kind
                    .image_format()
                    .ok_or_else(|| named("no decoder".into()))?;
                let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
                reader.limits(limits());
                let d = reader.into_decoder().map_err(|e| named(e.to_string()))?;
                run(d, info).map_err(named)?
            }
        };
    extra_facts(bytes, &mut out.info);
    Ok(out)
}

fn extras<D: ImageDecoder>(d: image::ImageResult<D>, info: Info) -> Result<Decoded, String> {
    let mut d = d.map_err(|e| e.to_string())?;
    d.set_limits(limits()).map_err(|e| e.to_string())?;
    run(d, info)
}

fn ani_sub(i: usize, frame: &[u8]) -> SubImage {
    let (w, h) = ico::IconDir::read(Cursor::new(frame))
        .ok()
        .and_then(|d| d.entries().first().map(|e| (e.width(), e.height())))
        .unwrap_or((0, 0));
    SubImage {
        width: w,
        height: h,
        label: format!("frame {}", i + 1),
    }
}

/// Facts a format's own reader gives beyond the pixels: APNG frame count, TIFF pages and EXIF, icon sizes,
/// EXR layers.
fn extra_facts(bytes: &[u8], info: &mut Info) {
    match info.kind {
        Kind::Png => {
            if let Some(n) = apng_frames(bytes) {
                info.frames = n;
                info.notes.push("animated PNG (APNG)".into());
            }
        }
        Kind::Tiff => {
            info.frames = tiff_pages(bytes);
            if info.exif.is_empty() {
                info.exif = exif_fields_container(bytes);
            }
        }
        Kind::Ico | Kind::Cur => {
            if let Ok(dir) = ico::IconDir::read(Cursor::new(bytes)) {
                info.subimages = dir
                    .entries()
                    .iter()
                    .map(|e| {
                        let mut label = if e.is_png() {
                            "PNG".to_owned()
                        } else {
                            format!("{}bpp BMP", e.bits_per_pixel())
                        };
                        if let Some((x, y)) = e.cursor_hotspot() {
                            label.push_str(&format!(", hotspot {x},{y}"));
                        }
                        SubImage {
                            width: e.width(),
                            height: e.height(),
                            label,
                        }
                    })
                    .collect();
            }
        }
        Kind::Exr => {
            if let Ok(meta) = exr::meta::MetaData::read_from_buffered(Cursor::new(bytes), false) {
                info.layers = meta
                    .headers
                    .iter()
                    .map(|h| {
                        let name = h
                            .own_attributes
                            .layer_name
                            .as_ref()
                            .map_or("(main)".to_owned(), |n| n.to_string());
                        let chans: Vec<String> =
                            h.channels.list.iter().map(|c| c.name.to_string()).collect();
                        format!(
                            "{name} {}\u{d7}{} [{}]{}",
                            h.layer_size.0,
                            h.layer_size.1,
                            chans.join(", "),
                            if h.deep {
                                " (deep data, not shown)"
                            } else {
                                ""
                            }
                        )
                    })
                    .collect();
                if info.layers.len() > 1 {
                    info.notes
                        .push("multi-part EXR: the first RGBA layer is shown".into());
                }
            }
        }
        _ => {}
    }
    if info.icc_bytes.is_some() {
        info.notes
            .push("embedded ICC profile ignored: samples shown as sRGB".into());
    }
}

/// `num_frames` of an APNG's `acTL` chunk (before the first `IDAT`), else `None`.
pub fn apng_frames(png: &[u8]) -> Option<u32> {
    let mut i = 8;
    while i + 8 <= png.len() {
        let len = u32be(png, i)? as usize;
        let ty = png.get(i + 4..i + 8)?;
        if ty == b"acTL" {
            return u32be(png, i + 8);
        }
        if ty == b"IDAT" {
            return None;
        }
        i = i.checked_add(12 + len)?;
    }
    None
}

/// Pages (IFDs) of a TIFF, walked without decoding pixels; at least 1, at most 10 000.
pub fn tiff_pages(bytes: &[u8]) -> u32 {
    let Ok(mut d) = tiff::decoder::Decoder::new(Cursor::new(bytes)) else {
        return 1;
    };
    let mut n = 1;
    while n < 10_000 && d.more_images() && d.next_image().is_ok() {
        n += 1;
    }
    n
}

const EXIF_TAGS: &[exif::Tag] = &[
    exif::Tag::Make,
    exif::Tag::Model,
    exif::Tag::LensModel,
    exif::Tag::Software,
    exif::Tag::Artist,
    exif::Tag::Copyright,
    exif::Tag::ImageDescription,
    exif::Tag::DateTimeOriginal,
    exif::Tag::DateTime,
    exif::Tag::Orientation,
    exif::Tag::ExposureTime,
    exif::Tag::FNumber,
    exif::Tag::PhotographicSensitivity,
    exif::Tag::FocalLength,
    exif::Tag::ColorSpace,
    exif::Tag::XResolution,
    exif::Tag::YResolution,
    exif::Tag::ResolutionUnit,
    exif::Tag::GPSLatitude,
    exif::Tag::GPSLongitude,
];

fn exif_fields(e: &exif::Exif) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for tag in EXIF_TAGS {
        if let Some(f) = e.get_field(*tag, exif::In::PRIMARY) {
            let mut v = f.display_value().with_unit(e).to_string();
            v.truncate(200);
            out.push((tag.to_string(), v));
        }
    }
    out
}

fn exif_fields_raw(raw: Vec<u8>) -> Vec<(String, String)> {
    exif::Reader::new()
        .read_raw(raw)
        .map(|e| exif_fields(&e))
        .unwrap_or_default()
}

fn exif_fields_container(bytes: &[u8]) -> Vec<(String, String)> {
    exif::Reader::new()
        .read_from_container(&mut Cursor::new(bytes))
        .map(|e| exif_fields(&e))
        .unwrap_or_default()
}

fn icns_decode(bytes: &[u8], mut info: Info) -> Result<Decoded, String> {
    let family = icns::IconFamily::read(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let mut types = family.available_icons();
    types.sort_by_key(|t| std::cmp::Reverse(t.pixel_width() * t.pixel_height()));
    info.subimages = types
        .iter()
        .map(|t| SubImage {
            width: t.pixel_width(),
            height: t.pixel_height(),
            label: format!("{} @{}x", t.ostype(), t.pixel_density()),
        })
        .collect();
    let mut last_err = "no icon element".to_owned();
    for t in &types {
        check_size(
            t.pixel_width(),
            t.pixel_height(),
            u64::from(t.pixel_width()) * u64::from(t.pixel_height()) * 4,
        )?;
        match family.get_icon_with_type(*t) {
            Ok(icon) => {
                let rgba = icon.convert_to(icns::PixelFormat::RGBA);
                let img =
                    RgbaImage::from_raw(rgba.width(), rgba.height(), rgba.into_data().into_vec())
                        .ok_or("icns: bad pixel buffer")?;
                info.color = "Rgba8".into();
                info.channels = 4;
                info.alpha = true;
                info.width = img.width();
                info.height = img.height();
                return Ok(Decoded {
                    image: DynamicImage::ImageRgba8(img),
                    info,
                });
            }
            Err(e) => last_err = format!("{}: {e}", t.ostype()),
        }
    }
    Err(last_err)
}

/// Every frame, page or icon size of `bytes` (at most `max`, capped at [`MAX_FRAMES`]), labelled, 8-bit; a
/// single-image file gives one entry.
pub fn frames(bytes: &[u8], kind: Kind, max: usize) -> Result<Vec<(String, DynamicImage)>, String> {
    let max = max.clamp(1, MAX_FRAMES);
    let named = |e: String| format!("{}: {e}", kind.name());
    match kind {
        Kind::Ico | Kind::Cur => {
            let dir = ico::IconDir::read(Cursor::new(bytes)).map_err(|e| named(e.to_string()))?;
            let mut out = Vec::new();
            for e in dir.entries().iter().take(max) {
                check_size(
                    e.width(),
                    e.height(),
                    u64::from(e.width()) * u64::from(e.height()) * 4,
                )
                .map_err(named)?;
                let icon = e.decode().map_err(|e| named(e.to_string()))?;
                let img = RgbaImage::from_raw(icon.width(), icon.height(), icon.into_rgba_data())
                    .ok_or_else(|| named("bad pixel buffer".into()))?;
                out.push((
                    format!(
                        "{}\u{d7}{} {}bpp",
                        e.width(),
                        e.height(),
                        e.bits_per_pixel()
                    ),
                    img.into(),
                ));
            }
            Ok(out)
        }
        Kind::Icns => {
            let family =
                icns::IconFamily::read(Cursor::new(bytes)).map_err(|e| named(e.to_string()))?;
            let mut out = Vec::new();
            for t in family.available_icons().into_iter().take(max) {
                if let Ok(icon) = family.get_icon_with_type(t) {
                    let rgba = icon.convert_to(icns::PixelFormat::RGBA);
                    if let Some(img) = RgbaImage::from_raw(
                        rgba.width(),
                        rgba.height(),
                        rgba.into_data().into_vec(),
                    ) {
                        out.push((
                            format!("{} {}\u{d7}{}", t.ostype(), img.width(), img.height()),
                            img.into(),
                        ));
                    }
                }
            }
            Ok(out)
        }
        Kind::Ani => {
            let a = ani::parse(bytes).map_err(named)?;
            let mut out = Vec::new();
            for (i, f) in a.frames.iter().take(max).enumerate() {
                let d = decode(f, ico_like(f).unwrap_or(Kind::Ico))?;
                out.push((format!("frame {}", i + 1), d.image));
            }
            Ok(out)
        }
        Kind::Tiff => tiff_frames(bytes, max).map_err(named),
        Kind::Png | Kind::Gif | Kind::WebP => {
            use image::AnimationDecoder;
            let cur = Cursor::new(bytes);
            let frames: Vec<image::Frame> = match kind {
                Kind::Png => {
                    let mut d = image::codecs::png::PngDecoder::with_limits(cur, limits())
                        .map_err(|e| named(e.to_string()))?;
                    if !d.is_apng().unwrap_or(false) {
                        return Ok(vec![("image".into(), decode(bytes, kind)?.image)]);
                    }
                    let (w, h) = d.dimensions();
                    check_size(w, h, u64::from(w) * u64::from(h) * 4).map_err(named)?;
                    d.set_limits(limits()).map_err(|e| named(e.to_string()))?;
                    take_frames(
                        d.apng().map_err(|e| named(e.to_string()))?.into_frames(),
                        max,
                    )
                }
                Kind::Gif => {
                    let d = image::codecs::gif::GifDecoder::new(cur)
                        .map_err(|e| named(e.to_string()))?;
                    let (w, h) = d.dimensions();
                    check_size(w, h, u64::from(w) * u64::from(h) * 4).map_err(named)?;
                    take_frames(d.into_frames(), max)
                }
                _ => {
                    let d = image::codecs::webp::WebPDecoder::new(cur)
                        .map_err(|e| named(e.to_string()))?;
                    if !d.has_animation() {
                        return Ok(vec![("image".into(), decode(bytes, kind)?.image)]);
                    }
                    let (w, h) = d.dimensions();
                    check_size(w, h, u64::from(w) * u64::from(h) * 4).map_err(named)?;
                    take_frames(d.into_frames(), max)
                }
            };
            Ok(frames
                .into_iter()
                .enumerate()
                .map(|(i, f)| {
                    let (num, den) = f.delay().numer_denom_ms();
                    let ms = num.checked_div(den).unwrap_or(0);
                    (
                        format!("frame {} ({ms} ms)", i + 1),
                        DynamicImage::ImageRgba8(f.into_buffer()),
                    )
                })
                .collect())
        }
        _ => Ok(vec![("image".into(), decode(bytes, kind)?.image)]),
    }
}

fn take_frames(frames: image::Frames<'_>, max: usize) -> Vec<image::Frame> {
    frames.take(max).map_while(Result::ok).collect()
}

fn tiff_frames(bytes: &[u8], max: usize) -> Result<Vec<(String, DynamicImage)>, String> {
    use tiff::ColorType as T;
    use tiff::decoder::{Decoder, DecodingResult};
    let mut d = Decoder::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let mut page = 1;
    loop {
        let (w, h) = d.dimensions().map_err(|e| e.to_string())?;
        let ct = d.colortype().map_err(|e| e.to_string())?;
        check_size(w, h, u64::from(w) * u64::from(h) * 8)?;
        let label = format!("page {page} {w}\u{d7}{h}");
        let img: Option<DynamicImage> = match (d.read_image().map_err(|e| e.to_string())?, ct) {
            (DecodingResult::U8(v), T::Gray(8)) => {
                image::GrayImage::from_raw(w, h, v).map(Into::into)
            }
            (DecodingResult::U8(v), T::GrayA(8)) => {
                image::GrayAlphaImage::from_raw(w, h, v).map(Into::into)
            }
            (DecodingResult::U8(v), T::RGB(8)) => {
                image::RgbImage::from_raw(w, h, v).map(Into::into)
            }
            (DecodingResult::U8(v), T::RGBA(8)) => RgbaImage::from_raw(w, h, v).map(Into::into),
            (DecodingResult::U16(v), T::Gray(16)) => {
                image::ImageBuffer::<image::Luma<u16>, _>::from_raw(w, h, v)
                    .map(DynamicImage::ImageLuma16)
            }
            (DecodingResult::U16(v), T::RGB(16)) => {
                image::ImageBuffer::<image::Rgb<u16>, _>::from_raw(w, h, v)
                    .map(DynamicImage::ImageRgb16)
            }
            (DecodingResult::U16(v), T::RGBA(16)) => {
                image::ImageBuffer::<image::Rgba<u16>, _>::from_raw(w, h, v)
                    .map(DynamicImage::ImageRgba16)
            }
            _ => None,
        };
        match img {
            Some(img) => out.push((label, normalise(img).0)),
            None if page == 1 => out.push((label, decode(bytes, Kind::Tiff)?.image)),
            None => out.push((
                format!("{label} ({ct:?}: not rendered)"),
                DynamicImage::new_rgba8(1, 1),
            )),
        }
        page += 1;
        if out.len() >= max || !d.more_images() {
            break;
        }
        d.next_image().map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// The frames laid out in a grid on a light checkerboard (so alpha shows), each scaled down to fit a `cell`
/// px square (never up), with an 8 px gap; row-major in the order given.
pub fn contact_sheet(frames: &[(String, DynamicImage)], cell: u32) -> RgbaImage {
    let n = frames.len().max(1) as u32;
    let cols = (f64::from(n).sqrt().ceil() as u32).max(1);
    let rows = n.div_ceil(cols);
    let largest = frames
        .iter()
        .map(|(_, f)| f.width().max(f.height()))
        .max()
        .unwrap_or(1);
    let cell = cell.min(largest).max(16);
    let gap = 8;
    let (w, h) = (cols * (cell + gap) + gap, rows * (cell + gap) + gap);
    let mut sheet = RgbaImage::from_fn(w, h, |x, y| {
        if (x / 8 + y / 8) % 2 == 0 {
            image::Rgba([236, 236, 236, 255])
        } else {
            image::Rgba([250, 250, 250, 255])
        }
    });
    for (i, (_, f)) in frames.iter().enumerate() {
        let i = i as u32;
        let tile = if f.width() > cell || f.height() > cell {
            f.resize(cell, cell, image::imageops::FilterType::Triangle)
                .to_rgba8()
        } else {
            f.to_rgba8()
        };
        let x0 = gap + (i % cols) * (cell + gap) + (cell - tile.width()) / 2;
        let y0 = gap + (i / cols) * (cell + gap) + (cell - tile.height()) / 2;
        image::imageops::overlay(&mut sheet, &tile, i64::from(x0), i64::from(y0));
    }
    sheet
}

/// `img` as PNG bytes.
pub fn to_png(img: &DynamicImage) -> Result<Vec<u8>, String> {
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .map_err(|e| format!("png encode: {e}"))?;
    Ok(out.into_inner())
}

/// `img` as JPEG bytes at `quality`, alpha flattened onto white.
pub fn to_jpeg(img: &DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    let rgb = if img.color().has_alpha() {
        let rgba = img.to_rgba8();
        image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
            let p = rgba.get_pixel(x, y).0;
            let a = u16::from(p[3]);
            image::Rgb(
                [p[0], p[1], p[2]].map(|c| ((u16::from(c) * a + 255 * (255 - a)) / 255) as u8),
            )
        })
    } else {
        img.to_rgb8()
    };
    let mut out = Vec::new();
    DynamicImage::ImageRgb8(rgb)
        .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
            &mut out, quality,
        ))
        .map_err(|e| format!("jpeg encode: {e}"))?;
    Ok(out)
}
