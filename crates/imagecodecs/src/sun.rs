//! Sun raster (`.ras`, `.sun`): a 32-byte big-endian header, an optional RGB colour map stored as three planes,
//! then rows padded to 16 bits, raw or byte-RLE (`0x80 n v` = n+1 × v, `0x80 0` = one 0x80). Depths 1, 8, 24
//! and 32; 24/32-bit pixels are BGR (XBGR) except in the RGB-format type 3.

use image::{DynamicImage, GrayImage, RgbImage};

use crate::{MAX_ALLOC, MAX_SIDE};

fn be(b: &[u8], i: usize) -> u32 {
    u32::from_be_bytes(b[i..i + 4].try_into().unwrap_or_default())
}

fn unrle(data: &[u8], want: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(want);
    let mut i = 0;
    while i < data.len() && out.len() < want {
        if data[i] == 0x80 {
            match data.get(i + 1) {
                Some(0) => {
                    out.push(0x80);
                    i += 2;
                }
                Some(&n) => {
                    let v = data.get(i + 2).copied().unwrap_or(0);
                    let n = (usize::from(n) + 1).min(want - out.len());
                    out.extend(std::iter::repeat_n(v, n));
                    i += 3;
                }
                None => break,
            }
        } else {
            out.push(data[i]);
            i += 1;
        }
    }
    out
}

pub(crate) fn decode(b: &[u8]) -> Result<DynamicImage, String> {
    if b.len() < 32 || be(b, 0) != 0x59a6_6a95 {
        return Err("not a Sun raster".into());
    }
    let (w, h, depth, ty, maptype, maplen) = (
        be(b, 4),
        be(b, 8),
        be(b, 12),
        be(b, 20),
        be(b, 24),
        be(b, 28),
    );
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err(format!("bad size {w}\u{d7}{h}"));
    }
    if u64::from(w) * u64::from(h) * 4 > MAX_ALLOC {
        return Err("too large to decode".into());
    }
    if !matches!(depth, 1 | 8 | 24 | 32) {
        return Err(format!("unsupported depth {depth}"));
    }
    if ty > 3 {
        return Err(format!("unsupported type {ty}"));
    }
    let map_end = 32usize
        .checked_add(maplen as usize)
        .filter(|e| *e <= b.len())
        .ok_or("truncated colour map")?;
    let map = &b[32..map_end];
    let palette: Option<Vec<[u8; 3]>> = (maptype == 1 && maplen >= 3).then(|| {
        let n = map.len() / 3;
        (0..n)
            .map(|i| [map[i], map[n + i], map[2 * n + i]])
            .collect()
    });
    let row_bytes = (w as usize * depth as usize).div_ceil(8);
    let stride = row_bytes + (row_bytes & 1);
    let want = stride * h as usize;
    let data = &b[map_end..];
    let px: Vec<u8> = if ty == 2 {
        unrle(data, want)
    } else {
        data[..data.len().min(want)].to_vec()
    };
    if px.len() < want {
        return Err("truncated pixel data".into());
    }
    let row = |y: u32| &px[y as usize * stride..y as usize * stride + row_bytes];
    Ok(match (depth, &palette) {
        (1, None) => DynamicImage::ImageLuma8(GrayImage::from_fn(w, h, |x, y| {
            let bit = (row(y)[x as usize / 8] >> (7 - x % 8)) & 1;
            image::Luma([if bit == 1 { 0 } else { 255 }])
        })),
        (1 | 8, Some(pal)) => DynamicImage::ImageRgb8(RgbImage::from_fn(w, h, |x, y| {
            let i = if depth == 1 {
                (row(y)[x as usize / 8] >> (7 - x % 8)) & 1
            } else {
                row(y)[x as usize]
            };
            image::Rgb(pal.get(usize::from(i)).copied().unwrap_or([0, 0, 0]))
        })),
        (8, None) => DynamicImage::ImageLuma8(GrayImage::from_fn(w, h, |x, y| {
            image::Luma([row(y)[x as usize]])
        })),
        _ => {
            let n = depth as usize / 8;
            let skip = if n == 4 { 1 } else { 0 };
            DynamicImage::ImageRgb8(RgbImage::from_fn(w, h, |x, y| {
                let p = &row(y)[x as usize * n + skip..x as usize * n + n];
                if ty == 3 {
                    image::Rgb([p[0], p[1], p[2]])
                } else {
                    image::Rgb([p[2], p[1], p[0]])
                }
            }))
        }
    })
}
