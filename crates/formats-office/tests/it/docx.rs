//! Word lane (T-464): create, read back (docx-rs, theuth reader), convert, query, diff, edit ops.
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use formats::{Ctx, Format, Registry};
use formats_office::OfficeKind;
use serde_json::{Value, json};

/// 1×1 red PNG.
const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";

fn png(dir: &Path) -> PathBuf {
    let p = dir.join("dot.png");
    std::fs::write(
        &p,
        base64::engine::general_purpose::STANDARD
            .decode(PNG_B64)
            .unwrap(),
    )
    .unwrap();
    p
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_office::docx::register(&mut r);
    r
}

fn fmt() -> formats_office::docx::Docx {
    formats_office::docx::Docx
}

fn ctx(dir: &Path) -> Ctx {
    Ctx::new(dir.join("out"), Duration::from_secs(60)).unwrap()
}

fn acceptance_spec(img: &Path) -> Value {
    json!({
        "properties": {"title": "Acceptance", "author": "theuth"},
        "page": {"size": "a4", "orientation": "portrait", "margins_mm": 20},
        "default_font": {"name": "Calibri", "size": 11},
        "header": "Acme — confidential",
        "footer": "Page {page} of {pages}",
        "blocks": [
            {"toc": true},
            {"heading": "Overview", "level": 1},
            {"paragraph": [{"text": "Bold ", "bold": true}, {"text": "link", "link": "https://example.com"}, {"text": " code", "code": true},
                {"text": " red", "color": "#C00000", "italic": true, "underline": true, "strike": true, "highlight": "yellow", "size": 14}],
             "align": "justify"},
            {"paragraph": "A quote.", "style": "Quote"},
            {"list": ["one", {"text": "two", "children": ["two.a"]}], "ordered": true},
            {"list": ["apple", "pear"]},
            {"heading": "Data", "level": 2},
            {"table": {"rows": [["Name", "Qty"], ["Apples", "3"], ["Pears", 5]], "header": true, "widths_pct": [70, 30], "style": "grid"}},
            {"image": {"path": img.to_str().unwrap(), "width_px": 120, "caption": "Figure 1"}},
            {"page_break": true},
            {"heading": "Appendix", "level": 1},
            {"paragraph": "Customer: {{customer}}"}
        ]
    })
}

fn create(dir: &Path, name: &str, spec: &Value) -> PathBuf {
    let out = dir.join(name);
    formats_office::create(OfficeKind::Docx, spec, &out).unwrap();
    out
}

fn parts(path: &Path) -> Vec<(String, Vec<u8>)> {
    let mut z = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    (0..z.len())
        .map(|i| {
            let mut f = z.by_index(i).unwrap();
            let name = f.name().unwrap().to_string();
            let mut b = Vec::new();
            f.read_to_end(&mut b).unwrap();
            (name, b)
        })
        .collect()
}

fn part(path: &Path, name: &str) -> String {
    parts(path)
        .into_iter()
        .find(|(n, _)| n == name)
        .map(|(_, b)| String::from_utf8(b).unwrap())
        .unwrap_or_default()
}

fn attrs(xml: &str, tag: &str, key: &str) -> Vec<(String, Option<String>)> {
    // (value of `key`, TargetMode) for every <tag .../>.
    let mut out = Vec::new();
    for chunk in xml.split(&format!("<{tag} ")).skip(1) {
        let el = &chunk[..chunk.find('>').unwrap_or(chunk.len())];
        let get = |k: &str| {
            el.split(&format!("{k}=\""))
                .nth(1)
                .and_then(|r| r.split('"').next())
                .map(str::to_string)
        };
        if let Some(v) = get(key) {
            out.push((v, get("TargetMode")));
        }
    }
    out
}

