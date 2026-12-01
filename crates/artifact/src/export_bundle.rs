//! Note bundle export: `.zip` archive containing the note's PDF, rewritten Markdown,
//! original attachment images, rendered diagrams + sources, tables (CSV / MD / PNG), and a manifest.

use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Write as _};
use std::ops::Range;
use std::path::Path;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use surface::{PictureLang, PicturePart};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::export::{
    EXPORT_SESSION, ExportDoc, ExportResult, create_dir, escape_markdown_brackets,
    extract_attachment_name, file_stem, find_markdown_images, format_markdown_dest,
    is_external_http_url, strip_front_matter, write,
};
use crate::snapshot::{self, SnapshotOutcome};
use crate::store::State;
use crate::{ShowArgs, Source, mesh, pdf};

/// High-resolution diagram width (CSS px) for bundle exports.
const BUNDLE_DIAGRAM_WIDTH: u32 = 1200;
/// Device-pixel ratio for bundle diagram PNGs (clamped to max 3 by snapshot contract).
const BUNDLE_DIAGRAM_SCALE: u32 = 3;
/// Table snapshot width (CSS px) for bundle exports.
const BUNDLE_TABLE_WIDTH: u32 = 960;
/// Device-pixel ratio for bundle table PNGs.
const BUNDLE_TABLE_SCALE: u32 = 3;

/// `manifest.json` schema (version 1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BundleManifest {
    pub version: u32,
    pub title: String,
    pub doc: Option<String>,
    pub exported_at: String,
    pub files: Vec<ManifestFile>,
    pub external_urls: Vec<String>,
    pub warnings: Vec<String>,
}

/// One entry in `manifest.json`'s `files` array.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ManifestFile {
    pub path: String,
    pub kind: ManifestKind,
    pub role: ManifestRole,
    pub index: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

/// Asset category in `manifest.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ManifestKind {
    Pdf,
    Markdown,
    Image,
    Diagram,
    Table,
}

/// Asset role in `manifest.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ManifestRole {
    Render,
    Source,
    Data,
}

struct ZipEntry {
    rel_path: String,
    bytes: Vec<u8>,
}

/// One parsed GFM table from the note's markdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedTable {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub raw_md: String,
}

