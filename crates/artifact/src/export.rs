//! Note / board export (design doc 72): markdown as-is, or the print lowering compiled to PDF
//! through [`crate::pdf`]. The bytes go to `dest` (owner-only, atomic) or into the store as an
//! artifact for clients without a save dialog.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use runtime::SessionId;
use serde::{Deserialize, Serialize};

use crate::snapshot::{self, SnapshotOutcome};
use crate::store::State;
use crate::{ShowArgs, Source, inline, mesh, pdf};

/// Output format of [`ExportDoc`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    /// The document's lossy markdown, unchanged.
    Markdown,
    /// A4 PDF via Typst; fences become images (`assets`) or text.
    Pdf,
    /// `.zip` bundle with PDF, rewritten Markdown, original images, rendered diagrams & tables, and a manifest.
    Bundle,
}

/// A diagram the client rendered: the SVG of the `json-render` fence in block `id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ExportAsset {
    /// Block id of the fence.
    pub id: String,
    /// Self-contained SVG markup.
    pub svg: String,
}

/// What an export produced.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, optional_fields = nullable))]
pub struct ExportResult {
    /// The file written, when `dest` was given.
    pub path: Option<PathBuf>,
    /// The stored artifact, when `dest` was not.
    pub artifact_id: Option<String>,
    /// Its record key (the artifact viewer's route).
    pub call_id: Option<String>,
    /// PDF page count.
    pub pages: Option<u32>,
    /// Typst warnings.
    pub warnings: Vec<String>,
}

/// `ask` → `Result<ExportResult, String>`. `markdown` is the document's text — annotated
/// (`<!-- id -->` per block) for PDF and Bundle so `assets` can be matched to their fences.
/// Runs off the mailbox like [`crate::Show`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExportDoc {
    /// Note title: PDF title block and file stem.
    pub title: String,
    /// Output format.
    pub format: ExportFormat,
    /// The document's markdown.
    pub markdown: String,
    /// Owner-chosen file; `None` stores an artifact.
    pub dest: Option<PathBuf>,
    /// Client-rendered diagrams.
    pub assets: Vec<ExportAsset>,
    /// `(session, call_id)` to record a stored artifact under (the agent's `doc_export` call);
    /// `None` = [`EXPORT_SESSION`] with a generated key.
    pub record: Option<(SessionId, String)>,
    /// Document id (written into `manifest.json` for [`ExportFormat::Bundle`]).
    #[serde(default)]
    pub doc: Option<String>,
    /// Clean (unannotated) markdown for [`ExportFormat::Bundle`]; when `None`, annotations are
    /// stripped from `markdown`.
    #[serde(default)]
    pub clean_markdown: Option<String>,
}

/// The session export artifacts are recorded under: not a chat.
pub const EXPORT_SESSION: SessionId = SessionId(uuid::Uuid::nil());

/// CSS px width a diagram missing from `assets` is drawn at for print ([`crate::snapshot`]).
const PDF_DIAGRAM_WIDTH: u32 = 720;

impl State {
    /// Front matter + print markdown for `m`. Asset SVGs are written under `scratch`; every
    /// picture fence without one is drawn by a connected client ([`crate::snapshot::render`],
    /// light, 2×) into `scratch` as PNG. A fence nobody drew prints as text or code.
    pub(crate) async fn print_source(
        &self,
        m: &ExportDoc,
        scratch: &Path,
        snapshot_live: bool,
    ) -> Result<String, String> {
        let mut images = BTreeMap::new();
        if !m.assets.is_empty() {
            create_dir(scratch).await?;
        }
        for a in &m.assets {
            let path = scratch.join(format!("{}.svg", file_stem(&a.id)));
            write(&path, a.svg.as_bytes()).await?;
            images.insert(a.id.clone(), path);
        }
        let body = without_title_heading(strip_front_matter(&m.markdown), &m.title);
        let body = self.rewrite_note_images(body, scratch).await;
        let body = body.as_ref();
        let missing: Vec<_> = surface::export::diagram_fences(body)
            .into_iter()
            .filter(|f| !images.contains_key(&f.key))
            .collect();
        let drawn = futures::future::join_all(missing.iter().map(|f| {
            snapshot::render_gated(
                snapshot_live,
                &self.rt,
                f.lang.into(),
                &f.body,
                PDF_DIAGRAM_WIDTH,
                snapshot::Appearance::Light,
                snapshot::SCALE,
            )
        }))
        .await;
        for (f, out) in missing.into_iter().zip(drawn) {
            // NoRenderer / Failed / TimedOut / Cancelled: the fence prints as text instead.
            if let SnapshotOutcome::Done { png, .. } = out {
                create_dir(scratch).await?;
                let path = scratch.join(format!("{}.png", file_stem(&f.key)));
                write(&path, &png).await?;
                images.insert(f.key, path);
            }
        }
        let toc = surface::export::heading_count(body) >= 3;
        let title = serde_json::to_string(&m.title).map_err(|e| e.to_string())?;
        Ok(format!(
            "---\ntitle: {title}\ndate: {}\ntoc: {toc}\nfont: Newsreader\n---\n{}",
            chrono::Local::now().format("%Y-%m-%d"),
            surface::export::print_markdown(body, &images)
        ))
    }

