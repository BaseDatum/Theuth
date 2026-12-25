//! Fixture suite (25+ files across code, config, data, archives, images,
//! office, PDF and binaries, including extensionless and wrong-extension cases)
//! plus comparison against extension/magic fallback and cold-start timing.

#![cfg_attr(not(feature = "magika"), allow(dead_code, unused_imports))]

use std::io::Write as _;
use std::path::Path;
use std::time::Instant;

use filetype::{Method, fallback_only, identify_bytes, identify_path};

fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(data).unwrap();
        }
        zw.finish().unwrap();
    }
    buf.into_inner()
}

fn make_png() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, 2, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        writer
            .write_image_data(&[
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
            ])
            .unwrap();
    }
    out
}

fn make_jpeg() -> Vec<u8> {
    // Minimal valid JFIF JPEG header + EOI
    let mut v = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00,
    ];
    v.extend_from_slice(&[16u8; 64]);
    v.extend_from_slice(&[0xFF, 0xD9]);
    v
}

fn make_pdf() -> Vec<u8> {
    b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\nxref\n0 4\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n0000000115 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n190\n%%EOF\n".to_vec()
}

fn make_docx() -> Vec<u8> {
    make_zip(&[
        (
            "[Content_Types].xml",
            br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        ),
        (
            "_rels/.rels",
            br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
        ),
        (
            "word/document.xml",
            br#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Quarterly Engineering Report</w:t></w:r></w:p></w:body></w:document>"#,
        ),
    ])
}

fn make_xlsx() -> Vec<u8> {
    make_zip(&[
        (
            "[Content_Types].xml",
            br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
        ),
        (
            "_rels/.rels",
            br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            br#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"/></sheets></workbook>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            br#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="n"><v>42</v></c></row></sheetData></worksheet>"#,
        ),
    ])
}

fn make_gzip() -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(b"compressed payload content for magika test\n")
        .unwrap();
    enc.finish().unwrap()
}

fn make_tar() -> Vec<u8> {
    let mut ar = tar::Builder::new(Vec::new());
    let data = b"hello from tar archive\n";
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    ar.append_data(&mut header, "hello.txt", &data[..]).unwrap();
    ar.into_inner().unwrap()
}

fn make_elf() -> Vec<u8> {
    // Minimal 64-byte ELF64 little-endian header (x86_64 executable) + padding
    let mut buf = vec![0u8; 256];
    buf[0..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2; // 64-bit
    buf[5] = 1; // little endian
    buf[6] = 1; // ELF version 1
    buf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    buf[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
    buf[20..24].copy_from_slice(&1u32.to_le_bytes()); // version
    buf[52..54].copy_from_slice(&64u16.to_le_bytes()); // ehsize
    buf
}

fn make_macho() -> Vec<u8> {
    // Minimal 64-bit Mach-O little-endian header (ARM64 executable) + padding
    let mut buf = vec![0u8; 256];
    buf[0..4].copy_from_slice(&0xfeedfacf_u32.to_le_bytes()); // MH_MAGIC_64
    buf[4..8].copy_from_slice(&0x0100000c_u32.to_le_bytes()); // CPU_TYPE_ARM64
    buf[8..12].copy_from_slice(&0u32.to_le_bytes()); // CPU_SUBTYPE_ALL
    buf[12..16].copy_from_slice(&2u32.to_le_bytes()); // MH_EXECUTE
    buf
}

fn make_wasm() -> Vec<u8> {
    // Valid minimal WASM module header + empty type section
    vec![
        0x00, 0x61, 0x73, 0x6d, // \0asm
        0x01, 0x00, 0x00, 0x00, // version 1
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type section: () -> ()
    ]
}

fn make_sqlite() -> Vec<u8> {
    let mut buf = vec![0u8; 4096];
    buf[..16].copy_from_slice(b"SQLite format 3\0");
    buf[16..18].copy_from_slice(&4096u16.to_be_bytes());
    buf[18] = 1;
    buf[19] = 1;
    buf[21] = 64;
    buf[22] = 32;
    buf[23] = 32;
    buf[100] = 0x0d; // leaf table b-tree page
    buf
}

const RUST_SAMPLE: &[u8] = br#"use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub labels: HashMap<String, String>,
}

impl Config {
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            labels: HashMap::new(),
        }
    }
}

fn main() {
    let cfg = Config::new("127.0.0.1", 8080);
    println!("Listening on {}:{}", cfg.host, cfg.port);
}
"#;

const PYTHON_SAMPLE: &[u8] = br#"#!/usr/bin/env python3
from dataclasses import dataclass
from typing import Dict, List


