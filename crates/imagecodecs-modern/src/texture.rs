//! GPU textures: DDS (legacy FourCC and DX10 headers), KTX 1, KTX 2 (`ktx2` parser; none/zstd/zlib supercompression;
//! BasisLZ and UASTC through `basisu`) and `.basis`. Block formats (BC1–BC7, ETC1/ETC2/EAC, ASTC, PVRTC) decode
//! through `texture2ddecoder`; plain 8-bit, packed-mask and half/float formats in-house.

use std::io::Read;

use image::RgbaImage;
use serde_json::{Value, json};

use crate::{Decoded, Error, Kind, Result, check_size, guarded};

fn terr(msg: impl Into<String>) -> Error {
    Error::Parse(msg.into())
}

/// A pixel layout this module can turn into RGBA8.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pix {
    Bc1,
    Bc1a,
    Bc2,
    Bc3,
    Bc4,
    Bc5,
    Bc6u,
    Bc6s,
    Bc7,
    Etc1,
    Etc2Rgb,
    Etc2A1,
    Etc2Rgba,
    EacR,
    EacRs,
    EacRg,
    EacRgs,
    Astc(u8, u8),
    Pvrtc(bool),
    Rgba8,
    Bgra8,
    Bgrx8,
    Rgb8,
    Bgr8,
    R8,
    Rg8,
    RgbaF16,
    RgbaF32,
    /// Bits per pixel and R, G, B, A masks (DDS legacy uncompressed).
    Mask(u32, [u32; 4]),
    /// Luminance (+ alpha) masks.
    Lum(u32, u32, u32),
}

impl Pix {
    fn name(self) -> String {
        match self {
            Pix::Astc(w, h) => format!("ASTC {w}x{h}"),
            Pix::Pvrtc(two) => format!("PVRTC {}bpp", if two { 2 } else { 4 }),
            Pix::Mask(bpp, _) => format!("uncompressed {bpp}-bit masks"),
            Pix::Lum(bpp, _, _) => format!("luminance {bpp}-bit"),
            p => format!("{p:?}").to_uppercase(),
        }
    }

    /// Bytes for one `w`×`h` image, or `None` when unknown.
    fn size(self, w: u32, h: u32) -> Option<u64> {
        let (w, h) = (u64::from(w), u64::from(h));
        let blocks = |bw: u64, bh: u64, bytes: u64| w.div_ceil(bw) * h.div_ceil(bh) * bytes;
        Some(match self {
            Pix::Bc1
            | Pix::Bc1a
            | Pix::Bc4
            | Pix::Etc1
            | Pix::Etc2Rgb
            | Pix::Etc2A1
            | Pix::EacR
            | Pix::EacRs => blocks(4, 4, 8),
            Pix::Bc2
            | Pix::Bc3
            | Pix::Bc5
            | Pix::Bc6u
            | Pix::Bc6s
            | Pix::Bc7
            | Pix::Etc2Rgba
            | Pix::EacRg
            | Pix::EacRgs => blocks(4, 4, 16),
            Pix::Astc(bw, bh) => blocks(u64::from(bw), u64::from(bh), 16),
            Pix::Pvrtc(two) => {
                (w.max(if two { 16 } else { 8 }) * h.max(8) * if two { 2 } else { 4 }).div_ceil(8)
            }
            Pix::Rgba8 | Pix::Bgra8 | Pix::Bgrx8 => w * h * 4,
            Pix::Rgb8 | Pix::Bgr8 => w * h * 3,
            Pix::R8 => w * h,
            Pix::Rg8 => w * h * 2,
            Pix::RgbaF16 => w * h * 8,
            Pix::RgbaF32 => w * h * 16,
            Pix::Mask(bpp, _) | Pix::Lum(bpp, _, _) => w * h * u64::from(bpp.div_ceil(8)),
        })
    }
}

