//! Note bundle export: `.zip` archive containing the note's PDF, rewritten Markdown,
//! original attachment images, attached files, rendered diagrams + sources, tables (CSV / MD / PNG), and a manifest.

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
    EXPORT_SESSION, ExportDoc, ExportResult, MarkdownLink, create_dir, escape_html_attr,
    escape_markdown_brackets, extract_attachment_name, file_stem, find_html_images,
    find_html_links, find_markdown_images, find_markdown_links, format_markdown_dest,
    is_external_http_url, strip_front_matter, strip_html_tags, write,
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
    File,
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
    Original,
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

        // 2a. Also collect raw-HTML `<img src="…">` images (captioned/sized/aligned images).
        for img in &find_html_images(&clean_md) {
            if is_external_http_url(&img.src) {
                if !external_urls.iter().any(|u| u == &img.src) {
                    external_urls.push(img.src.clone());
                }
                continue;
            }
            if let Some(name) = extract_attachment_name(&self.rt.data_dir, &img.src) {
                let rel_path = if let Some(existing) = image_map.get(name) {
                    Some(existing.clone())
                } else {
                    match self.read_attachment_bytes(name).await {
                        Ok(bytes) => {
                            let idx = (image_entries.len() + 1) as u32;
                            let rel = format!("images/{idx:02}-{name}");
                            let caption = non_empty(&img.caption)
                                .or_else(|| non_empty(&img.alt))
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
                    md_edits.push((img.src_value_range.clone(), escape_html_attr(&rel)));
                }
            } else {
                warnings.push(format!(
                    "image `{}` skipped (not a valid attachment or http(s) URL)",
                    img.src
                ));
            }
        }

        // 2b. Collect attached files referenced by markdown links (`attachments/<name>`).
        let found_links = find_markdown_links(&clean_md);
        let mut file_map: HashMap<String, Option<String>> = HashMap::new();
        let mut file_entries: Vec<(ZipEntry, ManifestFile)> = Vec::new();

        for link in &found_links {
            let Some(name) = extract_attachment_name(&self.rt.data_dir, &link.dest_url) else {
                continue;
            };
            let rel_path = if let Some(existing) = file_map.get(name) {
                existing.clone()
            } else {
                match self.read_attachment_bytes(name).await {
                    Ok(bytes) => {
                        let idx = (file_entries.len() + 1) as u32;
                        let sanitized = sanitize_bundle_filename(&link.text, name);
                        let rel = format!("files/{idx:02}-{sanitized}");
                        let caption = file_caption(&link.text, &link.title, name);
                        file_entries.push((
                            ZipEntry {
                                rel_path: rel.clone(),
                                bytes,
                            },
                            ManifestFile {
                                path: rel.clone(),
                                kind: ManifestKind::File,
                                role: ManifestRole::Original,
                                index: idx,
                                caption: Some(caption),
                            },
                        ));
                        self.collect_model_sidecars(name, &rel, idx, &mut file_entries)
                            .await;
                        file_map.insert(name.to_owned(), Some(rel.clone()));
                        Some(rel)
                    }
                    Err(reason) => {
                        warnings.push(format!("file `{name}`: {reason}"));
                        file_map.insert(name.to_owned(), None);
                        None
                    }
                }
            };
            if let Some(rel) = rel_path
                && let Some(edit) = link_rewrite_edit(&clean_md, link, &rel)
            {
                md_edits.push(edit);
            }
        }

        // 2c. Also collect raw-HTML `<a href="attachments/…">` file blocks (captioned/colored files).
        for link in &find_html_links(&clean_md) {
            let Some(name) = extract_attachment_name(&self.rt.data_dir, &link.href) else {
                continue;
            };
            let rel_path = if let Some(existing) = file_map.get(name) {
                existing.clone()
            } else {
                match self.read_attachment_bytes(name).await {
                    Ok(bytes) => {
                        let idx = (file_entries.len() + 1) as u32;
                        let sanitized = sanitize_bundle_filename(&link.text, name);
                        let rel = format!("files/{idx:02}-{sanitized}");
                        let caption = file_caption(&link.text, &link.caption, name);
                        file_entries.push((
                            ZipEntry {
                                rel_path: rel.clone(),
                                bytes,
                            },
                            ManifestFile {
                                path: rel.clone(),
                                kind: ManifestKind::File,
                                role: ManifestRole::Original,
                                index: idx,
                                caption: Some(caption),
                            },
                        ));
                        self.collect_model_sidecars(name, &rel, idx, &mut file_entries)
                            .await;
                        file_map.insert(name.to_owned(), Some(rel.clone()));
                        Some(rel)
                    }
                    Err(reason) => {
                        warnings.push(format!("file `{name}`: {reason}"));
                        file_map.insert(name.to_owned(), None);
                        None
                    }
                }
            };
            if let Some(rel) = rel_path {
                md_edits.push((link.href_value_range.clone(), escape_html_attr(&rel)));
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

        // 5. Rewrite markdown with bundle-relative image, file, and diagram links.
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
            .chain(file_entries)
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
            let prov = crate::store::Provenance {
                source_doc: m.doc,
                notebook: None,
            };
            let s = self
                .show_with_provenance(session, call_id, args, false, prov)
                .await?;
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

    /// When an attached file is a 3D model, bundle any sibling `.preview.png` and
    /// `.source.forma` sidecars stored beside it in `attachments/` (236 §8.1, §13 P1).
    async fn collect_model_sidecars(
        &self,
        attachment_name: &str,
        rel_path: &str,
        index: u32,
        out: &mut Vec<(ZipEntry, ManifestFile)>,
    ) {
        if crate::kind::of(attachment_name) != crate::Kind::Model {
            return;
        }
        let stem = Path::new(attachment_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(attachment_name);
        for (candidates, suffix, role) in [
            (
                vec![
                    format!("{attachment_name}.preview.png"),
                    format!("{stem}.preview.png"),
                ],
                ".preview.png",
                ManifestRole::Render,
            ),
            (
                vec![
                    format!("{attachment_name}.source.forma"),
                    format!("{stem}.source.forma"),
                    format!("{stem}.forma"),
                ],
                ".source.forma",
                ManifestRole::Source,
            ),
        ] {
            for cand in candidates {
                if let Ok(bytes) = self.read_attachment_bytes(&cand).await {
                    let sidecar_rel = format!("{rel_path}{suffix}");
                    out.push((
                        ZipEntry {
                            rel_path: sidecar_rel.clone(),
                            bytes,
                        },
                        ManifestFile {
                            path: sidecar_rel,
                            kind: ManifestKind::File,
                            role,
                            index,
                            caption: None,
                        },
                    ));
                    break;
                }
            }
        }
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
        PictureLang::Model3d => "scene3d",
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

/// Maximum character length for the sanitized filename inside `<slug>/files/<nn>-<name>`.
const MAX_BUNDLE_FILENAME_CHARS: usize = 120;

fn file_caption(link_text: &str, title: &str, attachment_name: &str) -> String {
    let trimmed = link_text.trim();
    let usable_text = non_empty(trimmed).filter(|s| {
        s.strip_prefix("./")
            .unwrap_or(s)
            .strip_prefix("attachments/")
            != Some(attachment_name)
    });
    usable_text
        .or_else(|| non_empty(title))
        .unwrap_or(attachment_name)
        .to_owned()
}

fn split_valid_ext(s: &str) -> Option<(&str, &str)> {
    let (stem, ext) = s.rsplit_once('.')?;
    if !stem.is_empty()
        && !ext.is_empty()
        && ext.len() <= 16
        && ext.chars().all(|c| c.is_ascii_alphanumeric())
        && ext.chars().any(|c| c.is_ascii_alphabetic())
    {
        Some((stem, ext))
    } else {
        None
    }
}

fn clean_filename_component(raw: &str) -> String {
    let replaced: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '\0') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let mut s = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    while s.contains("..") {
        s = s.replace("..", ".");
    }
    s.trim_matches(|c: char| c == '.' || c.is_whitespace())
        .to_owned()
}

fn cap_filename_preserving_ext(name: &str, max_chars: usize) -> String {
    if name.chars().count() <= max_chars {
        return name.to_owned();
    }
    if let Some((stem, ext)) = split_valid_ext(name) {
        let ext_part_len = 1 + ext.len();
        if ext_part_len < max_chars {
            let max_stem = max_chars - ext_part_len;
            let truncated: String = stem.chars().take(max_stem).collect();
            let trimmed = truncated.trim_end_matches(|c: char| c == '.' || c.is_whitespace());
            if !trimmed.is_empty() {
                return format!("{trimmed}.{ext}");
            }
        }
    }
    let truncated: String = name.chars().take(max_chars).collect();
    truncated
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
        .to_owned()
}

/// Sanitize the link text into a zip-safe filename (no `/`, `\`, `..`, control chars; capped at
/// [`MAX_BUNDLE_FILENAME_CHARS`]), preserving its extension (or inheriting the attachment's
/// extension when the link text has none) and falling back to `attachment_name`.
fn sanitize_bundle_filename(link_text: &str, attachment_name: &str) -> String {
    let trimmed = link_text.trim();
    let raw_for_name = match trimmed
        .strip_prefix("./")
        .unwrap_or(trimmed)
        .strip_prefix("attachments/")
    {
        Some(rest) if rest == attachment_name => "",
        _ => trimmed,
    };

    let mut candidate = clean_filename_component(raw_for_name);
    let fallback = clean_filename_component(attachment_name);
    let fallback_ext = split_valid_ext(&fallback).map(|(_, ext)| ext);

    if candidate.is_empty() {
        candidate = if fallback.is_empty() {
            "file".to_owned()
        } else {
            fallback.clone()
        };
    } else if split_valid_ext(&candidate).is_none()
        && let Some(ext) = fallback_ext
    {
        candidate.push('.');
        candidate.push_str(ext);
    }

    let capped = cap_filename_preserving_ext(&candidate, MAX_BUNDLE_FILENAME_CHARS);
    if capped.is_empty() {
        let capped_fb = cap_filename_preserving_ext(&fallback, MAX_BUNDLE_FILENAME_CHARS);
        if capped_fb.is_empty() {
            "file".to_owned()
        } else {
            capped_fb
        }
    } else {
        capped
    }
}

fn format_link_dest_tail(title: &str, rel_path: &str) -> String {
    let dest = format_markdown_dest(rel_path);
    if let Some(t) = non_empty(title) {
        let escaped = t.replace('\\', "\\\\").replace('"', "\\\"");
        format!("]({dest} \"{escaped}\")")
    } else {
        format!("]({dest})")
    }
}

fn format_rewritten_link(label: &str, title: &str, rel_path: &str) -> String {
    let label = escape_markdown_brackets(label);
    format!("[{label}{}", format_link_dest_tail(title, rel_path))
}

fn link_rewrite_edit(
    md: &str,
    link: &MarkdownLink,
    rel_path: &str,
) -> Option<(Range<usize>, String)> {
    if let Some(img_end) = link.last_image_end {
        // Link wraps an image: rewrite only the inline `](dest ...)` tail after the image so we
        // never overlap with an image rewrite edit inside the link label.
        let tail = md.get(img_end..link.range.end)?;
        let rel_open = tail.find("](")?;
        let start = img_end + rel_open;
        return Some((
            start..link.range.end,
            format_link_dest_tail(&link.title, rel_path),
        ));
    }
    Some((
        link.range.clone(),
        format_rewritten_link(&link.text, &link.title, rel_path),
    ))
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
    let mut html_block_start: Option<usize> = None;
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
            Event::Start(Tag::HtmlBlock) => {
                html_block_start = Some(range.start);
            }
            Event::End(TagEnd::HtmlBlock) => {
                if let Some(start) = html_block_start.take()
                    && let Some(chunk) = md.get(start..range.end)
                {
                    tables.extend(parse_html_tables(chunk));
                }
            }
            _ => {}
        }
    }
    tables
}

/// Extract `<table ...>...</table>` blocks from a raw-HTML markdown block into [`ParsedTable`].
fn parse_html_tables(html: &str) -> Vec<ParsedTable> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel_start) = lower[pos..].find("<table") {
        let start = pos + rel_start;
        let after_name = start + 6;
        if !lower[after_name..]
            .chars()
            .next()
            .is_some_and(|c| c == '>' || c.is_whitespace())
        {
            pos = after_name;
            continue;
        }
        let Some(rel_end) = lower[after_name..].find("</table>") else {
            break;
        };
        let end = after_name + rel_end + "</table>".len();
        let raw_table = &html[start..end];
        let raw_lower = &lower[start..end];
        let mut all_rows: Vec<Vec<String>> = Vec::new();
        let mut rpos = 0usize;
        while let Some(r_rel) = raw_lower[rpos..].find("<tr") {
            let r_start = rpos + r_rel;
            let Some(r_gt) = raw_lower[r_start..].find('>') else {
                break;
            };
            let r_body = r_start + r_gt + 1;
            let Some(r_close) = raw_lower[r_body..].find("</tr>") else {
                break;
            };
            let row_slice = &raw_table[r_body..r_body + r_close];
            let row_lower = &raw_lower[r_body..r_body + r_close];
            let mut cells = Vec::new();
            let mut cpos = 0usize;
            while cpos < row_lower.len() {
                let next_th = row_lower[cpos..].find("<th");
                let next_td = row_lower[cpos..].find("<td");
                let next = match (next_th, next_td) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                let Some(rel_c) = next else { break };
                let c_start = cpos + rel_c;
                let tag = &row_lower[c_start..c_start + 3];
                let Some(c_gt) = row_lower[c_start..].find('>') else {
                    break;
                };
                let c_body = c_start + c_gt + 1;
                let close_tag = if tag == "<th" { "</th>" } else { "</td>" };
                let Some(c_close) = row_lower[c_body..].find(close_tag) else {
                    break;
                };
                cells.push(strip_html_tags(&row_slice[c_body..c_body + c_close]));
                cpos = c_body + c_close + close_tag.len();
            }
            if !cells.is_empty() {
                all_rows.push(cells);
            }
            rpos = r_body + r_close + 5;
        }
        if !all_rows.is_empty() {
            let cols = all_rows.iter().map(Vec::len).max().unwrap_or(0);
            let mut headers = all_rows.remove(0);
            headers.resize(cols, String::new());
            let rows = all_rows
                .into_iter()
                .map(|mut r| {
                    r.resize(cols, String::new());
                    r
                })
                .collect();
            out.push(ParsedTable {
                headers,
                rows,
                raw_md: raw_table.to_owned(),
            });
        }
        pos = end;
    }
    out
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
    if rel_path.starts_with("files/") {
        return match ext.as_deref() {
            Some(
                "txt" | "md" | "csv" | "json" | "svg" | "html" | "xml" | "log" | "obj" | "step"
                | "scene3d" | "forma",
            ) => CompressionMethod::Deflated,
            _ => CompressionMethod::Stored,
        };
    }
    match ext.as_deref() {
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "pdf" | "glb" | "3mf" | "stl") => {
            CompressionMethod::Stored
        }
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
    use crate::Kind;
    use crate::export::ExportFormat;
    use crate::snapshot::{Client, FenceLang, FenceSnapshotAnswer, FenceSnapshotRequested, answer};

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
            String::from_utf8(files[&format!("{slug}/diagrams/01-mermaid.mmd")].0.clone()).unwrap(),
            "graph LR\n  A --> B\n"
        );

        // Table CSV & MD contents.
        assert_eq!(
            String::from_utf8(files[&format!("{slug}/tables/01.csv")].0.clone()).unwrap(),
            "Metric,Value\nLatency,12ms\nErrors,0\n"
        );
        let tbl_md = String::from_utf8(files[&format!("{slug}/tables/01.md")].0.clone()).unwrap();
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
                seen.iter().any(|req| req.lang == FenceLang::Mermaid
                    && req.width == 1200
                    && req.scale == 3),
                "expected 1200px scale 3 mermaid request, got {seen:?}"
            );
            let tbl_req = seen
                .iter()
                .find(|req| req.lang == FenceLang::JsonRender && req.width == 960 && req.scale == 3)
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
        let md =
            "<!-- a -->\n# Title\n\n```html\n<!-- keep-me -->\n```\n\n<!-- b by Sky -->\nBody\n";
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

    #[test]
    fn sanitize_bundle_filename_preserves_ext_and_strips_unsafe_chars() {
        assert_eq!(
            sanitize_bundle_filename("Q3 Report.pdf", "deadbeef12345678.pdf"),
            "Q3 Report.pdf"
        );
        assert_eq!(
            sanitize_bundle_filename("deadbeef12345678.zip", "deadbeef12345678.zip"),
            "deadbeef12345678.zip"
        );
        assert_eq!(
            sanitize_bundle_filename("attachments/deadbeef12345678.zip", "deadbeef12345678.zip"),
            "deadbeef12345678.zip"
        );
        assert_eq!(
            sanitize_bundle_filename("the quarterly report", "deadbeef12345678.pdf"),
            "the quarterly report.pdf"
        );
        assert_eq!(
            sanitize_bundle_filename("", "deadbeef12345678.pdf"),
            "deadbeef12345678.pdf"
        );
        assert_eq!(
            sanitize_bundle_filename("...", "deadbeef12345678.pdf"),
            "deadbeef12345678.pdf"
        );

        let nasty = sanitize_bundle_filename("../../evil\\sub/foo..bar\x00\n.txt", "abc123.txt");
        assert!(!nasty.contains('/'), "{nasty}");
        assert!(!nasty.contains('\\'), "{nasty}");
        assert!(!nasty.contains(".."), "{nasty}");
        assert!(!nasty.chars().any(char::is_control), "{nasty}");
        assert!(nasty.ends_with(".txt"), "{nasty}");

        let long_input = format!("{}.pdf", "a".repeat(200));
        let capped = sanitize_bundle_filename(&long_input, "abc123.pdf");
        assert!(
            capped.chars().count() <= MAX_BUNDLE_FILENAME_CHARS,
            "{capped}"
        );
        assert!(capped.ends_with(".pdf"), "{capped}");
    }

    #[test]
    fn compression_for_files_deflates_text_and_stores_binary() {
        for ext in [
            "txt", "md", "csv", "json", "svg", "html", "xml", "log", "TXT",
        ] {
            assert_eq!(
                compression_for(&format!("files/01-doc.{ext}")),
                CompressionMethod::Deflated,
                "expected Deflated for .{ext}"
            );
        }
        for name in [
            "files/01-report.pdf",
            "files/02-archive.zip",
            "files/03-deck.docx",
            "files/04-clip.mp4",
            "files/05-blob.bin",
            "files/06-noext",
        ] {
            assert_eq!(
                compression_for(name),
                CompressionMethod::Stored,
                "expected Stored for {name}"
            );
        }
    }

    #[tokio::test]
    async fn bundle_export_includes_attached_files_and_rewrites_links() {
        let (state, dir) = open().await;
        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();

        let pdf_bytes = b"%PDF-1.4\nfake-attached-pdf\n".to_vec();
        let txt_bytes = b"hello world\nline 2\n".to_vec();
        let csv_bytes = b"col1,col2\n1,2\n".to_vec();
        let log_bytes = b"INFO started\n".to_vec();
        let bin_bytes = vec![0x50, 0x4b, 0x03, 0x04, 0x00, 0x01];

        std::fs::write(att_dir.join("a1b2c3d4e5f60708.pdf"), &pdf_bytes).unwrap();
        std::fs::write(att_dir.join("deadbeef12345678.txt"), &txt_bytes).unwrap();
        std::fs::write(att_dir.join("1122334455667788.csv"), &csv_bytes).unwrap();
        std::fs::write(att_dir.join("9988776655443322.log"), &log_bytes).unwrap();
        std::fs::write(att_dir.join("cafebabe00001111.zip"), &bin_bytes).unwrap();

        let md = concat!(
            "<!-- h1 -->\n",
            "# Files Note\n\n",
            "<!-- f1 -->\n",
            "[Q3 Report.pdf](attachments/a1b2c3d4e5f60708.pdf)\n\n",
            "<!-- f2 -->\n",
            "[notes.txt](attachments/deadbeef12345678.txt)\n\n",
            "<!-- f3 -->\n",
            "[1122334455667788.csv](attachments/1122334455667788.csv)\n\n",
            "<!-- p1 -->\n",
            "See [the raw log](attachments/9988776655443322.log) and [archive.zip](attachments/cafebabe00001111.zip) or [Docs](https://example.com).\n",
        );

        let dest = dir.path().join("files-note.zip");
        let r = state
            .export_doc_gated(
                ExportDoc {
                    title: "Files Note".into(),
                    format: ExportFormat::Bundle,
                    markdown: md.into(),
                    dest: Some(dest.clone()),
                    assets: Vec::new(),
                    record: None,
                    doc: Some("note:files-note".into()),
                    clean_markdown: None,
                },
                false,
            )
            .await
            .unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(r.pages.unwrap() >= 1);

        let files = read_zip_entries(&std::fs::read(&dest).unwrap());
        let slug = "Files Note";
        let mut listing: Vec<String> = files.keys().cloned().collect();
        listing.sort();
        assert_eq!(
            listing,
            vec![
                format!("{slug}/{slug}.md"),
                format!("{slug}/{slug}.pdf"),
                format!("{slug}/files/01-Q3 Report.pdf"),
                format!("{slug}/files/02-notes.txt"),
                format!("{slug}/files/03-1122334455667788.csv"),
                format!("{slug}/files/04-the raw log.log"),
                format!("{slug}/files/05-archive.zip"),
                format!("{slug}/manifest.json"),
            ]
        );

        // Exact bytes and compression methods.
        assert_eq!(
            files[&format!("{slug}/files/01-Q3 Report.pdf")].0,
            pdf_bytes
        );
        assert_eq!(
            files[&format!("{slug}/files/01-Q3 Report.pdf")].1,
            CompressionMethod::Stored
        );
        assert_eq!(files[&format!("{slug}/files/02-notes.txt")].0, txt_bytes);
        assert_eq!(
            files[&format!("{slug}/files/02-notes.txt")].1,
            CompressionMethod::Deflated
        );
        assert_eq!(
            files[&format!("{slug}/files/03-1122334455667788.csv")].0,
            csv_bytes
        );
        assert_eq!(
            files[&format!("{slug}/files/03-1122334455667788.csv")].1,
            CompressionMethod::Deflated
        );
        assert_eq!(
            files[&format!("{slug}/files/04-the raw log.log")].0,
            log_bytes
        );
        assert_eq!(
            files[&format!("{slug}/files/04-the raw log.log")].1,
            CompressionMethod::Deflated
        );
        assert_eq!(files[&format!("{slug}/files/05-archive.zip")].0, bin_bytes);
        assert_eq!(
            files[&format!("{slug}/files/05-archive.zip")].1,
            CompressionMethod::Stored
        );

        // Rewritten markdown points to bundle-relative `files/...` paths; external link untouched.
        let rewritten = String::from_utf8(files[&format!("{slug}/{slug}.md")].0.clone()).unwrap();
        assert!(
            rewritten.contains("[Q3 Report.pdf](<files/01-Q3 Report.pdf>)"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("[notes.txt](files/02-notes.txt)"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("[1122334455667788.csv](files/03-1122334455667788.csv)"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("[the raw log](<files/04-the raw log.log>)"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("[archive.zip](files/05-archive.zip)"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("[Docs](https://example.com)"),
            "{rewritten}"
        );

        // Manifest entries serialize with kind:"file", role:"original", index, caption.
        let manifest_raw =
            String::from_utf8(files[&format!("{slug}/manifest.json")].0.clone()).unwrap();
        assert!(
            manifest_raw.contains("\"kind\": \"file\""),
            "{manifest_raw}"
        );
        assert!(
            manifest_raw.contains("\"role\": \"original\""),
            "{manifest_raw}"
        );
        let manifest: BundleManifest = serde_json::from_str(&manifest_raw).unwrap();
        let file_entries: Vec<&ManifestFile> = manifest
            .files
            .iter()
            .filter(|f| f.kind == ManifestKind::File)
            .collect();
        assert_eq!(
            file_entries,
            vec![
                &ManifestFile {
                    path: "files/01-Q3 Report.pdf".into(),
                    kind: ManifestKind::File,
                    role: ManifestRole::Original,
                    index: 1,
                    caption: Some("Q3 Report.pdf".into()),
                },
                &ManifestFile {
                    path: "files/02-notes.txt".into(),
                    kind: ManifestKind::File,
                    role: ManifestRole::Original,
                    index: 2,
                    caption: Some("notes.txt".into()),
                },
                &ManifestFile {
                    path: "files/03-1122334455667788.csv".into(),
                    kind: ManifestKind::File,
                    role: ManifestRole::Original,
                    index: 3,
                    caption: Some("1122334455667788.csv".into()),
                },
                &ManifestFile {
                    path: "files/04-the raw log.log".into(),
                    kind: ManifestKind::File,
                    role: ManifestRole::Original,
                    index: 4,
                    caption: Some("the raw log".into()),
                },
                &ManifestFile {
                    path: "files/05-archive.zip".into(),
                    kind: ManifestKind::File,
                    role: ManifestRole::Original,
                    index: 5,
                    caption: Some("archive.zip".into()),
                },
            ]
        );
    }

    #[tokio::test]
    async fn bundle_export_deduplicates_identical_file_attachments() {
        let (state, dir) = open().await;
        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();
        std::fs::write(att_dir.join("aaa111.pdf"), b"%PDF-first").unwrap();
        std::fs::write(att_dir.join("bbb222.json"), b"{\"v\":1}").unwrap();
        std::fs::write(att_dir.join("ccc333.json"), b"{\"v\":2}").unwrap();

        let md = concat!(
            "# Dedup\n\n",
            "[report.pdf](attachments/aaa111.pdf)\n\n",
            "Also see [the report](attachments/aaa111.pdf) again.\n\n",
            "[data.json](attachments/bbb222.json)\n\n",
            "[data.json](attachments/ccc333.json)\n",
        );
        let dest = dir.path().join("dedup.zip");
        let r = state
            .export_doc_gated(
                ExportDoc {
                    title: "Dedup".into(),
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
        let bundled_files: Vec<&String> = files
            .keys()
            .filter(|k| k.starts_with("Dedup/files/"))
            .collect();
        assert_eq!(bundled_files.len(), 3, "{bundled_files:?}");
        assert!(files.contains_key("Dedup/files/01-report.pdf"));
        assert_eq!(files["Dedup/files/02-data.json"].0, b"{\"v\":1}");
        assert_eq!(files["Dedup/files/03-data.json"].0, b"{\"v\":2}");

        let rewritten = String::from_utf8(files["Dedup/Dedup.md"].0.clone()).unwrap();
        assert!(
            rewritten.contains("[report.pdf](files/01-report.pdf)"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("[the report](files/01-report.pdf)"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("[data.json](files/02-data.json)"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("[data.json](files/03-data.json)"),
            "{rewritten}"
        );

        let manifest: BundleManifest =
            serde_json::from_slice(&files["Dedup/manifest.json"].0).unwrap();
        let file_entries: Vec<&ManifestFile> = manifest
            .files
            .iter()
            .filter(|f| f.kind == ManifestKind::File)
            .collect();
        assert_eq!(file_entries.len(), 3);
    }

    #[tokio::test]
    async fn bundle_export_missing_and_traversal_file_links() {
        let (state, dir) = open().await;
        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(att_dir.join("sub")).unwrap();
        std::fs::write(dir.path().join("config.yaml"), b"secret: 1\n").unwrap();
        std::fs::write(att_dir.join("sub").join("nested.txt"), b"nested").unwrap();
        std::fs::write(att_dir.join("ok.txt"), b"good content").unwrap();

        let md = concat!(
            "# Edge Cases\n\n",
            "[missing.pdf](attachments/doesnotexist.pdf)\n\n",
            "Duplicate missing: [again](attachments/doesnotexist.pdf)\n\n",
            "[passwd](attachments/../../etc/passwd)\n\n",
            "[cfg](attachments/../config.yaml)\n\n",
            "[nested](attachments/sub/nested.txt)\n\n",
            "[ok.txt](attachments/ok.txt)\n",
        );
        let dest = dir.path().join("edges.zip");
        let r = state
            .export_doc_gated(
                ExportDoc {
                    title: "Edge Cases".into(),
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

        // Missing attachment produces a single warning; export succeeds.
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(
            r.warnings[0].contains("doesnotexist.pdf"),
            "unexpected warning: {:?}",
            r.warnings
        );

        let files = read_zip_entries(&std::fs::read(&dest).unwrap());
        let bundled_files: Vec<&String> = files
            .keys()
            .filter(|k| k.starts_with("Edge Cases/files/"))
            .collect();
        assert_eq!(bundled_files, vec!["Edge Cases/files/01-ok.txt"]);
        assert_eq!(files["Edge Cases/files/01-ok.txt"].0, b"good content");

        // Missing and traversal links left as-is; valid file rewritten.
        let rewritten = String::from_utf8(files["Edge Cases/Edge Cases.md"].0.clone()).unwrap();
        assert!(
            rewritten.contains("[missing.pdf](attachments/doesnotexist.pdf)"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("[passwd](attachments/../../etc/passwd)"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("[cfg](attachments/../config.yaml)"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("[nested](attachments/sub/nested.txt)"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("[ok.txt](files/01-ok.txt)"),
            "{rewritten}"
        );

        let manifest: BundleManifest =
            serde_json::from_slice(&files["Edge Cases/manifest.json"].0).unwrap();
        assert_eq!(manifest.warnings, r.warnings);
        let file_entries: Vec<&ManifestFile> = manifest
            .files
            .iter()
            .filter(|f| f.kind == ManifestKind::File)
            .collect();
        assert_eq!(file_entries.len(), 1);
        assert_eq!(file_entries[0].path, "files/01-ok.txt");
    }

    #[tokio::test]
    async fn bundle_export_file_link_counts_toward_artifact_size_cap() {
        let (state, dir) = open().await;
        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();
        std::fs::write(att_dir.join("payload.bin"), vec![0xAB; 4096]).unwrap();

        let md = "# Sized\n\n[payload.bin](attachments/payload.bin)\n";

        // dest: None enforces max_artifact_bytes.
        let scratch = dir.path().join("cap-scratch");
        let err = state
            .export_bundle(
                ExportDoc {
                    title: "Sized".into(),
                    format: ExportFormat::Bundle,
                    markdown: md.into(),
                    dest: None,
                    assets: Vec::new(),
                    record: None,
                    doc: None,
                    clean_markdown: None,
                },
                &scratch,
                false,
                2048,
            )
            .await
            .unwrap_err();
        assert!(err.contains("exceeding"), "{err}");

        // dest: Some has no artifact cap.
        let dest = dir.path().join("sized.zip");
        let ok = state
            .export_bundle(
                ExportDoc {
                    title: "Sized".into(),
                    format: ExportFormat::Bundle,
                    markdown: md.into(),
                    dest: Some(dest.clone()),
                    assets: Vec::new(),
                    record: None,
                    doc: None,
                    clean_markdown: None,
                },
                &scratch,
                false,
                2048,
            )
            .await
            .unwrap();
        assert_eq!(ok.path.as_deref(), Some(dest.as_path()));
        let files = read_zip_entries(&std::fs::read(&dest).unwrap());
        assert_eq!(files["Sized/files/01-payload.bin"].0.len(), 4096);
    }

    #[tokio::test]
    async fn bundle_export_image_inside_attachment_link_rewrites_both_cleanly() {
        let (state, dir) = open().await;
        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();
        std::fs::write(att_dir.join("cover.png"), sample_png()).unwrap();
        std::fs::write(att_dir.join("book.pdf"), b"%PDF-1.4\nbook\n").unwrap();

        let md = "# Linked Image\n\n[![Cover](attachments/cover.png)](attachments/book.pdf)\n";
        let dest = dir.path().join("linked-img.zip");
        let r = state
            .export_doc_gated(
                ExportDoc {
                    title: "Linked Image".into(),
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
        assert!(files.contains_key("Linked Image/images/01-cover.png"));
        assert!(files.contains_key("Linked Image/files/01-Cover.pdf"));
        let rewritten = String::from_utf8(files["Linked Image/Linked Image.md"].0.clone()).unwrap();
        assert!(
            rewritten.contains("[![Cover](images/01-cover.png)](files/01-Cover.pdf)"),
            "{rewritten}"
        );
    }

    #[tokio::test]
    async fn bundle_export_packages_html_figures_files_and_tables() {
        let (state, dir) = open().await;
        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();
        std::fs::write(att_dir.join("diag111122223333.png"), sample_png()).unwrap();
        std::fs::write(att_dir.join("spec444455556666.pdf"), b"%PDF-1.4\nspec\n").unwrap();

        let md = concat!(
            "# Rich Bundle\n\n",
            "<details><summary>Summary</summary>\n\n",
            "Body with <u>underline</u> and <span data-text-color=\"red\">red</span>.\n\n",
            "</details>\n\n",
            "<figure><img src=\"attachments/diag111122223333.png\" alt=\"Arch\" width=\"300\"><figcaption>Architecture</figcaption></figure>\n\n",
            "<figure><a href=\"attachments/spec444455556666.pdf\">Q3 Spec.pdf</a><figcaption>Approved</figcaption></figure>\n\n",
            "<table>\n<thead>\n<tr><th colwidth=\"200\">Item</th><th>Count</th></tr>\n</thead>\n",
            "<tbody>\n<tr><th>Widgets</th><td>42</td></tr>\n</tbody>\n</table>\n",
        );

        let dest = dir.path().join("rich-bundle.zip");
        let r = state
            .export_doc_gated(
                ExportDoc {
                    title: "Rich Bundle".into(),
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
        assert!(files.contains_key("Rich Bundle/Rich Bundle.pdf"));
        assert!(files.contains_key("Rich Bundle/images/01-diag111122223333.png"));
        assert!(files.contains_key("Rich Bundle/files/01-Q3 Spec.pdf"));
        assert!(files.contains_key("Rich Bundle/tables/01.csv"));
        assert!(files.contains_key("Rich Bundle/tables/01.png"));

        let rewritten = String::from_utf8(files["Rich Bundle/Rich Bundle.md"].0.clone()).unwrap();
        assert!(
            rewritten.contains("src=\"images/01-diag111122223333.png\""),
            "{rewritten}"
        );
        assert!(
            rewritten.contains("href=\"files/01-Q3 Spec.pdf\""),
            "{rewritten}"
        );
        let csv = String::from_utf8(files["Rich Bundle/tables/01.csv"].0.clone()).unwrap();
        assert!(
            csv.contains("Item,Count") && csv.contains("Widgets,42"),
            "{csv}"
        );
    }

    #[test]
    fn compression_for_3d_formats() {
        for stored in [
            "files/01-part.glb",
            "files/02-part.3mf",
            "files/03-part.stl",
            "part.glb",
            "part.3mf",
            "part.stl",
        ] {
            assert_eq!(
                compression_for(stored),
                CompressionMethod::Stored,
                "{stored}"
            );
        }
        for deflated in [
            "files/01-part.obj",
            "files/02-part.step",
            "files/03-plot.scene3d",
            "files/04-part.forma",
            "part.obj",
            "part.step",
            "plot.scene3d",
        ] {
            assert_eq!(
                compression_for(deflated),
                CompressionMethod::Deflated,
                "{deflated}"
            );
        }
    }

    #[tokio::test]
    async fn bundle_export_round_trips_model_sidecars() {
        let (state, dir) = open().await;
        let att_dir = dir.path().join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();

        let mut glb_bytes = b"glTF".to_vec();
        glb_bytes.extend_from_slice(&[2, 0, 0, 0, 12, 0, 0, 0]);
        let preview_bytes = sample_png();
        let forma_bytes = b"flange = box(4, 2, 0.4)\n";

        std::fs::write(att_dir.join("flange.glb"), &glb_bytes).unwrap();
        std::fs::write(att_dir.join("flange.preview.png"), &preview_bytes).unwrap();
        std::fs::write(att_dir.join("flange.source.forma"), forma_bytes).unwrap();

        let md = "# Part\n\n[Flange](attachments/flange.glb)\n";
        let dest = dir.path().join("model-bundle.zip");
        let r = state
            .export_doc_gated(
                ExportDoc {
                    title: "Model Bundle".into(),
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
        let glb_entry = &files["Model Bundle/files/01-Flange.glb"];
        assert_eq!(glb_entry.0, glb_bytes);
        assert_eq!(glb_entry.1, CompressionMethod::Stored);

        let preview_entry = &files["Model Bundle/files/01-Flange.glb.preview.png"];
        assert_eq!(preview_entry.0, preview_bytes);
        assert_eq!(preview_entry.1, CompressionMethod::Stored);

        let src_entry = &files["Model Bundle/files/01-Flange.glb.source.forma"];
        assert_eq!(src_entry.0, forma_bytes);
        assert_eq!(src_entry.1, CompressionMethod::Deflated);
    }
}