/// §9c: every content-type override exists, every internal relationship target exists, every XML part parses.
fn structure_check(path: &Path) {
    let ps = parts(path);
    let names: Vec<&str> = ps.iter().map(|(n, _)| n.as_str()).collect();
    let ct = part(path, "[Content_Types].xml");
    for (p, _) in attrs(&ct, "Override", "PartName") {
        assert!(
            names.contains(&p.trim_start_matches('/')),
            "override {p} missing in {}",
            path.display()
        );
    }
    for (n, data) in &ps {
        if n.ends_with(".xml") || n.ends_with(".rels") {
            let s = std::str::from_utf8(data).unwrap();
            let mut r = quick_xml::Reader::from_str(s);
            loop {
                match r.read_event() {
                    Ok(quick_xml::events::Event::Eof) => break,
                    Ok(_) => {}
                    Err(e) => panic!("{n} does not parse: {e}"),
                }
            }
        }
        if let Some(src) = n.strip_suffix(".rels") {
            // word/_rels/document.xml → base dir word/
            let base = src.replace("_rels/", "");
            let dir = base
                .rsplit_once('/')
                .map(|(d, _)| d.to_string())
                .unwrap_or_default();
            for (t, mode) in attrs(std::str::from_utf8(data).unwrap(), "Relationship", "Target") {
                if mode.as_deref() == Some("External") {
                    continue;
                }
                let full = if let Some(abs) = t.strip_prefix('/') {
                    abs.to_string()
                } else {
                    let mut segs: Vec<&str> = if dir.is_empty() {
                        vec![]
                    } else {
                        dir.split('/').collect()
                    };
                    for s in t.split('/') {
                        if s == ".." {
                            segs.pop();
                        } else if !s.is_empty() && s != "." {
                            segs.push(s);
                        }
                    }
                    segs.join("/")
                };
                assert!(
                    names.contains(&full.as_str()),
                    "{n}: target {t} ({full}) missing"
                );
            }
        }
    }
}

fn to_md(path: &Path) -> String {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let bytes = std::fs::read(path).unwrap();
    rt.block_on(tools::doc::to_markdown(bytes, tools::doc::Format::Docx))
        .unwrap()
}

fn convert(path: &Path, to: &str, dir: &Path) -> String {
    let r = fmt().convert(&ctx(dir), path, to, &json!({})).unwrap();
    std::fs::read_to_string(&r.outputs[0].path).unwrap()
}

fn edit(path: &Path, ops: Value) -> (PathBuf, Value) {
    let d = path.parent().unwrap();
    let r = fmt().edit(&ctx(d), path, &json!({"ops": ops})).unwrap();
    (r.outputs[0].path.clone(), r.summary)
}

#[test]
fn acceptance_document_reads_back_everywhere() {
    let d = tempfile::tempdir().unwrap();
    let img = png(d.path());
    let out = d.path().join("acceptance.docx");
    let rep = formats_office::create(OfficeKind::Docx, &acceptance_spec(&img), &out).unwrap();
    assert_eq!(rep.summary["headings"], 3, "{:?}", rep.summary);
    assert_eq!(rep.summary["tables"], 1);
    assert_eq!(rep.summary["images"], 1);
    assert!(rep.warnings.is_empty(), "{:?}", rep.warnings);

    if let Ok(dir) = std::env::var("OFFICE_EVIDENCE_DIR") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(&out, Path::new(&dir).join("acceptance.docx")).unwrap();
    }

    // (a) docx-rs reads it back.
    let bytes = std::fs::read(&out).unwrap();
    let doc = docx_rs::read_docx(&bytes).unwrap();
    let styles: Vec<String> = doc
        .styles
        .styles
        .iter()
        .map(|s| s.style_id.clone())
        .collect();
    for h in ["Heading1", "Heading2", "Heading6"] {
        assert!(styles.contains(&h.to_string()), "{styles:?}");
    }

    // (b) theuth's reader.
    let md = to_md(&out);
    assert!(md.contains("# Overview"), "{md}");
    assert!(md.contains("## Data"), "{md}");
    assert!(md.contains("Apples") && md.contains("Qty"), "{md}");
    // `to_markdown` renders embedded images as alt text; `convert_any` keeps the reference and the bytes.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let conv = rt
        .block_on(tools::doc::convert_any(
            bytes.clone(),
            tools::doc::Kind::Doc(tools::doc::Format::Docx),
        ))
        .unwrap();
    assert!(
        conv.markdown.contains("](theuth-image:0)"),
        "image reference missing: {}",
        conv.markdown
    );
    assert_eq!(conv.images.len(), 1);

    // (c) structure.
    structure_check(&out);
    let ct = part(&out, "[Content_Types].xml");
    assert!(ct.contains("wordprocessingml.document.main+xml"));
    let core = part(&out, "docProps/core.xml");
    assert!(
        core.contains("<dc:title>Acceptance</dc:title>")
            && core.contains("<dc:creator>theuth</dc:creator>"),
        "{core}"
    );
    let docxml = part(&out, "word/document.xml");
    assert!(
        docxml.contains("w:orient") || docxml.contains("w:pgSz"),
        "page size"
    );
    let all: String = parts(&out)
        .iter()
        .filter(|(n, _)| n.contains("footer"))
        .map(|(_, b)| String::from_utf8_lossy(b).into_owned())
        .collect();
    assert!(
        all.contains("PAGE") && all.contains("NUMPAGES"),
        "footer fields: {all}"
    );

    // Registry: detect, inspect, own converters.
    assert_eq!(reg().detect(&out).unwrap().info().id, "docx");
    let s = fmt()
        .inspect(&ctx(d.path()), &out, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["headings"], 3, "{s}");
    assert_eq!(s["tables"], 1);
    assert_eq!(s["images"], 1);
    assert_eq!(s["list_items"], 5);
    assert_eq!(s["headers"], 1);
    assert_eq!(s["footers"], 1);
    assert_eq!(s["has_macros"], false);
    assert_eq!(s["properties"]["title"], "Acceptance");
    assert_eq!(s["outline"][1]["text"], "Data");
    assert_eq!(s["kind"], "docx");

    let md = convert(&out, "md", d.path());
    assert!(
        md.contains("# Overview\n") && md.contains("## Data\n"),
        "{md}"
    );
    assert!(
        md.contains("| Name | Qty |")
            && md.contains("| Apples | 3 |")
            && md.contains("| Pears | 5 |"),
        "{md}"
    );
    assert!(md.contains("[link](https://example.com)"), "{md}");
    assert!(md.contains("**Bold**"), "{md}");
    assert!(md.contains("1. one\n1. two\n  1. two.a\n"), "{md}");
    assert!(md.contains("- apple\n- pear\n"), "{md}");
    assert!(
        md.contains("![](word/media/") || md.contains("](word/media/"),
        "{md}"
    );
    assert!(md.contains("Figure 1"));
}

