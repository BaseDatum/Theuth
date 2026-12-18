//! Content sniffing: HEIF by its `ftyp` brands, camera RAW by container magic and, for the TIFF-based ones, the
//! `DNGVersion` tag or the camera maker in IFD0. Works on a file head (8 KiB is enough for every sample seen).

/// A picture this crate decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// HEIF still image coded with HEVC (`.heic`, `.heif`, `.hif`).
    Heif,
    /// Camera RAW.
    Raw(RawKind),
}

/// Camera RAW containers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawKind {
    /// Adobe DNG.
    Dng,
    /// Canon CR2 (TIFF).
    Cr2,
    /// Canon CR3 (ISO-BMFF `crx `).
    Cr3,
    /// Nikon NEF / NRW.
    Nef,
    /// Sony ARW / SR2 / SRF.
    Arw,
    /// Olympus / OM System ORF.
    Orf,
    /// Panasonic / Leica RW2 / RWL.
    Rw2,
    /// Pentax / Ricoh PEF.
    Pef,
    /// Samsung SRW.
    Srw,
    /// Fujifilm RAF.
    Raf,
    /// Another TIFF-based RAW whose maker is a camera vendor (Hasselblad, Kodak, Leaf, Phase One, Minolta, Epson…).
    Other,
}

impl RawKind {
    /// Upper-case container name (`"DNG"`, `"CR3"`, …).
    pub fn label(self) -> &'static str {
        match self {
            RawKind::Dng => "DNG",
            RawKind::Cr2 => "CR2",
            RawKind::Cr3 => "CR3",
            RawKind::Nef => "NEF",
            RawKind::Arw => "ARW",
            RawKind::Orf => "ORF",
            RawKind::Rw2 => "RW2",
            RawKind::Pef => "PEF",
            RawKind::Srw => "SRW",
            RawKind::Raf => "RAF",
            RawKind::Other => "camera RAW",
        }
    }
}

impl Kind {
    /// Display name: `"HEIC"` or the RAW container.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Heif => "HEIC",
            Kind::Raw(r) => r.label(),
        }
    }

    /// MIME type.
    pub fn mime(self) -> &'static str {
        match self {
            Kind::Heif => "image/heic",
            Kind::Raw(RawKind::Dng) => "image/x-adobe-dng",
            Kind::Raw(_) => "image/x-raw",
        }
    }
}

/// HEVC-coded HEIF major brands (AVIF's `avif`/`avis` are not ours).
const HEIF_BRANDS: [&[u8; 4]; 8] = [
    b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs",
];

impl Kind {
    /// Uniform Type Identifier (Apple's type-identifier hint for ImageIO).
    pub fn uti(self) -> &'static str {
        match self {
            Kind::Heif => "public.heic",
            Kind::Raw(r) => match r {
                RawKind::Dng => "com.adobe.raw-image",
                RawKind::Cr2 => "com.canon.cr2-raw-image",
                RawKind::Cr3 => "com.canon.cr3-raw-image",
                RawKind::Nef => "com.nikon.raw-image",
                RawKind::Arw => "com.sony.arw-raw-image",
                RawKind::Orf => "com.olympus.raw-image",
                RawKind::Rw2 => "com.panasonic.rw2-raw-image",
                RawKind::Pef => "com.pentax.raw-image",
                RawKind::Srw => "com.samsung.raw-image",
                RawKind::Raf => "com.fuji.raw-image",
                RawKind::Other => "public.camera-raw-image",
            },
        }
    }
}

/// The kind of `head` (the first bytes of a file), or `None`.
pub fn sniff(head: &[u8]) -> Option<Kind> {
    if head.starts_with(b"FUJIFILMCCD-RAW") {
        return Some(Kind::Raw(RawKind::Raf));
    }
    if head.starts_with(b"IIRO") || head.starts_with(b"IIRS") || head.starts_with(b"MMOR") {
        return Some(Kind::Raw(RawKind::Orf));
    }
    if head.starts_with(b"IIU\0") {
        return Some(Kind::Raw(RawKind::Rw2));
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return ftyp(head);
    }
    if head.starts_with(b"II*\0") || head.starts_with(b"MM\0*") {
        return tiff(head).map(Kind::Raw);
    }
    None
}

