//! Kind by extension, mime, the CSV parse the TUI shares, and the one-line
//! receipt the model reads (35 §3.1–§3.2).

use std::path::{Path, PathBuf};

use crate::{Artifact, Kind};

/// Lower-cased extension of `name`, if any.
pub fn ext(name: &str) -> Option<String> {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

/// [`Kind`] from the extension of `name` (archives announced by name first,
/// see [`crate::archive::named`], then the last extension); unknown → [`Kind::File`].
/// Never [`Kind::App`]: a `.openui` file shown the ordinary way is inert
/// text; only a validated [`crate::Commit`] makes an active app (46 §3.2).
pub fn of(name: &str) -> Kind {
    if crate::archive::named(name) {
        return Kind::Archive;
    }
    match ext(name).as_deref() {
        Some("md" | "markdown") => Kind::Markdown,
        Some("csv" | "tsv") => Kind::Csv,
        Some("png" | "jpg" | "jpeg" | "jpe" | "jfif" | "gif" | "webp") => Kind::Image,
        // Rasters theuth decodes itself, shown through a PNG preview (`sniff::demote` checks the bytes).
        Some(
            "apng" | "bmp" | "dib" | "ico" | "cur" | "ani" | "tif" | "tiff" | "tga" | "targa"
            | "dds" | "hdr" | "exr" | "ff" | "qoi" | "pnm" | "pbm" | "pgm" | "ppm" | "pam" | "pfm"
            | "pcx" | "sgi" | "rgb" | "rgba" | "bw" | "int" | "inta" | "ras" | "sun" | "xbm"
            | "xpm" | "wbmp" | "icns" | "svgz",
        ) => Kind::Image,
        // HEIC/HEIF and camera RAW, JPEG XL, JPEG 2000, AVIF, PSD/PSB and GPU textures, decoded the same way.
        Some(
            "heic" | "heif" | "hif" | "avif" | "jxl" | "jp2" | "j2k" | "j2c" | "jpf" | "jpx"
            | "psd" | "psb" | "ktx" | "ktx2" | "basis" | "dng" | "cr2" | "cr3" | "nef" | "nrw"
            | "arw" | "srf" | "sr2" | "orf" | "rw2" | "pef" | "srw" | "raf",
        ) => Kind::Image,
        Some("mp4" | "webm" | "mov" | "m4v" | "mkv" | "avi" | "wmv" | "asf") => Kind::Video,
        Some(
            "mp3" | "wav" | "ogg" | "m4a" | "flac" | "aac" | "m4b" | "oga" | "opus" | "aiff"
            | "aif" | "aifc" | "caf" | "wma",
        ) => Kind::Audio,
        Some("svg") => Kind::Svg,
        Some("pdf") => Kind::Pdf,
        Some("typ") => Kind::Typst,
        Some("html" | "htm") => Kind::Html,
        Some("mmd" | "mermaid") => Kind::Mermaid,
        Some("glb" | "gltf" | "stl" | "3mf") => Kind::Model,
        Some("scene3d") => Kind::Scene,
        Some(
            "txt" | "log" | "rs" | "py" | "ts" | "tsx" | "js" | "jsx" | "json" | "yaml" | "yml"
            | "toml" | "sh" | "bash" | "zsh" | "go" | "c" | "h" | "cpp" | "hpp" | "java" | "kt"
            | "swift" | "rb" | "php" | "sql" | "css" | "scss" | "xml" | "ini" | "cfg" | "conf"
            | "env" | "diff" | "patch" | "lua" | "zig" | "openui",
        ) => Kind::Text,
        // Email and Office/ODF/RTF/EPUB documents stay `Kind::File` so `artifact_read`
        // and artifact search run them through `tools::doc` rather than raw UTF-8 text.
        Some("eml" | "mbox" | "msg") => Kind::File,
        _ => Kind::File,
    }
}

/// Mime type for `name` of `kind`: `mime_guess`, with text fallbacks by [`Kind`].
pub fn mime(kind: Kind, name: &str) -> String {
    let fallback = match kind {
        Kind::Markdown => "text/markdown",
        Kind::Text => "text/plain",
        Kind::Csv => "text/csv",
        Kind::Html => "text/html",
        Kind::Svg => "image/svg+xml",
        Kind::Pdf => return "application/pdf".to_owned(),
        // `mime_guess` maps `.mmd` to a karaoke format; the diagram type wins.
        Kind::Mermaid => return "text/vnd.mermaid".to_owned(),
        Kind::Typst => return "text/x-typst".to_owned(),
        Kind::Archive => {
            return match ext(name).as_deref() {
                Some("zip" | "whl" | "egg" | "nupkg" | "aar") => "application/zip",
                Some("jar" | "war" | "ear") => "application/java-archive",
                Some("apk") => "application/vnd.android.package-archive",
                Some("vsix") => "application/vsix",
                Some("xpi") => "application/x-xpinstall",
                Some("crx") => "application/x-chrome-extension",
                Some("cbz") => "application/vnd.comicbook+zip",
                Some("cbr") => "application/vnd.comicbook-rar",
                Some("kmz") => "application/vnd.google-earth.kmz",
                Some("tar") => "application/x-tar",
                Some("gz" | "gzip" | "tgz" | "crate") => "application/gzip",
                Some("bz2" | "tbz" | "tbz2") => "application/x-bzip2",
                Some("xz" | "txz") => "application/x-xz",
                Some("zst" | "tzst") => "application/zstd",
                Some("lzma" | "tlz") => "application/x-lzma",
                Some("z" | "taz") => "application/x-compress",
                Some("7z") => "application/x-7z-compressed",
                Some("rar") => "application/vnd.rar",
                Some("cab") => "application/vnd.ms-cab-compressed",
                Some("deb" | "udeb") => "application/vnd.debian.binary-package",
                Some("rpm") => "application/x-rpm",
                Some("cpio") => "application/x-cpio",
                Some("iso") => "application/x-iso9660-image",
                Some("xar" | "pkg") => "application/x-xar",
                Some("lzh" | "lha") => "application/x-lzh-compressed",
                Some("arj") => "application/x-arj",
                Some("asar") => "application/x-asar",
                Some("ar" | "a" | "lib") => "application/x-archive",
                _ => "application/octet-stream",
            }
            .to_owned();
        }
        Kind::App => return "text/x-openui".to_owned(),
        Kind::WebArchive => return "application/vnd.theuth.webarchive+json".to_owned(),
        Kind::Model => {
            return match ext(name).as_deref() {
                Some("glb") => "model/gltf-binary",
                Some("gltf") => "model/gltf+json",
                Some("stl") => "model/stl",
                Some("3mf") => "application/vnd.ms-package.3dmanufacturing-3dmodel+xml",
                _ => "application/octet-stream",
            }
            .to_owned();
        }
        Kind::Scene => return "application/x-theuth-scene3d".to_owned(),
        Kind::File => match ext(name).as_deref() {
            Some("eml") => return "message/rfc822".to_owned(),
            Some("mbox") => return "application/mbox".to_owned(),
            Some("msg") => return "application/vnd.ms-outlook".to_owned(),
            _ => "application/octet-stream",
        },
        Kind::Image => "application/octet-stream",
        Kind::Video => {
            return match ext(name).as_deref() {
                Some("mp4" | "m4v") => "video/mp4",
                Some("webm") => "video/webm",
                Some("mov") => "video/quicktime",
                Some("mkv") => "video/x-matroska",
                Some("avi") => "video/x-msvideo",
                Some("wmv") => "video/x-ms-wmv",
                Some("asf") => "video/x-ms-asf",
                _ => "video/mp4",
            }
            .to_owned();
        }
        Kind::Audio => {
            return match ext(name).as_deref() {
                Some("mp3") => "audio/mpeg",
                Some("wav") => "audio/wav",
                Some("ogg") => "audio/ogg",
                Some("m4a") => "audio/mp4",
                Some("flac") => "audio/flac",
                Some("aac") => "audio/aac",
                Some("m4b") => "audio/mp4",
                Some("oga" | "opus") => "audio/ogg",
                Some("aiff" | "aif" | "aifc") => "audio/aiff",
                Some("caf") => "audio/x-caf",
                Some("wma") => "audio/x-ms-wma",
                _ => "audio/mpeg",
            }
            .to_owned();
        }
    };
    mime_guess::from_path(name)
        .first_raw()
        .unwrap_or(fallback)
        .to_owned()
}

/// `(header, first N data rows, total data rows)` from [`csv_table`].
pub type Table = (Vec<String>, Vec<Vec<String>>, usize);

/// Parse CSV (or TSV) bytes: `(header, first max_rows data rows, total data rows)`.
/// RFC 4180: quoted fields, embedded commas and newlines; ragged rows allowed.
pub fn csv_table(bytes: &[u8], tsv: bool, max_rows: usize) -> Result<Table, String> {
    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(if tsv { b'\t' } else { b',' })
        .flexible(true)
        .from_reader(bytes);
    let header: Vec<String> = rdr
        .headers()
        .map_err(|e| e.to_string())?
        .iter()
        .map(str::to_owned)
        .collect();
    let mut rows = Vec::new();
    let mut total = 0;
    for rec in rdr.records() {
        let rec = rec.map_err(|e| e.to_string())?;
        if total < max_rows {
            rows.push(rec.iter().map(str::to_owned).collect());
        }
        total += 1;
    }
    Ok((header, rows, total))
}

/// Numbers the receipt needs that the record does not carry; computed at show time.
#[derive(Clone, Debug, Default)]
pub struct Receipt {
    /// Line count for text kinds.
    pub lines: Option<usize>,
    /// `(rows, cols)` for CSV.
    pub table: Option<(usize, usize)>,
    /// `(width, height)` for pictures and videos.
    pub dims: Option<(u32, u32)>,
    /// Duration in milliseconds for video/audio media.
    pub duration_ms: Option<u64>,
    /// Entry count of an archive listing.
    pub files: Option<u64>,
    /// Typst compile warnings.
    pub warnings: Vec<String>,
    /// Local images inlined into an `.html` page (120 §8).
    pub images: Option<usize>,
    /// `show{height}` as `(asked, used)` after the 80–2000 clamp (120 §6).
    pub height: Option<(u32, u32)>,
    /// Why the kind was demoted to [`Kind::File`] by the ingest sniff (120 §9a).
    pub demoted: Option<&'static str>,
    /// The editable source file of a text kind: the draft, or the `path` shown (150 §D2).
    pub file: Option<PathBuf>,
    /// `show{edits}`: how many were applied (150 §D5); `Some(0)` = republished unchanged.
    pub edits: Option<usize>,
    /// `show{edits}` on an HTML page whose only base was the published blob: images already inlined.
    pub base_inlined: bool,
    /// The pre-publish page check of an `.html` page (150 §D4).
    pub check: Option<Check>,
    /// `.typ` (250 §3): compile diagnostics, one `name:line:col: severity: message` per line;
    /// stored and shown even when the document does not compile.
    pub typst: Option<String>,
}

/// How `show`'s page check ended (150 §D4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    /// A client rendered the page and its console had no `error` line.
    Ok {
        /// Who rendered (`desktop`, `web`, `phone`).
        client: &'static str,
        /// The reported height; `None` for the web client's unmeasured 80.
        height: Option<u32>,
        /// `warning` lines.
        warnings: usize,
    },
    /// Published unchecked: no renderer, the client failed, timed out, or never finished loading.
    Skipped(String),
}

