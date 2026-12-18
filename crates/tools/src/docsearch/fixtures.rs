//! Tiny documents and archives built in memory for tests of `grep`'s document mode (here and in
//! `formats-tools`): stored zip, ustar, stored-block gzip, a text PDF, and minimal OOXML/EPUB packages.

use std::path::Path;

/// CRC-32 (IEEE), as zip and gzip want it.
#[must_use]
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A zip of stored members; `encrypted` marks each member's encryption flag (bodies stay plain).
#[must_use]
pub fn zip_with(entries: &[(&str, &[u8])], encrypted: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    let flags: u16 = u16::from(encrypted);
    for (name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let len = data.len() as u32;
        let header = |sig: u32, central: bool| {
            let mut h = Vec::new();
            h.extend_from_slice(&sig.to_le_bytes());
            if central {
                h.extend_from_slice(&20u16.to_le_bytes());
            }
            h.extend_from_slice(&20u16.to_le_bytes());
            h.extend_from_slice(&flags.to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes()); // stored
            h.extend_from_slice(&0u16.to_le_bytes()); // time
            h.extend_from_slice(&0x21u16.to_le_bytes()); // 1980-01-01
            h.extend_from_slice(&crc.to_le_bytes());
            h.extend_from_slice(&len.to_le_bytes());
            h.extend_from_slice(&len.to_le_bytes());
            h.extend_from_slice(&(name.len() as u16).to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes()); // extra
            if central {
                h.extend_from_slice(&[0; 6]); // comment, disk, internal attrs
                h.extend_from_slice(&0u32.to_le_bytes()); // external attrs
                h.extend_from_slice(&offset.to_le_bytes());
            }
            h.extend_from_slice(name.as_bytes());
            h
        };
        out.extend(header(0x0403_4b50, false));
        out.extend_from_slice(data);
        central.extend(header(0x0201_4b50, true));
    }
    let cd_offset = out.len() as u32;
    let cd_len = central.len() as u32;
    out.extend(central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_len.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// A zip of stored members.
#[must_use]
pub fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    zip_with(entries, false)
}

/// A ustar archive of regular files.
#[must_use]
pub fn tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in entries {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..108].copy_from_slice(b"0000644\0");
        h[108..116].copy_from_slice(b"0000000\0");
        h[116..124].copy_from_slice(b"0000000\0");
        h[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
        h[136..148].copy_from_slice(b"00000000000\0");
        h[148..156].copy_from_slice(b"        ");
        h[156] = b'0';
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend_from_slice(&h);
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.resize(out.len() + 1024, 0);
    out
}

/// A gzip stream of stored deflate blocks.
#[must_use]
pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    let chunks: Vec<&[u8]> = if data.is_empty() {
        vec![&[][..]]
    } else {
        data.chunks(65_535).collect()
    };
    for (i, chunk) in chunks.iter().enumerate() {
        out.push(u8::from(i + 1 == chunks.len()));
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

fn pdf_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)")
}

/// A PDF with one page per entry; each line of an entry is a Helvetica text line.
#[must_use]
pub fn pdf(pages: &[&str]) -> Vec<u8> {
    let n = pages.len();
    // 1 catalog, 2 pages, 3 font, then (page, contents) pairs.
    let mut objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {n} >>",
            (0..n)
                .map(|i| format!("{} 0 R", 4 + 2 * i))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ];
    for (i, text) in pages.iter().enumerate() {
        let mut stream = String::from("BT /F1 14 Tf 72 720 Td 18 TL\n");
        for line in text.lines() {
            stream.push_str(&format!("({}) Tj T*\n", pdf_escape(line)));
        }
        stream.push_str("ET");
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            5 + 2 * i
        ));
        objs.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const DOC_REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

fn content_types(overrides: &[(String, &str)]) -> String {
    let mut s = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/>"#,
    );
    for (part, ty) in overrides {
        s.push_str(&format!(
            r#"<Override PartName="{part}" ContentType="{ty}"/>"#
        ));
    }
    s.push_str("</Types>");
    s
}

fn root_rels(target: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{DOC_REL}/officeDocument" Target="{target}"/></Relationships>"#
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A Word document with one paragraph per entry.
#[must_use]
pub fn docx(paragraphs: &[&str]) -> Vec<u8> {
    let body: String = paragraphs
        .iter()
        .map(|p| format!("<w:p><w:r><w:t>{}</w:t></w:r></w:p>", xml_escape(p)))
        .collect();
    let doc = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}</w:body></w:document>"#
    );
    let ct = content_types(&[(
        "/word/document.xml".into(),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
    )]);
    zip(&[
        ("[Content_Types].xml", ct.as_bytes()),
        ("_rels/.rels", root_rels("word/document.xml").as_bytes()),
        ("word/document.xml", doc.as_bytes()),
    ])
}