impl State {
    /// Build and write (or store as an Archive artifact) a `.zip` bundle for `m`.
    pub(crate) async fn export_bundle(
        &self,
        m: ExportDoc,
        scratch: &Path,
        snapshot_live: bool,
        max_artifact_bytes: u64,
    ) -> Result<ExportResult, String> {
        let slug = file_stem(&m.title);
        let mut warnings = Vec::new();
        let mut manifest_files = Vec::new();
        let mut entries: Vec<ZipEntry> = Vec::new();

        // 1. Compile PDF (uses annotated markdown + assets + snapshot renderer).
        let pdf_scratch = scratch.join("pdf");
        let pdf_source = self.print_source(&m, &pdf_scratch, snapshot_live).await?;
        let compiled = pdf::compile(&pdf_source, Source::Markdown, &self.fonts)
            .await
            .map_err(|e| format!("{e:#}"))?
            .map_err(|d| format!("compile failed\n{}", pdf::format_diags(&d)))?;
        warnings.extend(compiled.warnings);
        let pages = Some(compiled.pages);

        let pdf_rel = format!("{slug}.pdf");
        entries.push(ZipEntry {
            rel_path: pdf_rel.clone(),
            bytes: compiled.pdf,
        });
        manifest_files.push(ManifestFile {
            path: pdf_rel,
            kind: ManifestKind::Pdf,
            role: ManifestRole::Render,
            index: 1,
            caption: None,
        });

        // Clean markdown base for `<slug>.md`, image/table extraction, and link rewriting.
        let clean_md = match &m.clean_markdown {
            Some(s) => s.clone(),
            None => strip_doc_annotations(&m.markdown),
        };

        // 2. Collect attachment images (original bytes) & external http(s) URLs.
        let found_images = find_markdown_images(&clean_md);
        let mut image_map: HashMap<String, String> = HashMap::new();
        let mut image_entries: Vec<(ZipEntry, ManifestFile)> = Vec::new();
        let mut external_urls: Vec<String> = Vec::new();
        let mut md_edits: Vec<(Range<usize>, String)> = Vec::new();

        for img in &found_images {
            if is_external_http_url(&img.dest_url) {
                if !external_urls.iter().any(|u| u == &img.dest_url) {
                    external_urls.push(img.dest_url.clone());
                }
                continue;
            }
            if let Some(name) = extract_attachment_name(&self.rt.data_dir, &img.dest_url) {
                let rel_path = if let Some(existing) = image_map.get(name) {
                    Some(existing.clone())
                } else {
                    match self.read_attachment_bytes(name).await {
                        Ok(bytes) => {
                            let idx = (image_entries.len() + 1) as u32;
                            let rel = format!("images/{idx:02}-{name}");
                            let caption = non_empty(&img.alt)
                                .or_else(|| non_empty(&img.title))
                                .map(str::to_owned);
                            image_entries.push((
                                ZipEntry {
                                    rel_path: rel.clone(),
                                    bytes,
                                },
                                ManifestFile {
                                    path: rel.clone(),
                                    kind: ManifestKind::Image,
                                    role: ManifestRole::Source,
                                    index: idx,
                                    caption,
                                },
                            ));
                            image_map.insert(name.to_owned(), rel.clone());
                            Some(rel)
                        }
                        Err(reason) => {
                            warnings.push(format!("image `{name}`: {reason}"));
                            None
                        }
                    }
                };
                if let Some(rel) = rel_path {
                    md_edits.push((
                        img.range.clone(),
                        format_rewritten_image(&img.alt, &img.title, &rel),
                    ));
                }
            } else {
                warnings.push(format!(
                    "image `{}` skipped (not a valid attachment or http(s) URL)",
                    img.dest_url
                ));
            }
        }

        // 3. Collect & render diagrams (PNG at width 1200 scale 3, optional SVG, source).
        let annotated_body = strip_front_matter(&m.markdown);
        let diagrams = surface::export::diagram_fences(annotated_body);
        let asset_svgs: HashMap<&str, &str> = m
            .assets
            .iter()
            .map(|a| (a.id.as_str(), a.svg.as_str()))
            .collect();

        // Locate each diagram's byte range & title in `clean_md` in order.
        let clean_ranges = match_diagram_ranges(&clean_md, &diagrams);

        let drawn_diagrams = futures::future::join_all(diagrams.iter().map(|f| {
            snapshot::render_gated(
                snapshot_live,
                &self.rt,
                f.lang.into(),
                &f.body,
                BUNDLE_DIAGRAM_WIDTH,
                snapshot::Appearance::Light,
                BUNDLE_DIAGRAM_SCALE,
            )
        }))
        .await;

        let mut diagram_entries: Vec<(ZipEntry, ManifestFile)> = Vec::new();
        for (i, ((fence, outcome), clean_loc)) in diagrams
            .iter()
            .zip(drawn_diagrams)
            .zip(clean_ranges)
            .enumerate()
        {
            let idx = (i + 1) as u32;
            let kind_str = fence.lang.as_str();
            let src_ext = diagram_source_ext(fence.lang);
            let caption = clean_loc.as_ref().and_then(|(_, title)| title.clone());
            let asset_svg = asset_svgs.get(fence.key.as_str()).copied();

            let mut rendered_png: Option<Vec<u8>> = None;
            let mut rendered_svg: Option<String> = None;

            match outcome {
                SnapshotOutcome::Done { png, svg, .. } => {
                    rendered_png = Some(png);
                    rendered_svg = svg.or_else(|| asset_svg.map(str::to_owned));
                }
                other => {
                    if let Some(svg) = asset_svg {
                        rendered_svg = Some(svg.to_owned());
                        match crate::svg::rasterize(svg.as_bytes()) {
                            Ok(r) => rendered_png = Some(r.png),
                            Err(e) => warnings.push(format!(
                                "diagram {idx:02} ({kind_str}): failed to rasterize SVG to PNG ({e})"
                            )),
                        }
                    } else {
                        warnings.push(format!(
                            "diagram {idx:02} ({kind_str}): PNG not rendered ({})",
                            snapshot_reason(&other)
                        ));
                    }
                }
            }

            if let Some(png) = rendered_png {
                let png_rel = format!("diagrams/{idx:02}-{kind_str}.png");
                diagram_entries.push((
                    ZipEntry {
                        rel_path: png_rel.clone(),
                        bytes: png,
                    },
                    ManifestFile {
                        path: png_rel.clone(),
                        kind: ManifestKind::Diagram,
                        role: ManifestRole::Render,
                        index: idx,
                        caption: caption.clone(),
                    },
                ));
                if let Some((range, _)) = clean_loc {
                    let alt = caption
                        .clone()
                        .unwrap_or_else(|| format!("diagram {idx:02}"));
                    let link = format!(
                        "\n\n![{}]({})",
                        escape_markdown_brackets(&alt),
                        format_markdown_dest(&png_rel)
                    );
                    md_edits.push((range.end..range.end, link));
                }
            }

            if let Some(svg) = rendered_svg {
                let svg_rel = format!("diagrams/{idx:02}-{kind_str}.svg");
                diagram_entries.push((
                    ZipEntry {
                        rel_path: svg_rel.clone(),
                        bytes: svg.into_bytes(),
                    },
                    ManifestFile {
                        path: svg_rel,
                        kind: ManifestKind::Diagram,
                        role: ManifestRole::Render,
                        index: idx,
                        caption: caption.clone(),
                    },
                ));
            }

            let src_rel = format!("diagrams/{idx:02}-{kind_str}.{src_ext}");
            diagram_entries.push((
                ZipEntry {
                    rel_path: src_rel.clone(),
                    bytes: fence.body.as_bytes().to_vec(),
                },
                ManifestFile {
                    path: src_rel,
                    kind: ManifestKind::Diagram,
                    role: ManifestRole::Source,
                    index: idx,
                    caption,
                },
            ));
        }

        // 4. Collect tables (PNG via json-render Table snapshot with Typst fallback, CSV, raw MD).
        let tables = parse_gfm_tables(&clean_md);
        let table_specs: Vec<Result<String, String>> = tables.iter().map(table_spec_json).collect();
        let drawn_tables = futures::future::join_all(table_specs.iter().map(|spec_res| async {
            match spec_res {
                Ok(spec_json) => Some(
                    snapshot::render_gated(
                        snapshot_live,
                        &self.rt,
                        snapshot::FenceLang::JsonRender,
                        spec_json,
                        BUNDLE_TABLE_WIDTH,
                        snapshot::Appearance::Light,
                        BUNDLE_TABLE_SCALE,
                    )
                    .await,
                ),
                Err(_) => None,
            }
        }))
        .await;

        let mut table_entries: Vec<(ZipEntry, ManifestFile)> = Vec::new();
        for (i, (tbl, outcome)) in tables.iter().zip(drawn_tables).enumerate() {
            let idx = (i + 1) as u32;

            let table_png = match outcome {
                Some(SnapshotOutcome::Done { png, .. }) => Ok(png),
                _ => {
                    let typst_src = table_to_typst(tbl);
                    pdf::render_typst_png(&typst_src, &self.fonts)
                        .await
                        .map_err(|e| format!("{e:#}"))
                }
            };
            match table_png {
                Ok(png) => {
                    let png_rel = format!("tables/{idx:02}.png");
                    table_entries.push((
                        ZipEntry {
                            rel_path: png_rel.clone(),
                            bytes: png,
                        },
                        ManifestFile {
                            path: png_rel,
                            kind: ManifestKind::Table,
                            role: ManifestRole::Render,
                            index: idx,
                            caption: None,
                        },
                    ));
                }
                Err(e) => warnings.push(format!("table {idx:02}: PNG not rendered ({e})")),
            }

            match table_to_csv(tbl) {
                Ok(csv_bytes) => {
                    let csv_rel = format!("tables/{idx:02}.csv");
                    table_entries.push((
                        ZipEntry {
                            rel_path: csv_rel.clone(),
                            bytes: csv_bytes,
                        },
                        ManifestFile {
                            path: csv_rel,
                            kind: ManifestKind::Table,
                            role: ManifestRole::Data,
                            index: idx,
                            caption: None,
                        },
                    ));
                }
                Err(e) => warnings.push(format!("table {idx:02}: CSV export failed ({e})")),
            }
            let md_rel = format!("tables/{idx:02}.md");
            table_entries.push((
                ZipEntry {
                    rel_path: md_rel.clone(),
                    bytes: tbl.raw_md.as_bytes().to_vec(),
                },
                ManifestFile {
                    path: md_rel,
                    kind: ManifestKind::Table,
                    role: ManifestRole::Source,
                    index: idx,
                    caption: None,
                },
            ));
        }

        // 5. Rewrite markdown with bundle-relative image and diagram links.
        let rewritten_md = apply_edits(&clean_md, md_edits);
        let md_rel = format!("{slug}.md");
        entries.push(ZipEntry {
            rel_path: md_rel.clone(),
            bytes: rewritten_md.into_bytes(),
        });
        manifest_files.push(ManifestFile {
            path: md_rel,
            kind: ManifestKind::Markdown,
            role: ManifestRole::Source,
            index: 1,
            caption: None,
        });

        for (entry, mf) in image_entries
            .into_iter()
            .chain(diagram_entries)
            .chain(table_entries)
        {
            entries.push(entry);
            manifest_files.push(mf);
        }

        // 6. Build manifest.json.
        let manifest = BundleManifest {
            version: 1,
            title: m.title.clone(),
            doc: m.doc.clone(),
            exported_at: chrono::Utc::now().to_rfc3339(),
            files: manifest_files,
            external_urls,
            warnings: warnings.clone(),
        };
        let manifest_bytes =
            serde_json::to_vec_pretty(&manifest).map_err(|e| format!("manifest json: {e}"))?;
        entries.push(ZipEntry {
            rel_path: "manifest.json".to_owned(),
            bytes: manifest_bytes,
        });

        // 7. Pack `.zip` archive with `<slug>/` prefix.
        let zip_bytes = build_zip(&slug, &entries)?;

        // 8. Write to `dest` or store as an `Archive` artifact.
        let Some(dest) = m.dest else {
            if zip_bytes.len() as u64 > max_artifact_bytes {
                return Err(format!(
                    "bundle archive is {}, exceeding the {} artifact limit; export with a destination path or use the desktop save dialog instead",
                    platform::fmt::bytes(zip_bytes.len() as u64),
                    platform::fmt::bytes(max_artifact_bytes),
                ));
            }
            create_dir(scratch).await?;
            let zip_name = format!("{slug}.zip");
            let zip_path = scratch.join(&zip_name);
            write(&zip_path, &zip_bytes).await?;
            let args = ShowArgs {
                path: Some(zip_path),
                name: Some(zip_name),
                title: Some(m.title),
                ..ShowArgs::default()
            };
            let (session, call_id) = m
                .record
                .unwrap_or_else(|| (EXPORT_SESSION, format!("export-{}", uuid::Uuid::now_v7())));
            let s = self.show_as(session, call_id, args, false).await?;
            warnings.extend(s.receipt.warnings);
            return Ok(ExportResult {
                artifact_id: Some(s.artifact.id),
                call_id: Some(s.artifact.call_id),
                pages,
                warnings,
                ..ExportResult::default()
            });
        };

        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        platform::files::write_private(&dest, &zip_bytes)
            .map_err(|e| format!("{}: {e}", dest.display()))?;
        Ok(ExportResult {
            path: Some(dest),
            pages,
            warnings,
            ..ExportResult::default()
        })
    }

