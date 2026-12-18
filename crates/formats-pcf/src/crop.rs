//! Crop a set of same-size PNGs to their shared content box (plus padding), so compare pairs stay aligned.

use std::path::Path;

use formats::FmtError;

struct Img {
    w: usize,
    h: usize,
    channels: usize,
    color: png::ColorType,
    px: Vec<u8>,
}

fn err(e: impl std::fmt::Display) -> FmtError {
    FmtError::Other(format!("png: {e}"))
}

fn read(p: &Path) -> Result<Img, FmtError> {
    let mut d = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(p)?));
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = d.read_info().map_err(err)?;
    let mut px = vec![
        0;
        r.output_buffer_size()
            .ok_or_else(|| err("image too large"))?
    ];
    let info = r.next_frame(&mut px).map_err(err)?;
    px.truncate(info.buffer_size());
    Ok(Img {
        w: info.width as usize,
        h: info.height as usize,
        channels: info.color_type.samples(),
        color: info.color_type,
        px,
    })
}

fn write(p: &Path, img: &Img, x0: usize, y0: usize, x1: usize, y1: usize) -> Result<(), FmtError> {
    let (w, h) = (x1 - x0, y1 - y0);
    let mut enc = png::Encoder::new(
        std::io::BufWriter::new(std::fs::File::create(p)?),
        w as u32,
        h as u32,
    );
    enc.set_color(img.color);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().map_err(err)?;
    let c = img.channels;
    let mut out = Vec::with_capacity(w * h * c);
    for y in y0..y1 {
        let row = (y * img.w + x0) * c;
        out.extend_from_slice(&img.px[row..row + w * c]);
    }
    wr.write_image_data(&out).map_err(err)?;
    wr.finish().map_err(err)
}

/// Crop every image to the union of their non-background boxes, padded by `pad` (fraction of the box size).
/// The background is the top-left pixel colour. Images of different sizes are left untouched.
pub fn crop_shared(paths: &[&Path], pad: f64) -> Result<(), FmtError> {
    let imgs: Vec<Img> = paths.iter().map(|p| read(p)).collect::<Result<_, _>>()?;
    let Some(first) = imgs.first() else {
        return Ok(());
    };
    if imgs
        .iter()
        .any(|i| i.w != first.w || i.h != first.h || i.channels != first.channels)
    {
        return Ok(());
    }
    let (w, h, c) = (first.w, first.h, first.channels);
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for img in &imgs {
        let bg = &img.px[..c];
        for y in 0..h {
            let row = &img.px[y * w * c..(y + 1) * w * c];
            for x in 0..w {
                if &row[x * c..x * c + c] != bg {
                    x0 = x0.min(x);
                    x1 = x1.max(x + 1);
                    y0 = y0.min(y);
                    y1 = y1.max(y + 1);
                }
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return Ok(());
    }
    let p = (((x1 - x0).max(y1 - y0)) as f64 * pad).ceil() as usize;
    let (x0, y0, x1, y1) = (
        x0.saturating_sub(p),
        y0.saturating_sub(p),
        (x1 + p).min(w),
        (y1 + p).min(h),
    );
    for (img, path) in imgs.iter().zip(paths) {
        write(path, img, x0, y0, x1, y1)?;
    }
    Ok(())
}