#[test]
fn convert_txt_html_json() {
    let d = tempfile::tempdir().unwrap();
    let img = png(d.path());
    let out = create(d.path(), "c.docx", &acceptance_spec(&img));
    let txt = convert(&out, "txt", d.path());
    assert!(
        txt.contains("Overview\n") && txt.contains("Apples\t3"),
        "{txt}"
    );
    let html = convert(&out, "html", d.path());
    assert!(
        html.contains("<h1>Overview</h1>") && html.contains("<h2>Data</h2>"),
        "{html}"
    );
    assert!(
        html.contains("<th>Name</th>") && html.contains("<td>Apples</td>"),
        "{html}"
    );
    assert!(
        html.contains("<a href=\"https://example.com\">link</a>")
            && html.contains("<ol>")
            && html.contains("<img "),
        "{html}"
    );
    let js: Value = serde_json::from_str(&convert(&out, "json", d.path())).unwrap();
    let blocks = js["blocks"].as_array().unwrap();
    assert!(
        blocks
            .iter()
            .any(|b| b["type"] == "heading" && b["text"] == "Overview" && b["level"] == 1)
    );
    assert!(
        blocks
            .iter()
            .any(|b| b["type"] == "table" && b["rows"][1][0] == "Apples")
    );
    assert_eq!(js["properties"]["author"], "theuth");
    assert!(
        fmt()
            .convert(&ctx(d.path()), &out, "pdf", &json!({}))
            .is_err()
    );
}

#[test]
fn query_by_heading_contains_tables() {
    let d = tempfile::tempdir().unwrap();
    let img = png(d.path());
    let out = create(d.path(), "q.docx", &acceptance_spec(&img));
    let c = ctx(d.path());
    let r = fmt()
        .query(&c, &out, &json!({"heading": "data"}))
        .unwrap()
        .summary;
    let rows = r["rows"].as_array().unwrap();
    assert_eq!(rows[0]["text"], "Data");
    assert!(rows.iter().any(|b| b["type"] == "table"));
    assert!(
        !rows.iter().any(|b| b["text"] == "Appendix"),
        "stops at the next H1: {r}"
    );
    let r = fmt()
        .query(&c, &out, &json!({"contains": "apples"}))
        .unwrap()
        .summary;
    assert_eq!(r["rows"][0]["type"], "table_row");
    assert_eq!(r["rows"][0]["cells"][1], "3");
    let r = fmt()
        .query(&c, &out, &json!({"tables": true}))
        .unwrap()
        .summary;
    assert_eq!(r["count"], 1);
}