    /// Resolve markdown image references in a note's body for Typst PDF compilation:
    /// - `attachments/<name>` (and absolute paths already inside `<data_dir>/attachments/`)
    ///   are validated, resolved locally or fetched from the mesh, copied into `scratch`,
    ///   and rewritten to the scratch path so the Typst world can embed them.
    /// - `http(s)://` URLs cannot be fetched by Typst and become markdown links.
    /// - Missing, traversal, outside-store, or unsupported-format images degrade to
    ///   `[image: <caption or name>]` so the export never fails.
    async fn rewrite_note_images<'a>(&self, body: &'a str, scratch: &Path) -> Cow<'a, str> {
        let found = find_markdown_images(body);
        if found.is_empty() {
            return Cow::Borrowed(body);
        }
        let mut cache: HashMap<String, Option<PathBuf>> = HashMap::new();
        let mut next_idx = 0usize;
        let mut out = String::with_capacity(body.len());
        let mut cursor = 0usize;
        for img in found {
            if img.range.start < cursor || img.range.end > body.len() {
                continue;
            }
            out.push_str(&body[cursor..img.range.start]);
            let replacement = if is_external_http_url(&img.dest_url) {
                format_external_image(&img.alt, &img.title, &img.dest_url, img.in_link)
            } else if let Some(name) = extract_attachment_name(&self.rt.data_dir, &img.dest_url) {
                let resolved = if let Some(cached) = cache.get(name) {
                    cached.clone()
                } else {
                    let path = self
                        .resolve_attachment_to_scratch(name, scratch, next_idx)
                        .await;
                    if path.is_some() {
                        next_idx += 1;
                    }
                    cache.insert(name.to_owned(), path.clone());
                    path
                };
                match resolved {
                    Some(path) => format_image_markdown(&img.alt, &path),
                    None => image_placeholder(&img.alt, &img.title, name),
                }
            } else {
                image_placeholder(&img.alt, &img.title, &img.dest_url)
            };
            out.push_str(&replacement);
            cursor = img.range.end;
        }
        out.push_str(&body[cursor..]);
        Cow::Owned(out)
    }

    /// Resolve a validated attachment filename under `<data_dir>/attachments/` (fetching from mesh
    /// peers on local miss), verify it is a Typst-embeddable image format, and copy it to `scratch`.
    async fn resolve_attachment_to_scratch(
        &self,
        name: &str,
        scratch: &Path,
        index: usize,
    ) -> Option<PathBuf> {
        if !is_supported_image_ext(name) {
            return None;
        }
        let rel = Path::new("attachments").join(name);
        let real = mesh::resolve_attachment_file(&self.rt.data_dir, &self.rt.data_dir, &rel, None)
            .await
            .ok()?;
        let canon_att = std::fs::canonicalize(mesh::attachments_dir(&self.rt.data_dir)).ok()?;
        if !real.starts_with(&canon_att) {
            return None;
        }
        let meta = tokio::fs::metadata(&real).await.ok()?;
        if !meta.is_file() || meta.len() > crate::MAX_BYTES {
            return None;
        }
        let bytes = tokio::fs::read(&real).await.ok()?;
        let ext = typst_image_ext(&bytes)?;
        create_dir(scratch).await.ok()?;
        let dest = scratch.join(format!("__att_{index}.{ext}"));
        write(&dest, &bytes).await.ok()?;
        Some(dest)
    }
}

/// One markdown image found outside code blocks/spans.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MarkdownImage {
    pub(crate) range: Range<usize>,
    pub(crate) alt: String,
    pub(crate) dest_url: String,
    pub(crate) title: String,
    pub(crate) in_link: bool,
}

/// Find every markdown image in `md` (inline or reference), ignoring fenced/indented code blocks
/// and inline code spans.
pub(crate) fn find_markdown_images(md: &str) -> Vec<MarkdownImage> {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let mut out = Vec::new();
    let mut link_depth = 0usize;
    let mut image_depth = 0usize;
    let mut current: Option<(usize, String, String, String, bool)> = None;
    for (ev, range) in Parser::new_ext(md, opts).into_offset_iter() {
        match ev {
            Event::Start(Tag::Link { .. }) => link_depth += 1,
            Event::End(TagEnd::Link) => link_depth = link_depth.saturating_sub(1),
            Event::Start(Tag::Image {
                dest_url, title, ..
            }) => {
                if image_depth == 0 {
                    current = Some((
                        range.start,
                        String::new(),
                        dest_url.into_string(),
                        title.into_string(),
                        link_depth > 0,
                    ));
                }
                image_depth += 1;
            }
            Event::End(TagEnd::Image) => {
                image_depth = image_depth.saturating_sub(1);
                if image_depth == 0
                    && let Some((start, alt, dest_url, title, in_link)) = current.take()
                {
                    out.push(MarkdownImage {
                        range: start..range.end,
                        alt,
                        dest_url,
                        title,
                        in_link,
                    });
                }
            }
            Event::Text(t) | Event::Code(t) if image_depth > 0 => {
                if let Some((_, alt, ..)) = &mut current {
                    alt.push_str(&t);
                }
            }
            Event::SoftBreak | Event::HardBreak if image_depth > 0 => {
                if let Some((_, alt, ..)) = &mut current {
                    alt.push(' ');
                }
            }
            _ => {}
        }
    }
    out
}

/// One markdown link found outside code blocks/spans.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MarkdownLink {
    pub(crate) range: Range<usize>,
    pub(crate) text: String,
    pub(crate) dest_url: String,
    pub(crate) title: String,
    /// End byte offset of the last nested image inside this link, if any.
    pub(crate) last_image_end: Option<usize>,
}

/// Find every markdown link in `md` (inline or reference), ignoring fenced/indented code blocks
/// and inline code spans.
pub(crate) fn find_markdown_links(md: &str) -> Vec<MarkdownLink> {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let mut out = Vec::new();
    let mut link_depth = 0usize;
    let mut current: Option<(usize, String, String, String, Option<usize>)> = None;
    for (ev, range) in Parser::new_ext(md, opts).into_offset_iter() {
        match ev {
            Event::Start(Tag::Link {
                dest_url, title, ..
            }) => {
                if link_depth == 0 {
                    current = Some((
                        range.start,
                        String::new(),
                        dest_url.into_string(),
                        title.into_string(),
                        None,
                    ));
                }
                link_depth += 1;
            }
            Event::End(TagEnd::Link) => {
                link_depth = link_depth.saturating_sub(1);
                if link_depth == 0
                    && let Some((start, text, dest_url, title, last_image_end)) = current.take()
                {
                    out.push(MarkdownLink {
                        range: start..range.end,
                        text,
                        dest_url,
                        title,
                        last_image_end,
                    });
                }
            }
            Event::End(TagEnd::Image) if link_depth > 0 => {
                if let Some((_, _, _, _, last_img_end)) = &mut current {
                    *last_img_end = Some(range.end);
                }
            }
            Event::Text(t) | Event::Code(t) if link_depth > 0 => {
                if let Some((_, text, ..)) = &mut current {
                    text.push_str(&t);
                }
            }
            Event::SoftBreak | Event::HardBreak if link_depth > 0 => {
                if let Some((_, text, ..)) = &mut current {
                    text.push(' ');
                }
            }
            _ => {}
        }
    }
    out
}