@dataclass
class Metric:
    name: str
    values: List[float]
    tags: Dict[str, str]

    def mean(self) -> float:
        return sum(self.values) / len(self.values) if self.values else 0.0


def main() -> None:
    m = Metric("latency_ms", [12.4, 15.2, 11.8], {"env": "prod"})
    print(f"{m.name}: {m.mean():.2f}")


if __name__ == "__main__":
    main()
"#;

const JS_SAMPLE: &[u8] = br#"'use strict';
const fs = require('fs');
const path = require('path');

function loadManifest(filePath) {
  var raw = fs.readFileSync(path.resolve(filePath), 'utf8');
  var parsed = JSON.parse(raw);
  if (!parsed || typeof parsed.name !== 'string') {
    throw new Error('Invalid manifest');
  }
  return {
    name: parsed.name,
    version: parsed.version || '0.0.0',
    entries: Array.isArray(parsed.entries) ? parsed.entries : [],
  };
}

module.exports = { loadManifest };
"#;

const SHELL_SAMPLE: &[u8] = br#"#!/usr/bin/env bash
set -euo pipefail

DEPLOY_ENV="${1:-staging}"
echo "Deploying release to ${DEPLOY_ENV}..."
for svc in api worker scheduler; do
  echo "Restarting ${svc}"
done
"#;

const C_SAMPLE: &[u8] = br#"#include <stdio.h>
#include <stdlib.h>

typedef struct {
    int x;
    int y;
} Point;

int dot_product(const Point *a, const Point *b) {
    return a->x * b->x + a->y * b->y;
}

int main(int argc, char **argv) {
    Point p = { 3, 4 };
    Point q = { 5, 6 };
    printf("dot=%d\n", dot_product(&p, &q));
    return EXIT_SUCCESS;
}
"#;

const HTML_SAMPLE: &[u8] = br#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>System Status</title>
  <style>body { font-family: sans-serif; margin: 2rem; }</style>
</head>
<body>
  <main>
    <h1>All Systems Operational</h1>
    <p>Last verified at 12:00 UTC.</p>
  </main>
</body>
</html>
"#;

const SQL_SAMPLE: &[u8] = br#"CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY NOT NULL,
    owner_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    title TEXT DEFAULT ''
);

CREATE INDEX idx_sessions_owner ON sessions (owner_id, created_at DESC);

SELECT id, title FROM sessions WHERE owner_id = 'u_123' ORDER BY created_at DESC LIMIT 20;
"#;

const TOML_SAMPLE: &[u8] = br#"[package]
name = "theuth-engine"
version = "2.50.2"
edition = "2024"
license = "AGPL-3.0-or-later"

[dependencies]
tokio = { version = "1", features = ["full"] }
serde = { version = "1", features = ["derive"] }
anyhow = "1"

[profile.release]
lto = "thin"
codegen-units = 1
"#;

const YAML_SAMPLE: &[u8] = br#"apiVersion: apps/v1
kind: Deployment
metadata:
  name: theuth-relay
  labels:
    app: relay
spec:
  replicas: 3
  selector:
    matchLabels:
      app: relay
  template:
    spec:
      containers:
        - name: relay
          image: ghcr.io/skymoore/theuth-relay:latest
          ports:
            - containerPort: 443
"#;

const JSON_SAMPLE: &[u8] = br#"{
  "service": "theuth",
  "version": "2.50.2",
  "features": {
    "magika": true,
    "offline": true
  },
  "limits": {
    "max_files": 500,
    "timeout_secs": 30
  },
  "tags": ["filetype", "detection", "rust"]
}
"#;

const XML_SAMPLE: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<catalog xmlns="https://example.com/catalog">
  <item id="101">
    <title>Field Guide</title>
    <category>engineering</category>
    <available>true</available>
  </item>
  <item id="102">
    <title>Reference Manual</title>
    <category>documentation</category>
    <available>false</available>
  </item>
</catalog>
"#;

const CSV_SAMPLE: &[u8] = br#"timestamp,service,region,latency_ms,status_code
2026-12-25T00:00:00Z,api,us-west-2,14.2,200
2026-12-25T00:01:00Z,api,us-west-2,12.8,200
2026-12-25T00:02:00Z,worker,us-east-1,45.1,200
2026-12-25T00:03:00Z,api,eu-central-1,21.9,500
2026-12-25T00:04:00Z,worker,us-west-2,33.4,200
2026-12-25T00:05:00Z,api,us-west-2,11.7,200
"#;

const MARKDOWN_SAMPLE: &[u8] = br#"# Architecture Overview