fn f16(h: u16) -> f32 {
    let s = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = i32::from((h >> 10) & 0x1f);
    let m = f32::from(h & 0x3ff);
    s * match e {
        0 => m * 2f32.powi(-24),
        31 => f32::INFINITY,
        _ => (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    }
}

/// Linear float to an 8-bit sRGB value (values over 1.0 clip: no tone mapping).
fn tone(v: f32) -> u8 {
    let v = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let e = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (e * 255.0 + 0.5) as u8
}

fn mask_val(px: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).count_ones();
    let v = (px & mask) >> shift;
    let max = (1u64 << bits) - 1;
    ((u64::from(v) * 255 + max / 2) / max) as u8
}

/// A whole-image `texture2ddecoder` entry point (data, width, height, BGRA u32 out).
type BlockFn = fn(&[u8], usize, usize, &mut [u32]) -> std::result::Result<(), &'static str>;

/// Decode one image of `fmt` to RGBA8.
fn pixels(fmt: Pix, w: u32, h: u32, data: &[u8]) -> Result<RgbaImage> {
    check_size(w, h)?;
    let need = fmt
        .size(w, h)
        .ok_or_else(|| Error::Unsupported(fmt.name()))?;
    if (data.len() as u64) < need {
        return Err(terr(format!(
            "{}: {} bytes for {w}\u{d7}{h}, need {need}",
            fmt.name(),
            data.len()
        )));
    }
    let (wu, hu) = (w as usize, h as usize);
    let n = wu * hu;
    let mut out = RgbaImage::new(w, h);
    let mut block = |f: BlockFn| -> Result<()> {
        let mut buf = vec![0u32; n];
        f(data, wu, hu, &mut buf).map_err(|e| terr(format!("{}: {e}", fmt.name())))?;
        for (p, v) in out.pixels_mut().zip(buf) {
            let [b, g, r, a] = v.to_le_bytes();
            p.0 = [r, g, b, a];
        }
        Ok(())
    };
    use texture2ddecoder as t;
    match fmt {
        Pix::Bc1 => block(t::decode_bc1)?,
        Pix::Bc1a => block(t::decode_bc1a)?,
        Pix::Bc2 => block(t::decode_bc2)?,
        Pix::Bc3 => block(t::decode_bc3)?,
        Pix::Bc4 => block(t::decode_bc4)?,
        Pix::Bc5 => block(t::decode_bc5)?,
        Pix::Bc6u => block(t::decode_bc6_unsigned)?,
        Pix::Bc6s => block(t::decode_bc6_signed)?,
        Pix::Bc7 => block(t::decode_bc7)?,
        Pix::Etc1 => block(t::decode_etc1)?,
        Pix::Etc2Rgb => block(t::decode_etc2_rgb)?,
        Pix::Etc2A1 => block(t::decode_etc2_rgba1)?,
        Pix::Etc2Rgba => block(t::decode_etc2_rgba8)?,
        Pix::EacR => block(t::decode_eacr)?,
        Pix::EacRs => block(t::decode_eacr_signed)?,
        Pix::EacRg => block(t::decode_eacrg)?,
        Pix::EacRgs => block(t::decode_eacrg_signed)?,
        Pix::Astc(bw, bh) => {
            let mut buf = vec![0u32; n];
            t::decode_astc(data, wu, hu, usize::from(bw), usize::from(bh), &mut buf)
                .map_err(|e| terr(format!("ASTC: {e}")))?;
            for (p, v) in out.pixels_mut().zip(buf) {
                let [b, g, r, a] = v.to_le_bytes();
                p.0 = [r, g, b, a];
            }
        }
        Pix::Pvrtc(two) => {
            let mut buf = vec![0u32; n];
            t::decode_pvrtc(data, wu, hu, &mut buf, two)
                .map_err(|e| terr(format!("PVRTC: {e}")))?;
            for (p, v) in out.pixels_mut().zip(buf) {
                let [b, g, r, a] = v.to_le_bytes();
                p.0 = [r, g, b, a];
            }
        }
        _ => {
            let bpp = (need / n as u64) as usize;
            for (p, s) in out.pixels_mut().zip(data.chunks_exact(bpp)) {
                p.0 = match fmt {
                    Pix::Rgba8 => [s[0], s[1], s[2], s[3]],
                    Pix::Bgra8 => [s[2], s[1], s[0], s[3]],
                    Pix::Bgrx8 => [s[2], s[1], s[0], 255],
                    Pix::Rgb8 => [s[0], s[1], s[2], 255],
                    Pix::Bgr8 => [s[2], s[1], s[0], 255],
                    Pix::R8 => [s[0], s[0], s[0], 255],
                    Pix::Rg8 => [s[0], s[1], 0, 255],
                    Pix::RgbaF16 => {
                        let c = |i: usize| f16(u16::from_le_bytes([s[2 * i], s[2 * i + 1]]));
                        [
                            tone(c(0)),
                            tone(c(1)),
                            tone(c(2)),
                            (c(3).clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
                        ]
                    }
                    Pix::RgbaF32 => {
                        let c = |i: usize| {
                            f32::from_le_bytes([s[4 * i], s[4 * i + 1], s[4 * i + 2], s[4 * i + 3]])
                        };
                        [
                            tone(c(0)),
                            tone(c(1)),
                            tone(c(2)),
                            (c(3).clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
                        ]
                    }
                    Pix::Mask(_, [r, g, b, a]) => {
                        let mut v = [0u8; 4];
                        v[..bpp].copy_from_slice(&s[..bpp]);
                        let px = u32::from_le_bytes(v);
                        [
                            mask_val(px, r),
                            mask_val(px, g),
                            mask_val(px, b),
                            if a == 0 { 255 } else { mask_val(px, a) },
                        ]
                    }
                    Pix::Lum(_, l, a) => {
                        let mut v = [0u8; 4];
                        v[..bpp].copy_from_slice(&s[..bpp]);
                        let px = u32::from_le_bytes(v);
                        let y = mask_val(px, l);
                        [y, y, y, if a == 0 { 255 } else { mask_val(px, a) }]
                    }
                    _ => unreachable!("block formats handled above"),
                };
            }
        }
    }
    Ok(out)
}

/// One image inside a texture (level × layer × face).
#[derive(Clone, Debug)]
pub struct Surface {
    /// Mip level (0 = largest).
    pub level: u32,
    /// Array layer.
    pub layer: u32,
    /// Cube face.
    pub face: u32,
    /// Pixel size.
    pub width: u32,
    /// Pixel size.
    pub height: u32,
    /// Decoded pixels.
    pub image: RgbaImage,
}

/// Structural description shared by every container.
struct Tex {
    container: &'static str,
    format: String,
    pix: Option<Pix>,
    width: u32,
    height: u32,
    depth: u32,
    levels: u32,
    layers: u32,
    faces: u32,
    supercompression: String,
    extra: Value,
    /// (level, width, height, byte offset, byte length, uncompressed length); for the first layer/face where the
    /// container stores levels as one blob, offset/len cover the whole level.
    level_index: Vec<(u32, u32, u32, usize, usize, u64)>,
    /// Bytes per face within a level blob (KTX1 cube faces, DDS faces are separate).
    basis: bool,
}

impl Tex {
    fn json(&self) -> Value {
        let lv: Vec<Value> = self
            .level_index
            .iter()
            .map(|&(level, w, h, _, len, ulen)| json!({"level": level, "width": w, "height": h, "bytes": len, "uncompressed_bytes": ulen}))
            .collect();
        json!({
            "container": self.container,
            "format": self.format,
            "decodable": self.pix.is_some() || self.basis,
            "width": self.width,
            "height": self.height,
            "depth": self.depth,
            "mip_levels": self.levels,
            "array_layers": self.layers,
            "faces": self.faces,
            "cubemap": self.faces == 6,
            "supercompression": self.supercompression,
            "levels": lv,
            "details": self.extra,
        })
    }
}

fn le32(b: &[u8], o: usize) -> Result<u32> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| terr("truncated header"))
}

