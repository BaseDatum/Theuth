//! Archives in `read_file` (a decompressed stream or a member listing) and
//! the `archive_extract` tool, over the [`archives`] crate.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Risk, Tool, ToolCx, ToolOutput};

/// How long `read_file` may spend decoding or listing an archive.
const READ_DEADLINE: Duration = Duration::from_secs(30);
/// How long `archive_extract` may spend.
const EXTRACT_DEADLINE: Duration = Duration::from_secs(600);
/// Hint closing every listing.
const MEMBER_HINT: &str =
    "Use file_query (format archive, op member) to read one member, archive_extract to unpack.";

/// What `read_file` shows for an archive.
pub(crate) enum Shown {
    /// Decompressed bytes that are an image: show the picture.
    Image(Vec<u8>),
    /// Text with an optional header note.
    Text(Option<String>, String),
}

fn limits(deadline: Duration) -> archives::Limits {
    archives::Limits {
        deadline: Some(Instant::now() + deadline),
        ..archives::Limits::default()
    }
}

/// `read_file`'s view of `bytes` when they are an archive or a compressed
/// stream; `None` for anything else. `name` is the shown path (extension
/// hints); `cache_dir` is where rendered-document images go.
pub(crate) async fn read(
    bytes: &[u8],
    name: &str,
    cache_dir: &Path,
) -> Option<anyhow::Result<Shown>> {
    let head = &bytes[..bytes.len().min(archives::HEAD_BYTES)];
    let detected = archives::detect(head, name)?;
    // Office/ODF/EPUB are zips too: documents keep their Markdown rendering.
    if crate::doc::detect(bytes, Some(Path::new(name))).is_some() {
        return None;
    }
    match detected {
        // A container that does not list (truncated, corrupt) is left to the binary guard: type guess and hex head.
        archives::Detected::Container(kind) if kind.listable() => {
            let mut cur = std::io::Cursor::new(bytes);
            archives::list(
                &mut cur,
                kind,
                archives::MAX_ENTRIES,
                &limits(READ_DEADLINE),
            )
            .ok()
            .map(|l| Ok(Shown::Text(None, render_listing(&l))))
        }
        archives::Detected::Container(kind) => {
            Some(Ok(Shown::Text(None, listing_text(bytes, kind, name))))
        }
        archives::Detected::Stream(codec) => Some(read_stream(bytes, codec, name, cache_dir).await),
    }
}

async fn read_stream(
    bytes: &[u8],
    codec: archives::Codec,
    name: &str,
    cache_dir: &Path,
) -> anyhow::Result<Shown> {
    let owned = bytes.to_vec();
    let decoded = tokio::task::spawn_blocking(move || {
        archives::decompress(
            &mut &owned[..],
            codec,
            owned.len() as u64,
            crate::fs::READ_MAX as usize,
            &limits(READ_DEADLINE),
        )
    })
    .await?
    .map_err(|e| anyhow::anyhow!("{name}: {} decompression failed: {e}", codec.name()))?;
    let mut note = format!(
        "[decompressed {}: {} → {} bytes",
        codec.name(),
        bytes.len(),
        decoded.bytes.len()
    );
    if decoded.truncated {
        note.push_str(", truncated");
    }
    note.push(']');
    let inner_name = strip_codec_ext(name);
    let inner = decoded.bytes;
    if crate::images::sniff(&inner).is_some() {
        return Ok(Shown::Image(inner));
    }
    // Depth 1: an inner archive is listed, never decompressed again.
    let head = &inner[..inner.len().min(archives::HEAD_BYTES)];
    let text = match archives::detect(head, &inner_name) {
        Some(archives::Detected::Container(kind)) => listing_text(&inner, kind, &inner_name),
        Some(archives::Detected::Stream(c)) => {
            format!(
                "{inner_name}: the decompressed data is itself a {} stream; not decompressed again",
                c.name()
            )
        }
        None if crate::doc::detect(&inner, Some(Path::new(&inner_name))).is_none()
            && crate::fs::looks_binary(&inner) =>
        {
            crate::fs::binary_head(&inner)
        }
        None => {
            let kind = crate::doc::detect(&inner, Some(Path::new(&inner_name)));
            let (doc_note, text) =
                crate::fs::text_of_detected(inner, &inner_name, kind, cache_dir).await?;
            if let Some(d) = doc_note {
                note = format!("{note}\n{d}");
            }
            text
        }
    };
    Ok(Shown::Text(None, format!("{note}\n{text}")))
}

