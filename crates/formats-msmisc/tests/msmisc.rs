//! formats-msmisc against real .msg/.pst/.mdb/.accdb/.emf/.wmf fixtures (tests/fixtures/SOURCES.md).

use formats::{Ctx, FmtError, OpResult, Registry};
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// A gzipped fixture unpacked into `dir` under `name`.
fn gunzip(gz: &str, name: &str, dir: &tempfile::TempDir) -> PathBuf {
    let mut d = flate2::read::GzDecoder::new(std::fs::File::open(fixture(gz)).unwrap());
    let mut bytes = Vec::new();
    d.read_to_end(&mut bytes).unwrap();
    let p = dir.path().join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_msmisc::register(&mut r);
    r
}

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::new(dir.path().join("out"), Duration::from_secs(120)).unwrap()
}

/// Copy an output to /tmp/office-evidence/msmisc/ (best effort; evidence for the lane report).
fn evidence(p: &Path, name: &str) {
    let dir = Path::new("/tmp/office-evidence/msmisc");
    if std::fs::create_dir_all(dir).is_ok() {
        let _ = std::fs::copy(p, dir.join(name));
    }
}

fn write(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.path().join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn is_png(p: &Path) -> bool {
    std::fs::read(p).unwrap().starts_with(b"\x89PNG\r\n\x1a\n")
}

fn out_path(r: &OpResult, role: Option<&str>) -> PathBuf {
    r.outputs
        .iter()
        .find(|o| o.role.as_deref() == role)
        .unwrap()
        .path
        .clone()
}

// ---------------------------------------------------------------- detection

#[test]
fn detects_each_format() {
    let dir = tempfile::tempdir().unwrap();
    let r = reg();
    let pst = gunzip("Empty.pst.gz", "Empty.pst", &dir);
    let accdb = gunzip("jetdb-sample.accdb.gz", "jetdb-sample.accdb", &dir);
    for (p, id) in [
        (fixture("ascii.msg"), "msg"),
        (fixture("attachment.msg"), "msg"),
        (pst, "pst"),
        (fixture("testV1997.mdb"), "access"),
        (accdb, "access"),
        (fixture("drawing.emf"), "emf"),
        (fixture("drawing.wmf"), "wmf"),
    ] {
        assert_eq!(r.detect(&p).unwrap().info().id, id, "{}", p.display());
    }
    // Contents win over a wrong extension for the signature-bearing formats.
    let renamed = dir.path().join("picture.bin");
    std::fs::copy(fixture("drawing.emf"), &renamed).unwrap();
    assert_eq!(r.detect(&renamed).unwrap().info().id, "emf");
    let renamed = dir.path().join("db.dat");
    std::fs::copy(fixture("testV1997.mdb"), &renamed).unwrap();
    assert_eq!(r.detect(&renamed).unwrap().info().id, "access");
}

// ---------------------------------------------------------------- msg

#[test]
fn msg_inspect_and_query() {
    let dir = tempfile::tempdir().unwrap();
    let f = formats_msmisc::msg::Msg;
    let c = ctx(&dir);
    let r = formats::Format::inspect(&f, &c, &fixture("attachment.msg"), &json!({})).unwrap();
    let s = &r.summary;
    assert!(!s["subject"].as_str().unwrap().is_empty(), "{s}");
    let atts = s["attachments"].as_array().unwrap();
    assert!(!atts.is_empty(), "{s}");
    assert!(atts.iter().all(|a| a["size"].as_u64().unwrap() > 0), "{s}");
    assert!(s["body_kinds"].as_array().is_some());

    let q = formats::Format::query(
        &f,
        &c,
        &fixture("attachment.msg"),
        &json!({"field": "subject"}),
    )
    .unwrap();
    assert_eq!(q.summary["value"], s["subject"]);
    let all = formats::Format::query(&f, &c, &fixture("ascii.msg"), &json!({})).unwrap();
    assert!(all.summary.get("body").is_some() && all.summary.get("to").is_some());
    let bad = formats::Format::query(&f, &c, &fixture("ascii.msg"), &json!({"field": "nope"}));
    assert!(matches!(bad, Err(FmtError::Args(_))));
}

#[test]
fn msg_convert_eml_writes_mime_with_attachments() {
    let dir = tempfile::tempdir().unwrap();
    let f = formats_msmisc::msg::Msg;
    let c = ctx(&dir);
    let r =
        formats::Format::convert(&f, &c, &fixture("attachment.msg"), "eml", &json!({})).unwrap();
    let eml_path = out_path(&r, None);
    let eml = std::fs::read_to_string(&eml_path).unwrap();
    assert!(
        eml.contains("\r\nSubject: ") || eml.starts_with("Subject: "),
        "{}",
        &eml[..eml.len().min(400)]
    );
    assert!(eml.contains("MIME-Version: 1.0\r\n"));
    assert!(eml.contains("multipart/mixed"));
    assert!(eml.contains("Content-Disposition: "));
    assert!(eml.trim_end().ends_with("--=_theuth_mixed--"));
    let atts: Vec<_> = r
        .outputs
        .iter()
        .filter(|o| o.role.as_deref() == Some("attachment"))
        .collect();
    assert!(!atts.is_empty());
    for a in &atts {
        assert!(std::fs::metadata(&a.path).unwrap().len() > 0);
    }
    evidence(&eml_path, "attachment.eml");
    // The header block is plain ASCII (RFC 5322) and ends at the first blank line.
    let head = eml.split("\r\n\r\n").next().unwrap();
    assert!(head.is_ascii());
    // The sender is an Exchange X.500 DN in this message: not an RFC 5322 address, so only the name is kept.
    assert!(head.contains("From: \"Nagisetti, Satya\"\r\n"), "{head}");
}

#[test]
fn msg_convert_md_txt_json() {
    let dir = tempfile::tempdir().unwrap();
    let f = formats_msmisc::msg::Msg;
    let c = ctx(&dir);
    let src = fixture("test_email_4.msg");
    let insp = formats::Format::inspect(&f, &c, &src, &json!({})).unwrap();
    let subject = insp.summary["subject"].as_str().unwrap().to_string();
    for to in ["md", "txt", "json", "eml"] {
        let r = formats::Format::convert(&f, &c, &src, to, &json!({"attachments": false})).unwrap();
        assert_eq!(r.outputs.len(), 1, "{to}");
        let p = out_path(&r, None);
        assert_eq!(p.extension().unwrap(), to);
        let text = std::fs::read_to_string(&p).unwrap();
        if to == "json" {
            let v: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["subject"], json!(subject));
        } else if to != "eml" {
            assert!(
                text.contains(subject.trim()),
                "{to}: {}",
                &text[..text.len().min(300)]
            );
        }
        if to == "md" {
            evidence(&p, "test_email_4.md");
        }
    }
    let r = formats::Format::convert(&f, &c, &src, "pdf", &json!({}));
    assert!(matches!(r, Err(FmtError::Unsupported(_))));
}