#[test]
fn dotx_template_content_type() {
    let d = tempfile::tempdir().unwrap();
    let out = create(
        d.path(),
        "t.dotx",
        &json!({"blocks": [{"heading": "T", "level": 1}]}),
    );
    let ct = part(&out, "[Content_Types].xml");
    assert!(ct.contains("wordprocessingml.template.main+xml"), "{ct}");
    structure_check(&out);
    assert_eq!(
        fmt()
            .inspect(&ctx(d.path()), &out, &json!({}))
            .unwrap()
            .summary["kind"],
        "dotx"
    );
}

#[test]
fn fill_placeholder_split_over_three_runs_keeps_first_run_format() {
    let d = tempfile::tempdir().unwrap();
    let spec = json!({"header": "Prepared for {{customer}}", "footer": "{{customer}} p. {page}", "blocks": [
        {"paragraph": [{"text": "Dear {{cu", "color": "FF0000"}, {"text": "stom", "bold": true}, {"text": "er}}, hello", "italic": true}]},
        {"table": {"rows": [["Who", "What"], ["{{customer}}", "x"]]}}
    ]});
    let src = create(d.path(), "f.docx", &spec);
    let doc = part(&src, "word/document.xml");
    assert!(
        !doc.contains("{{customer}}") || doc.matches("{{customer}}").count() == 1,
        "the body placeholder is split"
    );
    let (out, sum) = edit(
        &src,
        json!([{"op": "fill", "values": {"customer": "Acme & Co"}}]),
    );
    assert_eq!(sum["ops"][0]["count"], 4, "{sum}");
    let md = convert(&out, "md", d.path());
    assert!(md.contains("Dear Acme & Co*, hello*"), "{md}");
    assert!(md.contains("| Acme & Co | x |"), "{md}");
    let doc = part(&out, "word/document.xml");
    // The replacement sits in the first (red) run.
    let at = doc
        .find("Dear Acme &amp; Co")
        .expect("first run holds the replacement");
    let run_start = doc[..at]
        .rfind("<w:r>")
        .or_else(|| doc[..at].rfind("<w:r "))
        .unwrap();
    assert!(
        doc[run_start..at].contains("FF0000"),
        "{}",
        &doc[run_start..at]
    );
    let hf: String = parts(&out)
        .iter()
        .filter(|(n, _)| n.contains("header") || n.contains("footer"))
        .map(|(_, b)| String::from_utf8_lossy(b).into_owned())
        .collect();
    assert!(
        hf.contains("Prepared for Acme &amp; Co") && hf.contains("Acme &amp; Co p. "),
        "{hf}"
    );
    assert!(!hf.contains("{{customer}}"));
    structure_check(&out);
    assert!(docx_rs::read_docx(&std::fs::read(&out).unwrap()).is_ok());
}

#[test]
fn replace_across_runs_first_only_and_case() {
    let d = tempfile::tempdir().unwrap();
    let spec = json!({"blocks": [
        {"paragraph": [{"text": "The qui"}, {"text": "ck brown", "bold": true}, {"text": " fox"}]},
        {"paragraph": "quick QUICK quick"}
    ]});
    let src = create(d.path(), "r.docx", &spec);
    let (out, s) = edit(
        &src,
        json!([{"op": "replace", "find": "quick brown", "replace": "slow red"}]),
    );
    assert_eq!(s["ops"][0]["count"], 1);
    assert!(convert(&out, "txt", d.path()).contains("The slow red fox"));
    let (out, s) = edit(
        &src,
        json!([{"op": "replace", "find": "quick", "replace": "fast", "all": false}]),
    );
    assert_eq!(s["ops"][0]["count"], 1);
    let t = convert(&out, "txt", d.path());
    assert!(
        t.contains("The fast brown fox") && t.contains("quick QUICK quick"),
        "{t}"
    );
    let (out, s) = edit(
        &src,
        json!([{"op": "replace", "find": "quick", "replace": "x", "match_case": false}]),
    );
    assert_eq!(s["ops"][0]["count"], 4);
    assert!(convert(&out, "txt", d.path()).contains("x x x"));
    // No match: a warning, or an error when strict.
    let (_, s) = edit(
        &src,
        json!([{"op": "replace", "find": "zebra", "replace": "y"}]),
    );
    assert_eq!(s["ops"][0]["count"], 0);
    assert!(!s["warnings"].as_array().unwrap().is_empty());
    let strict = fmt().edit(
        &ctx(d.path()),
        &src,
        &json!({"strict": true, "ops": [{"op": "replace", "find": "zebra", "replace": "y"}]}),
    );
    assert!(strict.is_err());
}