pub(crate) fn is_external_http_url(url: &str) -> bool {
    url.get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("http://"))
        || url
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
}

/// Bare attachment filename: non-empty, no `..`, no path separators, no NUL.
fn is_safe_attachment_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains("..")
        && !name.contains(['/', '\\', '\0'])
}

/// Extract a validated attachment filename from either `attachments/<name>` or an absolute path
/// directly inside `<data_dir>/attachments/`. Rejects traversal and paths outside `attachments/`.
pub(crate) fn extract_attachment_name<'a>(data_dir: &Path, url: &'a str) -> Option<&'a str> {
    let trimmed = url.strip_prefix("./").unwrap_or(url);
    if let Some(rest) = trimmed.strip_prefix("attachments/") {
        return is_safe_attachment_name(rest).then_some(rest);
    }
    let path = Path::new(url);
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let att_dir = mesh::attachments_dir(data_dir);
    let canon_att = std::fs::canonicalize(&att_dir).ok().or_else(|| {
        std::fs::canonicalize(data_dir)
            .ok()
            .map(|d| d.join("attachments"))
    });
    for base in std::iter::once(att_dir.as_path()).chain(canon_att.as_deref()) {
        if let Ok(rel) = path.strip_prefix(base) {
            let mut comps = rel.components();
            if let (Some(Component::Normal(name)), None) = (comps.next(), comps.next())
                && let Some(name) = name.to_str()
                && is_safe_attachment_name(name)
            {
                return Some(name);
            }
        }
    }
    None
}

/// File extensions Typst 0.15 can embed as images.
fn is_supported_image_ext(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg"
            )
        })
}

/// Canonical extension for bytes Typst 0.15 can embed (PNG, JPEG, GIF, WebP, SVG).
fn typst_image_ext(bytes: &[u8]) -> Option<&'static str> {
    match inline::raster_mime(bytes) {
        Some("image/png") => Some("png"),
        Some("image/jpeg") => Some("jpg"),
        Some("image/gif") => Some("gif"),
        Some("image/webp") => Some("webp"),
        _ if inline::has_svg_root(bytes) => Some("svg"),
        _ => None,
    }
}

pub(crate) fn escape_markdown_brackets(text: &str) -> String {
    let single_line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::with_capacity(single_line.len());
    for ch in single_line.chars() {
        if matches!(ch, '\\' | '[' | ']') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub(crate) fn format_markdown_dest(dest: &str) -> String {
    if dest
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>'))
    {
        let escaped = dest.replace('<', "%3C").replace('>', "%3E");
        format!("<{escaped}>")
    } else {
        dest.to_owned()
    }
}

fn format_image_markdown(alt: &str, path: &Path) -> String {
    let alt = escape_markdown_brackets(alt);
    let dest = format_markdown_dest(&path.display().to_string());
    format!("![{alt}]({dest})")
}

fn format_external_image(alt: &str, title: &str, url: &str, in_link: bool) -> String {
    let label = if !alt.trim().is_empty() {
        alt.trim()
    } else if !title.trim().is_empty() {
        title.trim()
    } else {
        url.trim()
    };
    let clean = escape_markdown_brackets(label);
    if in_link {
        clean
    } else {
        let dest = format_markdown_dest(url.trim());
        format!("[{clean}]({dest})")
    }
}

fn image_placeholder(alt: &str, title: &str, name_or_url: &str) -> String {
    let label = if !alt.trim().is_empty() {
        alt.trim()
    } else if !title.trim().is_empty() {
        title.trim()
    } else {
        name_or_url
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty() && *s != "." && *s != "..")
            .unwrap_or("unavailable")
    };
    let clean: String = label.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("[image: {clean}]")
}

pub(crate) async fn create_dir(dir: &Path) -> Result<(), String> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| format!("{}: {e}", dir.display()))
}

pub(crate) async fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    tokio::fs::write(path, bytes)
        .await
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// `text` without a leading `---` block (a board's `root:`).
pub(crate) fn strip_front_matter(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("---\n") else {
        return text;
    };
    match rest.find("\n---\n") {
        Some(i) => &rest[i + 5..],
        None => text,
    }
}

/// `body` without its first block when that is `# <title>` (a note is headed by its title, which the
/// PDF's title block already shows); an `<!-- id -->` annotation before it goes too.
fn without_title_heading<'a>(body: &'a str, title: &str) -> &'a str {
    let mut at = 0;
    for line in body.split_inclusive('\n') {
        let t = line.trim();
        if t.is_empty() || (t.starts_with("<!--") && t.ends_with("-->")) {
            at += line.len();
            continue;
        }
        return if t
            .strip_prefix("# ")
            .is_some_and(|h| h.trim() == title.trim())
        {
            &body[at + line.len()..]
        } else {
            body
        };
    }
    body
}

/// `title` as a file stem: path separators and control characters out, `note` when nothing is left.
pub fn file_stem(title: &str) -> String {
    let s: String = title
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '\0') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = s.trim_matches('.').trim();
    if s.is_empty() {
        "note".to_owned()
    } else {
        s.chars().take(120).collect()
    }
}

impl State {
    /// Run `m`; asset scratch files live under `<artifacts>/export/<uuid>/` for the compile only.
    pub async fn export_doc(&self, m: ExportDoc) -> Result<ExportResult, String> {
        self.export_doc_gated(m, crate::preview::feed_live()).await
    }

