//! Validated image files for tool output (17 §1, 52 §5.3/§7.1): the one
//! ingress every producer that turns bytes into a `ToolOutput.files` entry
//! goes through. Content is validated by decoding, never by extension or
//! MIME label; the file lands content-addressed under the caller's output
//! directory so an overwritten source path still yields a distinct snapshot.

use std::borrow::Cow;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader, Limits};

/// Largest encoded image accepted at ingress ([`validate_bytes`], MCP, snapshots).
pub const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;

/// Largest encoded image [`fit`] sends: Bedrock's 3.75 MB, the lowest common
/// provider limit (Anthropic 5 MB, OpenAI 20 MB).
pub const SEND_MAX_BYTES: u64 = 3_750_000;

/// Longest side `read_file`/`read_url` scale an image to: `computer_screenshot`'s
/// `max_edge` default, Anthropic's recommended long edge (larger is downscaled
/// by the provider anyway).
pub const MAX_EDGE: u32 = 1568;

/// Longest side any provider accepts at all (Anthropic: 8000 px); the
/// [`for_provider`] guard scales anything larger down to it.
pub const PROVIDER_MAX_SIDE: u32 = 8000;

/// All four web-native raster MIME types theuth recognises natively.
pub const ALL_MIMES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Web-native raster MIME types excluding GIF (for providers that reject `image/gif`).
pub const NO_GIF_MIMES: &[&str] = &["image/png", "image/jpeg", "image/webp"];

/// What one provider accepts of an image part: encoded bytes, long side,
/// optional total pixels, and accepted media types. [`fit_to`] leaves
/// under-limit still images of an accepted media type untouched, and scales or
/// re-encodes anything else to fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageLimit {
    /// Most encoded bytes (decoded from base64, so a base64 limit is ×3/4 here).
    pub max_bytes: u64,
    /// Longest side in pixels.
    pub max_edge: u32,
    /// Most pixels in all (`width × height`); `None` when the provider names none.
    pub max_pixels: Option<u64>,
    /// Media types accepted untransformed (still frames only; animated images
    /// and any media type outside this allowlist are re-encoded to PNG or JPEG).
    pub mimes: &'static [&'static str],
}

impl ImageLimit {
    /// No size or pixel cap and all four native media types accepted: [`fit_to`]
    /// passes every still PNG/JPEG/GIF/WebP through untransformed and only
    /// flattens animated images (animated GIF/WebP, APNG) to their first frame.
    pub const NONE: Self = Self {
        max_bytes: u64::MAX,
        max_edge: u32::MAX,
        max_pixels: None,
        mimes: ALL_MIMES,
    };

    /// Whether an image of `len` encoded bytes and `dims` pixels is within the limit.
    #[must_use]
    pub fn admits(&self, len: u64, dims: (u32, u32)) -> bool {
        len <= self.max_bytes
            && dims.0.max(dims.1) <= self.max_edge
            && self
                .max_pixels
                .is_none_or(|p| u64::from(dims.0) * u64::from(dims.1) <= p)
    }

    /// Whether `mime` is in this limit's accepted media-type allowlist.
    #[must_use]
    pub fn admits_mime(&self, mime: &str) -> bool {
        self.mimes.iter().any(|m| m.eq_ignore_ascii_case(mime))
    }
}

/// Largest side the decoder will consider; providers reject far smaller.
const MAX_SIDE: u32 = 10_000;

/// Largest side [`fit`] decodes before scaling (a full-page screenshot is
/// tall); the decoder's allocation limit still bounds memory.
const FIT_MAX_SIDE: u32 = 20_000;

/// Decoder allocation cap for [`fit`] (an RGBA 8000×8000 is 256 MiB).
const DECODE_MAX_ALLOC: u64 = 256 * 1024 * 1024;

/// Largest source file [`for_provider`] reads before scaling.
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;

/// JPEG quality of a re-encoded image.
const JPEG_QUALITY: u8 = 85;

/// Web-native raster formats theuth recognises directly; per-provider media
/// type acceptance is enforced by [`ImageLimit::mimes`] at send time.
const SUPPORTED: [ImageFormat; 4] = [
    ImageFormat::Png,
    ImageFormat::Jpeg,
    ImageFormat::Gif,
    ImageFormat::WebP,
];

fn format_of(mime: &str) -> Result<ImageFormat, String> {
    ImageFormat::from_mime_type(mime)
        .filter(|f| SUPPORTED.contains(f))
        .ok_or_else(|| format!("{mime} is not a supported image type (png, jpeg, gif, webp)"))
}

/// The supported format of `bytes`, from their magic bytes (never a name or label).
#[must_use]
pub fn sniff(bytes: &[u8]) -> Option<ImageFormat> {
    image::guess_format(bytes)
        .ok()
        .filter(|f| SUPPORTED.contains(f))
}

/// A known image format theuth cannot send (`TIFF`, `ICO`, `CUR`, `BMP`,
/// `HEIC`, `AVIF`), from its magic bytes; checked tightly enough that a text
/// file starting with "BM" is not one. `read_file` decodes most of these
/// itself first ([`foreign_kind`]).
#[must_use]
pub fn unsupported_kind(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"II*\0") || b.starts_with(b"MM\0*") {
        return Some("TIFF");
    }
    if b.len() >= 6 && b.starts_with(&[0, 0, 1, 0]) && b[4..6] != [0, 0] {
        return Some("ICO");
    }
    if b.len() >= 10 && b.starts_with(&[0, 0, 2, 0]) && b[4..6] != [0, 0] && b[9] == 0 {
        return Some("CUR");
    }
    if b.len() >= 14 && b.starts_with(b"BM") && b[6..10] == [0; 4] {
        return Some("BMP");
    }
    if b.len() >= 12 && &b[4..8] == b"ftyp" {
        return match &b[8..12] {
            b"heic" | b"heix" | b"hevc" | b"heim" | b"heis" | b"mif1" | b"msf1" => Some("HEIC"),
            b"avif" | b"avis" => Some("AVIF"),
            _ => None,
        };
    }
    None
}

/// A raster image no provider takes as it is but [`imagecodecs`] decodes
/// (TIFF, BMP, ICO/CUR/ANI, TGA, DDS, HDR, EXR, PNM/PFM, QOI, PCX, SGI, Sun
/// raster, XBM, XPM, WBMP, ICNS, farbfeld), from its content; `ext` (lowercase)
/// only decides the signature-less TGA and WBMP. `None` for PNG/JPEG/GIF/WebP
/// ([`sniff`]) and for svgz, which is vector text.
#[must_use]
pub fn foreign_kind(bytes: &[u8], ext: Option<&str>) -> Option<imagecodecs::Kind> {
    imagecodecs::detect(bytes, ext).filter(|k| !k.web_native() && *k != imagecodecs::Kind::Svgz)
}

