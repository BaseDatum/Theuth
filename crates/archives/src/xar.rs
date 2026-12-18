//! XAR (`.xar`, flat macOS `.pkg`): a binary header, a zlib-compressed XML table of contents describing
//! nested `<file>` elements, and a heap of member bodies each encoded on its own.

use std::io::{self, Read, SeekFrom};

use flate2::read::ZlibDecoder;
use roxmltree::{Document, Node};

use crate::{Codec, Entry, EntryKind, Limits, ReadSeek, Step, Visitor};

/// Largest table of contents decoded.
const MAX_TOC: u64 = 64 << 20;
/// Deepest `<file>` nesting walked.
const MAX_DEPTH: usize = 64;

/// The fixed header.
struct Header {
    size: u64,
    toc_len: u64,
    checksum: u32,
}

/// The header and the decoded table of contents.
fn toc(src: &mut dyn ReadSeek) -> anyhow::Result<(Header, String)> {
    src.seek(SeekFrom::Start(0))?;
    let mut h = [0u8; 28];
    src.read_exact(&mut h)
        .map_err(|_| anyhow::anyhow!("xar: truncated header"))?;
    if &h[..4] != b"xar!" {
        anyhow::bail!("xar: bad magic");
    }
    let size = u64::from(u16::from_be_bytes([h[4], h[5]]));
    let toc_len = u64::from_be_bytes(h[8..16].try_into()?);
    let toc_unpacked = u64::from_be_bytes(h[16..24].try_into()?);
    let checksum = u32::from_be_bytes(h[24..28].try_into()?);
    if size < 28 {
        anyhow::bail!("xar: header size {size} too small");
    }
    if toc_unpacked > MAX_TOC {
        anyhow::bail!("xar: table of contents of {toc_unpacked} bytes is too large");
    }
    src.seek(SeekFrom::Start(size))?;
    let mut xml = Vec::new();
    ZlibDecoder::new((&mut *src).take(toc_len))
        .take(MAX_TOC + 1)
        .read_to_end(&mut xml)
        .map_err(|e| anyhow::anyhow!("xar: table of contents: {e}"))?;
    if xml.len() as u64 > MAX_TOC {
        anyhow::bail!("xar: table of contents is too large");
    }
    let xml = String::from_utf8(xml)
        .map_err(|_| anyhow::anyhow!("xar: table of contents is not UTF-8"))?;
    Ok((
        Header {
            size,
            toc_len,
            checksum,
        },
        xml,
    ))
}

fn parse(xml: &str) -> anyhow::Result<Document<'_>> {
    Document::parse(xml).map_err(|e| anyhow::anyhow!("xar: table of contents: {e}"))
}

/// The `<toc>` element.
fn toc_node<'a, 'i>(doc: &'a Document<'i>) -> anyhow::Result<Node<'a, 'i>> {
    let root = doc.root_element();
    let toc = if root.has_tag_name("toc") {
        Some(root)
    } else {
        child(root, "toc")
    };
    toc.ok_or_else(|| anyhow::anyhow!("xar: no <toc> element"))
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.has_tag_name(name))
}

fn text<'a>(n: Node<'a, '_>, name: &str) -> Option<&'a str> {
    child(n, name).and_then(|c| c.text()).map(str::trim)
}

fn number(n: Node<'_, '_>, name: &str) -> Option<u64> {
    text(n, name).and_then(|t| t.parse().ok())
}

/// `YYYY-MM-DDTHH:MM:SS[Z]` as unix seconds.
fn iso_time(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r).and_then(|t| t.parse::<i64>().ok());
    let days = crate::iso::days_from_civil(num(0..4)?, num(5..7)?, num(8..10)?);
    Some(days * 86_400 + num(11..13)? * 3_600 + num(14..16)? * 60 + num(17..19)?)
}

/// A member body: where it sits in the heap and how it is encoded.
struct Data {
    offset: u64,
    length: u64,
    encoding: String,
}

fn entry(file: Node<'_, '_>, path: String) -> (Entry, Option<Data>) {
    let ty = child(file, "type");
    let data = child(file, "data").map(|d| Data {
        offset: number(d, "offset").unwrap_or(0),
        length: number(d, "length").unwrap_or(0),
        encoding: child(d, "encoding")
            .and_then(|e| e.attribute("style"))
            .unwrap_or("application/octet-stream")
            .to_string(),
    });
    let kind = match ty.and_then(|t| t.text()).map(str::trim) {
        Some("file") => EntryKind::File,
        Some("directory") => EntryKind::Dir,
        Some("symlink") => EntryKind::Symlink,
        // The `original` of a hard-link set carries the data; the others point at it.
        Some("hardlink")
            if ty.and_then(|t| t.attribute("link")) == Some("original") && data.is_some() =>
        {
            EntryKind::File
        }
        Some("hardlink") => EntryKind::Hardlink,
        _ => EntryKind::Other,
    };
    let size = child(file, "data")
        .and_then(|d| number(d, "size"))
        .unwrap_or(0);
    let e = Entry {
        path,
        size,
        compressed: Some(data.as_ref().map_or(0, |d| d.length)),
        mtime: text(file, "mtime").and_then(iso_time),
        kind,
        mode: text(file, "mode")
            .and_then(|m| u32::from_str_radix(m, 8).ok())
            .map(|m| m & 0o7777),
        encrypted: false,
        link: if kind == EntryKind::Symlink {
            text(file, "link").map(str::to_string)
        } else {
            None
        },
    };
    (e, data)
}

