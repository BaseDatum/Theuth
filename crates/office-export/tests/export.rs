//! Markdown → docx / pptx, read back by theuth's own reader (`tools::doc`), the libraries'
//! readers, and an OOXML package structure check (contract §9).

use std::collections::BTreeMap;
use std::io::{Cursor, Read};

use office_export::{Asset, markdown_to_docx, markdown_to_pptx};
use tools::doc::{Format, Kind, convert_any};

const MD: &str = r#"Intro paragraph with **bold**, *italic*, ~~gone~~, `inline code` and a [link](https://example.com/page).

## Overview

A paragraph under the overview.

- first item
- second item
  - nested item
- [x] done task

1. step one
2. step two

> A quoted thought.

| Name | Qty |
|------|-----|
| Apples | 3 |
| Pears | 5 |

```rust
fn main() {
    println!("hi");
}
```

---

## Pictures

![Architecture diagram](diagram.png)

### Deep heading

Text after the deep heading.
"#;

fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
    });
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, _| image::Rgb([(x % 256) as u8, 40, 200]));
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Jpeg)
        .unwrap();
    out
}

async fn read_back(bytes: &[u8], format: Format) -> tools::doc::Converted {
    convert_any(bytes.to_vec(), Kind::Doc(format))
        .await
        .unwrap()
}

fn unzip(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut z = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut out = BTreeMap::new();
    for i in 0..z.len() {
        let mut f = z.by_index(i).unwrap();
        if f.is_dir() {
            continue;
        }
        let mut b = Vec::new();
        f.read_to_end(&mut b).unwrap();
        out.insert(f.name().unwrap().into_owned(), b);
    }
    out
}