fn mip(v: u32, level: u32) -> u32 {
    (v >> level.min(31)).max(1)
}

fn dxgi(f: u32) -> (Option<Pix>, &'static str) {
    match f {
        2 => (Some(Pix::RgbaF32), "R32G32B32A32_FLOAT"),
        10 => (Some(Pix::RgbaF16), "R16G16B16A16_FLOAT"),
        28 | 29 => (Some(Pix::Rgba8), "R8G8B8A8_UNORM"),
        49 => (Some(Pix::Rg8), "R8G8_UNORM"),
        61 => (Some(Pix::R8), "R8_UNORM"),
        71 | 72 => (Some(Pix::Bc1a), "BC1"),
        74 | 75 => (Some(Pix::Bc2), "BC2"),
        77 | 78 => (Some(Pix::Bc3), "BC3"),
        80 | 81 => (Some(Pix::Bc4), "BC4"),
        83 | 84 => (Some(Pix::Bc5), "BC5"),
        87 | 91 => (Some(Pix::Bgra8), "B8G8R8A8_UNORM"),
        88 | 93 => (Some(Pix::Bgrx8), "B8G8R8X8_UNORM"),
        95 => (Some(Pix::Bc6u), "BC6H_UF16"),
        96 => (Some(Pix::Bc6s), "BC6H_SF16"),
        98 | 99 => (Some(Pix::Bc7), "BC7"),
        _ => (None, "other DXGI format"),
    }
}

