//! Photoshop PSD (v1) and PSB (v2, 8-byte lengths), in-house: header, image resources (ICC, resolution), the layer
//! table (name, bounds, blend mode, opacity, visibility, clipping, groups, adjustment/text/smart-object kinds, 8-bit
//! and the 16/32-bit `Lr16`/`Lr32` blocks), per-layer pixels, and the merged composite the file stores (raw, RLE,
//! ZIP and ZIP-with-prediction; bitmap, gray, indexed, RGB, CMYK, Lab, multichannel, duotone; 1/8/16/32-bit).
//! Everything is bounds-checked; nothing is composited from layers (the stored composite is what Photoshop drew).

use std::io::Read;

use image::RgbaImage;
use serde_json::{Value, json};

use crate::{Decoded, Error, Result, check_size};

fn perr(msg: impl Into<String>) -> Error {
    Error::Parse(format!("PSD: {}", msg.into()))
}

/// A bounds-checked big-endian reader.
#[derive(Clone)]
struct Rd<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| perr("truncated"))?;
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn skip(&mut self, n: u64) -> Result<()> {
        self.take(usize::try_from(n).map_err(|_| perr("length overflow"))?)
            .map(|_| ())
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        let s = self.take(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }
    fn i16(&mut self) -> Result<i16> {
        Ok(self.u16()? as i16)
    }
    fn u32(&mut self) -> Result<u32> {
        let s = self.take(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }
    fn u64(&mut self) -> Result<u64> {
        let s = self.take(8)?;
        Ok(u64::from_be_bytes(
            s.try_into().map_err(|_| perr("truncated"))?,
        ))
    }
    /// A section length: u32 in PSD, u64 in PSB.
    fn len(&mut self, psb: bool) -> Result<u64> {
        if psb {
            self.u64()
        } else {
            Ok(u64::from(self.u32()?))
        }
    }
    /// A sub-reader over the next `n` bytes; `self` moves past them.
    fn sub(&mut self, n: u64) -> Result<Rd<'a>> {
        let n = usize::try_from(n).map_err(|_| perr("length overflow"))?;
        Ok(Rd::new(self.take(n)?))
    }
    fn rest(&self) -> usize {
        self.b.len() - self.pos
    }
}

/// The fixed header.
#[derive(Clone, Copy, Debug)]
struct Header {
    psb: bool,
    channels: u16,
    height: u32,
    width: u32,
    depth: u16,
    mode: u16,
}

fn mode_name(m: u16) -> &'static str {
    match m {
        0 => "bitmap",
        1 => "grayscale",
        2 => "indexed",
        3 => "rgb",
        4 => "cmyk",
        7 => "multichannel",
        8 => "duotone",
        9 => "lab",
        _ => "unknown",
    }
}

fn blend_name(k: &[u8]) -> String {
    let s = match k {
        b"pass" => "pass through",
        b"norm" => "normal",
        b"diss" => "dissolve",
        b"dark" => "darken",
        b"mul " => "multiply",
        b"idiv" => "color burn",
        b"lbrn" => "linear burn",
        b"dkCl" => "darker color",
        b"lite" => "lighten",
        b"scrn" => "screen",
        b"div " => "color dodge",
        b"lddg" => "linear dodge",
        b"lgCl" => "lighter color",
        b"over" => "overlay",
        b"sLit" => "soft light",
        b"hLit" => "hard light",
        b"vLit" => "vivid light",
        b"lLit" => "linear light",
        b"pLit" => "pin light",
        b"hMix" => "hard mix",
        b"diff" => "difference",
        b"smud" => "exclusion",
        b"fsub" => "subtract",
        b"fdiv" => "divide",
        b"hue " => "hue",
        b"sat " => "saturation",
        b"colr" => "color",
        b"lum " => "luminosity",
        _ => return String::from_utf8_lossy(k).into_owned(),
    };
    s.into()
}