fn ftyp(head: &[u8]) -> Option<Kind> {
    let size = u32::from_be_bytes(head[0..4].try_into().ok()?) as usize;
    let major: &[u8] = &head[8..12];
    if major == b"crx " {
        return Some(Kind::Raw(RawKind::Cr3));
    }
    let end = size.clamp(16, head.len().max(16)).min(head.len());
    let compat: Vec<&[u8]> = head
        .get(16..end)
        .unwrap_or(&[])
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| c.as_slice())
        .collect();
    if HEIF_BRANDS.iter().any(|b| major == *b) {
        return Some(Kind::Heif);
    }
    if major == b"mif1" || major == b"msf1" {
        // A generic HEIF major brand: HEVC unless a compatible brand says AV1.
        if compat.iter().any(|b| *b == b"avif" || *b == b"avis") {
            return None;
        }
        return Some(Kind::Heif);
    }
    None
}

/// TIFF-based RAW from IFD0: `DNGVersion` → DNG, `CR` at byte 8 → CR2, else the `Make` tag's vendor.
fn tiff(b: &[u8]) -> Option<RawKind> {
    if b.len() >= 10 && &b[8..10] == b"CR" {
        return Some(RawKind::Cr2);
    }
    let le = b[0] == b'I';
    let u16_at = |o: usize| -> Option<u16> {
        let s: [u8; 2] = b.get(o..o + 2)?.try_into().ok()?;
        Some(if le {
            u16::from_le_bytes(s)
        } else {
            u16::from_be_bytes(s)
        })
    };
    let u32_at = |o: usize| -> Option<u32> {
        let s: [u8; 4] = b.get(o..o + 4)?.try_into().ok()?;
        Some(if le {
            u32::from_le_bytes(s)
        } else {
            u32::from_be_bytes(s)
        })
    };
    let ifd = u32_at(4)? as usize;
    let n = usize::from(u16_at(ifd)?).min(512);
    let mut make: Option<String> = None;
    for i in 0..n {
        let e = ifd + 2 + i * 12;
        let Some(tag) = u16_at(e) else { break };
        match tag {
            0xC612 => return Some(RawKind::Dng),
            0x010F => {
                let count = u32_at(e + 4)? as usize;
                let at = if count <= 4 {
                    e + 8
                } else {
                    u32_at(e + 8)? as usize
                };
                if let Some(s) = b.get(at..at + count.min(64)) {
                    make = Some(
                        String::from_utf8_lossy(s)
                            .trim_matches(|c: char| c == '\0' || c.is_whitespace())
                            .to_ascii_lowercase(),
                    );
                }
            }
            _ => {}
        }
    }
    vendor(&make?)
}

