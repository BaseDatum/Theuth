// 144-W1 owns this file.
//! The file route (§4.1 row 1): `tools::doc::detect` + `tools::doc::to_markdown_with_images` for
//! documents and email (Office, ODF, RTF, EPUB, PDF, EML, MBOX, MSG), verbatim for txt/md; the
//! original lands in the attachment store as `blob`. Audio/video files are classified here too and
//! run their own routes.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use tools::doc::{Format, Kind};

use super::{AUDIO_EXTS, TEXT_EXTS, VIDEO_EXTS, too_large, unsupported};
use crate::ingest::{Ctx, Extracted, save_blob};
use crate::notebook::SourceOrigin;
use crate::store::SourceRow;

/// Name, lowercase extension and sha of a file on disk; `Audio | Video | File` by extension.
pub async fn preflight(ctx: &Ctx, path: &Path) -> anyhow::Result<(SourceOrigin, Option<String>)> {
    let md = tokio::fs::metadata(path)
        .await
        .with_context(|| format!("read {}", path.display()))?;
    anyhow::ensure!(md.is_file(), "{} is not a file", path.display());
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_owned();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let p = path.to_path_buf();
    let sha256 = tokio::task::spawn_blocking(move || sha256_file(&p)).await??;
    let origin = if AUDIO_EXTS.contains(&ext.as_str()) {
        SourceOrigin::Audio {
            name,
            sha256,
            ext: ext.clone(),
        }
    } else if VIDEO_EXTS.contains(&ext.as_str()) {
        SourceOrigin::Video {
            name,
            sha256,
            ext: ext.clone(),
        }
    } else {
        SourceOrigin::File {
            name,
            sha256,
            ext: ext.clone(),
        }
    };
    let refusal = if md.len() > ctx.cfg.max_source_bytes {
        Some(too_large(md.len(), ctx.cfg.max_source_bytes))
    } else if matches!(origin, SourceOrigin::File { .. })
        && !TEXT_EXTS.contains(&ext.as_str())
        && !tools::doc::extensions().contains(&ext.as_str())
    {
        Some(unsupported(&ext))
    } else {
        None
    };
    Ok((origin, refusal))
}

fn sha256_file(path: &Path) -> anyhow::Result<String> {
    Ok(platform::sha256::file(path)?)
}

/// Read the original (`blob`, else the path it was added from), copy it into the attachment store
/// when it is not there yet, convert.
pub async fn extract(ctx: &Ctx, row: &SourceRow) -> anyhow::Result<Extracted> {
    let SourceOrigin::File { name, ext, .. } = &row.origin else {
        anyhow::bail!("file route on a {} origin", row.origin.key());
    };
    let (bytes, blob) = load(ctx, row).await?;
    let path_hint: Cow<'_, Path> = if Path::new(name).extension().is_some() || ext.is_empty() {
        Cow::Borrowed(Path::new(name))
    } else {
        Cow::Owned(PathBuf::from(format!("{name}.{ext}")))
    };
    let byte_len = bytes.len() as u64;
    let kind = tools::doc::detect(&bytes, Some(path_hint.as_ref()));
    let pages = matches!(kind, Some(Kind::Doc(Format::Pdf)))
        .then(|| pdf_pages(&bytes))
        .flatten();
    let markdown = match kind {
        Some(k) => tools::doc::to_markdown_with_images(bytes, k, &ctx.data_dir)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?,
        None if TEXT_EXTS.contains(&ext.as_str()) => String::from_utf8_lossy(&bytes).into_owned(),
        None => anyhow::bail!("{}", unsupported(ext)),
    };
    Ok(Extracted {
        markdown,
        title: Some(name.clone()),
        meta: serde_json::json!({ "name": name, "ext": ext }),
        bytes: Some(byte_len),
        pages,
        duration_ms: None,
        blob: Some(blob),
        origin: None,
    })
}

/// The bytes of a file source and the attachment path they live at (copied in on first use).
pub async fn load(ctx: &Ctx, row: &SourceRow) -> anyhow::Result<(Vec<u8>, String)> {
    let (name, ext) = match &row.origin {
        SourceOrigin::File { name, ext, .. }
        | SourceOrigin::Audio { name, ext, .. }
        | SourceOrigin::Video { name, ext, .. } => (name, ext),
        o => anyhow::bail!("not a file origin: {}", o.key()),
    };
    let from = row
        .blob
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("{name}: the original is not on this engine (no blob)"))?;
    let meta = tokio::fs::metadata(from)
        .await
        .with_context(|| format!("read {from}"))?;
    anyhow::ensure!(
        meta.len() <= ctx.cfg.max_source_bytes,
        "{}",
        too_large(meta.len(), ctx.cfg.max_source_bytes)
    );
    let bytes = tokio::fs::read(from)
        .await
        .with_context(|| format!("read {from}"))?;
    anyhow::ensure!(
        bytes.len() as u64 <= ctx.cfg.max_source_bytes,
        "{}",
        too_large(bytes.len() as u64, ctx.cfg.max_source_bytes)
    );
    let attachments = ctx.data_dir.join("attachments");
    let blob = if Path::new(from).starts_with(&attachments) {
        from.to_owned()
    } else {
        let (b, e, d) = (bytes.clone(), ext.clone(), ctx.data_dir.clone());
        tokio::task::spawn_blocking(move || save_blob(&b, &e, &d))
            .await??
            .to_string_lossy()
            .into_owned()
    };
    Ok((bytes, blob))
}

