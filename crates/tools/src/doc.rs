//! Documents (PDF, Word, PowerPoint, Excel, ODF, RTF, EPUB) and email
//! (`.eml`, `.mbox`, `.msg`) as GitHub-Flavored Markdown (design doc 20 §2.1,
//! `docs/design/doc-convert-contract.md`). Conversion is synchronous and
//! occasionally slow, so it runs on the blocking pool under a deadline.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fmt::Write as _;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

pub use anydoc::Format;

/// Largest input handed to the converter; equals the 32 MiB attachment cap.
pub const MAX_BYTES: usize = 32 * 1024 * 1024;

/// Chat-inline Markdown budget for attachment rendering.
pub const MAX_INLINE_MARKDOWN: usize = 64 * 1024;

/// Wall-clock cap on one conversion.
const DEADLINE: Duration = Duration::from_secs(30);

/// OLE2 Compound File Binary magic bytes.
const OLE_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// All file extensions [`detect`] accepts by name (lowercase, no leading dot).
const EXTENSIONS: &[&str] = &[
    "docx", "docm", "doc", "xlsx", "xlsm", "xlsb", "xls", "pptx", "pptm", "ppsx", "ppsm", "ppt",
    "pps", "pot", "odt", "ods", "odp", "rtf", "epub", "pdf", "eml", "mbox", "msg",
];

/// Email container kinds supported by [`convert_any`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmailKind {
    /// RFC 5322 / MIME single message (`.eml`).
    Eml,
    /// Unix mailbox archive of concatenated messages (`.mbox`).
    Mbox,
    /// Microsoft Outlook OLE2 / MAPI message (`.msg`).
    Msg,
}

/// Convertible input kind: either an `anydoc` document or an email container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Office, ODF, RTF, EPUB or PDF document handled by `anydoc`.
    Doc(Format),
    /// Email message or mailbox.
    Email(EmailKind),
}

/// An embedded image extracted during document or email conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// Filename or generated name (e.g. `image1.png`).
    pub name: String,
    /// MIME media type (e.g. `image/png`).
    pub mime: String,
    /// Raw image bytes.
    pub bytes: Vec<u8>,
}

/// Result of converting a document or email to Markdown plus extracted images.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    /// Rendered GitHub-Flavored Markdown containing `![<alt or name>](theuth-image:<index>)`
    /// placeholders for every entry in [`Self::images`].
    pub markdown: String,
    /// Extracted images referenced by `theuth-image:<index>` placeholders.
    pub images: Vec<Image>,
}

/// Typed user-facing failure from [`convert_any`] or [`to_markdown_with_images`].
#[derive(Debug, thiserror::Error)]
pub enum DocError {
    /// Input exceeded [`MAX_BYTES`].
    #[error("{:.1} MB exceeds the {} MB conversion cap", *bytes as f64 / (1024.0 * 1024.0), *max >> 20)]
    TooLarge {
        /// Actual input length in bytes.
        bytes: usize,
        /// Maximum permitted length in bytes.
        max: usize,
    },
    /// Document is encrypted / password-protected.
    #[error("document is password-protected (encrypted); theuth cannot read it")]
    Encrypted,
    /// PDF contains scanned / image-only pages that require OCR.
    #[error("{}", format_needs_ocr(pages))]
    NeedsOcr {
        /// 1-based page numbers that require OCR.
        pages: Vec<u32>,
    },
    /// Conversion exceeded the wall-clock deadline.
    #[error("conversion timed out after {}s", DEADLINE.as_secs())]
    TimedOut,
    /// Format or feature is not supported.
    #[error("unsupported document format: {0}")]
    Unsupported(String),
    /// Conversion failed for another reason.
    #[error("{0}")]
    Failed(String),
}

fn format_needs_ocr(pages: &[u32]) -> String {
    let list = pages
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if pages.len() == 1 {
        format!(
            "page {list} is scanned (need OCR); ask for the file as an attachment — a vision model reads the pages itself"
        )
    } else {
        format!(
            "pages {list} are scanned (need OCR); ask for the file as an attachment — a vision model reads the pages itself"
        )
    }
}

