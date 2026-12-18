//! Pure-Rust camera RAW through `flashraw`: the largest embedded preview (no demosaic) or a full develop (white
//! balance as shot, sRGB, orientation applied).

use flashraw::{CancelToken, DecodeOptions, FlashRaw, Limits, OutputFormat, PreviewEncoding};
use image::RgbaImage;

use crate::{Error, Mode, Request};

/// Previews below this long side are thumbnails, not a picture worth showing when no edge was asked for.
const MIN_PREVIEW_EDGE: u32 = 1024;

fn limits(req: &Request) -> Limits {
    let mut l = Limits::default();
    l.max_samples = l.max_samples.min(req.max_pixels.saturating_mul(4));
    l.max_output_pixels = Some(req.max_pixels);
    l
}

pub(crate) fn open<'a>(bytes: &'a [u8], req: &Request) -> Result<FlashRaw<'a>, Error> {
    FlashRaw::open_with(bytes, limits(req)).map_err(|e| Error::Decode(format!("flashraw: {e}")))
}

/// The largest decodable embedded preview when it is big enough for `req`; `Ok(None)` when there is none.
pub(crate) fn preview(bytes: &[u8], req: &Request) -> Result<Option<RgbaImage>, Error> {
    let raw = open(bytes, req)?;
    let want = match (req.mode, req.max_edge) {
        (Mode::Preview, _) => 1,
        (_, Some(e)) => e.min(MIN_PREVIEW_EDGE * 2),
        (_, None) => MIN_PREVIEW_EDGE,
    };
    let mut best: Option<&flashraw::PreviewInfo> = None;
    for p in raw.previews() {
        if !matches!(p.encoding, PreviewEncoding::Jpeg | PreviewEncoding::Rgb8) {
            continue;
        }
        if best.is_none_or(|b| {
            p.width.max(p.height) > b.width.max(b.height) || (b.width == 0 && p.length > b.length)
        }) {
            best = Some(p);
        }
    }
    let Some(p) = best else { return Ok(None) };
    // Headers of some previews carry no size: decode those and judge the pixels.
    if p.width.max(p.height) != 0 && p.width.max(p.height) < want {
        return Ok(None);
    }
    crate::check_deadline(req.deadline)?;
    let d = raw
        .decode_preview_rgb(p)
        .map_err(|e| Error::Decode(format!("preview: {e}")))?;
    if d.width.max(d.height) < want {
        return Ok(None);
    }
    let rgba: Vec<u8> = d
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|c| [c[0], c[1], c[2], 255])
        .collect();
    let img = RgbaImage::from_raw(d.width, d.height, rgba)
        .ok_or_else(|| Error::Decode("preview buffer is short".into()))?;
    Ok(Some(crate::orient(img, p.orientation as u32)))
}

/// Develop the sensor data to 8-bit sRGB.
pub(crate) fn develop(bytes: &[u8], req: &Request) -> Result<RgbaImage, Error> {
    let raw = open(bytes, req)?;
    let token = CancelToken::new();
    let t2 = token.clone();
    let mut opts = DecodeOptions::new(OutputFormat::Rgba8).with_cancel(token);
    opts.limits = limits(req);
    let frame = crate::with_watchdog(req.deadline, move || t2.cancel(), || raw.decode(opts));
    crate::check_deadline(req.deadline)?;
    let frame = frame.map_err(|e| Error::Decode(format!("flashraw: {e}")))?;
    let (w, h) = (frame.width(), frame.height());
    let data = frame
        .as_u8()
        .ok_or_else(|| Error::Decode("flashraw returned no 8-bit pixels".into()))?;
    RgbaImage::from_raw(w, h, data.to_vec())
        .ok_or_else(|| Error::Decode("develop buffer is short".into()))
}