fn vendor(make: &str) -> Option<RawKind> {
    let m = make;
    Some(if m.starts_with("canon") {
        RawKind::Cr2
    } else if m.starts_with("nikon") {
        RawKind::Nef
    } else if m.starts_with("sony") {
        RawKind::Arw
    } else if m.starts_with("pentax") || m.starts_with("ricoh") || m.starts_with("asahi") {
        RawKind::Pef
    } else if m.starts_with("samsung") {
        RawKind::Srw
    } else if m.starts_with("olympus") || m.starts_with("om digital") {
        RawKind::Orf
    } else if m.starts_with("panasonic") || m.starts_with("leica") {
        RawKind::Rw2
    } else if m.starts_with("fujifilm") {
        RawKind::Raf
    } else if [
        "hasselblad",
        "kodak",
        "eastman kodak",
        "leaf",
        "phase one",
        "minolta",
        "konica minolta",
        "mamiya",
        "sigma",
    ]
    .iter()
    .any(|v| m.starts_with(v))
    {
        RawKind::Other
    } else {
        return None;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ftyp_box(major: &[u8; 4], compat: &[&[u8; 4]]) -> Vec<u8> {
        let mut b = Vec::new();
        let size = 16 + 4 * compat.len();
        b.extend_from_slice(&(size as u32).to_be_bytes());
        b.extend_from_slice(b"ftyp");
        b.extend_from_slice(major);
        b.extend_from_slice(&[0; 4]);
        for c in compat {
            b.extend_from_slice(*c);
        }
        b
    }

    #[test]
    fn heif_brands_and_avif_exclusion() {
        assert_eq!(
            sniff(&ftyp_box(b"heic", &[b"mif1", b"heic"])),
            Some(Kind::Heif)
        );
        assert_eq!(sniff(&ftyp_box(b"mif1", &[b"heic"])), Some(Kind::Heif));
        assert_eq!(sniff(&ftyp_box(b"mif1", &[b"avif", b"mif1"])), None);
        assert_eq!(sniff(&ftyp_box(b"avif", &[b"mif1"])), None);
        assert_eq!(sniff(&ftyp_box(b"isom", &[b"mp41"])), None);
        assert_eq!(
            sniff(&ftyp_box(b"crx ", &[b"crx "])),
            Some(Kind::Raw(RawKind::Cr3))
        );
    }

    #[test]
    fn magic_raw_containers() {
        assert_eq!(
            sniff(b"FUJIFILMCCD-RAW 0201FF383501"),
            Some(Kind::Raw(RawKind::Raf))
        );
        assert_eq!(sniff(b"IIRO\x08\0\0\0"), Some(Kind::Raw(RawKind::Orf)));
        assert_eq!(sniff(b"IIU\0\x08\0\0\0"), Some(Kind::Raw(RawKind::Rw2)));
        assert_eq!(
            sniff(b"II*\0\x10\0\0\0CR\x02\0"),
            Some(Kind::Raw(RawKind::Cr2))
        );
    }

    fn tiff_with(tags: &[(u16, u16, &[u8])]) -> Vec<u8> {
        // Little-endian TIFF, IFD0 at 8, values after the IFD.
        let mut b = b"II*\0\x08\0\0\0".to_vec();
        let n = tags.len();
        let data_at = 8 + 2 + n * 12 + 4;
        let mut data = Vec::new();
        b.extend_from_slice(&(n as u16).to_le_bytes());
        for (tag, typ, val) in tags {
            b.extend_from_slice(&tag.to_le_bytes());
            b.extend_from_slice(&typ.to_le_bytes());
            b.extend_from_slice(&(val.len() as u32).to_le_bytes());
            if val.len() <= 4 {
                let mut v = val.to_vec();
                v.resize(4, 0);
                b.extend_from_slice(&v);
            } else {
                b.extend_from_slice(&((data_at + data.len()) as u32).to_le_bytes());
                data.extend_from_slice(val);
            }
        }
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&data);
        b
    }

    #[test]
    fn tiff_raw_by_dng_version_or_maker() {
        assert_eq!(
            sniff(&tiff_with(&[(0xC612, 1, &[1, 4, 0, 0])])),
            Some(Kind::Raw(RawKind::Dng))
        );
        assert_eq!(
            sniff(&tiff_with(&[(0x010F, 2, b"NIKON CORPORATION\0")])),
            Some(Kind::Raw(RawKind::Nef))
        );
        assert_eq!(
            sniff(&tiff_with(&[(0x010F, 2, b"SONY\0")])),
            Some(Kind::Raw(RawKind::Arw))
        );
        assert_eq!(
            sniff(&tiff_with(&[(0x010F, 2, b"PENTAX Corporation \0")])),
            Some(Kind::Raw(RawKind::Pef))
        );
        // A scanner TIFF, or one with no maker, is not RAW.
        assert_eq!(sniff(&tiff_with(&[(0x010F, 2, b"EPSON scanner\0")])), None);
        assert_eq!(sniff(&tiff_with(&[(0x0100, 3, &[16, 0])])), None);
        // Truncated or garbage headers never panic.
        assert_eq!(sniff(b"II*\0\xff\xff\xff\x7f"), None);
        assert_eq!(sniff(b"MM\0*"), None);
    }
}