/// One layer record.
#[derive(Clone, Debug)]
pub struct Layer {
    /// Position in the file's layer list (0 = bottom-most).
    pub index: usize,
    /// Unicode name (`luni`) or the Pascal name.
    pub name: String,
    /// Bounds in document pixels: top, left, bottom, right.
    pub bounds: [i32; 4],
    /// Blend mode name ("normal", "multiply", …).
    pub blend: String,
    /// 0–255.
    pub opacity: u8,
    /// Visibility flag.
    pub visible: bool,
    /// Clipped to the layer below.
    pub clipping: bool,
    /// "pixel", "group", "group_end", "adjustment", "fill", "text", "smart_object".
    pub kind: &'static str,
    /// Nesting depth inside groups.
    pub depth: usize,
    /// `lyid`, when present.
    pub id: Option<u32>,
    /// (channel id, data offset in file, data length incl. the 2-byte compression).
    channels: Vec<(i16, usize, u64)>,
}

impl Layer {
    fn json(&self) -> Value {
        let [t, l, b, r] = self.bounds;
        json!({
            "index": self.index,
            "name": self.name,
            "kind": self.kind,
            "depth": self.depth,
            "visible": self.visible,
            "opacity": self.opacity,
            "blend": self.blend,
            "clipping": self.clipping,
            "bbox": {"left": l, "top": t, "width": r.saturating_sub(l), "height": b.saturating_sub(t)},
            "id": self.id,
        })
    }
}

/// The parsed document structure (no pixels).
struct Doc {
    h: Header,
    palette: Option<Vec<u8>>,
    resources: Vec<(u16, usize)>,
    icc: Option<usize>,
    resolution: Option<(f64, f64)>,
    layers: Vec<Layer>,
    merged_alpha: bool,
    /// Offset of the merged image data section.
    merged: usize,
    notes: Vec<String>,
}

fn header(r: &mut Rd) -> Result<Header> {
    if r.take(4)? != b"8BPS" {
        return Err(perr("not a Photoshop file"));
    }
    let version = r.u16()?;
    r.skip(6)?;
    let h = Header {
        psb: version == 2,
        channels: r.u16()?,
        height: r.u32()?,
        width: r.u32()?,
        depth: r.u16()?,
        mode: r.u16()?,
    };
    if !(version == 1 || version == 2) {
        return Err(perr(format!("version {version}")));
    }
    if h.channels == 0 || h.channels > 56 {
        return Err(perr(format!("{} channels", h.channels)));
    }
    if ![1, 8, 16, 32].contains(&h.depth) {
        return Err(perr(format!("bit depth {}", h.depth)));
    }
    Ok(h)
}

fn pascal(r: &mut Rd, pad: usize) -> Result<String> {
    let n = usize::from(r.u8()?);
    let s = String::from_utf8_lossy(r.take(n)?).into_owned();
    let used = n + 1;
    let padded = used.div_ceil(pad) * pad;
    r.skip((padded - used) as u64)?;
    Ok(s)
}

/// Additional layer info keys whose length is 8 bytes in PSB.
fn long_key(k: &[u8]) -> bool {
    matches!(
        k,
        b"LMsk"
            | b"Lr16"
            | b"Lr32"
            | b"Layr"
            | b"Mt16"
            | b"Mt32"
            | b"Mtrn"
            | b"Alph"
            | b"FMsk"
            | b"lnk2"
            | b"FEid"
            | b"FXid"
            | b"PxSD"
    )
}