/// [`tool_output`] for a [`foreign_kind`] image: decoded (bounded, HDR
/// tone-mapped, 16-bit reduced, first frame/page or largest icon), encoded as
/// PNG, then fitted and saved as any image. The header names the source:
/// `[read_file a.tif: image/tiff 64×48, 9.1 kB; TIFF 64×48 Rgb16, 16-bit
/// reduced to 8; shown as image/png]`, plus a `file_render` hint when there
/// are more frames, pages or sizes than the one shown. Blocking.
pub fn foreign_tool_output(
    tool: &str,
    shown: &str,
    bytes: &[u8],
    kind: imagecodecs::Kind,
    dir: &Path,
) -> anyhow::Result<crate::ToolOutput> {
    let d = imagecodecs::decode(bytes, kind).map_err(|e| anyhow::anyhow!("{shown}: {e}"))?;
    let png = imagecodecs::to_png(&d.image).map_err(|e| anyhow::anyhow!("{shown}: {e}"))?;
    let f = fit(&png, MAX_EDGE).map_err(|e| anyhow::anyhow!("{shown}: {e}"))?;
    let path = save_fitted(&f, dir)?;
    let i = &d.info;
    let mut text = format!(
        "[{tool} {shown}: {} {}\u{d7}{}, {}; {}; shown as {}",
        kind.mime(),
        i.width,
        i.height,
        platform::fmt::bytes(bytes.len() as u64),
        i.summary(),
        f.mime
    );
    if let Some((w, h)) = f.scaled {
        text.push_str(&format!(" scaled to {w}\u{d7}{h}"));
    }
    let more = i.frames.max(i.subimages.len() as u32);
    if more > 1 {
        text.push_str(&format!(
            "; file_render draws all {more} as a contact sheet"
        ));
    }
    text.push(']');
    for n in i.notes.iter().filter(|n| !n.starts_with("embedded ICC")) {
        text.push_str(&format!("\n{n}"));
    }
    for l in &i.layers {
        text.push_str(&format!("\nlayer: {l}"));
    }
    Ok(crate::ToolOutput {
        files: vec![path],
        ..crate::ToolOutput::ok(text)
    })
}

/// An image ready to attach: [`fit`]'s result.
#[derive(Debug)]
pub struct Fitted<'a> {
    /// What to send: the source bytes when they already fit, else re-encoded.
    pub bytes: Cow<'a, [u8]>,
    /// MIME of `bytes`.
    pub mime: &'static str,
    /// Pixel size of the source.
    pub source: (u32, u32),
    /// Pixel size of `bytes` when it was scaled down.
    pub scaled: Option<(u32, u32)>,
}

/// `bytes` as an image within `max_edge` and [`SEND_MAX_BYTES`]. Format from
/// the magic bytes; the image is decoded (a corrupt file is an error here, not
/// a provider 400 later) under side and allocation limits. Any still PNG, JPEG,
/// GIF, or WebP already within the limits passes through untransformed (exact
/// original bytes and media type, without re-encoding for EXIF orientation).
/// Animated images (animated GIF, animated WebP, APNG) are flattened to a still
/// PNG of their first frame because no vision provider processes multi-frame
/// image parts and OpenAI rejects animated GIFs. Anything over the limits has
/// EXIF orientation applied before scaling to `max_edge` and re-encoding: JPEG
/// stays JPEG, the rest becomes PNG, then JPEG (alpha flattened onto white),
/// then half the size while still over the byte cap. Errors carry no payload
/// text.
pub fn fit(bytes: &[u8], max_edge: u32) -> Result<Fitted<'_>, String> {
    fit_to(
        bytes,
        &ImageLimit {
            max_bytes: SEND_MAX_BYTES,
            max_edge,
            max_pixels: None,
            mimes: ALL_MIMES,
        },
    )
}

/// Whether `bytes` of `format` carry multiple animation frames (APNG `acTL`
/// before `IDAT`, GIF with >1 image descriptor, or WebP `VP8X` animation flag).
fn is_animated(bytes: &[u8], format: ImageFormat) -> bool {
    match format {
        ImageFormat::Png => is_animated_png(bytes),
        ImageFormat::Gif => is_animated_gif(bytes),
        ImageFormat::WebP => is_animated_webp(bytes),
        _ => false,
    }
}

fn is_animated_png(bytes: &[u8]) -> bool {
    let mut pos = 8; // PNG signature
    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let kind = &bytes[pos + 4..pos + 8];
        if kind == b"acTL" {
            return true;
        }
        if kind == b"IDAT" || kind == b"IEND" {
            return false;
        }
        let Some(next) = pos.checked_add(12).and_then(|p| p.checked_add(len)) else {
            return false;
        };
        pos = next;
    }
    false
}

fn is_animated_gif(bytes: &[u8]) -> bool {
    if bytes.len() < 13 || (&bytes[..6] != b"GIF87a" && &bytes[..6] != b"GIF89a") {
        return false;
    }
    let packed = bytes[10];
    let mut pos = 13usize;
    if packed & 0x80 != 0 {
        let gct = 3usize << ((packed & 0x07) + 1);
        pos = pos.saturating_add(gct);
    }
    let mut frames = 0u32;
    while pos < bytes.len() {
        match bytes[pos] {
            0x3B => break, // Trailer
            0x21 => {
                // Extension block: introducer (1) + label (1) + data sub-blocks
                pos = pos.saturating_add(2);
                while pos < bytes.len() {
                    let n = bytes[pos] as usize;
                    pos += 1;
                    if n == 0 {
                        break;
                    }
                    pos = pos.saturating_add(n);
                }
            }
            0x2C => {
                // Image descriptor (10 bytes) + optional LCT + LZW min code size (1) + sub-blocks
                frames += 1;
                if frames > 1 {
                    return true;
                }
                if pos + 10 > bytes.len() {
                    break;
                }
                let lct_packed = bytes[pos + 9];
                pos += 10;
                if lct_packed & 0x80 != 0 {
                    let lct = 3usize << ((lct_packed & 0x07) + 1);
                    pos = pos.saturating_add(lct);
                }
                if pos >= bytes.len() {
                    break;
                }
                pos += 1; // LZW minimum code size
                while pos < bytes.len() {
                    let n = bytes[pos] as usize;
                    pos += 1;
                    if n == 0 {
                        break;
                    }
                    pos = pos.saturating_add(n);
                }
            }
            _ => break,
        }
    }
    false
}

fn is_animated_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 21
        && &bytes[0..4] == b"RIFF"
        && &bytes[8..12] == b"WEBP"
        && &bytes[12..16] == b"VP8X"
        && (bytes[20] & 0x02) != 0
}

