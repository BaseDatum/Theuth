//! Content-based file-type identification using Google's Magika (pure-Rust
//! `tract` runtime, embedded model, zero network at runtime), with deterministic
//! fallback to `infer` (magic bytes) and `mime_guess` (file extension) when
//! Magika is unsure or compiled out (the `lite` build).

use std::io::Read as _;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Bytes read from the start of a file for fallback magic-byte sniffing.
const FALLBACK_SNIFF_BYTES: usize = 8192;

/// How a [`FileIdentity`] was determined.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// Identified by Google Magika (embedded ML model + built-in resolvers).
    Magika,
    /// Identified by magic-byte signature (`infer`) or content heuristic.
    Magic,
    /// Guessed from the filename extension (`mime_guess`).
    Extension,
}

impl Method {
    /// Snake-case name (`"magika"`, `"magic"`, or `"extension"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Magika => "magika",
            Self::Magic => "magic",
            Self::Extension => "extension",
        }
    }
}

impl std::fmt::Display for Method {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Content-based identification of a file or byte slice.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FileIdentity {
    /// Canonical short label (e.g. `"rust"`, `"pdf"`, `"zip"`, `"json"`, `"png"`, `"elf"`).
    pub label: String,
    /// MIME media type (e.g. `"text/x-rust"`, `"application/pdf"`, `"application/zip"`).
    pub mime: String,
    /// Broad family (e.g. `"code"`, `"document"`, `"archive"`, `"image"`, `"executable"`, `"text"`).
    pub group: String,
    /// Human-readable description (e.g. `"PDF document"`, `"Rust source"`).
    pub description: String,
    /// Whether the content type is textual rather than binary.
    pub is_text: bool,
    /// Confidence score in `0.0..=1.0`.
    pub score: f32,
    /// Which mechanism produced this identification.
    pub method: Method,
    /// Canonical filename extensions (lowercase, without leading dot) for this content type.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
}

impl FileIdentity {
    /// True when the identified type is a PDF document.
    #[must_use]
    pub fn is_pdf(&self) -> bool {
        self.label == "pdf" || self.mime == "application/pdf"
    }

    /// True when the identified type is an archive or single-file compressed stream.
    #[must_use]
    pub fn is_archive(&self) -> bool {
        self.group == "archive"
            || matches!(
                self.label.as_str(),
                "zip"
                    | "tar"
                    | "gzip"
                    | "bzip"
                    | "bzip2"
                    | "xz"
                    | "zst"
                    | "zstd"
                    | "sevenzip"
                    | "7z"
                    | "rar"
                    | "cab"
                    | "deb"
                    | "rpm"
                    | "cpio"
                    | "xar"
                    | "iso"
                    | "ar"
                    | "asar"
                    | "lz4"
                    | "lzma"
                    | "jar"
                    | "apk"
                    | "whl"
                    | "dmg"
                    | "crx"
                    | "xpi"
            )
    }

    /// True when the identified type is an image.
    #[must_use]
    pub fn is_image(&self) -> bool {
        self.group == "image" || self.mime.starts_with("image/")
    }

    /// True when the identified type is audio.
    #[must_use]
    pub fn is_audio(&self) -> bool {
        self.group == "audio" || self.mime.starts_with("audio/")
    }

    /// True when the identified type is video.
    #[must_use]
    pub fn is_video(&self) -> bool {
        self.group == "video" || self.mime.starts_with("video/")
    }

    /// True when the identified type is a concrete non-unknown type.
    #[must_use]
    pub fn is_known(&self) -> bool {
        !matches!(self.label.as_str(), "unknown" | "undefined" | "")
    }

    /// Primary canonical extension (lowercase, no dot), if any.
    #[must_use]
    pub fn primary_extension(&self) -> Option<&str> {
        self.extensions.first().map(String::as_str)
    }
}

/// Whether Google Magika is compiled into this binary (`feature = "magika"`).
#[must_use]
pub const fn is_magika_enabled() -> bool {
    cfg!(feature = "magika")
}

#[cfg(feature = "magika")]
mod engine {
    use std::path::Path;
    use std::sync::LazyLock;

    use magika::{
        Backend, DebugInfo, FileType, Options, OverwriteReason, RegularFileType, Runtime,
    };
    use parking_lot::Mutex;

    use crate::{FileIdentity, Method};

