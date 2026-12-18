//! JPEG 2000 (JP2/JPX container or raw J2K/J2C codestream) through `hayro-jpeg2000` (pure Rust). An image over the
//! decode limit is decoded at a lower wavelet resolution level instead of being refused.

use hayro_jpeg2000::{ColorSpace, DecodeSettings, Image};
use image::{DynamicImage, ImageDecoder};
use serde_json::{Value, json};

use crate::{Decoded, Error, Result, check_size, guarded};

/// Long side asked for when the full image is over the limit.
const REDUCED_SIDE: u32 = 4096;

fn err(e: impl std::fmt::Display) -> Error {
    Error::Parse(format!("JPEG 2000: {e}"))
}

fn color_space(c: &ColorSpace) -> String {
    match c {
        ColorSpace::Gray => "gray".into(),
        ColorSpace::RGB => "rgb".into(),
        ColorSpace::CMYK => "cmyk".into(),
        ColorSpace::Unknown { num_channels } => format!("unknown ({num_channels} channels)"),
        ColorSpace::Icc {
            num_channels,
            profile,
        } => format!("icc ({num_channels} channels, {} bytes)", profile.len()),
    }
}

pub(crate) fn inspect(bytes: &[u8]) -> Result<Value> {
    guarded("JPEG 2000", || {
        let img = Image::new(bytes, &DecodeSettings::default()).map_err(err)?;
        Ok(json!({
            "container": if bytes.starts_with(&[0xFF, 0x4F]) { "codestream (j2k/j2c)" } else { "jp2/jpx" },
            "width": img.width(),
            "height": img.height(),
            "bit_depth": img.original_bit_depth(),
            "color_space": color_space(img.color_space()),
            "channels": img.color_space().num_channels(),
            "alpha": img.has_alpha(),
            "original_color_type": format!("{:?}", img.original_color_type()),
        }))
    })
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Decoded> {
    guarded("JPEG 2000", || {
        let full = Image::new(bytes, &DecodeSettings::default()).map_err(err)?;
        let (fw, fh) = (full.width(), full.height());
        let mut notes = Vec::new();
        let img = match check_size(fw, fh) {
            Ok(()) => full,
            Err(Error::TooLarge(_)) => {
                let settings = DecodeSettings {
                    target_resolution: Some((REDUCED_SIDE, REDUCED_SIDE)),
                    ..Default::default()
                };
                let reduced = Image::new(bytes, &settings).map_err(err)?;
                check_size(reduced.width(), reduced.height())?;
                notes.push(format!(
                    "decoded at a reduced resolution level: {}\u{d7}{} of {fw}\u{d7}{fh}",
                    reduced.width(),
                    reduced.height()
                ));
                reduced
            }
            Err(e) => return Err(e),
        };
        let color = img.color_space().clone();
        if matches!(color, ColorSpace::Unknown { .. }) {
            return Err(Error::Unsupported(format!(
                "JPEG 2000 colour space {}",
                color_space(&color)
            )));
        }
        if matches!(color, ColorSpace::CMYK) {
            notes.push("CMYK converted to sRGB with a generic profile".into());
        }
        let total = img.total_bytes();
        if total > crate::MAX_PIXELS * 4 {
            return Err(Error::TooLarge(format!(
                "JPEG 2000 needs {} MB to decode",
                total >> 20
            )));
        }
        let dynimg = DynamicImage::from_decoder(img).map_err(err)?;
        Ok(Decoded {
            image: dynimg.to_rgba8(),
            notes,
        })
    })
}