#[test]
fn msg_malformed_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let f = formats_msmisc::msg::Msg;
    let c = ctx(&dir);
    let junk = write(&dir, "junk.msg", b"not a message at all");
    assert!(formats::Format::inspect(&f, &c, &junk, &json!({})).is_err());
    let full = std::fs::read(fixture("attachment.msg")).unwrap();
    for n in [8usize, 512, 4096, 20_000] {
        let cut = write(&dir, &format!("cut{n}.msg"), &full[..n]);
        assert!(
            formats::Format::inspect(&f, &c, &cut, &json!({})).is_err(),
            "cut at {n}"
        );
    }
}

// ---------------------------------------------------------------- pst

#[test]
fn pst_inspect_query_convert() {
    let dir = tempfile::tempdir().unwrap();
    let f = formats_msmisc::pst::Pst;
    let c = ctx(&dir);
    let p = gunzip("Empty.pst.gz", "Empty.pst", &dir);
    let r = formats::Format::inspect(&f, &c, &p, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["encoding"], "unicode", "{s}");
    let folders = s["folders"].as_array().unwrap();
    assert!(!folders.is_empty(), "{s}");
    assert_eq!(s["message_count"], 0, "{s}");
    let first = folders[0]["path"].as_str().unwrap().to_string();

    let q = formats::Format::query(&f, &c, &p, &json!({"folder": first, "limit": 10})).unwrap();
    assert_eq!(q.summary["count"], 0);
    let bad = formats::Format::query(&f, &c, &p, &json!({"folder": "No Such Folder"}));
    assert!(matches!(bad, Err(FmtError::Args(_))));

    let csv = formats::Format::convert(&f, &c, &p, "csv", &json!({})).unwrap();
    let text = std::fs::read_to_string(out_path(&csv, None)).unwrap();
    assert!(
        text.starts_with("folder,subject,from,to,date,size,has_attachments"),
        "{text}"
    );
    let js = formats::Format::convert(&f, &c, &p, "json", &json!({})).unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(out_path(&js, None)).unwrap()).unwrap();
    assert_eq!(v["folders"].as_array().unwrap().len(), folders.len());
}

