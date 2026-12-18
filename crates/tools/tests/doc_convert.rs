//! Integration tests for document and email conversion (`tools::doc`,
//! `tools::fs::text_of`, and `tools::fs::ReadFile`).

use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use tools::doc::{
    DocError, EmailKind, Format, Kind, MAX_BYTES, MAX_INLINE_MARKDOWN, convert_any, detect,
    extensions, to_markdown_with_images,
};

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/doc")
        .join(name)
}

/// Valid 1×1 PNG bytes.
fn tiny_png() -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
        .unwrap()
}

/// Build a valid single-page PDF 1.4 carrying `text` with an accurate xref table.
fn build_minimal_pdf(text: &str) -> Vec<u8> {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)");
    let stream = format!("BT /F1 12 Tf 72 720 Td ({escaped}) Tj ET\n");
    let objects = vec![
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_owned(),
        "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_owned(),
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>\nendobj\n".to_owned(),
        format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
            stream.len(),
            stream
        ),
        "5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_owned(),
    ];

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for obj in &objects {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj.as_bytes());
    }
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

/// Build an uncompressed (store-only) ZIP archive with accurate CRC-32 values.
fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    let mut out = Vec::new();
    let mut central = Vec::new();
    for &(name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let len = data.len() as u32;
        let name_bytes = name.as_bytes();
        let name_len = name_bytes.len() as u16;

        // Local file header
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes()); // flags
        central.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk number
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    let count = entries.len() as u16;
    out.extend_from_slice(&central);

    // End of central directory record
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Build a minimal valid `.docx` containing a paragraph and an embedded PNG image.
fn build_minimal_docx_with_image() -> Vec<u8> {
    let png = tiny_png();
    let content_types = br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="png" ContentType="image/png"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdImg1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/chart.png"/>
</Relationships>"#;
    let document_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
  <w:body>
    <w:p><w:r><w:t>Hello from DOCX with embedded chart.</w:t></w:r></w:p>
    <w:p>
      <w:r>
        <w:drawing>
          <wp:inline>
            <wp:docPr id="1" name="Chart" descr="Quarterly Revenue Chart"/>
            <a:graphic>
              <a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
                <pic:pic>
                  <pic:blipFill><a:blip r:embed="rIdImg1"/></pic:blipFill>
                </pic:pic>
              </a:graphicData>
            </a:graphic>
          </wp:inline>
        </w:drawing>
      </w:r>
    </w:p>
  </w:body>
</w:document>"#;

    build_stored_zip(&[
        ("[Content_Types].xml", content_types),
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/document.xml", document_xml),
        ("word/media/chart.png", &png),
    ])
}

/// Build an OLE2 compound file mimicking an encrypted OOXML Office document.
fn build_encrypted_ooxml() -> Vec<u8> {
    let mut ole = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    ole.create_stream("EncryptionInfo")
        .unwrap()
        .write_all(&[0x04, 0x00, 0x04, 0x00, 0x40, 0x00, 0x00, 0x00])
        .unwrap();
    ole.create_stream("EncryptedPackage")
        .unwrap()
        .write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x01, 0x02, 0x03])
        .unwrap();
    ole.into_inner().into_inner()
}