/// `name` without its last extension (`a.txt.gz` → `a.txt`); `name.out` when there is none.
fn strip_codec_ext(name: &str) -> String {
    let base_start = name.rfind(['/', '\\']).map_or(0, |i| i + 1);
    match name[base_start..].rfind('.') {
        Some(dot) if dot > 0 => name[..base_start + dot].to_owned(),
        _ => format!("{name}.out"),
    }
}

fn listing_text(bytes: &[u8], kind: archives::Kind, name: &str) -> String {
    if !kind.listable() {
        return format!(
            "{name}: {} archive (Apple asset catalog / bill of materials); its members cannot be listed",
            kind.name()
        );
    }
    let mut cur = std::io::Cursor::new(bytes);
    match archives::list(
        &mut cur,
        kind,
        archives::MAX_ENTRIES,
        &limits(READ_DEADLINE),
    ) {
        Ok(l) => render_listing(&l),
        Err(e) => format!("{name}: could not list {} archive: {e}", kind.name()),
    }
}

fn render_listing(l: &archives::Listing) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "format: {}", l.format);
    let _ = write!(out, "entries: {}", l.total_entries);
    if l.truncated {
        let _ = write!(out, " (first {} listed)", l.entries.len());
    }
    out.push('\n');
    let _ = writeln!(out, "files: {}, dirs: {}", l.files, l.dirs);
    let _ = writeln!(out, "total size: {} bytes", l.total_size);
    if let Some(c) = l.total_compressed {
        let _ = writeln!(out, "compressed: {c} bytes");
    }
    if l.encrypted > 0 {
        let _ = writeln!(out, "encrypted: {}", l.encrypted);
    }
    if l.nested_archives > 0 {
        let _ = writeln!(
            out,
            "nested archives: {} (listed, not opened)",
            l.nested_archives
        );
    }
    if let Some(m) = &l.manifest {
        let _ = writeln!(out, "manifest: {m}");
    }
    for (k, v) in &l.meta {
        match v {
            serde_json::Value::String(s) => {
                let _ = writeln!(out, "{k}: {s}");
            }
            v => {
                let _ = writeln!(out, "{k}: {v}");
            }
        }
    }
    let width = l
        .entries
        .iter()
        .map(|e| e.size.to_string().len())
        .max()
        .unwrap_or(1);
    for e in &l.entries {
        let when = e
            .mtime
            .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            .map_or_else(
                || "-".to_owned(),
                |d| d.format("%Y-%m-%d %H:%M").to_string(),
            );
        let _ = write!(
            out,
            "{:>width$}  {when:<16}  {}",
            e.size,
            e.path.replace('\n', "\\n")
        );
        if e.is_dir() && !e.path.ends_with('/') {
            out.push('/');
        }
        if let Some(t) = &e.link {
            let _ = write!(out, " -> {t}");
        }
        if e.encrypted {
            out.push_str(" [encrypted]");
        }
        out.push('\n');
    }
    out.push_str(MEMBER_HINT);
    out
}

/// Arguments for [`ArchiveExtract`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ArchiveExtractArgs {
    /// Archive or compressed file, absolute or relative to the working directory (no `~`).
    pub path: PathBuf,
    /// Directory to unpack into; created if missing. Nothing is written outside it.
    pub out_dir: PathBuf,
    /// Only these members: exact member paths or directory prefixes. Empty or omitted = all.
    #[serde(default)]
    pub members: Option<Vec<String>>,
    /// Replace files that already exist (default false: they are skipped).
    #[serde(default)]
    pub overwrite: bool,
    /// Stop after this many MB written (default 1024, at most 8192).
    #[serde(default)]
    pub max_total_mb: Option<u64>,
    /// Stop after this many entries (default 10000).
    #[serde(default)]
    pub max_entries: Option<u64>,
}

/// Unpack an archive (or decompress a single compressed file) into a directory.
pub struct ArchiveExtract;

#[async_trait::async_trait]
impl Tool for ArchiveExtract {
    const NAME: &'static str = "archive_extract";
    const RISK: Risk = Risk::Mutating;
    type Args = ArchiveExtractArgs;

    fn description(&self) -> String {
        "Unpack an archive (zip and its packages, tar and .tar.gz/.bz2/.xz/.zst, 7z, rar, cab, ar/deb, rpm, cpio, xar, iso, asar …) into `out_dir`, or decompress a single .gz/.bz2/.xz/.zst/.lzma/.Z file to `out_dir/<name without the extension>`. `members` limits it to exact member paths or directory prefixes. Members with unsafe paths (absolute, `..`) and links are skipped, nested archives are written as files and never opened, existing files are skipped unless `overwrite`. Bounded by `max_total_mb` (default 1024, max 8192) and `max_entries` (default 10000). Returns a report: files written, directories, skipped members with reasons, total bytes, and why it stopped early if it did.".into()
    }

