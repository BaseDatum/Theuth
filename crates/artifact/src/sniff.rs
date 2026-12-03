//! Ingest-time content checks (120 §9a): a `.pdf`, image or `.svg` name whose
//! bytes are not that format is demoted to [`Kind::File`] — a download chip on
//! every client — so the record never lies about what the viewer will do and an
//! HTML file under a `.pdf` name can never reach a document frame. `Html`
//! (meant to be scripted), `Text`, `Markdown` and `Csv` are never sniffed.

use crate::Kind;
use crate::inline;

/// `(kind, reason)`: the kind to store and, when demoted, the note the model reads.
pub fn demote(kind: Kind, bytes: &[u8]) -> (Kind, Option<&'static str>) {
    let reason = match kind {
        Kind::Pdf if !bytes.starts_with(b"%PDF-") => {
            "bytes are not a PDF (no %PDF- header); shown as a downloadable file"
        }
        Kind::Image
            if !matches!(
                inline::raster_mime(bytes),
                Some("image/png" | "image/jpeg" | "image/gif" | "image/webp")
            ) =>
        {
            "bytes are not a PNG, JPEG, GIF or WebP image; shown as a downloadable file"
        }
        Kind::Svg if !inline::has_svg_root(bytes) => {
            "bytes are not an SVG (no <svg> root element); shown as a downloadable file"
        }
        Kind::Model if !is_model_bytes(bytes) => {
            "bytes are not a valid 3D model (GLB, glTF, STL or 3MF); shown as a downloadable file"
        }
        Kind::Scene if !is_scene_bytes(bytes) => {
            "bytes are not a .scene3d document (expected JSON with v: 1); shown as a downloadable file"
        }
        _ => return (kind, None),
    };
    (Kind::File, Some(reason))
}

fn is_disallowed_non_model_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(b"\xff\xd8\xff")
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || (bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
        || bytes.starts_with(b"%PDF-")
}

fn is_model_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() || is_disallowed_non_model_magic(bytes) {
        return false;
    }
    // GLB (binary glTF 2.0): 12-byte header starting with "glTF".
    if bytes.len() >= 12 && bytes.starts_with(b"glTF") {
        return true;
    }
    // 3MF: OPC ZIP archive starting with PK\x03\x04 and containing [Content_Types].xml.
    if bytes.starts_with(b"PK\x03\x04") {
        let needle = b"[Content_Types].xml";
        return bytes.windows(needle.len()).any(|w| w == needle);
    }
    // glTF JSON: object with an "asset" member.
    let trimmed = trim_ascii_start(bytes);
    if trimmed.starts_with(b"{")
        && let Ok(serde_json::Value::Object(map)) =
            serde_json::from_slice::<serde_json::Value>(trimmed)
        && map.contains_key("asset")
    {
        return true;
    }
    // ASCII STL: starts with "solid " (or "solid\n" / "solid\r").
    if trimmed.starts_with(b"solid ")
        || trimmed.starts_with(b"solid\n")
        || trimmed.starts_with(b"solid\r")
    {
        return true;
    }
    // Binary STL: 80-byte header + u32 little-endian triangle count + 50 bytes per triangle.
    if bytes.len() >= 84 {
        let tris = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
        if tris > 0
            && let Some(expected) = tris.checked_mul(50).and_then(|n| 84usize.checked_add(n))
            && expected == bytes.len()
        {
            return true;
        }
    }
    false
}

fn is_scene_bytes(bytes: &[u8]) -> bool {
    let trimmed = trim_ascii_start(bytes);
    if !trimmed.starts_with(b"{") {
        return false;
    }
    match serde_json::from_slice::<serde_json::Value>(trimmed) {
        Ok(serde_json::Value::Object(map)) => map.get("v").and_then(serde_json::Value::as_u64) == Some(1),
        _ => false,
    }
}