/// A PowerPoint deck with one slide per entry (one paragraph per line).
#[must_use]
pub fn pptx(slides: &[&str]) -> Vec<u8> {
    let mut parts: Vec<(String, String)> = Vec::new();
    let mut overrides = vec![(
        "/ppt/presentation.xml".to_owned(),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml",
    )];
    let mut ids = String::new();
    let mut rels = String::new();
    for (i, text) in slides.iter().enumerate() {
        let n = i + 1;
        ids.push_str(&format!(
            r#"<p:sldId id="{}" r:id="rId{}"/>"#,
            255 + n,
            n + 1
        ));
        rels.push_str(&format!(
            r#"<Relationship Id="rId{}" Type="{DOC_REL}/slide" Target="slides/slide{n}.xml"/>"#,
            n + 1
        ));
        let paras: String = text
            .lines()
            .map(|l| {
                format!(
                    "<a:p><a:r><a:rPr lang=\"en-US\"/><a:t>{}</a:t></a:r></a:p>",
                    xml_escape(l)
                )
            })
            .collect();
        parts.push((
            format!("ppt/slides/slide{n}.xml"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody><a:bodyPr/>{paras}</p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
            ),
        ));
        overrides.push((
            format!("/ppt/slides/slide{n}.xml"),
            "application/vnd.openxmlformats-officedocument.presentationml.slide+xml",
        ));
    }
    let pres = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="{DOC_REL}"><p:sldIdLst>{ids}</p:sldIdLst></p:presentation>"#
    );
    let pres_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="{RELS_NS}">{rels}</Relationships>"#
    );
    let ct = content_types(&overrides);
    let rr = root_rels("ppt/presentation.xml");
    let mut entries: Vec<(&str, &[u8])> = vec![
        ("[Content_Types].xml", ct.as_bytes()),
        ("_rels/.rels", rr.as_bytes()),
        ("ppt/presentation.xml", pres.as_bytes()),
        ("ppt/_rels/presentation.xml.rels", pres_rels.as_bytes()),
    ];
    entries.extend(parts.iter().map(|(n, x)| (n.as_str(), x.as_bytes())));
    zip(&entries)
}

