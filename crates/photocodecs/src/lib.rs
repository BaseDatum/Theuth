//! HEIC/HEIF and camera RAW pictures for `read_file` (`tools::images`) and the `formats-photo` family: one
//! decoder behind both surfaces. Content is sniffed from the bytes ([`sniff`]), never the extension. Decoding asks
//! the OS codec first (ImageIO on macOS/iOS, WIC on Windows), then the pure-Rust fallback (`heifer` for HEIF,
//! `flashraw` for RAW) where the OS codec is absent or fails. A RAW file's embedded preview is preferred when it is
//! big enough for the request ([`Mode::Auto`]); [`Mode::Develop`] always develops the sensor data (white balance as
//! shot, sRGB). Every decode is bounded by [`Request::max_pixels`] and [`Request::deadline`].

use std::time::Instant;

use image::RgbaImage;

#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(feature = "heic-rust")]
mod heif;
mod meta;
#[cfg(feature = "raw-rust")]
mod raw;
mod sniff;
#[cfg(windows)]
mod wic;

pub use meta::{ExifField, exif_fields, inspect, previews};
pub use sniff::{Kind, RawKind, sniff};

/// Largest picture decoded by default: 100 MP (a 50 MP camera is well inside; an RGBA buffer of it is 400 MB).
pub const DEFAULT_MAX_PIXELS: u64 = 100_000_000;

/// What to decode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// RAW: the largest embedded preview when it covers `max_edge` (or is at least 1024 px when no edge is set),
    /// else a full develop. HEIF: the primary image.
    #[default]
    Auto,
    /// RAW: the largest embedded preview only (no demosaic). HEIF: the primary image.
    Preview,
    /// RAW: develop the sensor data. HEIF: the primary image.
    Develop,
}

impl Mode {
    /// `"auto" | "preview" | "develop"`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "preview" => Some(Self::Preview),
            "develop" => Some(Self::Develop),
            _ => None,
        }
    }
}

/// Which decoders may run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backend {
    /// OS codec first, pure Rust when it is missing or fails.
    #[default]
    Auto,
    /// OS codec only (ImageIO, WIC).
    Os,
    /// Pure Rust only (heifer, flashraw).
    Rust,
}

impl Backend {
    /// `"auto" | "os" | "rust"`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "os" => Some(Self::Os),
            "rust" => Some(Self::Rust),
            _ => None,
        }
    }
}

/// A decode request.
#[derive(Clone, Debug)]
pub struct Request {
    /// Scale the long side down to this (never up); `None` = full size.
    pub max_edge: Option<u32>,
    /// What to decode.
    pub mode: Mode,
    /// Which decoders may run.
    pub backend: Backend,
    /// Refuse a source picture with more pixels than this (checked from the header before decoding).
    pub max_pixels: u64,
    /// Give up after this instant.
    pub deadline: Option<Instant>,
}

impl Default for Request {
    fn default() -> Self {
        Self {
            max_edge: None,
            mode: Mode::Auto,
            backend: Backend::Auto,
            max_pixels: DEFAULT_MAX_PIXELS,
            deadline: None,
        }
    }
}

/// A decoded picture: upright (orientation applied), 8-bit sRGB RGBA.
#[derive(Debug)]
pub struct Picture {
    /// The pixels.
    pub image: RgbaImage,
    /// Which decoder produced it: `"imageio"`, `"wic"`, `"heifer"`, `"flashraw"`, `"flashraw-preview"`.
    pub decoder: &'static str,
    /// Size of the source picture (developed size for RAW) as far as the header says; `(0, 0)` when unknown.
    pub source: (u32, u32),
    /// Why earlier decoders were skipped (one line each, no payload text).
    pub notes: Vec<String>,
}

/// Decode errors. Messages never carry payload bytes.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No decoder in this build handles this kind (feature off, or OS-only on a platform without one).
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// Malformed or undecodable file.
    #[error("decode failed: {0}")]
    Decode(String),
    /// Over [`Request::max_pixels`].
    #[error("too large: {0}")]
    TooLarge(String),
    /// Past [`Request::deadline`].
    #[error("timed out")]
    Timeout,
}

/// Decode `bytes` (of `kind`, from [`sniff`]) per `req`. Blocking.
pub fn decode(bytes: &[u8], kind: Kind, req: &Request) -> Result<Picture, Error> {
    let dims = meta::dimensions(bytes, kind);
    if let Some((w, h)) = dims {
        let px = u64::from(w) * u64::from(h);
        if px > req.max_pixels {
            return Err(Error::TooLarge(format!(
                "{w}\u{d7}{h} is over the {} pixel limit",
                req.max_pixels
            )));
        }
    }
    check_deadline(req.deadline)?;
    let mut notes = Vec::new();
    // A RAW preview is cheap and needs no codec: take it before asking the OS to demosaic.
    #[cfg(feature = "raw-rust")]
    if let Kind::Raw(_) = kind
        && req.mode != Mode::Develop
        && req.backend != Backend::Os
    {
        match raw::preview(bytes, req) {
            Ok(Some(img)) => return Ok(finish(img, "flashraw-preview", dims, notes, req)),
            Ok(None) if req.mode == Mode::Preview => {
                return Err(Error::Decode(
                    "no embedded preview large enough to decode".into(),
                ));
            }
            Ok(None) => {}
            Err(e) if req.mode == Mode::Preview => return Err(e),
            Err(e) => notes.push(format!("embedded preview: {e}")),
        }
    }
    if req.mode == Mode::Preview && matches!(kind, Kind::Raw(_)) && !cfg!(feature = "raw-rust") {
        return Err(Error::Unsupported(
            "RAW previews need the raw-rust feature".into(),
        ));
    }
    if req.backend != Backend::Rust {
        match os_decode(bytes, kind, req) {
            Ok(Some((img, name))) => return Ok(finish(img, name, dims, notes, req)),
            Ok(None) => {}
            Err(Error::Timeout) => return Err(Error::Timeout),
            Err(e) if req.backend == Backend::Os => return Err(e),
            Err(e) => notes.push(format!("OS codec: {e}")),
        }
        if req.backend == Backend::Os {
            return Err(Error::Unsupported(
                "no OS image codec on this platform".into(),
            ));
        }
    }
    check_deadline(req.deadline)?;
    let (img, name) = rust_decode(bytes, kind, req)?;
    Ok(finish(img, name, dims, notes, req))
}