fn dds(b: &[u8]) -> Result<Tex> {
    let height = le32(b, 12)?;
    let width = le32(b, 16)?;
    let depth = le32(b, 24)?.max(1);
    let levels = le32(b, 28)?.max(1);
    let pf_flags = le32(b, 80)?;
    let fourcc = b.get(84..88).ok_or_else(|| terr("truncated"))?;
    let bits = le32(b, 88)?;
    let masks = [le32(b, 92)?, le32(b, 96)?, le32(b, 100)?, le32(b, 104)?];
    let caps2 = le32(b, 112)?;
    let mut faces = if caps2 & 0x200 != 0 {
        (caps2 & 0xFC00).count_ones().max(1)
    } else {
        1
    };
    let mut layers = 1;
    let mut data_off: usize = 128;
    let (pix, format): (Option<Pix>, String) = if pf_flags & 0x4 != 0 {
        match fourcc {
            b"DX10" => {
                let f = le32(b, 128)?;
                let misc = le32(b, 136)?;
                layers = le32(b, 140)?.max(1);
                if misc & 0x4 != 0 {
                    faces = 6;
                }
                data_off = 148;
                let (p, n) = dxgi(f);
                (p, format!("{n} (DXGI {f})"))
            }
            b"DXT1" => (Some(Pix::Bc1a), "BC1 (DXT1)".into()),
            b"DXT2" | b"DXT3" => (Some(Pix::Bc2), "BC2 (DXT3)".into()),
            b"DXT4" | b"DXT5" => (Some(Pix::Bc3), "BC3 (DXT5)".into()),
            b"ATI1" | b"BC4U" | b"BC4S" => (Some(Pix::Bc4), "BC4".into()),
            b"ATI2" | b"BC5U" | b"BC5S" => (Some(Pix::Bc5), "BC5".into()),
            [113, 0, 0, 0] => (Some(Pix::RgbaF16), "R16G16B16A16_FLOAT (D3DFMT 113)".into()),
            [116, 0, 0, 0] => (Some(Pix::RgbaF32), "R32G32B32A32_FLOAT (D3DFMT 116)".into()),
            other => (None, format!("FourCC {:?}", String::from_utf8_lossy(other))),
        }
    } else if pf_flags & 0x40 != 0 && (8..=32).contains(&bits) {
        let p = match (bits, masks) {
            (32, [0xff, 0xff00, 0xff_0000, 0xff00_0000]) => Pix::Rgba8,
            (32, [0xff_0000, 0xff00, 0xff, 0xff00_0000]) => Pix::Bgra8,
            (24, [0xff_0000, 0xff00, 0xff, _]) => Pix::Bgr8,
            (24, [0xff, 0xff00, 0xff_0000, _]) => Pix::Rgb8,
            (_, [r, g, bb, a]) => {
                Pix::Mask(bits, [r, g, bb, if pf_flags & 0x1 != 0 { a } else { 0 }])
            }
        };
        (
            Some(p),
            format!(
                "uncompressed {bits}-bit RGB{}",
                if pf_flags & 0x1 != 0 { "A" } else { "" }
            ),
        )
    } else if pf_flags & 0x20000 != 0 && (8..=16).contains(&bits) {
        (
            Some(Pix::Lum(
                bits,
                masks[0],
                if pf_flags & 0x1 != 0 { masks[3] } else { 0 },
            )),
            format!("luminance {bits}-bit"),
        )
    } else if pf_flags & 0x2 != 0 && bits == 8 {
        (Some(Pix::Lum(8, 0xff, 0)), "alpha 8-bit".into())
    } else {
        (None, format!("pixel format flags {pf_flags:#x}"))
    };
    // Layout: for each layer and face, every mip level in order. Index the first layer/face's levels.
    let mut level_index = Vec::new();
    let mut off = data_off;
    if let Some(p) = pix {
        for l in 0..levels.min(16) {
            let (w, h) = (mip(width, l), mip(height, l));
            let len = p.size(w, h).unwrap_or(0) * u64::from(mip(depth, l));
            level_index.push((l, w, h, off, len as usize, len));
            off = off.saturating_add(len as usize);
        }
    }
    Ok(Tex {
        container: "DDS",
        format,
        pix,
        width,
        height,
        depth,
        levels,
        layers,
        faces,
        supercompression: "none".into(),
        extra: json!({"pixel_format_flags": pf_flags, "fourcc": String::from_utf8_lossy(fourcc).trim_end_matches('\0').to_string()}),
        level_index,
        basis: false,
    })
}