/// An Excel workbook: `(sheet, cell, text)` inline-string cells, sheets in first-seen order.
#[must_use]
pub fn xlsx(cells: &[(&str, &str, &str)]) -> Vec<u8> {
    let mut sheets: Vec<&str> = Vec::new();
    for (s, _, _) in cells {
        if !sheets.contains(s) {
            sheets.push(s);
        }
    }
    let ns = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    let mut overrides = vec![(
        "/xl/workbook.xml".to_owned(),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml",
    )];
    let mut sheet_list = String::new();
    let mut rels = String::new();
    let mut parts = Vec::new();
    for (i, name) in sheets.iter().enumerate() {
        let n = i + 1;
        sheet_list.push_str(&format!(
            r#"<sheet name="{}" sheetId="{n}" r:id="rId{n}"/>"#,
            xml_escape(name)
        ));
        rels.push_str(&format!(
            r#"<Relationship Id="rId{n}" Type="{DOC_REL}/worksheet" Target="worksheets/sheet{n}.xml"/>"#
        ));
        let mut rows: std::collections::BTreeMap<u32, String> = std::collections::BTreeMap::new();
        for (_, cell, text) in cells.iter().filter(|(s, _, _)| s == name) {
            let row: u32 = cell
                .trim_start_matches(|c: char| c.is_ascii_alphabetic())
                .parse()
                .unwrap_or(1);
            rows.entry(row).or_default().push_str(&format!(
                r#"<c r="{cell}" t="inlineStr"><is><t>{}</t></is></c>"#,
                xml_escape(text)
            ));
        }
        let data: String = rows
            .iter()
            .map(|(r, c)| format!(r#"<row r="{r}">{c}</row>"#))
            .collect();
        parts.push((
            format!("xl/worksheets/sheet{n}.xml"),
            format!(r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="{ns}"><sheetData>{data}</sheetData></worksheet>"#),
        ));
        overrides.push((
            format!("/xl/worksheets/sheet{n}.xml"),
            "application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml",
        ));
    }
    let wb = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="{ns}" xmlns:r="{DOC_REL}"><sheets>{sheet_list}</sheets></workbook>"#
    );
    let wb_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="{RELS_NS}">{rels}</Relationships>"#
    );
    let ct = content_types(&overrides);
    let rr = root_rels("xl/workbook.xml");
    let mut entries: Vec<(&str, &[u8])> = vec![
        ("[Content_Types].xml", ct.as_bytes()),
        ("_rels/.rels", rr.as_bytes()),
        ("xl/workbook.xml", wb.as_bytes()),
        ("xl/_rels/workbook.xml.rels", wb_rels.as_bytes()),
    ];
    entries.extend(parts.iter().map(|(n, x)| (n.as_str(), x.as_bytes())));
    zip(&entries)
}

/// An EPUB 3 with one XHTML chapter per entry.
#[must_use]
pub fn epub(chapters: &[&str]) -> Vec<u8> {
    let container = r#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;
    let mut manifest = String::new();
    let mut spine = String::new();
    let mut docs = Vec::new();
    for (i, text) in chapters.iter().enumerate() {
        let n = i + 1;
        manifest.push_str(&format!(
            r#"<item id="c{n}" href="ch{n}.xhtml" media-type="application/xhtml+xml"/>"#
        ));
        spine.push_str(&format!(r#"<itemref idref="c{n}"/>"#));
        let paras: String = text
            .lines()
            .map(|l| format!("<p>{}</p>", xml_escape(l)))
            .collect();
        docs.push((
            format!("OEBPS/ch{n}.xhtml"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml"><head><title>c{n}</title></head><body>{paras}</body></html>"#
            ),
        ));
    }
    let opf = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="id">x</dc:identifier><dc:title>Book</dc:title><dc:language>en</dc:language></metadata><manifest>{manifest}</manifest><spine>{spine}</spine></package>"#
    );
    let mut entries: Vec<(&str, &[u8])> = vec![
        ("mimetype", b"application/epub+zip"),
        ("META-INF/container.xml", container.as_bytes()),
        ("OEBPS/content.opf", opf.as_bytes()),
    ];
    entries.extend(docs.iter().map(|(n, x)| (n.as_str(), x.as_bytes())));
    zip(&entries)
}

/// An RFC 5322 message.
#[must_use]
pub fn eml(subject: &str, body: &str) -> String {
    format!(
        "From: Ada <ada@example.com>\r\nTo: bob@example.com\r\nSubject: {subject}\r\nDate: Mon, 1 Jan 2024 10:00:00 +0000\r\nMessage-ID: <{}@example.com>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n",
        crc32(subject.as_bytes())
    )
}

/// A Unix mailbox of `(subject, body)` messages.
#[must_use]
pub fn mbox(messages: &[(&str, &str)]) -> String {
    messages
        .iter()
        .map(|(s, b)| {
            format!(
                "From ada@example.com Mon Jan  1 10:00:00 2024\n{}\n",
                eml(s, b).replace("\r\n", "\n")
            )
        })
        .collect()
}

/// A Jupyter notebook (nbformat 4) of code cells `(source, stream output)`.
#[must_use]
pub fn ipynb(cells: &[(&str, &str)]) -> String {
    let cells: Vec<serde_json::Value> = cells
        .iter()
        .map(|(src, out)| {
            serde_json::json!({
                "cell_type": "code", "metadata": {}, "execution_count": 1, "source": src,
                "outputs": [{"output_type": "stream", "name": "stdout", "text": out}],
            })
        })
        .collect();
    serde_json::json!({"cells": cells, "metadata": {}, "nbformat": 4, "nbformat_minor": 5})
        .to_string()
}

/// The document corpus `grep` tests search: every core format once, the word `needle` at a known spot
/// in each, and `bundle.zip!inner/docs.tar.gz!deep/report.pdf` holding it on page 2.
pub fn corpus(dir: &Path) -> std::io::Result<()> {
    let report = pdf(&[
        "Quarterly report\nnothing here",
        "Results\nthe needle is on page two",
    ]);
    let tgz = gzip(&tar(&[
        ("deep/report.pdf", &report),
        ("deep/notes.txt", b"plain\nneedle in a tar\n"),
    ]));
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("readme.txt", b"intro\nplain needle line\n".to_vec()),
        ("report.pdf", report.clone()),
        (
            "memo.docx",
            docx(&["Memo", "Second paragraph", "a needle in Word"]),
        ),
        (
            "deck.pptx",
            pptx(&[
                "Title slide",
                "Agenda\nnothing",
                "Findings\nneedle on slide three",
            ]),
        ),
        (
            "book.epub",
            epub(&["Chapter one text", "Chapter two\nthe needle chapter"]),
        ),
        (
            "note.eml",
            eml("Launch", "Hello,\nthe needle ships today.").into_bytes(),
        ),
        (
            "inbox.mbox",
            mbox(&[("First", "nothing to see"), ("Second", "a needle in mail")]).into_bytes(),
        ),
        (
            "analysis.ipynb",
            ipynb(&[("x = 1", "1"), ("print('needle')", "needle")]).into_bytes(),
        ),
        (
            "bundle.zip",
            zip(&[
                ("inner/docs.tar.gz", &tgz),
                ("inner/readme.md", b"no match\n"),
            ]),
        ),
    ];
    for (name, bytes) in files {
        std::fs::write(dir.join(name), bytes)?;
    }
    Ok(())
}
