//! Pure-Rust magic-byte media sniffing, content-addressed media materialization,
//! and streaming SHA-256 hashing shared between MCP result materialization and
//! `download_file`.

use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

/// Broad media category for sniffing and `expected_kind` checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    /// Raster or vector image payload.
    Image,
    /// Audio payload.
    Audio,
    /// Video container payload.
    Video,
    /// Non-media binary or document payload.
    Other,
}

impl MediaKind {
    /// Lowercase label matching the media kit contract (`"image"`, `"audio"`, `"video"`, `"file"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Other => "file",
        }
    }
}

/// Sniffed binary format from magic bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sniffed {
    /// Canonical MIME type inferred from magic bytes.
    pub mime: &'static str,
    /// Canonical lowercase file extension without leading dot.
    pub ext: &'static str,
    /// Broad media category.
    pub kind: MediaKind,
}

/// Incremental SHA-256 hasher returning lowercase hex (usable from downstream
/// crates such as `web` without adding direct `sha2`/`hex` dependencies).
#[derive(Default)]
pub struct StreamingSha256(Sha256);

impl StreamingSha256 {
    /// Create a fresh incremental SHA-256 hasher.
    pub fn new() -> Self {
        Self(Sha256::new())
    }

    /// Feed a chunk of bytes into the running digest.
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    /// Finalize the digest and return lowercase hexadecimal.
    pub fn finalize_hex(self) -> String {
        hex::encode(self.0.finalize())
    }
}