/// The OS codec's picture, `None` on a platform without one.
#[allow(unused_variables)]
fn os_decode(
    bytes: &[u8],
    kind: Kind,
    req: &Request,
) -> Result<Option<(RgbaImage, &'static str)>, Error> {
    #[cfg(target_vendor = "apple")]
    return apple::decode(bytes, req.max_edge, kind.uti()).map(|i| Some((i, "imageio")));
    #[cfg(windows)]
    return wic::decode(bytes, req.max_edge).map(|i| {
        let i = if matches!(kind, Kind::Raw(_)) {
            orient(i, meta::exif_orientation(bytes, kind))
        } else {
            i
        };
        Some((i, "wic"))
    });
    #[cfg(not(any(target_vendor = "apple", windows)))]
    Ok(None)
}

#[allow(unused_variables)]
fn rust_decode(
    bytes: &[u8],
    kind: Kind,
    req: &Request,
) -> Result<(RgbaImage, &'static str), Error> {
    match kind {
        #[cfg(feature = "heic-rust")]
        Kind::Heif => heif::decode(bytes, req).map(|i| (i, "heifer")),
        #[cfg(feature = "raw-rust")]
        Kind::Raw(_) => raw::develop(bytes, req).map(|i| (i, "flashraw")),
        #[allow(unreachable_patterns)]
        _ => Err(Error::Unsupported(format!(
            "no pure-Rust {} decoder in this build",
            kind.label()
        ))),
    }
}

fn finish(
    img: RgbaImage,
    decoder: &'static str,
    dims: Option<(u32, u32)>,
    notes: Vec<String>,
    req: &Request,
) -> Picture {
    let source = dims.unwrap_or((img.width(), img.height()));
    let image = match req.max_edge {
        Some(edge) if img.width().max(img.height()) > edge => {
            let (w, h) = fit_size(img.width(), img.height(), edge);
            image::imageops::resize(&img, w, h, image::imageops::FilterType::Triangle)
        }
        _ => img,
    };
    Picture {
        image,
        decoder,
        source,
        notes,
    }
}

/// `(w, h)` scaled so the long side is `edge`, aspect kept, each side at least 1.
pub fn fit_size(w: u32, h: u32, edge: u32) -> (u32, u32) {
    let long = w.max(h).max(1);
    if long <= edge {
        return (w, h);
    }
    let s = f64::from(edge) / f64::from(long);
    (
        ((f64::from(w) * s).round() as u32).max(1),
        ((f64::from(h) * s).round() as u32).max(1),
    )
}

pub(crate) fn check_deadline(deadline: Option<Instant>) -> Result<(), Error> {
    match deadline {
        Some(d) if Instant::now() >= d => Err(Error::Timeout),
        _ => Ok(()),
    }
}

/// Run `f` with a cancel hook fired at `deadline` from a watchdog thread (the pure-Rust decoders poll a token).
#[cfg(any(feature = "heic-rust", feature = "raw-rust"))]
pub(crate) fn with_watchdog<T>(
    deadline: Option<Instant>,
    cancel: impl Fn() + Send,
    f: impl FnOnce() -> T,
) -> T {
    let Some(deadline) = deadline else { return f() };
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|s| {
        s.spawn(move || {
            let wait = deadline.saturating_duration_since(Instant::now());
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(wait) {
                cancel();
            }
        });
        let out = f();
        drop(tx);
        out
    })
}

/// Apply an EXIF orientation (1–8) to `img`.
pub fn orient(img: RgbaImage, orientation: u32) -> RgbaImage {
    use image::imageops as ops;
    match orientation {
        2 => ops::flip_horizontal(&img),
        3 => ops::rotate180(&img),
        4 => ops::flip_vertical(&img),
        5 => ops::flip_horizontal(&ops::rotate90(&img)),
        6 => ops::rotate90(&img),
        7 => ops::flip_horizontal(&ops::rotate270(&img)),
        8 => ops::rotate270(&img),
        _ => img,
    }
}

/// `pic` encoded as PNG.
pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|e| Error::Decode(format!("PNG encode: {e}")))?;
    Ok(out)
}

/// `pic` encoded as JPEG at `quality` (1–100); alpha flattened onto white.
pub fn encode_jpeg(img: &RgbaImage, quality: u8) -> Result<Vec<u8>, Error> {
    let rgb = image::RgbImage::from_fn(img.width(), img.height(), |x, y| {
        let p = img.get_pixel(x, y).0;
        let a = u16::from(p[3]);
        let mix = |c: u8| ((u16::from(c) * a + 255 * (255 - a)) / 255) as u8;
        image::Rgb([mix(p[0]), mix(p[1]), mix(p[2])])
    });
    let mut out = Vec::new();
    let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100));
    rgb.write_with_encoder(enc)
        .map_err(|e| Error::Decode(format!("JPEG encode: {e}")))?;
    Ok(out)
}
