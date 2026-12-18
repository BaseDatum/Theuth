use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use super::fixtures;
use super::{Extractor, Skip, TextSource, Unit};
use crate::fs::{Documents, GrepQuery, grep_run};

fn run(root: &Path, pattern: &str, documents: Documents, x: &Extractor) -> String {
    let q = GrepQuery {
        pattern,
        glob: None,
        limit: 200,
        documents,
    };
    grep_run(root, root, None, &q, x).unwrap()
}

fn corpus() -> (tempfile::TempDir, PathBuf) {
    let dir = crate::test_dir("grep-docs");
    let root = dir.path().join("corpus");
    std::fs::create_dir(&root).unwrap();
    fixtures::corpus(&root).unwrap();
    (dir, root)
}

#[test]
fn every_core_format_reports_its_location() {
    let (_g, root) = corpus();
    let out = run(
        &root,
        "needle",
        Documents::Auto,
        &Extractor::new(Vec::new(), None),
    );
    assert_eq!(
        out,
        [
            "analysis.ipynb:cell 2, line 1: print('needle')",
            "analysis.ipynb:cell 2, line 2: needle",
            "book.epub:chapter 2, line 3: the needle chapter",
            "bundle.zip!inner/docs.tar.gz!deep/notes.txt:2: needle in a tar",
            "bundle.zip!inner/docs.tar.gz!deep/report.pdf:page 2, line 1: Results the needle is on page two",
            "deck.pptx:slide 3, line 2: needle on slide three",
            "inbox.mbox:message 2 \"Second\", line 10: a needle in mail",
            "memo.docx:5: a needle in Word",
            "note.eml:11: the needle ships today.",
            "readme.txt:2: plain needle line",
            "report.pdf:page 2, line 1: Results the needle is on page two",
        ]
        .join("\n")
    );
}

#[test]
fn plain_text_output_is_unchanged() {
    let dir = crate::test_dir("grep-docs-plain");
    let root = dir.path();
    std::fs::write(root.join("a.rs"), "fn hit() {}\nno\n").unwrap();
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("sub/b.txt"), "x\nhit here\nhit again\n").unwrap();
    std::fs::write(root.join("bin.dat"), b"hit\0binary").unwrap();
    let auto = run(
        root,
        "hit",
        Documents::Auto,
        &Extractor::new(Vec::new(), None),
    );
    let off = run(
        root,
        "hit",
        Documents::Off,
        &Extractor::new(Vec::new(), None),
    );
    assert_eq!(auto, off);
    assert_eq!(
        auto,
        "a.rs:1: fn hit() {}\nsub/b.txt:2: hit here\nsub/b.txt:3: hit again"
    );
}

#[test]
fn only_and_off_select_what_is_searched() {
    let (_g, root) = corpus();
    let only = run(
        &root,
        "needle",
        Documents::Only,
        &Extractor::new(Vec::new(), None),
    );
    assert!(!only.contains("readme.txt"), "{only}");
    assert!(only.contains("report.pdf:page 2, line 1:"), "{only}");
    let off = run(
        &root,
        "needle",
        Documents::Off,
        &Extractor::new(Vec::new(), None),
    );
    // The notebook, mailbox and email are text: searched raw when documents are off.
    assert!(off.contains("readme.txt:2: plain needle line"), "{off}");
    // No document locations, no archive members.
    assert!(!off.contains(":page "), "{off}");
    assert!(!off.contains("bundle.zip!"), "{off}");
}