/// Inspect the leading bytes (typically up to 64 KiB) and identify known image,
/// video, audio, or document formats purely from magic bytes.
#[must_use]
pub fn sniff_bytes(head: &[u8]) -> Option<Sniffed> {
    if head.len() >= 8 && head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(Sniffed {
            mime: "image/png",
            ext: "png",
            kind: MediaKind::Image,
        });
    }
    if head.len() >= 3 && head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(Sniffed {
            mime: "image/jpeg",
            ext: "jpg",
            kind: MediaKind::Image,
        });
    }
    if head.len() >= 6 && (head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a")) {
        return Some(Sniffed {
            mime: "image/gif",
            ext: "gif",
            kind: MediaKind::Image,
        });
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" {
        return match &head[8..12] {
            b"WEBP" => Some(Sniffed {
                mime: "image/webp",
                ext: "webp",
                kind: MediaKind::Image,
            }),
            b"WAVE" => Some(Sniffed {
                mime: "audio/wav",
                ext: "wav",
                kind: MediaKind::Audio,
            }),
            b"AVI " => Some(Sniffed {
                mime: "video/x-msvideo",
                ext: "avi",
                kind: MediaKind::Video,
            }),
            _ => None,
        };
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return match &head[8..12] {
            b"heic" | b"heix" | b"hevc" | b"heim" | b"heis" | b"mif1" | b"msf1" => Some(Sniffed {
                mime: "image/heic",
                ext: "heic",
                kind: MediaKind::Image,
            }),
            b"avif" | b"avis" => Some(Sniffed {
                mime: "image/avif",
                ext: "avif",
                kind: MediaKind::Image,
            }),
            b"M4A " | b"M4B " | b"M4P " => Some(Sniffed {
                mime: "audio/mp4",
                ext: "m4a",
                kind: MediaKind::Audio,
            }),
            b"qt  " => Some(Sniffed {
                mime: "video/quicktime",
                ext: "mov",
                kind: MediaKind::Video,
            }),
            b"M4V " => Some(Sniffed {
                mime: "video/x-m4v",
                ext: "m4v",
                kind: MediaKind::Video,
            }),
            _ => Some(Sniffed {
                mime: "video/mp4",
                ext: "mp4",
                kind: MediaKind::Video,
            }),
        };
    }
    if head.len() >= 4 && head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        let probe = &head[..head.len().min(64)];
        if probe.windows(4).any(|w| w == b"webm") {
            return Some(Sniffed {
                mime: "video/webm",
                ext: "webm",
                kind: MediaKind::Video,
            });
        }
        return Some(Sniffed {
            mime: "video/x-matroska",
            ext: "mkv",
            kind: MediaKind::Video,
        });
    }
    if head.len() >= 4 && head.starts_with(b"fLaC") {
        return Some(Sniffed {
            mime: "audio/flac",
            ext: "flac",
            kind: MediaKind::Audio,
        });
    }
    if head.len() >= 4 && head.starts_with(b"OggS") {
        return Some(Sniffed {
            mime: "audio/ogg",
            ext: "ogg",
            kind: MediaKind::Audio,
        });
    }
    if head.len() >= 3 && head.starts_with(b"ID3") {
        return Some(Sniffed {
            mime: "audio/mpeg",
            ext: "mp3",
            kind: MediaKind::Audio,
        });
    }
    if head.len() >= 2 && head[0] == 0xFF {
        // ADTS AAC frame sync (0xFFF1 / 0xFFF9): layer bits == 00.
        if (head[1] & 0xF6) == 0xF0 {
            return Some(Sniffed {
                mime: "audio/aac",
                ext: "aac",
                kind: MediaKind::Audio,
            });
        }
        // MPEG Audio Layer III frame sync (0xFFFB / 0xFFF3 / 0xFFF2 / 0xFFFA / 0xFFE3).
        if matches!(head[1], 0xFB | 0xFA | 0xF3 | 0xF2 | 0xE3 | 0xE2) {
            return Some(Sniffed {
                mime: "audio/mpeg",
                ext: "mp3",
                kind: MediaKind::Audio,
            });
        }
    }
    if head.len() >= 12
        && &head[0..4] == b"FORM"
        && (&head[8..12] == b"AIFF" || &head[8..12] == b"AIFC")
    {
        return Some(Sniffed {
            mime: "audio/aiff",
            ext: "aiff",
            kind: MediaKind::Audio,
        });
    }
    if head.len() >= 14 && head.starts_with(b"BM") && head[6..10] == [0; 4] {
        return Some(Sniffed {
            mime: "image/bmp",
            ext: "bmp",
            kind: MediaKind::Image,
        });
    }
    if head.len() >= 4 && (head.starts_with(b"II*\0") || head.starts_with(b"MM\0*")) {
        return Some(Sniffed {
            mime: "image/tiff",
            ext: "tiff",
            kind: MediaKind::Image,
        });
    }
    if head.len() >= 5 && head.starts_with(b"%PDF-") {
        return Some(Sniffed {
            mime: "application/pdf",
            ext: "pdf",
            kind: MediaKind::Other,
        });
    }
    if head.len() >= 4 && head.starts_with(b"PK\x03\x04") {
        return Some(Sniffed {
            mime: "application/zip",
            ext: "zip",
            kind: MediaKind::Other,
        });
    }
    if head.len() >= 2 && head.starts_with(&[0x1F, 0x8B]) {
        return Some(Sniffed {
            mime: "application/gzip",
            ext: "gz",
            kind: MediaKind::Other,
        });
    }
    None
}

/// Strip an optional UTF-8 BOM and leading ASCII whitespace.
fn trim_leading_ws(head: &[u8]) -> &[u8] {
    let b = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
    let start = b
        .iter()
        .position(|c| !matches!(c, b' ' | b'\t' | b'\r' | b'\n'))
        .unwrap_or(b.len());
    &b[start..]
}

/// `true` when the leading bytes look like an HTML or XML error page (e.g. CDN 403/404 page
/// returned with HTTP 200 or expired presigned URL).
#[must_use]
pub fn looks_like_html(head: &[u8]) -> bool {
    let trimmed = trim_leading_ws(head);
    let prefix_len = trimmed.len().min(512);
    let Ok(text) = std::str::from_utf8(&trimmed[..prefix_len]) else {
        return false;
    };
    let lower = text.to_ascii_lowercase();
    lower.starts_with("<!doctype html")
        || lower.starts_with("<html")
        || lower.starts_with("<head")
        || lower.starts_with("<body")
        || lower.starts_with("<?xml")
        || lower.starts_with("<!--")
        || lower.contains("<html")
        || lower.contains("<!doctype html")
}

