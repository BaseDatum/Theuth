//! Synthetic camera RAW files written by the tests (no third-party bytes): a little-endian DNG whose IFD0 is a
//! JPEG preview and whose SubIFD is an uncompressed 16-bit RGGB mosaic of a colour gradient.

#![allow(dead_code)]

/// One IFD entry: tag, type, count, value bytes (already little-endian).
struct Entry {
    tag: u16,
    typ: u16,
    count: u32,
    data: Vec<u8>,
}

fn short(tag: u16, v: &[u16]) -> Entry {
    Entry {
        tag,
        typ: 3,
        count: v.len() as u32,
        data: v.iter().flat_map(|x| x.to_le_bytes()).collect(),
    }
}
fn long(tag: u16, v: &[u32]) -> Entry {
    Entry {
        tag,
        typ: 4,
        count: v.len() as u32,
        data: v.iter().flat_map(|x| x.to_le_bytes()).collect(),
    }
}
fn byte(tag: u16, v: &[u8]) -> Entry {
    Entry {
        tag,
        typ: 1,
        count: v.len() as u32,
        data: v.to_vec(),
    }
}
fn ascii(tag: u16, s: &str) -> Entry {
    let mut d = s.as_bytes().to_vec();
    d.push(0);
    Entry {
        tag,
        typ: 2,
        count: d.len() as u32,
        data: d,
    }
}
fn rational(tag: u16, typ: u16, v: &[(i32, i32)]) -> Entry {
    Entry {
        tag,
        typ,
        count: v.len() as u32,
        data: v
            .iter()
            .flat_map(|(n, d)| n.to_le_bytes().into_iter().chain(d.to_le_bytes()))
            .collect(),
    }
}

/// Serialise IFDs: `ifds[i]` entries; `blobs` appended after; offsets patched through `fixups`.
struct Tiff {
    buf: Vec<u8>,
}

impl Tiff {
    fn new() -> Self {
        Self {
            buf: b"II*\0\0\0\0\0".to_vec(),
        }
    }
    fn append(&mut self, bytes: &[u8]) -> u32 {
        if self.buf.len() % 2 == 1 {
            self.buf.push(0);
        }
        let at = self.buf.len() as u32;
        self.buf.extend_from_slice(bytes);
        at
    }
    /// Write an IFD (entries sorted by tag) and return its offset.
    fn ifd(&mut self, mut entries: Vec<Entry>) -> u32 {
        entries.sort_by_key(|e| e.tag);
        // Out-of-line values first.
        let mut offs = Vec::new();
        for e in &entries {
            offs.push(if e.data.len() > 4 {
                Some(self.append(&e.data))
            } else {
                None
            });
        }
        if self.buf.len() % 2 == 1 {
            self.buf.push(0);
        }
        let at = self.buf.len() as u32;
        self.buf
            .extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (e, off) in entries.iter().zip(offs) {
            self.buf.extend_from_slice(&e.tag.to_le_bytes());
            self.buf.extend_from_slice(&e.typ.to_le_bytes());
            self.buf.extend_from_slice(&e.count.to_le_bytes());
            match off {
                Some(o) => self.buf.extend_from_slice(&o.to_le_bytes()),
                None => {
                    let mut v = e.data.clone();
                    v.resize(4, 0);
                    self.buf.extend_from_slice(&v);
                }
            }
        }
        self.buf.extend_from_slice(&0u32.to_le_bytes());
        at
    }
}

/// Colour of the test scene at `(x, y)` in a `w`×`h` frame: red rising left→right, blue rising top→bottom.
pub fn scene(x: u32, y: u32, w: u32, h: u32) -> [f32; 3] {
    let fx = x as f32 / (w - 1).max(1) as f32;
    let fy = y as f32 / (h - 1).max(1) as f32;
    [0.15 + 0.7 * fx, 0.35, 0.15 + 0.7 * fy]
}