/// [`fit`] against an arbitrary [`ImageLimit`]: a still image whose media type
/// is in `limit.mimes` and whose size/dimensions are within `limit` is returned
/// untransformed (`Cow::Borrowed`); anything else (animated, unsupported media
/// type for this provider, or over limit) has EXIF orientation applied, is
/// scaled to the edge and pixel limits with its aspect ratio kept, re-encoded
/// to PNG/JPEG, and halved while still over the byte limit.
pub fn fit_to<'a>(bytes: &'a [u8], limit: &ImageLimit) -> Result<Fitted<'a>, String> {
    let max_bytes = limit.max_bytes;
    let format = sniff(bytes).ok_or("not a supported image (png, jpeg, gif, webp)")?;
    let mime = format.to_mime_type();
    let invalid = |e: image::ImageError| format!("invalid {mime}: {e}");
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(FIT_MAX_SIDE);
    limits.max_image_height = Some(FIT_MAX_SIDE);
    limits.max_alloc = Some(DECODE_MAX_ALLOC);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(invalid)?;
    // `into_decoder` checks the sides only, and `from_decoder` allocates
    // `total_bytes` unchecked: a few-MB file claiming 20 000×20 000 would ask
    // for 1.6 GB. Refuse it here, before any pixel buffer exists.
    let need = decoder.total_bytes();
    if need > DECODE_MAX_ALLOC {
        return Err(format!(
            "{mime} would need {} MB to decode (limit {} MB)",
            need >> 20,
            DECODE_MAX_ALLOC >> 20
        ));
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(invalid)?;
    let (w, h) = img.dimensions();
    let source = match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (h, w),
        _ => (w, h),
    };
    if !is_animated(bytes, format)
        && limit.admits_mime(mime)
        && limit.admits(bytes.len() as u64, source)
    {
        return Ok(Fitted {
            bytes: Cow::Borrowed(bytes),
            mime,
            source,
            scaled: None,
        });
    }
    img.apply_orientation(orientation);
    if source.0.max(source.1) > limit.max_edge {
        img = img.resize(limit.max_edge, limit.max_edge, FilterType::Triangle);
    }
    if let Some(max_pixels) = limit.max_pixels {
        let (w, h) = img.dimensions();
        let px = u64::from(w) * u64::from(h);
        if px > max_pixels {
            // Round down on both sides so the product stays within the limit.
            let k = (max_pixels as f64 / px as f64).sqrt();
            let side = |n: u32| ((f64::from(n) * k).floor() as u32).max(1);
            img = img.resize_exact(side(w), side(h), FilterType::Triangle);
        }
    }
    let (mut out, mut mime) = if (format == ImageFormat::Jpeg && !img.color().has_alpha())
        || (!limit.admits_mime("image/png") && limit.admits_mime("image/jpeg"))
    {
        (jpeg(&img)?, "image/jpeg")
    } else {
        (png(&img)?, "image/png")
    };
    if out.len() as u64 > max_bytes && mime == "image/png" {
        (out, mime) = (jpeg(&img)?, "image/jpeg");
    }
    while out.len() as u64 > max_bytes && img.width().min(img.height()) > 64 {
        img = img.resize(img.width() / 2, img.height() / 2, FilterType::Triangle);
        out = jpeg(&img)?;
        mime = "image/jpeg";
    }
    if out.len() as u64 > max_bytes {
        return Err(format!(
            "still over {:.2} MB after scaling",
            max_bytes as f64 / 1e6
        ));
    }
    let size = img.dimensions();
    Ok(Fitted {
        bytes: Cow::Owned(out),
        mime,
        source,
        scaled: (size != source).then_some(size),
    })
}

/// Whether `bytes` (a still image of a supported format) is over `limit` in
/// bytes or in the pixel size its header declares: the cheap test before the
/// decode [`fit_to`] needs. `false` when the header cannot be read — the
/// provider's own error is then the answer.
#[must_use]
pub fn exceeds(bytes: &[u8], limit: &ImageLimit) -> bool {
    if bytes.len() as u64 > limit.max_bytes {
        return true;
    }
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok())
        .is_some_and(|d| !limit.admits(bytes.len() as u64, d))
}

fn png(img: &DynamicImage) -> Result<Vec<u8>, String> {
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .map_err(|e| format!("png encode: {e}"))?;
    Ok(out.into_inner())
}

/// JPEG of `img`, alpha flattened onto white (JPEG has none).
fn jpeg(img: &DynamicImage) -> Result<Vec<u8>, String> {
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
        .write_with_encoder(JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY))
        .map_err(|e| format!("jpeg encode: {e}"))?;
    Ok(out)
}

/// The bytes and MIME to send for the file at `path` (17 §3.1, 52 §5.3): the
/// one guard every attachment and tool image passes before it is stored and
/// sent. `None` when its magic bytes are not a supported image (a PDF goes
/// its own way); otherwise [`fit`] to [`PROVIDER_MAX_SIDE`] and
/// [`SEND_MAX_BYTES`], so nothing a provider rejects for size, animation or
/// a corrupt payload leaves. Blocking (decode/encode): callers run it on a
/// blocking thread.
pub fn for_provider(path: &Path) -> anyhow::Result<Option<(Vec<u8>, &'static str)>> {
    if sniff(&read_regular(path, 64)?).is_none() {
        return Ok(None);
    }
    let bytes = read_regular(path, MAX_SOURCE_BYTES + 1)?;
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        anyhow::bail!("exceeds {} MB", MAX_SOURCE_BYTES >> 20);
    }
    let fitted = fit(&bytes, PROVIDER_MAX_SIDE).map_err(anyhow::Error::msg)?;
    let mime = fitted.mime;
    Ok(Some(match fitted.bytes {
        Cow::Borrowed(_) => (bytes, mime),
        Cow::Owned(out) => (out, mime),
    }))
}

/// The bytes and MIME of the image the user attached at `path`: [`fit_to`]
/// with [`ImageLimit::NONE`], so any still PNG, JPEG, GIF, or WebP is kept
/// untransformed as attached (original bytes and media type, whatever its size),
/// and only animated images (animated GIF/WebP, APNG) are flattened to a still
/// PNG of their first frame. Per-provider size caps and media-type allowlists
/// are applied by the request builder ([`fit_to`]); the stored attachment is
/// never touched. An image whose header reads but that is too big for the
/// decoder here is passed through unchanged; one whose header does not read is
/// the error. `None` when the magic bytes are not a supported image. Blocking
/// (decode/encode).
pub fn for_attachment(path: &Path) -> anyhow::Result<Option<(Vec<u8>, &'static str)>> {
    let Some(format) = sniff(&read_regular(path, 64)?) else {
        return Ok(None);
    };
    let bytes = read_regular(path, u64::MAX)?;
    match fit_to(&bytes, &ImageLimit::NONE) {
        Ok(fitted) => {
            let mime = fitted.mime;
            Ok(Some(match fitted.bytes {
                Cow::Borrowed(_) => (bytes, mime),
                Cow::Owned(out) => (out, mime),
            }))
        }
        Err(e) => {
            let header_reads = ImageReader::with_format(Cursor::new(&bytes), format)
                .into_dimensions()
                .is_ok();
            if header_reads {
                Ok(Some((bytes, format.to_mime_type())))
            } else {
                Err(anyhow::Error::msg(e))
            }
        }
    }
}

