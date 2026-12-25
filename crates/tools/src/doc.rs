//! Documents (PDF, Word, PowerPoint, Excel, ODF, RTF, EPUB) and email
//! (`.eml`, `.mbox`, `.msg`) as GitHub-Flavored Markdown (design doc 20 §2.1,
//! `docs/design/doc-convert-contract.md`). Conversion is synchronous and
//! occasionally slow, so it runs on the blocking pool under a deadline.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fmt::Write as _;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use sha2::{Digest, Sha256};

pub use anydoc::Format;

/// Largest input handed to the converter (its own memory bound, not a cap on attachments: a document
/// over it is still attached and stored, it just cannot be rendered to Markdown).
pub const MAX_BYTES: usize = 32 * 1024 * 1024;

/// Chat-inline Markdown budget for attachment rendering.
pub const MAX_INLINE_MARKDOWN: usize = 64 * 1024;

/// Wall-clock cap on one conversion.
const DEADLINE: Duration = Duration::from_secs(30);

/// Maximum age of cached `<cache>/doc-images/<sha16>` directories before pruning.
const IMAGE_CACHE_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Maximum total size of cached `<cache>/doc-images/` before oldest entries are evicted.
const IMAGE_CACHE_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// Minimum interval between best-effort cache prune passes per process.
const IMAGE_CACHE_PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Monotonic counter for unique temp filenames during atomic image cache writes.
static TMP_IMAGE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Tracks the last prune time per `<cache>/doc-images` root in this process.
static LAST_IMAGE_CACHE_PRUNE: LazyLock<Mutex<HashMap<PathBuf, Instant>>> =
    LazyLock::new(Default::default);