/// Every extension [`detect`] accepts by name (lowercase, no leading dot).
#[must_use]
pub fn extensions() -> &'static [&'static str] {
    EXTENSIONS
}

/// The document format `bytes` carry, if `anydoc` recognizes one from the
/// content (PDF header, RTF group, OLE stream names, ZIP package mimetype).
/// `None` for text, CSV and unknown binaries.
#[must_use]
pub fn format(bytes: &[u8]) -> Option<Format> {
    Format::from_bytes(bytes)
}

/// True when `bytes` is an OLE2 container holding OOXML encryption streams
/// (`EncryptionInfo` or `EncryptedPackage`).
#[must_use]
pub(crate) fn is_encrypted_ole_ooxml(bytes: &[u8]) -> bool {
    if !bytes.starts_with(&OLE_MAGIC) {
        return false;
    }
    let Ok(ole) = cfb::CompoundFile::open(Cursor::new(bytes)) else {
        return false;
    };
    ole.read_root_storage().any(|entry| {
        let name = entry.name();
        name.eq_ignore_ascii_case("EncryptionInfo")
            || name.eq_ignore_ascii_case("EncryptedPackage")
    })
}

/// Content sniff first, then the path's extension as a fallback. Returns `Some`
/// for every convertible input, including encrypted OOXML/ODF (so callers get a
/// clear [`DocError::Encrypted`] instead of raw bytes).
#[must_use]
pub fn detect(bytes: &[u8], path: Option<&Path>) -> Option<Kind> {
    // 1. Binary signatures recognized directly by `anydoc` (PDF, RTF, Office, ODF, EPUB).
    if let Some(fmt) = Format::from_bytes(bytes) {
        return Some(Kind::Doc(fmt));
    }

    // 2. OLE2 containers not claimed by `anydoc`: encrypted OOXML and Outlook `.msg`.
    if is_encrypted_ole_ooxml(bytes) {
        let fmt = path
            .and_then(Path::extension)
            .and_then(|e| e.to_str())
            .and_then(Format::from_extension)
            .filter(|&f| f != Format::Csv)
            .unwrap_or(Format::Docx);
        return Some(Kind::Doc(fmt));
    }
    if crate::email::is_msg_ole(bytes) {
        return Some(Kind::Email(EmailKind::Msg));
    }

    // 3. Explicit path extension fallback.
    if let Some(ext) = path
        .and_then(Path::extension)
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
    {
        return detect_extension(&ext);
    }

    // 4. Text-based email sniff only when no extension was given (never hijack `.txt`/`.md`/code).
    crate::email::sniff_email_text(bytes).map(Kind::Email)
}

fn detect_extension(ext: &str) -> Option<Kind> {
    match ext {
        "eml" => Some(Kind::Email(EmailKind::Eml)),
        "mbox" => Some(Kind::Email(EmailKind::Mbox)),
        "msg" => Some(Kind::Email(EmailKind::Msg)),
        "csv" => None,
        other => Format::from_extension(other).map(Kind::Doc),
    }
}

/// A conversion that outlived [`to_markdown`]'s deadline. The blocking task
/// cannot be interrupted, so it keeps burning a thread until anydoc returns;
/// a caller that serialises conversions (design doc 49 §4.3) checks
/// [`Pending::is_finished`] before starting the next one.
pub struct Pending(tokio::task::JoinHandle<Result<String, anydoc::ConvertError>>);

impl Pending {
    /// Whether the abandoned conversion has actually ended.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
}

/// `bytes` as Markdown. The error names the reason in words the model can
/// act on: `pages 3, 4 of 12 are scanned (need OCR) …`, `encrypted`, …
pub async fn to_markdown(bytes: Vec<u8>, format: Format) -> anyhow::Result<String> {
    convert(bytes, format).await.0
}