    /// Resolve a validated attachment filename under `<data_dir>/attachments/` and return its
    /// original bytes.
    async fn read_attachment_bytes(&self, name: &str) -> Result<Vec<u8>, String> {
        let rel = Path::new("attachments").join(name);
        let real = mesh::resolve_attachment_file(&self.rt.data_dir, &self.rt.data_dir, &rel, None)
            .await
            .map_err(|e| format!("could not resolve attachment ({e})"))?;
        let canon_att = std::fs::canonicalize(mesh::attachments_dir(&self.rt.data_dir))
            .map_err(|e| format!("attachments directory unavailable ({e})"))?;
        if !real.starts_with(&canon_att) {
            return Err("path escapes attachments directory".to_owned());
        }
        let meta = tokio::fs::metadata(&real)
            .await
            .map_err(|e| format!("metadata error ({e})"))?;
        if !meta.is_file() {
            return Err("not a regular file".to_owned());
        }
        if meta.len() > crate::MAX_BYTES {
            return Err(format!(
                "exceeds {} attachment limit",
                platform::fmt::bytes(crate::MAX_BYTES)
            ));
        }
        tokio::fs::read(&real)
            .await
            .map_err(|e| format!("read error ({e})"))
    }
}

fn non_empty(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}

fn diagram_source_ext(lang: PictureLang) -> &'static str {
    match lang {
        PictureLang::Mermaid => "mmd",
        PictureLang::JsonRender => "json",
        PictureLang::Openui => "openui",
    }
}

