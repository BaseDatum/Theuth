//! AVIF stills through `avif-parse` (container) and `avif-decode` (AV1 via `rav1d`, pure Rust). The AV1 sequence
//! header is read first so an oversized image is refused before the decoder allocates frames.

use image::RgbaImage;
use serde_json::{Value, json};

use crate::{Decoded, Error, Result, check_size, guarded};

fn err(e: impl std::fmt::Display) -> Error {
    Error::Parse(format!("AVIF: {e}"))
}

fn parse(bytes: &[u8]) -> Result<(avif_parse::AvifData, avif_parse::AV1Metadata)> {
    let data = avif_parse::read_avif(&mut &bytes[..]).map_err(err)?;
    let md = data.primary_item_metadata().map_err(err)?;
    Ok((data, md))
}

pub(crate) fn inspect(bytes: &[u8]) -> Result<Value> {
    guarded("AVIF", || {
        let (data, md) = parse(bytes)?;
        let sub = match (md.monochrome, md.chroma_subsampling) {
            (true, _) => "4:0:0 (monochrome)",
            (false, (true, true)) => "4:2:0",
            (false, (true, false)) => "4:2:2",
            _ => "4:4:4",
        };
        Ok(json!({
            "width": md.max_frame_width.get(),
            "height": md.max_frame_height.get(),
            "bit_depth": md.bit_depth,
            "chroma_subsampling": sub,
            "av1_profile": md.seq_profile,
            "still_picture": md.still_picture,
            "alpha": data.alpha_item.is_some(),
            "premultiplied_alpha": data.premultiplied_alpha,
            "hdr_content_light_level": data.content_light_level.as_ref().map(|c| json!({
                "max_cll": c.max_content_light_level, "max_fall": c.max_pic_average_light_level})),
            "mastering_display": data.mastering_display.is_some(),
        }))
    })
}

fn to8(v: u16, max: u16) -> u8 {
    ((u32::from(v) * 255 + u32::from(max) / 2) / u32::from(max.max(1))) as u8
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Decoded> {
    guarded("AVIF", || {
        let (_, md) = parse(bytes)?;
        check_size(md.max_frame_width.get(), md.max_frame_height.get())?;
        let depth = md.bit_depth;
        if depth > 8 {
            // avif-decode 3.0.0 returns wrong colours for our 10-bit fixture (libheif decodes it correctly): refuse
            // rather than show a wrong picture.
            return Err(Error::Unsupported(format!(
                "{depth}-bit AVIF: the pure-Rust decoder only decodes 8-bit AVIF correctly; file_inspect still reads its header"
            )));
        }
        let max16 = u16::MAX;
        let dec = avif_decode::Decoder::from_avif(bytes).map_err(err)?;
        let img = dec.to_image().map_err(err)?;
        let notes = Vec::new();
        let out = match img {
            avif_decode::Image::Rgb8(i) => from_iter(
                i.width(),
                i.height(),
                i.pixels().map(|p| [p.r, p.g, p.b, 255]),
            ),
            avif_decode::Image::Rgba8(i) => from_iter(
                i.width(),
                i.height(),
                i.pixels().map(|p| [p.r, p.g, p.b, p.a]),
            ),
            avif_decode::Image::Gray8(i) => from_iter(
                i.width(),
                i.height(),
                i.pixels().map(|p| [p.value(), p.value(), p.value(), 255]),
            ),
            avif_decode::Image::Rgb16(i) => from_iter(
                i.width(),
                i.height(),
                i.pixels()
                    .map(|p| [to8(p.r, max16), to8(p.g, max16), to8(p.b, max16), 255]),
            ),
            avif_decode::Image::Rgba16(i) => from_iter(
                i.width(),
                i.height(),
                i.pixels().map(|p| {
                    [
                        to8(p.r, max16),
                        to8(p.g, max16),
                        to8(p.b, max16),
                        to8(p.a, max16),
                    ]
                }),
            ),
            avif_decode::Image::Gray16(i) => from_iter(
                i.width(),
                i.height(),
                i.pixels().map(|p| {
                    let v = to8(p.value(), max16);
                    [v, v, v, 255]
                }),
            ),
        }?;
        Ok(Decoded { image: out, notes })
    })
}

fn from_iter(w: usize, h: usize, px: impl Iterator<Item = [u8; 4]>) -> Result<RgbaImage> {
    let (w, h) = (
        u32::try_from(w).map_err(err)?,
        u32::try_from(h).map_err(err)?,
    );
    check_size(w, h)?;
    let buf: Vec<u8> = px.flatten().collect();
    RgbaImage::from_raw(w, h, buf).ok_or_else(|| Error::Parse("AVIF: pixel count mismatch".into()))
}