/// [`to_markdown`], plus the still-running task when it timed out (`None`
/// otherwise) for callers that must not overlap conversions.
pub async fn convert(bytes: Vec<u8>, format: Format) -> (anyhow::Result<String>, Option<Pending>) {
    if bytes.len() > MAX_BYTES {
        let err = DocError::TooLarge {
            bytes: bytes.len(),
            max: MAX_BYTES,
        };
        return (Err(err.into()), None);
    }
    if is_encrypted_ole_ooxml(&bytes) {
        return (Err(DocError::Encrypted.into()), None);
    }
    let mut work =
        tokio::task::spawn_blocking(move || anydoc::to_markdown_bytes(&bytes, Some(format)));
    match tokio::time::timeout(DEADLINE, &mut work).await {
        Ok(Ok(Ok(md))) => (Ok(md), None),
        Ok(Ok(Err(e))) => (Err(describe(e)), None),
        Ok(Err(join)) => (Err(anyhow::anyhow!("converter panicked: {join}")), None),
        Err(_) => (Err(DocError::TimedOut.into()), Some(Pending(work))),
    }
}

/// Convert `bytes` of the detected [`Kind`] off-thread under [`MAX_BYTES`] and
/// the 30 s deadline. Markdown contains `![<alt or name>](theuth-image:<index>)`
/// for every image in [`Converted::images`].
pub async fn convert_any(bytes: Vec<u8>, kind: Kind) -> Result<Converted, DocError> {
    if bytes.len() > MAX_BYTES {
        return Err(DocError::TooLarge {
            bytes: bytes.len(),
            max: MAX_BYTES,
        });
    }
    let mut work = tokio::task::spawn_blocking(move || convert_sync_with_depth(&bytes, kind, 0));
    match tokio::time::timeout(DEADLINE, &mut work).await {
        Ok(Ok(res)) => res,
        Ok(Err(join)) => Err(DocError::Failed(format!("converter panicked: {join}"))),
        Err(_) => Err(DocError::TimedOut),
    }
}

/// Synchronous conversion shared by [`convert_any`] and recursive email
/// attachment conversion.
pub(crate) fn convert_sync_with_depth(
    bytes: &[u8],
    kind: Kind,
    depth: usize,
) -> Result<Converted, DocError> {
    if bytes.len() > MAX_BYTES {
        return Err(DocError::TooLarge {
            bytes: bytes.len(),
            max: MAX_BYTES,
        });
    }
    match kind {
        Kind::Doc(fmt) => convert_doc_sync(bytes, fmt),
        Kind::Email(email_kind) => crate::email::convert_email_sync(bytes, email_kind, depth),
    }
}

fn convert_doc_sync(bytes: &[u8], format: Format) -> Result<Converted, DocError> {
    if is_encrypted_ole_ooxml(bytes) {
        return Err(DocError::Encrypted);
    }

    let mut markdown =
        anydoc::to_markdown_bytes(bytes, Some(format)).map_err(map_anydoc_error)?;

    if format == Format::Pdf {
        return Ok(Converted {
            markdown,
            images: Vec::new(),
        });
    }

    let Ok(doc) = anydoc::to_document(bytes, Some(format)) else {
        return Ok(Converted {
            markdown,
            images: Vec::new(),
        });
    };

    if doc.assets.is_empty() {
        return Ok(Converted {
            markdown,
            images: Vec::new(),
        });
    }

    let mut alt_by_asset: HashMap<usize, String> = HashMap::new();
    collect_asset_alts_blocks(&doc.blocks, &mut alt_by_asset);
    for note in &doc.notes {
        collect_asset_alts_blocks(&note.blocks, &mut alt_by_asset);
    }

    let mut images = Vec::new();
    let mut placeholders = String::new();
    for asset in doc.assets {
        if asset.bytes.is_empty() {
            continue;
        }
        let mime = if asset.media_type.starts_with("image/") {
            asset.media_type.clone()
        } else if let Some(img_fmt) = crate::images::sniff(&asset.bytes) {
            img_fmt.to_mime_type().to_owned()
        } else {
            continue;
        };

        let idx = images.len();
        let name = asset_filename(&asset.origin_part, &mime, idx + 1);
        let alt = alt_by_asset
            .get(&asset.id.0)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&name);
        let safe_alt = alt.replace(['\r', '\n', '[', ']'], " ").trim().to_owned();
        let display_alt = if safe_alt.is_empty() {
            name.as_str()
        } else {
            safe_alt.as_str()
        };
        let _ = writeln!(placeholders, "![{display_alt}](theuth-image:{idx})");
        images.push(Image {
            name,
            mime,
            bytes: asset.bytes,
        });
    }

    if !images.is_empty() {
        if !markdown.is_empty() && !markdown.ends_with('\n') {
            markdown.push('\n');
        }
        if !markdown.is_empty() {
            markdown.push('\n');
        }
        markdown.push_str("### Embedded Images\n\n");
        markdown.push_str(&placeholders);
    }

    Ok(Converted { markdown, images })
}