/// `bytes` is a complete, decodable image of the format `mime` claims and at
/// most [`MAX_IMAGE_BYTES`] long. Decoding is bounded by [`MAX_SIDE`] and the
/// decoder's allocation limit, so a hostile header cannot make this allocate
/// past that. The error never contains payload text.
pub fn validate_bytes(bytes: &[u8], mime: &str) -> Result<(), String> {
    let format = format_of(mime)?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(format!(
            "{:.1} MB exceeds {} MB",
            bytes.len() as f64 / (1024.0 * 1024.0),
            MAX_IMAGE_BYTES >> 20
        ));
    }
    let sniffed = image::guess_format(bytes).map_err(|_| "not a recognized image".to_owned())?;
    if sniffed != format {
        return Err(format!(
            "content is {} but was labeled {mime}",
            sniffed.to_mime_type()
        ));
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    reader.limits(limits);
    reader
        .decode()
        .map(drop)
        .map_err(|e| format!("invalid {mime}: {e}"))
}

/// Validate, then write `bytes` as `<dir>/<sha256[..16]>.<ext>` (extension
/// from the format, never from a remote name). An existing file with that
/// name is reused only if it holds exactly these bytes; anything else there
/// (truncated, tampered, a leftover) is replaced. The write goes through a
/// per-call temp file and a rename, so a concurrent reader of the returned
/// path sees either nothing or the whole image, never a partial one.
pub fn save(bytes: &[u8], mime: &str, dir: &Path) -> anyhow::Result<PathBuf> {
    validate_bytes(bytes, mime).map_err(anyhow::Error::msg)?;
    write_blob(bytes, mime, dir)
}

/// [`save`] for an image [`fit`] already decoded: no second decode.
pub fn save_fitted(f: &Fitted<'_>, dir: &Path) -> anyhow::Result<PathBuf> {
    write_blob(&f.bytes, f.mime, dir)
}

/// The result of `tool` reading image `bytes` (`read_file`, `read_url`):
/// [`fit`] to [`MAX_EDGE`], saved under `dir` ([`save_fitted`]) and
/// attached as the tool's picture; the text is one header line,
/// `[<tool> <shown>: image/png 1600×1100, 12.3 kB]` plus `; scaled to W×H`
/// when it was downscaled (or `; re-encoded as <mime>` when only the bytes
/// changed). An undecodable or still-oversize image is the error. Blocking.
pub fn tool_output(
    tool: &str,
    shown: &str,
    bytes: &[u8],
    dir: &Path,
) -> anyhow::Result<crate::ToolOutput> {
    let source_mime = sniff(bytes).map_or("image", |f| f.to_mime_type());
    let f = fit(bytes, MAX_EDGE).map_err(|e| anyhow::anyhow!("{shown}: {e}"))?;
    let path = save_fitted(&f, dir)?;
    let (w, h) = f.source;
    let mut text = format!(
        "[{tool} {shown}: {source_mime} {w}\u{d7}{h}, {}",
        platform::fmt::bytes(bytes.len() as u64)
    );
    match f.scaled {
        Some((w, h)) => text.push_str(&format!("; scaled to {w}\u{d7}{h}")),
        None if f.mime != source_mime => text.push_str(&format!("; re-encoded as {}", f.mime)),
        None => {}
    }
    text.push(']');
    Ok(crate::ToolOutput {
        files: vec![path],
        ..crate::ToolOutput::ok(text)
    })
}

/// The result of `tool` reading a HEIC/HEIF or camera RAW file (`kind` from
/// [`photocodecs::sniff`]): decoded by the OS codec or the pure-Rust fallback
/// (a RAW's embedded preview when it is big enough), scaled to [`MAX_EDGE`],
/// then [`tool_output`]'s picture; the header names the source format, its
/// size and the decoder. Blocking.
pub fn photo_output(
    tool: &str,
    shown: &str,
    bytes: &[u8],
    kind: photocodecs::Kind,
    dir: &Path,
) -> anyhow::Result<crate::ToolOutput> {
    let req = photocodecs::Request {
        max_edge: Some(MAX_EDGE),
        deadline: Some(std::time::Instant::now() + std::time::Duration::from_secs(60)),
        ..photocodecs::Request::default()
    };
    let pic = photocodecs::decode(bytes, kind, &req)
        .map_err(|e| anyhow::anyhow!("{shown}: {} {e}", kind.label()))?;
    let jpeg =
        photocodecs::encode_jpeg(&pic.image, 90).map_err(|e| anyhow::anyhow!("{shown}: {e}"))?;
    let f = fit(&jpeg, MAX_EDGE).map_err(|e| anyhow::anyhow!("{shown}: {e}"))?;
    let path = save_fitted(&f, dir)?;
    let (w, h) = pic.source;
    let (sw, sh) = f.scaled.unwrap_or(f.source);
    let mut text = format!(
        "[{tool} {shown}: {} {w}\u{d7}{h}, {}; decoded by {}",
        kind.mime(),
        platform::fmt::bytes(bytes.len() as u64),
        pic.decoder
    );
    if (sw, sh) != (w, h) {
        text.push_str(&format!("; shown at {sw}\u{d7}{sh}"));
    }
    text.push(']');
    Ok(crate::ToolOutput {
        files: vec![path],
        ..crate::ToolOutput::ok(text)
    })
}

/// A picture format no provider takes as it is but theuth decodes itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decodable {
    /// HEIC/HEIF or camera RAW ([`photocodecs`]: OS codec first, pure Rust fallback).
    Photo(photocodecs::Kind),
    /// JPEG XL, JPEG 2000, AVIF, PSD/PSB, KTX/KTX2/Basis/DDS textures ([`imagecodecs_modern`]).
    Modern(imagecodecs_modern::Kind),
    /// TIFF, BMP, ICO/CUR/ANI, TGA, HDR/EXR, PNM, ... ([`foreign_kind`]).
    Raster(imagecodecs::Kind),
}

/// What `bytes` decode as, by content (`ext`, lowercase, only for the
/// signature-less TGA/WBMP). Order matters: a TIFF-based camera RAW (DNG,
/// CR2, NEF, ...) is taken before plain TIFF, and the modern texture decoder
/// before the classic one, which also claims (non-DX10) DDS. `None` for
/// PNG/JPEG/GIF/WebP ([`sniff`]), svgz and everything else.
#[must_use]
pub fn decodable(bytes: &[u8], ext: Option<&str>) -> Option<Decodable> {
    photocodecs::sniff(bytes)
        .map(Decodable::Photo)
        .or_else(|| imagecodecs_modern::sniff(bytes).map(Decodable::Modern))
        .or_else(|| foreign_kind(bytes, ext).map(Decodable::Raster))
}

/// [`tool_output`] for a [`decodable`] picture: decoded, fitted and saved;
/// the header names the source format (and the decoder or decode notes).
/// Blocking.
pub fn decoded_output(
    tool: &str,
    shown: &str,
    bytes: &[u8],
    kind: Decodable,
    dir: &Path,
) -> anyhow::Result<crate::ToolOutput> {
    match kind {
        Decodable::Photo(k) => photo_output(tool, shown, bytes, k, dir),
        Decodable::Raster(k) => foreign_tool_output(tool, shown, bytes, k, dir),
        Decodable::Modern(k) => {
            let (png, d) = imagecodecs_modern::to_png(bytes, k)
                .map_err(|e| anyhow::anyhow!("{shown}: {} image: {e}", k.name()))?;
            let mut out = tool_output(tool, shown, &png, dir)?;
            out.content.push_str(&format!(
                "\n[decoded from {} ({})",
                k.name(),
                platform::fmt::bytes(bytes.len() as u64)
            ));
            for n in d.notes {
                out.content.push_str("; ");
                out.content.push_str(&n);
            }
            out.content.push(']');
            Ok(out)
        }
    }
}