#[test]
fn pst_with_items_lists_them() {
    let dir = tempfile::tempdir().unwrap();
    let f = formats_msmisc::pst::Pst;
    let c = ctx(&dir);
    let p = gunzip("dist-list.pst.gz", "dist-list.pst", &dir);
    let r = formats::Format::inspect(&f, &c, &p, &json!({})).unwrap();
    assert_eq!(r.summary["message_count"], 3, "{}", r.summary);
    let contacts = r.summary["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "Contacts")
        .unwrap()
        .clone();
    assert_eq!(contacts["messages"], 2);

    let q = formats::Format::query(&f, &c, &p, &json!({})).unwrap();
    assert_eq!(q.summary["count"], 3, "{}", q.summary);
    let appt = &q.summary["messages"][0];
    assert_eq!(appt["subject"], "Test appointment");
    assert_eq!(appt["folder"], "Calendar");
    assert_eq!(appt["date"], "2016-08-02T00:27:12Z");
    assert_eq!(appt["has_attachments"], true);
    assert!(appt["size"].as_i64().unwrap() > 0);

    let q = formats::Format::query(
        &f,
        &c,
        &p,
        &json!({"folder": "contacts", "contains": "DIST", "limit": 5}),
    )
    .unwrap();
    assert_eq!(q.summary["count"], 1, "{}", q.summary);
    assert_eq!(q.summary["messages"][0]["subject"], "test dist list");
    let q = formats::Format::query(&f, &c, &p, &json!({"limit": 1})).unwrap();
    assert_eq!(
        (q.summary["count"].as_u64(), q.summary["more"].as_bool()),
        (Some(1), Some(true))
    );

    let csv = formats::Format::convert(&f, &c, &p, "csv", &json!({})).unwrap();
    let text = std::fs::read_to_string(out_path(&csv, None)).unwrap();
    assert_eq!(text.lines().count(), 4, "{text}");
    assert!(text.contains("Contacts,contact name 1,"), "{text}");
    evidence(&out_path(&csv, None), "dist-list.pst.csv");
}

#[test]
fn pst_malformed_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let f = formats_msmisc::pst::Pst;
    let c = ctx(&dir);
    let mut junk = b"!BDN".to_vec();
    junk.extend(std::iter::repeat_n(0xA5u8, 4096));
    let p = write(&dir, "junk.pst", &junk);
    assert!(formats::Format::inspect(&f, &c, &p, &json!({})).is_err());
    let full = std::fs::read(gunzip("Empty.pst.gz", "Empty.pst", &dir)).unwrap();
    let cut = write(&dir, "cut.pst", &full[..2048]);
    assert!(formats::Format::inspect(&f, &c, &cut, &json!({})).is_err());
    let p = write(&dir, "plain.pst", b"hello");
    assert!(formats::Format::inspect(&f, &c, &p, &json!({})).is_err());
    let mut ost2013 = full;
    ost2013[10..12].copy_from_slice(&36u16.to_le_bytes());
    let p = write(&dir, "new.ost", &ost2013);
    assert!(matches!(
        formats::Format::inspect(&f, &c, &p, &json!({})),
        Err(FmtError::Unsupported(_))
    ));
}

// ---------------------------------------------------------------- access