    static SESSION: LazyLock<Result<Mutex<magika::Session>, String>> = LazyLock::new(|| {
        let mut options = Options::default();
        options.debug_mode = true;
        let rt = Runtime::builder()
            .with_backend(Backend::Cpu)
            .with_max_batch(16)
            .with_options(options)
            .build()
            .map_err(|e| e.to_string())?;
        let sess = rt.session().map_err(|e| e.to_string())?;
        Ok(Mutex::new(sess))
    });

    fn with_session<T>(
        f: impl FnOnce(&mut magika::Session) -> Result<T, String>,
    ) -> Result<T, String> {
        let lock = SESSION.as_ref().map_err(Clone::clone)?;
        let mut sess = lock.lock();
        f(&mut sess)
    }

    pub(crate) fn from_regular(reg: &RegularFileType) -> (FileIdentity, bool) {
        let info = reg.info();
        let (score, unsure) = match reg.debug_info() {
            Some(DebugInfo::Model(m)) => {
                let best = m.best_guess();
                let s = m.output.get(best).copied().unwrap_or(0.0);
                let low = matches!(
                    m.overwrite_reason,
                    Some(
                        OverwriteReason::LowConfidence
                            | OverwriteReason::ResolversVeto
                            | OverwriteReason::RulesVeto
                    )
                );
                (s, info.label == "unknown" || low)
            }
            // Short inputs (< 16 bytes) skip the ML model; let `infer` magic bytes
            // refine generic `txt`/`unknown` heuristic guesses (e.g. 10-byte PNG stub).
            Some(DebugInfo::Heuristic) => (1.0, info.label == "unknown" || info.label == "txt"),
            Some(DebugInfo::Resolvers | DebugInfo::CustomRules(_)) | None => {
                (1.0, info.label == "unknown")
            }
        };
        let id = FileIdentity {
            label: info.label.to_owned(),
            mime: info.mime_type.to_owned(),
            group: info.group.to_owned(),
            description: info.description.to_owned(),
            is_text: info.is_text,
            score,
            method: Method::Magika,
            extensions: info.extensions.iter().map(|s| (*s).to_owned()).collect(),
        };
        (id, unsure)
    }

    pub(crate) fn identify_path(path: &Path) -> Result<(FileIdentity, bool), String> {
        with_session(|sess| {
            let ft = sess.identify_file(path).map_err(|e| e.to_string())?;
            match ft {
                FileType::Regular(reg) => Ok(from_regular(&reg)),
                FileType::Directory => {
                    let info = ft.info();
                    Ok((
                        FileIdentity {
                            label: info.label.to_owned(),
                            mime: info.mime_type.to_owned(),
                            group: info.group.to_owned(),
                            description: info.description.to_owned(),
                            is_text: false,
                            score: 1.0,
                            method: Method::Magika,
                            extensions: Vec::new(),
                        },
                        false,
                    ))
                }
                FileType::Symlink => {
                    let info = ft.info();
                    Ok((
                        FileIdentity {
                            label: info.label.to_owned(),
                            mime: info.mime_type.to_owned(),
                            group: info.group.to_owned(),
                            description: info.description.to_owned(),
                            is_text: false,
                            score: 1.0,
                            method: Method::Magika,
                            extensions: Vec::new(),
                        },
                        false,
                    ))
                }
                _ => {
                    let info = ft.info();
                    Ok((
                        FileIdentity {
                            label: info.label.to_owned(),
                            mime: info.mime_type.to_owned(),
                            group: info.group.to_owned(),
                            description: info.description.to_owned(),
                            is_text: info.is_text,
                            score: 0.0,
                            method: Method::Magika,
                            extensions: Vec::new(),
                        },
                        true,
                    ))
                }
            }
        })
    }

