//! Metadata without decoding pixels: HEIF container facts (heifer), RAW camera/sensor/preview facts (flashraw), and
//! EXIF fields (kamadak-exif) for both.

use serde_json::{Map, Value, json};

use crate::Kind;

/// One EXIF field.
#[derive(Clone, Debug)]
pub struct ExifField {
    /// Directory: `"primary"`, `"thumbnail"`, … (kamadak's IFD name).
    pub ifd: String,
    /// Tag name (`"Model"`, `"FNumber"`, …) or `"Tag(0x1234)"`.
    pub tag: String,
    /// Display value with units.
    pub value: String,
}

impl ExifField {
    /// As a JSON object `{ifd, tag, value}`.
    pub fn to_json(&self) -> Value {
        json!({"ifd": self.ifd, "tag": self.tag, "value": self.value})
    }
}

/// The source size as the header says, `None` when unknown (or no parser is compiled in).
#[allow(unused_variables)]
pub(crate) fn dimensions(bytes: &[u8], kind: Kind) -> Option<(u32, u32)> {
    match kind {
        #[cfg(feature = "heic-rust")]
        Kind::Heif => crate::heif::info(bytes).map(|i| (i.width, i.height)),
        #[cfg(feature = "raw-rust")]
        Kind::Raw(_) => {
            let m = flashraw::read_metadata(bytes).ok()?;
            let (w, h) = m.image_size().unwrap_or((m.width, m.height));
            (w > 0 && h > 0).then_some((w, h))
        }
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

/// The EXIF block of the file as a TIFF stream, if any.
#[allow(unused_variables)]
fn exif_blob(bytes: &[u8], kind: Kind) -> Option<Vec<u8>> {
    let blob = match kind {
        #[cfg(feature = "heic-rust")]
        Kind::Heif => heifer::read_metadata(bytes).ok()?.exif?,
        #[cfg(feature = "raw-rust")]
        Kind::Raw(_) => flashraw::FlashRaw::open(bytes).ok()?.exif_bytes()?.to_vec(),
        #[allow(unreachable_patterns)]
        _ => return None,
    };
    // HEIF's Exif item may start with a 4-byte header offset and/or `Exif\0\0`: start at the TIFF header.
    let at = blob
        .windows(4)
        .position(|w| w == b"II*\0" || w == b"MM\0*")?;
    Some(blob[at..].to_vec())
}

/// Every EXIF field of the file (empty when it has none).
pub fn exif_fields(bytes: &[u8], kind: Kind) -> Vec<ExifField> {
    let Some(blob) = exif_blob(bytes, kind) else {
        return Vec::new();
    };
    let Ok(ex) = exif::Reader::new().read_raw(blob) else {
        return Vec::new();
    };
    ex.fields()
        .map(|f| ExifField {
            ifd: format!("{:?}", f.ifd_num).to_ascii_lowercase(),
            tag: f.tag.to_string(),
            value: {
                let mut v = f.display_value().with_unit(&ex).to_string();
                if v.len() > 256 {
                    let mut end = 256;
                    while !v.is_char_boundary(end) {
                        end -= 1;
                    }
                    v.truncate(end);
                    v.push('…');
                }
                v
            },
        })
        .collect()
}

/// The camera facts of the EXIF block: make, model, lens, capture time, exposure, orientation, GPS presence.
fn exif_summary(bytes: &[u8], kind: Kind) -> Value {
    let Some(blob) = exif_blob(bytes, kind) else {
        return Value::Null;
    };
    let Ok(ex) = exif::Reader::new().read_raw(blob) else {
        return Value::Null;
    };
    let mut m = Map::new();
    let mut put = |key: &str, tag: exif::Tag| {
        if let Some(f) = ex.get_field(tag, exif::In::PRIMARY) {
            let v = f.display_value().with_unit(&ex).to_string();
            let v = v.trim_matches('"').trim().to_string();
            if !v.is_empty() {
                m.insert(key.into(), Value::String(v));
            }
        }
    };
    put("make", exif::Tag::Make);
    put("model", exif::Tag::Model);
    put("lens", exif::Tag::LensModel);
    put("software", exif::Tag::Software);
    put("captured", exif::Tag::DateTimeOriginal);
    put("iso", exif::Tag::PhotographicSensitivity);
    put("exposure_time", exif::Tag::ExposureTime);
    put("f_number", exif::Tag::FNumber);
    put("focal_length", exif::Tag::FocalLength);
    put("orientation", exif::Tag::Orientation);
    if ex
        .get_field(exif::Tag::GPSLatitude, exif::In::PRIMARY)
        .is_some()
    {
        m.insert("gps".into(), Value::Bool(true));
    }
    Value::Object(m)
}

/// Decoders this build would try for `kind`, in order.
fn decoders(kind: Kind) -> Vec<&'static str> {
    let mut d = Vec::new();
    if matches!(kind, Kind::Raw(_)) && cfg!(feature = "raw-rust") {
        d.push("flashraw-preview");
    }
    if cfg!(target_vendor = "apple") {
        d.push("imageio");
    }
    if cfg!(windows) {
        d.push("wic");
    }
    match kind {
        Kind::Heif if cfg!(feature = "heic-rust") => d.push("heifer"),
        Kind::Raw(_) if cfg!(feature = "raw-rust") => d.push("flashraw"),
        _ => {}
    }
    d
}

/// A JSON summary of the file: container facts, camera/EXIF facts, colour, auxiliary images (HEIF) or sensor and
/// previews (RAW), and the decoders this build would use. Never decodes pixels.
pub fn inspect(bytes: &[u8], kind: Kind) -> Value {
    let mut m = Map::new();
    m.insert("kind".into(), json!(kind.label()));
    m.insert("mime".into(), json!(kind.mime()));
    m.insert("bytes".into(), json!(bytes.len()));
    match kind {
        Kind::Heif => heif_facts(bytes, &mut m),
        Kind::Raw(_) => raw_facts(bytes, &mut m),
    }
    let ex = exif_summary(bytes, kind);
    if !ex.is_null() {
        m.insert("exif".into(), ex);
    }
    m.insert("decoders".into(), json!(decoders(kind)));
    Value::Object(m)
}

#[allow(unused_variables)]
fn heif_facts(bytes: &[u8], m: &mut Map<String, Value>) {
    #[cfg(feature = "heic-rust")]
    {
        match heifer::read_info(bytes) {
            Ok(i) => {
                m.insert("width".into(), json!(i.width));
                m.insert("height".into(), json!(i.height));
                m.insert("bit_depth".into(), json!(i.bit_depth));
                m.insert("has_alpha".into(), json!(i.has_alpha));
                m.insert("major_brand".into(), json!(i.major_brand.to_string()));
                m.insert("item_type".into(), json!(i.item_type.to_string()));
                m.insert("sequence".into(), json!(i.has_sequence));
            }
            Err(e) => {
                m.insert("container_error".into(), json!(e.to_string()));
                return;
            }
        }
        if let Ok(md) = heifer::read_metadata(bytes) {
            if let Some(icc) = &md.icc_profile {
                m.insert("icc".into(), icc_summary(icc));
            }
            m.insert("xmp".into(), json!(md.xmp.as_ref().map(Vec::len)));
            if let Some(cll) = &md.content_light_level {
                m.insert("hdr_content_light_level".into(), json!(format!("{cll:?}")));
            }
        }
        if let Ok(aux) = heifer::auxiliary_images(bytes) {
            let list: Vec<Value> = aux
                .iter()
                .map(|a| json!({"urn": a.urn, "item_type": a.item_type.to_string(), "width": a.width, "height": a.height, "bit_depth": a.bit_depth}))
                .collect();
            m.insert("auxiliary_images".into(), Value::Array(list));
        }
    }
    #[cfg(not(feature = "heic-rust"))]
    m.insert(
        "note".into(),
        json!("container details need the heic-rust feature"),
    );
}

/// ICC profile size, device class and colour space (header fields), and its description when it is a `desc` tag.
fn icc_summary(icc: &[u8]) -> Value {
    let four = |o: usize| {
        icc.get(o..o + 4)
            .map(|s| String::from_utf8_lossy(s).trim().to_string())
    };
    json!({
        "bytes": icc.len(),
        "colour_space": four(16),
        "class": four(12),
        "description": icc_description(icc),
    })
}

fn icc_description(icc: &[u8]) -> Option<String> {
    let be32 = |o: usize| -> Option<usize> {
        Some(u32::from_be_bytes(icc.get(o..o + 4)?.try_into().ok()?) as usize)
    };
    let n = be32(128)?.min(256);
    for i in 0..n {
        let e = 132 + i * 12;
        if icc.get(e..e + 4)? != b"desc" {
            continue;
        }
        let (off, len) = (be32(e + 4)?, be32(e + 8)?);
        let tag = icc.get(off..off.checked_add(len)?)?;
        return match tag.get(0..4)? {
            b"desc" => {
                let l = u32::from_be_bytes(tag.get(8..12)?.try_into().ok()?) as usize;
                Some(
                    String::from_utf8_lossy(tag.get(12..12 + l.min(200))?)
                        .trim_end_matches('\0')
                        .to_string(),
                )
            }
            b"mluc" => {
                let size = be32(off + 20)?;
                let start = be32(off + 24)?;
                let s = tag.get(start..start.checked_add(size.min(400))?)?;
                let units: Vec<u16> = s
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .collect();
                Some(
                    String::from_utf16_lossy(&units)
                        .trim_end_matches('\0')
                        .to_string(),
                )
            }
            _ => None,
        };
    }
    None
}

#[allow(unused_variables)]
fn raw_facts(bytes: &[u8], m: &mut Map<String, Value>) {
    #[cfg(feature = "raw-rust")]
    {
        let raw = match flashraw::FlashRaw::open(bytes) {
            Ok(r) => r,
            Err(e) => {
                m.insert("container_error".into(), json!(e.to_string()));
                return;
            }
        };
        let md = raw.metadata();
        let fi = raw.frame_info();
        let (w, h) = md.image_size().unwrap_or((md.width, md.height));
        m.insert("format".into(), json!(raw.format().to_string()));
        m.insert("make".into(), json!(md.make.trim()));
        m.insert("model".into(), json!(md.model.trim()));
        if !md.canonical_model.is_empty() {
            m.insert(
                "camera".into(),
                json!(format!("{} {}", md.canonical_make, md.canonical_model).trim()),
            );
        }
        if let Some(l) = md.lens.model.as_deref().filter(|s| !s.trim().is_empty()) {
            m.insert("lens".into(), json!(l.trim()));
        }
        let e = &md.exposure;
        m.insert(
            "exposure".into(),
            json!({
                "iso": e.iso,
                "exposure_time_s": e.exposure_time,
                "f_number": e.f_number,
                "focal_length_mm": e.focal_length,
                "exposure_bias_ev": e.exposure_bias,
            }),
        );
        if let Some(t) = &md.capture_time {
            m.insert("captured".into(), json!(t));
        }
        m.insert("orientation".into(), json!(md.orientation as u32));
        m.insert("width".into(), json!(w));
        m.insert("height".into(), json!(h));
        m.insert("sensor_width".into(), json!(md.raw_width));
        m.insert("sensor_height".into(), json!(md.raw_height));
        m.insert("bits_per_sample".into(), json!(md.bits_per_sample));
        if let Some(c) = &md.compression {
            m.insert("compression".into(), json!(c.to_string()));
        }
        m.insert(
            "cfa".into(),
            json!(fi.cfa.as_ref().map(ToString::to_string)),
        );
        m.insert("samples_per_pixel".into(), json!(fi.cpp));
        if let Some(wb) = &fi.white_balance {
            m.insert("white_balance_as_shot".into(), json!(wb.coeffs));
        }
        if let Some(v) = md.dng_version {
            m.insert(
                "dng_version".into(),
                json!(format!("{}.{}.{}.{}", v[0], v[1], v[2], v[3])),
            );
        }
        if md.gps.is_some() {
            m.insert("gps".into(), json!(true));
        }
        let previews: Vec<Value> = md
            .previews
            .iter()
            .map(|p| {
                json!({
                    "width": p.width,
                    "height": p.height,
                    "bytes": p.length,
                    "encoding": format!("{:?}", p.encoding).to_ascii_lowercase(),
                    "kind": format!("{:?}", p.kind).to_ascii_lowercase(),
                })
            })
            .collect();
        m.insert("previews".into(), Value::Array(previews));
    }
    #[cfg(not(feature = "raw-rust"))]
    m.insert(
        "note".into(),
        json!("sensor details need the raw-rust feature"),
    );
}

/// Embedded previews, largest first: `(index, width, height, encoding, bytes)` for [`preview_bytes`].
#[allow(unused_variables)]
pub fn previews(bytes: &[u8]) -> Vec<(usize, u32, u32, &'static str, &[u8])> {
    #[cfg(feature = "raw-rust")]
    {
        let Ok(raw) = flashraw::FlashRaw::open(bytes) else {
            return Vec::new();
        };
        let mut out: Vec<(usize, u32, u32, &'static str, &[u8])> = raw
            .previews()
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let enc = match p.encoding {
                    flashraw::PreviewEncoding::Jpeg => "jpeg",
                    flashraw::PreviewEncoding::JpegXl => "jxl",
                    flashraw::PreviewEncoding::Heif => "heic",
                    _ => return None,
                };
                let start = usize::try_from(p.offset).ok()?;
                let end = start.checked_add(usize::try_from(p.length).ok()?)?;
                Some((i, p.width, p.height, enc, bytes.get(start..end)?))
            })
            .collect();
        out.sort_by_key(|(_, w, h, _, b)| {
            std::cmp::Reverse((u64::from(*w) * u64::from(*h), b.len()))
        });
        out
    }
    #[cfg(not(feature = "raw-rust"))]
    Vec::new()
}

/// The EXIF `Orientation` (1–8), 1 when absent.
#[allow(dead_code)]
pub(crate) fn exif_orientation(bytes: &[u8], kind: Kind) -> u32 {
    exif_blob(bytes, kind)
        .and_then(|b| exif::Reader::new().read_raw(b).ok())
        .and_then(|ex| {
            ex.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
                .and_then(|f| f.value.get_uint(0))
        })
        .unwrap_or(1)
}
