use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, FmtError, Format, Registry};
use serde_json::{Value, json};

use crate::Archive;

const MANIFEST: &str = "Manifest-Version: 1.0\nMain-Class: com.example.Main\n";

fn zip_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, body) in files {
        if name.ends_with('/') {
            w.add_directory(*name, opts).unwrap();
        } else {
            w.start_file(*name, opts).unwrap();
            w.write_all(body).unwrap();
        }
    }
    w.finish().unwrap().into_inner()
}

fn jar() -> Vec<u8> {
    zip_bytes(&[
        ("META-INF/", b""),
        ("META-INF/MANIFEST.MF", MANIFEST.as_bytes()),
        (
            "com/example/Main.class",
            &[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 52],
        ),
        (
            "com/example/util/Helper.class",
            &[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 52],
        ),
        (
            "lib/inner.zip",
            b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
        ),
        ("README.txt", b"hello archive\n"),
    ])
}

fn gz(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut b = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (name, body) in files {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, name, *body).unwrap();
    }
    b.into_inner().unwrap().finish().unwrap()
}

/// Mark every zip member encrypted (general-purpose flag bit 0 in local and central headers).
fn encrypt_flags(mut z: Vec<u8>) -> Vec<u8> {
    for i in 0..z.len().saturating_sub(10) {
        if &z[i..i + 4] == b"PK\x03\x04" {
            z[i + 6] |= 1;
        } else if &z[i..i + 4] == b"PK\x01\x02" {
            z[i + 8] |= 1;
        }
    }
    z
}

struct Fx {
    dir: tempfile::TempDir,
    ctx: Ctx,
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::new(dir.path().join("out"), Duration::from_secs(30)).unwrap();
    Fx { dir, ctx }
}

impl Fx {
    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }
    fn query(&self, p: &Path, args: Value) -> Result<formats::OpResult, FmtError> {
        Archive.query(&self.ctx, p, &args)
    }
}