#[test]
fn access_jet3_inspect_query_convert() {
    let dir = tempfile::tempdir().unwrap();
    let f = formats_msmisc::access::Access;
    let c = ctx(&dir);
    let p = fixture("testV1997.mdb");
    let r = formats::Format::inspect(&f, &c, &p, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["version"], "Jet3", "{s}");
    let tables = s["tables"].as_array().unwrap();
    assert!(!tables.is_empty());
    let t = tables
        .iter()
        .find(|t| t["rows"].as_u64().unwrap_or(0) > 0)
        .expect("a table with rows");
    let name = t["name"].as_str().unwrap();
    let col = t["columns"][0]["name"].as_str().unwrap();

    let q = formats::Format::query(&f, &c, &p, &json!({"table": name, "limit": 1})).unwrap();
    assert_eq!(q.summary["count"], 1);
    let row = &q.summary["rows"][0];
    let first_val = row[col].clone();
    let q2 = formats::Format::query(
        &f,
        &c,
        &p,
        &json!({"table": name, "columns": [col], "where": {col: first_val}}),
    )
    .unwrap();
    assert!(q2.summary["count"].as_u64().unwrap() >= 1);
    assert_eq!(q2.summary["rows"][0].as_object().unwrap().len(), 1);
    assert!(matches!(
        formats::Format::query(&f, &c, &p, &json!({})),
        Err(FmtError::Args(_))
    ));
    assert!(formats::Format::query(&f, &c, &p, &json!({"table": "NoSuchTable"})).is_err());

    let csv = formats::Format::convert(&f, &c, &p, "csv", &json!({"table": name})).unwrap();
    let path = &csv.outputs[0].path;
    let text = std::fs::read_to_string(path).unwrap();
    assert!(text.lines().next().unwrap().contains(col), "{text}");
    assert_eq!(text.lines().count() as u64, 1 + t["rows"].as_u64().unwrap());
    evidence(path, "testV1997-table.csv");
}

#[test]
fn access_accdb_schema_relationships_queries() {
    let dir = tempfile::tempdir().unwrap();
    let f = formats_msmisc::access::Access;
    let c = ctx(&dir);
    let p = gunzip("jetdb-sample.accdb.gz", "jetdb-sample.accdb", &dir);
    let r = formats::Format::inspect(&f, &c, &p, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["container"], "accdb", "{s}");
    let names: Vec<&str> = s["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for want in ["tblCustomers", "tblProducts", "tblOrders"] {
        assert!(names.contains(&want), "{names:?}");
    }
    assert_eq!(
        s["relationships"].as_array().unwrap().len(),
        2,
        "{}",
        s["relationships"]
    );
    let queries: Vec<&str> = s["queries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["name"].as_str().unwrap())
        .collect();
    assert!(queries.contains(&"qryMonthlySales"), "{queries:?}");

    let all = formats::Format::convert(&f, &c, &p, "csv", &json!({})).unwrap();
    assert_eq!(all.outputs.len(), names.len());
    for o in &all.outputs {
        if o.role.as_deref() == Some("tblOrders") {
            evidence(&o.path, "jetdb-sample-tblOrders.csv");
        }
    }
    let js = formats::Format::convert(&f, &c, &p, "json", &json!({})).unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(&js.outputs[0].path).unwrap()).unwrap();
    assert!(
        v["tables"]["tblCustomers"]["rows"]
            .as_array()
            .is_some_and(|r| !r.is_empty())
    );
}

#[test]
fn access_password_protected() {
    let dir = tempfile::tempdir().unwrap();
    let f = formats_msmisc::access::Access;
    let c = ctx(&dir);
    let p = gunzip("enc_vbaV2003.mdb.gz", "enc_vbaV2003.mdb", &dir);
    // Jet4 database passwords guard Access's UI only; the pages are readable, so jetdb opens the file without one.
    let r = formats::Format::inspect(&f, &c, &p, &json!({})).unwrap();
    assert_eq!(r.summary["version"], "Jet4");
    assert_eq!(r.summary["tables"][0]["name"], "Table1", "{}", r.summary);
    let q = formats::Format::query(&f, &c, &p, &json!({"table": "Table1"})).unwrap();
    assert_eq!(q.summary["count"], 1);
}

#[test]
fn access_malformed_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let f = formats_msmisc::access::Access;
    let c = ctx(&dir);
    let mut junk = vec![0, 1, 0, 0];
    junk.extend_from_slice(b"Standard Jet DB\0");
    junk.extend(std::iter::repeat_n(0x5Au8, 8192));
    let p = write(&dir, "junk.mdb", &junk);
    assert!(formats::Format::inspect(&f, &c, &p, &json!({})).is_err());
    let full = std::fs::read(fixture("testV1997.mdb")).unwrap();
    let cut = write(&dir, "cut.mdb", &full[..6000]);
    assert!(formats::Format::inspect(&f, &c, &cut, &json!({})).is_err());
    let p = write(&dir, "x.mdb", b"short");
    assert!(formats::Format::inspect(&f, &c, &p, &json!({})).is_err());
}