/// `shown report.pdf (v1 · 3 pages · 84.2 kB) · source report.md · file <draft>`;
/// `shown archive.zip (v1 · 42 files · 3.1 MB)`; `shown flow.mmd (v1 · mermaid · 12 lines · 1.2 kB)`;
/// `shown chart.html (v2 · 212 lines · 48.0 kB · 2 images inlined · height 600 · 2 edits applied)
/// · checked on desktop: height 612 · file <draft>` + the audience line.
pub fn receipt(a: &Artifact, x: &Receipt) -> String {
    let mut parts = vec![format!("v{}", a.version)];
    if a.kind == Kind::Mermaid {
        parts.push("mermaid".to_owned());
    }
    if let Some(p) = a.pages {
        parts.push(format!("{p} pages"));
    }
    if let Some(n) = x.files {
        parts.push(format!("{n} files"));
    }
    if let Some(l) = x.lines {
        parts.push(format!("{l} lines"));
    }
    if let Some((r, c)) = x.table {
        parts.push(format!("{r} rows × {c} cols"));
    }
    if let Some(ms) = x.duration_ms {
        parts.push(format!("{:.1} s", (ms as f64) / 1_000.0));
    }
    match x.dims {
        Some((w, h)) => {
            parts.push(format!("{w}×{h}"));
            if matches!(a.kind, Kind::Video | Kind::Image) {
                parts.push(platform::fmt::bytes(a.bytes));
            }
        }
        None => parts.push(platform::fmt::bytes(a.bytes)),
    }
    if let Some(n) = x.images.filter(|n| *n > 0) {
        parts.push(format!(
            "{n} image{} inlined",
            if n == 1 { "" } else { "s" }
        ));
    }
    match x.height {
        Some((asked, used)) if asked != used => parts.push(format!("height {asked} → {used}")),
        Some((_, used)) => parts.push(format!("height {used}")),
        None => {}
    }
    if let Some(n) = x.edits.filter(|n| *n > 0) {
        parts.push(format!("{n} edit{} applied", if n == 1 { "" } else { "s" }));
    }
    let mut out = format!("shown {} ({})", a.name, parts.join(" · "));
    if let Some(name) = a.source.as_deref().and_then(Path::file_name) {
        out.push_str(&format!(" · source {}", name.to_string_lossy()));
    }
    if let Some(first) = x.warnings.first() {
        out.push_str(&format!(
            " · warnings: {} (first: {first})",
            x.warnings.len()
        ));
    }
    match &x.check {
        Some(Check::Ok {
            client,
            height,
            warnings,
        }) => {
            match height {
                Some(h) => out.push_str(&format!(" · checked on {client}: height {h}")),
                None => out.push_str(&format!(" · checked on {client} (not measured)")),
            }
            if *warnings > 0 {
                out.push_str(&format!(" · {warnings} warning(s)"));
            }
        }
        Some(Check::Skipped(why)) => out.push_str(&format!(" · not checked: {why}")),
        None => {}
    }
    if let Some(f) = &x.file {
        out.push_str(&format!(" · file {}", f.display()));
    }
    if x.base_inlined {
        out.push_str(" · edited the published page (images already inlined)");
    }
    if a.kind == Kind::Html {
        out.push_str(
            "\nlive page in the theuth app (desktop, web, phone); Slack/Telegram/Signal/WhatsApp get the \
             file; TUI the source. To change it: show{name, edits} or edit() the file above and \
             show{path} — never resend the page.",
        );
    }
    if let Some(diags) = x.typst.as_deref().filter(|d| !d.is_empty()) {
        out.push('\n');
        out.push_str(diags.trim_end());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_by_extension() {
        assert_eq!(of("README.md"), Kind::Markdown);
        assert_eq!(of("archive.tar.gz"), Kind::Archive);
        assert_eq!(of("a.tar.gz"), Kind::Archive);
        assert_eq!(of("A.ZIP"), Kind::Archive);
        assert_eq!(of("site.tgz"), Kind::Archive);
        assert_eq!(of("x.mmd"), Kind::Mermaid);
        assert_eq!(of("x.mermaid"), Kind::Mermaid);
        assert_eq!(of("report.typ"), Kind::Typst);
        assert_eq!(of("part.glb"), Kind::Model);
        assert_eq!(of("clip.mp4"), Kind::Video);
        assert_eq!(of("clip.webm"), Kind::Video);
        assert_eq!(of("clip.mov"), Kind::Video);
        assert_eq!(of("clip.m4v"), Kind::Video);
        assert_eq!(of("song.mp3"), Kind::Audio);
        assert_eq!(of("voice.wav"), Kind::Audio);
        assert_eq!(of("note.ogg"), Kind::Audio);
        assert_eq!(of("track.m4a"), Kind::Audio);
        assert_eq!(of("master.flac"), Kind::Audio);
        assert_eq!(of("stream.aac"), Kind::Audio);
        assert_eq!(mime(Kind::Video, "clip.mp4"), "video/mp4");
        assert_eq!(mime(Kind::Video, "clip.webm"), "video/webm");
        assert_eq!(mime(Kind::Video, "clip.mov"), "video/quicktime");
        assert_eq!(mime(Kind::Audio, "voice.wav"), "audio/wav");
        assert_eq!(mime(Kind::Audio, "song.mp3"), "audio/mpeg");
        assert_eq!(mime(Kind::Audio, "master.flac"), "audio/flac");
        assert_eq!(of("part.gltf"), Kind::Model);
        assert_eq!(of("part.stl"), Kind::Model);
        assert_eq!(of("part.3mf"), Kind::Model);
        assert_eq!(of("plot.scene3d"), Kind::Scene);
        assert_eq!(of("part.step"), Kind::File);
        assert_eq!(of("part.obj"), Kind::File);
        assert_eq!(of("Chart.SVG"), Kind::Svg);
        assert_eq!(of("main.rs"), Kind::Text);
        assert_eq!(of("noext"), Kind::File);
        assert_eq!(of("panel.openui"), Kind::Text);
        assert_eq!(mime(Kind::Text, "panel.openui"), "text/plain");
        assert_eq!(mime(Kind::App, "panel.openui"), "text/x-openui");
        assert_eq!(mime(Kind::Mermaid, "x.mmd"), "text/vnd.mermaid");
        assert_eq!(mime(Kind::Typst, "report.typ"), "text/x-typst");
        assert_eq!(mime(Kind::Model, "part.glb"), "model/gltf-binary");
        assert_eq!(mime(Kind::Model, "part.gltf"), "model/gltf+json");
        assert_eq!(mime(Kind::Model, "part.stl"), "model/stl");
        assert_eq!(
            mime(Kind::Model, "part.3mf"),
            "application/vnd.ms-package.3dmanufacturing-3dmodel+xml"
        );
        assert_eq!(
            mime(Kind::Scene, "plot.scene3d"),
            "application/x-theuth-scene3d"
        );
        assert_eq!(mime(Kind::Archive, "a.zip"), "application/zip");
        assert_eq!(mime(Kind::Archive, "a.tar"), "application/x-tar");
        assert_eq!(mime(Kind::Archive, "a.tar.gz"), "application/gzip");
        assert_eq!(of("torch-2.0-py3-none-any.whl"), Kind::Archive);
        assert_eq!(
            mime(Kind::Archive, "torch-2.0-py3-none-any.whl"),
            "application/zip"
        );
        assert_eq!(of("Backup.7Z"), Kind::Archive);
        assert_eq!(
            mime(Kind::Archive, "Backup.7Z"),
            "application/x-7z-compressed"
        );
        assert_eq!(of("app.jar"), Kind::Archive);
        assert_eq!(mime(Kind::Archive, "app.jar"), "application/java-archive");
        assert_eq!(of("serde-1.0.0.crate"), Kind::Archive);
        assert_eq!(of("dump.gz"), Kind::File);
        assert_eq!(of("libc.a"), Kind::File);
        assert_eq!(mime(Kind::Archive, "blob.bin"), "application/octet-stream");
        assert_eq!(of("thread.eml"), Kind::File);
        assert_eq!(of("archive.mbox"), Kind::File);
        assert_eq!(of("outlook.msg"), Kind::File);
        assert_eq!(mime(Kind::File, "thread.eml"), "message/rfc822");
        assert_eq!(mime(Kind::File, "archive.mbox"), "application/mbox");
        assert_eq!(
            mime(Kind::File, "outlook.msg"),
            "application/vnd.ms-outlook"
        );
    }

    #[test]
    fn kind_wire_round_trip() {
        for k in [
            Kind::Markdown,
            Kind::Text,
            Kind::Csv,
            Kind::Image,
            Kind::Video,
            Kind::Audio,
            Kind::Svg,
            Kind::Pdf,
            Kind::Html,
            Kind::App,
            Kind::Archive,
            Kind::Mermaid,
            Kind::Model,
            Kind::Scene,
            Kind::Typst,
            Kind::WebArchive,
            Kind::File,
        ] {
            assert_eq!(Kind::parse(k.as_str()), Some(k));
            assert_eq!(
                serde_json::to_string(&k).unwrap(),
                format!("\"{}\"", k.as_str())
            );
        }
        assert_eq!(Kind::parse("zip"), None);
        // 252 §6.1: `Kind::WebArchive` is never derived from an extension.
        assert_ne!(of("site-post.webarchive.json"), Kind::WebArchive);
    }

    fn record(name: &str, kind: Kind, bytes: u64) -> Artifact {
        Artifact {
            id: "0".repeat(16),
            session: runtime::SessionId::new(),
            call_id: "c".into(),
            name: name.into(),
            title: name.into(),
            kind,
            mime: mime(kind, name),
            bytes,
            version: 1,
            path: Path::new(name).to_path_buf(),
            source: None,
            preview: None,
            pages: None,
            origin: None,
            media: None,
            created_at: 0,
            rowid: None,
            project: None,
        }
    }

    #[test]
    fn receipts_by_kind() {
        let x = Receipt {
            files: Some(42),
            ..Receipt::default()
        };
        assert_eq!(
            receipt(&record("archive.zip", Kind::Archive, 3 * 1024 * 1024), &x),
            "shown archive.zip (v1 · 42 files · 3.1 MB)"
        );
        let x = Receipt {
            lines: Some(12),
            ..Receipt::default()
        };
        assert_eq!(
            receipt(&record("flow.mmd", Kind::Mermaid, 200), &x),
            "shown flow.mmd (v1 · mermaid · 12 lines · 200 B)"
        );
        assert_eq!(
            receipt(&record("notes.txt", Kind::Text, 200), &x),
            "shown notes.txt (v1 · 12 lines · 200 B)"
        );
        let x = Receipt {
            lines: Some(212),
            images: Some(2),
            height: Some((600, 600)),
            edits: Some(2),
            check: Some(Check::Ok {
                client: "desktop",
                height: Some(612),
                warnings: 1,
            }),
            file: Some(PathBuf::from("/d/drafts/s/chart.html")),
            ..Receipt::default()
        };
        assert_eq!(
            receipt(&record("chart.html", Kind::Html, 48 * 1024), &x),
            "shown chart.html (v1 · 212 lines · 49.2 kB · 2 images inlined · height 600 · 2 edits \
             applied) · checked on desktop: height 612 · 1 warning(s) · file \
             /d/drafts/s/chart.html\n\
             live page in the theuth app (desktop, web, phone); Slack/Telegram/Signal/WhatsApp get the \
             file; TUI the source. To change it: show{name, edits} or edit() the file above and \
             show{path} — never resend the page."
        );
        let x = Receipt {
            lines: Some(1),
            images: Some(1),
            height: Some((3000, 2000)),
            edits: Some(0),
            check: Some(Check::Skipped("no renderer".into())),
            base_inlined: true,
            ..Receipt::default()
        };
        assert!(receipt(&record("p.html", Kind::Html, 10), &x).starts_with(
            "shown p.html (v1 · 1 lines · 10 B · 1 image inlined · height 3000 → 2000) · not \
             checked: no renderer · edited the published page (images already inlined)\n"
        ));
        let x = Receipt {
            check: Some(Check::Ok {
                client: "web",
                height: None,
                warnings: 0,
            }),
            ..Receipt::default()
        };
        assert!(
            receipt(&record("p.html", Kind::Html, 10), &x)
                .starts_with("shown p.html (v1 · 10 B) · checked on web (not measured)\n")
        );
    }

    #[test]
    fn csv_quoted_fields() {
        let src = b"a,b\n\"x, y\",\"line1\nline2\"\n1,2\n";
        let (h, rows, total) = csv_table(src, false, 1).unwrap();
        assert_eq!(h, ["a", "b"]);
        assert_eq!(rows, [["x, y", "line1\nline2"]]);
        assert_eq!(total, 2);
    }
}