/// A JPEG of the scene at `w`×`h`.
pub fn scene_jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        let c = scene(x, y, w, h);
        image::Rgb([
            (c[0] * 255.0) as u8,
            (c[1] * 255.0) as u8,
            (c[2] * 255.0) as u8,
        ])
    });
    let mut out = Vec::new();
    img.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
        &mut out, 90,
    ))
    .unwrap();
    out
}

/// A DNG: IFD0 = `preview` (w×h JPEG) when given, SubIFD = the raw `rw`×`rh` RGGB mosaic (16-bit, white 4095).
/// With no preview, IFD0 is the raw image itself. `orientation` is written to IFD0.
pub fn dng(rw: u32, rh: u32, preview: Option<(u32, u32)>, orientation: u16) -> Vec<u8> {
    let mut t = Tiff::new();
    // Mosaic: RGGB.
    let mut mosaic = Vec::with_capacity((rw * rh * 2) as usize);
    for y in 0..rh {
        for x in 0..rw {
            let c = scene(x, y, rw, rh);
            let ch = match (y % 2, x % 2) {
                (0, 0) => 0,
                (1, 1) => 2,
                _ => 1,
            };
            let v = (64.0 + c[ch] * 4000.0).min(4095.0) as u16;
            mosaic.extend_from_slice(&v.to_le_bytes());
        }
    }
    let raw_at = t.append(&mosaic);
    let raw_entries = |subfile: u32| {
        vec![
            long(0x00FE, &[subfile]),
            long(0x0100, &[rw]),
            long(0x0101, &[rh]),
            short(0x0102, &[16]),
            short(0x0103, &[1]),
            short(0x0106, &[32803]),
            long(0x0111, &[raw_at]),
            short(0x0115, &[1]),
            long(0x0116, &[rh]),
            long(0x0117, &[rw * rh * 2]),
            short(0x011C, &[1]),
            short(0x828D, &[2, 2]),
            byte(0x828E, &[0, 1, 1, 2]),
            short(0xC61D, &[4095]),
        ]
    };
    let camera = |mut v: Vec<Entry>| {
        v.extend([
            ascii(0x010F, "Theuth"),
            ascii(0x0110, "Synthetic DNG"),
            short(0x0112, &[orientation]),
            byte(0xC612, &[1, 4, 0, 0]),
            byte(0xC613, &[1, 1, 0, 0]),
            ascii(0xC614, "Theuth Synthetic DNG"),
            // ColorMatrix1 = identity (XYZ→camera), illuminant D65, as-shot neutral = 1,1,1.
            rational(
                0xC621,
                10,
                &[
                    (1, 1),
                    (0, 1),
                    (0, 1),
                    (0, 1),
                    (1, 1),
                    (0, 1),
                    (0, 1),
                    (0, 1),
                    (1, 1),
                ],
            ),
            short(0xC65A, &[21]),
            rational(0xC628, 5, &[(1, 1), (1, 1), (1, 1)]),
        ]);
        v
    };
    let ifd0 = match preview {
        Some((pw, ph)) => {
            let jpeg = scene_jpeg(pw, ph);
            let jpeg_at = t.append(&jpeg);
            let sub = t.ifd(raw_entries(0));
            t.ifd(camera(vec![
                long(0x00FE, &[1]),
                long(0x0100, &[pw]),
                long(0x0101, &[ph]),
                short(0x0102, &[8, 8, 8]),
                short(0x0103, &[7]),
                short(0x0106, &[6]),
                long(0x0111, &[jpeg_at]),
                short(0x0115, &[3]),
                long(0x0116, &[ph]),
                long(0x0117, &[jpeg.len() as u32]),
                short(0x011C, &[1]),
                long(0x014A, &[sub]),
            ]))
        }
        None => t.ifd(camera(raw_entries(0))),
    };
    t.buf[4..8].copy_from_slice(&ifd0.to_le_bytes());
    t.buf
}