/// Parse a layer info block (`Layr`-style: count + records + channel data) starting at `r`.
fn layer_info(r: &mut Rd, psb: bool, base: usize, doc: &mut Doc) -> Result<()> {
    if r.rest() < 2 {
        return Ok(());
    }
    let count = r.i16()?;
    doc.merged_alpha |= count < 0;
    let count = usize::from(count.unsigned_abs());
    let mut layers = Vec::with_capacity(count.min(4096));
    for index in 0..count {
        let bounds = [r.i32()?, r.i32()?, r.i32()?, r.i32()?];
        let nch = usize::from(r.u16()?);
        if nch > 56 {
            return Err(perr(format!("layer {index}: {nch} channels")));
        }
        let mut chans = Vec::with_capacity(nch);
        for _ in 0..nch {
            let id = r.i16()?;
            let len = r.len(psb)?;
            chans.push((id, len));
        }
        if r.take(4)? != b"8BIM" {
            return Err(perr(format!("layer {index}: bad blend signature")));
        }
        let blend = blend_name(r.take(4)?);
        let opacity = r.u8()?;
        let clipping = r.u8()? != 0;
        let flags = r.u8()?;
        r.skip(1)?;
        let extra_len = r.u32()?;
        let mut ex = r.sub(u64::from(extra_len))?;
        let mask_len = ex.u32()?;
        ex.skip(u64::from(mask_len))?;
        let ranges_len = ex.u32()?;
        ex.skip(u64::from(ranges_len))?;
        let mut name = pascal(&mut ex, 4)?;
        let mut kind = "pixel";
        let mut id = None;
        while ex.rest() >= 12 {
            let sig = ex.take(4)?;
            if sig != b"8BIM" && sig != b"8B64" {
                break;
            }
            let key = ex.take(4)?;
            let len = if psb && long_key(key) {
                ex.u64()?
            } else {
                u64::from(ex.u32()?)
            };
            let mut d = ex.sub(len)?;
            match key {
                b"luni" => {
                    let n = d.u32()? as usize;
                    let raw = d.take(n.min(d.rest() / 2) * 2)?;
                    let units: Vec<u16> = raw
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_be_bytes(*c))
                        .collect();
                    let s = String::from_utf16_lossy(&units);
                    let s = s.trim_end_matches('\0');
                    if !s.is_empty() {
                        name = s.to_string();
                    }
                }
                b"lsct" | b"lsdk" => match d.u32()? {
                    1 | 2 => kind = "group",
                    3 => kind = "group_end",
                    _ => {}
                },
                b"lyid" => id = Some(d.u32()?),
                b"TySh" | b"tySh" => kind = "text",
                b"SoLd" | b"PlLd" | b"SoLE" | b"plLd" => kind = "smart_object",
                b"SoCo" | b"GdFl" | b"PtFl" => kind = "fill",
                b"levl" | b"curv" | b"brit" | b"blnc" | b"hue " | b"hue2" | b"selc" | b"mixr"
                | b"grdm" | b"thrs" | b"nvrt" | b"post" | b"vibA" | b"expA" | b"phfl" | b"clrL"
                | b"blwh"
                    if kind == "pixel" =>
                {
                    kind = "adjustment";
                }
                _ => {}
            }
            // Lengths are padded to even (PSD) or 4 (PSB writers vary); the sub-reader consumed exactly `len`.
            if len % 2 == 1 && ex.rest() > 0 && ex.b[ex.pos] == 0 {
                ex.skip(1)?;
            }
        }
        layers.push(Layer {
            index,
            name,
            bounds,
            blend,
            opacity,
            visible: flags & 0x02 == 0,
            clipping,
            kind,
            depth: 0,
            id,
            channels: chans.into_iter().map(|(id, len)| (id, 0, len)).collect(),
        });
    }
    // Channel image data follows the records in the same order.
    for l in &mut layers {
        for ch in &mut l.channels {
            ch.1 = base + r.pos;
            r.skip(ch.2)?;
        }
    }
    // Group depth: the file lists layers bottom-up, a `group_end` marker opens the group (seen first), the `group`
    // record closes it.
    let mut depth = 0usize;
    for l in &mut layers {
        match l.kind {
            "group_end" => {
                l.depth = depth;
                depth += 1;
            }
            "group" => {
                depth = depth.saturating_sub(1);
                l.depth = depth;
            }
            _ => l.depth = depth,
        }
    }
    doc.layers = layers;
    Ok(())
}

