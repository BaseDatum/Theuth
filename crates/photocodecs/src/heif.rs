//! Pure-Rust HEIF decode through `heifer`: the primary image, transforms (irot/imir/clap) applied, converted to sRGB.

use image::RgbaImage;

use crate::{Error, Request};

pub(crate) fn decode(bytes: &[u8], req: &Request) -> Result<RgbaImage, Error> {
    let opts = heifer::Options::new().with_max_pixels(req.max_pixels);
    let control = heifer::DecodeControl::new();
    let c2 = control.clone();
    let img = crate::with_watchdog(
        req.deadline,
        move || c2.cancel(),
        || heifer::decode_srgb_rgba8_with_control(bytes, &opts, &control),
    );
    crate::check_deadline(req.deadline)?;
    let img = img.map_err(|e| Error::Decode(format!("heifer: {e}")))?;
    RgbaImage::from_raw(img.width, img.height, img.data)
        .ok_or_else(|| Error::Decode("heifer returned a short RGBA buffer".into()))
}

/// Size, depth, alpha, brand and item type, from the container only.
pub(crate) fn info(bytes: &[u8]) -> Option<heifer::ImageInfo> {
    heifer::read_info(bytes).ok()
}
