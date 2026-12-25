//! `read_file`, `write_file`, `list_dir`, `grep` over `tokio::fs` (12 §10);
//! `edit` lives in [`crate::edit`]. `read_file` renders documents as
//! Markdown (20 §2.2).
//!
//! Relative paths are resolved against the session's seated working directory
//! ([`crate::seat`]), else the process cwd; `~` is not expanded. `write_file`
//! refuses a path outside the session's write root.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Risk, Tool, ToolCx, ToolOutput};

/// Output cap for `read_file`: the hard backstop after the line caps.
pub const MAX_BYTES: usize = 64 * 1024;
/// Lines shown when no `limit` is given.
const DEFAULT_LINES: usize = 2000;
/// Longest line echoed back; longer lines are cut with ` …[+K chars]`.
const MAX_LINE_CHARS: usize = 2000;

// The marker literals are split with `concat!` so this source file does not
// itself contain them: `write_file`/`edit` refuse content that does.
/// First line of every `read_file` result:
/// `[read_file <path>: N lines, B bytes, @<id>; showing lines a–b]` (193 §2:
/// `, @<id>` only for UTF-8 text up to 4 MiB that is not a rendered document).
pub const READ_HEADER_PREFIX: &str = concat!("[read_", "file ");
/// The header's range clause; together with [`READ_HEADER_PREFIX`] on one
/// line it identifies a pasted header.
pub const READ_HEADER_SHOWING: &str = concat!("; show", "ing");
/// End of the header of an `outline=true` result.
pub const READ_HEADER_OUTLINE: &str = concat!("; out", "line]");
/// First line of a `read_file` result cut at 64 KiB by the pre-header
/// format; still refused on write.
pub const TRUNCATED_HEAD_PREFIX: &str = concat!("[read_file: ", "showing bytes ");
/// End of the footer of a `read_file` result that stopped before EOF:
/// `[read_file: N more lines; use offset/limit, tail or ranges]`.
pub const TRUNCATED_TAIL: &str = concat!("; use offset/limit, ", "tail or ranges]");

/// Err when `content` looks like `read_file` output: a truncation marker
/// (writing it back would persist a file cut at 64 KiB — the 2026-09-21
/// loss) or a pasted header. Line-number prefixes alone are not refused:
/// TSV files legitimately have them.
pub(crate) fn refuse_read_output(content: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !content.contains(TRUNCATED_HEAD_PREFIX) && !content.contains(TRUNCATED_TAIL),
        "refusing to write: content contains a read_file truncation marker — the source read was cut at 64 KiB; read with offset/limit or use edit for targeted changes"
    );
    anyhow::ensure!(
        !content.lines().any(|l| {
            l.starts_with(READ_HEADER_PREFIX)
                && (l.contains(READ_HEADER_SHOWING) || l.ends_with(READ_HEADER_OUTLINE))
        }),
        "refusing to write: content looks like read_file output (header/line numbers); write the file's real text"
    );
    Ok(())
}

/// Arguments for [`ReadFile`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ReadFileArgs {
    /// File path, absolute or relative to the session's working directory (no `~`).
    pub path: PathBuf,
    /// 1-based first line to return.
    #[serde(default)]
    pub offset: Option<usize>,
    /// Maximum number of lines to return.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Return the last N lines instead; not combinable with `offset`/`limit`.
    #[serde(default)]
    pub tail: Option<usize>,
    /// 1-based inclusive `[start, end]` line windows, shown in the order
    /// given, each under an `@@ lines a–b @@` line; at most `limit` lines in
    /// total (default 2000). Not combinable with `offset`/`tail`.
    #[serde(default)]
    pub ranges: Option<Vec<[usize; 2]>>,
    /// Prefix each line with its right-aligned line number and a tab
    /// (`cat -n`); default true. `false` returns the raw text.
    #[serde(default = "yes")]
    pub numbers: bool,
    /// Return the file's symbol outline (as `code_outline` renders it)
    /// instead of its text; needs the codeindex plugin. Not combinable with
    /// any other option.
    #[serde(default)]
    pub outline: bool,
}

fn yes() -> bool {
    true
}

/// Renders a source file's symbol outline for `read_file(outline=true)`;
/// `Ok(None)` when the file is outside every indexed root or its language
/// is not indexed. Registered once by the codeindex plugin via
/// [`set_outliner`] (`tools` must not depend on `codeindex`).
#[async_trait::async_trait]
pub trait Outliner: Send + Sync {
    /// The outline text for `path`, or `None` when the file is not indexed.
    async fn outline(&self, path: &Path) -> anyhow::Result<Option<String>>;
}

static OUTLINER: OnceLock<Arc<dyn Outliner>> = OnceLock::new();

/// Install the process-wide [`Outliner`]; `false` if one is already set.
pub fn set_outliner(o: Arc<dyn Outliner>) -> bool {
    OUTLINER.set(o).is_ok()
}

/// The installed [`Outliner`], if any.
pub fn outliner() -> Option<Arc<dyn Outliner>> {
    OUTLINER.get().cloned()
}

/// Runs the file-format registry's `inspect` on a binary `read_file` cannot
/// show as text or a picture (design rule 5 of the format-parity plan): the
/// formats plugin installs it via [`set_binary_inspector`] (`tools` must not
/// depend on `formats-tools`). Blocking; bounded by the implementation's own
/// deadline.
pub trait BinaryInspector: Send + Sync {
    /// `None` when no registered format recognises `path`; otherwise the
    /// format's name and its inspect summary as text, or the inspect error.
    /// Outputs, if any, go under `out_dir`.
    fn inspect(&self, path: &Path, out_dir: &Path) -> Option<Result<(String, String), String>>;
    /// The id of the registered format that would inspect `path` (its
    /// detection only, no inspect), or `None` when none recognises it.
    fn format_id(&self, path: &Path) -> Option<String>;
}

static BINARY_INSPECTOR: OnceLock<Arc<dyn BinaryInspector>> = OnceLock::new();

/// Install the process-wide [`BinaryInspector`]; `false` if one is already set.
pub fn set_binary_inspector(i: Arc<dyn BinaryInspector>) -> bool {
    BINARY_INSPECTOR.set(i).is_ok()
}

/// The installed [`BinaryInspector`], if any.
pub fn binary_inspector() -> Option<Arc<dyn BinaryInspector>> {
    BINARY_INSPECTOR.get().cloned()
}

/// 199 D14: the largest file `read_file` reads whole, 256 MB (268,435,456 bytes).
pub const READ_MAX: u64 = 256 * 1024 * 1024;

/// D14: `path` whole, refused by its size above `max` and cut at `max` if it grows between
/// the stat and the read. Documents and email containers larger than
/// [`crate::doc::MAX_BYTES`] are rejected from metadata (or a small header peek) without
/// loading the whole file into memory. The registry prefixes `read_file: `.
async fn read_bounded(path: &Path, shown: &str, max: u64) -> anyhow::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;

    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| anyhow::anyhow!("{shown}: {e}"))?;
    let size = file
        .metadata()
        .await
        .map_err(|e| anyhow::anyhow!("{shown}: {e}"))?
        .len();
    anyhow::ensure!(
        size <= max,
        "{shown} is {size} bytes; too large to read whole (limit {} MB). Use shell tools such as head, tail, file or ffprobe.",
        max >> 20
    );
    let doc_max = crate::doc::MAX_BYTES as u64;
    if size > doc_max {
        if crate::doc::detect(&[], Some(path)).is_some() {
            let err = crate::doc::DocError::TooLarge {
                bytes: usize::try_from(size).unwrap_or(usize::MAX),
                max: crate::doc::MAX_BYTES,
            };
            anyhow::bail!("{shown}: {err}");
        }
        // Peek a small prefix to catch extensionless documents/email (e.g. `%PDF-`, `.eml`,
        // `.mbox`) without loading the full file into memory.
        let mut prefix = Vec::with_capacity(8192);
        (&mut file)
            .take(8192)
            .read_to_end(&mut prefix)
            .await
            .map_err(|e| anyhow::anyhow!("{shown}: {e}"))?;
        if crate::doc::detect(&prefix, Some(path)).is_some() {
            let err = crate::doc::DocError::TooLarge {
                bytes: usize::try_from(size).unwrap_or(usize::MAX),
                max: crate::doc::MAX_BYTES,
            };
            anyhow::bail!("{shown}: {err}");
        }
        let target = usize::try_from(size.min(max)).unwrap_or(0);
        if target > prefix.len() {
            prefix.reserve(target - prefix.len());
        }
        let remaining = max.saturating_sub(prefix.len() as u64);
        file.take(remaining)
            .read_to_end(&mut prefix)
            .await
            .map_err(|e| anyhow::anyhow!("{shown}: {e}"))?;
        return Ok(prefix);
    }
    read_capped(file, size, max)
        .await
        .map_err(|e| anyhow::anyhow!("{shown}: {e}"))
}

/// At most `max` bytes of `file`, sized for the `size` it was stat'ed at.
async fn read_capped(file: tokio::fs::File, size: u64, max: u64) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;
    let mut buf = Vec::with_capacity(usize::try_from(size.min(max)).unwrap_or(0));
    file.take(max).read_to_end(&mut buf).await?;
    Ok(buf)
}

/// Read a text file, an image (as a picture), or a document rendered as Markdown.
pub struct ReadFile;

#[async_trait::async_trait]
impl Tool for ReadFile {
    const NAME: &'static str = "read_file";
    const RISK: Risk = Risk::ReadOnly;
    type Args = ReadFileArgs;

    fn description(&self) -> String {
        "Read a text file, an image (as a picture you can see) or a document (PDF, Office, ODF, RTF, EPUB, email, Jupyter notebook) as Markdown. Paths are relative to the working directory, `~` is not expanded. An image (PNG, JPEG, GIF or WebP, detected from its bytes) comes back as a picture you can look at, with the one-line header `[read_file <path>: image/png W×H, N kB]` (`; scaled to W×H` when it was downscaled to fit); `offset`/`limit`/`tail`/`ranges`/`outline` are refused for an image. Other picture formats, also detected from their bytes, are decoded to such a picture under a header naming the source format: HEIC/HEIF and camera RAW (DNG, CR2, CR3, NEF, ARW, ORF, RW2, PEF, SRW, RAF; the header names the decoder); JPEG XL, JPEG 2000, AVIF, PSD/PSB composites and DDS/KTX/KTX2/Basis textures (a second line `[decoded from <codec> …]`); TIFF, BMP, ICO/CUR/ANI, TGA, HDR/EXR, PNM/PFM, QOI, PCX, SGI, Sun raster, XBM/XPM, WBMP and ICNS (HDR tone-mapped, first frame or page; file_render draws them all). A text-only model gets a description from the vision fallback model instead, or a note that nobody has looked at it. An archive (zip family, tar, 7z, rar, cab, ar/deb, rpm, cpio, xar, iso, lzh, arj, asar) comes back as a listing of its members (archive_extract unpacks it); a single compressed stream (.gz, .bz2, .xz, .zst, .lzma, .Z) is decompressed and shown as its content. Any other binary file comes back as its file_inspect summary when a file format recognises it (a .npz, .usdz or .3mf too, though it is a zip), else a type guess and a hex dump of its first 256 bytes; never as garbled text. A document is rendered from PDF / Word / PowerPoint / Excel / ODF / RTF / EPUB / email (.eml, .mbox, .msg) / Jupyter notebook (.ipynb: cells and their outputs), with embedded images saved to paths you can read with `read_file`. For text, line 1 is always a header `[read_file <path>: N lines, B bytes, @<id>; showing lines a–b]`, then each line as `N<tab>text` (`cat -n`) — strip the `N<tab>` prefix before reusing text in `edit`/`write_file`, or pass `numbers=false` for raw text. `@<id>` names this read's snapshot: line refs take it (`path#L40-L52@<id>` in move_text, copy_text, clip; `L40-L52@<id>` in edit's `range` and indent), and they keep pointing at the same lines after your own later edits elsewhere in the file (documents and files over 4 MiB get no id). By default the first 2000 lines are shown and a `[read_file: N more lines …]` footer names the rest; select with `offset`/`limit` (1-based line window), `tail=N` (last N lines), `ranges=[[a,b],…]` (several windows, each under an `@@ lines a–b @@` line), or `outline=true` for the code_outline symbol view of an indexed source file. Lines over 2000 chars are cut with ` …[+K chars]` and output is hard-capped at 64 KiB; both are noted in the header. Never write a read result back as file content: the header, numbers and cut markers are not the file's text.".into()
    }