/// `true` when the leading bytes look like a JSON document (e.g. an API error object
/// `{ "error": ... }` returned where binary media was expected).
#[must_use]
pub fn looks_like_json(head: &[u8]) -> bool {
    let trimmed = trim_leading_ws(head);
    let Some(&first) = trimmed.first() else {
        return false;
    };
    if first != b'{' && first != b'[' {
        return false;
    }
    // Complete JSON buffer parses directly.
    if serde_json::from_slice::<serde_json::Value>(trimmed).is_ok() {
        return true;
    }
    // Truncated (>64 KiB) JSON prefix: must be valid UTF-8 with JSON structure right after `{`/`[`.
    let check_len = trimmed.len().min(512);
    let Ok(text) = std::str::from_utf8(&trimmed[..check_len]) else {
        return false;
    };
    if text
        .bytes()
        .any(|b| b < 0x20 && !matches!(b, b'\t' | b'\r' | b'\n'))
    {
        return false;
    }
    let rest = text[1..].trim_start();
    match first {
        b'{' => rest.starts_with('"') || rest.starts_with('}'),
        b'[' => {
            rest.starts_with('{')
                || rest.starts_with('[')
                || rest.starts_with('"')
                || rest.starts_with(']')
                || rest.starts_with("true")
                || rest.starts_with("false")
                || rest.starts_with("null")
                || rest.starts_with(|c: char| c.is_ascii_digit() || c == '-')
        }
        _ => false,
    }
}

/// Canonical file extension for a MIME type (primary type without parameters).
#[must_use]
pub fn ext_for_mime(mime: &str) -> Option<&'static str> {
    let primary = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    match primary.as_str() {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/svg+xml" => Some("svg"),
        "image/bmp" => Some("bmp"),
        "image/tiff" => Some("tiff"),
        "image/avif" => Some("avif"),
        "image/heic" | "image/heif" => Some("heic"),
        "audio/mpeg" | "audio/mp3" => Some("mp3"),
        "audio/wav" | "audio/x-wav" | "audio/wave" => Some("wav"),
        "audio/ogg" | "audio/opus" => Some("ogg"),
        "audio/flac" | "audio/x-flac" => Some("flac"),
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => Some("m4a"),
        "audio/aac" | "audio/x-aac" => Some("aac"),
        "audio/webm" => Some("webm"),
        "audio/aiff" | "audio/x-aiff" => Some("aiff"),
        "video/mp4" => Some("mp4"),
        "video/webm" => Some("webm"),
        "video/quicktime" => Some("mov"),
        "video/x-m4v" => Some("m4v"),
        "video/x-matroska" => Some("mkv"),
        "video/x-msvideo" => Some("avi"),
        "application/pdf" => Some("pdf"),
        "application/zip" => Some("zip"),
        "application/gzip" => Some("gz"),
        "application/octet-stream" => Some("bin"),
        "application/json" | "text/json" => Some("json"),
        "text/plain" => Some("txt"),
        "text/html" => Some("html"),
        "text/vtt" => Some("vtt"),
        _ => mime_guess::get_mime_extensions_str(&primary).and_then(|exts| exts.first().copied()),
    }
}

/// Media kind inferred from a declared MIME type when magic bytes are absent.
#[must_use]
pub fn kind_from_mime(mime: &str) -> MediaKind {
    let primary = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    if primary.starts_with("image/") {
        MediaKind::Image
    } else if primary.starts_with("audio/") {
        MediaKind::Audio
    } else if primary.starts_with("video/") {
        MediaKind::Video
    } else {
        MediaKind::Other
    }
}