    async fn call(&self, a: ArchiveExtractArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let shown = a.path.display().to_string();
        let path = crate::seat::resolve(cx.session, &a.path);
        crate::seat::refuse_cell_record(&cx.resources.root, &path)?;
        let out_dir = crate::seat::writable(cx.session, &a.out_dir)?;
        anyhow::ensure!(
            !out_dir.starts_with(&path),
            "out_dir {} is inside the archive path {shown}",
            out_dir.display()
        );
        tokio::fs::create_dir_all(&out_dir)
            .await
            .map_err(|e| anyhow::anyhow!("{}: {e}", out_dir.display()))?;
        // Re-check after creation: new directories or symlinks must not escape the write root.
        let out_dir = crate::seat::writable(cx.session, &a.out_dir)?;
        crate::seat::refuse_internal_state(&cx.resources.root, &out_dir)?;
        let max_mb = a.max_total_mb.unwrap_or(1024);
        anyhow::ensure!(
            (1..=8192).contains(&max_mb),
            "max_total_mb must be 1..=8192"
        );
        let opts = archives::ExtractOptions {
            members: a.members.unwrap_or_default(),
            overwrite: a.overwrite,
            max_total_bytes: max_mb << 20,
            max_entries: a.max_entries.unwrap_or(10_000),
            limits: limits(EXTRACT_DEADLINE),
        };
        let report =
            tokio::task::spawn_blocking(move || extract_blocking(&path, &shown, &out_dir, &opts))
                .await??;
        Ok(ToolOutput::ok(render_report(&report)))
    }
}

fn extract_blocking(
    path: &Path,
    shown: &str,
    out_dir: &Path,
    opts: &archives::ExtractOptions,
) -> anyhow::Result<archives::ExtractReport> {
    let detected = archives::detect_path(path)
        .map_err(|e| anyhow::anyhow!("{shown}: {e}"))?
        .ok_or_else(|| anyhow::anyhow!("{shown}: not a recognised archive or compressed file"))?;
    match detected {
        archives::Detected::Container(kind) => {
            anyhow::ensure!(
                kind.listable(),
                "{shown}: {} archives cannot be unpacked",
                kind.name()
            );
            let mut f = std::io::BufReader::new(
                std::fs::File::open(path).map_err(|e| anyhow::anyhow!("{shown}: {e}"))?,
            );
            archives::extract(&mut f, kind, out_dir, opts)
        }
        archives::Detected::Stream(codec) => extract_stream(path, shown, codec, out_dir, opts),
    }
}

/// One compressed file → `out_dir/<name without codec ext>`, bounded by `max_total_bytes`.
fn extract_stream(
    path: &Path,
    shown: &str,
    codec: archives::Codec,
    out_dir: &Path,
    opts: &archives::ExtractOptions,
) -> anyhow::Result<archives::ExtractReport> {
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = strip_codec_ext(&base);
    let rel = archives::safe_rel_path(&name)
        .ok_or_else(|| anyhow::anyhow!("{shown}: unusable output name {name:?}"))?;
    let dest = out_dir.join(rel);
    let mut report = archives::ExtractReport {
        written: Vec::new(),
        dirs: 0,
        skipped: Vec::new(),
        total_bytes: 0,
        stopped: None,
    };
    let exists = std::fs::symlink_metadata(&dest).is_ok();
    if exists && !opts.overwrite {
        report.skipped.push(archives::Skipped {
            path: name,
            reason: "exists (pass overwrite to replace)".into(),
        });
        return Ok(report);
    }
    let file = std::fs::File::open(path).map_err(|e| anyhow::anyhow!("{shown}: {e}"))?;
    let mut dec = archives::decoder(codec, Box::new(std::io::BufReader::new(file)))?;
    // Write beside the destination, then rename: no half-written file on a bound or error.
    let tmp = out_dir.join(format!(".{name}.partial-{}", std::process::id()));
    let res = (|| -> anyhow::Result<u64> {
        let mut out = std::io::BufWriter::new(std::fs::File::create_new(&tmp)?);
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            opts.limits.check()?;
            let n = dec.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total += n as u64;
            anyhow::ensure!(
                total <= opts.max_total_bytes,
                "decompressed size exceeds max_total_mb ({} MB)",
                opts.max_total_bytes >> 20
            );
            out.write_all(&buf[..n])?;
        }
        out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        Ok(total)
    })();
    match res {
        Ok(total) => {
            if exists {
                std::fs::remove_file(&dest).ok();
            }
            std::fs::rename(&tmp, &dest)?;
            report.total_bytes = total;
            report.written.push(name);
        }
        Err(e) => {
            std::fs::remove_file(&tmp).ok();
            report.stopped = Some(format!("{shown}: {e}"));
        }
    }
    Ok(report)
}