    async fn call(&self, a: ReadFileArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let shown = a.path.display().to_string();
        let path = crate::seat::resolve(cx.session, &a.path);
        crate::seat::refuse_cell_record(&cx.resources.root, &path)?;
        let bytes = read_bounded(&path, &shown, READ_MAX).await?;
        if crate::images::sniff(&bytes).is_some() {
            return read_image(&shown, bytes, None, &a, &cx).await;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        // HEIC/RAW, JPEG XL/JPEG 2000/AVIF/PSD/textures, TIFF/BMP/ICO/...:
        // decoded here (order in `images::decodable`: RAW before plain TIFF).
        if let Some(kind) = crate::images::decodable(&bytes, ext.as_deref()) {
            return read_image(&shown, bytes, Some(kind), &a, &cx).await;
        }
        if let Some(kind) = crate::images::unsupported_kind(&bytes) {
            anyhow::bail!(
                "{shown}: {kind} images aren't supported (png, jpeg, gif, webp are); convert it to PNG and read that"
            );
        }
        // svgz: the SVG source, as for a plain `.svg`.
        let (bytes, svgz_note) =
            if imagecodecs::detect(&bytes, ext.as_deref()) == Some(imagecodecs::Kind::Svgz) {
                let svg =
                    imagecodecs::gunzip_svg(&bytes).map_err(|e| anyhow::anyhow!("{shown}: {e}"))?;
                let note = format!(
                    "[{shown}: gzip-compressed SVG, {} decompressed to {} of SVG source]",
                    platform::fmt::bytes(bytes.len() as u64),
                    platform::fmt::bytes(svg.len() as u64)
                );
                (svg, Some(note))
            } else {
                (bytes, None)
            };
        let doc_kind = crate::doc::detect(&bytes, Some(&path));
        if doc_kind.is_none() && svgz_note.is_none() {
            // A zip/ar/... the registry knows as something more specific than an
            // archive (npz, torch .pt, usdz, 3mf, apk, deb, ...) reads as that
            // format's inspect summary rather than as a member listing.
            if looks_binary(&bytes)
                && registry_format(&path)
                    .await
                    .is_some_and(|id| id != "archive")
            {
                return read_binary(&path, &shown, &bytes, &cx).await;
            }
            if let Some(shown_archive) = crate::archive_read::read(
                &bytes,
                &shown,
                &doc_image_cache_dir(Some(&cx.resources.root)),
            )
            .await
            {
                return match shown_archive? {
                    crate::archive_read::Shown::Image(inner) => {
                        read_image(&shown, inner, None, &a, &cx).await
                    }
                    crate::archive_read::Shown::Text(note, text) => Ok(ToolOutput::ok(page(
                        "read_file",
                        &shown,
                        note.as_deref(),
                        &text,
                        &a,
                        Vec::new(),
                        None,
                    )?)),
                };
            }
            if looks_binary(&bytes) {
                return read_binary(&path, &shown, &bytes, &cx).await;
            }
        }
        // 193 §2: a plain UTF-8 text read is a snapshot line refs can name
        // (not a decompressed svgz: its lines are not the file's).
        let snap = if doc_kind.is_none() && svgz_note.is_none() {
            crate::textref::record_bytes(cx.session, &path, &bytes)
        } else {
            None
        };
        let cache_dir = doc_image_cache_dir(Some(&cx.resources.root));
        let (note, text) = text_of_detected(bytes, &shown, doc_kind, &cache_dir).await?;
        let note = svgz_note.or(note);
        let mut notes = Vec::new();
        if a.outline {
            exclusive(&a)?;
            let Some(o) = outliner() else {
                anyhow::bail!("outline needs the codeindex plugin (codeindex.enabled)");
            };
            match o.outline(&path).await? {
                Some(outline) => {
                    return Ok(ToolOutput::ok(format!(
                        "{READ_HEADER_PREFIX}{shown}: {} lines, {} bytes{READ_HEADER_OUTLINE}\n{outline}",
                        text.lines().count(),
                        text.len()
                    )));
                }
                None => notes.push("no outline for this language, showing text".into()),
            }
        }
        Ok(ToolOutput::ok(page(
            "read_file",
            &shown,
            note.as_deref(),
            &text,
            &a,
            notes,
            snap.as_deref(),
        )?))
    }
}

/// `read_file` on an image (detected by magic bytes): the picture, fitted
/// and saved under `<resources>/images/<session>` ([`crate::images::tool_output`];
/// a `decoded` format is decoded first, [`crate::images::decoded_output`]).
/// The line selectors are refused rather than ignored; `numbers` is ignored.
async fn read_image(
    shown: &str,
    bytes: Vec<u8>,
    decoded: Option<crate::images::Decodable>,
    a: &ReadFileArgs,
    cx: &ToolCx,
) -> anyhow::Result<ToolOutput> {
    let set: Vec<&str> = [
        ("offset", a.offset.is_some()),
        ("limit", a.limit.is_some()),
        ("tail", a.tail.is_some()),
        ("ranges", a.ranges.is_some()),
        ("outline", a.outline),
    ]
    .into_iter()
    .filter_map(|(n, on)| on.then_some(n))
    .collect();
    anyhow::ensure!(
        set.is_empty(),
        "{shown} is an image: `{}` applies to text; read it without line options to see the picture",
        set.join("`, `")
    );
    let dir = cx.resources.dir("images").join(cx.session.to_string());
    let shown = shown.to_owned();
    tokio::task::spawn_blocking(move || match decoded {
        Some(kind) => crate::images::decoded_output("read_file", &shown, &bytes, kind, &dir),
        None => crate::images::tool_output("read_file", &shown, &bytes, &dir),
    })
    .await?
}

/// Bytes that are not text: a NUL in the first 8 KiB, or more than one in ten
/// of them control bytes other than tab, newline, CR, form feed, backspace and
/// ESC. A UTF-8/UTF-16 byte-order mark means text; empty is text.
pub(crate) fn looks_binary(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(8192)];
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

/// Most bytes of [`BinaryInspector`] text `read_file` returns.
const INSPECT_MAX_TEXT: usize = 32 * 1024;

/// The id of the registered format [`BinaryInspector::format_id`] picks for
/// `path`; `None` without an installed inspector or a match.
async fn registry_format(path: &Path) -> Option<String> {
    let insp = binary_inspector()?;
    let p = path.to_path_buf();
    tokio::task::spawn_blocking(move || insp.format_id(&p))
        .await
        .ok()
        .flatten()
}

/// `read_file` on a binary: the file-format registry's inspect summary when a
/// registered format recognises it ([`BinaryInspector`]), else a type guess
/// (magic bytes), the size, the byte entropy and a hex dump of the first 256
/// bytes — never lossy UTF-8 of the bytes.
async fn read_binary(
    path: &Path,
    shown: &str,
    bytes: &[u8],
    cx: &ToolCx,
) -> anyhow::Result<ToolOutput> {
    let size = platform::fmt::bytes(bytes.len() as u64);
    let mut inspect_err = None;
    if let Some(insp) = binary_inspector() {
        let out_dir = cx
            .resources
            .dir("artifacts")
            .join("formats")
            .join(cx.session.to_string())
            .join("read_file");
        let p = path.to_path_buf();
        match tokio::task::spawn_blocking(move || insp.inspect(&p, &out_dir)).await {
            Ok(Some(Ok((format, mut summary)))) => {
                if summary.len() > INSPECT_MAX_TEXT {
                    let mut end = INSPECT_MAX_TEXT;
                    while !summary.is_char_boundary(end) {
                        end -= 1;
                    }
                    summary.truncate(end);
                    summary.push_str("\n… (cut; call file_inspect for the whole summary)");
                }
                return Ok(ToolOutput::ok(format!(
                    "[read_file {shown}: binary, {size}; {format} — file_inspect summary below; file_query/file_render/file_convert go further]\n{summary}"
                )));
            }
            Ok(Some(Err(e))) => inspect_err = Some(e),
            Ok(None) | Err(_) => {}
        }
    }
    let guess = format_binary_guess(&filetype::identify_bytes(bytes, Some(path)));
    let mut text = format!(
        "[read_file {shown}: binary, {size}; {guess}; entropy {:.2} bits/byte; first {} bytes as hex below]",
        entropy(&bytes[..bytes.len().min(4 << 20)]),
        bytes.len().min(256)
    );
    if let Some(e) = inspect_err {
        text.push_str(&format!("\nfile_inspect recognised it but failed: {e}"));
    }
    text.push('\n');
    text.push_str(&hex_dump(&bytes[..bytes.len().min(256)]));
    Ok(ToolOutput::ok(text))
}

/// A binary that is not a file of its own (a decompressed stream): its type
/// guess, entropy and a hex dump of the first 256 bytes, never lossy UTF-8.
pub(crate) fn binary_head(bytes: &[u8]) -> String {
    let guess = format_binary_guess(&filetype::identify_bytes(bytes, None));
    format!(
        "binary, {}; {guess}; entropy {:.2} bits/byte; first {} bytes as hex:\n{}",
        platform::fmt::bytes(bytes.len() as u64),
        entropy(&bytes[..bytes.len().min(4 << 20)]),
        bytes.len().min(256),
        hex_dump(&bytes[..bytes.len().min(256)])
    )
}

fn format_binary_guess(id: &filetype::FileIdentity) -> String {
    if !id.is_known() {
        return "unknown type".to_owned();
    }
    match id.primary_extension() {
        Some(ext) if !ext.is_empty() => format!("looks like {} (.{})", id.mime, ext),
        _ => format!("looks like {} ({})", id.mime, id.label),
    }
}

/// Shannon entropy of `bytes` in bits per byte (0 for empty).
fn entropy(bytes: &[u8]) -> f64 {
    let mut counts = [0u64; 256];
    for &b in bytes {
        counts[usize::from(b)] += 1;
    }
    let n = bytes.len() as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f64 / n;
            -p * p.log2()
        })
        .sum()
}