fn parse(bytes: &[u8]) -> Result<Doc> {
    let mut r = Rd::new(bytes);
    let h = header(&mut r)?;
    let cm_len = r.u32()?;
    let cm = r.take(usize::try_from(cm_len).map_err(|_| perr("length"))?)?;
    let palette = (h.mode == 2 && cm.len() >= 768).then(|| cm[..768].to_vec());
    let res_len = r.u32()?;
    let mut res = r.sub(u64::from(res_len))?;
    let res_base = r.pos - res_len as usize;
    let mut doc = Doc {
        h,
        palette,
        resources: Vec::new(),
        icc: None,
        resolution: None,
        layers: Vec::new(),
        merged_alpha: false,
        merged: 0,
        notes: Vec::new(),
    };
    while res.rest() >= 12 {
        if res.take(4)? != b"8BIM" {
            break;
        }
        let id = res.u16()?;
        pascal(&mut res, 2)?;
        let len = res.u32()?;
        let start = res_base + res.pos;
        let mut d = res.sub(u64::from(len))?;
        if len % 2 == 1 && res.rest() > 0 {
            res.skip(1)?;
        }
        doc.resources.push((id, len as usize));
        match id {
            1039 => doc.icc = Some(len as usize),
            1005 if len >= 16 => {
                let x = f64::from(d.u32()?) / 65536.0;
                d.skip(4)?;
                let y = f64::from(d.u32()?) / 65536.0;
                doc.resolution = Some((x, y));
            }
            _ => {}
        }
        let _ = start;
    }
    let lm_len = r.len(h.psb)?;
    let lm_base = r.pos;
    let mut lm = r.sub(lm_len)?;
    doc.merged = r.pos;
    if lm_len > 0 {
        let li_len = lm.len(h.psb)?;
        let li_base = lm_base + lm.pos;
        let mut li = lm.sub(li_len)?;
        if let Err(e) = layer_info(&mut li, h.psb, li_base, &mut doc) {
            doc.notes.push(format!("layer table unreadable: {e}"));
        }
        // Global layer mask, then additional info (16/32-bit documents keep their layers in Lr16/Lr32).
        if lm.rest() >= 4 {
            let gm = lm.u32()?;
            lm.skip(u64::from(gm).min(lm.rest() as u64))?;
        }
        while lm.rest() >= 12 {
            let sig = lm.take(4)?;
            if sig != b"8BIM" && sig != b"8B64" {
                break;
            }
            let key = lm.take(4)?;
            let len = if h.psb && long_key(key) {
                lm.u64()?
            } else {
                u64::from(lm.u32()?)
            };
            let base = lm_base + lm.pos;
            let mut d = lm.sub(len.min(lm.rest() as u64))?;
            if matches!(key, b"Lr16" | b"Lr32" | b"Layr")
                && doc.layers.is_empty()
                && let Err(e) = layer_info(&mut d, h.psb, base, &mut doc)
            {
                doc.notes.push(format!("layer table unreadable: {e}"));
            }
            // Blocks are padded to 4 bytes.
            let pad = (4 - (len % 4) as usize) % 4;
            if lm.rest() >= pad && lm.b[lm.pos..lm.pos + pad].iter().all(|&b| b == 0) {
                lm.skip(pad as u64)?;
            }
        }
    }
    Ok(doc)
}

/// Unpack one PackBits row into `out` (exactly `out.len()` bytes).
fn packbits(src: &[u8], out: &mut [u8]) -> Result<()> {
    let (mut i, mut o) = (0, 0);
    while o < out.len() && i < src.len() {
        let n = src[i] as i8;
        i += 1;
        if n >= 0 {
            let c = n as usize + 1;
            let s = src
                .get(i..i + c)
                .ok_or_else(|| perr("RLE literal past end"))?;
            let c = c.min(out.len() - o);
            out[o..o + c].copy_from_slice(&s[..c]);
            i += n as usize + 1;
            o += c;
        } else if n != -128 {
            let c = ((1 - i32::from(n)) as usize).min(out.len() - o);
            let v = *src.get(i).ok_or_else(|| perr("RLE run past end"))?;
            i += 1;
            out[o..o + c].fill(v);
            o += c;
        }
    }
    Ok(())
}