    pub(crate) fn identify_bytes(bytes: &[u8]) -> Result<(FileIdentity, bool), String> {
        with_session(|sess| {
            let reg = sess.identify_content(bytes).map_err(|e| e.to_string())?;
            Ok(from_regular(&reg))
        })
    }
}

/// Identify a file on disk by its content (lazy-loaded Magika when enabled,
/// with fallback to `infer` and `mime_guess` when unsure or compiled without
/// `magika`).
pub fn identify_path(path: &Path) -> std::io::Result<FileIdentity> {
    let meta = std::fs::metadata(path)?;
    if meta.is_dir() {
        return Ok(FileIdentity {
            label: "directory".to_owned(),
            mime: "inode/directory".to_owned(),
            group: "inode".to_owned(),
            description: "A directory".to_owned(),
            is_text: false,
            score: 1.0,
            method: if is_magika_enabled() {
                Method::Magika
            } else {
                Method::Magic
            },
            extensions: Vec::new(),
        });
    }
    if meta.len() == 0 {
        return Ok(FileIdentity {
            label: "empty".to_owned(),
            mime: "inode/x-empty".to_owned(),
            group: "inode".to_owned(),
            description: "Empty file".to_owned(),
            is_text: true,
            score: 1.0,
            method: if is_magika_enabled() {
                Method::Magika
            } else {
                Method::Magic
            },
            extensions: Vec::new(),
        });
    }

    #[cfg(feature = "magika")]
    {
        if let Ok((id, unsure)) = engine::identify_path(path) {
            if !unsure && id.label != "txt" {
                return Ok(id);
            }
            let head = read_head(path)?;
            if !unsure && id.label == "txt" {
                // Only let concrete magic bytes (`infer`) override a generic `txt`
                // guess (e.g. a truncated 10-byte PNG header); never let an extension lie.
                if let Some(magic) = infer_magic(&head) {
                    return Ok(magic);
                }
                return Ok(id);
            }
            return Ok(fallback_identify(&head, Some(path), Some(id)));
        }
    }

    let head = read_head(path)?;
    Ok(fallback_identify(&head, Some(path), None))
}

/// Identify raw bytes in memory (with an optional path hint used only for
/// extension fallback when content detection is unsure).
#[must_use]
pub fn identify_bytes(bytes: &[u8], path_hint: Option<&Path>) -> FileIdentity {
    if bytes.is_empty() {
        return FileIdentity {
            label: "empty".to_owned(),
            mime: "inode/x-empty".to_owned(),
            group: "inode".to_owned(),
            description: "Empty file".to_owned(),
            is_text: true,
            score: 1.0,
            method: if is_magika_enabled() {
                Method::Magika
            } else {
                Method::Magic
            },
            extensions: Vec::new(),
        };
    }

    #[cfg(feature = "magika")]
    {
        if let Ok((id, unsure)) = engine::identify_bytes(bytes) {
            if !unsure && id.label != "txt" {
                return id;
            }
            if !unsure && id.label == "txt" {
                if let Some(magic) = infer_magic(bytes) {
                    return magic;
                }
                return id;
            }
            return fallback_identify(bytes, path_hint, Some(id));
        }
    }

    fallback_identify(bytes, path_hint, None)
}

/// Convenience wrapper around [`identify_bytes`] accepting a filename string hint.
#[must_use]
pub fn identify_bytes_with_name(bytes: &[u8], name_hint: Option<&str>) -> FileIdentity {
    identify_bytes(bytes, name_hint.map(Path::new))
}

/// Baseline identification using ONLY `infer` (magic bytes) and `mime_guess`
/// (filename extension), without Magika. Useful for comparing Magika against
/// traditional extension/magic heuristics.
#[must_use]
pub fn fallback_only(bytes: &[u8], path_hint: Option<&Path>) -> FileIdentity {
    if bytes.is_empty() {
        return FileIdentity {
            label: "empty".to_owned(),
            mime: "inode/x-empty".to_owned(),
            group: "inode".to_owned(),
            description: "Empty file".to_owned(),
            is_text: true,
            score: 1.0,
            method: Method::Magic,
            extensions: Vec::new(),
        };
    }
    fallback_identify(bytes, path_hint, None)
}

/// Resolve the effective MIME type for an inbound or outbound attachment given
/// its declared MIME (which may be empty, generic, or a lying `text/plain` for
/// a renamed binary), its raw bytes, and an optional filename hint.
///
/// Rules:
/// - If `declared` is empty or generic (`application/octet-stream`,
///   `binary/octet-stream`, `application/binary`), prefer content-based MIME.
/// - If `declared` is `text/plain` (common when a PDF, ZIP, or image is renamed
///   to `.txt`) and content-based identification detects a concrete binary
///   format (`!id.is_text && id.is_known()`), content wins.
/// - Otherwise preserve `declared`.
#[must_use]
pub fn effective_mime(declared: &str, bytes: &[u8], name_hint: Option<&str>) -> String {
    let base = declared
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let generic = matches!(
        base.as_str(),
        "" | "application/octet-stream" | "binary/octet-stream" | "application/binary"
    );
    let id = identify_bytes_with_name(bytes, name_hint);
    if generic {
        if id.is_known() && id.mime != "inode/x-empty" && id.mime != "application/octet-stream" {
            // Do not promote bare short/ambiguous bytes with no filename hint to `text/plain`.
            if id.label == "txt" {
                if let Some(hint) = name_hint.filter(|h| !h.is_empty())
                    && let Some(m) = mime_guess::from_path(hint).first_raw()
                {
                    return m.to_owned();
                }
            } else {
                return id.mime;
            }
        }
        if let Some(hint) = name_hint.filter(|h| !h.is_empty())
            && let Some(m) = mime_guess::from_path(hint).first_raw()
        {
            return m.to_owned();
        }
        return if base.is_empty() {
            "application/octet-stream".to_owned()
        } else {
            base
        };
    }
    if base == "text/plain"
        && !id.is_text
        && id.is_known()
        && id.mime != "application/octet-stream"
        && id.mime != "inode/x-empty"
    {
        return id.mime;
    }
    base
}

fn read_head(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::with_capacity(FALLBACK_SNIFF_BYTES);
    file.take(FALLBACK_SNIFF_BYTES as u64)
        .read_to_end(&mut buf)?;
    Ok(buf)
}

fn infer_magic(bytes: &[u8]) -> Option<FileIdentity> {
    let kind = infer::get(bytes)?;
    let mime = kind.mime_type().to_owned();
    let ext = kind.extension().to_owned();
    let (group, is_text) = classify_mime(&mime);
    let label = label_from_ext_or_mime(&ext, &mime);
    Some(FileIdentity {
        description: format!("{label} ({mime})"),
        label,
        mime,
        group: group.to_owned(),
        is_text,
        score: 0.9,
        method: Method::Magic,
        extensions: if ext.is_empty() {
            Vec::new()
        } else {
            vec![ext]
        },
    })
}

fn fallback_identify(
    bytes: &[u8],
    path_hint: Option<&Path>,
    magika_fallback: Option<FileIdentity>,
) -> FileIdentity {
    // 1. Magic bytes via `infer` (content-based, unaffected by wrong extensions).
    if let Some(magic) = infer_magic(bytes) {
        return magic;
    }

    let binary = looks_binary(bytes);

    // 2. Extension guess via `mime_guess`, guarded so a binary payload under a
    //    text extension (e.g. random binary named `.txt`) is never labelled text.
    if let Some(path) = path_hint
        && let Some(raw_mime) = mime_guess::from_path(path).first_raw()
        && raw_mime != "application/octet-stream"
    {
        let (group, is_text) = classify_mime(raw_mime);
        if !(binary && is_text) {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let label = label_from_ext_or_mime(&ext, raw_mime);
            return FileIdentity {
                description: format!("{label} ({raw_mime})"),
                label,
                mime: raw_mime.to_owned(),
                group: group.to_owned(),
                is_text,
                score: 0.5,
                method: Method::Extension,
                extensions: if ext.is_empty() {
                    Vec::new()
                } else {
                    vec![ext]
                },
            };
        }
    }

    // 3. Preserve Magika's own fallback (`txt` or `unknown`) if present.
    if let Some(id) = magika_fallback {
        return id;
    }

    // 4. Final text-vs-binary heuristic (lite build fallback).
    if !binary && std::str::from_utf8(&bytes[..bytes.len().min(FALLBACK_SNIFF_BYTES)]).is_ok() {
        FileIdentity {
            label: "txt".to_owned(),
            mime: "text/plain".to_owned(),
            group: "text".to_owned(),
            description: "Generic text document".to_owned(),
            is_text: true,
            score: 0.3,
            method: Method::Magic,
            extensions: vec!["txt".to_owned()],
        }
    } else {
        FileIdentity {
            label: "unknown".to_owned(),
            mime: "application/octet-stream".to_owned(),
            group: "unknown".to_owned(),
            description: "Unknown binary data".to_owned(),
            is_text: false,
            score: 0.0,
            method: Method::Magic,
            extensions: Vec::new(),
        }
    }
}

fn looks_binary(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(FALLBACK_SNIFF_BYTES)];
    if head.starts_with(b"\xEF\xBB\xBF")
        || head.starts_with(b"\xFF\xFE")
        || head.starts_with(b"\xFE\xFF")
    {
        return false;
    }
    if head.contains(&0) {
        return true;
    }
    let ctrl = head
        .iter()
        .filter(|&&c| c < 0x20 && !matches!(c, b'\t' | b'\n' | b'\r' | 0x0c | 0x08 | 0x1b))
        .count();
    ctrl * 10 > head.len()
}