/// `xxd`-style dump: offset, 16 hex bytes, printable ASCII.
fn hex_dump(bytes: &[u8]) -> String {
    let mut out = String::new();
    for (i, row) in bytes.chunks(16).enumerate() {
        let hex: Vec<String> = row.iter().map(|b| format!("{b:02x}")).collect();
        let ascii: String = row
            .iter()
            .map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        out.push_str(&format!(
            "{:08x}  {:<47}  |{ascii}|\n",
            i * 16,
            hex.join(" ")
        ));
    }
    out
}

/// Cache root for images extracted by `read_file` / [`text_of`]: prefers the
/// session resource root (the theuth data dir in production), otherwise falls
/// back to [`crate::doc::image_cache_dir`].
fn doc_image_cache_dir(session_root: Option<&Path>) -> PathBuf {
    if let Some(root) = session_root.filter(|p| !p.as_os_str().is_empty()) {
        return root.to_path_buf();
    }
    crate::doc::image_cache_dir()
}

/// `bytes` as text: a detected document or email (PDF, Office, ODF, RTF, EPUB,
/// `.eml`, `.mbox`, `.msg`, encrypted Office) rendered as Markdown with a note
/// saying so — a document that fails to convert is an error the model can act
/// on, never 64 KiB of binary streams; undetected bytes are lossy UTF-8.
pub async fn text_of(bytes: Vec<u8>, shown: &str) -> anyhow::Result<(Option<String>, String)> {
    let cache_dir = doc_image_cache_dir(None);
    let kind = crate::doc::detect(&bytes, Some(Path::new(shown)));
    text_of_detected(bytes, shown, kind, &cache_dir).await
}

pub(crate) async fn text_of_detected(
    bytes: Vec<u8>,
    shown: &str,
    kind: Option<crate::doc::Kind>,
    cache_dir: &Path,
) -> anyhow::Result<(Option<String>, String)> {
    Ok(match kind {
        Some(kind) => {
            let md = crate::doc::to_markdown_with_images(bytes, kind, cache_dir)
                .await
                .map_err(|e| anyhow::anyhow!("{shown}: {e}"))?;
            let note = format!(
                "[{shown}: {kind} rendered as Markdown; offset/limit count Markdown lines]"
            );
            (Some(note), md)
        }
        None => (None, String::from_utf8_lossy(&bytes).into_owned()),
    })
}

/// `read_file`'s page over `text`: the header
/// `[<tool> <shown>: N lines, B bytes; showing lines a–b]`, `note` if any,
/// the selected lines (`cat -n` unless `numbers=false`), and the
/// `[<tool>: N more lines; use offset/limit, tail or ranges]` footer when
/// the read stopped early. Capped at 64 KiB. `a.path`/`a.outline` are not
/// consulted. Shared with `artifact_read` (66 §6.2).
pub fn paginate(
    tool: &str,
    shown: &str,
    note: Option<&str>,
    text: &str,
    a: &ReadFileArgs,
    notes: Vec<String>,
) -> anyhow::Result<String> {
    page(tool, shown, note, text, a, notes, None)
}

/// [`paginate`] with `, @<snap>` after the byte count (193 §2).
fn page(
    tool: &str,
    shown: &str,
    note: Option<&str>,
    text: &str,
    a: &ReadFileArgs,
    mut notes: Vec<String>,
    snap: Option<&str>,
) -> anyhow::Result<String> {
    let all: Vec<&str> = text.lines().collect();
    let total = all.len();
    let mut sel = select(a, shown, total)?;
    sel.notes.append(&mut notes);
    let width = match sel.windows.iter().map(|w| w.1).max() {
        Some(last) if a.numbers => last.checked_ilog10().map_or(1, |d| d as usize + 1),
        _ => 0,
    };
    let mut body = String::new();
    let mut seps = Vec::new();
    let mut long = 0;
    for &(first, end) in &sel.windows {
        if sel.ranged {
            if !body.is_empty() {
                body.push('\n');
            }
            seps.push(body.len());
            body.push_str(&format!("@@ lines {first}–{end} @@"));
        }
        if end >= first {
            if !body.is_empty() {
                body.push('\n');
            }
            long += render(&mut body, &all[first - 1..end], first, width);
        }
    }
    let requested: usize = sel
        .windows
        .iter()
        .map(|&(f, e)| (e + 1).saturating_sub(f))
        .sum();
    let mut count = requested;
    let cut = body.len() > MAX_BYTES;
    if cut {
        let at = body.floor_char_boundary(MAX_BYTES);
        body.truncate(at);
        if body.ends_with('\n') {
            body.pop();
        }
        // The line the cut lands in is shown partially and counts;
        // separator lines do not.
        count = body.matches('\n').count() + 1 - seps.iter().filter(|&&s| s < at).count();
    }
    let mut out = format!("[{tool} {shown}: {total} lines, {} bytes", text.len());
    if let Some(id) = snap {
        out.push_str(&format!(", @{id}"));
    }
    let first = sel.windows.first().map_or(1, |w| w.0);
    let last = first + count - count.min(1);
    if sel.ranged {
        let n = sel.windows.len();
        let s = if n == 1 { "" } else { "s" };
        out.push_str(&format!(
            "{READ_HEADER_SHOWING} {n} range{s}, {count} lines"
        ));
    } else if count == 0 {
        out.push_str(&format!("{READ_HEADER_SHOWING} 0 lines"));
    } else if last < total {
        out.push_str(&format!(
            "{READ_HEADER_SHOWING} lines {first}–{last} of {total}"
        ));
    } else {
        out.push_str(&format!("{READ_HEADER_SHOWING} lines {first}–{last}"));
    }
    for note in &sel.notes {
        out.push_str("; ");
        out.push_str(note);
    }
    if long > 0 {
        out.push_str(&format!("; {long} long lines cut"));
    }
    if cut {
        out.push_str("; cut at 64 KiB — read the rest with offset/limit");
    }
    out.push(']');
    if let Some(note) = note {
        out.push('\n');
        out.push_str(note);
    }
    if !body.is_empty() {
        out.push('\n');
        out.push_str(&body);
    }
    if cut || sel.capped {
        let more = if sel.ranged {
            sel.more + requested - count
        } else {
            total - last
        };
        out.push_str(&format!("\n[{tool}: {more} more lines{TRUNCATED_TAIL}"));
    }
    Ok(out)
}

/// The line windows a read shows, resolved against a file of `total` lines.
#[derive(Debug, Default)]
struct Selection {
    /// 1-based inclusive `(first, last)`; `last < first` is an empty window.
    windows: Vec<(usize, usize)>,
    /// `ranges` mode: every window is preceded by an `@@ lines a–b @@` line.
    ranged: bool,
    /// The default or `limit` line cap stopped the read before what was
    /// asked for: the footer is added.
    capped: bool,
    /// Requested lines the cap dropped (`ranges` only; a plain window
    /// derives it from `total`).
    more: usize,
    /// Header notes, e.g. `range 3 clamped to 1800–1842`.
    notes: Vec<String>,
}

/// Err when two selection options that exclude each other are both set.
fn exclusive(a: &ReadFileArgs) -> anyhow::Result<()> {
    let set = |n: &str| match n {
        "tail" => a.tail.is_some(),
        "offset" => a.offset.is_some(),
        "limit" => a.limit.is_some(),
        "ranges" => a.ranges.is_some(),
        "outline" => a.outline,
        _ => !a.numbers,
    };
    for (x, y) in [
        ("tail", "offset"),
        ("tail", "limit"),
        ("tail", "ranges"),
        ("ranges", "offset"),
        ("outline", "offset"),
        ("outline", "limit"),
        ("outline", "tail"),
        ("outline", "ranges"),
        ("outline", "numbers=false"),
    ] {
        anyhow::ensure!(
            !(set(x) && set(y)),
            "`{x}` cannot be combined with `{y}`; pass one of them"
        );
    }
    Ok(())
}

fn select(a: &ReadFileArgs, shown: &str, total: usize) -> anyhow::Result<Selection> {
    let mut sel = Selection::default();
    exclusive(a)?;
    if let Some(n) = a.tail {
        sel.windows.push((total.saturating_sub(n) + 1, total));
        return Ok(sel);
    }
    if let Some(ranges) = &a.ranges {
        anyhow::ensure!(
            !ranges.is_empty(),
            "`ranges` is empty; pass 1-based inclusive [start, end] pairs"
        );
        sel.ranged = true;
        let mut budget = a.limit.unwrap_or(DEFAULT_LINES);
        for (i, &[start, end]) in ranges.iter().enumerate() {
            let i = i + 1;
            anyhow::ensure!(start >= 1, "range {i} [{start}, {end}]: lines are 1-based");
            anyhow::ensure!(
                end >= start,
                "range {i} [{start}, {end}]: end is before start"
            );
            anyhow::ensure!(
                start <= total,
                "{shown}: range {i} [{start}, {end}] is past the end of the file ({total} lines)"
            );
            let mut end = end;
            if end > total {
                end = total;
                sel.notes
                    .push(format!("range {i} clamped to {start}–{end}"));
            }
            let want = end + 1 - start;
            if want > budget {
                sel.capped = true;
                sel.more += want - budget;
                if budget > 0 {
                    sel.windows.push((start, start + budget - 1));
                }
                budget = 0;
            } else {
                budget -= want;
                sel.windows.push((start, end));
            }
        }
        return Ok(sel);
    }
    let first = a.offset.unwrap_or(1).max(1);
    anyhow::ensure!(
        first <= total.max(1),
        "{shown}: offset {first} is past the end of the file ({total} lines)"
    );
    let end = match a.limit {
        Some(n) => (first - 1).saturating_add(n).min(total),
        None => {
            let end = (first - 1 + DEFAULT_LINES).min(total);
            sel.capped = end < total;
            end
        }
    };
    sel.windows.push((first, end));
    Ok(sel)
}

/// Append `lines` to `out`, numbered from `first` in `cat -n` shape
/// (right-aligned to `width`, one tab, the line verbatim) unless `width`
/// is 0. Lines over [`MAX_LINE_CHARS`] are cut with ` …[+K chars]`;
/// returns how many were.
fn render(out: &mut String, lines: &[&str], first: usize, width: usize) -> usize {
    use std::fmt::Write;
    out.reserve(lines.iter().map(|l| l.len() + width + 2).sum());
    let mut long = 0;
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if width > 0 {
            write!(out, "{:>width$}\t", first + i).unwrap();
        }
        match line.char_indices().nth(MAX_LINE_CHARS) {
            Some((at, _)) => {
                long += 1;
                write!(
                    out,
                    "{} …[+{} chars]",
                    &line[..at],
                    line[at..].chars().count()
                )
                .unwrap();
            }
            None => out.push_str(line),
        }
    }
    long
}

/// Arguments for [`WriteFile`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct WriteFileArgs {
    /// File path, absolute or relative to the session's working directory (no `~`).
    pub path: PathBuf,
    /// Full new content; the file is replaced.
    pub content: String,
}

/// Write (create or replace) a text file atomically, creating parent
/// directories; an overwrite reports a unified diff.
pub struct WriteFile;