fn snapshot_reason(outcome: &SnapshotOutcome) -> String {
    match outcome {
        SnapshotOutcome::NoRenderer => "no connected renderer".to_owned(),
        SnapshotOutcome::Failed(why) => format!("render failed: {why}"),
        SnapshotOutcome::TimedOut => "renderer timed out".to_owned(),
        SnapshotOutcome::Cancelled => "render cancelled".to_owned(),
        SnapshotOutcome::Done { .. } => "done".to_owned(),
    }
}

fn format_rewritten_image(alt: &str, title: &str, rel_path: &str) -> String {
    let alt = escape_markdown_brackets(alt);
    let dest = format_markdown_dest(rel_path);
    if let Some(t) = non_empty(title) {
        let escaped = t.replace('\\', "\\\\").replace('"', "\\\"");
        format!("![{alt}]({dest} \"{escaped}\")")
    } else {
        format!("![{alt}]({dest})")
    }
}

/// Match `diagrams` (extracted from annotated markdown) to their byte ranges and titles inside
/// `clean_md`, preserving order.
fn match_diagram_ranges(
    clean_md: &str,
    diagrams: &[surface::export::DiagramFence],
) -> Vec<Option<(Range<usize>, Option<String>)>> {
    let mut out = vec![None; diagrams.len()];
    let mut next = 0usize;
    for part in surface::picture_parts(clean_md) {
        let PicturePart::Picture(f) = part else {
            continue;
        };
        if !f.closed || next >= diagrams.len() {
            continue;
        }
        if diagrams[next].lang == f.lang && diagrams[next].body == f.body {
            out[next] = Some((f.range.clone(), f.title()));
            next += 1;
        }
    }
    out
}