fn gl(internal: u32, format: u32, ty: u32) -> Option<Pix> {
    Some(match internal {
        0x83F0 => Pix::Bc1,
        0x83F1 | 0x8C4D => Pix::Bc1a,
        0x83F2 | 0x8C4E => Pix::Bc2,
        0x83F3 | 0x8C4F => Pix::Bc3,
        0x8DBB | 0x8DBC => Pix::Bc4,
        0x8DBD | 0x8DBE => Pix::Bc5,
        0x8E8C | 0x8E8D => Pix::Bc7,
        0x8E8E => Pix::Bc6s,
        0x8E8F => Pix::Bc6u,
        0x8D64 => Pix::Etc1,
        0x9274 | 0x9275 => Pix::Etc2Rgb,
        0x9276 | 0x9277 => Pix::Etc2A1,
        0x9278 | 0x9279 => Pix::Etc2Rgba,
        0x9270 => Pix::EacR,
        0x9271 => Pix::EacRs,
        0x9272 => Pix::EacRg,
        0x9273 => Pix::EacRgs,
        0x8C00 | 0x8C02 => Pix::Pvrtc(false),
        0x8C01 | 0x8C03 => Pix::Pvrtc(true),
        0x93B0..=0x93BD | 0x93D0..=0x93DD => {
            const D: [(u8, u8); 14] = [
                (4, 4),
                (5, 4),
                (5, 5),
                (6, 5),
                (6, 6),
                (8, 5),
                (8, 6),
                (8, 8),
                (10, 5),
                (10, 6),
                (10, 8),
                (10, 10),
                (12, 10),
                (12, 12),
            ];
            let (w, h) = D[(internal & 0xF) as usize];
            Pix::Astc(w, h)
        }
        _ if ty == 0x1401 => match format {
            0x1908 => Pix::Rgba8,
            0x80E1 => Pix::Bgra8,
            0x1907 => Pix::Rgb8,
            0x80E0 => Pix::Bgr8,
            0x1903 | 0x1909 => Pix::R8,
            0x8227 => Pix::Rg8,
            _ => return None,
        },
        _ if ty == 0x140B && format == 0x1908 => Pix::RgbaF16,
        _ if ty == 0x1406 && format == 0x1908 => Pix::RgbaF32,
        _ => return None,
    })
}