#[async_trait::async_trait]
impl Tool for WriteFile {
    const NAME: &'static str = "write_file";
    const RISK: Risk = Risk::Mutating;
    type Args = WriteFileArgs;
    const RETURNS: &'static str = "dict";

    fn description(&self) -> String {
        "Create or overwrite a file with the given content; parent directories are created and the write is atomic. Overwriting an existing text file returns a unified diff of the change; identical content is a no-op. The answer ends with `<path> @<id>`, the file's new snapshot id, which line refs (`path#L<n>-L<m>@<id>`) take without another read_file. Content carrying a read_file truncation marker is refused. Paths are relative to the working directory; `~` is not expanded.".into()
    }

    async fn call(&self, a: WriteFileArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        refuse_read_output(&a.content)?;
        let shown = a.path.display().to_string();
        let path = crate::seat::writable(cx.session, &a.path)?;
        crate::seat::refuse_cell_record(&cx.resources.root, &path)?;
        let existing = match tokio::fs::read(&path).await {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => anyhow::bail!("{shown}: {e}"),
        };
        let bytes = a.content.len();
        let mut diff = crate::edit::Diff::default();
        let (head, replaced) = match &existing {
            Some(old) if old.as_slice() == a.content.as_bytes() => {
                let mut out = ToolOutput::ok(format!("{shown} unchanged ({bytes} bytes)"));
                out.structured = Some(write_structured(&shown, bytes, false, &diff));
                crate::textref::stamp(&mut out, cx.session, &path, &shown, old);
                return Ok(out);
            }
            Some(old) => match std::str::from_utf8(old) {
                Ok(text) => {
                    diff = crate::edit::unified(text, &a.content, &shown);
                    let head = format!(
                        "wrote {bytes} bytes to {shown} (replaced {} bytes, +{} −{} lines)\n{}",
                        old.len(),
                        diff.added,
                        diff.removed,
                        diff.text
                    );
                    (head, true)
                }
                // A binary original has no line diff worth showing.
                Err(_) => (
                    format!(
                        "wrote {bytes} bytes to {shown} (replaced {} non-UTF-8 bytes)",
                        old.len()
                    ),
                    true,
                ),
            },
            None => {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    tokio::fs::create_dir_all(parent)
                        .await
                        .map_err(|e| anyhow::anyhow!("{}: {e}", parent.display()))?;
                }
                // 229 B2: re-check after create_dir_all so newly materialized dirs/symlinks
                // cannot bypass write_root or protected internal state guards.
                let path = crate::seat::writable(cx.session, &a.path)?;
                crate::seat::refuse_internal_state(&cx.resources.root, &path)?;
                (format!("created {shown} ({bytes} bytes)"), false)
            }
        };
        crate::seat::refuse_internal_state(&cx.resources.root, &path)?;
        let prepared = crate::tx::prepare(&cx, Self::NAME, vec![path.clone()]).await;
        crate::edit::write_atomic(&path, a.content.as_bytes()).await?;
        crate::tx::commit(
            prepared,
            vec![(path.clone(), a.content.as_bytes().to_vec())],
        )
        .await;
        let mut out = ToolOutput::ok(head);
        out.structured = Some(write_structured(&shown, bytes, !replaced, &diff));
        crate::textref::stamp(&mut out, cx.session, &path, &shown, a.content.as_bytes());
        Ok(out)
    }
}

fn write_structured(
    path: &str,
    bytes: usize,
    created: bool,
    diff: &crate::edit::Diff,
) -> serde_json::Value {
    serde_json::json!({
        "path": path,
        "bytes": bytes,
        "created": created,
        "added": diff.added,
        "removed": diff.removed,
        "diff": diff.text,
        "truncated": diff.truncated,
    })
}

/// Arguments for [`ListDir`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ListDirArgs {
    /// Directory path, absolute or relative to the session's working directory (no `~`).
    pub path: PathBuf,
}

/// List a directory, one entry per line, directories suffixed with `/`.
pub struct ListDir;

#[async_trait::async_trait]
impl Tool for ListDir {
    const NAME: &'static str = "list_dir";
    const RISK: Risk = Risk::ReadOnly;
    type Args = ListDirArgs;

    fn description(&self) -> String {
        "List a directory: one entry per line, sorted, directories end with `/`. Paths are relative to the working directory; `~` is not expanded.".into()
    }

    async fn call(&self, a: ListDirArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput::ok(
            list_dir(&crate::seat::resolve(cx.session, &a.path)).await?,
        ))
    }
}

async fn list_dir(path: &Path) -> anyhow::Result<String> {
    let mut rd = tokio::fs::read_dir(path)
        .await
        .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    let mut entries = Vec::new();
    while let Some(entry) = rd.next_entry().await? {
        let mut name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type().await.map(|t| t.is_dir()).unwrap_or(false) {
            name.push('/');
        }
        entries.push(name);
    }
    entries.sort();
    Ok(entries.join("\n"))
}

/// Whether `grep` also searches inside documents and archives: `auto` (default) searches text
/// files as plain text plus documents and archives, `only` searches documents and archives only,
/// `off` searches plain text only (documents and archives are skipped as binary).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Documents {
    /// Text files plus documents and archives.
    #[default]
    Auto,
    /// Documents and archives only.
    Only,
    /// Plain text only.
    Off,
}

/// `documents` as an inline string enum (tool schemas carry no `$ref`).
fn documents_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({ "type": "string", "enum": ["auto", "only", "off"] })
}

/// Arguments for [`Grep`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GrepArgs {
    /// Regex to search for (Rust regex syntax).
    pub pattern: String,
    /// File or directory to search; default: the working directory.
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Only search files matching this glob, e.g. `*.rs`.
    #[serde(default)]
    pub glob: Option<String>,
    /// Maximum number of matches to return; default 200.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Search inside documents and archives: `auto` (default: text files plus documents), `only`
    /// (documents and archives only), `off` (plain text only).
    #[serde(default)]
    #[schemars(schema_with = "documents_schema")]
    pub documents: Option<Documents>,
}

/// Search file contents with a regex (12 §10).
pub struct Grep;

#[async_trait::async_trait]
impl Tool for Grep {
    const NAME: &'static str = "grep";
    const RISK: Risk = Risk::ReadOnly;
    type Args = GrepArgs;

    fn description(&self) -> String {
        "Search file contents with a regex. Respects .gitignore, skips hidden and binary files. Returns `path:line: text` per match, sorted by path, up to `limit` (default 200). `path` is a file or directory (default: cwd); `glob` filters files, e.g. `*.rs`. When an ancestor .gitignore would hide `path` itself, the walk ignores ancestor rules and says so in a header line.\n\nDocuments (`documents`, default `auto`; `only` = documents and archives only, `off` = plain text only): also searches inside PDF, Word/Excel/PowerPoint (incl. 97-2003), ODF, RTF, EPUB, email (.eml/.mbox/.msg), Jupyter notebooks and archives (zip, tar.*, 7z, rar, …, nested up to 3 deep), plus, where this build has the file_* readers, spreadsheet cells, SQLite/Access rows, Outlook .pst, calendars/contacts and subtitles (also tracks in mkv/mp4). The location replaces the line number: `report.pdf:page 2, line 5: …`, `deck.pptx:slide 3, line 1: …`, `book.epub:chapter 4, line 9: …`, `inbox.mbox:message 4 \"Subject\", line 7: …`, `nb.ipynb:cell 3, line 2: …`, `book.xlsx:Sheet1!B3: …`, `app.db:table users, row 12: …`, `cal.ics:event 2 \"Standup\", line 1: …`, `movie.srt:00:01:02.500: …`, `movie.mkv:track 3 00:01:02.500: …`; Word/ODF/RTF/.eml keep plain line numbers. Archive members join with `!`: `a.zip!dir/b.tar.gz!c.pdf:page 2, line 1: …` (`glob` filters files on disk, not members). Extracted text is cached, so repeat searches are fast. Files not searched are counted in a last line, e.g. `[skipped: 3 encrypted, 2 too large]`.".into()
    }

    async fn call(&self, a: GrepArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let root = match a.path {
            Some(p) => crate::seat::resolve(cx.session, &p),
            None => crate::seat::cwd(cx.session)?,
        };
        crate::seat::refuse_cell_record(&cx.resources.root, &root)?;
        let limit = a.limit.unwrap_or(GREP_LIMIT).max(1) as usize;
        let data = cx.resources.root.clone();
        let session = cx.session;
        let out = tokio::task::spawn_blocking(move || {
            let q = GrepQuery {
                pattern: &a.pattern,
                glob: a.glob.as_deref(),
                limit,
                documents: a.documents.unwrap_or_default(),
            };
            let docs = crate::docsearch::Extractor::new(
                crate::docsearch::sources(),
                Some(crate::docsearch::cache::Cache::default_dir()),
            );
            grep_run(&root, &data, Some(session), &q, &docs)
        })
        .await??;
        Ok(ToolOutput::ok(out))
    }
}

/// Default match cap for `grep`.
const GREP_LIMIT: u32 = 200;
/// Longest match line echoed back; longer lines are cut with `…`.
const GREP_LINE_CHARS: usize = 400;

/// One `grep` request.
pub(crate) struct GrepQuery<'a> {
    pub pattern: &'a str,
    pub glob: Option<&'a str>,
    pub limit: usize,
    pub documents: Documents,
}

/// Walk `root` in parallel (gitignore, hidden and binary files skipped, cell
/// records under the data dir `data` pruned) and collect `path:line: text`
/// matches for `pattern`, sorted by path then line, up to `limit`. Which
/// matches survive the cap depends on thread timing.
#[cfg(test)]
fn grep(
    root: &Path,
    data: &Path,
    pattern: &str,
    glob: Option<&str>,
    limit: usize,
) -> anyhow::Result<String> {
    let q = GrepQuery {
        pattern,
        glob,
        limit,
        documents: Documents::Auto,
    };
    let docs = crate::docsearch::Extractor::new(Vec::new(), None);
    grep_run(root, data, None, &q, &docs)
}

/// `grep` over `root` with an explicit document extractor: the entry point for tests of the document
/// mode in other crates (`formats-tools` registers its readers on the extractor).
#[cfg(any(test, feature = "test-support"))]
pub fn grep_documents(
    root: &Path,
    pattern: &str,
    documents: Documents,
    docs: &crate::docsearch::Extractor,
) -> anyhow::Result<String> {
    let q = GrepQuery {
        pattern,
        glob: None,
        limit: GREP_LIMIT as usize,
        documents,
    };
    grep_run(root, root, None, &q, docs)
}

/// One hit: shown path, sort order within it, location, line text.
type Hit = (String, u64, String, String);