fn paths(summary: &Value) -> Vec<String> {
    summary["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn registry_detects_archives_not_text() {
    let f = fx();
    let mut reg = Registry::new();
    crate::register(&mut reg);
    for p in [
        f.file("app.jar", &jar()),
        f.file("noext", &jar()),
        f.file("src.tar.gz", &tar_gz(&[("a.txt", b"a")])),
        f.file("log.txt.gz", &gz(b"line\n")),
    ] {
        assert_eq!(
            reg.detect(&p).unwrap().info().id,
            "archive",
            "{}",
            p.display()
        );
    }
    assert!(
        reg.detect(&f.file("notes.txt", b"just some text\n"))
            .is_err()
    );
    assert_eq!(Archive.sniff(Path::new("x.zip"), &jar()), 90);
    // A zip named for another format (an office document, a 3MF part) leaves it to that format.
    assert_eq!(Archive.sniff(Path::new("book.xlsx"), &jar()), 45);
    assert_eq!(Archive.sniff(Path::new("x.gz"), &gz(b"x")), 70);
    assert_eq!(Archive.sniff(Path::new("x.step.gz"), &gz(b"x")), 55);
    assert_eq!(Archive.sniff(Path::new("x.zip"), b"PKnot really"), 0);
}

#[test]
fn inspect_zip_reports_manifest_and_layout() {
    let f = fx();
    let p = f.file("app.jar", &jar());
    let r = Archive.inspect(&f.ctx, &p, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["format"], "zip");
    assert_eq!(s["total_entries"], 6);
    assert_eq!(s["files"], 5);
    assert_eq!(s["dirs"], 1);
    assert_eq!(s["manifest"]["path"], "META-INF/MANIFEST.MF");
    assert_eq!(s["manifest"]["kind"], "jar manifest");
    assert!(
        s["manifest"]["text"]
            .as_str()
            .unwrap()
            .contains("Main-Class: com.example.Main")
    );
    assert_eq!(s["nested_archives"], 1);
    assert_eq!(s["nested_archive_members"], json!(["lib/inner.zip"]));
    let top: Vec<&str> = s["top_level"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(top.len(), 4);
    for want in ["META-INF/", "com/", "lib/", "README.txt"] {
        assert!(top.contains(&want), "{top:?}");
    }
    let com = s["top_level"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "com/")
        .unwrap();
    assert_eq!(com["entries"], 2);
    assert_eq!(com["size"], 16);
    assert!(!r.truncated);
}

#[test]
fn inspect_caps_entries_at_max_rows() {
    let mut f = fx();
    f.ctx.max_rows = 2;
    let p = f.file("app.jar", &jar());
    let r = Archive.inspect(&f.ctx, &p, &json!({})).unwrap();
    assert!(r.truncated);
    assert_eq!(paths(&r.summary).len(), 2);
    assert_eq!(r.summary["total_entries"], 6);
    assert_eq!(r.summary["top_level"].as_array().unwrap().len(), 4);
}

#[test]
fn query_list_filters_and_pages() {
    let f = fx();
    let p = f.file("app.jar", &jar());
    let r = f.query(&p, json!({"prefix": "META-INF/"})).unwrap();
    assert_eq!(paths(&r.summary), ["META-INF/", "META-INF/MANIFEST.MF"]);
    assert_eq!(r.summary["total_entries"], 6);

    let r = f
        .query(&p, json!({"op": "list", "pattern": "*.class"}))
        .unwrap();
    assert_eq!(
        paths(&r.summary),
        ["com/example/Main.class", "com/example/util/Helper.class"]
    );

    let r = f.query(&p, json!({"pattern": "com/*/M?in.class"})).unwrap();
    assert_eq!(paths(&r.summary), ["com/example/Main.class"]);

    let r = f.query(&p, json!({"offset": 1, "limit": 2})).unwrap();
    assert_eq!(
        paths(&r.summary),
        ["META-INF/MANIFEST.MF", "com/example/Main.class"]
    );
    assert_eq!(r.summary["next_offset"], 3);
    assert!(r.truncated);
}

#[test]
fn query_member_returns_text_and_saves_it() {
    let f = fx();
    let p = f.file("app.jar", &jar());
    let r = f
        .query(
            &p,
            json!({"op": "member", "member": "./META-INF/MANIFEST.MF"}),
        )
        .unwrap();
    assert_eq!(r.summary["text"], MANIFEST);
    assert_eq!(r.summary["size"], MANIFEST.len());
    assert_eq!(r.summary["truncated"], false);
    assert_eq!(r.outputs.len(), 1);
    assert_eq!(
        std::fs::read(&r.outputs[0].path).unwrap(),
        MANIFEST.as_bytes()
    );
    assert!(r.outputs[0].path.starts_with(&f.ctx.out_dir));

    let r = f
        .query(
            &p,
            json!({"op": "member", "member": "com/example/Main.class", "max_bytes": 4}),
        )
        .unwrap();
    assert_eq!(r.summary["binary"], true);
    assert_eq!(r.summary["hex"], "cafebabe");
    assert_eq!(r.summary["truncated"], true);
    assert!(r.truncated);
}

#[test]
fn encrypted_and_missing_members_error() {
    let f = fx();
    let p = f.file(
        "secret.zip",
        &encrypt_flags(zip_bytes(&[("a.txt", b"top secret")])),
    );
    let r = Archive.inspect(&f.ctx, &p, &json!({})).unwrap();
    assert_eq!(r.summary["encrypted"], 1);
    match f.query(&p, json!({"op": "member", "member": "a.txt"})) {
        Err(FmtError::Unsupported(m)) => assert!(
            m.contains("encrypted") && m.contains("secret_request"),
            "{m}"
        ),
        other => panic!("{other:?}"),
    }
    let p = f.file("app.jar", &jar());
    assert!(matches!(
        f.query(&p, json!({"op": "member", "member": "nope.txt"})),
        Err(FmtError::Args(_))
    ));
    assert!(matches!(
        f.query(&p, json!({"op": "member", "member": "META-INF/"})),
        Err(FmtError::Args(_))
    ));
    assert!(matches!(
        f.query(&p, json!({"op": "member"})),
        Err(FmtError::Args(_))
    ));
    assert!(matches!(
        f.query(&p, json!({"op": "stream"})),
        Err(FmtError::Args(_))
    ));
}

#[test]
fn gz_of_text_is_a_stream() {
    let f = fx();
    let text = "2026-12-17 started\n".repeat(200);
    let p = f.file("app.log.gz", &gz(text.as_bytes()));
    let r = Archive.inspect(&f.ctx, &p, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["codec"], "gzip");
    assert_eq!(s["inner"], "text");
    assert_eq!(s["inner_name"], "app.log");
    assert_eq!(s["unpacked_size"], text.len());
    assert_eq!(s["preview"].as_str().unwrap(), &text[..2048]);

    let r = f
        .query(&p, json!({"op": "stream", "max_bytes": 19}))
        .unwrap();
    assert_eq!(r.summary["text"], "2026-12-17 started\n");
    assert_eq!(r.summary["truncated"], true);
    assert!(r.outputs[0].path.extension().is_some_and(|e| e == "log"));
    assert!(matches!(f.query(&p, json!({})), Err(FmtError::Args(_))));
}

#[test]
fn tar_gz_lists_members() {
    let f = fx();
    let p = f.file(
        "src.tgz",
        &tar_gz(&[
            ("pkg/Cargo.toml", b"[package]\n"),
            ("pkg/src/lib.rs", b"fn x() {}\n"),
        ]),
    );
    let r = Archive.inspect(&f.ctx, &p, &json!({})).unwrap();
    assert_eq!(r.summary["format"], "tar.gz");
    assert_eq!(r.summary["manifest"]["path"], "pkg/Cargo.toml");
    let r = f
        .query(&p, json!({"op": "member", "member": "pkg/src/lib.rs"}))
        .unwrap();
    assert_eq!(r.summary["text"], "fn x() {}\n");
}

#[test]
fn glob_matches() {
    let g = |p: &str, s: &str| {
        crate::ops::glob(
            &p.chars().collect::<Vec<_>>(),
            &s.chars().collect::<Vec<_>>(),
        )
    };
    assert!(g("*.class", "A.class"));
    assert!(g("a*b*c", "aXbYc"));
    assert!(g("?", "x"));
    assert!(g("*", ""));
    assert!(!g("*.class", "A.java"));
    assert!(!g("a?", "a"));
}