/// The main picture of a [`decodable`] file and its source size: a photo's
/// OS/fallback decode (at most `max_edge` on its long side when given), the
/// first frame / composite / mip 0 otherwise, 8-bit. Blocking.
pub fn decode_image(
    bytes: &[u8],
    kind: Decodable,
    max_edge: Option<u32>,
) -> anyhow::Result<(image::DynamicImage, (u32, u32))> {
    Ok(match kind {
        Decodable::Photo(k) => {
            let req = photocodecs::Request {
                max_edge,
                deadline: Some(std::time::Instant::now() + std::time::Duration::from_secs(60)),
                ..photocodecs::Request::default()
            };
            let pic = photocodecs::decode(bytes, k, &req)
                .map_err(|e| anyhow::anyhow!("{} {e}", k.label()))?;
            (image::DynamicImage::ImageRgba8(pic.image), pic.source)
        }
        Decodable::Modern(k) => {
            let d = imagecodecs_modern::decode(bytes, k)
                .map_err(|e| anyhow::anyhow!("{} image: {e}", k.name()))?;
            let dims = d.image.dimensions();
            (image::DynamicImage::ImageRgba8(d.image), dims)
        }
        Decodable::Raster(k) => {
            let d = imagecodecs::decode(bytes, k).map_err(anyhow::Error::msg)?;
            let dims = (d.info.width, d.info.height);
            (d.image, dims)
        }
    })
}

/// A [`decodable`] picture as one PNG/JPEG image a provider takes, fitted to
/// [`MAX_EDGE`], with its MIME type: what a user attachment of such a file
/// becomes. Blocking.
pub fn decoded_picture(bytes: &[u8], kind: Decodable) -> anyhow::Result<(Vec<u8>, &'static str)> {
    let (img, _) = decode_image(bytes, kind, Some(MAX_EDGE))?;
    let png = imagecodecs::to_png(&img).map_err(anyhow::Error::msg)?;
    let f = fit(&png, MAX_EDGE).map_err(anyhow::Error::msg)?;
    Ok((f.bytes.into_owned(), f.mime))
}

fn write_blob(bytes: &[u8], mime: &str, dir: &Path) -> anyhow::Result<PathBuf> {
    let ext = format_of(mime)
        .map_err(anyhow::Error::msg)?
        .extensions_str()[0];
    let hex = platform::sha256::hex(bytes);
    let stem = &hex[..16];
    let path = dir.join(format!("{stem}.{ext}"));
    if read_regular(&path, bytes.len() as u64 + 1).is_ok_and(|held| held == bytes) {
        return Ok(path);
    }
    std::fs::create_dir_all(dir)?;
    platform::files::write_atomic(&path, bytes)?;
    Ok(path)
}