fn ktx1(b: &[u8]) -> Result<Tex> {
    let endian = le32(b, 12)?;
    if endian != 0x0403_0201 {
        return Err(Error::Unsupported("big-endian KTX 1".into()));
    }
    let ty = le32(b, 16)?;
    let format = le32(b, 24)?;
    let internal = le32(b, 28)?;
    let width = le32(b, 36)?;
    let height = le32(b, 40)?.max(1);
    let depth = le32(b, 44)?.max(1);
    let layers = le32(b, 48)?.max(1);
    let faces = le32(b, 52)?.max(1);
    let levels = le32(b, 56)?.max(1);
    let kvd = le32(b, 60)? as usize;
    let pix = gl(internal, format, ty);
    let mut off = 64usize
        .checked_add(kvd)
        .ok_or_else(|| terr("KTX: bad key/value length"))?;
    let mut level_index = Vec::new();
    for l in 0..levels.min(32) {
        let Ok(size) = le32(b, off) else { break };
        let (w, h) = (mip(width, l), mip(height, l));
        level_index.push((l, w, h, off + 4, size as usize, u64::from(size)));
        // A non-array cubemap stores `size` per face, each padded to 4.
        let per = (size as usize).div_ceil(4) * 4;
        let count = if faces == 6 && le32(b, 48)? == 0 {
            6
        } else {
            1
        };
        off = off
            .saturating_add(4)
            .saturating_add(per.saturating_mul(count));
    }
    Ok(Tex {
        container: "KTX 1",
        format: pix.map_or_else(
            || format!("glInternalFormat {internal:#x}"),
            |p| format!("{} (glInternalFormat {internal:#x})", p.name()),
        ),
        pix,
        width,
        height,
        depth,
        levels,
        layers,
        faces,
        supercompression: "none".into(),
        extra: json!({"gl_type": ty, "gl_format": format, "gl_internal_format": internal, "key_value_bytes": kvd}),
        level_index,
        basis: false,
    })
}

fn vk(f: u32) -> Option<Pix> {
    Some(match f {
        9 | 15 => Pix::R8,
        16 | 22 => Pix::Rg8,
        23 | 29 => Pix::Rgb8,
        30 | 36 => Pix::Bgr8,
        37 | 43 => Pix::Rgba8,
        44 | 50 => Pix::Bgra8,
        97 => Pix::RgbaF16,
        109 => Pix::RgbaF32,
        131 | 132 => Pix::Bc1,
        133 | 134 => Pix::Bc1a,
        135 | 136 => Pix::Bc2,
        137 | 138 => Pix::Bc3,
        139 | 140 => Pix::Bc4,
        141 | 142 => Pix::Bc5,
        143 => Pix::Bc6u,
        144 => Pix::Bc6s,
        145 | 146 => Pix::Bc7,
        147 | 148 => Pix::Etc2Rgb,
        149 | 150 => Pix::Etc2A1,
        151 | 152 => Pix::Etc2Rgba,
        153 => Pix::EacR,
        154 => Pix::EacRs,
        155 => Pix::EacRg,
        156 => Pix::EacRgs,
        157..=184 => {
            const D: [(u8, u8); 14] = [
                (4, 4),
                (5, 4),
                (5, 5),
                (6, 5),
                (6, 6),
                (8, 5),
                (8, 6),
                (8, 8),
                (10, 5),
                (10, 6),
                (10, 8),
                (10, 10),
                (12, 10),
                (12, 12),
            ];
            let (w, h) = D[((f - 157) / 2) as usize];
            Pix::Astc(w, h)
        }
        1_000_054_000 | 1_000_054_004 => Pix::Pvrtc(true),
        1_000_054_001 | 1_000_054_005 => Pix::Pvrtc(false),
        _ => return None,
    })
}