fn trim_ascii_start(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    &bytes[start..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_requires_magic_at_zero() {
        assert_eq!(demote(Kind::Pdf, b"%PDF-1.7\n"), (Kind::Pdf, None));
        assert_eq!(demote(Kind::Pdf, b"\n%PDF-1.7").0, Kind::File);
        assert_eq!(demote(Kind::Pdf, b"<!DOCTYPE html><script>").0, Kind::File);
    }

    #[test]
    fn image_kinds_accept_any_image_magic_and_record_mime() {
        for bytes in [
            &b"\x89PNG\r\n\x1a\n"[..],
            b"\xff\xd8\xff\xe1",
            b"GIF89a",
            b"RIFF\0\0\0\0WEBPVP8 ",
        ] {
            assert_eq!(demote(Kind::Image, bytes), (Kind::Image, None));
            assert!(inline::raster_mime(bytes).is_some());
        }
        // The name said `.png`; the mime the store records follows the bytes.
        assert_eq!(inline::raster_mime(b"\xff\xd8\xff\xe1"), Some("image/jpeg"));
        // BMP, ICO, AVIF and SVG are page images (§8) but not `Kind::Image` viewer formats.
        assert_eq!(demote(Kind::Image, b"BM\0\0\0\0\0\0\0\0").0, Kind::File);
        assert_eq!(demote(Kind::Image, b"<svg/>").0, Kind::File);
    }

    #[test]
    fn svg_requires_root() {
        assert_eq!(
            demote(Kind::Svg, b"<?xml version=\"1.0\"?>\n<svg/>").1,
            None
        );
        assert_eq!(
            demote(Kind::Svg, b"<html><body><svg/></body></html>").0,
            Kind::File
        );
        assert_eq!(demote(Kind::Svg, b"\x89PNG").0, Kind::File);
    }

    #[test]
    fn html_is_never_sniffed() {
        for kind in [
            Kind::Html,
            Kind::Text,
            Kind::Markdown,
            Kind::Csv,
            Kind::File,
            Kind::Archive,
        ] {
            assert_eq!(demote(kind, b"%PDF-1.7"), (kind, None));
            assert_eq!(demote(kind, b"\0\x01\x02"), (kind, None));
        }
    }

    #[test]
    fn mismatch_demotes_to_file_with_reason() {
        assert_eq!(
            demote(Kind::Pdf, b"<!DOCTYPE html>"),
            (
                Kind::File,
                Some("bytes are not a PDF (no %PDF- header); shown as a downloadable file")
            )
        );
        assert_eq!(
            demote(Kind::Image, b"ghp_secret"),
            (
                Kind::File,
                Some("bytes are not a PNG, JPEG, GIF or WebP image; shown as a downloadable file")
            )
        );
        assert_eq!(
            demote(Kind::Svg, b"<html/>"),
            (
                Kind::File,
                Some("bytes are not an SVG (no <svg> root element); shown as a downloadable file")
            )
        );
    }

    #[test]
    fn model_and_scene_sniffing() {
        // GLB magic accepted; PNG disguised as .glb demotes to File.
        let mut glb = b"glTF".to_vec();
        glb.extend_from_slice(&[2, 0, 0, 0, 12, 0, 0, 0]);
        assert_eq!(demote(Kind::Model, &glb), (Kind::Model, None));
        assert_eq!(demote(Kind::Model, b"\x89PNG\r\n\x1a\nfake").0, Kind::File);

        // 3MF requires ZIP magic + [Content_Types].xml.
        let mut threemf = b"PK\x03\x04\0\0[Content_Types].xml".to_vec();
        assert_eq!(demote(Kind::Model, &threemf), (Kind::Model, None));
        threemf.truncate(8);
        assert_eq!(demote(Kind::Model, &threemf).0, Kind::File);

        // ASCII STL and binary STL accepted.
        assert_eq!(
            demote(Kind::Model, b"solid box\nendsolid box\n"),
            (Kind::Model, None)
        );
        let mut bin_stl = vec![0u8; 84 + 50];
        bin_stl[80..84].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(demote(Kind::Model, &bin_stl), (Kind::Model, None));
        bin_stl.push(0);
        assert_eq!(demote(Kind::Model, &bin_stl).0, Kind::File);

        // glTF JSON accepted.
        assert_eq!(
            demote(Kind::Model, br#"{"asset":{"version":"2.0"}}"#),
            (Kind::Model, None)
        );

        // Scene3d requires JSON object with v == 1.
        assert_eq!(
            demote(Kind::Scene, br#"{"v":1,"layers":[]}"#),
            (Kind::Scene, None)
        );
        assert_eq!(demote(Kind::Scene, br#"{"v":2}"#).0, Kind::File);
        assert_eq!(demote(Kind::Scene, b"not json").0, Kind::File);
    }
}