#[test]
fn append_insert_delete_set_properties() {
    let d = tempfile::tempdir().unwrap();
    let img = png(d.path());
    let src = create(
        d.path(),
        "a.docx",
        &json!({"blocks": [
            {"heading": "Intro", "level": 1}, {"paragraph": "DRAFT: remove me"}, {"paragraph": "Anchor here"},
            {"list": ["existing"], "ordered": true}
        ]}),
    );
    let (out, s) = edit(
        &src,
        json!([
            {"op": "delete_paragraphs", "containing": "DRAFT"},
            {"op": "insert_after", "find": "Anchor", "blocks": [{"paragraph": "Inserted after anchor"}]},
            {"op": "append", "blocks": [
                {"heading": "Added", "level": 2},
                {"paragraph": [{"text": "see "}, {"text": "docs", "link": "https://docs.example"}]},
                {"list": ["a1", {"text": "a2", "children": ["a2.x"]}]},
                {"table": {"rows": [["K", "V"], ["k", "v"]]}},
                {"image": {"path": img.to_str().unwrap(), "caption": "Appended figure"}}
            ]},
            {"op": "set_properties", "title": "Edited", "author": "bot"}
        ]),
    );
    let counts: Vec<i64> = s["ops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["count"].as_i64().unwrap())
        .collect();
    assert_eq!(counts, vec![1, 1, 5, 2], "{s}");
    let md = convert(&out, "md", d.path());
    assert!(!md.contains("DRAFT"), "{md}");
    let anchor = md.find("Anchor here").unwrap();
    let ins = md.find("Inserted after anchor").unwrap();
    assert!(
        ins > anchor && ins < md.find("1. existing").unwrap(),
        "{md}"
    );
    assert!(
        md.contains("## Added") && md.contains("[docs](https://docs.example)"),
        "{md}"
    );
    assert!(
        md.contains("- a1\n- a2\n  - a2.x\n"),
        "appended list is a bullet list with its own numbering: {md}"
    );
    assert!(
        md.contains("1. existing"),
        "existing numbering intact: {md}"
    );
    assert!(
        md.contains("| k | v |") && md.contains("](word/media/"),
        "{md}"
    );
    let insp = fmt()
        .inspect(&ctx(d.path()), &out, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(insp["properties"]["title"], "Edited");
    assert_eq!(insp["properties"]["author"], "bot");
    assert_eq!(insp["images"], 1);
    structure_check(&out);
    assert!(docx_rs::read_docx(&std::fs::read(&out).unwrap()).is_ok());
    let theuth = to_md(&out);
    assert!(
        theuth.contains("Added") && theuth.contains("Inserted after anchor"),
        "{theuth}"
    );
    // The input is untouched.
    assert!(convert(&src, "md", d.path()).contains("DRAFT"));
}

#[test]
fn docm_macros_survive_edit_byte_for_byte() {
    let d = tempfile::tempdir().unwrap();
    let base = create(
        d.path(),
        "base.docx",
        &json!({"blocks": [{"paragraph": "Hello {{x}}"}]}),
    );
    // Turn it into a .docm with a vbaProject.bin part.
    let vba: Vec<u8> = (0..4096u32).map(|i| (i * 7 % 251) as u8).collect();
    let docm = d.path().join("m.docm");
    {
        let mut w = zip::ZipWriter::new(std::fs::File::create(&docm).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        for (n, b) in parts(&base) {
            let b = if n == "[Content_Types].xml" {
                String::from_utf8(b)
                    .unwrap()
                    .replace(
                        "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
                        "application/vnd.ms-word.document.macroEnabled.main+xml",
                    )
                    .replace("</Types>", "<Default Extension=\"bin\" ContentType=\"application/vnd.ms-office.vbaProject\"/></Types>")
                    .into_bytes()
            } else {
                b
            };
            w.start_file(n.as_str(), o).unwrap();
            w.write_all(&b).unwrap();
        }
        w.start_file("word/vbaProject.bin", o).unwrap();
        w.write_all(&vba).unwrap();
        w.finish().unwrap();
    }
    assert_eq!(reg().detect(&docm).unwrap().info().id, "docx");
    let s = fmt()
        .inspect(&ctx(d.path()), &docm, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["has_macros"], true);
    assert_eq!(s["kind"], "docm");
    let (out, _) = edit(&docm, json!([{"op": "fill", "values": {"x": "world"}}]));
    assert_eq!(out.extension().unwrap(), "docm");
    let before = parts(&docm);
    let after = parts(&out);
    for (n, b) in &before {
        if n == "word/document.xml" {
            continue;
        }
        let a = after
            .iter()
            .find(|(m, _)| m == n)
            .unwrap_or_else(|| panic!("{n} lost"));
        assert_eq!(&a.1, b, "{n} changed");
    }
    assert!(convert(&out, "txt", d.path()).contains("Hello world"));
}

#[test]
fn diff_paragraphs() {
    let d = tempfile::tempdir().unwrap();
    let a = create(
        d.path(),
        "a.docx",
        &json!({"blocks": [{"paragraph": "one"}, {"paragraph": "two"}, {"paragraph": "three"}]}),
    );
    let b = create(
        d.path(),
        "b.docx",
        &json!({"blocks": [{"paragraph": "one"}, {"paragraph": "2"}, {"paragraph": "three"}, {"paragraph": "four"}]}),
    );
    let s = fmt()
        .diff(&ctx(d.path()), &a, &b, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["added"], 2, "{s}");
    assert_eq!(s["removed"], 1, "{s}");
    assert!(
        s["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["change"] == "removed" && c["text"] == "two")
    );
    let same = fmt()
        .diff(&ctx(d.path()), &a, &a, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(same["identical"], true);
}

#[test]
fn malformed_inputs_are_errors() {
    let d = tempfile::tempdir().unwrap();
    let c = ctx(d.path());
    let junk = d.path().join("junk.docx");
    std::fs::write(&junk, b"PK\x03\x04 not really a zip").unwrap();
    assert!(fmt().inspect(&c, &junk, &json!({})).is_err());
    assert!(fmt().convert(&c, &junk, "md", &json!({})).is_err());
    // A zip without word/document.xml.
    let empty = d.path().join("empty.docx");
    {
        let mut w = zip::ZipWriter::new(std::fs::File::create(&empty).unwrap());
        w.start_file("hello.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"hi").unwrap();
        w.finish().unwrap();
    }
    assert!(fmt().inspect(&c, &empty, &json!({})).is_err());
    // Broken XML.
    let base = create(
        d.path(),
        "ok.docx",
        &json!({"blocks": [{"paragraph": "x"}]}),
    );
    let broken = d.path().join("broken.docx");
    {
        let mut w = zip::ZipWriter::new(std::fs::File::create(&broken).unwrap());
        for (n, b) in parts(&base) {
            w.start_file(n.as_str(), zip::write::SimpleFileOptions::default())
                .unwrap();
            let b = if n == "word/document.xml" {
                b"<w:document><w:body><w:p></w:body>".to_vec()
            } else {
                b
            };
            w.write_all(&b).unwrap();
        }
        w.finish().unwrap();
    }
    assert!(fmt().inspect(&c, &broken, &json!({})).is_err());
    // Bad specs and ops.
    let out = d.path().join("bad.docx");
    assert!(formats_office::create(OfficeKind::Docx, &json!([1, 2]), &out).is_err());
    assert!(formats_office::create(OfficeKind::Docx, &json!({"blocks": {"x": 1}}), &out).is_err());
    assert!(
        formats_office::create(OfficeKind::Docx, &json!({"blocks": [{"nope": 1}]}), &out).is_err()
    );
    let r = formats_office::create(
        OfficeKind::Docx,
        &json!({"blocks": [{"image": {"path": "/no/such.png"}}], "colour": 1}),
        &out,
    )
    .unwrap();
    assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
    assert!(
        fmt()
            .edit(&c, &base, &json!({"ops": [{"op": "explode"}]}))
            .is_err()
    );
    assert!(fmt().edit(&c, &base, &json!({})).is_err());
    assert!(formats_office::spec_schema(OfficeKind::Docx)["properties"]["blocks"].is_object());
}