fn classify_mime(mime: &str) -> (&'static str, bool) {
    if mime.starts_with("image/") {
        return ("image", mime == "image/svg+xml");
    }
    if mime.starts_with("audio/") {
        return ("audio", false);
    }
    if mime.starts_with("video/") {
        return ("video", false);
    }
    if mime.starts_with("font/") {
        return ("font", false);
    }
    if mime.starts_with("text/") {
        let group = match mime {
            "text/x-rust" | "text/x-python" | "text/x-c" | "text/x-c++" | "text/x-go"
            | "text/javascript" | "text/typescript" | "text/x-shellscript" | "text/html"
            | "text/css" | "text/xml" => "code",
            _ => "text",
        };
        return (group, true);
    }
    match mime {
        "application/pdf"
        | "application/rtf"
        | "application/epub+zip"
        | "application/msword"
        | "application/vnd.ms-excel"
        | "application/vnd.ms-powerpoint"
        | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        | "application/vnd.openxmlformats-officedocument.presentationml.presentation"
        | "application/vnd.oasis.opendocument.text"
        | "application/vnd.oasis.opendocument.spreadsheet"
        | "application/vnd.oasis.opendocument.presentation" => ("document", false),
        "application/zip"
        | "application/x-tar"
        | "application/gzip"
        | "application/x-bzip2"
        | "application/x-xz"
        | "application/zstd"
        | "application/x-7z-compressed"
        | "application/vnd.rar"
        | "application/x-rar-compressed"
        | "application/java-archive"
        | "application/vnd.debian.binary-package"
        | "application/x-rpm" => ("archive", false),
        "application/x-executable"
        | "application/x-elf"
        | "application/x-mach-binary"
        | "application/vnd.microsoft.portable-executable"
        | "application/x-msdownload"
        | "application/wasm" => ("executable", false),
        "application/json"
        | "application/xml"
        | "application/yaml"
        | "application/x-yaml"
        | "application/toml"
        | "application/javascript"
        | "application/x-sh"
        | "application/xhtml+xml" => ("code", true),
        _ => ("application", false),
    }
}