fn render_report(r: &archives::ExtractReport) -> String {
    let first: Vec<&String> = r.written.iter().take(50).collect();
    let v = serde_json::json!({
        "written": r.written.len(),
        "written_paths": first,
        "written_paths_truncated": r.written.len() > 50,
        "dirs": r.dirs,
        "skipped": r.skipped,
        "total_bytes": r.total_bytes,
        "stopped": r.stopped,
    });
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn zip_bytes(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, body) in members {
            w.start_file(*name, o).unwrap();
            w.write_all(body).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    async fn read_file(path: &Path) -> String {
        let args: crate::fs::ReadFileArgs =
            serde_json::from_value(serde_json::json!({ "path": path })).unwrap();
        Tool::call(&crate::fs::ReadFile, args, cx())
            .await
            .unwrap()
            .content
    }

    async fn extract(v: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        let args: ArchiveExtractArgs = serde_json::from_value(v).unwrap();
        let out = Tool::call(&ArchiveExtract, args, cx()).await?;
        Ok(serde_json::from_str(&out.content).unwrap())
    }

    #[tokio::test]
    async fn read_file_decompresses_gzip_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt.gz");
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(b"hello\nworld\n").unwrap();
        std::fs::write(&path, gz.finish().unwrap()).unwrap();
        let text = read_file(&path).await;
        assert!(text.contains("[decompressed gzip: "), "{text}");
        assert!(text.contains("→ 12 bytes]"), "{text}");
        assert!(text.contains("hello") && text.contains("world"), "{text}");
    }

    #[tokio::test]
    async fn read_file_lists_a_zip_with_its_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.jar");
        std::fs::write(
            &path,
            zip_bytes(&[
                ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n"),
                ("a/b.class", b"xx"),
            ]),
        )
        .unwrap();
        let text = read_file(&path).await;
        assert!(text.contains("format: zip"), "{text}");
        assert!(text.contains("manifest: META-INF/MANIFEST.MF"), "{text}");
        assert!(text.contains("a/b.class"), "{text}");
        assert!(text.contains("archive_extract to unpack"), "{text}");
    }

    #[tokio::test]
    async fn archive_extract_writes_refuses_slip_and_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.zip");
        std::fs::write(&path, zip_bytes(&[("ok/a.txt", b"A"), ("../evil", b"E")])).unwrap();
        let out = dir.path().join("out");
        let r = extract(serde_json::json!({ "path": path, "out_dir": out }))
            .await
            .unwrap();
        assert_eq!(std::fs::read(out.join("ok/a.txt")).unwrap(), b"A");
        assert!(!dir.path().join("evil").exists());
        let skipped = r["skipped"].to_string();
        assert!(skipped.contains("../evil"), "{r}");
        assert_eq!(r["written"], 1, "{r}");

        std::fs::write(out.join("ok/a.txt"), b"mine").unwrap();
        let r = extract(serde_json::json!({ "path": path, "out_dir": out }))
            .await
            .unwrap();
        assert_eq!(std::fs::read(out.join("ok/a.txt")).unwrap(), b"mine");
        assert_eq!(r["written"], 0, "{r}");
        assert!(r["skipped"].to_string().contains("ok/a.txt"), "{r}");
    }

    #[tokio::test]
    async fn archive_extract_decompresses_a_stream() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.txt.gz");
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(b"payload").unwrap();
        std::fs::write(&path, gz.finish().unwrap()).unwrap();
        let out = dir.path().join("o");
        let r = extract(serde_json::json!({ "path": path, "out_dir": out }))
            .await
            .unwrap();
        assert_eq!(std::fs::read(out.join("data.txt")).unwrap(), b"payload");
        assert_eq!(r["written"], 1);
        let r = extract(serde_json::json!({ "path": path, "out_dir": out }))
            .await
            .unwrap();
        assert_eq!(r["written"], 0, "{r}");
    }

    #[tokio::test]
    async fn archive_extract_refuses_out_dir_inside_the_archive_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.zip");
        std::fs::write(&path, zip_bytes(&[("a", b"A")])).unwrap();
        let e = extract(serde_json::json!({ "path": path, "out_dir": path.join("sub") }))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("inside the archive path"), "{e}");
    }
}