#[test]
fn second_search_comes_from_the_cache_until_the_file_changes() {
    let (g, root) = corpus();
    let cache = g.path().join("cache");
    let first = Extractor::new(Vec::new(), Some(cache.clone()));
    let a = run(&root, "needle", Documents::Auto, &first);
    assert_eq!(first.stats.cache_hits.load(Relaxed), 0);
    // Eight documents and archives, plus the PDF inside the tar inside the zip.
    assert_eq!(first.stats.extracted.load(Relaxed), 9);

    let second = Extractor::new(Vec::new(), Some(cache.clone()));
    let b = run(&root, "needle", Documents::Auto, &second);
    assert_eq!(a, b);
    assert_eq!(
        second.stats.extracted.load(Relaxed),
        0,
        "no extraction on a repeat search"
    );
    assert_eq!(second.stats.cache_hits.load(Relaxed), 8);

    // A changed file (new content, new mtime) is extracted again; the rest still hit.
    let pdf = root.join("report.pdf");
    std::fs::write(&pdf, fixtures::pdf(&["fresh needle on page one"])).unwrap();
    let f = std::fs::File::options().append(true).open(&pdf).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
        .unwrap();
    let third = Extractor::new(Vec::new(), Some(cache));
    let c = run(&root, "needle", Documents::Auto, &third);
    assert_eq!(third.stats.extracted.load(Relaxed), 1);
    assert_eq!(third.stats.cache_hits.load(Relaxed), 7);
    assert!(
        c.contains("report.pdf:page 1, line 1: ## fresh needle on page one"),
        "{c}"
    );
    assert!(!c.contains("\nreport.pdf:page 2"), "{c}");
}

#[test]
fn cache_evicts_least_recently_used_past_its_cap() {
    use super::cache::{CAP_BYTES, Cache};
    let dir = crate::test_dir("grep-docs-lru");
    let entry = super::Extracted {
        docs: vec![super::Doc {
            suffix: String::new(),
            units: vec![Unit::whole("x".repeat(4096))],
        }],
        skips: Vec::new(),
    };
    let c = Cache::new(dir.path().to_path_buf(), CAP_BYTES);
    c.put("a", &entry);
    c.put("b", &entry);
    let size = std::fs::metadata(c.path("a")).unwrap().len();
    let age = |key: &str, secs: u64| {
        let f = std::fs::File::options()
            .append(true)
            .open(c.path(key))
            .unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    };
    age("a", 1_000);
    age("b", 2_000);
    // A hit is a use: "a" becomes the most recently used of the two.
    assert_eq!(c.get("a").unwrap(), entry);
    // Three entries against a cap of 2.5: the least recently used ("b") goes.
    let small = Cache::new(dir.path().to_path_buf(), size * 5 / 2);
    small.put("c", &entry);
    small.evict();
    assert!(c.get("a").is_some());
    assert!(c.get("b").is_none());
    assert!(c.get("c").is_some());
}

fn nested_zips(levels: usize, inner: &[u8]) -> Vec<u8> {
    let mut bytes = fixtures::zip(&[("deep.txt", inner)]);
    for i in 0..levels {
        bytes = fixtures::zip(&[(&format!("level{i}.zip"), &bytes)]);
    }
    bytes
}

#[test]
fn archive_bombs_are_bounded() {
    let dir = crate::test_dir("grep-docs-bombs");
    let root = dir.path();
    // a.zip!level2.zip!level1.zip!level0.zip!deep.txt: the fourth archive is past depth 3.
    std::fs::write(root.join("deep.zip"), nested_zips(3, b"needle\n")).unwrap();
    // Within depth: found.
    std::fs::write(root.join("ok.zip"), nested_zips(2, b"needle\n")).unwrap();
    let out = run(
        root,
        "needle",
        Documents::Auto,
        &Extractor::new(Vec::new(), None),
    );
    assert_eq!(
        out,
        "ok.zip!level1.zip!level0.zip!deep.txt:1: needle\n[skipped: 1 over archive limits]"
    );

    let dir = crate::test_dir("grep-docs-bombs2");
    let root = dir.path();
    let members: Vec<(String, Vec<u8>)> = (0..6)
        .map(|i| (format!("m{i}.txt"), b"needle\n".to_vec()))
        .collect();
    let refs: Vec<(&str, &[u8])> = members
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    std::fs::write(root.join("many.zip"), fixtures::zip(&refs)).unwrap();
    let mut x = Extractor::new(Vec::new(), None);
    x.bounds.members = 3;
    let out = run(root, "needle", Documents::Auto, &x);
    assert_eq!(
        out,
        "many.zip!m0.txt:1: needle\nmany.zip!m1.txt:1: needle\nmany.zip!m2.txt:1: needle\n[skipped: 1 over archive limits]"
    );

    // Unpacked-bytes budget: the third 7-byte member would pass 20 bytes.
    let mut x = Extractor::new(Vec::new(), None);
    x.bounds.unpacked = 20;
    let out = run(root, "needle", Documents::Auto, &x);
    assert!(
        out.ends_with("many.zip!m1.txt:1: needle\n[skipped: 1 over archive limits]"),
        "{out}"
    );

    // Per-member size cap: an oversized PDF member is counted, not read.
    let dir = crate::test_dir("grep-docs-bombs3");
    let root = dir.path();
    let pdf = fixtures::pdf(&["needle"]);
    std::fs::write(root.join("big.zip"), fixtures::zip(&[("big.pdf", &pdf)])).unwrap();
    std::fs::write(
        root.join("big.tar.gz"),
        fixtures::gzip(&fixtures::tar(&[("big.pdf", &pdf)])),
    )
    .unwrap();
    let mut x = Extractor::new(Vec::new(), None);
    x.bounds.doc_bytes = 64;
    let out = run(root, "needle", Documents::Auto, &x);
    assert_eq!(out, "no matches\n[skipped: 2 too large]");
}