/// Apply non-overlapping byte-range replacements/insertions to `text`.
fn apply_edits(text: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
    if edits.is_empty() {
        return text.to_owned();
    }
    edits.sort_by_key(|(r, _)| (r.start, r.end));
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for (range, replacement) in edits {
        if range.start < cursor || range.end > text.len() {
            continue;
        }
        out.push_str(&text[cursor..range.start]);
        out.push_str(&replacement);
        cursor = range.end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// Strip `<!-- id -->` / `<!-- id by ... -->` document block annotations outside fenced code blocks.
fn strip_doc_annotations(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut fence: Option<(u8, usize)> = None;
    for line in md.split_inclusive('\n') {
        if let Some((marker, len)) = fence {
            out.push_str(line);
            if is_closing_fence(line, marker, len) {
                fence = None;
            }
            continue;
        }
        if let Some(opened) = opening_fence(line) {
            fence = Some(opened);
            out.push_str(line);
            continue;
        }
        if !is_annotation_line(line) {
            out.push_str(line);
        }
    }
    out
}

fn unindented(line: &str) -> Option<&str> {
    let n = line.bytes().take_while(|b| *b == b' ').count();
    (n <= 3).then_some(&line[n..])
}

fn opening_fence(line: &str) -> Option<(u8, usize)> {
    let line = unindented(line)?;
    let marker = *line.as_bytes().first()?;
    if marker != b'`' && marker != b'~' {
        return None;
    }
    let len = line.bytes().take_while(|b| *b == marker).count();
    let rest = &line[len..];
    if len < 3 || (marker == b'`' && rest.contains('`')) {
        return None;
    }
    Some((marker, len))
}

fn is_closing_fence(line: &str, marker: u8, len: usize) -> bool {
    unindented(line).is_some_and(|l| {
        let n = l.bytes().take_while(|b| *b == marker).count();
        n >= len && l[n..].trim().is_empty()
    })
}

fn is_annotation_line(line: &str) -> bool {
    let Some(inner) = line
        .trim()
        .strip_prefix("<!--")
        .and_then(|s| s.strip_suffix("-->"))
        .map(str::trim)
    else {
        return false;
    };
    let Some(id) = inner.split_whitespace().next() else {
        return false;
    };
    let rest = inner[id.len()..].trim_start();
    rest.is_empty() || rest.starts_with("by ")
}

/// Parse every GFM table outside code blocks from `md`.
pub(crate) fn parse_gfm_tables(md: &str) -> Vec<ParsedTable> {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let mut tables = Vec::new();
    let mut table_start: Option<usize> = None;
    let mut headers: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut current_cell = String::new();
    let mut in_cell = false;

    for (ev, range) in Parser::new_ext(md, opts).into_offset_iter() {
        match ev {
            Event::Start(Tag::Table(_)) => {
                table_start = Some(range.start);
                headers.clear();
                rows.clear();
                current_row.clear();
                current_cell.clear();
                in_cell = false;
            }
            Event::Start(Tag::TableHead) | Event::Start(Tag::TableRow) => {
                current_row.clear();
            }
            Event::End(TagEnd::TableHead) => {
                headers = std::mem::take(&mut current_row);
            }
            Event::End(TagEnd::TableRow) => {
                rows.push(std::mem::take(&mut current_row));
            }
            Event::Start(Tag::TableCell) => {
                current_cell.clear();
                in_cell = true;
            }
            Event::End(TagEnd::TableCell) => {
                current_row.push(current_cell.trim().to_owned());
                current_cell.clear();
                in_cell = false;
            }
            Event::Text(t) | Event::Code(t) if in_cell => {
                current_cell.push_str(&t);
            }
            Event::SoftBreak | Event::HardBreak if in_cell => {
                current_cell.push(' ');
            }
            Event::End(TagEnd::Table) => {
                if let Some(start) = table_start.take() {
                    let cols = headers.len();
                    let normalized_rows = rows
                        .drain(..)
                        .map(|mut r| {
                            r.resize(cols, String::new());
                            r
                        })
                        .collect();
                    let raw_md = md.get(start..range.end).unwrap_or("").to_owned();
                    tables.push(ParsedTable {
                        headers: std::mem::take(&mut headers),
                        rows: normalized_rows,
                        raw_md,
                    });
                }
            }
            _ => {}
        }
    }
    tables
}

/// Build a valid `json-render` spec containing a single `Table` component for `table`.
pub(crate) fn table_spec_json(table: &ParsedTable) -> Result<String, String> {
    if table.headers.is_empty() {
        return Err("table has no columns".to_owned());
    }
    let mut elements = BTreeMap::new();
    elements.insert(
        "table".to_owned(),
        surface::Element {
            component: surface::Component::Table(surface::TableProps {
                columns: table.headers.clone(),
                rows: table.rows.clone(),
            }),
            children: Vec::new(),
        },
    );
    let spec = surface::Spec {
        root: "table".to_owned(),
        elements,
    };
    serde_json::to_string(&spec).map_err(|e| e.to_string())
}

/// Build a self-contained single-page Typst document rendering `table` (fallback when no client
/// snapshot renderer is connected).
fn table_to_typst(table: &ParsedTable) -> String {
    let cols = table.headers.len().max(1);
    let mut out = String::from(
        "#set page(width: auto, height: auto, margin: 16pt, fill: white)\n\
         #set text(font: (\"Newsreader\", \"Libertinus Serif\", \"New Computer Modern\"), size: 11pt, fill: rgb(\"#1a1612\"))\n\
         #set table(\n\
           stroke: 0.5pt + rgb(\"#d4d0c8\"),\n\
           inset: (x: 10pt, y: 7pt),\n\
           fill: (_, y) => if y == 0 { rgb(\"#f5f3ef\") } else if calc.odd(y) { white } else { rgb(\"#faf9f6\") },\n\
         )\n\
         #show table.cell.where(y: 0): strong\n",
    );
    out.push_str(&format!("#table(\n  columns: {cols},\n"));
    for cell in &table.headers {
        out.push_str("  [#(\"");
        push_typst_string_escaped(&mut out, cell);
        out.push_str("\")],\n");
    }
    for row in &table.rows {
        for cell in row {
            out.push_str("  [#(\"");
            push_typst_string_escaped(&mut out, cell);
            out.push_str("\")],\n");
        }
    }
    out.push_str(")\n");
    out
}

fn push_typst_string_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
}

/// Serialize `table` to RFC 4180 CSV bytes.
pub(crate) fn table_to_csv(table: &ParsedTable) -> Result<Vec<u8>, String> {
    let mut wtr = csv::Writer::from_writer(Vec::new());
    wtr.write_record(&table.headers)
        .map_err(|e| e.to_string())?;
    for row in &table.rows {
        wtr.write_record(row).map_err(|e| e.to_string())?;
    }
    wtr.into_inner().map_err(|e| e.to_string())
}

fn compression_for(rel_path: &str) -> CompressionMethod {
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "pdf") => CompressionMethod::Stored,
        _ => CompressionMethod::Deflated,
    }
}