/// Default cache root for extracted document and email images: resolves the
/// engine data directory ([`crate::seat::engine_data_dir`]), then
/// `$THEUTH_DATA_DIR`, falling back to `<temp_dir>/theuth-doc-images`.
#[must_use]
pub fn image_cache_dir() -> PathBuf {
    if let Some(dir) = crate::seat::engine_data_dir().filter(|p| !p.as_os_str().is_empty()) {
        return dir;
    }
    if let Some(dir) = std::env::var_os("THEUTH_DATA_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    std::env::temp_dir().join("theuth-doc-images")
}

/// OLE2 Compound File Binary magic bytes.
const OLE_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// All file extensions [`detect`] accepts by name (lowercase, no leading dot).
const EXTENSIONS: &[&str] = &[
    "docx", "docm", "doc", "xlsx", "xlsm", "xlsb", "xls", "pptx", "pptm", "ppsx", "ppsm", "ppt",
    "pps", "pot", "odt", "ods", "odp", "rtf", "epub", "pdf", "eml", "mbox", "msg", "ipynb",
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

/// Convertible input kind: an `anydoc` document, an email container or a Jupyter notebook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Office, ODF, RTF, EPUB or PDF document handled by `anydoc`.
    Doc(Format),
    /// Email message or mailbox.
    Email(EmailKind),
    /// Jupyter notebook (`.ipynb`): cells and outputs, images extracted ([`crate::notebook`]).
    Notebook,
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
    #[error("{}", format_too_large(*bytes, *max))]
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

fn format_too_large(bytes: usize, max: usize) -> String {
    let cap_mb = max >> 20;
    if cap_mb == 0 {
        return format!("{bytes} bytes exceeds the {max} bytes conversion cap");
    }
    let mb = bytes as f64 / (1024.0 * 1024.0);
    let rounded_tenths = (mb * 10.0).round();
    let cap_tenths = (cap_mb as f64) * 10.0;
    if rounded_tenths <= cap_tenths {
        format!("{bytes} bytes exceeds the {cap_mb} MB ({max} bytes) conversion cap")
    } else {
        format!("{mb:.1} MB exceeds the {cap_mb} MB conversion cap")
    }
}

fn format_needs_ocr(pages: &[u32]) -> String {
    if pages.is_empty() {
        return "document is scanned (need OCR); ask for the file as an attachment — a vision model reads the pages itself".to_owned();
    }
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

/// Classification of an OLE2 container from a single CFB root-storage pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OleKind {
    /// OOXML Agile/Standard encryption container (both `EncryptionInfo` and `EncryptedPackage` streams).
    EncryptedOoxml,
    /// Outlook MAPI `.msg` container (`__properties_version1.0` or `__substg1.0_*`).
    OutlookMsg,
    /// Any other OLE2 container (e.g. legacy `.doc`/`.xls`/`.ppt`) or non-OLE bytes.
    Other,
}

fn inspect_ole(bytes: &[u8]) -> OleKind {
    if !bytes.starts_with(&OLE_MAGIC) {
        return OleKind::Other;
    }
    let Ok(ole) = cfb::CompoundFile::open(Cursor::new(bytes)) else {
        return OleKind::Other;
    };
    let mut has_encryption_info = false;
    let mut has_encrypted_package = false;
    let mut has_mapi = false;
    for entry in ole.read_root_storage() {
        let name = entry.name();
        if entry.is_stream() {
            if name.eq_ignore_ascii_case("EncryptionInfo") {
                has_encryption_info = true;
            } else if name.eq_ignore_ascii_case("EncryptedPackage") {
                has_encrypted_package = true;
            }
        }
        if name.eq_ignore_ascii_case("__properties_version1.0")
            || name
                .get(..12)
                .is_some_and(|p| p.eq_ignore_ascii_case("__substg1.0_"))
        {
            has_mapi = true;
        }
    }
    if has_encryption_info && has_encrypted_package {
        OleKind::EncryptedOoxml
    } else if has_mapi {
        OleKind::OutlookMsg
    } else {
        OleKind::Other
    }
}

/// True when `bytes` is an OLE2 container holding BOTH OOXML encryption streams
/// (`EncryptionInfo` and `EncryptedPackage`).
#[must_use]
pub(crate) fn is_encrypted_ole_ooxml(bytes: &[u8]) -> bool {
    inspect_ole(bytes) == OleKind::EncryptedOoxml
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

    // 2. OLE2 containers not claimed by `anydoc`: inspect the CFB once for both
    //    encrypted OOXML and Outlook `.msg`.
    match inspect_ole(bytes) {
        OleKind::EncryptedOoxml => {
            let fmt = path
                .and_then(Path::extension)
                .and_then(|e| e.to_str())
                .and_then(Format::from_extension)
                .filter(|&f| f != Format::Csv)
                .unwrap_or(Format::Docx);
            return Some(Kind::Doc(fmt));
        }
        OleKind::OutlookMsg => return Some(Kind::Email(EmailKind::Msg)),
        OleKind::Other => {}
    }

    // 2b. Content-based identification via `filetype` (Magika / magic bytes): catches
    //     documents/notebooks/emails under a wrong or missing extension (e.g. `.ipynb` or
    //     `.pdf` named `.txt`). Never hijack plain `.txt` via extension-only fallback.
    if !bytes.is_empty() {
        let id = filetype::identify_bytes(bytes, path);
        if id.method != filetype::Method::Extension
            && let Some(kind) = doc_kind_from_label(&id.label)
        {
            return Some(kind);
        }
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
        "ipynb" => Some(Kind::Notebook),
        "csv" => None,
        other => Format::from_extension(other).map(Kind::Doc),
    }
}

fn doc_kind_from_label(label: &str) -> Option<Kind> {
    match label {
        "pdf" | "docx" | "xlsx" | "xlsb" | "xls" | "pptx" | "doc" | "ppt" | "odt" | "ods"
        | "odp" | "rtf" | "epub" | "eml" | "mbox" | "msg" | "ipynb" => detect_extension(label),
        _ => None,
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
        Kind::Notebook => Ok(crate::notebook::convert(bytes)),
    }
}

fn convert_doc_sync(bytes: &[u8], format: Format) -> Result<Converted, DocError> {
    if is_encrypted_ole_ooxml(bytes) {
        return Err(DocError::Encrypted);
    }

    let mut markdown = anydoc::to_markdown_bytes(bytes, Some(format)).map_err(map_anydoc_error)?;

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

fn collect_asset_alts_blocks(blocks: &[anydoc::model::Block], out: &mut HashMap<usize, String>) {
    use anydoc::model::{Block, CellSlot};
    for block in blocks {
        match block {
            Block::Paragraph(inlines)
            | Block::Heading {
                content: inlines, ..
            } => {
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

fn collect_asset_alts_inlines(inlines: &[anydoc::model::Inline], out: &mut HashMap<usize, String>) {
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
    let truncated: String = cleaned.trim_matches('.').chars().take(120).collect();
    let final_name = truncated.trim_matches('.');
    if final_name.is_empty() {
        String::new()
    } else {
        final_name.to_owned()
    }
}

fn unique_image_filename(
    raw_name: &str,
    mime: &str,
    idx: usize,
    used: &mut HashSet<String>,
) -> String {
    let mut base = sanitize_filename(raw_name);
    if base.is_empty() {
        base = format!("image-{}.{}", idx + 1, mime_extension(mime));
    } else if !base.contains('.') {
        base = format!("{base}.{}", mime_extension(mime));
    }
    if used.insert(base.to_ascii_lowercase()) {
        return base;
    }
    let first = format!("{idx}-{base}");
    if used.insert(first.to_ascii_lowercase()) {
        return first;
    }
    let mut suffix = 1usize;
    loop {
        let candidate = format!("{idx}-{suffix}-{base}");
        if used.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
        suffix += 1;
    }
}

async fn write_file_atomic(dir: &Path, dest: &Path, bytes: &[u8]) -> Result<(), DocError> {
    let seq = TMP_IMAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_path = dir.join(format!(".tmp-{pid}-{seq}"));
    if let Err(e) = tokio::fs::write(&tmp_path, bytes).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(DocError::Failed(format!(
            "failed to save extracted image: {e}"
        )));
    }
    if let Err(e) = tokio::fs::rename(&tmp_path, dest).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(DocError::Failed(format!(
            "failed to finalize extracted image: {e}"
        )));
    }
    Ok(())
}

async fn save_extracted_images(dir: &Path, images: &[Image]) -> Result<Vec<String>, DocError> {
    let mut used_names: HashSet<String> = HashSet::new();
    let mut paths: Vec<String> = Vec::with_capacity(images.len());

    for (idx, img) in images.iter().enumerate() {
        let fname = unique_image_filename(&img.name, &img.mime, idx, &mut used_names);
        let path = dir.join(&fname);
        write_file_atomic(dir, &path, &img.bytes).await?;
        paths.push(path.to_string_lossy().into_owned());
    }

    Ok(paths)
}

/// Convert `bytes`, save any extracted images under
/// `<cache_dir>/doc-images/<sha16>/<name>`, rewrite `theuth-image:<index>`
/// placeholders to those absolute paths, and return the resulting Markdown.
pub async fn to_markdown_with_images(
    bytes: Vec<u8>,
    kind: Kind,
    cache_dir: &Path,
) -> Result<String, DocError> {
    if bytes.len() > MAX_BYTES {
        return Err(DocError::TooLarge {
            bytes: bytes.len(),
            max: MAX_BYTES,
        });
    }

    let mut work = tokio::task::spawn_blocking(move || {
        let converted = convert_sync_with_depth(&bytes, kind, 0)?;
        let sha16 = if converted.images.is_empty() {
            String::new()
        } else {
            let digest = Sha256::digest(&bytes);
            hex::encode(&digest[..8])
        };
        Ok::<_, DocError>((converted, sha16))
    });
    let (converted, sha16) = match tokio::time::timeout(DEADLINE, &mut work).await {
        Ok(Ok(res)) => res?,
        Ok(Err(join)) => return Err(DocError::Failed(format!("converter panicked: {join}"))),
        Err(_) => return Err(DocError::TimedOut),
    };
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
    let doc_images_root = abs_cache.join("doc-images");
    let dir = doc_images_root.join(&sha16);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| DocError::Failed(format!("failed to create image cache dir: {e}")))?;

    maybe_prune_image_cache(&doc_images_root, &sha16);

    let paths = save_extracted_images(&dir, &converted.images).await?;

    Ok(rewrite_image_placeholders(&converted.markdown, &paths))
}

/// Schedule a best-effort prune of `doc_images_root` at most once per hour per
/// root in this process. Never removes `keep_dir_name` (the active write target).
fn maybe_prune_image_cache(doc_images_root: &Path, keep_dir_name: &str) {
    let now = Instant::now();
    {
        let mut guard = LAST_IMAGE_CACHE_PRUNE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(&last) = guard.get(doc_images_root)
            && now.duration_since(last) < IMAGE_CACHE_PRUNE_INTERVAL
        {
            return;
        }
        if guard.len() >= 64 {
            guard.clear();
        }
        guard.insert(doc_images_root.to_path_buf(), now);
    }

    let root = doc_images_root.to_path_buf();
    let keep = keep_dir_name.to_owned();
    drop(tokio::task::spawn_blocking(move || {
        prune_image_cache_with_limits(
            &root,
            Some(&keep),
            IMAGE_CACHE_MAX_AGE,
            IMAGE_CACHE_MAX_BYTES,
        );
    }));
}

/// Best-effort prune of `<cache>/doc-images/`: drops sha subdirectories older
/// than `max_age` and then evicts oldest remaining subdirectories until total
/// size is at or below `max_bytes`.
fn prune_image_cache_with_limits(
    doc_images_root: &Path,
    keep_dir_name: Option<&str>,
    max_age: Duration,
    max_bytes: u64,
) {
    let Ok(entries) = std::fs::read_dir(doc_images_root) else {
        return;
    };
    let now = SystemTime::now();
    let mut kept: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        if let Some(keep) = keep_dir_name
            && entry.file_name() == std::ffi::OsStr::new(keep)
        {
            continue;
        }
        let path = entry.path();
        let (mtime, size) = dir_mtime_and_size(&path);
        let age = now.duration_since(mtime).unwrap_or(Duration::ZERO);
        if age > max_age {
            let _ = std::fs::remove_dir_all(&path);
            continue;
        }
        total_bytes = total_bytes.saturating_add(size);
        kept.push((path, mtime, size));
    }

    if total_bytes > max_bytes {
        kept.sort_by_key(|(_, mtime, _)| *mtime);
        for (path, _, size) in kept {
            if total_bytes <= max_bytes {
                break;
            }
            if std::fs::remove_dir_all(&path).is_ok() {
                total_bytes = total_bytes.saturating_sub(size);
            }
        }
    }
}

fn dir_mtime_and_size(dir: &Path) -> (SystemTime, u64) {
    let mut newest = std::fs::metadata(dir)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut size: u64 = 0;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_file() {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                size = size.saturating_add(meta.len());
                if let Ok(mtime) = meta.modified()
                    && mtime > newest
                {
                    newest = mtime;
                }
            }
        }
    }
    (newest, size)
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
            Kind::Notebook => f.write_str("Jupyter notebook"),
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

    #[test]
    fn image_cache_dir_is_non_empty() {
        let dir = image_cache_dir();
        assert!(!dir.as_os_str().is_empty());
    }

    #[test]
    fn prune_image_cache_evicts_by_size_and_age_while_keeping_active() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("doc-images");
        std::fs::create_dir_all(&root).unwrap();

        let d1 = root.join("aaaa000000000001");
        let d2 = root.join("aaaa000000000002");
        let d3 = root.join("aaaa000000000003");
        for (i, d) in [&d1, &d2, &d3].into_iter().enumerate() {
            std::fs::create_dir_all(d).unwrap();
            let file = d.join("img.bin");
            std::fs::write(&file, vec![b'x'; 100]).unwrap();
            if i < 2 {
                std::thread::sleep(Duration::from_millis(25));
            }
        }

        // Size cap 150 bytes: oldest two (d1, d2) must be evicted, newest (d3) kept.
        prune_image_cache_with_limits(&root, None, Duration::from_secs(3600), 150);
        assert!(!d1.exists(), "oldest dir should be evicted");
        assert!(!d2.exists(), "second oldest dir should be evicted");
        assert!(d3.exists(), "newest dir should remain under byte cap");

        // Age cap: sleep briefly, then prune with tiny max_age while protecting `keep`.
        let keep = root.join("bbbb000000000001");
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::write(keep.join("img.bin"), b"keep").unwrap();
        std::thread::sleep(Duration::from_millis(25));

        prune_image_cache_with_limits(
            &root,
            Some("bbbb000000000001"),
            Duration::from_millis(5),
            IMAGE_CACHE_MAX_BYTES,
        );
        assert!(!d3.exists(), "expired dir should be removed");
        assert!(keep.exists(), "active keep dir must not be removed");
    }

    #[tokio::test]
    async fn to_markdown_with_images_rejects_oversized_before_hashing() {
        let tmp = tempfile::tempdir().unwrap();
        let huge = vec![b'a'; MAX_BYTES + 1];
        let err = to_markdown_with_images(huge, Kind::Email(EmailKind::Eml), tmp.path())
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                DocError::TooLarge { bytes, max } if bytes == MAX_BYTES + 1 && max == MAX_BYTES
            ),
            "{err:?}"
        );
        assert!(
            !tmp.path().join("doc-images").exists(),
            "cache dir must not be created for rejected oversized input"
        );
    }

    #[tokio::test]
    async fn save_extracted_images_dedups_sanitizes_and_writes_atomically() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("doc-images").join("deadbeef00000001");
        std::fs::create_dir_all(&dir).unwrap();

        let images = vec![
            Image {
                name: "../x.png".to_owned(),
                mime: "image/png".to_owned(),
                bytes: b"img0".to_vec(),
            },
            Image {
                name: "a/b.png".to_owned(),
                mime: "image/png".to_owned(),
                bytes: b"img1".to_vec(),
            },
            Image {
                name: String::new(),
                mime: "image/png".to_owned(),
                bytes: b"img2".to_vec(),
            },
            // Intentional collision with `{idx}-{name}` scheme:
            // idx 3 = "5-dup.png", idx 4 = "dup.png", idx 5 = "dup.png" (would collide with "5-dup.png"!)
            Image {
                name: "5-dup.png".to_owned(),
                mime: "image/png".to_owned(),
                bytes: b"img3".to_vec(),
            },
            Image {
                name: "dup.png".to_owned(),
                mime: "image/png".to_owned(),
                bytes: b"img4".to_vec(),
            },
            Image {
                name: "dup.png".to_owned(),
                mime: "image/png".to_owned(),
                bytes: b"img5".to_vec(),
            },
            Image {
                name: "..".to_owned(),
                mime: "image/jpeg".to_owned(),
                bytes: b"img6".to_vec(),
            },
        ];

        let paths = save_extracted_images(&dir, &images).await.unwrap();
        assert_eq!(paths.len(), images.len());

        // Every saved file must live directly inside `dir`, have a unique path, and keep its exact bytes.
        let mut unique_paths = HashSet::new();
        for (p, img) in paths.iter().zip(images.iter()) {
            let path = Path::new(p);
            assert_eq!(path.parent(), Some(dir.as_path()), "path escaped dir: {p}");
            assert!(
                unique_paths.insert(p.to_ascii_lowercase()),
                "duplicate output path: {p}"
            );
            assert_eq!(std::fs::read(path).unwrap(), img.bytes);
        }

        // No stray `.tmp-*` files left behind, and nothing written into parent `doc-images/`.
        assert!(!tmp.path().join("doc-images").join("x.png").exists());
        let dir_entries: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            dir_entries.iter().all(|n| !n.starts_with(".tmp-")),
            "stray temp files: {dir_entries:?}"
        );
        assert_eq!(dir_entries.len(), images.len());
    }

    #[test]
    fn ole_detection_requires_both_encryption_streams_and_does_not_misclassify_msg_or_doc() {
        use std::io::Write as _;

        // 1. Real encrypted OOXML: BOTH `EncryptionInfo` and `EncryptedPackage` as streams.
        let mut enc = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        enc.create_stream("EncryptionInfo")
            .unwrap()
            .write_all(b"info")
            .unwrap();
        enc.create_stream("EncryptedPackage")
            .unwrap()
            .write_all(b"pkg")
            .unwrap();
        let enc_bytes = enc.into_inner().into_inner();
        assert!(is_encrypted_ole_ooxml(&enc_bytes));
        assert_eq!(detect(&enc_bytes, None), Some(Kind::Doc(Format::Docx)));

        // 2. Partial (only EncryptionInfo) must NOT be treated as encrypted OOXML.
        let mut partial = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        partial
            .create_stream("EncryptionInfo")
            .unwrap()
            .write_all(b"info")
            .unwrap();
        let partial_bytes = partial.into_inner().into_inner();
        assert!(!is_encrypted_ole_ooxml(&partial_bytes));

        // 3. Storage instead of stream must NOT be treated as encrypted OOXML.
        let mut storage_only = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        storage_only.create_storage("EncryptionInfo").unwrap();
        storage_only
            .create_stream("EncryptedPackage")
            .unwrap()
            .write_all(b"pkg")
            .unwrap();
        let storage_bytes = storage_only.into_inner().into_inner();
        assert!(!is_encrypted_ole_ooxml(&storage_bytes));

        // 4. Legit Outlook `.msg` is NOT called encrypted and detects as EmailKind::Msg.
        let mut msg = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        msg.create_stream("__substg1.0_0037001F")
            .unwrap()
            .write_all(b"H\0i\0")
            .unwrap();
        let msg_bytes = msg.into_inner().into_inner();
        assert!(!is_encrypted_ole_ooxml(&msg_bytes));
        assert_eq!(detect(&msg_bytes, None), Some(Kind::Email(EmailKind::Msg)));

        // 5. Legit OLE `.doc` (`WordDocument` stream) is NOT called encrypted.
        let mut doc = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        doc.create_stream("WordDocument")
            .unwrap()
            .write_all(&[0xEC, 0xA5, 0xC1, 0x00])
            .unwrap();
        let doc_bytes = doc.into_inner().into_inner();
        assert!(!is_encrypted_ole_ooxml(&doc_bytes));
        assert_eq!(
            detect(&doc_bytes, Some(Path::new("legacy.doc"))),
            Some(Kind::Doc(Format::Doc))
        );
    }

    #[test]
    fn too_large_and_needs_ocr_display_edge_cases() {
        let just_over = DocError::TooLarge {
            bytes: MAX_BYTES + 1,
            max: MAX_BYTES,
        }
        .to_string();
        assert!(
            !just_over.starts_with("32.0 MB"),
            "must not say 32.0 MB exceeds 32 MB: {just_over}"
        );
        assert!(
            just_over.contains(&(MAX_BYTES + 1).to_string()),
            "should include exact byte count: {just_over}"
        );
        assert!(just_over.contains("32 MB"), "{just_over}");

        let well_over = DocError::TooLarge {
            bytes: MAX_BYTES + 2 * 1024 * 1024,
            max: MAX_BYTES,
        }
        .to_string();
        assert_eq!(well_over, "34.0 MB exceeds the 32 MB conversion cap");

        let empty_ocr = DocError::NeedsOcr { pages: Vec::new() }.to_string();
        assert!(
            !empty_ocr.contains("pages  are"),
            "empty pages must not produce blank page list: {empty_ocr}"
        );
        assert!(empty_ocr.contains("document is scanned"), "{empty_ocr}");
    }
}