/// Undo ZIP-with-prediction on `rows` rows of `w` samples of `depth` bits (in place, big-endian).
fn unpredict(buf: &mut [u8], w: usize, rows: usize, depth: u16) {
    match depth {
        8 => {
            for row in buf.chunks_exact_mut(w).take(rows) {
                for x in 1..w {
                    row[x] = row[x].wrapping_add(row[x - 1]);
                }
            }
        }
        16 => {
            for row in buf.chunks_exact_mut(w * 2).take(rows) {
                for x in 1..w {
                    let p = u16::from_be_bytes([row[2 * x - 2], row[2 * x - 1]]);
                    let c = u16::from_be_bytes([row[2 * x], row[2 * x + 1]]);
                    row[2 * x..2 * x + 2].copy_from_slice(&c.wrapping_add(p).to_be_bytes());
                }
            }
        }
        32 => {
            // Byte deltas over the row, then the four byte planes are interleaved back into big-endian floats.
            for row in buf.chunks_exact_mut(w * 4).take(rows) {
                for x in 1..row.len() {
                    row[x] = row[x].wrapping_add(row[x - 1]);
                }
                let planes = row.to_vec();
                for x in 0..w {
                    for b in 0..4 {
                        row[x * 4 + b] = planes[b * w + x];
                    }
                }
            }
        }
        _ => {}
    }
}

/// Bytes of one row of `w` samples.
fn row_bytes(w: usize, depth: u16) -> usize {
    if depth == 1 {
        w.div_ceil(8)
    } else {
        w * usize::from(depth / 8)
    }
}

/// Decode `nch` planes of `w`×`h` from `data` (compression word first) into raw big-endian planes. RLE row counts for
/// all planes come first (the merged image layout); a layer channel is the `nch == 1` case.
fn planes(
    data: &[u8],
    w: usize,
    h: usize,
    nch: usize,
    keep: usize,
    depth: u16,
    psb: bool,
) -> Result<Vec<Vec<u8>>> {
    let keep = keep.min(nch);
    let mut r = Rd::new(data);
    let comp = r.u16()?;
    let rb = row_bytes(w, depth);
    let plane_len = rb.checked_mul(h).ok_or_else(|| perr("size overflow"))?;
    let mut out = Vec::with_capacity(nch);
    match comp {
        0 => {
            for _ in 0..keep {
                let mut p = vec![0u8; plane_len];
                let avail = r.rest().min(plane_len);
                p[..avail].copy_from_slice(r.take(avail)?);
                out.push(p);
            }
        }
        1 => {
            let mut counts = Vec::with_capacity(nch * h);
            for _ in 0..nch * h {
                counts.push(if psb {
                    r.u32()? as usize
                } else {
                    usize::from(r.u16()?)
                });
            }
            for c in 0..keep {
                let mut p = vec![0u8; plane_len];
                for y in 0..h {
                    let n = counts[c * h + y];
                    let src = r.take(n.min(r.rest()))?;
                    packbits(src, &mut p[y * rb..(y + 1) * rb])?;
                }
                out.push(p);
            }
        }
        2 | 3 => {
            let total = plane_len
                .checked_mul(keep)
                .ok_or_else(|| perr("size overflow"))?;
            let mut buf = Vec::with_capacity(total);
            flate2::read::ZlibDecoder::new(&data[2..])
                .take(total as u64)
                .read_to_end(&mut buf)
                .map_err(|e| perr(format!("zip: {e}")))?;
            buf.resize(total, 0);
            for c in 0..keep {
                let mut p = buf[c * plane_len..(c + 1) * plane_len].to_vec();
                if comp == 3 {
                    unpredict(&mut p, w, h, depth);
                }
                out.push(p);
            }
        }
        c => return Err(Error::Unsupported(format!("PSD compression {c}"))),
    }
    Ok(out)
}

/// Sample `i` of a big-endian plane as 0–255.
fn sample(p: &[u8], i: usize, depth: u16) -> u8 {
    match depth {
        1 => {
            if p.get(i / 8).is_some_and(|b| b & (0x80 >> (i % 8)) != 0) {
                0
            } else {
                255
            }
        }
        8 => p.get(i).copied().unwrap_or(0),
        16 => p.get(i * 2).copied().unwrap_or(0),
        32 => {
            let s = p
                .get(i * 4..i * 4 + 4)
                .map_or([0; 4], |s| [s[0], s[1], s[2], s[3]]);
            let v = f32::from_be_bytes(s).clamp(0.0, 1.0);
            // Linear to sRGB.
            let e = if v <= 0.003_130_8 {
                v * 12.92
            } else {
                1.055 * v.powf(1.0 / 2.4) - 0.055
            };
            (e * 255.0 + 0.5) as u8
        }
        _ => 0,
    }
}