/// `ponytail:` page count by scanning for page objects — the converter reports none on success.
/// Good for every PDF a writer produces; a stream-compressed object tree hides them (→ `None`).
pub fn pdf_pages(bytes: &[u8]) -> Option<u32> {
    let hay = String::from_utf8_lossy(bytes);
    let n = hay
        .match_indices("/Type")
        .filter(|(i, _)| {
            let rest = hay[*i + 5..].trim_start();
            rest.starts_with("/Page") && !rest.starts_with("/Pages")
        })
        .count() as u32;
    (n > 0).then_some(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PDF: &[u8] = include_bytes!("../../../tests/fixtures/ingest/two-pages.pdf");

    #[test]
    fn pdf_pages_counts_page_objects_not_the_tree() {
        assert_eq!(pdf_pages(PDF), Some(2));
        assert_eq!(pdf_pages(b"%PDF-1.4 nothing"), None);
    }

    #[tokio::test]
    async fn the_two_page_pdf_converts_to_markdown_with_both_pages() {
        let t = std::time::Instant::now();
        let md = tools::doc::to_markdown(PDF.to_vec(), Format::Pdf)
            .await
            .unwrap();
        eprintln!("pdf → markdown in {:?}: {md:?}", t.elapsed());
        assert!(md.contains("Hello notebooks"), "{md}");
        assert!(md.contains("Second page here"), "{md}");
    }

    async fn test_ctx(dir: &Path) -> Ctx {
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.to_path_buf());
        let store = crate::store::Store::open(dir).await.unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let helper = crate::helper::Helper::new(tx, rt.shutdown.clone());
        let docs = kameo::actor::Spawn::spawn(crate::actor::DocumentActor::new(
            store.clone(),
            helper,
            crate::DocumentsConfig::default(),
            rt.clone(),
        ));
        Ctx {
            docs,
            store,
            rt,
            cfg: std::sync::Arc::new(crate::ingest::NotebooksConfig::default()),
            data_dir: dir.to_path_buf(),
        }
    }

    #[tokio::test]
    async fn preflight_accepts_email_and_doc_extensions_and_extracts_eml() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path()).await;

        let eml = dir.path().join("thread.eml");
        std::fs::write(
            &eml,
            "From: Alice <alice@example.com>\r\n\
             To: Bob <bob@example.com>\r\n\
             Subject: Quarterly Sync\r\n\
             Date: Thu, 3 Dec 2026 10:00:00 +0000\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             \r\n\
             Agenda item: ship document conversion.\r\n",
        )
        .unwrap();
        let (origin, refusal) = preflight(&ctx, &eml).await.unwrap();
        assert_eq!(refusal, None, "preflight must accept .eml");

        for name in ["mail.mbox", "outlook.msg", "report.docx"] {
            let p = dir.path().join(name);
            std::fs::write(&p, b"placeholder").unwrap();
            let (_, r) = preflight(&ctx, &p).await.unwrap();
            assert_eq!(r, None, "preflight must accept {name}");
        }

        let odd = dir.path().join("unknown.xyz");
        std::fs::write(&odd, b"nope").unwrap();
        let (_, r) = preflight(&ctx, &odd).await.unwrap();
        assert!(
            r.as_deref()
                .is_some_and(|s| s.starts_with("415 unsupported")),
            "{r:?}"
        );

        let row = SourceRow {
            id: crate::meta::DocId::new(),
            origin,
            status: crate::notebook::SourceStatus::New,
            error: None,
            attempts: 0,
            blob: Some(eml.to_string_lossy().into_owned()),
            fetched_ms: None,
            content_sha: None,
            changed_since: None,
            bytes: None,
            words: None,
            duration_ms: None,
            pages: None,
            meta: serde_json::Value::Null,
            insights: 0,
        };
        let ex = extract(&ctx, &row).await.unwrap();
        assert!(ex.markdown.contains("Quarterly Sync"), "{}", ex.markdown);
        assert!(
            ex.markdown.contains("ship document conversion"),
            "{}",
            ex.markdown
        );
        assert_eq!(ex.pages, None);

        // PDF extract computes pages and byte length without cloning bytes.
        let pdf_path = dir.path().join("two-pages.pdf");
        std::fs::write(&pdf_path, PDF).unwrap();
        let (pdf_origin, pdf_refusal) = preflight(&ctx, &pdf_path).await.unwrap();
        assert_eq!(pdf_refusal, None);
        let pdf_row = SourceRow {
            id: crate::meta::DocId::new(),
            origin: pdf_origin,
            status: crate::notebook::SourceStatus::New,
            error: None,
            attempts: 0,
            blob: Some(pdf_path.to_string_lossy().into_owned()),
            fetched_ms: None,
            content_sha: None,
            changed_since: None,
            bytes: None,
            words: None,
            duration_ms: None,
            pages: None,
            meta: serde_json::Value::Null,
            insights: 0,
        };
        let pdf_ex = extract(&ctx, &pdf_row).await.unwrap();
        assert_eq!(pdf_ex.pages, Some(2));
        assert_eq!(pdf_ex.bytes, Some(PDF.len() as u64));

        // load() rejects files exceeding max_source_bytes via metadata before reading.
        let huge = dir.path().join("huge.pdf");
        std::fs::File::create(&huge)
            .unwrap()
            .set_len(ctx.cfg.max_source_bytes + 1)
            .unwrap();
        let huge_row = SourceRow {
            blob: Some(huge.to_string_lossy().into_owned()),
            ..pdf_row
        };
        let err = load(&ctx, &huge_row).await.unwrap_err().to_string();
        assert!(
            err.contains("too large") && err.contains("32 MB cap"),
            "{err}"
        );
    }
}