/// A decoder for a heap body of encoding `style` over `raw`.
fn body_reader<'a>(style: &str, raw: Box<dyn Read + 'a>) -> io::Result<Box<dyn Read + 'a>> {
    match style {
        "application/octet-stream" => Ok(raw),
        // Despite the name, xar's gzip encoding is a zlib stream.
        "application/x-gzip" => Ok(Box::new(ZlibDecoder::new(raw))),
        "application/x-bzip2" => crate::decoder(Codec::Bzip2, raw),
        "application/x-xz" => crate::decoder(Codec::Xz, raw),
        "application/x-lzma" => {
            // libxar writes xz containers under this name; LZMA-alone otherwise.
            let mut r = io::BufReader::new(raw);
            let xz = io::BufRead::fill_buf(&mut r)?.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]);
            crate::decoder(if xz { Codec::Xz } else { Codec::Lzma }, Box::new(r))
        }
        other => Err(io::Error::other(format!(
            "xar: unsupported encoding {other:?}"
        ))),
    }
}

pub(crate) fn walk(
    src: &mut dyn ReadSeek,
    limits: &Limits,
    v: &mut dyn Visitor,
) -> anyhow::Result<()> {
    let (h, xml) = toc(src)?;
    let doc = parse(&xml)?;
    let heap = h.size + h.toc_len;
    let toc = toc_node(&doc)?;
    let mut stack: Vec<(Node<'_, '_>, String, usize)> = toc
        .children()
        .filter(|c| c.has_tag_name("file"))
        .map(|c| (c, String::new(), 0))
        .collect();
    stack.reverse();
    while let Some((file, parent, depth)) = stack.pop() {
        limits.check()?;
        if depth >= MAX_DEPTH {
            anyhow::bail!("xar: directories nested deeper than {MAX_DEPTH}");
        }
        let name = text(file, "name").unwrap_or("");
        let path = if parent.is_empty() {
            name.to_string()
        } else {
            format!("{parent}/{name}")
        };
        let at = stack.len();
        stack.extend(
            file.children()
                .filter(|c| c.has_tag_name("file"))
                .map(|c| (c, path.clone(), depth + 1)),
        );
        stack[at..].reverse();
        let (e, data) = entry(file, path);
        let mut step = v.entry(&e)?;
        if step == Step::Read && e.kind == EntryKind::File {
            let start = data
                .as_ref()
                .map(|d| heap.checked_add(d.offset))
                .unwrap_or(Some(heap));
            let start = start.ok_or_else(|| anyhow::anyhow!("xar: {}: bad data offset", e.path))?;
            let (length, style) = data.as_ref().map_or((0, "application/octet-stream"), |d| {
                (d.length, d.encoding.as_str())
            });
            step = v.body(&e, &mut |w| {
                src.seek(SeekFrom::Start(start))?;
                let raw: Box<dyn Read + '_> = Box::new((&mut *src).take(length));
                let mut r =
                    crate::stream::Guard::new(body_reader(style, raw)?, limits.clone(), length);
                let n = io::copy(&mut r, w)?;
                if n < e.size {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "xar: truncated member body",
                    ));
                }
                Ok(n)
            })?;
        }
        if step == Step::Stop {
            break;
        }
    }
    Ok(())
}