## Core Components

- **Runtime**: manages plugin lifecycle and actor supervision.
- **Tools**: read-only and mutating agent capabilities behind policy gates.
- **Filetype**: offline content-based identification via Google Magika.

```rust
let id = filetype::identify_path(path)?;
println!("{} ({})", id.label, id.mime);
```
"#;

const SVG_SAMPLE: &[u8] = br##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 120" width="120" height="120">
  <rect width="120" height="120" rx="16" fill="#0f172a"/>
  <circle cx="60" cy="60" r="36" fill="#38bdf8"/>
  <path d="M40 60 L55 75 L82 45" stroke="#ffffff" stroke-width="6" fill="none"/>
</svg>
"##;

#[cfg(feature = "magika")]
#[test]
fn fixture_suite_identifies_25_plus_files_including_extensionless_and_wrong_extension() {
    let dir = tempfile::tempdir().unwrap();

    // (filename, bytes, accepted labels)
    let fixtures: Vec<(&str, Vec<u8>, &[&str])> = vec![
        // --- Code (normal, extensionless, wrong extension) ---
        ("main.rs", RUST_SAMPLE.to_vec(), &["rust"]),
        ("rust_noext", RUST_SAMPLE.to_vec(), &["rust"]),
        ("rust_as_txt.txt", RUST_SAMPLE.to_vec(), &["rust"]),
        ("script.py", PYTHON_SAMPLE.to_vec(), &["python"]),
        ("python_noext", PYTHON_SAMPLE.to_vec(), &["python"]),
        ("app.js", JS_SAMPLE.to_vec(), &["javascript"]),
        ("deploy_noext", SHELL_SAMPLE.to_vec(), &["shell"]),
        ("hello.c", C_SAMPLE.to_vec(), &["c"]),
        ("page.html", HTML_SAMPLE.to_vec(), &["html"]),
        ("html_as_txt.txt", HTML_SAMPLE.to_vec(), &["html"]),
        ("schema.sql", SQL_SAMPLE.to_vec(), &["sql"]),
        // --- Config ---
        ("Cargo.toml", TOML_SAMPLE.to_vec(), &["toml"]),
        ("config_toml.dat", TOML_SAMPLE.to_vec(), &["toml"]),
        ("deploy.yaml", YAML_SAMPLE.to_vec(), &["yaml"]),
        ("yaml_as_txt.txt", YAML_SAMPLE.to_vec(), &["yaml"]),
        ("README.md", MARKDOWN_SAMPLE.to_vec(), &["markdown"]),
        // --- Data ---
        ("data.json", JSON_SAMPLE.to_vec(), &["json"]),
        ("json_as_dat.dat", JSON_SAMPLE.to_vec(), &["json"]),
        ("catalog.xml", XML_SAMPLE.to_vec(), &["xml"]),
        ("metrics.csv", CSV_SAMPLE.to_vec(), &["csv"]),
        ("app.sqlite", make_sqlite(), &["sqlite"]),
        ("sqlite_as_txt.txt", make_sqlite(), &["sqlite"]),
        // --- Archives ---
        (
            "bundle.zip",
            make_zip(&[("notes.txt", b"hello archive\n")]),
            &["zip"],
        ),
        (
            "zip_as_txt.txt",
            make_zip(&[("notes.txt", b"hello archive\n")]),
            &["zip"],
        ),
        ("payload.gz", make_gzip(), &["gzip"]),
        ("package.tar", make_tar(), &["tar"]),
        // --- Images ---
        ("pixel.png", make_png(), &["png"]),
        ("png_as_txt.txt", make_png(), &["png"]),
        ("photo.jpg", make_jpeg(), &["jpeg"]),
        ("icon.svg", SVG_SAMPLE.to_vec(), &["svg"]),
        ("svg_as_txt.txt", SVG_SAMPLE.to_vec(), &["svg"]),
        // --- Office & PDF ---
        ("report.pdf", make_pdf(), &["pdf"]),
        ("pdf_as_txt.txt", make_pdf(), &["pdf"]),
        ("memo.docx", make_docx(), &["docx"]),
        ("docx_as_txt.txt", make_docx(), &["docx"]),
        ("sheet.xlsx", make_xlsx(), &["xlsx"]),
        ("xlsx_as_txt.txt", make_xlsx(), &["xlsx"]),
        // --- Binaries ---
        ("prog_elf_noext", make_elf(), &["elf"]),
        ("elf_as_txt.txt", make_elf(), &["elf"]),
        ("prog_macho_noext", make_macho(), &["macho"]),
        ("mod.wasm", make_wasm(), &["wasm"]),
    ];

    assert!(
        fixtures.len() >= 20,
        "fixture set must have at least 20 files, got {}",
        fixtures.len()
    );

    let cold_start = Instant::now();
    let first_path = dir.path().join(fixtures[0].0);
    std::fs::write(&first_path, &fixtures[0].1).unwrap();
    let first_id = identify_path(&first_path).unwrap();
    let cold_elapsed = cold_start.elapsed();
    assert!(
        fixtures[0].2.contains(&first_id.label.as_str()),
        "{}: got {:?}, expected one of {:?}",
        fixtures[0].0,
        first_id,
        fixtures[0].2
    );

    let warm_start = Instant::now();
    let mut passed = 1usize;
    for (name, bytes, expected) in &fixtures[1..] {
        let p = dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        let id = identify_path(&p).unwrap();
        assert!(
            expected.contains(&id.label.as_str()),
            "fixture {name}: got label={:?} mime={:?} method={:?} score={:.3}, expected one of {expected:?}",
            id.label,
            id.mime,
            id.method,
            id.score
        );
        assert_eq!(
            id.method,
            Method::Magika,
            "fixture {name} should be identified by magika, got {:?}",
            id.method
        );
        passed += 1;
    }
    let warm_elapsed = warm_start.elapsed();
    let per_file_us = warm_elapsed.as_micros() / (fixtures.len() - 1) as u128;
    eprintln!(
        "filetype fixture suite: {passed}/{} passed | cold_first_call={:.2}ms | warm_avg={:.2}ms ({} files)",
        fixtures.len(),
        cold_elapsed.as_secs_f64() * 1000.0,
        per_file_us as f64 / 1000.0,
        fixtures.len() - 1,
    );
}