fn ktx2(b: &[u8]) -> Result<Tex> {
    let r = ktx2::Reader::new(b).map_err(|e| terr(format!("KTX2: {e:?}")))?;
    let h = r.header();
    let vkf = h.format.map_or(0, |f| f.value());
    let scheme = h.supercompression_scheme.map_or(0, |s| s.value());
    let model = r
        .basic_dfd()
        .and_then(|d| d.color_model)
        .map_or(0, |m| m.value());
    // Basis payloads: BasisLZ (ETC1S) supercompression, or the UASTC / XUASTC colour models.
    let basis = scheme == 1 || (vkf == 0 && matches!(model, 163 | 166 | 167 | 168));
    let pix = if basis { None } else { vk(vkf) };
    let base = b.as_ptr() as usize;
    let level_index: Vec<_> = r
        .levels()
        .enumerate()
        .map(|(i, l)| {
            let i = i as u32;
            (
                i,
                mip(h.pixel_width, i),
                mip(h.pixel_height.max(1), i),
                l.data.as_ptr() as usize - base,
                l.data.len(),
                l.uncompressed_byte_length,
            )
        })
        .collect();
    let sc = match scheme {
        0 => "none".to_string(),
        1 => "BasisLZ".into(),
        2 => "Zstandard".into(),
        3 => "zlib".into(),
        n => format!("scheme {n}"),
    };
    let writer = r.writer().map(str::to_string);
    let format = if basis {
        match model {
            163 => "Basis ETC1S".to_string(),
            166 => "Basis UASTC".into(),
            167 => "Basis UASTC HDR".into(),
            m => {
                if scheme == 1 {
                    "Basis ETC1S".into()
                } else {
                    format!("Basis (colour model {m})")
                }
            }
        }
    } else {
        pix.map_or_else(
            || format!("VkFormat {vkf}"),
            |p| format!("{} (VkFormat {vkf})", p.name()),
        )
    };
    Ok(Tex {
        container: "KTX 2",
        format,
        pix,
        width: h.pixel_width,
        height: h.pixel_height.max(1),
        depth: h.pixel_depth.max(1),
        levels: h.level_count.max(1),
        layers: h.layer_count.max(1),
        faces: h.face_count.max(1),
        supercompression: sc,
        extra: json!({"vk_format": vkf, "dfd_color_model": model, "writer": writer,
            "transfer_function": r.transfer_function().map(|t| t.value()), "premultiplied_alpha": r.is_alpha_premultiplied()}),
        level_index,
        basis,
    })
}

fn basis_file(b: &[u8]) -> Result<Tex> {
    let t = basisu::Transcoder::new(b).map_err(|e| terr(format!("Basis: {e:?}")))?;
    let (w, h) = t.base_dimensions();
    let level_index = (0..t.level_count().min(32))
        .filter_map(|l| {
            t.image_level_info(l)
                .ok()
                .map(|i| (l, i.width, i.height, 0, 0, 0))
        })
        .collect();
    Ok(Tex {
        container: "Basis Universal (.basis)",
        format: format!("Basis {:?}", t.source_format()),
        pix: None,
        width: w,
        height: h,
        depth: 1,
        levels: t.level_count(),
        layers: t.layer_count().max(1),
        faces: t.face_count().max(1),
        supercompression: format!("{:?}", t.supercompression()),
        extra: json!({"alpha": t.has_alpha(), "video": t.is_video()}),
        level_index,
        basis: true,
    })
}

fn parse(b: &[u8], kind: Kind) -> Result<Tex> {
    match kind {
        Kind::Dds => dds(b),
        Kind::Ktx => ktx1(b),
        Kind::Ktx2 => ktx2(b),
        Kind::Basis => basis_file(b),
        _ => Err(terr("not a texture")),
    }
}

/// Transcode a Basis level (`.basis` or Basis-KTX2) to RGBA8.
fn basis_level(b: &[u8], level: u32, layer: u32, face: u32) -> Result<RgbaImage> {
    let t = basisu::Transcoder::new(b).map_err(|e| terr(format!("Basis: {e:?}")))?;
    let info = t
        .image_level_info(level)
        .map_err(|e| terr(format!("Basis: {e:?}")))?;
    check_size(info.width, info.height)?;
    let flags = basisu::DecodeFlags::NONE;
    let hdr = matches!(
        t.source_format(),
        basisu::SourceFormat::UastcHdr4x4
            | basisu::SourceFormat::AstcHdr6x6
            | basisu::SourceFormat::UastcHdr6x6
    );
    if hdr {
        let raw = t
            .transcode_image(level, layer, face, basisu::TargetFormat::RgbaHalf, flags)
            .map_err(|e| terr(format!("Basis HDR: {e:?}")))?;
        return pixels(Pix::RgbaF16, info.width, info.height, &raw);
    }
    let raw = t
        .transcode_image(level, layer, face, basisu::TargetFormat::Rgba32, flags)
        .map_err(|e| terr(format!("Basis: {e:?}")))?;
    RgbaImage::from_raw(info.width, info.height, raw).ok_or_else(|| terr("Basis: short output"))
}