fn collect_asset_alts_blocks(
    blocks: &[anydoc::model::Block],
    out: &mut HashMap<usize, String>,
) {
    use anydoc::model::{Block, CellSlot};
    for block in blocks {
        match block {
            Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => {
                collect_asset_alts_inlines(inlines, out);
            }
            Block::List(list) => {
                for item in &list.items {
                    collect_asset_alts_blocks(&item.blocks, out);
                }
            }
            Block::Table(table) => {
                for row in &table.grid {
                    for slot in row {
                        if let CellSlot::Origin(cell) = slot {
                            collect_asset_alts_blocks(&cell.blocks, out);
                        }
                    }
                }
            }
            Block::BlockQuote(inner) => collect_asset_alts_blocks(inner, out),
            Block::CodeBlock { .. } | Block::Rule | Block::Math(_) => {}
        }
    }
}

fn collect_asset_alts_inlines(
    inlines: &[anydoc::model::Inline],
    out: &mut HashMap<usize, String>,
) {
    use anydoc::model::{ImageSource, Inline};
    for inline in inlines {
        match inline {
            Inline::Image {
                alt,
                source: ImageSource::Asset(id),
            } => {
                let trimmed = alt.trim();
                if !trimmed.is_empty() {
                    out.entry(id.0).or_insert_with(|| trimmed.to_owned());
                }
            }
            Inline::Link { content, .. } => collect_asset_alts_inlines(content, out),
            _ => {}
        }
    }
}

fn asset_filename(origin_part: &str, mime: &str, index: usize) -> String {
    let base = origin_part
        .rsplit(['/', '\\'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(name) = base {
        let sanitized = sanitize_filename(name);
        if !sanitized.is_empty() {
            return sanitized;
        }
    }
    let ext = mime_extension(mime);
    format!("image-{index}.{ext}")
}

fn mime_extension(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        _ => mime_guess::get_mime_extensions_str(mime)
            .and_then(|exts| exts.first().copied())
            .unwrap_or("bin"),
    }
}

fn sanitize_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        String::new()
    } else {
        trimmed.chars().take(120).collect()
    }
}