#[cfg(feature = "magika")]
#[test]
fn magika_beats_extension_and_magic_fallback_on_wrong_extension_and_extensionless_cases() {
    // Cases where `infer` (magic bytes) has NO signature and `mime_guess` (extension)
    // either lies (wrong extension) or has no clue (extensionless / .dat).
    let wrong_ext_cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("rust_noext", RUST_SAMPLE.to_vec(), "rust"),
        ("rust_as_txt.txt", RUST_SAMPLE.to_vec(), "rust"),
        ("python_noext", PYTHON_SAMPLE.to_vec(), "python"),
        ("deploy_noext", SHELL_SAMPLE.to_vec(), "shell"),
        ("json_as_dat.dat", JSON_SAMPLE.to_vec(), "json"),
        ("config_toml.dat", TOML_SAMPLE.to_vec(), "toml"),
        ("yaml_as_txt.txt", YAML_SAMPLE.to_vec(), "yaml"),
        ("sql_as_dat.dat", SQL_SAMPLE.to_vec(), "sql"),
        ("csv_as_dat.dat", CSV_SAMPLE.to_vec(), "csv"),
        ("svg_as_txt.txt", SVG_SAMPLE.to_vec(), "svg"),
    ];

    for (name, bytes, expected_label) in &wrong_ext_cases {
        let magika_id = identify_bytes(bytes, Some(Path::new(name)));
        let baseline_id = fallback_only(bytes, Some(Path::new(name)));

        assert_eq!(
            magika_id.label, *expected_label,
            "magika should identify {name} as {expected_label}, got {:?}",
            magika_id
        );
        assert_eq!(magika_id.method, Method::Magika);
        assert_ne!(
            baseline_id.label, *expected_label,
            "baseline infer/mime_guess should NOT identify {name} as {expected_label} (got {:?})",
            baseline_id
        );
    }
}

#[test]
fn fallback_only_handles_magic_bytes_and_guards_binary_with_txt_extension() {
    let pdf = make_pdf();
    let id = fallback_only(&pdf, Some(Path::new("fake.txt")));
    assert_eq!(id.label, "pdf");
    assert_eq!(id.mime, "application/pdf");
    assert_eq!(id.method, Method::Magic);

    // Random binary with NULs named .txt must never be called text/plain.
    let junk = vec![0x00, 0xff, 0xde, 0xad, 0xbe, 0xef, 0x00, 0x13];
    let id = fallback_only(&junk, Some(Path::new("junk.txt")));
    assert!(!id.is_text, "binary with NULs must not be marked is_text");
    assert_eq!(id.label, "unknown");

    // Short (< 16 byte) PNG magic stub named .jpg must still resolve to image/png via magic bytes.
    assert_eq!(
        filetype::effective_mime("", b"\x89PNG\r\n\x1a\nxx", Some("photos/file_1.jpg")),
        "image/png"
    );
}