/// Level bytes after supercompression is undone (bounded by the declared uncompressed length).
fn level_bytes<'a>(b: &'a [u8], t: &Tex, i: usize) -> Result<std::borrow::Cow<'a, [u8]>> {
    let &(_, w, h, off, len, ulen) = t.level_index.get(i).ok_or_else(|| terr("no such level"))?;
    let raw = b
        .get(off..off.saturating_add(len))
        .ok_or_else(|| terr(format!("level {i} past end of file")))?;
    let expect = t.pix.and_then(|p| p.size(w, h)).unwrap_or(ulen);
    let cap = ulen.max(expect).min(crate::MAX_PIXELS * 16);
    let inflate = |r: &mut dyn Read| -> Result<Vec<u8>> {
        let mut out = Vec::new();
        r.take(cap)
            .read_to_end(&mut out)
            .map_err(|e| terr(format!("level {i}: {e}")))?;
        Ok(out)
    };
    Ok(match t.supercompression.as_str() {
        "Zstandard" => {
            let mut d = ruzstd::decoding::StreamingDecoder::new(raw)
                .map_err(|e| terr(format!("zstd: {e}")))?;
            std::borrow::Cow::Owned(inflate(&mut d)?)
        }
        "zlib" => std::borrow::Cow::Owned(inflate(&mut flate2::read::ZlibDecoder::new(raw))?),
        _ => std::borrow::Cow::Borrowed(raw),
    })
}

pub(crate) fn inspect(b: &[u8], kind: Kind) -> Result<Value> {
    guarded("texture", || Ok(parse(b, kind)?.json()))
}

pub(crate) fn decode(b: &[u8], kind: Kind) -> Result<Decoded> {
    guarded("texture", || {
        let t = parse(b, kind)?;
        let image = if t.basis {
            basis_level(b, 0, 0, 0)?
        } else {
            let pix = t
                .pix
                .ok_or_else(|| Error::Unsupported(format!("{} {}", t.container, t.format)))?;
            let data = level_bytes(b, &t, 0)?;
            pixels(pix, t.width, t.height.max(1), &data)?
        };
        let mut notes = Vec::new();
        if t.levels > 1 || t.faces > 1 || t.layers > 1 || t.depth > 1 {
            notes.push(format!(
                "mip 0 of {} levels{}{}{}",
                t.levels,
                if t.faces > 1 {
                    format!(", face 0 of {}", t.faces)
                } else {
                    String::new()
                },
                if t.layers > 1 {
                    format!(", layer 0 of {}", t.layers)
                } else {
                    String::new()
                },
                if t.depth > 1 {
                    format!(", slice 0 of {}", t.depth)
                } else {
                    String::new()
                },
            ));
        }
        notes.push(format!("{} {}", t.container, t.format));
        Ok(Decoded { image, notes })
    })
}

/// Decode every mip level of face 0 / layer 0 (at most `max_levels`), for a contact sheet.
pub fn surfaces(b: &[u8], kind: Kind, max_levels: usize) -> Result<Vec<Surface>> {
    guarded("texture", || {
        let t = parse(b, kind)?;
        let mut out = Vec::new();
        for (i, &(level, w, h, ..)) in t.level_index.iter().enumerate().take(max_levels) {
            let image = if t.basis {
                basis_level(b, level, 0, 0)?
            } else {
                let pix = t
                    .pix
                    .ok_or_else(|| Error::Unsupported(format!("{} {}", t.container, t.format)))?;
                pixels(pix, w, h, &level_bytes(b, &t, i)?)?
            };
            out.push(Surface {
                level,
                layer: 0,
                face: 0,
                width: image.width(),
                height: image.height(),
                image,
            });
        }
        Ok(out)
    })
}