fn utf16le_bytes(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// Build a synthesized Outlook `.msg` CFB container with Unicode MAPI streams,
/// FILETIME submit date, HTML body, and both an image and a convertible attachment.
fn build_synthesized_msg_unicode() -> Vec<u8> {
    let mut ole = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();

    // __properties_version1.0: 32-byte header + one 16-byte PR_CLIENT_SUBMIT_TIME (0x0039, 0x0040)
    // 2026-01-20T12:00:00Z = 1768910400 unix secs
    let filetime: u64 = 116_444_736_000_000_000 + 1_768_910_400u64 * 10_000_000;
    let mut props = vec![0u8; 32];
    props.extend_from_slice(&0x0040u16.to_le_bytes()); // PtypTime
    props.extend_from_slice(&0x0039u16.to_le_bytes()); // PR_CLIENT_SUBMIT_TIME
    props.extend_from_slice(&0u32.to_le_bytes()); // flags
    props.extend_from_slice(&filetime.to_le_bytes());
    ole.create_stream("__properties_version1.0")
        .unwrap()
        .write_all(&props)
        .unwrap();

    ole.create_stream("__substg1.0_0037001F")
        .unwrap()
        .write_all(&utf16le_bytes("Outlook Project Update"))
        .unwrap();
    ole.create_stream("__substg1.0_0C1A001F")
        .unwrap()
        .write_all(&utf16le_bytes("Dana Manager"))
        .unwrap();
    ole.create_stream("__substg1.0_0C1F001F")
        .unwrap()
        .write_all(&utf16le_bytes("dana@example.com"))
        .unwrap();
    ole.create_stream("__substg1.0_0E04001F")
        .unwrap()
        .write_all(&utf16le_bytes("Evan Engineer"))
        .unwrap();
    ole.create_stream("__substg1.0_0E03001F")
        .unwrap()
        .write_all(&utf16le_bytes("Frank Lead"))
        .unwrap();
    ole.create_stream("__substg1.0_1000001F")
        .unwrap()
        .write_all(&utf16le_bytes("Plain body fallback"))
        .unwrap();
    ole.create_stream("__substg1.0_10130102")
        .unwrap()
        .write_all(b"<html><body><p>Ship <strong>v2.0</strong> on Friday!</p></body></html>")
        .unwrap();

    // Attachment 0: RTF document
    ole.create_storage("__attach_version1.0_#00000000").unwrap();
    ole.create_stream("/__attach_version1.0_#00000000/__substg1.0_3707001F")
        .unwrap()
        .write_all(&utf16le_bytes("summary.rtf"))
        .unwrap();
    ole.create_stream("/__attach_version1.0_#00000000/__substg1.0_37010102")
        .unwrap()
        .write_all(br"{\rtf1\ansi Release checklist complete.}")
        .unwrap();

    // Attachment 1: PNG image
    ole.create_storage("__attach_version1.0_#00000001").unwrap();
    ole.create_stream("/__attach_version1.0_#00000001/__substg1.0_3707001F")
        .unwrap()
        .write_all(&utf16le_bytes("badge.png"))
        .unwrap();
    ole.create_stream("/__attach_version1.0_#00000001/__substg1.0_37010102")
        .unwrap()
        .write_all(&tiny_png())
        .unwrap();

    ole.into_inner().into_inner()
}

/// Build a synthesized Outlook `.msg` CFB container using `001E` ANSI streams.
fn build_synthesized_msg_ansi() -> Vec<u8> {
    let mut ole = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    ole.create_stream("__substg1.0_0037001E")
        .unwrap()
        .write_all(b"ANSI Subject Line\0")
        .unwrap();
    ole.create_stream("__substg1.0_0C1A001E")
        .unwrap()
        .write_all(b"Legacy Sender\0")
        .unwrap();
    ole.create_stream("__substg1.0_0C1F001E")
        .unwrap()
        .write_all(b"legacy@example.com\0")
        .unwrap();
    ole.create_stream("__substg1.0_0E04001E")
        .unwrap()
        .write_all(b"recipient@example.com\0")
        .unwrap();
    ole.create_stream("__substg1.0_1000001E")
        .unwrap()
        .write_all(b"Hello from an ANSI MAPI body.\0")
        .unwrap();
    ole.into_inner().into_inner()
}

#[test]
fn constants_and_extensions_match_contract() {
    assert_eq!(MAX_BYTES, 32 * 1024 * 1024);
    assert_eq!(MAX_INLINE_MARKDOWN, 64 * 1024);

    let exts = extensions();
    for expected in [
        "docx", "doc", "xlsx", "xlsm", "xlsb", "xls", "pptx", "pptm", "ppsx", "ppsm", "ppt", "pps",
        "pot", "odt", "ods", "odp", "rtf", "epub", "pdf", "eml", "mbox", "msg",
    ] {
        assert!(exts.contains(&expected), "missing extension: {expected}");
    }
    assert!(!exts.contains(&"csv"), "csv must stay plain text");
}

#[test]
fn detect_sniffs_content_and_respects_fallbacks() {
    assert_eq!(detect(b"plain text\n", None), None);
    assert_eq!(detect(b"a,b\n1,2\n", Some(Path::new("table.csv"))), None);
    assert_eq!(
        detect(
            b"From: alice@example.com\nSubject: Note\n\nBody",
            Some(Path::new("notes.txt"))
        ),
        None,
        ".txt files must not be hijacked as email"
    );

    let eml = std::fs::read(fixture_path("sample.eml")).unwrap();
    assert_eq!(detect(&eml, None), Some(Kind::Email(EmailKind::Eml)));
    assert_eq!(
        detect(&eml, Some(Path::new("sample.eml"))),
        Some(Kind::Email(EmailKind::Eml))
    );

    let mbox = std::fs::read(fixture_path("three.mbox")).unwrap();
    assert_eq!(detect(&mbox, None), Some(Kind::Email(EmailKind::Mbox)));
    assert_eq!(
        detect(&mbox, Some(Path::new("three.mbox"))),
        Some(Kind::Email(EmailKind::Mbox))
    );

    let msg = build_synthesized_msg_unicode();
    assert_eq!(detect(&msg, None), Some(Kind::Email(EmailKind::Msg)));
    assert_eq!(
        detect(&msg, Some(Path::new("mail.msg"))),
        Some(Kind::Email(EmailKind::Msg))
    );

    let enc = build_encrypted_ooxml();
    assert_eq!(detect(&enc, None), Some(Kind::Doc(Format::Docx)));
    assert_eq!(
        detect(&enc, Some(Path::new("budget.xlsx"))),
        Some(Kind::Doc(Format::Excel))
    );
}

#[tokio::test]
async fn eml_fixture_converts_html_inline_image_and_attachments() {
    let eml = std::fs::read(fixture_path("sample.eml")).unwrap();
    let converted = convert_any(eml, Kind::Email(EmailKind::Eml)).await.unwrap();

    assert!(
        converted.markdown.contains("## Q1 Architecture Review"),
        "{}",
        converted.markdown
    );
    assert!(
        converted
            .markdown
            .contains("| From | Alice Example <alice@example.com> |"),
        "{}",
        converted.markdown
    );
    assert!(
        converted
            .markdown
            .contains("| To | Bob Example <bob@example.com> |"),
        "{}",
        converted.markdown
    );
    assert!(
        converted
            .markdown
            .contains("| Cc | Carol Example <carol@example.com> |"),
        "{}",
        converted.markdown
    );
    assert!(
        converted
            .markdown
            .contains("| Message-ID | <sample-001@example.com> |"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("architecture diagram"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("theuth-image:0"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("### Attachments"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("notes.rtf"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("#### notes.rtf"),
        "{}",
        converted.markdown
    );
    assert!(
        converted
            .markdown
            .contains("Review notes from RTF attachment."),
        "{}",
        converted.markdown
    );
    assert_eq!(converted.images.len(), 1);
    assert_eq!(converted.images[0].name, "diagram.png");
    assert_eq!(converted.images[0].mime, "image/png");
    assert_eq!(converted.images[0].bytes, tiny_png());
}

#[tokio::test]
async fn eml_with_pdf_and_docx_attachments_and_cached_images() {
    let pdf = build_minimal_pdf("Quarterly Revenue Summary 2026");
    let docx = build_minimal_docx_with_image();
    let b64 = base64::engine::general_purpose::STANDARD;
    let eml = format!(
        "From: sender@example.com\r\n\
         To: receiver@example.com\r\n\
         Subject: Reports Attached\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"mix\"\r\n\
         \r\n\
         --mix\r\n\
         Content-Type: text/plain\r\n\
         \r\n\
         Attached are the PDF and DOCX reports.\r\n\
         --mix\r\n\
         Content-Type: application/pdf; name=\"report.pdf\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=\"report.pdf\"\r\n\
         \r\n\
         {}\r\n\
         --mix\r\n\
         Content-Type: application/vnd.openxmlformats-officedocument.wordprocessingml.document; name=\"brief.docx\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=\"brief.docx\"\r\n\
         \r\n\
         {}\r\n\
         --mix--\r\n",
        b64.encode(&pdf),
        b64.encode(&docx),
    );

    let converted = convert_any(eml.as_bytes().to_vec(), Kind::Email(EmailKind::Eml))
        .await
        .unwrap();
    assert!(
        converted.markdown.contains("## Reports Attached"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("#### report.pdf"),
        "{}",
        converted.markdown
    );
    assert!(
        converted
            .markdown
            .contains("Quarterly Revenue Summary 2026"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("#### brief.docx"),
        "{}",
        converted.markdown
    );
    assert!(
        converted
            .markdown
            .contains("Hello from DOCX with embedded chart."),
        "{}",
        converted.markdown
    );
    assert_eq!(converted.images.len(), 1);
    assert_eq!(converted.images[0].name, "chart.png");
    assert!(
        converted.markdown.contains("(theuth-image:0)"),
        "{}",
        converted.markdown
    );

    let tmp = tempfile::tempdir().unwrap();
    let md_with_paths =
        to_markdown_with_images(eml.into_bytes(), Kind::Email(EmailKind::Eml), tmp.path())
            .await
            .unwrap();
    assert!(!md_with_paths.contains("theuth-image:0"), "{md_with_paths}");
    let expected_prefix = tmp.path().join("doc-images").to_string_lossy().into_owned();
    assert!(md_with_paths.contains(&expected_prefix), "{md_with_paths}");
    assert!(md_with_paths.contains("chart.png"), "{md_with_paths}");
}

#[tokio::test]
async fn nested_rfc822_recurses_and_caps_depth() {
    let nested = std::fs::read(fixture_path("nested.eml")).unwrap();
    let converted = convert_any(nested, Kind::Email(EmailKind::Eml))
        .await
        .unwrap();
    assert!(
        converted.markdown.contains("## Fwd: Budget Approval"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("#### original.eml"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("## Budget Approval"),
        "{}",
        converted.markdown
    );
    assert!(
        converted
            .markdown
            .contains("The Q1 budget of $50k is approved."),
        "{}",
        converted.markdown
    );

    // 5 levels of nested message/rfc822 must hit the depth <= 3 cap gracefully.
    let mut msg = "From: deep@example.com\r\nSubject: Level 5\r\n\r\nDeepest body\r\n".to_owned();
    for lvl in (0..5).rev() {
        let b = format!("b{lvl}");
        msg = format!(
            "From: l{lvl}@example.com\r\nSubject: Level {lvl}\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"{b}\"\r\n\r\n--{b}\r\nContent-Type: text/plain\r\n\r\nBody {lvl}\r\n--{b}\r\nContent-Type: message/rfc822; name=\"level{next}.eml\"\r\n\r\n{msg}\r\n--{b}--\r\n",
            next = lvl + 1
        );
    }
    let deep = convert_any(msg.into_bytes(), Kind::Email(EmailKind::Eml))
        .await
        .unwrap();
    assert!(deep.markdown.contains("## Level 0"), "{}", deep.markdown);
    assert!(deep.markdown.contains("## Level 3"), "{}", deep.markdown);
    assert!(!deep.markdown.contains("Deepest body"), "{}", deep.markdown);
    assert!(
        deep.markdown.contains("maximum recursion depth reached"),
        "{}",
        deep.markdown
    );
}

#[tokio::test]
async fn mbox_fixture_and_500_message_cap() {
    let mbox = std::fs::read(fixture_path("three.mbox")).unwrap();
    let converted = convert_any(mbox, Kind::Email(EmailKind::Mbox))
        .await
        .unwrap();
    assert!(
        converted.markdown.contains("## First Mailbox Message"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("From the archive desk"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("\n---\n"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("## Second Mailbox Message"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("*message two*"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("## Third Mailbox Message"),
        "{}",
        converted.markdown
    );

    // Build a 505-message mbox and verify the 500-message cap.
    let mut big_mbox = String::new();
    for i in 1..=505 {
        big_mbox.push_str(&format!(
            "From u{i}@example.com Mon Jan 12 08:00:00 2026\nFrom: u{i}@example.com\nSubject: Msg {i}\n\nBody {i}\n\n"
        ));
    }
    let big = convert_any(big_mbox.into_bytes(), Kind::Email(EmailKind::Mbox))
        .await
        .unwrap();
    assert!(big.markdown.contains("## Msg 1\n"));
    assert!(big.markdown.contains("## Msg 500\n"));
    assert!(!big.markdown.contains("## Msg 501\n"));
    assert!(
        big.markdown.contains("5 more messages not shown"),
        "{}",
        big.markdown
    );
}

#[tokio::test]
async fn synthesized_msg_unicode_ansi_and_invalid_cfb() {
    let msg = build_synthesized_msg_unicode();
    let converted = convert_any(msg, Kind::Email(EmailKind::Msg)).await.unwrap();
    assert!(
        converted.markdown.contains("## Outlook Project Update"),
        "{}",
        converted.markdown
    );
    assert!(
        converted
            .markdown
            .contains("| From | Dana Manager <dana@example.com> |"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("| To | Evan Engineer |"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("| Cc | Frank Lead |"),
        "{}",
        converted.markdown
    );
    assert!(
        converted
            .markdown
            .contains("| Date | 2026-01-20T12:00:00+00:00 |"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("**v2.0**"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("### Attachments"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("#### summary.rtf"),
        "{}",
        converted.markdown
    );
    assert!(
        converted.markdown.contains("Release checklist complete."),
        "{}",
        converted.markdown
    );
    assert_eq!(converted.images.len(), 1);
    assert_eq!(converted.images[0].name, "badge.png");
    assert!(
        converted.markdown.contains("![badge.png](theuth-image:0)"),
        "{}",
        converted.markdown
    );

    let ansi = build_synthesized_msg_ansi();
    let ansi_conv = convert_any(ansi, Kind::Email(EmailKind::Msg))
        .await
        .unwrap();
    assert!(
        ansi_conv.markdown.contains("## ANSI Subject Line"),
        "{}",
        ansi_conv.markdown
    );
    assert!(
        ansi_conv
            .markdown
            .contains("Legacy Sender <legacy@example.com>"),
        "{}",
        ansi_conv.markdown
    );
    assert!(
        ansi_conv.markdown.contains("Hello from an ANSI MAPI body."),
        "{}",
        ansi_conv.markdown
    );

    // Invalid binary with `.msg` kind must fail cleanly, never dump binary.
    let err = convert_any(vec![0xFF, 0x00, 0xFE, 0x01], Kind::Email(EmailKind::Msg))
        .await
        .unwrap_err();
    assert!(matches!(err, DocError::Failed(_)), "{err:?}");
}

#[tokio::test]
async fn encrypted_ooxml_and_too_large_errors() {
    let enc = build_encrypted_ooxml();
    let kind = detect(&enc, Some(Path::new("secret.docx"))).unwrap();
    let err = convert_any(enc.clone(), kind).await.unwrap_err();
    assert!(matches!(err, DocError::Encrypted), "{err:?}");
    assert_eq!(
        err.to_string(),
        "document is password-protected (encrypted); theuth cannot read it"
    );

    // fs::text_of must also return the clear encrypted error, never lossy UTF-8.
    let fs_err = tools::fs::text_of(enc, "secret.docx").await.unwrap_err();
    assert!(
        fs_err
            .to_string()
            .contains("password-protected (encrypted)"),
        "{fs_err}"
    );

    // Exceeding MAX_BYTES (32 MiB) returns DocError::TooLarge.
    let huge = vec![b'a'; MAX_BYTES + 1];
    let size_err = convert_any(huge, Kind::Email(EmailKind::Eml))
        .await
        .unwrap_err();
    assert!(
        matches!(
            size_err,
            DocError::TooLarge {
                bytes,
                max
            } if bytes == MAX_BYTES + 1 && max == MAX_BYTES
        ),
        "{size_err:?}"
    );
}

#[tokio::test]
async fn docx_image_extraction_and_to_markdown_with_images_saves_files() {
    let docx = build_minimal_docx_with_image();
    let kind = detect(&docx, Some(Path::new("deck.docx"))).unwrap();
    assert_eq!(kind, Kind::Doc(Format::Docx));

    let converted = convert_any(docx.clone(), kind).await.unwrap();
    assert!(
        converted
            .markdown
            .contains("Hello from DOCX with embedded chart."),
        "{}",
        converted.markdown
    );
    assert_eq!(converted.images.len(), 1);
    assert_eq!(converted.images[0].name, "chart.png");
    assert_eq!(converted.images[0].mime, "image/png");
    assert_eq!(converted.images[0].bytes, tiny_png());
    assert!(
        converted
            .markdown
            .contains("![Quarterly Revenue Chart](theuth-image:0)"),
        "{}",
        converted.markdown
    );

    let tmp = tempfile::tempdir().unwrap();
    let rendered = to_markdown_with_images(docx, kind, tmp.path())
        .await
        .unwrap();
    assert!(!rendered.contains("theuth-image:0"), "{rendered}");
    let start = rendered
        .find("![Quarterly Revenue Chart](")
        .expect("image markdown missing")
        + "![Quarterly Revenue Chart](".len();
    let end = rendered[start..].find(')').expect("closing paren missing") + start;
    let saved_path = Path::new(&rendered[start..end]);
    assert!(saved_path.is_absolute(), "{}", saved_path.display());
    assert!(
        saved_path.starts_with(tmp.path().join("doc-images")),
        "{}",
        saved_path.display()
    );
    assert_eq!(std::fs::read(saved_path).unwrap(), tiny_png());
}

#[tokio::test]
async fn read_file_renders_email_and_rejects_encrypted_docx() {
    use tools::{
        SessionResources, Tool, ToolCx,
        fs::{ReadFile, ReadFileArgs},
    };

    let tmp = tempfile::tempdir().unwrap();
    let eml_dst = tmp.path().join("sample.eml");
    std::fs::copy(fixture_path("sample.eml"), &eml_dst).unwrap();

    let enc_dst = tmp.path().join("locked.docx");
    std::fs::write(&enc_dst, build_encrypted_ooxml()).unwrap();

    let cx = ToolCx {
        session: runtime::SessionId::new(),
        call_id: "test-call".into(),
        quiet: false,
        resources: SessionResources::durable_arc(tmp.path()),
        cancel: tools::CancellationToken::new(),
        promote_after: None,
    };

    let out = ReadFile
        .call(
            ReadFileArgs {
                path: eml_dst.clone(),
                offset: None,
                limit: None,
                tail: None,
                ranges: None,
                numbers: false,
                outline: false,
            },
            cx.clone(),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("Eml rendered as Markdown"),
        "{}",
        out.content
    );
    assert!(
        out.content.contains("## Q1 Architecture Review"),
        "{}",
        out.content
    );
    assert!(!out.content.contains("theuth-image:0"), "{}", out.content);
    assert!(
        out.content
            .contains(&tmp.path().join("doc-images").to_string_lossy().into_owned()),
        "{}",
        out.content
    );

    let err = ReadFile
        .call(
            ReadFileArgs {
                path: enc_dst,
                offset: None,
                limit: None,
                tail: None,
                ranges: None,
                numbers: false,
                outline: false,
            },
            cx.clone(),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("password-protected (encrypted)"),
        "{err}"
    );

    let msg_dst = tmp.path().join("update.msg");
    std::fs::write(&msg_dst, build_synthesized_msg_unicode()).unwrap();
    let msg_out = ReadFile
        .call(
            ReadFileArgs {
                path: msg_dst,
                offset: None,
                limit: None,
                tail: None,
                ranges: None,
                numbers: false,
                outline: false,
            },
            cx,
        )
        .await
        .unwrap();
    assert!(!msg_out.is_error, "{}", msg_out.content);
    assert!(
        msg_out.content.contains("Msg rendered as Markdown"),
        "{}",
        msg_out.content
    );
    assert!(
        msg_out.content.contains("## Outlook Project Update"),
        "{}",
        msg_out.content
    );
    assert!(
        msg_out.content.contains("Release checklist complete."),
        "{}",
        msg_out.content
    );
}

#[tokio::test]
async fn encrypted_odf_and_encrypted_email_attachment_report_clear_errors() {
    let manifest = br#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0">
  <manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.text"/>
  <manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml">
    <manifest:encryption-data manifest:checksum-type="SHA1/1K" manifest:checksum="abc"/>
  </manifest:file-entry>
</manifest:manifest>"#;
    let enc_odt = build_stored_zip(&[
        ("mimetype", b"application/vnd.oasis.opendocument.text"),
        ("META-INF/manifest.xml", manifest),
        ("content.xml", b"\x00\x01\x02encrypted"),
    ]);
    let kind = detect(&enc_odt, Some(Path::new("locked.odt"))).unwrap();
    assert_eq!(kind, Kind::Doc(Format::Odt));
    let err = convert_any(enc_odt, kind).await.unwrap_err();
    assert!(matches!(err, DocError::Encrypted), "{err:?}");

    // An email with an encrypted `.docx` attachment keeps rendering the email
    // and reports the clear encryption error under that attachment heading.
    let enc_docx = build_encrypted_ooxml();
    let b64 = base64::engine::general_purpose::STANDARD.encode(&enc_docx);
    let eml = format!(
        "From: alice@example.com\r\n\
         To: bob@example.com\r\n\
         Subject: Locked Attachment\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"enc\"\r\n\
         \r\n\
         --enc\r\n\
         Content-Type: text/plain\r\n\
         \r\n\
         Please unlock the attached file.\r\n\
         --enc\r\n\
         Content-Type: application/vnd.openxmlformats-officedocument.wordprocessingml.document; name=\"secret.docx\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=\"secret.docx\"\r\n\
         \r\n\
         {b64}\r\n\
         --enc--\r\n"
    );
    let conv = convert_any(eml.into_bytes(), Kind::Email(EmailKind::Eml))
        .await
        .unwrap();
    assert!(
        conv.markdown.contains("Please unlock the attached file."),
        "{}",
        conv.markdown
    );
    assert!(
        conv.markdown.contains("#### secret.docx"),
        "{}",
        conv.markdown
    );
    assert!(
        conv.markdown.contains("password-protected (encrypted)"),
        "{}",
        conv.markdown
    );
}

#[tokio::test]
async fn binary_and_headerless_eml_and_mbox_are_rejected() {
    // Headerless text with blank line must be rejected as `.eml`.
    let headerless = b"just some plain text\n\nwith a blank line\n".to_vec();
    let err = convert_any(headerless.clone(), Kind::Email(EmailKind::Eml))
        .await
        .unwrap_err();
    assert!(matches!(err, DocError::Failed(_)), "{err:?}");

    // Arbitrary binary with blank line and NUL bytes must be rejected as `.eml` and `.mbox` fallback.
    let binary = b"\x89PNG\r\n\x1a\n\r\n\r\n\x00\x01\x02\xFF\xFE\xFD\xFC".to_vec();
    let err = convert_any(binary.clone(), Kind::Email(EmailKind::Eml))
        .await
        .unwrap_err();
    assert!(matches!(err, DocError::Failed(_)), "{err:?}");
    let err = convert_any(binary, Kind::Email(EmailKind::Mbox))
        .await
        .unwrap_err();
    assert!(matches!(err, DocError::Failed(_)), "{err:?}");

    // Headered message with binary garbage body must be rejected as `.eml`.
    let fake_hdr_binary =
        b"From: a@example.com\r\nSubject: Fake\r\n\r\n\xFF\xFE\xFD\xFC\x01\x02\x03\x04\xFF\xFE"
            .to_vec();
    let err = convert_any(fake_hdr_binary, Kind::Email(EmailKind::Eml))
        .await
        .unwrap_err();
    assert!(matches!(err, DocError::Failed(_)), "{err:?}");

    // In `.mbox`, a corrupt/headerless/binary message becomes `## (Unparseable Message)` while
    // surrounding valid messages still render cleanly.
    let mut mbox = Vec::new();
    mbox.extend_from_slice(
        b"From a@example.com Mon Jan 12 08:00:00 2026\nFrom: a@example.com\nSubject: Good One\n\nHello!\n\n",
    );
    mbox.extend_from_slice(b"From bad@example.com Mon Jan 12 08:01:00 2026\n");
    mbox.extend_from_slice(b"\x00\x01\x02\xFF\xFE\n\n\xDE\xAD\xBE\xEF\n\n");
    mbox.extend_from_slice(
        b"From b@example.com Mon Jan 12 08:02:00 2026\nFrom: b@example.com\nSubject: Good Two\n\nWorld!\n",
    );
    let conv = convert_any(mbox, Kind::Email(EmailKind::Mbox))
        .await
        .unwrap();
    assert!(conv.markdown.contains("## Good One"), "{}", conv.markdown);
    assert!(
        conv.markdown.contains("## (Unparseable Message)"),
        "{}",
        conv.markdown
    );
    assert!(conv.markdown.contains("## Good Two"), "{}", conv.markdown);
    assert!(!conv.markdown.contains('\u{FFFD}'), "{}", conv.markdown);
    assert!(!conv.markdown.contains('\0'), "{}", conv.markdown);
}

#[tokio::test]
async fn msg_attachment_cap_and_embedded_msg_depth_cap() {
    // 1. Attachment count cap: 205 attachments -> first 200 shown + `*5 attachments not shown*`.
    let mut ole = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    ole.create_stream("__substg1.0_0037001F")
        .unwrap()
        .write_all(&utf16le_bytes("Many Attachments"))
        .unwrap();
    ole.create_stream("__substg1.0_1000001F")
        .unwrap()
        .write_all(&utf16le_bytes("See attached."))
        .unwrap();
    for i in 0..205u32 {
        let dir = format!("__attach_version1.0_#{i:08X}");
        ole.create_storage(&dir).unwrap();
        ole.create_stream(format!("/{dir}/__substg1.0_3707001F"))
            .unwrap()
            .write_all(&utf16le_bytes(&format!("item-{i:03}.txt")))
            .unwrap();
        ole.create_stream(format!("/{dir}/__substg1.0_37010102"))
            .unwrap()
            .write_all(b"hi")
            .unwrap();
    }
    let many_msg = ole.into_inner().into_inner();
    let conv = convert_any(many_msg, Kind::Email(EmailKind::Msg))
        .await
        .unwrap();
    assert!(conv.markdown.contains("item-000.txt"), "{}", conv.markdown);
    assert!(conv.markdown.contains("item-199.txt"), "{}", conv.markdown);
    assert!(!conv.markdown.contains("item-200.txt"), "{}", conv.markdown);
    assert!(
        conv.markdown.contains("*5 attachments not shown*"),
        "{}",
        conv.markdown
    );

    // 2. Embedded `.msg` recursion depth cap (`__substg1.0_3701000D`): 5 levels deep.
    let mut nested_ole = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    let mut prefix = String::new();
    for lvl in 0..=5usize {
        let base = if prefix.is_empty() {
            "/".to_owned()
        } else {
            format!("{prefix}/")
        };
        nested_ole
            .create_stream(format!("{base}__substg1.0_0037001F"))
            .unwrap()
            .write_all(&utf16le_bytes(&format!("Embedded Level {lvl}")))
            .unwrap();
        nested_ole
            .create_stream(format!("{base}__substg1.0_1000001F"))
            .unwrap()
            .write_all(&utf16le_bytes(&format!("MsgBody {lvl}")))
            .unwrap();
        if lvl < 5 {
            let att_dir = format!("{base}__attach_version1.0_#00000000");
            nested_ole.create_storage(&att_dir).unwrap();
            nested_ole
                .create_stream(format!("{att_dir}/__substg1.0_3707001F"))
                .unwrap()
                .write_all(&utf16le_bytes(&format!("nested-{}.msg", lvl + 1)))
                .unwrap();
            let emb = format!("{att_dir}/__substg1.0_3701000D");
            nested_ole.create_storage(&emb).unwrap();
            prefix = emb;
        }
    }
    let nested_bytes = nested_ole.into_inner().into_inner();
    let deep = convert_any(nested_bytes, Kind::Email(EmailKind::Msg))
        .await
        .unwrap();
    assert!(
        deep.markdown.contains("## Embedded Level 0"),
        "{}",
        deep.markdown
    );
    assert!(
        deep.markdown.contains("## Embedded Level 3"),
        "{}",
        deep.markdown
    );
    assert!(!deep.markdown.contains("MsgBody 4"), "{}", deep.markdown);
    assert!(!deep.markdown.contains("MsgBody 5"), "{}", deep.markdown);
    assert!(
        deep.markdown.contains("maximum recursion depth reached"),
        "{}",
        deep.markdown
    );
}

#[tokio::test]
async fn read_file_rejects_oversized_docs_before_loading() {
    use tools::{
        SessionResources, Tool, ToolCx,
        fs::{ReadFile, ReadFileArgs},
    };

    let tmp = tempfile::tempdir().unwrap();
    let cx = ToolCx {
        session: runtime::SessionId::new(),
        call_id: "test-oversized".into(),
        quiet: false,
        resources: SessionResources::durable_arc(tmp.path()),
        cancel: tools::CancellationToken::new(),
        promote_after: None,
    };

    // 1. Oversized `.pdf` (sparse file > MAX_BYTES): rejected via stat without loading.
    let big_pdf = tmp.path().join("huge.pdf");
    {
        let f = std::fs::File::create(&big_pdf).unwrap();
        f.set_len((MAX_BYTES as u64) + 1024).unwrap();
    }
    let err = ReadFile
        .call(
            ReadFileArgs {
                path: big_pdf,
                offset: None,
                limit: None,
                tail: None,
                ranges: None,
                numbers: false,
                outline: false,
            },
            cx.clone(),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("exceeds the 32 MB"),
        "expected TooLarge error, got: {err}"
    );

    // 2. Oversized extensionless file starting with `%PDF-1.7`: rejected via 8 KiB peek.
    let big_extless = tmp.path().join("mystery_doc");
    {
        let mut f = std::fs::File::create(&big_extless).unwrap();
        f.write_all(b"%PDF-1.7\n").unwrap();
        f.set_len((MAX_BYTES as u64) + 2048).unwrap();
    }
    let err = ReadFile
        .call(
            ReadFileArgs {
                path: big_extless,
                offset: None,
                limit: None,
                tail: None,
                ranges: None,
                numbers: false,
                outline: false,
            },
            cx,
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("exceeds the 32 MB"),
        "expected TooLarge error for extensionless PDF, got: {err}"
    );
}