/// [`GrepQuery`] over `root`; documents (unless [`Documents::Off`]) through `docs`, whose counters
/// tell tests what was extracted and what came from the cache.
pub(crate) fn grep_run(
    root: &Path,
    data: &Path,
    session: Option<runtime::SessionId>,
    q: &GrepQuery<'_>,
    docs: &crate::docsearch::Extractor,
) -> anyhow::Result<String> {
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    use grep_searcher::{BinaryDetection, SearcherBuilder, sinks::UTF8};
    use ignore::WalkState::{Continue, Quit};

    let limit = q.limit;
    let documents = q.documents;
    let matcher = grep_regex::RegexMatcher::new(q.pattern)?;
    let overrides = match q.glob {
        Some(glob) => {
            let mut ov = ignore::overrides::OverrideBuilder::new(root);
            ov.add(glob)?;
            Some(ov.build()?)
        }
        None => None,
    };
    let is_dir = root.is_dir();
    let skip = std::sync::Arc::new(crate::seat::cell_record_filter(data, root));
    let line_text = |text: &str| {
        let text = text.trim_end();
        match text.char_indices().nth(GREP_LINE_CHARS) {
            Some((i, _)) => format!("{}…", &text[..i]),
            None => text.to_owned(),
        }
    };
    // One walk; returns hits, the number of entries yielded below the root,
    // and what document search skipped.
    let walk = |parents: bool| {
        let mut walk = ignore::WalkBuilder::new(root);
        walk.parents(parents).threads(crate::glob::walk_threads());
        if let Some(ov) = &overrides {
            walk.overrides(ov.clone());
        }
        let skip = skip.clone();
        walk.filter_entry(move |e| !skip(e.path()));
        let hits: Mutex<Vec<Hit>> = Mutex::new(Vec::new());
        let skipped: Mutex<BTreeMap<crate::docsearch::Skip, usize>> = Mutex::new(BTreeMap::new());
        let count = AtomicUsize::new(0);
        let visited = AtomicUsize::new(0);
        walk.build_parallel().run(|| {
            let mut searcher = SearcherBuilder::new()
                .line_number(true)
                .binary_detection(BinaryDetection::quit(b'\x00'))
                .build();
            // Extracted text is never binary: no early quit on a stray NUL.
            let mut doc_searcher = SearcherBuilder::new()
                .line_number(true)
                .binary_detection(BinaryDetection::none())
                .build();
            let (matcher, hits, skipped, count, visited, line_text) =
                (&matcher, &hits, &skipped, &count, &visited, &line_text);
            Box::new(move |entry| {
                let Ok(entry) = entry else { return Continue };
                if entry.depth() > 0 {
                    visited.fetch_add(1, Relaxed);
                }
                if count.load(Relaxed) >= limit {
                    return Quit;
                }
                if !entry.file_type().is_some_and(|t| t.is_file()) {
                    return Continue;
                }
                let path = entry.path();
                if let Some(sid) = session
                    && !crate::guard_gate::path_allowed_for_session_with_data_dir(
                        sid,
                        path,
                        Some(data),
                    )
                {
                    return Continue;
                }
                let shown = if is_dir {
                    path.strip_prefix(root).unwrap_or(path)
                } else {
                    path
                };
                let shown = shown.display().to_string();
                if documents != Documents::Off {
                    match docs.claim(path) {
                        Some(claim) => {
                            let got = docs.file(path, claim);
                            {
                                let mut s = skipped.lock().unwrap();
                                for k in &got.skips {
                                    *s.entry(*k).or_default() += 1;
                                }
                            }
                            'docs: for doc in &got.docs {
                                let shown = format!("{shown}{}", doc.suffix);
                                for (ui, unit) in doc.units.iter().enumerate() {
                                    let _ = doc_searcher.search_slice(
                                        matcher,
                                        unit.text.as_bytes(),
                                        UTF8(|line, text| {
                                            let n = count.fetch_add(1, Relaxed);
                                            if n >= limit {
                                                return Ok(false);
                                            }
                                            hits.lock().unwrap().push((
                                                shown.clone(),
                                                ((ui as u64) << 32) | line,
                                                unit.locate(line),
                                                line_text(text),
                                            ));
                                            Ok(n + 1 < limit)
                                        }),
                                    );
                                    if count.load(Relaxed) >= limit {
                                        break 'docs;
                                    }
                                }
                            }
                            return if count.load(Relaxed) >= limit {
                                Quit
                            } else {
                                Continue
                            };
                        }
                        None if documents == Documents::Only => return Continue,
                        None => {}
                    }
                }
                // Read errors on one file (permissions, vanished) skip it, not the search.
                let _ = searcher.search_path(
                    matcher,
                    path,
                    UTF8(|line, text| {
                        let n = count.fetch_add(1, Relaxed);
                        if n >= limit {
                            return Ok(false);
                        }
                        hits.lock().unwrap().push((
                            shown.clone(),
                            line,
                            line.to_string(),
                            line_text(text),
                        ));
                        Ok(n + 1 < limit)
                    }),
                );
                if count.load(Relaxed) >= limit {
                    return Quit;
                }
                Continue
            })
        });
        (
            hits.into_inner().unwrap(),
            visited.into_inner(),
            skipped.into_inner().unwrap(),
        )
    };
    let (mut hits, visited, mut skipped) = walk(true);
    let mut out = Vec::new();
    if is_dir && crate::glob::hidden_by_ancestor(root, visited) {
        let (retry, visited, retry_skipped) = walk(false);
        if visited > 0 {
            hits = retry;
            skipped = retry_skipped;
            out.push(format!(
                "[grep: an ancestor .gitignore hides {}; walked without ancestor ignore rules]",
                root.display()
            ));
        }
    }
    docs.finish();
    let footer = crate::docsearch::skipped_footer(&skipped);
    if hits.is_empty() {
        out.push("no matches".into());
        out.extend(footer);
        return Ok(out.join("\n"));
    }
    // The parallel walker yields in arbitrary order; the tool promises path
    // order (component-wise, as the serial `sort_by_file_path` gave).
    hits.sort_by(|a, b| Path::new(&a.0).cmp(Path::new(&b.0)).then(a.1.cmp(&b.1)));
    let capped = hits.len() >= limit;
    out.extend(
        hits.into_iter()
            .map(|(path, _, loc, text)| format!("{path}:{loc}: {text}")),
    );
    if capped {
        out.push(format!("[… limit {limit} reached]"));
    }
    out.extend(footer);
    Ok(out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(content: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = crate::test_dir("edit");
        let path = dir.path().join("f.txt");
        std::fs::write(&path, content).unwrap();
        (dir, path)
    }

    fn cx() -> ToolCx {
        ToolCx {
            session: crate::SessionId::new(),
            call_id: String::new(),
            quiet: false,
            resources: crate::SessionResources::durable_arc(&std::env::temp_dir()),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        }
    }

    /// 199 D14: a 300 MB file is refused by its size, before a byte is read.
    #[tokio::test]
    async fn read_file_refuses_a_file_over_256_mb() {
        let (_dir, path) = scratch("");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(300_000_000)
            .unwrap();
        let args: ReadFileArgs =
            serde_json::from_value(serde_json::json!({ "path": path })).unwrap();
        let e = Tool::call(&ReadFile, args, cx())
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            e,
            format!(
                "{} is 300000000 bytes; too large to read whole (limit 256 MB). Use shell tools such as head, tail, file or ffprobe.",
                path.display()
            )
        );
    }

    /// 199 D14: a file that grows between the stat and the read is cut at the cap.
    #[tokio::test]
    async fn read_is_cut_at_the_cap_when_the_file_grows() {
        use std::io::Write as _;
        let (_dir, path) = scratch("12345");
        let file = tokio::fs::File::open(&path).await.unwrap();
        let size = file.metadata().await.unwrap().len();
        assert_eq!(size, 5);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"6789")
            .unwrap();
        assert_eq!(read_capped(file, size, 7).await.unwrap(), b"1234567");
        assert_eq!(read_bounded(&path, "f", 100).await.unwrap(), b"123456789");
    }

    async fn read(args: ReadFileArgs) -> String {
        Tool::call(&ReadFile, args, cx()).await.unwrap().content
    }

    fn args(path: &Path, offset: Option<usize>, limit: Option<usize>) -> ReadFileArgs {
        ReadFileArgs {
            path: path.to_owned(),
            offset,
            limit,
            tail: None,
            ranges: None,
            numbers: true,
            outline: false,
        }
    }

    /// The header of a plain text read of `p`, `, @<id>` from its bytes (193 §2).
    fn header(p: &Path, total_lines: usize, bytes: usize, rest: &str) -> String {
        let id = crate::textref::snapshot_id(&std::fs::read(p).unwrap());
        format!(
            "{READ_HEADER_PREFIX}{}: {total_lines} lines, {bytes} bytes, @{id}{READ_HEADER_SHOWING} {rest}]",
            p.display()
        )
    }

    #[tokio::test]
    async fn read_numbers_lines_cat_n_style_under_an_exact_header() {
        let text: String = (1..=12).map(|i| format!("l{i}\n")).collect();
        let (_g, p) = scratch(&text);
        let out = read(args(&p, None, None)).await;
        let mut want = header(&p, 12, text.len(), "lines 1–12");
        for i in 1..=12 {
            want.push_str(&format!("\n{i:>2}\tl{i}"));
        }
        assert_eq!(out, want);
        // Width follows the largest number shown, not the file's.
        let out = read(args(&p, Some(8), Some(2))).await;
        assert_eq!(
            out,
            format!(
                "{}\n8\tl8\n9\tl9",
                header(&p, 12, text.len(), "lines 8–9 of 12")
            )
        );
        // Empty lines keep their number; a limit past EOF clamps.
        let (_g, p) = scratch("a\n\nc");
        let out = read(args(&p, Some(2), Some(50))).await;
        assert_eq!(out, format!("{}\n2\t\n3\tc", header(&p, 3, 4, "lines 2–3")));
    }

    /// 140 F4E: a seated session's relative paths resolve under its working
    /// directory and its writes stay inside its write root; reads outside pass.
    #[tokio::test]
    async fn seated_session_resolves_relative_paths_and_confines_writes() {
        // Drop guard (141 R4): the scratch dir goes when the test ends, pass or fail.
        let scratch = crate::test_dir("seat-fs");
        let dir = scratch.path().to_path_buf();
        let wt = dir.join("worktree");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join("a.txt"), "in\n").unwrap();
        let elsewhere = dir.join("elsewhere.txt");
        std::fs::write(&elsewhere, "out\n").unwrap();
        let cx = cx();
        let s = cx.session;
        let outside_rel = PathBuf::from("../elsewhere.txt");

        // Unseated: relative paths follow the process cwd, so `a.txt` is not found.
        assert!(
            Tool::call(&ReadFile, args(Path::new("a.txt"), None, None), cx.clone())
                .await
                .is_err()
        );

        crate::seat::set_cwd(s, Some(wt.clone()));
        crate::seat::set_write_root(s, Some(wt.clone()));
        let out = Tool::call(&ReadFile, args(Path::new("a.txt"), None, None), cx.clone())
            .await
            .unwrap()
            .content;
        assert!(out.ends_with("\n1\tin"), "{out}");
        let out = Tool::call(&ListDir, ListDirArgs { path: ".".into() }, cx.clone())
            .await
            .unwrap()
            .content;
        assert_eq!(out, "a.txt");
        // A read outside the root is allowed.
        let out = Tool::call(&ReadFile, args(&outside_rel, None, None), cx.clone())
            .await
            .unwrap()
            .content;
        assert!(out.ends_with("\n1\tout"), "{out}");
        // A relative write lands in the worktree; one outside is refused by name.
        Tool::call(
            &WriteFile,
            WriteFileArgs {
                path: "sub/new.txt".into(),
                content: "new\n".into(),
            },
            cx.clone(),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(wt.join("sub/new.txt")).unwrap(),
            "new\n"
        );
        let err = Tool::call(
            &WriteFile,
            WriteFileArgs {
                path: outside_rel.clone(),
                content: "x".into(),
            },
            cx.clone(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("outside this session's write root"), "{err}");
        assert!(err.contains(&wt.display().to_string()), "{err}");
        let err = Tool::call(
            &crate::edit::Edit,
            crate::edit::EditArgs {
                path: elsewhere.clone(),
                old: Some("out".into()),
                range: None,
                new: Some("x".into()),
                edits: None,
                all: false,
            },
            cx.clone(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("outside this session's write root"), "{err}");
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "out\n");
        crate::seat::forget(s);
    }

    #[tokio::test]
    async fn read_numbers_false_gives_raw_text_with_header() {
        let (_g, p) = scratch("a\n\nc\n");
        let mut a = args(&p, None, None);
        a.numbers = false;
        assert_eq!(
            read(a).await,
            format!("{}\na\n\nc", header(&p, 3, 5, "lines 1–3"))
        );
    }

    #[tokio::test]
    async fn read_empty_file_and_offset_past_eof() {
        let (_g, p) = scratch("");
        assert_eq!(
            read(args(&p, None, None)).await,
            header(&p, 0, 0, "0 lines")
        );
        let (_g, p) = scratch("a\nb\n");
        let err = Tool::call(&ReadFile, args(&p, Some(3), None), cx())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.ends_with("offset 3 is past the end of the file (2 lines)"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn read_over_cap_is_marked_at_both_ends_with_exact_counts() {
        // 1000 lines × 70 bytes = 70 000 bytes; raw, the cap falls mid-line
        // 937 (65536 / 70 = 936.2); numbered (+5 bytes a line) mid-line 874.
        let line = format!("{}\n", "x".repeat(69));
        let (_g, p) = scratch(&line.repeat(1000));
        let mut a = args(&p, None, None);
        a.numbers = false;
        let out = read(a).await;
        let head = out.lines().next().unwrap();
        let footer = |more: usize| format!("\n[read_file: {more} more lines{TRUNCATED_TAIL}");
        assert_eq!(
            head,
            header(
                &p,
                1000,
                70000,
                "lines 1–937 of 1000; cut at 64 KiB — read the rest with offset/limit"
            )
        );
        assert!(out.ends_with(&footer(63)), "{}", &out[out.len() - 80..]);
        let body = &out[head.len() + 1..out.len() - footer(63).len()];
        assert_eq!(body.len(), MAX_BYTES);
        assert_eq!(body, &line.repeat(1000)[..MAX_BYTES]);

        let out = read(args(&p, None, None)).await;
        let head = out.lines().next().unwrap();
        assert_eq!(
            head,
            header(
                &p,
                1000,
                70000,
                "lines 1–874 of 1000; cut at 64 KiB — read the rest with offset/limit"
            )
        );
        assert!(out.ends_with(&footer(126)), "{}", &out[out.len() - 80..]);
        let body = &out[head.len() + 1..out.len() - footer(126).len()];
        assert_eq!(body.len(), MAX_BYTES);
        assert!(body.starts_with(&format!("   1\t{}\n   2\t", "x".repeat(69))));
    }

    #[tokio::test]
    async fn read_defaults_to_2000_lines_with_a_footer() {
        let text: String = (1..=2500).map(|i| format!("{i}\n")).collect();
        let (_g, p) = scratch(&text);
        let out = read(args(&p, None, None)).await;
        let mut want = header(&p, 2500, text.len(), "lines 1–2000 of 2500");
        for i in 1..=2000 {
            want.push_str(&format!("\n{i:>4}\t{i}"));
        }
        want.push_str(&format!("\n[read_file: 500 more lines{TRUNCATED_TAIL}"));
        assert_eq!(out, want);
        // An explicit limit is the model's choice: no footer.
        let out = read(args(&p, Some(2400), Some(50))).await;
        assert!(out.starts_with(&header(&p, 2500, text.len(), "lines 2400–2449 of 2500")));
        assert!(out.ends_with("\n2449\t2449"), "{}", &out[out.len() - 40..]);
        // Offset without limit: the window starts there and may reach EOF.
        let out = read(args(&p, Some(2400), None)).await;
        assert!(out.starts_with(&header(&p, 2500, text.len(), "lines 2400–2500")));
        assert!(out.ends_with("\n2500\t2500"), "{}", &out[out.len() - 40..]);
    }

    #[tokio::test]
    async fn read_cuts_long_lines_at_a_char_boundary() {
        let long = format!("{}é{}", "a".repeat(1999), "b".repeat(10));
        let text = format!("short\n{long}\n{long}\n");
        let (_g, p) = scratch(&text);
        let out = read(args(&p, None, None)).await;
        assert_eq!(
            out,
            format!(
                "{}\n1\tshort\n2\t{cut}\n3\t{cut}",
                header(&p, 3, text.len(), "lines 1–3; 2 long lines cut"),
                cut = format!("{}é …[+10 chars]", "a".repeat(1999)),
            )
        );
        let (_g, p) = scratch(&"a".repeat(2000));
        assert!(!read(args(&p, None, None)).await.contains("…["));
    }

    #[tokio::test]
    async fn read_tail_shows_the_last_lines_with_real_numbers() {
        let text: String = (1..=120).map(|i| format!("l{i}\n")).collect();
        let (_g, p) = scratch(&text);
        let mut a = args(&p, None, None);
        a.tail = Some(3);
        assert_eq!(
            read(a).await,
            format!(
                "{}\n118\tl118\n119\tl119\n120\tl120",
                header(&p, 120, text.len(), "lines 118–120")
            )
        );
        // More than the file has: the whole file, no footer.
        let mut a = args(&p, None, None);
        a.tail = Some(500);
        let out = read(a).await;
        assert!(out.starts_with(&header(&p, 120, text.len(), "lines 1–120")));
        assert!(out.ends_with("\n120\tl120"));
        for (offset, limit, conflict) in [(Some(2), None, "offset"), (None, Some(2), "limit")] {
            let mut a = args(&p, offset, limit);
            a.tail = Some(3);
            let err = Tool::call(&ReadFile, a, cx())
                .await
                .unwrap_err()
                .to_string();
            assert_eq!(
                err,
                format!("`tail` cannot be combined with `{conflict}`; pass one of them")
            );
        }
    }

    struct FakeOutliner;

    #[async_trait::async_trait]
    impl Outliner for FakeOutliner {
        async fn outline(&self, path: &Path) -> anyhow::Result<Option<String>> {
            Ok((path.extension().is_some_and(|e| e == "rs"))
                .then(|| format!("outline of {}", path.display())))
        }
    }

    // The hook is process-global, so every outline expectation lives in
    // this one test: the unregistered error first, then Some/None.
    #[tokio::test]
    async fn read_outline_uses_the_registered_hook() {
        let guard = crate::test_dir("outline");
        let dir = guard.path().to_path_buf();
        let rs = dir.join("a.rs");
        std::fs::write(&rs, "fn a() {}\nfn b() {}\n").unwrap();
        let outline = |p: &Path| {
            let mut a = args(p, None, None);
            a.outline = true;
            a
        };
        assert_eq!(
            read_err(outline(&rs)).await,
            "outline needs the codeindex plugin (codeindex.enabled)"
        );
        assert!(set_outliner(Arc::new(FakeOutliner)));
        assert!(!set_outliner(Arc::new(FakeOutliner)));
        let out = read(outline(&rs)).await;
        assert_eq!(
            out,
            format!(
                "{READ_HEADER_PREFIX}{}: 2 lines, 20 bytes{READ_HEADER_OUTLINE}\noutline of {}",
                rs.display(),
                rs.display()
            )
        );
        assert!(refuse_read_output(&out).is_err());
        let txt = dir.join("a.txt");
        std::fs::write(&txt, "plain\n").unwrap();
        assert_eq!(
            read(outline(&txt)).await,
            format!(
                "{}\n1\tplain",
                header(
                    &txt,
                    1,
                    6,
                    "lines 1–1; no outline for this language, showing text"
                )
            )
        );
        for (field, conflict) in [("offset", "offset"), ("numbers", "numbers=false")] {
            let mut a = outline(&rs);
            match field {
                "offset" => a.offset = Some(1),
                _ => a.numbers = false,
            }
            assert_eq!(
                read_err(a).await,
                format!("`outline` cannot be combined with `{conflict}`; pass one of them")
            );
        }
    }

    async fn read_err(a: ReadFileArgs) -> String {
        Tool::call(&ReadFile, a, cx())
            .await
            .unwrap_err()
            .to_string()
    }

    /// An image is detected by its bytes (whatever the name), comes back as a
    /// picture under a one-line header, is downscaled past `MAX_EDGE`, and
    /// refuses line selectors; a corrupt one is an error, never bytes.
    #[tokio::test]
    async fn read_image_attaches_a_fitted_picture() {
        use crate::images::tests::encoded;
        use image::ImageFormat;
        let dir = crate::test_dir("read-image");
        let small = encoded(ImageFormat::Png, 4, 3, 7);
        let p = dir.path().join("small.png");
        std::fs::write(&p, &small).unwrap();
        let out = Tool::call(&ReadFile, args(&p, None, None), cx())
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(
            out.content,
            format!(
                "[read_file {}: image/png 4\u{d7}3, {}]",
                p.display(),
                platform::fmt::bytes(small.len() as u64)
            )
        );
        assert_eq!(out.files.len(), 1);
        assert_eq!(
            std::fs::read(&out.files[0]).unwrap(),
            small,
            "fits: sent as is"
        );

        // A JPEG named `.txt`, wider than MAX_EDGE: detected, scaled, still JPEG.
        let p = dir.path().join("photo.txt");
        std::fs::write(&p, encoded(ImageFormat::Jpeg, 3136, 100, 9)).unwrap();
        let out = Tool::call(&ReadFile, args(&p, None, None), cx())
            .await
            .unwrap();
        let header = format!("[read_file {}: image/jpeg 3136\u{d7}100, ", p.display());
        assert!(out.content.starts_with(&header), "{}", out.content);
        assert!(
            out.content.ends_with("; scaled to 1568\u{d7}50]"),
            "{}",
            out.content
        );
        assert_eq!(out.files[0].extension().unwrap(), "jpg");
        assert_eq!(image::image_dimensions(&out.files[0]).unwrap(), (1568, 50));

        // Line selectors are refused, all named.
        let mut a = args(&p, Some(2), None);
        a.outline = true;
        assert_eq!(
            read_err(a).await,
            format!(
                "{} is an image: `offset`, `outline` applies to text; read it without line options to see the picture",
                p.display()
            )
        );

        // PNG magic, garbage after it: a text error.
        let p = dir.path().join("broken.png");
        std::fs::write(&p, &small[..small.len() / 2]).unwrap();
        let e = read_err(args(&p, None, None)).await;
        assert!(e.contains("invalid image/png"), "{e}");

        // A known format no provider takes: one line, never mojibake.
        let p = dir.path().join("old.bmp");
        let bmp = [
            b"BM".as_slice(),
            &[0x46, 0, 0, 0, 0, 0, 0, 0, 0x36, 0, 0, 0, 40, 0],
        ]
        .concat();
        std::fs::write(&p, bmp).unwrap();
        assert_eq!(
            read_err(args(&p, None, None)).await,
            format!(
                "{}: BMP images aren't supported (png, jpeg, gif, webp are); convert it to PNG and read that",
                p.display()
            )
        );
    }

    /// A raster no provider takes (here a 16-bit TIFF named `.dat`, and a BMP)
    /// is decoded by its bytes and attached as a PNG under a header naming the
    /// source; line selectors are refused as for any image.
    #[tokio::test]
    async fn read_foreign_raster_is_decoded_to_a_png_picture() {
        use image::{DynamicImage, ImageBuffer, ImageFormat, Rgb};
        let dir = crate::test_dir("read-foreign");
        let img: ImageBuffer<Rgb<u16>, Vec<u16>> = ImageBuffer::from_fn(64, 48, |x, y| {
            Rgb([x as u16 * 1000, y as u16 * 1300, 40_000])
        });
        let mut tif = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgb16(img)
            .write_to(&mut tif, ImageFormat::Tiff)
            .unwrap();
        let p = dir.path().join("scan.dat");
        std::fs::write(&p, tif.get_ref()).unwrap();
        let out = Tool::call(&ReadFile, args(&p, None, None), cx())
            .await
            .unwrap();
        assert!(
            out.content.starts_with(&format!(
                "[read_file {}: image/tiff 64\u{d7}48, ",
                p.display()
            )),
            "{}",
            out.content
        );
        assert!(
            out.content
                .contains("16-bit reduced to 8; shown as image/png]"),
            "{}",
            out.content
        );
        assert_eq!(image::image_dimensions(&out.files[0]).unwrap(), (64, 48));

        let p = dir.path().join("icon.bmp");
        std::fs::write(
            &p,
            crate::images::tests::encoded(ImageFormat::Bmp, 5, 4, 200),
        )
        .unwrap();
        let out = Tool::call(&ReadFile, args(&p, None, None), cx())
            .await
            .unwrap();
        assert!(
            out.content.contains("image/bmp 5\u{d7}4"),
            "{}",
            out.content
        );
        let png = image::open(&out.files[0]).unwrap().to_rgb8();
        assert_eq!(png.get_pixel(2, 2).0, [200, 0, 0]);

        let e = read_err(args(&p, Some(1), None)).await;
        assert!(e.contains("is an image: `offset`"), "{e}");
    }

    /// A binary nothing recognises is a type guess, entropy and a hex head,
    /// never lossy UTF-8; text with a stray control byte is still text.
    #[tokio::test]
    async fn read_unknown_binary_is_a_hex_head() {
        let dir = crate::test_dir("read-binary");
        let p = dir.path().join("blob.bin");
        let mut bytes = b"\x7fXYZ\0\0\x01\x02".to_vec();
        bytes.extend((0..2000u32).map(|i| (i * 7 % 251) as u8));
        std::fs::write(&p, &bytes).unwrap();
        let out = Tool::call(&ReadFile, args(&p, None, None), cx())
            .await
            .unwrap();
        let first = out.content.lines().next().unwrap();
        assert!(
            first.starts_with(&format!("[read_file {}: binary, ", p.display())),
            "{first}"
        );
        assert!(first.contains("unknown type; entropy "), "{first}");
        assert!(first.ends_with("first 256 bytes as hex below]"), "{first}");
        assert_eq!(
            out.content.lines().nth(1).unwrap(),
            "00000000  7f 58 59 5a 00 00 01 02 00 07 0e 15 1c 23 2a 31  |.XYZ.........#*1|"
        );
        assert_eq!(out.content.lines().count(), 1 + 16);
        assert!(!out.content.contains('\u{fffd}'));

        // A zip: guessed by its magic bytes.
        let p = dir.path().join("a.data");
        std::fs::write(
            &p,
            b"PK\x03\x04\x14\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
        )
        .unwrap();
        let out = Tool::call(&ReadFile, args(&p, None, None), cx())
            .await
            .unwrap();
        assert!(
            out.content.contains("looks like application/zip (.zip)"),
            "{}",
            out.content
        );

        assert!(!looks_binary(b"plain text\twith a tab\r\n"));
        assert!(!looks_binary(b""));
        assert!(!looks_binary("caf\u{e9} \x1b[1mbold\x1b[0m".as_bytes()));
        assert!(looks_binary(b"\x01\x02\x03\x04\x05abc"));
    }

    /// An svgz reads as its SVG source under a note, like a plain `.svg`.
    #[tokio::test]
    async fn read_svgz_is_the_decompressed_svg_source() {
        use std::io::Write as _;
        let dir = crate::test_dir("read-svgz");
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"4\"/>\n";
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(svg.as_bytes()).unwrap();
        let p = dir.path().join("logo.svgz");
        std::fs::write(&p, gz.finish().unwrap()).unwrap();
        let out = read(args(&p, None, None)).await;
        assert!(out.contains("gzip-compressed SVG"), "{out}");
        assert!(out.contains("<svg xmlns"), "{out}");
    }

    /// A HEIC (detected by its bytes, here under a `.bin` name) is decoded to
    /// a picture whose header names the source format, size and decoder.
    #[tokio::test]
    async fn read_heic_decodes_to_a_picture() {
        let heic = include_bytes!("../../photocodecs/tests/fixtures/grid-1100x700.heic");
        let dir = crate::test_dir("read-heic");
        let p = dir.path().join("photo.bin");
        std::fs::write(&p, heic).unwrap();
        let out = Tool::call(&ReadFile, args(&p, None, None), cx())
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let header = format!("[read_file {}: image/heic 1100\u{d7}700, ", p.display());
        assert!(out.content.starts_with(&header), "{}", out.content);
        assert!(out.content.contains("; decoded by "), "{}", out.content);
        assert_eq!(image::image_dimensions(&out.files[0]).unwrap(), (1100, 700));
    }

    /// A modern codec (here JPEG XL and a PSD named `.bin`) is detected by its
    /// bytes, decoded to a PNG picture, and the header gains a line naming the
    /// source codec; a corrupt one is a one-line error, never bytes.
    #[tokio::test]
    async fn read_modern_codec_attaches_a_decoded_png() {
        let dir = crate::test_dir("read-modern-codec");
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../imagecodecs-modern/tests/fixtures");
        let jxl = std::fs::read(fixtures.join("grad.jxl")).unwrap();
        let p = dir.path().join("grad.jxl");
        std::fs::write(&p, &jxl).unwrap();
        let out = Tool::call(&ReadFile, args(&p, None, None), cx())
            .await
            .unwrap();
        let header = format!("[read_file {}: image/png 64\u{d7}48, ", p.display());
        assert!(out.content.starts_with(&header), "{}", out.content);
        assert!(
            out.content.ends_with(&format!(
                "\n[decoded from JPEG XL ({})]",
                platform::fmt::bytes(jxl.len() as u64)
            )),
            "{}",
            out.content
        );
        assert_eq!(image::image_dimensions(&out.files[0]).unwrap(), (64, 48));

        let p = dir.path().join("layers.bin");
        std::fs::copy(fixtures.join("grad-layers.psd"), &p).unwrap();
        let out = Tool::call(&ReadFile, args(&p, None, None), cx())
            .await
            .unwrap();
        assert!(
            out.content.contains("[decoded from PSD (")
                && out.content.contains("stored composite of 2 layers"),
            "{}",
            out.content
        );

        let p = dir.path().join("broken.jxl");
        std::fs::write(&p, &jxl[..jxl.len() / 3]).unwrap();
        let e = read_err(args(&p, None, None)).await;
        assert!(
            e.starts_with(&format!("{}: JPEG XL image: ", p.display())),
            "{e}"
        );
    }

    #[tokio::test]
    async fn read_ranges_emit_separators_in_the_order_given() {
        let text: String = (1..=120).map(|i| format!("l{i}\n")).collect();
        let (_g, p) = scratch(&text);
        let mut a = args(&p, None, None);
        a.ranges = Some(vec![[100, 101], [5, 6], [100, 100]]);
        assert_eq!(
            read(a).await,
            format!(
                "{}\n@@ lines 100–101 @@\n100\tl100\n101\tl101\n@@ lines 5–6 @@\n  5\tl5\n  6\tl6\n@@ lines 100–100 @@\n100\tl100",
                header(&p, 120, text.len(), "3 ranges, 5 lines")
            )
        );
        // Past EOF clamps with a note; entirely past EOF is an error.
        let mut a = args(&p, None, None);
        a.ranges = Some(vec![[1, 1], [118, 500]]);
        assert_eq!(
            read(a).await,
            format!(
                "{}\n@@ lines 1–1 @@\n  1\tl1\n@@ lines 118–120 @@\n118\tl118\n119\tl119\n120\tl120",
                header(
                    &p,
                    120,
                    text.len(),
                    "2 ranges, 4 lines; range 2 clamped to 118–120"
                )
            )
        );
        let past = format!(
            "{}: range 2 [121, 130] is past the end of the file (120 lines)",
            p.display()
        );
        for (ranges, msg) in [
            (vec![[1, 1], [121, 130]], past.as_str()),
            (vec![[0, 3]], "range 1 [0, 3]: lines are 1-based"),
            (vec![[7, 3]], "range 1 [7, 3]: end is before start"),
            (
                vec![],
                "`ranges` is empty; pass 1-based inclusive [start, end] pairs",
            ),
        ] {
            let mut a = args(&p, None, None);
            a.ranges = Some(ranges);
            assert_eq!(read_err(a).await, msg);
        }
        for (offset, tail, conflict) in [
            (Some(1), None, ("ranges", "offset")),
            (None, Some(1), ("tail", "ranges")),
        ] {
            let mut a = args(&p, offset, None);
            a.tail = tail;
            a.ranges = Some(vec![[1, 2]]);
            assert_eq!(
                read_err(a).await,
                format!(
                    "`{}` cannot be combined with `{}`; pass one of them",
                    conflict.0, conflict.1
                )
            );
        }
    }

    #[tokio::test]
    async fn read_ranges_share_the_line_limit() {
        let text: String = (1..=120).map(|i| format!("l{i}\n")).collect();
        let (_g, p) = scratch(&text);
        let mut a = args(&p, None, Some(3));
        a.ranges = Some(vec![[10, 11], [50, 60], [70, 70]]);
        assert_eq!(
            read(a).await,
            format!(
                "{}\n@@ lines 10–11 @@\n10\tl10\n11\tl11\n@@ lines 50–50 @@\n50\tl50\n[read_file: 11 more lines{TRUNCATED_TAIL}",
                header(&p, 120, text.len(), "2 ranges, 3 lines")
            )
        );
        // The default window applies across ranges too.
        let text: String = (1..=2500).map(|i| format!("{i}\n")).collect();
        let (_g, p) = scratch(&text);
        let mut a = args(&p, None, None);
        a.ranges = Some(vec![[1, 1500], [2000, 2500]]);
        let out = read(a).await;
        assert!(out.starts_with(&header(&p, 2500, text.len(), "2 ranges, 2000 lines")));
        assert!(out.contains("\n@@ lines 2000–2499 @@\n"));
        assert!(out.ends_with(&format!(
            "\n2499\t2499\n[read_file: 1 more lines{TRUNCATED_TAIL}"
        )));
    }

    #[tokio::test]
    async fn read_window_under_cap_has_no_markers() {
        let line = format!("{}\n", "x".repeat(69));
        let (_g, p) = scratch(&line.repeat(1000));
        let mut a = args(&p, Some(2), Some(3));
        a.numbers = false;
        let out = read(a).await;
        assert_eq!(
            out,
            format!(
                "{}\n{}",
                header(&p, 1000, 70000, "lines 2–4 of 1000"),
                line.repeat(3).trim_end()
            )
        );
        let all = read(args(&p, Some(1), Some(1000))).await;
        assert!(all.contains("; cut at 64 KiB") && all.ends_with(TRUNCATED_TAIL));
    }

    #[tokio::test]
    async fn guard_refuses_pasted_header_but_not_tsv_numbers() {
        let (_g, p) = scratch("x");
        let pasted = format!("{}\n1\tfoo\n2\tbar", header(&p, 2, 8, "lines 1–2"));
        let err = write(&p, &pasted).await.unwrap_err().to_string();
        assert_eq!(
            err,
            "refusing to write: content looks like read_file output (header/line numbers); write the file's real text"
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "x");
        write(&p, "1\tfoo\n2\tbar\n").await.unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "1\tfoo\n2\tbar\n");
        // A header mid-file (e.g. quoted in prose) is still refused; the
        // prefix without the range clause is not.
        assert!(refuse_read_output(&format!("doc\n{pasted}")).is_err());
        assert!(refuse_read_output(&format!("{READ_HEADER_PREFIX}notes]\nbody")).is_ok());
    }

    #[tokio::test]
    async fn write_refuses_truncation_markers() {
        let (_g, p) = scratch("keep me");
        for content in [
            format!("{TRUNCATED_HEAD_PREFIX}0–1 of 2]\nbody"),
            format!("body\n{TRUNCATED_TAIL}"),
        ] {
            let a = WriteFileArgs {
                path: p.clone(),
                content: content.clone(),
            };
            let err = Tool::call(&WriteFile, a, cx())
                .await
                .unwrap_err()
                .to_string();
            assert!(err.starts_with("refusing to write:"), "{err}");
            assert_eq!(std::fs::read_to_string(&p).unwrap(), "keep me");
        }
        let a = WriteFileArgs {
            path: p.clone(),
            content: "plain".into(),
        };
        Tool::call(&WriteFile, a, cx()).await.unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "plain");
    }

    async fn write(path: &Path, content: &str) -> anyhow::Result<ToolOutput> {
        let a = WriteFileArgs {
            path: path.to_owned(),
            content: content.into(),
        };
        Tool::call(&WriteFile, a, cx()).await
    }

    fn no_tmp_left(path: &Path) -> bool {
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        !std::fs::read_dir(path.parent().unwrap()).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_str()
                .unwrap()
                .starts_with(&format!("{name}.tmp-"))
        })
    }

    #[tokio::test]
    async fn write_creates_with_parents() {
        let guard = crate::test_dir("write");
        let dir = guard.path().to_path_buf();
        let p = dir.join("a/b/new.txt");
        let out = write(&p, "hello\n").await.unwrap();
        let id = crate::textref::snapshot_id(b"hello\n");
        assert_eq!(
            out.content,
            format!("created {0} (6 bytes)\n{0} @{id}", p.display())
        );
        let s = out.structured.unwrap();
        assert_eq!(
            (s["created"].as_bool(), s["bytes"].as_u64()),
            (Some(true), Some(6))
        );
        assert_eq!(s["diff"], "");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "hello\n");
        assert!(no_tmp_left(&p));
    }

    #[tokio::test]
    async fn write_overwrite_reports_diff_and_identical_is_a_no_op() {
        let (_g, p) = scratch("one\ntwo\n");
        let out = write(&p, "one\n2\nthree\n").await.unwrap();
        let shown = p.display().to_string();
        let id = crate::textref::snapshot_id(b"one\n2\nthree\n");
        assert_eq!(
            out.content,
            format!(
                "wrote 12 bytes to {shown} (replaced 8 bytes, +2 −1 lines)\n--- a/{shown}\n+++ b/{shown}\n@@ -1,2 +1,3 @@\n one\n-two\n+2\n+three\n{shown} @{id}"
            )
        );
        let s = out.structured.unwrap();
        assert_eq!(s["created"], false);
        assert_eq!(
            (s["added"].as_u64(), s["removed"].as_u64()),
            (Some(2), Some(1))
        );
        let before = std::fs::metadata(&p).unwrap().modified().unwrap();
        let out = write(&p, "one\n2\nthree\n").await.unwrap();
        assert_eq!(
            out.content,
            format!("{shown} unchanged (12 bytes)\n{shown} @{id}")
        );
        assert_eq!(std::fs::metadata(&p).unwrap().modified().unwrap(), before);
        assert!(no_tmp_left(&p));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn write_preserves_permissions_and_leaves_no_tmp_on_error() {
        use std::os::unix::fs::PermissionsExt;
        let (_g, p) = scratch("#!/bin/sh\n");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        write(&p, "#!/bin/sh\necho\n").await.unwrap();
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let guard = crate::test_dir("write-ro");
        let dir = guard.path().to_path_buf();
        let p = dir.join("f.txt");
        std::fs::write(&p, "old").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let err = write(&p, "new").await.unwrap_err().to_string();
        assert!(err.contains(".tmp-"), "{err}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "old");
        assert!(no_tmp_left(&p));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// Temp tree with a `.git` marker so `.gitignore` files are honoured.
    fn grep_tree(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let guard = crate::test_dir("grep");
        let root = guard.path().to_path_buf();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        for (f, content) in files {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, content).unwrap();
        }
        (guard, root)
    }

    #[test]
    fn grep_sorts_by_path_then_line_and_marks_the_cap() {
        let (_g, root) = grep_tree(&[
            ("b/z.rs", "hit\nmiss\nhit\n"),
            ("a.rs", "hit\n"),
            ("b/y.rs", "hit\n"),
        ]);
        let out = grep(&root, &root, "hit", None, 200).unwrap();
        assert_eq!(
            out,
            "a.rs:1: hit\nb/y.rs:1: hit\nb/z.rs:1: hit\nb/z.rs:3: hit"
        );
        let out = grep(&root, &root, "hit", Some("*.rs"), 2).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3, "{out}");
        assert_eq!(lines[2], "[… limit 2 reached]");
        assert!(lines[0] < lines[1], "{out}");
        assert_eq!(
            grep(&root, &root, "nothing_here", None, 200).unwrap(),
            "no matches"
        );
    }

    #[test]
    fn grep_bypasses_an_ancestor_gitignore_that_hides_the_root() {
        let (_g, outer) = grep_tree(&[(".gitignore", "*\n"), ("inner/a.rs", "needle\n")]);
        let inner = outer.join("inner");
        let out = grep(&inner, &outer, "needle", None, 200).unwrap();
        assert_eq!(
            out,
            format!(
                "[grep: an ancestor .gitignore hides {}; walked without ancestor ignore rules]\na.rs:1: needle",
                inner.display()
            )
        );
        // The root's own .gitignore is not an ancestor rule: plain no-match.
        assert_eq!(
            grep(&outer, &outer, "needle", None, 200).unwrap(),
            "no matches"
        );
    }

    /// 171F B24: a user cell's run record (under `<data>/cells/`, or a kernel
    /// job's log) is refused to the file tools, through `..` and symlinks;
    /// the rest of the data dir is not.
    #[tokio::test]
    async fn cell_records_are_refused_to_the_file_tools() {
        let guard = crate::test_dir("cell-records");
        let data = guard.path().to_path_buf();
        let run = data.join("cells/runs/r_1");
        let jobs = data.join("jobs/s1");
        for d in [&run, &jobs, &data.join("briefs")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(run.join("out.txt"), "SECRET\n").unwrap();
        std::fs::write(jobs.join("j1.cell.log"), "SECRET\n").unwrap();
        std::fs::write(jobs.join("j2.log"), "agent SECRET\n").unwrap();
        std::fs::write(data.join("briefs/x.md"), "brief SECRET\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(run.join("out.txt"), data.join("briefs/link.txt")).unwrap();
        let mut cx = cx();
        cx.resources = crate::SessionResources::durable_arc(&data);
        let refused = |r: anyhow::Result<ToolOutput>| {
            r.err()
                .is_some_and(|e| e.to_string().contains(crate::seat::CELL_RECORD))
        };
        #[cfg(unix)]
        let blocked = [
            run.join("out.txt"),
            data.join("briefs/../cells/runs/r_1/out.txt"),
            jobs.join("j1.cell.log"),
            data.join("briefs/link.txt"),
        ];
        #[cfg(not(unix))]
        let blocked = [
            run.join("out.txt"),
            data.join("briefs/../cells/runs/r_1/out.txt"),
            jobs.join("j1.cell.log"),
        ];
        for p in blocked {
            let r = Tool::call(&ReadFile, args(&p, None, None), cx.clone()).await;
            assert!(refused(r), "{}", p.display());
        }
        let write = |path: PathBuf| WriteFileArgs {
            path,
            content: "x".into(),
        };
        let r = Tool::call(&WriteFile, write(run.join("new.txt")), cx.clone()).await;
        assert!(refused(r));
        let edit: crate::edit::EditArgs = serde_json::from_value(serde_json::json!({
            "path": run.join("out.txt"), "old": "SECRET", "new": "x"
        }))
        .unwrap();
        assert!(refused(
            Tool::call(&crate::edit::Edit, edit, cx.clone()).await
        ));
        let grep_in = |path: PathBuf| GrepArgs {
            pattern: "SECRET".into(),
            path: Some(path),
            glob: None,
            limit: None,
            documents: None,
        };
        assert!(refused(
            Tool::call(&Grep, grep_in(run.clone()), cx.clone()).await
        ));
        let glob: crate::glob::GlobArgs = serde_json::from_value(serde_json::json!({
            "pattern": "*", "path": data.join("cells")
        }))
        .unwrap();
        assert!(refused(
            Tool::call(&crate::glob::Glob, glob, cx.clone()).await
        ));
        // A walk of the data dir skips the records and finds the rest.
        let out = Tool::call(&Grep, grep_in(data.clone()), cx.clone())
            .await
            .unwrap()
            .content;
        assert_eq!(
            out,
            "briefs/x.md:1: brief SECRET\njobs/s1/j2.log:1: agent SECRET"
        );
        // Neighbours read and write as before.
        for p in [data.join("briefs/x.md"), jobs.join("j2.log")] {
            let r = Tool::call(&ReadFile, args(&p, None, None), cx.clone()).await;
            assert!(r.is_ok(), "{}", p.display());
        }
        let r = Tool::call(&WriteFile, write(data.join("briefs/y.md")), cx.clone()).await;
        assert!(r.is_ok());
    }
}