pub(crate) fn meta(
    src: &mut dyn ReadSeek,
) -> anyhow::Result<serde_json::Map<String, serde_json::Value>> {
    use serde_json::Value;
    let (h, xml) = toc(src)?;
    let doc = parse(&xml)?;
    let toc = toc_node(&doc)?;
    let mut out = serde_json::Map::new();
    let alg = match h.checksum {
        0 => Some("none".to_string()),
        1 => Some("sha1".to_string()),
        2 => Some("md5".to_string()),
        _ => child(toc, "checksum")
            .and_then(|c| c.attribute("style"))
            .map(str::to_string),
    };
    if let Some(alg) = alg {
        out.insert("toc_checksum".into(), Value::String(alg));
    }
    let signed = toc
        .children()
        .any(|c| c.has_tag_name("signature") || c.has_tag_name("x-signature"));
    out.insert("signed".into(), Value::Bool(signed));
    if let Some(t) = text(toc, "creation-time") {
        out.insert("creation_time".into(), Value::String(t.to_string()));
    }
    // Flat installer packages: a product archive has `Distribution`, a component `PackageInfo` (at the top,
    // or one level down inside each `*.pkg` of a product archive).
    let names = |n: Node<'_, '_>| -> Vec<String> {
        n.children()
            .filter(|c| c.has_tag_name("file"))
            .filter_map(|c| text(c, "name").map(str::to_string))
            .collect()
    };
    let top = names(toc);
    let distribution = top.iter().any(|n| n == "Distribution");
    let package_info = top.iter().any(|n| n == "PackageInfo")
        || toc
            .children()
            .filter(|c| c.has_tag_name("file"))
            .any(|c| names(c).iter().any(|n| n == "PackageInfo"));
    if distribution || package_info {
        out.insert("distribution".into(), Value::Bool(distribution));
        out.insert("package_info".into(), Value::Bool(package_info));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use crate::{Detected, EntryKind, Kind, Limits, detect, list, read_member};

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/tests/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    #[test]
    fn lists_and_reads_the_xar_fixture() {
        let bytes = fixture("sample.xar");
        assert_eq!(
            detect(&bytes, "sample.xar"),
            Some(Detected::Container(Kind::Xar))
        );
        let limits = Limits::default();
        let l = list(&mut Cursor::new(&bytes), Kind::Xar, 100, &limits).unwrap();
        // Sibling order is the TOC's (libxar writes the last-added first); parents precede children.
        let mut got: Vec<_> = l
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.kind, e.size))
            .collect();
        let docs = got.iter().position(|g| g.0 == "docs").unwrap();
        assert!(got.iter().position(|g| g.0 == "docs/deep/note.md").unwrap() > docs);
        got.sort_by_key(|g| g.0);
        assert_eq!(
            got,
            [
                ("docs", EntryKind::Dir, 0),
                ("docs/deep", EntryKind::Dir, 0),
                ("docs/deep/note.md", EntryKind::File, 17),
                ("hello.txt", EntryKind::File, 10),
                ("link", EntryKind::Symlink, 0),
            ]
        );
        let find = |p: &str| l.entries.iter().find(|e| e.path == p).unwrap();
        assert_eq!(find("link").link.as_deref(), Some("hello.txt"));
        assert_eq!(find("hello.txt").mode, Some(0o644));
        assert!(find("hello.txt").mtime.unwrap() > 1_700_000_000);
        assert_eq!(
            l.meta.get("toc_checksum").and_then(|v| v.as_str()),
            Some("sha1")
        );
        assert_eq!(l.meta.get("signed").and_then(|v| v.as_bool()), Some(false));
        assert!(l.meta.contains_key("creation_time"));
        assert!(!l.meta.contains_key("package_info"));
        let m = read_member(
            &mut Cursor::new(&bytes),
            Kind::Xar,
            "docs/deep/note.md",
            100,
            &limits,
        )
        .unwrap();
        assert_eq!(m.bytes, b"nested file body\n");
        let m = read_member(
            &mut Cursor::new(&bytes),
            Kind::Xar,
            "hello.txt",
            100,
            &limits,
        )
        .unwrap();
        assert_eq!(m.bytes, b"hello xar\n");
        assert!(read_member(&mut Cursor::new(&bytes), Kind::Xar, "docs", 100, &limits).is_err());
    }

    #[test]
    fn flat_pkg_fixture() {
        let bytes = fixture("sample.pkg");
        assert_eq!(
            detect(&bytes, "sample.pkg"),
            Some(Detected::Container(Kind::Xar))
        );
        let limits = Limits::default();
        let l = list(&mut Cursor::new(&bytes), Kind::Xar, 100, &limits).unwrap();
        let mut paths: Vec<_> = l.entries.iter().map(|e| e.path.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths, ["Bom", "PackageInfo", "Payload"]);
        assert_eq!(
            l.meta.get("package_info").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(
            l.meta.get("distribution").and_then(|v| v.as_bool()),
            Some(false)
        );
        let m = read_member(
            &mut Cursor::new(&bytes),
            Kind::Xar,
            "PackageInfo",
            1 << 16,
            &limits,
        )
        .unwrap();
        assert!(String::from_utf8_lossy(&m.bytes).contains("identifier=\"x\""));
    }

    #[test]
    fn garbage_and_truncation_are_errors() {
        let limits = Limits::default();
        let bytes = fixture("sample.xar");
        for cut in [3, 20, 28, 100, 600] {
            assert!(
                list(&mut Cursor::new(&bytes[..cut]), Kind::Xar, 10, &limits).is_err(),
                "cut {cut}"
            );
        }
        // The heap cut off: listing works from the TOC, reading the body fails.
        let cut = &bytes[..bytes.len() - 30];
        if list(&mut Cursor::new(cut), Kind::Xar, 10, &limits).is_ok() {
            assert!(
                read_member(
                    &mut Cursor::new(cut),
                    Kind::Xar,
                    "docs/deep/note.md",
                    100,
                    &limits
                )
                .is_err()
            );
        }
        let mut junk = b"xar!\x00\x1c\x00\x01".to_vec();
        junk.extend_from_slice(&[0xff; 60]);
        assert!(list(&mut Cursor::new(&junk), Kind::Xar, 10, &limits).is_err());
    }
}