fn lab_to_rgb(l: u8, a: u8, b: u8) -> [u8; 3] {
    let l = f64::from(l) * 100.0 / 255.0;
    let a = f64::from(a) - 128.0;
    let b = f64::from(b) - 128.0;
    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let f = |t: f64| {
        if t > 6.0 / 29.0 {
            t * t * t
        } else {
            3.0 * (6.0f64 / 29.0).powi(2) * (t - 4.0 / 29.0)
        }
    };
    let (x, y, z) = (0.950_47 * f(fx), f(fy), 1.088_83 * f(fz));
    let lin = [
        3.2406 * x - 1.5372 * y - 0.4986 * z,
        -0.9689 * x + 1.8758 * y + 0.0415 * z,
        0.0557 * x - 0.2040 * y + 1.0570 * z,
    ];
    lin.map(|v| {
        let v = v.clamp(0.0, 1.0);
        let e = if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (e * 255.0 + 0.5) as u8
    })
}

/// Colour planes (+ optional alpha plane) to RGBA, by colour mode.
fn to_rgba(
    h: &Header,
    palette: Option<&[u8]>,
    color: &[&[u8]],
    alpha: Option<&[u8]>,
    w: u32,
    hgt: u32,
    notes: &mut Vec<String>,
) -> Result<RgbaImage> {
    let n = w as usize * hgt as usize;
    let d = h.depth;
    let mut img = RgbaImage::new(w, hgt);
    let s = |c: usize, i: usize| color.get(c).map_or(0, |p| sample(p, i, d));
    // Bitmap rows are padded to a byte: index by (row, col).
    let idx = |i: usize| {
        if d == 1 {
            (i / w as usize) * (w as usize).div_ceil(8) * 8 + i % w as usize
        } else {
            i
        }
    };
    for (i, px) in img.pixels_mut().enumerate().take(n) {
        let j = idx(i);
        let rgb = match h.mode {
            0 | 1 | 7 | 8 => {
                let v = s(0, j);
                [v, v, v]
            }
            2 => {
                let k = usize::from(s(0, j));
                palette.map_or([k as u8; 3], |p| [p[k], p[256 + k], p[512 + k]])
            }
            4 => {
                // Photoshop stores CMYK inverted (255 = no ink).
                let k = u16::from(s(3, j));
                let ch = |v: u8| ((u16::from(v) * k) / 255) as u8;
                [ch(s(0, j)), ch(s(1, j)), ch(s(2, j))]
            }
            9 => lab_to_rgb(s(0, j), s(1, j), s(2, j)),
            _ => [s(0, j), s(1, j), s(2, j)],
        };
        let a = alpha.map_or(255, |p| sample(p, j, d));
        px.0 = [rgb[0], rgb[1], rgb[2], a];
    }
    match h.mode {
        4 => notes.push("CMYK converted without colour management (approximate)".into()),
        9 => notes.push("Lab converted to sRGB (D65, approximate)".into()),
        7 | 8 => notes.push(format!(
            "{} shown as grayscale of the first channel",
            mode_name(h.mode)
        )),
        _ => {}
    }
    if d == 16 {
        notes.push("16-bit reduced to 8-bit".into());
    } else if d == 32 {
        notes.push("32-bit float clamped to [0,1] and sRGB-encoded".into());
    }
    Ok(img)
}