    pub(crate) async fn export_doc_gated(
        &self,
        m: ExportDoc,
        snapshot_live: bool,
    ) -> Result<ExportResult, String> {
        let scratch = self
            .dir
            .join("export")
            .join(uuid::Uuid::now_v7().to_string());
        let r = self.export_inner(m, &scratch, snapshot_live).await;
        let _ = tokio::fs::remove_dir_all(&scratch).await;
        r
    }

    async fn export_inner(
        &self,
        m: ExportDoc,
        scratch: &Path,
        snapshot_live: bool,
    ) -> Result<ExportResult, String> {
        if m.format == ExportFormat::Bundle {
            return self
                .export_bundle(m, scratch, snapshot_live, crate::MAX_BYTES)
                .await;
        }
        let (ext, content) = match m.format {
            ExportFormat::Markdown => ("md", m.markdown.clone()),
            ExportFormat::Pdf => ("pdf", self.print_source(&m, scratch, snapshot_live).await?),
            ExportFormat::Bundle => unreachable!(),
        };
        let Some(dest) = m.dest else {
            let args = ShowArgs {
                content: Some(content),
                name: Some(format!("{}.{ext}", file_stem(&m.title))),
                title: Some(m.title),
                source: Some(Source::Markdown),
                ..ShowArgs::default()
            };
            let (session, call_id) = m
                .record
                .unwrap_or_else(|| (EXPORT_SESSION, format!("export-{}", uuid::Uuid::now_v7())));
            let s = self.show_as(session, call_id, args, false).await?;
            return Ok(ExportResult {
                artifact_id: Some(s.artifact.id),
                call_id: Some(s.artifact.call_id),
                pages: s.artifact.pages,
                warnings: s.receipt.warnings,
                ..ExportResult::default()
            });
        };
        let (bytes, pages, warnings) = match m.format {
            ExportFormat::Markdown => (content.into_bytes(), None, Vec::new()),
            ExportFormat::Pdf => {
                let out = pdf::compile(&content, Source::Markdown, &self.fonts)
                    .await
                    .map_err(|e| format!("{e:#}"))?
                    .map_err(|d| format!("compile failed\n{}", pdf::format_diags(&d)))?;
                (out.pdf, Some(out.pages), out.warnings)
            }
            ExportFormat::Bundle => unreachable!(),
        };
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        platform::files::write_private(&dest, &bytes)
            .map_err(|e| format!("{}: {e}", dest.display()))?;
        Ok(ExportResult {
            path: Some(dest),
            pages,
            warnings,
            ..ExportResult::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_stem_drops_separators_and_falls_back() {
        assert_eq!(
            file_stem("Step 1: commit/push"),
            "Step 1  commit push".replace("  ", " ")
        );
        assert_eq!(file_stem("  ..  "), "note");
        assert_eq!(file_stem("a\nb"), "a b");
    }

    #[test]
    fn the_title_heading_is_dropped_from_the_body() {
        assert_eq!(
            without_title_heading("<!-- a -->\n# T\n\n<!-- b -->\npara\n", "T"),
            "\n<!-- b -->\npara\n"
        );
        assert_eq!(
            without_title_heading("# Other\npara\n", "T"),
            "# Other\npara\n"
        );
        assert_eq!(without_title_heading("para\n# T\n", "T"), "para\n# T\n");
    }

    #[test]
    fn front_matter_is_stripped_only_when_closed() {
        assert_eq!(strip_front_matter("---\nroot: /x\n---\n# T\n"), "# T\n");
        assert_eq!(
            strip_front_matter("---\nroot: /x\n# T\n"),
            "---\nroot: /x\n# T\n"
        );
        assert_eq!(strip_front_matter("# T\n"), "# T\n");
    }

    #[test]
    fn extract_attachment_name_validates_relative_absolute_and_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path();
        let att_dir = data_dir.join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();

        // Relative valid attachment.
        assert_eq!(
            extract_attachment_name(data_dir, "attachments/deadbeef12345678.png"),
            Some("deadbeef12345678.png")
        );

        // Absolute path inside data_dir/attachments (raw and canonical).
        let abs = att_dir.join("deadbeef12345678.png");
        assert_eq!(
            extract_attachment_name(data_dir, abs.to_str().unwrap()),
            Some("deadbeef12345678.png")
        );
        let canon = std::fs::canonicalize(&att_dir)
            .unwrap()
            .join("deadbeef12345678.png");
        assert_eq!(
            extract_attachment_name(data_dir, canon.to_str().unwrap()),
            Some("deadbeef12345678.png")
        );

        // Traversal, subdirectories, empty, and outside paths are rejected.
        for bad in [
            "attachments/../../etc/passwd",
            "attachments/../config.yaml",
            "attachments/sub/pic.png",
            "attachments/a..b.png",
            "attachments/..",
            "attachments/.",
            "attachments/",
            "attachments/a\\b.png",
            "../secret.png",
            "/etc/passwd",
            "other/deadbeef12345678.png",
        ] {
            assert_eq!(extract_attachment_name(data_dir, bad), None, "{bad}");
        }
        assert_eq!(
            extract_attachment_name(data_dir, data_dir.join("config.yaml").to_str().unwrap()),
            None
        );
        assert_eq!(
            extract_attachment_name(data_dir, att_dir.join("../config.yaml").to_str().unwrap()),
            None
        );
        assert_eq!(
            extract_attachment_name(data_dir, att_dir.join("sub/pic.png").to_str().unwrap()),
            None
        );
    }

    #[test]
    fn find_markdown_images_ignores_code_and_captures_variants() {
        let md = concat!(
            "Before `![inline code](attachments/no.png)` text.\n\n",
            "```markdown\n![fenced](attachments/no2.png)\n```\n\n",
            "![arch](attachments/a1.png)\n\n",
            "![spaced](<attachments/b2.png> \"cap\")\n\n",
            "![ref img][r1]\n\n",
            "[![badge](https://example.com/b.png)](https://example.com)\n\n",
            "[r1]: attachments/c3.png\n",
        );
        let imgs = find_markdown_images(md);
        let summary: Vec<_> = imgs
            .iter()
            .map(|i| {
                (
                    i.alt.as_str(),
                    i.dest_url.as_str(),
                    i.title.as_str(),
                    i.in_link,
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("arch", "attachments/a1.png", "", false),
                ("spaced", "attachments/b2.png", "cap", false),
                ("ref img", "attachments/c3.png", "", false),
                ("badge", "https://example.com/b.png", "", true),
            ]
        );
    }

    #[test]
    fn find_markdown_links_ignores_code_and_images() {
        let md = concat!(
            "Before `[inline code](attachments/no.pdf)` text.\n\n",
            "```markdown\n[fenced](attachments/no2.pdf)\n```\n\n",
            "![image not link](attachments/a1.png)\n\n",
            "[report.pdf](attachments/a1b2c3d4e5f60708.pdf)\n\n",
            "See [notes](<attachments/b2.txt> \"my notes\") and [ref][r1].\n\n",
            "[![thumb](attachments/t.png)](attachments/full.pdf)\n\n",
            "[r1]: attachments/c3.csv\n",
        );
        let links = find_markdown_links(md);
        let summary: Vec<_> = links
            .iter()
            .map(|l| {
                (
                    l.text.as_str(),
                    l.dest_url.as_str(),
                    l.title.as_str(),
                    l.last_image_end.is_some(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("report.pdf", "attachments/a1b2c3d4e5f60708.pdf", "", false),
                ("notes", "attachments/b2.txt", "my notes", false),
                ("ref", "attachments/c3.csv", "", false),
                ("thumb", "attachments/full.pdf", "", true),
            ]
        );
    }
}

#[cfg(test)]
mod pipeline_tests {
    use super::*;
    use crate::Kind;
    use runtime::Runtime;

    const BOARD: &str = include_str!(
        "../../desktop/ui/src/components/board/fixtures/reference/surface-fence-render.md"
    );
    const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 320 120" width="320" height="120"><rect x="-1" y="-1" width="322" height="122" fill="#fff"/><rect x="20" y="30" width="120" height="50" rx="6" fill="#f3eadf" stroke="#1a1612"/><text x="80" y="60" text-anchor="middle" font-family="sans-serif" font-size="14" fill="#1a1612">parser</text><path d="M140 55 L200 55" stroke="#1a1612" stroke-width="1.25"/></svg>"##;

    async fn open() -> (State, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let state = State::open(dir.path(), rt, Vec::new()).await.unwrap();
        (state, dir)
    }

    /// The fixture as the document actor annotates it: `<!-- fN -->` before every fence.
    fn annotated(md: &str) -> (String, Vec<String>) {
        let mut out = String::new();
        let mut ids = Vec::new();
        for line in md.split_inclusive('\n') {
            if line.starts_with("```json-render") {
                let id = format!("f{}", ids.len() + 1);
                out.push_str(&format!("<!-- {id} -->\n"));
                ids.push(id);
            }
            out.push_str(line);
        }
        (out, ids)
    }

    fn doc(format: ExportFormat, dest: Option<PathBuf>, assets: Vec<ExportAsset>) -> ExportDoc {
        let markdown = if format == ExportFormat::Pdf {
            annotated(BOARD).0
        } else {
            BOARD.to_owned()
        };
        ExportDoc {
            title: "Surface: fence render".into(),
            format,
            markdown,
            dest,
            assets,
            record: None,
            doc: None,
            clean_markdown: None,
        }
    }

    #[tokio::test]
    async fn board_exports_to_pdf_with_the_svg_asset_as_a_figure() {
        let (state, dir) = open().await;
        let (md, ids) = annotated(BOARD);
        let assets = vec![ExportAsset {
            id: ids[0].clone(),
            svg: SVG.into(),
        }];
        let scratch = dir.path().join("scratch");
        let source = state
            .print_source(
                &doc(ExportFormat::Pdf, None, assets.clone()),
                &scratch,
                false,
            )
            .await
            .unwrap();
        assert!(
            source.starts_with("---\ntitle: \"Surface: fence render\"\n"),
            "{source}"
        );
        assert!(source.contains("toc: true"), "{source}");
        assert!(!source.contains("root:"), "{source}");
        assert!(!source.contains("<!--"), "{source}");
        let image = format!("![]({}/f1.svg)", scratch.display());
        assert!(source.contains(&image), "{source}");
        assert!(source.contains("*Graph: "), "{source}");
        // The other fences had no asset: text.
        assert!(
            source.contains("```rust\n// crates/surface/src/"),
            "{source}"
        );
        assert!(!source.contains("```json-render"), "{source}");
        drop(md);

        let dest = dir.path().join("out").join("board.pdf");
        let r = state
            .export_doc(doc(ExportFormat::Pdf, Some(dest.clone()), assets))
            .await
            .unwrap();
        assert_eq!(r.path.as_deref(), Some(dest.as_path()));
        assert!(r.pages.unwrap() >= 1, "{r:?}");
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let bytes = std::fs::read(&dest).unwrap();
        assert!(bytes.starts_with(b"%PDF"));
        // Scratch svgs are gone once compiled.
        assert!(
            std::fs::read_dir(state.dir.join("export"))
                .map(|d| d.count() == 0)
                .unwrap_or(true)
        );
    }

    #[tokio::test]
    async fn pdf_without_a_dest_becomes_a_pdf_artifact_with_a_preview() {
        let (state, _dir) = open().await;
        let r = state
            .export_doc(doc(ExportFormat::Pdf, None, Vec::new()))
            .await
            .unwrap();
        let call_id = r.call_id.unwrap();
        assert!(call_id.starts_with("export-"));
        let a = state.record(&call_id).await.unwrap();
        assert_eq!(a.kind, Kind::Pdf);
        assert_eq!(a.session, EXPORT_SESSION);
        assert_eq!(a.title, "Surface: fence render");
        assert_eq!(a.name, "Surface fence render.pdf");
        assert!(a.preview.as_ref().is_some_and(|p| p.is_file()));
        assert_eq!(a.pages, r.pages);
    }

    #[tokio::test]
    async fn markdown_round_trips_to_a_file_and_to_an_artifact() {
        let (state, dir) = open().await;
        let dest = dir.path().join("note.md");
        let r = state
            .export_doc(doc(ExportFormat::Markdown, Some(dest.clone()), Vec::new()))
            .await
            .unwrap();
        assert_eq!(r.path.as_deref(), Some(dest.as_path()));
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), BOARD);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let r = state
            .export_doc(doc(ExportFormat::Markdown, None, Vec::new()))
            .await
            .unwrap();
        let a = state.record(&r.call_id.unwrap()).await.unwrap();
        assert_eq!(a.kind, Kind::Markdown);
        assert_eq!(std::fs::read_to_string(&a.path).unwrap(), BOARD);
    }

    const GRAPH: &str = r#"{"root":"g","elements":{"g":{"type":"Graph","props":{"nodes":[{"id":"a","label":"A"},{"id":"b","label":"B"}],"edges":[{"from":"a","to":"b"}]}}}}"#;

    fn note(markdown: String, dest: Option<PathBuf>, assets: Vec<ExportAsset>) -> ExportDoc {
        ExportDoc {
            title: "Flow".into(),
            format: ExportFormat::Pdf,
            markdown,
            dest,
            assets,
            record: None,
            doc: None,
            clean_markdown: None,
        }
    }

    /// Image XObjects in a PDF, alpha masks (`/SMask`, themselves `/Subtype/Image`) not counted.
    fn images_in(pdf: &[u8]) -> usize {
        let count = |needle: &[u8]| pdf.windows(needle.len()).filter(|w| *w == needle).count();
        count(b"/Subtype/Image") - count(b"/SMask ")
    }

    #[tokio::test]
    async fn a_mermaid_fence_with_an_svg_asset_prints_as_a_figure() {
        let (state, dir) = open().await;
        let md =
            "<!-- t -->\n# Flow\n\n<!-- m1 -->\n```mermaid\ngraph LR\n  A --> B\n```\n\nAfter.\n";
        let assets = vec![ExportAsset {
            id: "m1".into(),
            svg: SVG.into(),
        }];
        let scratch = dir.path().join("scratch");
        let source = state
            .print_source(&note(md.into(), None, assets.clone()), &scratch, false)
            .await
            .unwrap();
        assert!(
            source.contains(&format!("![]({}/m1.svg)", scratch.display())),
            "{source}"
        );
        assert!(!source.contains("```mermaid"), "{source}");
        assert!(!source.contains("graph LR"), "{source}");

        let dest = dir.path().join("flow.pdf");
        let r = state
            .export_doc(note(md.into(), Some(dest.clone()), assets))
            .await
            .unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(std::fs::read(&dest).unwrap().starts_with(b"%PDF"));
    }

    mod painter {
        use std::sync::{Arc, Mutex};

        use kameo::message::{Context, Message};

        use crate::snapshot::{
            Client, FenceLang, FenceSnapshotAnswer, FenceSnapshotRequested, answer,
        };

        /// A desktop client stand-in: draws each requested fence as a distinct PNG.
        #[derive(kameo::Actor)]
        pub struct Painter {
            pub seen: Arc<Mutex<Vec<FenceSnapshotRequested>>>,
        }

        impl Message<FenceSnapshotRequested> for Painter {
            type Reply = ();
            async fn handle(&mut self, m: FenceSnapshotRequested, _: &mut Context<Self, ()>) {
                let fill = if m.lang == FenceLang::Mermaid {
                    "#c0392b"
                } else {
                    "#2471a3"
                };
                let svg = format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 40" width="120" height="40"><rect width="120" height="40" fill="{fill}"/></svg>"#
                );
                let r = crate::svg::rasterize(svg.as_bytes()).unwrap();
                self.seen.lock().unwrap().push(m.clone());
                use base64::Engine as _;
                answer(
                    m.id,
                    FenceSnapshotAnswer::Done {
                        png: base64::engine::general_purpose::STANDARD.encode(&r.png),
                        width: r.width,
                        height: r.height,
                        client: Client::Desktop,
                        svg: None,
                    },
                );
            }
        }
    }

    #[tokio::test]
    async fn diagrams_without_assets_are_drawn_by_the_connected_client() {
        use kameo::actor::Spawn;
        use std::sync::{Arc, Mutex};

        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let painter = painter::Painter::spawn(painter::Painter { seen: seen.clone() });
        rt.subscribe::<painter::Painter, snapshot::FenceSnapshotRequested>(&painter)
            .await;
        let state = State::open(dir.path(), rt, Vec::new()).await.unwrap();

        let md = format!(
            "<!-- t -->\n# Flow\n\n<!-- m1 -->\n```mermaid\ngraph LR\n  A --> B\n```\n\n```json-render\n{GRAPH}\n```\n"
        );
        let scratch = dir.path().join("scratch");
        let source = state
            .print_source(&note(md.clone(), None, Vec::new()), &scratch, true)
            .await
            .unwrap();
        let s = scratch.display();
        assert!(source.contains(&format!("![]({s}/m1.png)")), "{source}");
        assert!(
            source.contains(&format!(
                "![]({s}/__fence_1.png)\n\n*Graph: 2 nodes, 1 edges*"
            )),
            "{source}"
        );
        assert!(
            !source.contains("```mermaid") && !source.contains("```json-render"),
            "{source}"
        );
        {
            let seen = seen.lock().unwrap();
            let mut asked: Vec<_> = seen
                .iter()
                .map(|r| (r.lang, r.source.as_str(), r.width, r.scale, r.appearance))
                .collect();
            asked.sort_by_key(|a| a.1.len());
            let graph = format!("{GRAPH}\n");
            assert_eq!(
                asked,
                vec![
                    (
                        snapshot::FenceLang::Mermaid,
                        "graph LR\n  A --> B\n",
                        720,
                        2,
                        snapshot::Appearance::Light
                    ),
                    (
                        snapshot::FenceLang::JsonRender,
                        graph.as_str(),
                        720,
                        2,
                        snapshot::Appearance::Light
                    ),
                ]
            );
        }

        let dest = dir.path().join("flow.pdf");
        let r = state
            .export_doc_gated(note(md, Some(dest.clone()), Vec::new()), true)
            .await
            .unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let pdf = std::fs::read(&dest).unwrap();
        assert_eq!(images_in(&pdf), 2);
    }

    fn sample_png() -> Vec<u8> {
        crate::svg::rasterize(SVG.as_bytes()).unwrap().png
    }

    #[tokio::test]
    async fn note_attachment_image_embeds_in_pdf() {
        let (state, dir) = open().await;
        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();
        let png = sample_png();
        std::fs::write(att_dir.join("deadbeef12345678.png"), &png).unwrap();

        let md = "<!-- t -->\n# Flow\n\n<!-- i1 -->\n![Architecture](attachments/deadbeef12345678.png)\n\nAfter.\n";
        let scratch = dir.path().join("scratch");
        let source = state
            .print_source(&note(md.into(), None, Vec::new()), &scratch, false)
            .await
            .unwrap();
        let expected_ref = format!("![Architecture]({}/__att_0.png)", scratch.display());
        assert!(source.contains(&expected_ref), "{source}");
        assert!(
            !source.contains("attachments/deadbeef12345678.png"),
            "{source}"
        );
        assert!(scratch.join("__att_0.png").is_file());

        let dest = dir.path().join("note-with-image.pdf");
        let r = state
            .export_doc(note(md.into(), Some(dest.clone()), Vec::new()))
            .await
            .unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(r.pages.unwrap() >= 1);
        let pdf = std::fs::read(&dest).unwrap();
        assert!(pdf.starts_with(b"%PDF"));
        assert_eq!(images_in(&pdf), 1, "expected 1 embedded /Image XObject");
        // Export scratch directory is cleaned up after compilation.
        assert!(
            std::fs::read_dir(state.dir.join("export"))
                .map(|d| d.count() == 0)
                .unwrap_or(true)
        );
    }

    #[tokio::test]
    async fn note_attachment_absolute_path_svg_and_spaces_embed_in_pdf() {
        let outer = tempfile::tempdir().unwrap();
        // Exercise a data_dir with a space (like macOS "Application Support").
        let data_dir = outer.path().join("Application Support");
        std::fs::create_dir_all(&data_dir).unwrap();
        let rt = Runtime::new(figment::Figment::new(), data_dir.clone());
        let state = State::open(&data_dir, rt, Vec::new()).await.unwrap();

        let att_dir = data_dir.join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();
        let abs_png = att_dir.join("abcdef0123456789.png");
        std::fs::write(&abs_png, sample_png()).unwrap();
        std::fs::write(att_dir.join("fedcba9876543210.svg"), SVG).unwrap();

        let md = format!(
            "# Flow\n\n![Abs PNG](<{}>)\n\n![Vector](attachments/fedcba9876543210.svg)\n",
            abs_png.display()
        );
        let scratch = data_dir.join("scratch dir");
        let source = state
            .print_source(&note(md.clone(), None, Vec::new()), &scratch, false)
            .await
            .unwrap();
        assert!(
            source.contains(&format!("![Abs PNG](<{}/__att_0.png>)", scratch.display())),
            "{source}"
        );
        assert!(
            source.contains(&format!("![Vector](<{}/__att_1.svg>)", scratch.display())),
            "{source}"
        );

        let dest = outer.path().join("spaced.pdf");
        let r = state
            .export_doc(note(md, Some(dest.clone()), Vec::new()))
            .await
            .unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let pdf = std::fs::read(&dest).unwrap();
        assert!(pdf.starts_with(b"%PDF"));
        assert_eq!(images_in(&pdf), 1, "PNG embedded as /Image XObject");
    }

    #[tokio::test]
    async fn missing_and_unsupported_attachments_degrade_to_placeholders() {
        let (state, dir) = open().await;
        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();
        // Unsupported extension (.heic), unsupported format (.bmp), and corrupt/renamed (.png).
        std::fs::write(
            att_dir.join("1111111111111111.heic"),
            b"\x00\x00\x00\x18ftypheic",
        )
        .unwrap();
        std::fs::write(
            att_dir.join("2222222222222222.bmp"),
            b"BM\x00\x00\x00\x00\x00\x00\x00\x00",
        )
        .unwrap();
        std::fs::write(att_dir.join("3333333333333333.png"), b"not really a png").unwrap();

        let md = concat!(
            "# Flow\n\n",
            "![Missing caption](attachments/0000000000000000.png)\n\n",
            "![](attachments/aaaaaaaaaaaaaaaa.png)\n\n",
            "![HEIC photo](attachments/1111111111111111.heic)\n\n",
            "![](attachments/2222222222222222.bmp)\n\n",
            "![Bad PNG](attachments/3333333333333333.png)\n",
        );
        let scratch = dir.path().join("scratch");
        let source = state
            .print_source(&note(md.into(), None, Vec::new()), &scratch, false)
            .await
            .unwrap();
        assert!(source.contains("[image: Missing caption]"), "{source}");
        assert!(source.contains("[image: aaaaaaaaaaaaaaaa.png]"), "{source}");
        assert!(source.contains("[image: HEIC photo]"), "{source}");
        assert!(source.contains("[image: 2222222222222222.bmp]"), "{source}");
        assert!(source.contains("[image: Bad PNG]"), "{source}");
        assert!(!source.contains("!["), "{source}");

        let dest = dir.path().join("missing.pdf");
        let r = state
            .export_doc(note(md.into(), Some(dest.clone()), Vec::new()))
            .await
            .unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let pdf = std::fs::read(&dest).unwrap();
        assert!(pdf.starts_with(b"%PDF"));
        assert_eq!(images_in(&pdf), 0);
    }

    #[tokio::test]
    async fn traversal_and_outside_paths_are_rejected() {
        let (state, dir) = open().await;
        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(att_dir.join("sub")).unwrap();
        let secret_png = dir.path().join("secret.png");
        std::fs::write(&secret_png, sample_png()).unwrap();
        std::fs::write(att_dir.join("sub").join("nested.png"), sample_png()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret_png, att_dir.join("escape1234567890.png")).unwrap();

        let md = format!(
            "# Flow\n\n\
             ![dotdot](attachments/../secret.png)\n\n\
             ![deep](attachments/../../etc/passwd)\n\n\
             ![nested](attachments/sub/nested.png)\n\n\
             ![outside](<{}>)\n\n\
             ![symlink](attachments/escape1234567890.png)\n",
            secret_png.display()
        );
        let scratch = dir.path().join("scratch");
        let source = state
            .print_source(&note(md.clone(), None, Vec::new()), &scratch, false)
            .await
            .unwrap();
        for label in ["dotdot", "deep", "nested", "outside", "symlink"] {
            assert!(
                source.contains(&format!("[image: {label}]")),
                "expected placeholder for {label}:\n{source}"
            );
        }
        assert!(!source.contains("!["), "{source}");
        assert!(!scratch.exists(), "no files should be copied to scratch");

        let dest = dir.path().join("traversal.pdf");
        let r = state
            .export_doc(note(md, Some(dest.clone()), Vec::new()))
            .await
            .unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let pdf = std::fs::read(&dest).unwrap();
        assert!(pdf.starts_with(b"%PDF"));
        assert_eq!(images_in(&pdf), 0);
    }

    #[tokio::test]
    async fn external_http_images_become_links_and_export_succeeds() {
        let (state, dir) = open().await;
        let md = concat!(
            "# Flow\n\n",
            "![Hero banner](https://example.com/hero.png)\n\n",
            "![](https://example.com/raw.png)\n\n",
            "[![Build](https://img.shields.io/badge.svg)](https://example.com/ci)\n\n",
            "```markdown\n![in fence](attachments/not-rewritten.png)\n```\n",
        );
        let scratch = dir.path().join("scratch");
        let source = state
            .print_source(&note(md.into(), None, Vec::new()), &scratch, false)
            .await
            .unwrap();
        assert!(
            source.contains("[Hero banner](https://example.com/hero.png)"),
            "{source}"
        );
        assert!(
            source.contains("[https://example.com/raw.png](https://example.com/raw.png)"),
            "{source}"
        );
        assert!(
            source.contains("[Build](https://example.com/ci)"),
            "{source}"
        );
        assert!(
            source.contains("![in fence](attachments/not-rewritten.png)"),
            "code fence should remain untouched:\n{source}"
        );

        let dest = dir.path().join("external.pdf");
        let r = state
            .export_doc(note(md.into(), Some(dest.clone()), Vec::new()))
            .await
            .unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let pdf = std::fs::read(&dest).unwrap();
        assert!(pdf.starts_with(b"%PDF"));
        assert_eq!(images_in(&pdf), 0);
    }

    const GIF_1X1: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\xff\xff\x00\x00\x00!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";

    #[tokio::test]
    async fn duplicate_attachment_and_gif_embed_in_pdf() {
        let (state, dir) = open().await;
        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();
        std::fs::write(att_dir.join("aaaa1111bbbb2222.png"), sample_png()).unwrap();
        std::fs::write(att_dir.join("cccc3333dddd4444.gif"), GIF_1X1).unwrap();

        let md = concat!(
            "# Flow\n\n",
            "![First](attachments/aaaa1111bbbb2222.png)\n\n",
            "![Again](attachments/aaaa1111bbbb2222.png)\n\n",
            "![Pixel](attachments/cccc3333dddd4444.gif)\n",
        );
        let scratch = dir.path().join("scratch");
        let source = state
            .print_source(&note(md.into(), None, Vec::new()), &scratch, false)
            .await
            .unwrap();
        // Same attachment is copied once and reused; GIF gets index 1.
        assert!(
            source.contains(&format!("![First]({}/__att_0.png)", scratch.display())),
            "{source}"
        );
        assert!(
            source.contains(&format!("![Again]({}/__att_0.png)", scratch.display())),
            "{source}"
        );
        assert!(
            source.contains(&format!("![Pixel]({}/__att_1.gif)", scratch.display())),
            "{source}"
        );
        assert!(!scratch.join("__att_2.png").exists());

        let dest = dir.path().join("dup-gif.pdf");
        let r = state
            .export_doc(note(md.into(), Some(dest.clone()), Vec::new()))
            .await
            .unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let pdf = std::fs::read(&dest).unwrap();
        assert!(pdf.starts_with(b"%PDF"));
        assert!(
            images_in(&pdf) >= 2,
            "expected PNG + GIF /Image XObjects, got {}",
            images_in(&pdf)
        );
    }

    #[tokio::test]
    async fn markdown_export_leaves_images_unchanged() {
        let (state, dir) = open().await;
        let md = "# Note\n\n![Arch](attachments/deadbeef12345678.png)\n\n![Web](https://example.com/a.png)\n";
        let dest = dir.path().join("out.md");
        let r = state
            .export_doc(ExportDoc {
                title: "Note".into(),
                format: ExportFormat::Markdown,
                markdown: md.into(),
                dest: Some(dest.clone()),
                assets: Vec::new(),
                record: None,
                doc: None,
                clean_markdown: None,
            })
            .await
            .unwrap();
        assert_eq!(r.path.as_deref(), Some(dest.as_path()));
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), md);
    }
}