/// Up to `max` bytes of the regular file at `path` (pass one more than the
/// bound to detect oversize). Anything that is not a regular file is refused
/// before it is opened; on Unix the open is also non-blocking and the handle
/// re-checked, so a FIFO swapped in after the stat cannot hang the caller.
fn read_regular(path: &Path, max: u64) -> anyhow::Result<Vec<u8>> {
    if !std::fs::metadata(path)?.is_file() {
        anyhow::bail!("not a regular file");
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        anyhow::bail!("not a regular file");
    }
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Copy the image at `path` into `dir` as a content-addressed snapshot
/// ([`save`]): a regular file, read with a [`MAX_IMAGE_BYTES`] bound, whose
/// format comes from its bytes. Later overwrites of `path` cannot touch the
/// returned file.
pub fn snapshot(path: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let bytes =
        read_regular(path, MAX_IMAGE_BYTES + 1).map_err(|e| anyhow::anyhow!("{name}: {e}"))?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        anyhow::bail!("{name}: exceeds {} MB", MAX_IMAGE_BYTES >> 20);
    }
    let format = image::guess_format(&bytes)
        .ok()
        .filter(|f| SUPPORTED.contains(f))
        .ok_or_else(|| anyhow::anyhow!("{name}: not a supported image"))?;
    save(&bytes, format.to_mime_type(), dir).map_err(|e| anyhow::anyhow!("{name}: {e}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use image::{Rgb, RgbImage};

    use super::*;

    /// A real `w`×`h` image encoded as `format`, one flat colour `c`.
    pub(crate) fn encoded(format: ImageFormat, w: u32, h: u32, c: u8) -> Vec<u8> {
        let img = RgbImage::from_pixel(w, h, Rgb([c, 0, 0]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    fn tmp() -> (tempfile::TempDir, PathBuf) {
        let guard = crate::test_dir("images");
        let dir = guard.path().to_path_buf();
        (guard, dir)
    }

    /// `w`×`h` PNG of pseudo-random pixels: incompressible, so large.
    fn noise_png(w: u32, h: u32) -> Vec<u8> {
        let mut s = 0x9e37_79b9u32;
        let img = RgbImage::from_fn(w, h, |_, _| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            let [a, b, c, _] = s.to_le_bytes();
            Rgb([a, b, c])
        });
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn fit_to_scales_to_the_pixel_limit_keeping_the_aspect_ratio() {
        let png = encoded(ImageFormat::Png, 400, 200, 7);
        let limit = ImageLimit {
            max_pixels: Some(20_000),
            ..ImageLimit::NONE
        };
        assert!(exceeds(&png, &limit));
        let f = fit_to(&png, &limit).unwrap();
        let (w, h) = f.scaled.expect("scaled");
        assert!(u64::from(w) * u64::from(h) <= 20_000, "{w}x{h}");
        assert!(w.abs_diff(2 * h) <= 2, "2:1 kept: {w}x{h}");
        // Within the limit: the very bytes, borrowed.
        let small = encoded(ImageFormat::Png, 100, 50, 7);
        assert!(!exceeds(&small, &limit));
        assert!(matches!(
            fit_to(&small, &limit).unwrap().bytes,
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn fit_to_fits_the_byte_limit_and_names_no_cap_of_its_own() {
        let png = noise_png(700, 500);
        let limit = ImageLimit {
            max_bytes: 100_000,
            ..ImageLimit::NONE
        };
        assert!(png.len() as u64 > limit.max_bytes);
        let f = fit_to(&png, &limit).unwrap();
        assert!(f.bytes.len() as u64 <= limit.max_bytes);
        let (w, h) = f.scaled.expect("scaled");
        assert!(w.abs_diff(h * 700 / 500) <= 2, "7:5 kept: {w}x{h}");
        // No limit at all: a still image is as it is, however large.
        let f = fit_to(&png, &ImageLimit::NONE).unwrap();
        assert!(matches!(f.bytes, Cow::Borrowed(_)));
    }

    #[test]
    fn for_attachment_keeps_a_large_image_as_attached() {
        let (_g, dir) = tmp();
        // Over SEND_MAX_BYTES, which `for_provider` would shrink.
        let big = noise_png(1400, 1000);
        assert!(big.len() as u64 > SEND_MAX_BYTES, "{}", big.len());
        let p = dir.join("big.png");
        std::fs::write(&p, &big).unwrap();
        assert_eq!(for_attachment(&p).unwrap(), Some((big, "image/png")));
        // Not an image: nothing to say.
        let t = dir.join("a.txt");
        std::fs::write(&t, b"text").unwrap();
        assert_eq!(for_attachment(&t).unwrap(), None);
        // A still GIF passes through unchanged; an animated GIF becomes a still PNG.
        let g = dir.join("still.gif");
        let still_gif = encoded(ImageFormat::Gif, 20, 10, 3);
        std::fs::write(&g, &still_gif).unwrap();
        assert_eq!(for_attachment(&g).unwrap(), Some((still_gif, "image/gif")));

        let ag = dir.join("anim.gif");
        std::fs::write(&ag, animated_gif(20, 10)).unwrap();
        let (bytes, mime) = for_attachment(&ag).unwrap().unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(sniff(&bytes), Some(ImageFormat::Png));
    }

    #[test]
    fn fit_keeps_what_fits_and_scales_or_reencodes_the_rest() {
        // Within both limits: the very bytes, borrowed.
        let png = encoded(ImageFormat::Png, 10, 4, 1);
        let f = fit(&png, MAX_EDGE).unwrap();
        assert!(matches!(f.bytes, Cow::Borrowed(_)));
        assert_eq!((f.mime, f.source, f.scaled), ("image/png", (10, 4), None));

        // Long side over the edge: scaled with the aspect kept, PNG stays PNG.
        let tall = encoded(ImageFormat::Png, 9000, 900, 1);
        let f = fit(&tall, PROVIDER_MAX_SIDE).unwrap();
        assert_eq!((f.mime, f.scaled), ("image/png", Some((8000, 800))));
        assert_eq!(sniff(&f.bytes), Some(ImageFormat::Png));

        // Pixels fit, bytes do not: re-encoded as JPEG under the cap, same size.
        let big = noise_png(1500, 1300);
        assert!(big.len() as u64 > MAX_IMAGE_BYTES, "{}", big.len());
        let f = fit(&big, MAX_EDGE).unwrap();
        assert_eq!((f.mime, f.scaled), ("image/jpeg", None));
        assert!(f.bytes.len() as u64 <= MAX_IMAGE_BYTES);

        // Not an image; a truncated one.
        assert!(
            fit(b"hello", MAX_EDGE)
                .unwrap_err()
                .contains("not a supported image")
        );
        assert!(
            fit(&png[..png.len() / 2], MAX_EDGE)
                .unwrap_err()
                .starts_with("invalid image/png")
        );
    }

    /// An under-limit still GIF passes through untransformed (original bytes
    /// and media type) through `fit`, `fit_to`, and `for_attachment`.
    #[test]
    fn under_limit_gif_passes_through() {
        let src = encoded(ImageFormat::Gif, 6, 4, 9);
        let f = fit(&src, MAX_EDGE).unwrap();
        assert!(matches!(f.bytes, Cow::Borrowed(_)));
        assert_eq!((f.mime, f.source, f.scaled), ("image/gif", (6, 4), None));
        assert_eq!(&*f.bytes, src.as_slice());

        let (_g, dir) = tmp();
        let p = dir.join("still.gif");
        std::fs::write(&p, &src).unwrap();
        assert_eq!(for_attachment(&p).unwrap(), Some((src, "image/gif")));
    }

    /// An under-limit still WebP passes through untransformed (original bytes
    /// and media type) through `fit`, `fit_to`, and `for_attachment`.
    #[test]
    fn under_limit_webp_passes_through() {
        let src = encoded(ImageFormat::WebP, 6, 4, 9);
        let f = fit(&src, MAX_EDGE).unwrap();
        assert!(matches!(f.bytes, Cow::Borrowed(_)));
        assert_eq!((f.mime, f.source, f.scaled), ("image/webp", (6, 4), None));
        assert_eq!(&*f.bytes, src.as_slice());

        let (_g, dir) = tmp();
        let p = dir.join("still.webp");
        std::fs::write(&p, &src).unwrap();
        assert_eq!(for_attachment(&p).unwrap(), Some((src, "image/webp")));
    }

    /// A 2-frame animated GIF (`w`x`h`).
    fn animated_gif(w: u32, h: u32) -> Vec<u8> {
        use image::codecs::gif::GifEncoder;
        use image::{Frame, Rgba, RgbaImage};
        let mut out = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut out);
            enc.encode_frame(Frame::new(RgbaImage::from_pixel(
                w,
                h,
                Rgba([10, 20, 30, 255]),
            )))
            .unwrap();
            enc.encode_frame(Frame::new(RgbaImage::from_pixel(
                w,
                h,
                Rgba([40, 50, 60, 255]),
            )))
            .unwrap();
        }
        out
    }

    /// A valid 2-frame animated WebP (`VP8X` with ANIM flag + `ANIM` + two `ANMF` chunks).
    fn animated_webp(w: u32, h: u32) -> Vec<u8> {
        let still = encoded(ImageFormat::WebP, w, h, 9);
        let mut frame_chunk = still[12..].to_vec();
        if frame_chunk.len() % 2 == 1 {
            frame_chunk.push(0);
        }
        let wm1 = (w - 1).to_le_bytes();
        let hm1 = (h - 1).to_le_bytes();

        let mut body = Vec::new();
        // VP8X (10 bytes): flags=0x02 (ANIM), 3 reserved, 24-bit (w-1), 24-bit (h-1)
        body.extend_from_slice(b"VP8X");
        body.extend_from_slice(&10u32.to_le_bytes());
        body.extend_from_slice(&[
            0x02, 0, 0, 0, wm1[0], wm1[1], wm1[2], hm1[0], hm1[1], hm1[2],
        ]);
        // ANIM (6 bytes): bgra=0, loop=0
        body.extend_from_slice(b"ANIM");
        body.extend_from_slice(&6u32.to_le_bytes());
        body.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        // Two ANMF frames wrapping the lossless VP8L frame chunk
        let anmf_len = (16 + frame_chunk.len()) as u32;
        for _ in 0..2 {
            body.extend_from_slice(b"ANMF");
            body.extend_from_slice(&anmf_len.to_le_bytes());
            body.extend_from_slice(&[
                0, 0, 0, // x/2
                0, 0, 0, // y/2
                wm1[0], wm1[1], wm1[2], // w-1
                hm1[0], hm1[1], hm1[2], // h-1
                100, 0, 0, // duration ms
                0, // flags
            ]);
            body.extend_from_slice(&frame_chunk);
        }

        let mut out = Vec::with_capacity(12 + body.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((4 + body.len()) as u32).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(&body);
        out
    }

    /// A media type outside the provider's allowlist is converted to PNG even
    /// when under the byte and dimension limits.
    #[test]
    fn unsupported_type_is_converted() {
        let gif = encoded(ImageFormat::Gif, 6, 4, 9);
        let no_gif = ImageLimit {
            mimes: NO_GIF_MIMES,
            ..ImageLimit::NONE
        };
        let f = fit_to(&gif, &no_gif).unwrap();
        assert!(matches!(f.bytes, Cow::Owned(_)));
        assert_eq!((f.mime, f.source, f.scaled), ("image/png", (6, 4), None));
        assert_eq!(sniff(&f.bytes), Some(ImageFormat::Png));

        let webp = encoded(ImageFormat::WebP, 6, 4, 9);
        let png_jpeg_only = ImageLimit {
            mimes: &["image/png", "image/jpeg"],
            ..ImageLimit::NONE
        };
        let f = fit_to(&webp, &png_jpeg_only).unwrap();
        assert!(matches!(f.bytes, Cow::Owned(_)));
        assert_eq!((f.mime, f.source, f.scaled), ("image/png", (6, 4), None));
        assert_eq!(sniff(&f.bytes), Some(ImageFormat::Png));
    }

    /// Animated GIF and animated WebP are flattened to a still PNG of the first
    /// frame (OpenAI rejects animated GIFs; no provider consumes multi-frame
    /// image parts).
    #[test]
    fn animated_gif_and_webp_become_still_png() {
        for (name, bytes) in [("gif", animated_gif(6, 4)), ("webp", animated_webp(6, 4))] {
            let f = fit(&bytes, MAX_EDGE).unwrap();
            assert!(matches!(f.bytes, Cow::Owned(_)), "{name}");
            assert_eq!(
                (f.mime, f.source, f.scaled),
                ("image/png", (6, 4), None),
                "{name}"
            );
            assert_eq!(sniff(&f.bytes), Some(ImageFormat::Png), "{name}");
        }
    }

    /// An over-limit still (GIF, WebP, or PNG) is downscaled and re-encoded
    /// to fit the limit with its aspect ratio kept.
    #[test]
    fn over_limit_still_is_downscaled() {
        for format in [ImageFormat::Gif, ImageFormat::WebP] {
            let src = encoded(format, 400, 200, 9);
            let f = fit(&src, 100).unwrap();
            assert!(matches!(f.bytes, Cow::Owned(_)), "{format:?}");
            assert_eq!(f.source, (400, 200), "{format:?}");
            assert_eq!(f.scaled, Some((100, 50)), "{format:?}");
            assert_eq!(f.mime, "image/png", "{format:?}");
            assert_eq!(
                image::load_from_memory(&f.bytes).unwrap().dimensions(),
                (100, 50),
                "{format:?}"
            );
        }
    }

    /// A header claiming 65535×65535 is refused by the decoder limits before
    /// any pixel buffer is allocated.
    #[test]
    fn decompression_bomb_header_is_an_error() {
        let mut gif = b"GIF89a\xff\xff\xff\xff\x00\x00\x00".to_vec();
        gif.extend_from_slice(b",\x00\x00\x00\x00\xff\xff\xff\xff\x00\x02\x02D\x01\x00;");
        let e = fit(&gif, MAX_EDGE).unwrap_err();
        assert!(e.starts_with("invalid image/gif"), "{e}");
    }

    /// A tiny GIF whose header claims 20 000×20 000 passes the side limit but
    /// would need 1.6 GB: refused before any pixel buffer is allocated.
    pub(crate) fn gif_20k() -> Vec<u8> {
        let mut gif = b"GIF89a\x20\x4e\x20\x4e\x00\x00\x00".to_vec();
        gif.extend_from_slice(b",\x00\x00\x00\x00\x20\x4e\x20\x4e\x00\x02\x02D\x01\x00;");
        gif
    }

    #[test]
    fn header_over_the_allocation_cap_is_refused() {
        let e = fit(&gif_20k(), MAX_EDGE).unwrap_err();
        assert_eq!(e, "image/gif would need 1525 MB to decode (limit 256 MB)");
    }

    /// An under-limit JPEG with an EXIF orientation tag passes through
    /// untransformed; when over limit and re-encoded, EXIF orientation is
    /// applied so the output is upright.
    #[test]
    fn exif_orientation_passthrough_and_downscale() {
        let jpg = encoded(ImageFormat::Jpeg, 4, 2, 200);
        let tiff: &[u8] = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        let mut app1 = vec![0xFF, 0xE1];
        app1.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
        app1.extend_from_slice(b"Exif\0\0");
        app1.extend_from_slice(tiff);
        let rotated = [&jpg[..2], &app1, &jpg[2..]].concat();

        // Under limit: exact original bytes, untouched.
        let f = fit(&rotated, MAX_EDGE).unwrap();
        assert_eq!(f.source, (2, 4));
        assert!(
            matches!(f.bytes, Cow::Borrowed(_)),
            "under limit passes through"
        );
        assert_eq!(&*f.bytes, rotated.as_slice());

        // Over limit: re-encoded upright (4x2 rotated 90 CW = 2x4 -> scaled to 1x2).
        let f = fit(&rotated, 2).unwrap();
        assert_eq!(f.source, (2, 4));
        assert!(matches!(f.bytes, Cow::Owned(_)), "re-encoded upright");
        assert_eq!(
            image::load_from_memory(&f.bytes).unwrap().dimensions(),
            (1, 2)
        );
    }

    /// An APNG (`acTL` before `IDAT`) is re-encoded to a still PNG.
    #[test]
    fn apng_is_not_passed_through() {
        let png = encoded(ImageFormat::Png, 3, 3, 5);
        // acTL chunk (1 frame, play forever) right after IHDR (8-byte
        // signature + 25-byte IHDR chunk), with its real CRC.
        let body = [b"acTL".as_slice(), &[0, 0, 0, 1, 0, 0, 0, 0]].concat();
        let crc = body.iter().fold(!0u32, |c, &b| {
            (0..8).fold(c ^ u32::from(b), |c, _| {
                if c & 1 == 1 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                }
            })
        });
        let actl = [&8u32.to_be_bytes()[..], &body, &(!crc).to_be_bytes()].concat();
        let apng = [&png[..33], &actl, &png[33..]].concat();
        let f = fit(&apng, MAX_EDGE).unwrap();
        assert!(matches!(f.bytes, Cow::Owned(_)));
        assert_eq!(f.mime, "image/png");
    }

    #[test]
    fn unsupported_kinds_are_named_and_text_is_not() {
        let bmp = [
            b"BM".as_slice(),
            &[0x46, 0, 0, 0, 0, 0, 0, 0, 0x36, 0, 0, 0],
        ]
        .concat();
        assert_eq!(unsupported_kind(&bmp), Some("BMP"));
        assert_eq!(unsupported_kind(b"II*\0\x08\0\0\0"), Some("TIFF"));
        assert_eq!(unsupported_kind(&[0, 0, 1, 0, 1, 0, 16, 16]), Some("ICO"));
        assert_eq!(
            unsupported_kind(b"\0\0\0\x18ftypheic\0\0\0\0"),
            Some("HEIC")
        );
        assert_eq!(unsupported_kind(b"BMW cars are fast, everyone says."), None);
        assert_eq!(unsupported_kind(&encoded(ImageFormat::Png, 2, 2, 1)), None);
    }

    #[test]
    fn for_provider_sniffs_content_and_bounds_size() {
        let (_g, dir) = tmp();
        std::fs::create_dir_all(&dir).unwrap();
        // A JPEG named `.png` is sent as the JPEG it is.
        let p = dir.join("shot.png");
        let jpg = encoded(ImageFormat::Jpeg, 8, 8, 3);
        std::fs::write(&p, &jpg).unwrap();
        assert_eq!(for_provider(&p).unwrap(), Some((jpg, "image/jpeg")));
        // Too tall for any provider: scaled to PROVIDER_MAX_SIDE.
        std::fs::write(&p, encoded(ImageFormat::Png, 120, 12_000, 3)).unwrap();
        let (bytes, mime) = for_provider(&p).unwrap().unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(
            image::load_from_memory(&bytes).unwrap().dimensions(),
            (80, 8000)
        );
        // Not an image (a PDF): left to its own path. Corrupt: an error.
        std::fs::write(&p, b"%PDF-1.7 not an image").unwrap();
        assert_eq!(for_provider(&p).unwrap(), None);
        let png = encoded(ImageFormat::Png, 8, 8, 3);
        std::fs::write(&p, &png[..png.len() - 20]).unwrap();
        assert!(for_provider(&p).is_err());
    }

    #[test]
    fn validate_accepts_real_images_and_rejects_the_rest() {
        assert_eq!(
            validate_bytes(&encoded(ImageFormat::Png, 2, 2, 1), "image/png"),
            Ok(())
        );
        assert_eq!(
            validate_bytes(&encoded(ImageFormat::Jpeg, 2, 2, 1), "image/jpeg"),
            Ok(())
        );
        assert_eq!(
            validate_bytes(&encoded(ImageFormat::Gif, 2, 2, 1), "image/gif"),
            Ok(())
        );
        assert_eq!(
            validate_bytes(&encoded(ImageFormat::WebP, 2, 2, 1), "image/webp"),
            Ok(())
        );
        // Label disagrees with content.
        assert_eq!(
            validate_bytes(&encoded(ImageFormat::Png, 2, 2, 1), "image/jpeg"),
            Err("content is image/png but was labeled image/jpeg".into())
        );
        // Unsupported label, even for a decodable format.
        assert!(
            validate_bytes(&encoded(ImageFormat::Png, 2, 2, 1), "image/bmp")
                .unwrap_err()
                .contains("not a supported image type")
        );
        // Not an image at all; a truncated one; an oversize one.
        assert_eq!(
            validate_bytes(b"hello", "image/png"),
            Err("not a recognized image".into())
        );
        let png = encoded(ImageFormat::Png, 8, 8, 1);
        assert!(
            validate_bytes(&png[..png.len() / 2], "image/png")
                .unwrap_err()
                .starts_with("invalid image/png")
        );
        let mut big = png.clone();
        big.resize(MAX_IMAGE_BYTES as usize + 1, 0);
        assert_eq!(
            validate_bytes(&big, "image/png"),
            Err("5.0 MB exceeds 5 MB".into())
        );
    }

    #[test]
    fn snapshot_captures_each_overwrite_distinctly() {
        let (_g, dir) = tmp();
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("shot.png");
        let out = dir.join("out");

        let a_bytes = encoded(ImageFormat::Png, 2, 2, 1);
        std::fs::write(&src, &a_bytes).unwrap();
        let a = snapshot(&src, &out).unwrap();
        assert_eq!(a.extension().unwrap(), "png");
        assert_eq!(std::fs::read(&a).unwrap(), a_bytes);

        // Same path, new content: a second file; the first still holds the old bytes.
        let b_bytes = encoded(ImageFormat::Png, 2, 2, 2);
        std::fs::write(&src, &b_bytes).unwrap();
        let b = snapshot(&src, &out).unwrap();
        assert_ne!(a, b);
        assert_eq!(std::fs::read(&a).unwrap(), a_bytes);
        assert_eq!(std::fs::read(&b).unwrap(), b_bytes);
        // Same content again: the same file, not a third.
        assert_eq!(snapshot(&src, &out).unwrap(), b);

        // Format comes from bytes: a JPEG named `.png` snapshots as `.jpg`.
        std::fs::write(&src, encoded(ImageFormat::Jpeg, 2, 2, 1)).unwrap();
        assert_eq!(snapshot(&src, &out).unwrap().extension().unwrap(), "jpg");

        // Not an image, missing, a directory, oversize.
        std::fs::write(&src, b"just text").unwrap();
        assert!(
            snapshot(&src, &out)
                .unwrap_err()
                .to_string()
                .contains("not a supported image")
        );
        assert!(snapshot(&dir.join("gone.png"), &out).is_err());
        assert!(
            snapshot(&dir, &out)
                .unwrap_err()
                .to_string()
                .contains("not a regular file")
        );
        let mut big = a_bytes.clone();
        big.resize(MAX_IMAGE_BYTES as usize + 1, 0);
        std::fs::write(&src, &big).unwrap();
        assert!(
            snapshot(&src, &out)
                .unwrap_err()
                .to_string()
                .contains("exceeds 5 MB")
        );
    }

    #[test]
    fn corrupted_existing_blob_is_replaced_not_served() {
        let (_g, dir) = tmp();
        let png = encoded(ImageFormat::Png, 2, 2, 1);
        let a = save(&png, "image/png", &dir).unwrap();
        // Truncated, tampered, and replaced by a non-file: each time the next
        // save restores the real bytes at the same content-addressed name.
        std::fs::write(&a, &png[..png.len() / 2]).unwrap();
        assert_eq!(save(&png, "image/png", &dir).unwrap(), a);
        assert_eq!(std::fs::read(&a).unwrap(), png);
        std::fs::write(&a, encoded(ImageFormat::Png, 2, 2, 9)).unwrap();
        assert_eq!(save(&png, "image/png", &dir).unwrap(), a);
        assert_eq!(std::fs::read(&a).unwrap(), png);
        std::fs::remove_file(&a).unwrap();
        std::fs::create_dir(&a).unwrap();
        assert!(save(&png, "image/png", &dir).is_err());
        std::fs::remove_dir(&a).unwrap();
        assert_eq!(save(&png, "image/png", &dir).unwrap(), a);
        // No temp files linger next to the blob.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn fifo_is_refused_without_blocking() {
        let (_g, dir) = tmp();
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("shot.png");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        // Nobody ever writes to it: a blocking open would hang here forever.
        assert!(
            snapshot(&fifo, &dir.join("out"))
                .unwrap_err()
                .to_string()
                .contains("not a regular file")
        );
    }
}