/// Attributes `name` of every element `tag` (local name) in `xml`.
fn attrs(xml: &[u8], tag: &str, name: &str) -> Vec<(String, BTreeMap<String, String>)> {
    let mut r = quick_xml::Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    loop {
        match r.read_event_into(&mut buf).unwrap() {
            quick_xml::events::Event::Start(e) | quick_xml::events::Event::Empty(e)
                if e.local_name().as_ref() == tag =>
            {
                let mut all = BTreeMap::new();
                let mut hit = None;
                for a in e.attributes() {
                    let a = a.unwrap();
                    let k = a.key.local_name().as_ref().to_owned();
                    let v = a.value.clone().into_owned();
                    if k == name {
                        hit = Some(v.clone());
                    }
                    all.insert(k, v);
                }
                if let Some(h) = hit {
                    out.push((h, all));
                }
            }
            quick_xml::events::Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    out
}

/// Contract §9c: every XML part parses, every `[Content_Types].xml` override names an existing
/// part, every internal relationship target exists.
fn structure_check(bytes: &[u8]) {
    let parts = unzip(bytes);
    for (name, b) in &parts {
        if name.ends_with(".xml") || name.ends_with(".rels") {
            let mut r = quick_xml::Reader::from_reader(b.as_slice());
            let mut buf = Vec::new();
            loop {
                match r.read_event_into(&mut buf) {
                    Ok(quick_xml::events::Event::Eof) => break,
                    Ok(_) => {}
                    Err(e) => panic!("{name}: XML does not parse: {e}"),
                }
                buf.clear();
            }
        }
    }
    let ct = parts
        .get("[Content_Types].xml")
        .expect("[Content_Types].xml");
    for (part, _) in attrs(ct, "Override", "PartName") {
        let p = part.trim_start_matches('/');
        assert!(
            parts.contains_key(p),
            "content type override for missing part {part}"
        );
    }
    for (rels, b) in parts.iter().filter(|(n, _)| n.ends_with(".rels")) {
        // `word/_rels/document.xml.rels` → base dir `word/`; `_rels/.rels` → package root.
        let base = rels
            .strip_suffix(".rels")
            .and_then(|s| s.rsplit_once("_rels/"))
            .map(|(dir, _)| dir.to_owned())
            .unwrap_or_default();
        for (target, a) in attrs(b, "Relationship", "Target") {
            if a.get("TargetMode").is_some_and(|m| m == "External") {
                continue;
            }
            let joined = if let Some(abs) = target.strip_prefix('/') {
                abs.to_owned()
            } else {
                format!("{base}{target}")
            };
            let mut stack: Vec<&str> = Vec::new();
            for seg in joined.split('/') {
                match seg {
                    "" | "." => {}
                    ".." => {
                        stack.pop();
                    }
                    s => stack.push(s),
                }
            }
            let resolved = stack.join("/");
            assert!(
                parts.contains_key(&resolved),
                "{rels}: relationship target {target} ({resolved}) is missing"
            );
        }
    }
}

#[tokio::test]
async fn docx_keeps_headings_lists_tables_code_links_and_pictures() {
    let pic = png(1600, 400);
    let bytes = markdown_to_docx(
        "Field Notes",
        MD,
        &[Asset {
            name: "diagram.png",
            bytes: &pic,
        }],
    )
    .unwrap();
    structure_check(&bytes);
    docx_rs::read_docx(&bytes).expect("docx-rs reads its own output");

    let parts = unzip(&bytes);
    let doc = String::from_utf8(parts["word/document.xml"].clone()).unwrap();
    let styles = String::from_utf8(parts["word/styles.xml"].clone()).unwrap();
    for n in 1..=6 {
        assert!(
            styles.contains(&format!("w:styleId=\"Heading{n}\"")),
            "Heading{n} style defined"
        );
    }
    assert!(doc.contains("w:val=\"Heading2\""), "## uses Heading2");
    assert!(doc.contains("w:val=\"Heading3\""), "### uses Heading3");
    assert!(doc.contains("w:numPr"), "lists are numbered paragraphs");
    assert!(doc.contains("Consolas"), "code is monospace");
    assert!(doc.contains("F2F2F2"), "code is shaded");
    assert!(doc.contains("w:hyperlink"), "links are hyperlinks");
    // The 1600 px picture is scaled to the text width (6.27 in) keeping its 4:1 aspect.
    let ext = attrs(parts["word/document.xml"].as_slice(), "extent", "cx");
    let (cx, a) = ext.first().expect("a drawing extent");
    let cx: u64 = cx.parse().unwrap();
    let cy: u64 = a["cy"].parse().unwrap();
    assert!(cx <= 5_734_050 && cx > 5_000_000, "cx {cx}");
    assert!((cx as f64 / cy as f64 - 4.0).abs() < 0.01, "{cx}x{cy}");
    assert!(
        parts.keys().any(|k| k.starts_with("word/media/")),
        "picture embedded"
    );
    let rels = String::from_utf8(parts["word/_rels/document.xml.rels"].clone()).unwrap();
    assert!(rels.contains("https://example.com/page"));

    let md = read_back(&bytes, Format::Docx).await;
    let text = &md.markdown;
    for want in [
        "Field Notes",
        "Overview",
        "Pictures",
        "Deep heading",
        "first item",
        "nested item",
        "step two",
        "Apples",
        "Pears",
        "Qty",
        "println!",
        "A quoted thought.",
        "inline code",
    ] {
        assert!(
            text.contains(want),
            "{want:?} missing from read-back:\n{text}"
        );
    }
    assert!(
        text.lines()
            .any(|l| l.starts_with('#') && l.contains("Overview")),
        "Overview is a heading in the read-back:\n{text}"
    );
    assert!(
        text.lines().any(|l| l.trim_start().starts_with("- ")
            || l.trim_start().starts_with("* ")
            || l.trim_start().starts_with("1.")),
        "list items read back as a list:\n{text}"
    );
    assert!(text.contains('|'), "table reads back as a table:\n{text}");
    assert!(
        !md.images.is_empty() && text.contains("theuth-image:"),
        "picture reads back as an image reference:\n{text}"
    );
}

#[tokio::test]
async fn pptx_has_a_title_slide_and_a_slide_per_section() {
    let pic = jpeg(800, 600);
    let bytes = markdown_to_pptx(
        "Field Notes",
        MD,
        &[Asset {
            name: "diagram.png",
            bytes: &pic,
        }],
    )
    .unwrap();
    structure_check(&bytes);
    let report = ppt_rs::validate_package_bytes(&bytes);
    assert!(report.is_valid(), "{:?}", report.issues);

    let slides = ppt_rs::extract_slide_texts_from_bytes(&bytes).unwrap();
    let firsts: Vec<&str> = slides
        .iter()
        .filter_map(|s| s.first().map(String::as_str))
        .collect();
    assert_eq!(firsts.first(), Some(&"Field Notes"), "{slides:?}");
    assert!(firsts.contains(&"Overview"), "{slides:?}");
    assert!(firsts.contains(&"Pictures"), "{slides:?}");
    assert!(
        firsts.iter().any(|t| t.starts_with("Overview (cont.)")),
        "table/code continue: {slides:?}"
    );
    let all: Vec<&str> = slides.iter().flatten().map(String::as_str).collect();
    for want in [
        "first item",
        "nested item",
        "step one",
        "A quoted thought.",
        "Deep heading",
    ] {
        assert!(
            all.iter().any(|t| t.contains(want)),
            "{want:?} missing: {slides:?}"
        );
    }
    let parts = unzip(&bytes);
    assert!(
        parts.keys().any(|k| k.starts_with("ppt/media/")),
        "picture embedded"
    );

    let md = read_back(&bytes, Format::Pptx).await;
    let text = &md.markdown;
    for want in [
        "Field Notes",
        "Overview",
        "Pictures",
        "first item",
        "nested item",
        "Apples",
        "Pears",
        "Qty",
        "println!",
    ] {
        assert!(
            text.contains(want),
            "{want:?} missing from read-back:\n{text}"
        );
    }
    assert!(
        !md.images.is_empty() && text.contains("theuth-image:"),
        "picture reads back as an image reference:\n{text}"
    );
}

#[tokio::test]
async fn long_sections_continue_on_more_slides() {
    let items: String = (1..=30).map(|i| format!("- point number {i}\n")).collect();
    let rows: String = (1..=25).map(|i| format!("| r{i} | {i} |\n")).collect();
    let code: String = (1..=40).map(|i| format!("line {i}\n")).collect();
    let md = format!("## Long\n\n{items}\n| A | B |\n|---|---|\n{rows}\n```\n{code}```\n");
    let bytes = markdown_to_pptx("Deck", &md, &[]).unwrap();
    structure_check(&bytes);
    let slides = ppt_rs::extract_slide_texts_from_bytes(&bytes).unwrap();
    let titles: Vec<&str> = slides
        .iter()
        .filter_map(|s| s.first().map(String::as_str))
        .collect();
    // 30 bullets / 9 per slide = 4, 25 rows / 10 = 3, 40 code lines / 16 = 3, plus the title slide.
    assert_eq!(titles.len(), 1 + 4 + 3 + 3, "{titles:?}");
    assert_eq!(titles[1], "Long");
    assert!(
        titles[2..].iter().all(|t| *t == "Long (cont.)"),
        "{titles:?}"
    );
    let all: Vec<&str> = slides.iter().flatten().map(String::as_str).collect();
    assert!(all.iter().any(|t| t.contains("point number 30")));
    // The header row repeats on every table slide (ppt-rs's extractor skips tables; theuth's reads them).
    let text = read_back(&bytes, Format::Pptx).await.markdown;
    assert_eq!(text.matches("| **A** | **B** |").count(), 3, "{text}");
    assert!(text.contains("line 40"), "{text}");
}

#[tokio::test]
async fn missing_and_unsupported_pictures_print_as_text() {
    let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;".to_vec();
    let md = "## S\n\n![a missing one](nope.png)\n\n![a gif](anim.gif)\n";
    let assets = [Asset {
        name: "anim.gif",
        bytes: &gif,
    }];
    let d = markdown_to_docx("T", md, &assets).unwrap();
    let text = read_back(&d, Format::Docx).await.markdown;
    assert!(text.contains("[image: a missing one]"), "{text}");
    assert!(text.contains("[image: a gif]"), "{text}");
    let p = markdown_to_pptx("T", md, &assets).unwrap();
    let all = ppt_rs::extract_slide_texts_from_bytes(&p)
        .unwrap()
        .concat()
        .join("\n");
    assert!(all.contains("[image: a missing one]"), "{all}");
}

/// A run of slide text: its text and the style attributes the tests look at.
#[derive(Debug, Default)]
struct SlideRun {
    text: String,
    bold: bool,
    italic: bool,
    font: Option<String>,
    link: Option<String>,
}

/// Paragraphs of a slide part, each as its runs.
fn slide_paragraphs(xml: &[u8]) -> Vec<Vec<SlideRun>> {
    use quick_xml::events::Event;
    let mut r = quick_xml::Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut paras: Vec<Vec<SlideRun>> = Vec::new();
    let mut run: Option<SlideRun> = None;
    let attr = |e: &quick_xml::events::BytesStart, k: &str| {
        e.attributes()
            .flatten()
            .find(|a| a.key.as_ref() == k)
            .map(|a| a.value.to_string())
    };
    loop {
        match r.read_event_into(&mut buf).unwrap() {
            Event::Start(e) if e.name().as_ref() == "a:p" => paras.push(Vec::new()),
            Event::Start(e) if e.name().as_ref() == "a:r" => run = Some(SlideRun::default()),
            Event::Start(e) | Event::Empty(e) => {
                if let Some(run) = run.as_mut() {
                    match e.name().as_ref() {
                        "a:rPr" => {
                            run.bold = attr(&e, "b").as_deref() == Some("1");
                            run.italic = attr(&e, "i").as_deref() == Some("1");
                        }
                        "a:latin" => run.font = attr(&e, "typeface"),
                        "a:hlinkClick" => run.link = attr(&e, "r:id"),
                        _ => {}
                    }
                }
            }
            Event::Text(t) => {
                if let Some(run) = run.as_mut() {
                    run.text.push_str(&t);
                }
            }
            Event::GeneralRef(g) => {
                if let Some(run) = run.as_mut() {
                    run.text.push(match g.as_ref() {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "quot" => '"',
                        "apos" => '\'',
                        _ => g.resolve_char_ref().unwrap().unwrap(),
                    });
                }
            }
            Event::End(e) if e.name().as_ref() == "a:r" => {
                if let (Some(run), Some(p)) = (run.take(), paras.last_mut()) {
                    p.push(run);
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    paras
}

#[test]
fn pptx_text_is_literal_and_keeps_bold_italic_code_and_links() {
    let md = "## Checks_and_balances\n\n\
              Run `valid_fixtures_match_golden_files` on snake_case_name, *em*, **strong** and \
              [the_docs](https://example.com/a_b?x=1&y=2).\n\n\
              - item_with_underscores, 2 * 3 * 4 and a_b_c\n\n\
              ```rust\nlet body_start = text.find(x).unwrap_or_default();\nlet *p = `q`;\n```\n";
    let bytes = markdown_to_pptx("Deck_title", md, &[]).unwrap();
    structure_check(&bytes);
    let report = ppt_rs::validate_package_bytes(&bytes);
    assert!(report.is_valid(), "{:?}", report.issues);
    let parts = unzip(&bytes);
    let mut paras = Vec::new();
    let mut rels = String::new();
    for (name, xml) in &parts {
        if name.starts_with("ppt/slides/slide") && name.ends_with(".xml") {
            paras.extend(slide_paragraphs(xml));
        } else if name.starts_with("ppt/slides/_rels/") {
            rels.push_str(&String::from_utf8_lossy(xml));
        }
    }
    let lines: Vec<String> = paras
        .iter()
        .map(|p| {
            let t: String = p.iter().map(|r| r.text.as_str()).collect();
            t.trim().to_owned()
        })
        .collect();
    for want in [
        "Deck_title",
        "Checks_and_balances",
        "Run valid_fixtures_match_golden_files on snake_case_name, em, strong and the_docs.",
        "item_with_underscores, 2 * 3 * 4 and a_b_c",
        "let body_start = text.find(x).unwrap_or_default();",
        "let *p = `q`;",
    ] {
        assert!(
            lines.iter().any(|l| l == want),
            "{want:?} not verbatim in {lines:#?}"
        );
    }
    let runs: Vec<&SlideRun> = paras.iter().flatten().collect();
    let find = |t: &str| {
        *runs
            .iter()
            .find(|r| r.text == t)
            .unwrap_or_else(|| panic!("no run {t:?}: {runs:#?}"))
    };
    assert!(find("strong").bold && !find("strong").italic);
    assert!(find("em").italic && !find("em").bold);
    assert_eq!(
        find("valid_fixtures_match_golden_files").font.as_deref(),
        Some("Consolas")
    );
    assert_eq!(
        find("let body_start = text.find(x).unwrap_or_default();")
            .font
            .as_deref(),
        Some("Consolas")
    );
    let plain = find(" on snake_case_name, ");
    assert!(!plain.bold && !plain.italic && plain.font.is_none() && plain.link.is_none());
    let rid = find("the_docs")
        .link
        .clone()
        .expect("the link is a hyperlink");
    let rel = attrs(rels.as_bytes(), "Relationship", "Id")
        .into_iter()
        .find(|(id, _)| *id == rid)
        .unwrap_or_else(|| panic!("no relationship {rid} in {rels}"))
        .1;
    assert_eq!(
        rel["Target"].replace("&amp;", "&"),
        "https://example.com/a_b?x=1&y=2"
    );
    assert_eq!(rel["TargetMode"], "External");
    assert!(rel["Type"].ends_with("/hyperlink"));
}

#[test]
fn assets_match_by_percent_decoded_path_and_file_name() {
    // Distinct bytes: docx-rs stores identical pictures once.
    let (pic, other) = (png(10, 10), png(12, 10));
    let md = "![x](/tmp/scratch/my%20diagram.png)\n\n![y](other/dir/plain.png)\n";
    let assets = [
        Asset {
            name: "/tmp/scratch/my diagram.png",
            bytes: &pic,
        },
        Asset {
            name: "plain.png",
            bytes: &other,
        },
    ];
    let d = markdown_to_docx("T", md, &assets).unwrap();
    let media = unzip(&d)
        .keys()
        .filter(|k| k.starts_with("word/media/"))
        .count();
    assert_eq!(media, 2);
}

#[test]
fn never_panics_on_odd_markdown() {
    let cases = [
        "",
        "   \n\n",
        "#",
        "######## seven hashes",
        "| a |\n|---|",
        "| a | b |\n|---|---|\n| only one |\n| x | y | z | extra |",
        "- \n-\n  -\n    - deep\n      - deeper\n        - deepest\n          - beyond\n            - more\n              - nine\n                - ten",
        "1. \n\n   ```\n   code in item\n   ```\n\n   > quote in item\n\n   | t |\n   |---|\n   | c |",
        "> > > nested\n> quote\n\n> - list in quote",
        "```\nunclosed fence",
        "<div><p>raw <b>html</b> &amp; entities</p></div>\n\ntext<br>after",
        "[^1]\n\n[^1]: a footnote\n    with two lines",
        "---\ntitle: front\n---\n# after front matter",
        "![](no-alt.png) ![]() []() [empty]()",
        "**unclosed bold *and italic",
        "## \n\n## \n\nbody",
        "a\\\nhard break\nsoft break",
        "Term\n: definition",
        "$x^2$ and $$display$$",
        "\u{0}\u{7}\u{1b}[31m control chars",
        "#  Heading with `code` and [link](#anchor) and ![img](x.png)",
        "* * *\n___\n- - -",
    ];
    for md in cases {
        let d = markdown_to_docx("T", md, &[]).unwrap_or_else(|e| panic!("docx {md:?}: {e}"));
        structure_check(&d);
        let p = markdown_to_pptx("", md, &[]).unwrap_or_else(|e| panic!("pptx {md:?}: {e}"));
        structure_check(&p);
    }
}