/// Convert `bytes`, save any extracted images under
/// `<cache_dir>/doc-images/<sha16>/<name>`, rewrite `theuth-image:<index>`
/// placeholders to those absolute paths, and return the resulting Markdown.
pub async fn to_markdown_with_images(
    bytes: Vec<u8>,
    kind: Kind,
    cache_dir: &Path,
) -> Result<String, DocError> {
    let digest = Sha256::digest(&bytes);
    let sha16 = hex::encode(&digest[..8]);

    let converted = convert_any(bytes, kind).await?;
    if converted.images.is_empty() {
        return Ok(converted.markdown);
    }

    let abs_cache = if cache_dir.is_absolute() {
        cache_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(cache_dir)
    };
    let dir = abs_cache.join("doc-images").join(&sha16);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| DocError::Failed(format!("failed to create image cache dir: {e}")))?;

    let mut used_names: HashSet<String> = HashSet::new();
    let mut paths: Vec<String> = Vec::with_capacity(converted.images.len());

    for (idx, img) in converted.images.iter().enumerate() {
        let mut fname = sanitize_filename(&img.name);
        if fname.is_empty() {
            fname = format!("image-{}.{}", idx + 1, mime_extension(&img.mime));
        } else if !fname.contains('.') {
            fname = format!("{fname}.{}", mime_extension(&img.mime));
        }
        if !used_names.insert(fname.to_ascii_lowercase()) {
            fname = format!("{idx}-{fname}");
            used_names.insert(fname.to_ascii_lowercase());
        }
        let path = dir.join(&fname);
        tokio::fs::write(&path, &img.bytes)
            .await
            .map_err(|e| DocError::Failed(format!("failed to save extracted image: {e}")))?;
        paths.push(path.to_string_lossy().into_owned());
    }

    Ok(rewrite_image_placeholders(&converted.markdown, &paths))
}

fn rewrite_image_placeholders(md: &str, paths: &[String]) -> String {
    const PREFIX: &str = "(theuth-image:";
    let mut out = String::with_capacity(md.len() + paths.len() * 64);
    let mut rest = md;
    while let Some(pos) = rest.find(PREFIX) {
        out.push_str(&rest[..pos]);
        let after_prefix = &rest[pos + PREFIX.len()..];
        if let Some(close) = after_prefix.find(')') {
            let digits = &after_prefix[..close];
            if !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && let Ok(idx) = digits.parse::<usize>()
                && let Some(path) = paths.get(idx)
            {
                if path.contains([' ', '\t', '(', ')']) {
                    let _ = write!(out, "(<{path}>)");
                } else {
                    let _ = write!(out, "({path})");
                }
                rest = &after_prefix[close + 1..];
                continue;
            }
        }
        out.push_str(PREFIX);
        rest = after_prefix;
    }
    out.push_str(rest);
    out
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::Doc(fmt) => write!(f, "{fmt:?}"),
            Kind::Email(EmailKind::Eml) => f.write_str("Eml"),
            Kind::Email(EmailKind::Mbox) => f.write_str("Mbox"),
            Kind::Email(EmailKind::Msg) => f.write_str("Msg"),
        }
    }
}

fn map_anydoc_error(e: anydoc::ConvertError) -> DocError {
    match e {
        anydoc::ConvertError::Encrypted => DocError::Encrypted,
        anydoc::ConvertError::NeedsOcr { pages, .. } => DocError::NeedsOcr { pages },
        anydoc::ConvertError::Unsupported(msg) => DocError::Unsupported(msg),
        other => DocError::Failed(other.to_string()),
    }
}

/// Scanned pages are the one failure with a next step (design doc 20 §2.5);
/// everything else is anydoc's own message.
fn describe(e: anydoc::ConvertError) -> anyhow::Error {
    match e {
        anydoc::ConvertError::Encrypted => DocError::Encrypted.into(),
        anydoc::ConvertError::NeedsOcr { pages, page_count } => anyhow::anyhow!(
            "pages {} of {page_count} are scanned (need OCR); ask for the file as an attachment — a vision model reads the pages itself",
            pages
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => anyhow::anyhow!("{other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn text_is_not_a_document_and_a_bad_pdf_names_why() {
        assert_eq!(format(b"plain text\n"), None);
        assert_eq!(format(b"a,b\n1,2\n"), None);
        assert_eq!(format(b"%PDF-1.7\n%garbage"), Some(Format::Pdf));
        let err = to_markdown(b"%PDF-1.7\n%garbage".to_vec(), Format::Pdf)
            .await
            .unwrap_err()
            .to_string();
        assert!(!err.is_empty(), "{err}");
    }
}