fn build_zip(slug: &str, entries: &[ZipEntry]) -> Result<Vec<u8>, String> {
    let cursor = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(cursor);
    for entry in entries {
        let full_path = format!("{slug}/{}", entry.rel_path);
        let opts = SimpleFileOptions::default()
            .compression_method(compression_for(&entry.rel_path))
            .unix_permissions(0o644);
        zip.start_file(&full_path, opts)
            .map_err(|e| format!("zip start `{full_path}`: {e}"))?;
        zip.write_all(&entry.bytes)
            .map_err(|e| format!("zip write `{full_path}`: {e}"))?;
    }
    let cursor = zip.finish().map_err(|e| format!("zip finish: {e}"))?;
    Ok(cursor.into_inner())
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::sync::{Arc, Mutex};

    use kameo::actor::Spawn;
    use kameo::message::{Context, Message};
    use runtime::Runtime;
    use zip::ZipArchive;

    use super::*;
    use crate::export::ExportFormat;
    use crate::snapshot::{Client, FenceLang, FenceSnapshotAnswer, FenceSnapshotRequested, answer};
    use crate::Kind;

    const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 40" width="120" height="40"><rect width="120" height="40" fill="#2471a3"/></svg>"##;

    fn sample_png() -> Vec<u8> {
        crate::svg::rasterize(SVG.as_bytes()).unwrap().png
    }

    async fn open() -> (State, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let state = State::open(dir.path(), rt, Vec::new()).await.unwrap();
        (state, dir)
    }

    fn read_zip_entries(bytes: &[u8]) -> HashMap<String, (Vec<u8>, CompressionMethod)> {
        let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut map = HashMap::new();
        for i in 0..archive.len() {
            let mut file = archive.by_index(i).unwrap();
            let name = file.name().unwrap().into_owned();
            let method = file.compression();
            let mut buf = Vec::new();
            file.read_to_end(&mut buf).unwrap();
            map.insert(name, (buf, method));
        }
        map
    }

    #[derive(kameo::Actor)]
    struct FakePainter {
        seen: Arc<Mutex<Vec<FenceSnapshotRequested>>>,
        include_svg: bool,
    }

    impl Message<FenceSnapshotRequested> for FakePainter {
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
                    svg: (self.include_svg && m.lang == FenceLang::Mermaid).then_some(svg),
                },
            );
        }
    }

    fn sample_note_annotated() -> String {
        concat!(
            "<!-- h1 -->\n",
            "# Q3 Review\n\n",
            "<!-- p1 -->\n",
            "![Architecture](attachments/arch.png)\n\n",
            "<!-- p2 -->\n",
            "![External](https://example.com/banner.png)\n\n",
            "<!-- d1 -->\n",
            "```mermaid\n",
            "graph LR\n",
            "  A --> B\n",
            "```\n\n",
            "<!-- t1 -->\n",
            "| Metric | Value |\n",
            "| --- | --- |\n",
            "| Latency | 12ms |\n",
            "| Errors | 0 |\n",
        )
        .to_owned()
    }

    #[tokio::test]
    async fn bundle_export_no_renderer_produces_zip_with_sources_csv_md_and_warnings() {
        let (state, dir) = open().await;
        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();
        let png = sample_png();
        std::fs::write(att_dir.join("arch.png"), &png).unwrap();

        let dest = dir.path().join("out").join("q3-review.zip");
        let r = state
            .export_doc_gated(
                ExportDoc {
                    title: "Q3 Review".into(),
                    format: ExportFormat::Bundle,
                    markdown: sample_note_annotated(),
                    dest: Some(dest.clone()),
                    assets: Vec::new(),
                    record: None,
                    doc: Some("note:q3-review".into()),
                    clean_markdown: None,
                },
                false,
            )
            .await
            .unwrap();

        assert_eq!(r.path.as_deref(), Some(dest.as_path()));
        assert!(r.pages.unwrap() >= 1);
        assert!(
            r.warnings
                .iter()
                .any(|w| w.contains("diagram 01") && w.contains("no connected renderer")),
            "expected no-renderer warning, got {:?}",
            r.warnings
        );

        let zip_bytes = std::fs::read(&dest).unwrap();
        let files = read_zip_entries(&zip_bytes);
        let slug = "Q3 Review";

        // Expected files present (tables/01.png comes from the Typst fallback when no renderer).
        for expected in [
            format!("{slug}/{slug}.pdf"),
            format!("{slug}/{slug}.md"),
            format!("{slug}/images/01-arch.png"),
            format!("{slug}/diagrams/01-mermaid.mmd"),
            format!("{slug}/tables/01.png"),
            format!("{slug}/tables/01.csv"),
            format!("{slug}/tables/01.md"),
            format!("{slug}/manifest.json"),
        ] {
            assert!(
                files.contains_key(&expected),
                "missing `{expected}`; keys: {:?}",
                files.keys().collect::<Vec<_>>()
            );
        }

        // Typst fallback produced a valid, Stored PNG for table 01.
        assert!(
            files[&format!("{slug}/tables/01.png")]
                .0
                .starts_with(&[0x89, b'P', b'N', b'G'])
        );
        assert_eq!(
            files[&format!("{slug}/tables/01.png")].1,
            CompressionMethod::Stored
        );

        // Compression methods: Stored for pdf/png, Deflated for text.
        assert_eq!(
            files[&format!("{slug}/{slug}.pdf")].1,
            CompressionMethod::Stored
        );
        assert_eq!(
            files[&format!("{slug}/images/01-arch.png")].1,
            CompressionMethod::Stored
        );
        assert_eq!(
            files[&format!("{slug}/{slug}.md")].1,
            CompressionMethod::Deflated
        );
        assert_eq!(
            files[&format!("{slug}/manifest.json")].1,
            CompressionMethod::Deflated
        );

        // PDF starts with %PDF; image bytes are exact original bytes.
        assert!(files[&format!("{slug}/{slug}.pdf")].0.starts_with(b"%PDF"));
        assert_eq!(files[&format!("{slug}/images/01-arch.png")].0, png);

        // Diagram source matches fence body.
        assert_eq!(
            String::from_utf8(files[&format!("{slug}/diagrams/01-mermaid.mmd")].0.clone())
                .unwrap(),
            "graph LR\n  A --> B\n"
        );

        // Table CSV & MD contents.
        assert_eq!(
            String::from_utf8(files[&format!("{slug}/tables/01.csv")].0.clone()).unwrap(),
            "Metric,Value\nLatency,12ms\nErrors,0\n"
        );
        let tbl_md =
            String::from_utf8(files[&format!("{slug}/tables/01.md")].0.clone()).unwrap();
        assert!(tbl_md.contains("| Metric | Value |"), "{tbl_md}");

        // Rewritten Markdown: annotations stripped, attachment rewritten, external URL untouched,
        // mermaid source preserved, table inline.
        let md = String::from_utf8(files[&format!("{slug}/{slug}.md")].0.clone()).unwrap();
        assert!(!md.contains("<!-- h1 -->"), "{md}");
        assert!(md.contains("![Architecture](images/01-arch.png)"), "{md}");
        assert!(
            md.contains("![External](https://example.com/banner.png)"),
            "{md}"
        );
        assert!(md.contains("```mermaid\ngraph LR\n  A --> B\n```"), "{md}");
        assert!(md.contains("| Metric | Value |"), "{md}");

        // Manifest check.
        let manifest: BundleManifest =
            serde_json::from_slice(&files[&format!("{slug}/manifest.json")].0).unwrap();
        assert_eq!(manifest.version, 1);
        assert_eq!(manifest.title, "Q3 Review");
        assert_eq!(manifest.doc.as_deref(), Some("note:q3-review"));
        assert!(!manifest.exported_at.is_empty());
        assert_eq!(
            manifest.external_urls,
            vec!["https://example.com/banner.png".to_owned()]
        );
        assert!(
            manifest
                .warnings
                .iter()
                .any(|w| w.contains("diagram 01") && w.contains("no connected renderer"))
        );
        assert!(manifest.files.iter().any(|f| {
            f.path == "images/01-arch.png"
                && f.kind == ManifestKind::Image
                && f.role == ManifestRole::Source
                && f.index == 1
                && f.caption.as_deref() == Some("Architecture")
        }));
    }

    #[tokio::test]
    async fn bundle_export_with_renderer_includes_diagram_png_and_rewrites_md_link() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let painter = FakePainter::spawn(FakePainter {
            seen: seen.clone(),
            include_svg: true,
        });
        rt.subscribe::<FakePainter, FenceSnapshotRequested>(&painter)
            .await;
        let state = State::open(dir.path(), rt, Vec::new()).await.unwrap();

        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();
        std::fs::write(att_dir.join("arch.png"), sample_png()).unwrap();

        let dest = dir.path().join("rendered.zip");
        let r = state
            .export_doc_gated(
                ExportDoc {
                    title: "Q3 Review".into(),
                    format: ExportFormat::Bundle,
                    markdown: sample_note_annotated(),
                    dest: Some(dest.clone()),
                    assets: Vec::new(),
                    record: None,
                    doc: Some("note:q3-review".into()),
                    clean_markdown: None,
                },
                true,
            )
            .await
            .unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);

        let files = read_zip_entries(&std::fs::read(&dest).unwrap());
        let slug = "Q3 Review";
        let png_key = format!("{slug}/diagrams/01-mermaid.png");
        assert!(files.contains_key(&png_key), "missing {png_key}");
        assert!(files[&png_key].0.starts_with(&[0x89, b'P', b'N', b'G']));
        assert_eq!(files[&png_key].1, CompressionMethod::Stored);

        let svg_key = format!("{slug}/diagrams/01-mermaid.svg");
        assert!(files.contains_key(&svg_key), "missing {svg_key}");
        assert!(
            String::from_utf8(files[&svg_key].0.clone())
                .unwrap()
                .starts_with("<svg")
        );
        assert_eq!(files[&svg_key].1, CompressionMethod::Deflated);

        // Renderer received high-res 1200px scale 3 request for the diagram AND 960px scale 3
        // json-render Table request for table 01.
        {
            let seen = seen.lock().unwrap();
            assert!(
                seen.iter()
                    .any(|req| req.lang == FenceLang::Mermaid && req.width == 1200 && req.scale == 3),
                "expected 1200px scale 3 mermaid request, got {seen:?}"
            );
            let tbl_req = seen
                .iter()
                .find(|req| {
                    req.lang == FenceLang::JsonRender && req.width == 960 && req.scale == 3
                })
                .expect("expected 960px scale 3 json-render table request");
            let parsed = surface::parse(&tbl_req.source).expect("table spec must validate");
            let root = parsed.spec.elements.get(&parsed.spec.root).unwrap();
            assert_eq!(
                root.component,
                surface::Component::Table(surface::TableProps {
                    columns: vec!["Metric".into(), "Value".into()],
                    rows: vec![
                        vec!["Latency".into(), "12ms".into()],
                        vec!["Errors".into(), "0".into()],
                    ],
                })
            );
        }
        let tbl_png_key = format!("{slug}/tables/01.png");
        assert!(files.contains_key(&tbl_png_key), "missing {tbl_png_key}");
        assert!(files[&tbl_png_key].0.starts_with(&[0x89, b'P', b'N', b'G']));
        assert_eq!(files[&tbl_png_key].1, CompressionMethod::Stored);

        // Rewritten markdown keeps fence AND inserts link to rendered diagram PNG.
        let md = String::from_utf8(files[&format!("{slug}/{slug}.md")].0.clone()).unwrap();
        assert!(
            md.contains(
                "```mermaid\ngraph LR\n  A --> B\n```\n\n![diagram 01](diagrams/01-mermaid.png)"
            ),
            "{md}"
        );
        // Verify the complete sorted zip listing matches the bundle contract.
        let mut listing: Vec<String> = files.keys().cloned().collect();
        listing.sort();
        assert_eq!(
            listing,
            vec![
                format!("{slug}/{slug}.md"),
                format!("{slug}/{slug}.pdf"),
                format!("{slug}/diagrams/01-mermaid.mmd"),
                format!("{slug}/diagrams/01-mermaid.png"),
                format!("{slug}/diagrams/01-mermaid.svg"),
                format!("{slug}/images/01-arch.png"),
                format!("{slug}/manifest.json"),
                format!("{slug}/tables/01.csv"),
                format!("{slug}/tables/01.md"),
                format!("{slug}/tables/01.png"),
            ]
        );
    }

    #[tokio::test]
    async fn bundle_export_older_client_without_svg_writes_png_without_svg() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let painter = FakePainter::spawn(FakePainter {
            seen,
            include_svg: false,
        });
        rt.subscribe::<FakePainter, FenceSnapshotRequested>(&painter)
            .await;
        let state = State::open(dir.path(), rt, Vec::new()).await.unwrap();

        let dest = dir.path().join("no-svg.zip");
        let md = "# Flow\n\n```mermaid\ngraph LR\n  A --> B\n```\n";
        let r = state
            .export_doc_gated(
                ExportDoc {
                    title: "Flow".into(),
                    format: ExportFormat::Bundle,
                    markdown: md.into(),
                    dest: Some(dest.clone()),
                    assets: Vec::new(),
                    record: None,
                    doc: None,
                    clean_markdown: None,
                },
                true,
            )
            .await
            .unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let files = read_zip_entries(&std::fs::read(&dest).unwrap());
        assert!(files.contains_key("Flow/diagrams/01-mermaid.png"));
        assert!(files.contains_key("Flow/diagrams/01-mermaid.mmd"));
        assert!(!files.contains_key("Flow/diagrams/01-mermaid.svg"));
    }

    #[tokio::test]
    async fn bundle_export_without_dest_stores_archive_artifact_and_enforces_size_cap() {
        let (state, dir) = open().await;
        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();
        std::fs::write(att_dir.join("arch.png"), sample_png()).unwrap();

        let r = state
            .export_doc_gated(
                ExportDoc {
                    title: "Q3 Review".into(),
                    format: ExportFormat::Bundle,
                    markdown: sample_note_annotated(),
                    dest: None,
                    assets: Vec::new(),
                    record: None,
                    doc: Some("note:q3-review".into()),
                    clean_markdown: None,
                },
                false,
            )
            .await
            .unwrap();
        let call_id = r.call_id.unwrap();
        let a = state.record(&call_id).await.unwrap();
        assert_eq!(a.kind, Kind::Archive);
        assert_eq!(a.name, "Q3 Review.zip");
        assert!(r.pages.unwrap() >= 1);

        // Enforce size cap when dest is None.
        let scratch = dir.path().join("cap-scratch");
        let err = state
            .export_bundle(
                ExportDoc {
                    title: "Q3 Review".into(),
                    format: ExportFormat::Bundle,
                    markdown: sample_note_annotated(),
                    dest: None,
                    assets: Vec::new(),
                    record: None,
                    doc: None,
                    clean_markdown: None,
                },
                &scratch,
                false,
                64,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("exceeding") && err.contains("destination path"),
            "unexpected size-cap error: {err}"
        );
    }

    #[test]
    fn strip_doc_annotations_preserves_comments_inside_code_fences() {
        let md = "<!-- a -->\n# Title\n\n```html\n<!-- keep-me -->\n```\n\n<!-- b by Sky -->\nBody\n";
        let stripped = strip_doc_annotations(md);
        assert_eq!(
            stripped,
            "# Title\n\n```html\n<!-- keep-me -->\n```\n\nBody\n"
        );
    }

    #[tokio::test]
    async fn bundle_table_special_chars_escape_for_csv_and_typst_fallback() {
        let (state, dir) = open().await;
        let md = concat!(
            "# Special Table\n\n",
            "| Key | Value |\n",
            "| --- | --- |\n",
            "| price | $100, \"quoted\" |\n",
            "| markup | #hash *star* a_b <tag> \\\\slash |\n",
        );
        let dest = dir.path().join("special.zip");
        let r = state
            .export_doc_gated(
                ExportDoc {
                    title: "Special Table".into(),
                    format: ExportFormat::Bundle,
                    markdown: md.into(),
                    dest: Some(dest.clone()),
                    assets: Vec::new(),
                    record: None,
                    doc: None,
                    clean_markdown: None,
                },
                false,
            )
            .await
            .unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);

        let files = read_zip_entries(&std::fs::read(&dest).unwrap());
        let png = &files["Special Table/tables/01.png"].0;
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
        let csv_text = String::from_utf8(files["Special Table/tables/01.csv"].0.clone()).unwrap();
        assert!(csv_text.contains("\"$100, \"\"quoted\"\"\""), "{csv_text}");
    }

    #[test]
    fn export_format_bundle_serializes_lowercase() {
        assert_eq!(
            serde_json::to_string(&ExportFormat::Bundle).unwrap(),
            "\"bundle\""
        );
        let parsed: ExportFormat = serde_json::from_str("\"bundle\"").unwrap();
        assert_eq!(parsed, ExportFormat::Bundle);
    }
}