fn color_channels(mode: u16) -> usize {
    match mode {
        3 | 9 => 3,
        4 => 4,
        _ => 1,
    }
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Decoded> {
    let doc = parse(bytes)?;
    let h = doc.h;
    check_size(h.width, h.height)?;
    let cc = color_channels(h.mode);
    let nch = usize::from(h.channels);
    if nch < cc {
        return Err(perr(format!(
            "{} mode needs {cc} channels, file has {nch}",
            mode_name(h.mode)
        )));
    }
    let want = if doc.merged_alpha && nch > cc {
        cc + 1
    } else {
        cc
    };
    let ps = planes(
        &bytes[doc.merged..],
        h.width as usize,
        h.height as usize,
        nch,
        want,
        h.depth,
        h.psb,
    )?;
    let color: Vec<&[u8]> = ps[..cc].iter().map(Vec::as_slice).collect();
    let alpha = (want > cc).then(|| ps[cc].as_slice());
    let mut notes = doc.notes.clone();
    let img = to_rgba(
        &h,
        doc.palette.as_deref(),
        &color,
        alpha,
        h.width,
        h.height,
        &mut notes,
    )?;
    let shown = doc
        .layers
        .iter()
        .filter(|l| !matches!(l.kind, "group_end"))
        .count();
    if shown > 0 {
        notes.push(format!(
            "stored composite of {shown} layers; layers listed by file_inspect"
        ));
    }
    Ok(Decoded { image: img, notes })
}

pub(crate) fn inspect(bytes: &[u8]) -> Result<Value> {
    let doc = parse(bytes)?;
    let h = doc.h;
    let layers: Vec<Value> = doc
        .layers
        .iter()
        .filter(|l| l.kind != "group_end")
        .map(Layer::json)
        .collect();
    Ok(json!({
        "version": if h.psb { "PSB (large document)" } else { "PSD" },
        "width": h.width,
        "height": h.height,
        "channels": h.channels,
        "bit_depth": h.depth,
        "color_mode": mode_name(h.mode),
        "merged_alpha": doc.merged_alpha,
        "icc_profile_bytes": doc.icc,
        "resolution_ppi": doc.resolution.map(|(x, y)| json!([x, y])),
        "image_resources": doc.resources.len(),
        "layer_count": layers.len(),
        "layers": layers,
        "notes": doc.notes,
    }))
}

/// Layer table of a PSD/PSB, bottom-most first (group end markers dropped).
pub fn layers(bytes: &[u8]) -> Result<Vec<Layer>> {
    Ok(parse(bytes)?
        .layers
        .into_iter()
        .filter(|l| l.kind != "group_end")
        .collect())
}

/// Pixels of layer `index` (as in [`Layer::index`]), cropped to its bounds; `None` for an empty or non-pixel layer.
pub fn layer_image(bytes: &[u8], index: usize) -> Result<Option<RgbaImage>> {
    let doc = parse(bytes)?;
    let h = doc.h;
    let Some(l) = doc.layers.iter().find(|l| l.index == index) else {
        return Err(perr(format!("no layer {index}")));
    };
    let [t, le, b, r] = l.bounds;
    let (w, hh) = (i64::from(r) - i64::from(le), i64::from(b) - i64::from(t));
    if w <= 0 || hh <= 0 || matches!(l.kind, "group" | "group_end") {
        return Ok(None);
    }
    let (w, hh) = (
        u32::try_from(w).map_err(|_| perr("layer width"))?,
        u32::try_from(hh).map_err(|_| perr("height"))?,
    );
    check_size(w, hh)?;
    let cc = color_channels(h.mode);
    let mut color: Vec<Vec<u8>> = vec![Vec::new(); cc];
    let mut alpha = None;
    for &(id, off, len) in &l.channels {
        let slot = match id {
            -1 => None,
            0..=3 if (id as usize) < cc => Some(id as usize),
            _ => continue,
        };
        let end = off
            .saturating_add(usize::try_from(len).unwrap_or(usize::MAX))
            .min(bytes.len());
        let data = bytes
            .get(off..end)
            .ok_or_else(|| perr("layer channel past end"))?;
        let p = planes(data, w as usize, hh as usize, 1, 1, h.depth, h.psb)?
            .pop()
            .unwrap_or_default();
        match slot {
            Some(i) => color[i] = p,
            None => alpha = Some(p),
        }
    }
    let refs: Vec<&[u8]> = color.iter().map(Vec::as_slice).collect();
    let mut notes = Vec::new();
    to_rgba(
        &h,
        doc.palette.as_deref(),
        &refs,
        alpha.as_deref(),
        w,
        hh,
        &mut notes,
    )
    .map(Some)
}