fn label_from_ext_or_mime(ext: &str, mime: &str) -> String {
    match mime {
        "application/pdf" => return "pdf".to_owned(),
        "application/zip" => return "zip".to_owned(),
        "application/gzip" => return "gzip".to_owned(),
        "application/x-tar" => return "tar".to_owned(),
        "application/x-bzip2" => return "bzip".to_owned(),
        "application/x-xz" => return "xz".to_owned(),
        "application/zstd" => return "zst".to_owned(),
        "application/x-7z-compressed" => return "sevenzip".to_owned(),
        "application/vnd.rar" | "application/x-rar-compressed" => return "rar".to_owned(),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
            return "docx".to_owned();
        }
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => {
            return "xlsx".to_owned();
        }
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
            return "pptx".to_owned();
        }
        "image/png" => return "png".to_owned(),
        "image/jpeg" => return "jpeg".to_owned(),
        "image/gif" => return "gif".to_owned(),
        "image/webp" => return "webp".to_owned(),
        "image/svg+xml" => return "svg".to_owned(),
        "application/json" => return "json".to_owned(),
        "application/x-executable" | "application/x-elf" => return "elf".to_owned(),
        "application/x-mach-binary" => return "macho".to_owned(),
        "application/vnd.microsoft.portable-executable" | "application/x-msdownload" => {
            return "pebin".to_owned();
        }
        "application/wasm" => return "wasm".to_owned(),
        "application/vnd.sqlite3" | "application/x-sqlite3" => return "sqlite".to_owned(),
        _ => {}
    }
    if !ext.is_empty() {
        return ext.to_owned();
    }
    mime.rsplit('/')
        .next()
        .unwrap_or("unknown")
        .trim_start_matches("x-")
        .to_owned()
}
