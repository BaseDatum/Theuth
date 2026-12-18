//! Portable float map: `PF` (RGB) or `Pf` (grey), width, height and a scale whose sign gives the byte order
//! (negative = little-endian), each followed by whitespace, then 32-bit float rows from the bottom up.

use image::{DynamicImage, ImageBuffer, Rgb32FImage};

use crate::{MAX_ALLOC, MAX_SIDE};

pub(crate) fn decode(b: &[u8]) -> Result<DynamicImage, String> {
    let mut pos = 0;
    let mut token = || -> Result<String, String> {
        while b.get(pos).is_some_and(u8::is_ascii_whitespace) {
            pos += 1;
        }
        let start = pos;
        while b.get(pos).is_some_and(|c| !c.is_ascii_whitespace()) {
            pos += 1;
        }
        if start == pos || pos - start > 32 {
            return Err("bad header".into());
        }
        Ok(String::from_utf8_lossy(&b[start..pos]).into_owned())
    };
    let channels = match token()?.as_str() {
        "PF" => 3usize,
        "Pf" => 1,
        _ => return Err("not a PFM".into()),
    };
    let w: u32 = token()?.parse().map_err(|_| "bad width")?;
    let h: u32 = token()?.parse().map_err(|_| "bad height")?;
    let scale: f32 = token()?.parse().map_err(|_| "bad scale")?;
    pos += 1; // the single whitespace byte ending the header
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err(format!("bad size {w}\u{d7}{h}"));
    }
    if u64::from(w) * u64::from(h) * 16 > MAX_ALLOC {
        return Err("too large to decode".into());
    }
    let n = w as usize * h as usize * channels;
    let data = b.get(pos..pos + n * 4).ok_or("truncated pixel data")?;
    let le = scale < 0.0;
    let sample = |i: usize| {
        let q: [u8; 4] = data[i * 4..i * 4 + 4].try_into().unwrap_or_default();
        if le {
            f32::from_le_bytes(q)
        } else {
            f32::from_be_bytes(q)
        }
    };
    let img: Rgb32FImage = ImageBuffer::from_fn(w, h, |x, y| {
        let i = ((h - 1 - y) as usize * w as usize + x as usize) * channels;
        if channels == 3 {
            image::Rgb([sample(i), sample(i + 1), sample(i + 2)])
        } else {
            let v = sample(i);
            image::Rgb([v, v, v])
        }
    });
    Ok(DynamicImage::ImageRgb32F(img))
}