// ---------------------------------------------------------------- emf / wmf

#[test]
fn emf_inspect_render_convert() {
    let dir = tempfile::tempdir().unwrap();
    let f = formats_msmisc::meta::Emf;
    let c = ctx(&dir);
    let p = fixture("drawing.emf");
    let r = formats::Format::inspect(&f, &c, &p, &json!({})).unwrap();
    let s = &r.summary;
    assert!(s["records"].as_u64().unwrap() > 2, "{s}");
    assert_eq!(s["eof_seen"], true);
    assert_eq!(s["records"], s["records_declared"], "{s}");
    assert!(s["bounds_px"]["right"].is_i64());

    let r = formats::Format::render(&f, &c, &p, &json!({"width": 400})).unwrap();
    let svg = r
        .outputs
        .iter()
        .find(|o| o.mime == "image/svg+xml")
        .unwrap();
    let png = r.outputs.iter().find(|o| o.mime == "image/png").unwrap();
    assert!(std::fs::read_to_string(&svg.path).unwrap().contains("<svg"));
    assert!(is_png(&png.path));
    evidence(&svg.path, "drawing.emf.svg");
    evidence(&png.path, "drawing.emf.png");
    for to in ["svg", "png"] {
        let r = formats::Format::convert(&f, &c, &p, to, &json!({})).unwrap();
        assert_eq!(r.outputs.len(), 1);
        assert_eq!(r.outputs[0].path.extension().unwrap(), to);
    }
}

#[test]
fn wmf_inspect_render_convert() {
    let dir = tempfile::tempdir().unwrap();
    let f = formats_msmisc::meta::Wmf;
    let c = ctx(&dir);
    let p = fixture("drawing.wmf");
    let r = formats::Format::inspect(&f, &c, &p, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["placeable"], true, "{s}");
    assert!(s["records"].as_u64().unwrap() > 2, "{s}");
    assert_eq!(s["eof_seen"], true);
    let r = formats::Format::render(&f, &c, &p, &json!({})).unwrap();
    let svg = r
        .outputs
        .iter()
        .find(|o| o.mime == "image/svg+xml")
        .unwrap();
    let png = r.outputs.iter().find(|o| o.mime == "image/png").unwrap();
    assert!(std::fs::read_to_string(&svg.path).unwrap().contains("<svg"));
    assert!(is_png(&png.path));
    evidence(&svg.path, "drawing.wmf.svg");
    evidence(&png.path, "drawing.wmf.png");
    let r = formats::Format::convert(&f, &c, &p, "png", &json!({"width": 64})).unwrap();
    assert!(is_png(&r.outputs[0].path));
    assert!(matches!(
        formats::Format::convert(&f, &c, &p, "pdf", &json!({})),
        Err(FmtError::Unsupported(_))
    ));
}

#[test]
fn metafile_malformed_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let emf = formats_msmisc::meta::Emf;
    let wmf = formats_msmisc::meta::Wmf;
    let full = std::fs::read(fixture("drawing.emf")).unwrap();
    let cut = write(&dir, "cut.emf", &full[..120]);
    assert!(formats::Format::inspect(&emf, &c, &cut, &json!({})).is_err());
    let _ = formats::Format::render(&emf, &c, &cut, &json!({})); // must not panic
    let junk = write(&dir, "junk.emf", b"\x01\0\0\0garbage");
    assert!(formats::Format::render(&emf, &c, &junk, &json!({})).is_err());
    let full = std::fs::read(fixture("drawing.wmf")).unwrap();
    let cut = write(&dir, "cut.wmf", &full[..60]);
    assert!(formats::Format::inspect(&wmf, &c, &cut, &json!({})).is_err());
    let _ = formats::Format::render(&wmf, &c, &cut, &json!({})); // must not panic
    let mut bad = full.clone();
    bad[22 + 18..22 + 22].copy_from_slice(&u32::MAX.to_le_bytes());
    let bad = write(&dir, "bad.wmf", &bad);
    assert!(formats::Format::inspect(&wmf, &c, &bad, &json!({})).is_err());
    let _ = formats::Format::render(&wmf, &c, &bad, &json!({}));
}
