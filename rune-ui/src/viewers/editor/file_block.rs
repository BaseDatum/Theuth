//! Document file attachment card block with kind classification, formatted byte size,
//! and download/open action.
//!
//! Ports `crates/desktop/ui/src/components/editor/FileBlock.ts`.

use rune::{Color, Cursor, Cx, El, Tx, col, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{Tok, radius, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::viewers::editor::blocks::{self, DocBlock, DocBlockKind};
use crate::viewers::editor::note_images;

/// File classification (`FileKind` in `FileBlock.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Pdf,
    Document,
    Spreadsheet,
    Code,
    Archive,
    Audio,
    Video,
    Image,
    Generic,
}

/// Extract lowercase file extension from filename or URL.
pub fn file_extension(name: &str, url: &str) -> String {
    let candidate = if !name.trim().is_empty() { name } else { url };
    let clean = candidate
        .split(['?', '#'])
        .next()
        .unwrap_or(candidate)
        .rsplit('/')
        .next()
        .unwrap_or(candidate);
    clean
        .rsplit_once('.')
        .map(|(_, ext)| ext.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Classify a file by its extension (`classifyFile` in `FileBlock.ts`).
pub fn classify_file(ext: &str) -> FileKind {
    match ext.to_ascii_lowercase().as_str() {
        "pdf" => FileKind::Pdf,
        "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "markdown" | "pages" | "typ" => {
            FileKind::Document
        }
        "xls" | "xlsx" | "csv" | "tsv" | "ods" | "numbers" => FileKind::Spreadsheet,
        "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "c" | "cpp" | "h" | "hpp" | "java"
        | "swift" | "kt" | "rb" | "sh" | "bash" | "zsh" | "json" | "yaml" | "yml" | "toml"
        | "xml" | "html" | "css" | "scss" | "sql" => FileKind::Code,
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "dmg" => FileKind::Archive,
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" => FileKind::Audio,
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" => FileKind::Video,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "avif" | "bmp" | "ico" => FileKind::Image,
        _ => FileKind::Generic,
    }
}

/// Human-readable file size (`fmtBytes` in `FileBlock.ts`).
pub fn fmt_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return String::new();
    }
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

fn kind_accent(t: &Tok, kind: FileKind) -> Color {
    match kind {
        FileKind::Pdf => t.status_danger_fg,
        FileKind::Spreadsheet => t.status_success_fg,
        FileKind::Document | FileKind::Code | FileKind::Image => t.status_info_fg,
        FileKind::Archive | FileKind::Audio | FileKind::Video => t.status_warning_fg,
        FileKind::Generic => t.fg_secondary,
    }
}

fn kind_icon(kind: FileKind, color: Color) -> El {
    match kind {
        FileKind::Pdf | FileKind::Document => icons::file_text(18.0, color),
        FileKind::Spreadsheet => icons::file_spreadsheet(18.0, color),
        FileKind::Code => icons::file_code(18.0, color),
        FileKind::Archive => icons::file_archive(18.0, color),
        FileKind::Audio => icons::headphones(18.0, color),
        FileKind::Video => icons::film(18.0, color),
        FileKind::Image => icons::image(18.0, color),
        FileKind::Generic => icons::file(18.0, color),
    }
}

fn trigger_open_or_download(s: &mut State, doc_id: &str, url: &str, name: &str, tx: &mut Tx) {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let _ = tx.open_url(trimmed);
        return;
    }
    // Engine attachment: fetch bytes and save to user Downloads directory.
    let filename = if name.trim().is_empty() {
        trimmed.rsplit('/').next().unwrap_or("attachment").to_owned()
    } else {
        name.trim().to_owned()
    };
    let doc_id_owned = doc_id.to_owned();
    let url_owned = trimmed.to_owned();
    note_images::fetch_file_bytes(s, &doc_id_owned, &url_owned, move |_s2, res, tx2| {
        if let Ok(bytes) = res {
            if let Ok(home) = std::env::var("HOME") {
                let dest = std::path::PathBuf::from(home)
                    .join("Downloads")
                    .join(&filename);
                crate::bg::write_file(dest.clone(), bytes);
                let _ = tx2.open_url(&format!("file://{}", dest.display()));
            }
        }
    });
}

/// Frozen seam (`CONTRACT.md`): render a file attachment card block.
pub fn view(_s: &State, cx: &mut Cx<State>, doc_id: &str, block: &DocBlock) -> El {
    let t = tok(cx);
    let (url, name, size) = match &block.kind {
        DocBlockKind::File { url, name, size } => (url.as_str(), name.as_str(), *size),
        _ => ("", "", 0),
    };

    let display_name = if !name.trim().is_empty() {
        name.trim().to_owned()
    } else if !url.trim().is_empty() {
        url.rsplit('/').next().unwrap_or("File").to_owned()
    } else {
        "Empty file block".to_owned()
    };

    let ext = file_extension(&display_name, url);
    let kind = classify_file(&ext);
    let accent = kind_accent(t, kind);
    let size_str = fmt_bytes(size);
    let is_external = url.starts_with("http://") || url.starts_with("https://");
    let extra = blocks::block_extra(doc_id, &block.id);

    let mut meta = row().items_center().gap(6.0);
    if !ext.is_empty() {
        meta = meta.child(text(ext.to_ascii_uppercase()).font(text_xs_mono(weight::MEDIUM)).color(t.fg_tertiary));
    }
    if !size_str.is_empty() {
        if !ext.is_empty() {
            meta = meta.child(text("·").font(text_xs(weight::NORMAL)).color(t.fg_tertiary));
        }
        meta = meta.child(text(size_str).font(text_xs_mono(weight::NORMAL)).color(t.fg_tertiary));
    }
    if let Some(ref cap) = extra.file_caption {
        meta = meta.child(text("·").font(text_xs(weight::NORMAL)).color(t.fg_tertiary)).child(
            text(cap).font(text_xs(weight::NORMAL)).color(t.fg_secondary)
                .truncate()
                .min_w(0.0),
        );
    }

    let d_open = doc_id.to_owned();
    let u_open = url.to_owned();
    let n_open = display_name.clone();

    let mut card = row()
        .key(format!("editor-file-{doc_id}-{}", block.id))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(12.0)
        .px(12.0)
        .py(10.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .hover_fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .child(
            row()
                .w(36.0)
                .h(36.0)
                .radius(radius::MD)
                .fill(t.bg_layer_2)
                .items_center()
                .justify_center()
                .child(kind_icon(kind, accent)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(display_name).font(text_sm(weight::MEDIUM)).color(t.fg_primary)
                        .truncate()
                        .w_full(),
                )
                .child(meta),
        );

    if !url.trim().is_empty() {
        card = card
            .cursor(Cursor::Pointer)
            .press_on_return()
            .child(
                row()
                    .w(28.0)
                    .h(28.0)
                    .radius(radius::MD)
                    .items_center()
                    .justify_center()
                    .child(if is_external {
                        icons::external_link(14.0, t.fg_secondary)
                    } else {
                        icons::download(14.0, t.fg_secondary)
                    }),
            )
            .on_press(move |s2: &mut State, tx: &mut Tx| {
                trigger_open_or_download(s2, &d_open, &u_open, &n_open, tx);
            });
    }

    card
}