/// Save arbitrary binary bytes to `<dir>/<sha256[..16]>.<ext>` with an extension
/// sniffed from the bytes (falling back to `declared_mime`, then `"bin"`).
/// Returns `(path, resolved_mime, kind)`.
pub fn save_media_blob(
    bytes: &[u8],
    declared_mime: Option<&str>,
    dir: &Path,
) -> anyhow::Result<(PathBuf, String, MediaKind)> {
    let sniffed = sniff_bytes(bytes);
    let (mime, ext, kind) = if let Some(s) = sniffed {
        (s.mime.to_owned(), s.ext, s.kind)
    } else if let Some(decl) = declared_mime.map(str::trim).filter(|m| !m.is_empty()) {
        let primary = decl
            .split(';')
            .next()
            .unwrap_or(decl)
            .trim()
            .to_ascii_lowercase();
        let ext = ext_for_mime(&primary).unwrap_or("bin");
        let kind = kind_from_mime(&primary);
        (primary, ext, kind)
    } else {
        (
            "application/octet-stream".to_owned(),
            "bin",
            MediaKind::Other,
        )
    };
    let hex = platform::sha256::hex(bytes);
    let path = dir.join(format!("{}.{ext}", &hex[..16]));
    if std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
        && std::fs::read(&path).is_ok_and(|held| held == bytes)
    {
        return Ok((path, mime, kind));
    }
    std::fs::create_dir_all(dir)?;
    platform::files::write_atomic(&path, bytes)?;
    Ok((path, mime, kind))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniff_identifies_video_audio_image_and_docs() {
        assert_eq!(sniff_bytes(b"\x89PNG\r\n\x1a\nrest").unwrap().ext, "png");
        assert_eq!(sniff_bytes(&[0xFF, 0xD8, 0xFF, 0xE0]).unwrap().ext, "jpg");
        assert_eq!(sniff_bytes(b"GIF89a......").unwrap().ext, "gif");
        assert_eq!(
            sniff_bytes(b"RIFF\x00\x00\x00\x00WEBP").unwrap().ext,
            "webp"
        );
        assert_eq!(
            sniff_bytes(b"RIFF\x00\x00\x00\x00WAVEfmt ").unwrap(),
            Sniffed {
                mime: "audio/wav",
                ext: "wav",
                kind: MediaKind::Audio,
            }
        );
        assert_eq!(
            sniff_bytes(b"ID3\x03\x00\x00\x00").unwrap(),
            Sniffed {
                mime: "audio/mpeg",
                ext: "mp3",
                kind: MediaKind::Audio,
            }
        );
        assert_eq!(sniff_bytes(b"fLaC\x00\x00\x00\x22").unwrap().ext, "flac");
        assert_eq!(sniff_bytes(b"OggS\x00\x02").unwrap().ext, "ogg");
        assert_eq!(
            sniff_bytes(b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00").unwrap(),
            Sniffed {
                mime: "video/mp4",
                ext: "mp4",
                kind: MediaKind::Video,
            }
        );
        assert_eq!(
            sniff_bytes(b"\x00\x00\x00\x18ftypqt  \x00\x00\x00\x00")
                .unwrap()
                .ext,
            "mov"
        );
        assert_eq!(
            sniff_bytes(b"\x00\x00\x00\x18ftypM4A \x00\x00\x00\x00").unwrap(),
            Sniffed {
                mime: "audio/mp4",
                ext: "m4a",
                kind: MediaKind::Audio,
            }
        );
        assert_eq!(
            sniff_bytes(b"\x1A\x45\xDF\xA3\x9F\x42\x86\x81\x01\x42\x82\x84webm").unwrap(),
            Sniffed {
                mime: "video/webm",
                ext: "webm",
                kind: MediaKind::Video,
            }
        );
        assert_eq!(sniff_bytes(b"%PDF-1.7\n").unwrap().ext, "pdf");
        assert_eq!(sniff_bytes(b"PK\x03\x04rest").unwrap().ext, "zip");
    }

    #[test]
    fn html_and_json_detection_catches_error_bodies() {
        assert!(looks_like_html(
            b"<!DOCTYPE html><html><body>403</body></html>"
        ));
        assert!(looks_like_html(
            b"  \n<html><head><title>Expired</title></head>"
        ));
        assert!(!looks_like_html(b"\x89PNG\r\n\x1a\n"));

        assert!(looks_like_json(br#"{"error":"expired"}"#));
        assert!(looks_like_json(b"  [{\"code\": 404}]"));
        assert!(!looks_like_json(b"RIFF\x00\x00\x00\x00WAVE"));
    }
}