#[test]
fn encrypted_and_unsupported_files_are_counted() {
    let dir = crate::test_dir("grep-docs-skips");
    let root = dir.path();
    std::fs::write(
        root.join("locked.zip"),
        fixtures::zip_with(&[("secret.txt", b"needle\n")], true),
    )
    .unwrap();
    std::fs::write(root.join("app.sqlite"), b"SQLite format 3\0needle").unwrap();
    std::fs::write(root.join("broken.pdf"), b"%PDF-1.4\n\0\0 not a real body").unwrap();
    std::fs::write(root.join("plain.txt"), "needle\n").unwrap();
    let out = run(
        root,
        "needle",
        Documents::Auto,
        &Extractor::new(Vec::new(), None),
    );
    assert_eq!(
        out,
        "plain.txt:1: needle\n[skipped: 1 encrypted, 1 unsupported in this build, 1 unreadable]"
    );
}

struct Cells;

impl TextSource for Cells {
    fn claims(&self, ext: &str, _head: &[u8]) -> bool {
        ext == "cells"
    }

    fn extract(
        &self,
        path: &Path,
        _deadline: Instant,
        _max_text: usize,
    ) -> Result<Vec<Unit>, Skip> {
        let text = std::fs::read_to_string(path).map_err(|_| Skip::Unreadable)?;
        Ok(text
            .lines()
            .enumerate()
            .map(|(i, l)| Unit {
                loc: Some(format!("Sheet1!B{}", i + 1)),
                text: l.to_owned(),
                numbered: false,
            })
            .collect())
    }
}

#[test]
fn registered_sources_read_files_and_archive_members() {
    let dir = crate::test_dir("grep-docs-source");
    let root = dir.path();
    std::fs::write(root.join("book.cells"), "a\nneedle\n").unwrap();
    std::fs::write(
        root.join("pack.zip"),
        fixtures::zip(&[("in/book.cells", b"needle\nb\n")]),
    )
    .unwrap();
    let x = Extractor::new(vec![Arc::new(Cells)], None);
    let out = run(root, "needle", Documents::Auto, &x);
    assert_eq!(
        out,
        "book.cells:Sheet1!B2: needle\npack.zip!in/book.cells:Sheet1!B1: needle"
    );
}

#[test]
fn limit_caps_document_matches() {
    let (_g, root) = corpus();
    let q = GrepQuery {
        pattern: "needle",
        glob: Some("*.pdf"),
        limit: 1,
        documents: Documents::Auto,
    };
    let out = grep_run(&root, &root, None, &q, &Extractor::new(Vec::new(), None)).unwrap();
    assert_eq!(
        out,
        "report.pdf:page 2, line 1: Results the needle is on page two\n[… limit 1 reached]"
    );
}
