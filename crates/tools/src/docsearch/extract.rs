//! grep's own text readers: PDF pages (pdf-inspector), PowerPoint slides, EPUB chapters, Word/ODF/RTF and
//! fallback Excel/ODS/ODP text (anydoc), email and mailboxes, Jupyter cells, and archives walked member by
//! member (`archives`), nested up to [`MAX_DEPTH`].

use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Instant;

use anydoc::Format;
use archives::{CappedBuf, Detected, Entry, EntryKind, Kind, Limits, Step, Visitor};
use regex::Regex;
use serde_json::Value;

use super::{
    Doc, Extracted, Extractor, MAX_ARCHIVE_BYTES, MAX_DOC_BYTES, MAX_TEXT, MAX_UNPACKED, Skip,
    TextSource, Unit,
};
use crate::doc::{DocError, EmailKind};

/// Bytes of a file head [`classify`] looks at.
pub(crate) const HEAD: usize = 8192;

const OLE_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// Formats theuth reads only in builds with their `file_*` family: without it they are counted as
/// skipped instead of searched as bytes.
const FAMILY_ONLY: &[&str] = &["sqlite", "sqlite3", "db3", "pst", "ost", "mdb", "accdb"];

/// How grep reads a file it treats as a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Claim {
    /// A registered [`TextSource`] (index into the call's sources).
    Source(usize),
    /// PDF, page by page.
    Pdf,
    /// PowerPoint (OOXML), slide by slide.
    Slides,
    /// EPUB, chapter by chapter.
    Epub,
    /// Another anydoc format, as lines.
    Doc(Format),
    /// Email message or mailbox.
    Email(EmailKind),
    /// Jupyter notebook, cell by cell.
    Notebook,
    /// OLE2 container without a telling name: Word/Excel/PowerPoint 97, Outlook `.msg`, encrypted OOXML.
    Ole,
    /// A zip: an OOXML/ODF/EPUB package by content, else an archive.
    Zip,
    /// Any other archive or compressed stream.
    Archive,
    /// A known format no reader in this build handles.
    Unsupported,
}

fn ext_of(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() => e.to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// Whether grep reads `name` (first bytes `head`) as a document, and how. `None`: search it as text.
pub(crate) fn classify(
    name: &str,
    head: &[u8],
    sources: &[std::sync::Arc<dyn TextSource>],
) -> Option<Claim> {
    let ext = ext_of(name);
    if let Some(i) = sources.iter().position(|s| s.claims(&ext, head)) {
        return Some(Claim::Source(i));
    }
    classify_core(name, &ext, head)
}

fn classify_core(name: &str, ext: &str, head: &[u8]) -> Option<Claim> {
    let by_ext = match ext {
        "pdf" => Some(Claim::Pdf),
        "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm" => Some(Claim::Slides),
        "epub" => Some(Claim::Epub),
        "eml" => Some(Claim::Email(EmailKind::Eml)),
        "mbox" => Some(Claim::Email(EmailKind::Mbox)),
        "msg" => Some(Claim::Email(EmailKind::Msg)),
        "ipynb" => Some(Claim::Notebook),
        "csv" => None,
        e => Format::from_extension(e).map(Claim::Doc),
    };
    if by_ext.is_some() {
        return by_ext;
    }
    if head.starts_with(b"%PDF-") {
        return Some(Claim::Pdf);
    }
    if head.starts_with(b"{\\rtf") {
        return Some(Claim::Doc(Format::Rtf));
    }
    if head.starts_with(&OLE_MAGIC) {
        return Some(Claim::Ole);
    }
    if head.starts_with(b"SQLite format 3\0") || FAMILY_ONLY.contains(&ext) {
        return Some(Claim::Unsupported);
    }
    match archives::detect(head, name) {
        Some(Detected::Container(Kind::Zip)) => Some(Claim::Zip),
        Some(Detected::Container(k)) if k.listable() => Some(Claim::Archive),
        Some(Detected::Stream(_)) => Some(Claim::Archive),
        _ if ext == "iso" => Some(Claim::Archive),
        _ => None,
    }
}

/// No NUL in the first [`HEAD`] bytes: searched as text.
fn is_text(bytes: &[u8]) -> bool {
    !bytes[..bytes.len().min(HEAD)].contains(&0)
}

fn whole_text(bytes: &[u8]) -> Extracted {
    Extracted {
        docs: vec![Doc {
            suffix: String::new(),
            units: vec![Unit::whole(String::from_utf8_lossy(bytes))],
        }],
        skips: Vec::new(),
    }
}

fn skipped(s: Skip) -> Extracted {
    Extracted {
        docs: Vec::new(),
        skips: vec![s],
    }
}

fn one_doc(units: Vec<Unit>) -> Extracted {
    Extracted {
        docs: vec![Doc {
            suffix: String::new(),
            units,
        }],
        skips: Vec::new(),
    }
}

/// Archive budget shared by every member of one top-level file.
#[derive(Default)]
struct Budget {
    unpacked: u64,
    members: usize,
}

/// Extract the top-level file `path`, which [`classify`] claimed as `claim`.
pub(super) fn file(x: &Extractor, path: &Path, claim: Claim) -> Extracted {
    let name = path.to_string_lossy();
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut budget = Budget::default();
    match claim {
        Claim::Unsupported => return skipped(Skip::Unsupported),
        Claim::Source(i) => match x.sources[i].extract(path, x.deadline, MAX_TEXT) {
            Ok(units) => return one_doc(units),
            Err(Skip::Unsupported) => {}
            Err(s) => return skipped(s),
        },
        Claim::Archive => {
            if len > MAX_ARCHIVE_BYTES {
                return skipped(Skip::TooLarge);
            }
            let mut out = Extracted::default();
            match archives::detect_path(path) {
                Ok(Some(Detected::Container(kind))) => match std::fs::File::open(path) {
                    Ok(mut f) => walk(x, &mut f, kind, 0, &mut budget, &mut out),
                    Err(_) => out.skips.push(Skip::Unreadable),
                },
                Ok(Some(Detected::Stream(codec))) => match std::fs::File::open(path) {
                    Ok(mut f) => unstream(x, &mut f, len, codec, &name, 0, &mut budget, &mut out),
                    Err(_) => out.skips.push(Skip::Unreadable),
                },
                _ => out.skips.push(Skip::Unreadable),
            }
            return out;
        }
        Claim::Zip if len > x.bounds.doc_bytes as u64 && len <= MAX_ARCHIVE_BYTES => {
            // Too big to be read whole: walked as an archive straight from the file.
            let mut out = Extracted::default();
            match std::fs::File::open(path) {
                Ok(mut f) => walk(x, &mut f, Kind::Zip, 0, &mut budget, &mut out),
                Err(_) => out.skips.push(Skip::Unreadable),
            }
            return out;
        }
        _ => {}
    }
    if len > x.bounds.doc_bytes as u64 {
        return skipped(Skip::TooLarge);
    }
    let Ok(bytes) = std::fs::read(path) else {
        return skipped(Skip::Unreadable);
    };
    let claim = match claim {
        // A source handed the file back: grep's own readers, else plain text.
        Claim::Source(_) => {
            match classify_core(&name, &ext_of(&name), &bytes[..bytes.len().min(HEAD)]) {
                Some(c) => c,
                None if is_text(&bytes) => return whole_text(&bytes),
                None => return skipped(Skip::Unsupported),
            }
        }
        c => c,
    };
    let out = content(x, &name, &bytes, claim, 0, &mut budget);
    // A misnamed text file (`notes.doc` holding Markdown) is still searched, as text.
    if out.docs.is_empty() && out.skips == [Skip::Unreadable] && is_text(&bytes) {
        return whole_text(&bytes);
    }
    out
}

/// Extract `bytes` named `name` (a file or member) as `claim`; suffixes are relative to it.
fn content(
    x: &Extractor,
    name: &str,
    bytes: &[u8],
    claim: Claim,
    depth: usize,
    budget: &mut Budget,
) -> Extracted {
    let archive = |kind: Kind, budget: &mut Budget| {
        let mut out = Extracted::default();
        if depth >= x.bounds.depth {
            out.skips.push(Skip::Limits);
        } else {
            walk(x, &mut Cursor::new(bytes), kind, depth, budget, &mut out);
        }
        out
    };
    match claim {
        Claim::Archive => {
            match archives::detect(&bytes[..bytes.len().min(archives::HEAD_BYTES)], name) {
                Some(Detected::Container(kind)) => archive(kind, budget),
                Some(Detected::Stream(codec)) => {
                    let mut out = Extracted::default();
                    if depth >= x.bounds.depth {
                        out.skips.push(Skip::Limits);
                    } else {
                        unstream(
                            x,
                            &mut Cursor::new(bytes),
                            bytes.len() as u64,
                            codec,
                            name,
                            depth,
                            budget,
                            &mut out,
                        );
                    }
                    out
                }
                None => skipped(Skip::Unreadable),
            }
        }
        Claim::Zip => match Format::from_bytes(bytes) {
            Some(Format::Pptx) => units(document(x, name, bytes, Claim::Slides)),
            Some(Format::Epub) => units(document(x, name, bytes, Claim::Epub)),
            Some(f) => units(document(x, name, bytes, Claim::Doc(f))),
            None => archive(Kind::Zip, budget),
        },
        Claim::Unsupported => skipped(Skip::Unsupported),
        c => units(document(x, name, bytes, c)),
    }
}

fn units(r: Result<Vec<Unit>, Skip>) -> Extracted {
    match r {
        Ok(u) => one_doc(u),
        Err(s) => skipped(s),
    }
}

/// A single document's units.
fn document(x: &Extractor, name: &str, bytes: &[u8], claim: Claim) -> Result<Vec<Unit>, Skip> {
    if Instant::now() >= x.deadline {
        return Err(Skip::TimedOut);
    }
    match claim {
        Claim::Source(i) => match in_temp_file(name, bytes, |p| {
            x.sources[i].extract(p, x.deadline, MAX_TEXT)
        }) {
            Err(Skip::Unsupported) => {
                match classify_core(name, &ext_of(name), &bytes[..bytes.len().min(HEAD)]) {
                    Some(
                        c @ (Claim::Pdf
                        | Claim::Slides
                        | Claim::Epub
                        | Claim::Doc(_)
                        | Claim::Email(_)),
                    ) => document(x, name, bytes, c),
                    Some(Claim::Notebook) => document(x, name, bytes, Claim::Notebook),
                    _ if is_text(bytes) => Ok(vec![Unit::whole(String::from_utf8_lossy(bytes))]),
                    _ => Err(Skip::Unsupported),
                }
            }
            r => r,
        },
        Claim::Pdf => pdf(bytes),
        Claim::Slides => {
            if crate::doc::is_encrypted_ole_ooxml(bytes) {
                return Err(Skip::Encrypted);
            }
            slides(x, bytes)
        }
        Claim::Epub => epub(x, bytes),
        Claim::Doc(f) => anydoc_lines(bytes, f),
        Claim::Email(EmailKind::Mbox) => mbox(x, bytes),
        Claim::Email(k) => crate::email::convert_email_sync(bytes, k, 0)
            .map(|c| vec![Unit::whole(c.markdown)])
            .map_err(doc_skip),
        Claim::Notebook => notebook(bytes),
        Claim::Ole => match crate::doc::detect(bytes, Some(Path::new(name))) {
            Some(crate::doc::Kind::Doc(f)) => anydoc_lines(bytes, f),
            Some(crate::doc::Kind::Email(k)) => document(x, name, bytes, Claim::Email(k)),
            // Thumbs.db, installers, …: not documents, not worth a footer line.
            _ => Ok(Vec::new()),
        },
        Claim::Zip | Claim::Archive | Claim::Unsupported => Err(Skip::Unsupported),
    }
}

fn doc_skip(e: DocError) -> Skip {
    match e {
        DocError::Encrypted => Skip::Encrypted,
        DocError::TooLarge { .. } => Skip::TooLarge,
        DocError::NeedsOcr { .. } => Skip::Scanned,
        DocError::TimedOut => Skip::TimedOut,
        DocError::Unsupported(_) | DocError::Failed(_) => Skip::Unreadable,
    }
}

fn anydoc_lines(bytes: &[u8], f: Format) -> Result<Vec<Unit>, Skip> {
    if crate::doc::is_encrypted_ole_ooxml(bytes) {
        return Err(Skip::Encrypted);
    }
    anydoc::to_markdown_bytes(bytes, Some(f))
        .map(|md| vec![Unit::whole(md)])
        .map_err(|e| match e {
            anydoc::ConvertError::Encrypted => Skip::Encrypted,
            anydoc::ConvertError::NeedsOcr { .. } => Skip::Scanned,
            _ => Skip::Unreadable,
        })
}

/// One unit per page with text (`page N`, 1-based).
fn pdf(bytes: &[u8]) -> Result<Vec<Unit>, Skip> {
    let r = pdf_inspector::extract_pages_markdown_mem(bytes, None).map_err(|e| match e {
        pdf_inspector::PdfError::Encrypted => Skip::Encrypted,
        _ => Skip::Unreadable,
    })?;
    let units: Vec<Unit> = r
        .pages
        .into_iter()
        .filter(|p| !p.markdown.trim().is_empty())
        .map(|p| Unit::lines(format!("page {}", p.page + 1), p.markdown))
        .collect();
    if units.is_empty() {
        return Err(if r.pages_needing_ocr.is_empty() {
            Skip::Unreadable
        } else {
            Skip::Scanned
        });
    }
    Ok(units)
}

/// One unit per message (`message N "Subject"`).
fn mbox(x: &Extractor, bytes: &[u8]) -> Result<Vec<Unit>, Skip> {
    let msgs = crate::email::mbox_messages(bytes, x.deadline).map_err(doc_skip)?;
    Ok(msgs
        .into_iter()
        .enumerate()
        .map(|(i, (subject, md))| {
            let loc = if subject.is_empty() {
                format!("message {}", i + 1)
            } else {
                format!("message {} \"{}\"", i + 1, short(&subject, 60))
            };
            Unit::lines(loc, md)
        })
        .collect())
}

fn short(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

/// One unit per cell (`cell N`): its source, then its text outputs.
fn notebook(bytes: &[u8]) -> Result<Vec<Unit>, Skip> {
    let nb: Value = serde_json::from_slice(bytes).map_err(|_| Skip::Unreadable)?;
    let cells = nb
        .get("cells")
        .or_else(|| nb.pointer("/worksheets/0/cells"))
        .and_then(Value::as_array)
        .ok_or(Skip::Unreadable)?;
    let joined = |v: Option<&Value>| match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    };
    Ok(cells
        .iter()
        .enumerate()
        .map(|(i, cell)| {
            let mut text = joined(cell.get("source").or_else(|| cell.get("input")));
            for out in cell
                .get("outputs")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let body = joined(out.get("text").or_else(|| out.pointer("/data/text~1plain")));
                if !body.is_empty() {
                    if !text.ends_with('\n') {
                        text.push('\n');
                    }
                    text.push_str(&body);
                }
            }
            Unit::lines(format!("cell {}", i + 1), text)
        })
        .collect())
}

/// Members of a zip package whose names `want` accepts, each capped at [`MAX_DOC_BYTES`].
fn package_parts(
    x: &Extractor,
    bytes: &[u8],
    want: impl Fn(&str) -> bool,
) -> Result<HashMap<String, Vec<u8>>, Skip> {
    struct Parts<F> {
        want: F,
        parts: HashMap<String, Vec<u8>>,
        total: u64,
    }
    impl<F: Fn(&str) -> bool> Visitor for Parts<F> {
        fn entry(&mut self, e: &Entry) -> anyhow::Result<Step> {
            Ok(if e.kind == EntryKind::File && (self.want)(&e.path) {
                Step::Read
            } else {
                Step::Skip
            })
        }
        fn body(&mut self, e: &Entry, copy: &mut archives::CopyBody<'_>) -> anyhow::Result<Step> {
            let mut w = CappedBuf::new(MAX_DOC_BYTES);
            match copy(&mut w) {
                Ok(_) => {}
                Err(err) if archives::is_cap_reached(&err) => {}
                Err(err) => return Err(err.into()),
            }
            self.total += w.seen;
            self.parts
                .insert(e.path.trim_start_matches('/').to_owned(), w.buf);
            Ok(if self.total > MAX_UNPACKED {
                Step::Stop
            } else {
                Step::Skip
            })
        }
    }
    let limits = Limits {
        deadline: Some(x.deadline),
        max_unpacked: MAX_UNPACKED,
        ..Limits::default()
    };
    let mut v = Parts {
        want,
        parts: HashMap::new(),
        total: 0,
    };
    archives::walk(&mut Cursor::new(bytes), Kind::Zip, &limits, &mut v)
        .map_err(|_| Skip::Unreadable)?;
    Ok(v.parts)
}

/// `dir` + `target` as a normalised package path (`ppt/slides` + `../notesSlides/n1.xml`).
fn resolve(dir: &str, target: &str) -> String {
    let mut parts: Vec<&str> = if target.starts_with('/') {
        Vec::new()
    } else {
        dir.split('/').filter(|p| !p.is_empty()).collect()
    };
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    static ATTR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"([\w:.-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap());
    ATTR.captures_iter(attrs)
        .find(|c| &c[1] == name)
        .and_then(|c| c.get(2).or_else(|| c.get(3)))
        .map(|m| m.as_str())
}

/// `Id → (Type, Target)` of a `.rels` part.
fn rels(xml: &[u8]) -> HashMap<String, (String, String)> {
    static REL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<(?:\w+:)?Relationship\b([^>]*)>").unwrap());
    let xml = String::from_utf8_lossy(xml);
    REL.captures_iter(&xml)
        .filter_map(|c| {
            let a = c.get(1)?.as_str();
            Some((
                attr(a, "Id")?.to_owned(),
                (
                    attr(a, "Type").unwrap_or("").to_owned(),
                    attr(a, "Target")?.to_owned(),
                ),
            ))
        })
        .collect()
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    static ENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"&(#x[0-9a-fA-F]+|#[0-9]+|amp|lt|gt|quot|apos);").unwrap());
    ENT.replace_all(s, |c: &regex::Captures<'_>| {
        let e = &c[1];
        match e {
            "amp" => "&".to_owned(),
            "lt" => "<".to_owned(),
            "gt" => ">".to_owned(),
            "quot" => "\"".to_owned(),
            "apos" => "'".to_owned(),
            _ => {
                let n = e
                    .strip_prefix("#x")
                    .map_or_else(|| e[1..].parse().ok(), |h| u32::from_str_radix(h, 16).ok());
                n.and_then(char::from_u32)
                    .map(String::from)
                    .unwrap_or_default()
            }
        }
    })
    .into_owned()
}

/// DrawingML text: one line per `<a:p>` paragraph, runs joined, fields (slide numbers) dropped.
fn drawing_text(xml: &[u8]) -> String {
    static FLD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<a:fld\b.*?</a:fld>").unwrap());
    static PARA: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<a:p\b[^>]*?(?:/>|>(.*?)</a:p>)").unwrap());
    static RUN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<a:t(?:\s[^>]*)?>(.*?)</a:t>|<a:br\b").unwrap());
    let xml = String::from_utf8_lossy(xml);
    let xml = FLD.replace_all(&xml, "");
    let mut out = String::new();
    for p in PARA.captures_iter(&xml) {
        let Some(body) = p.get(1) else { continue };
        let mut line = String::new();
        for r in RUN.captures_iter(body.as_str()) {
            match r.get(1) {
                Some(t) => line.push_str(&unescape(t.as_str())),
                None => line.push(' '),
            }
        }
        let line = line.trim();
        if !line.is_empty() {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// One unit per slide (`slide N` in presentation order), slide text then speaker notes.
fn slides(x: &Extractor, bytes: &[u8]) -> Result<Vec<Unit>, Skip> {
    let parts = package_parts(x, bytes, |p| {
        let p = p.trim_start_matches('/');
        p.starts_with("ppt/") && (p.ends_with(".xml") || p.ends_with(".rels"))
    })?;
    static SLD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<(?:\w+:)?sldId\b([^>]*)>").unwrap());
    let pres_rels = parts
        .get("ppt/_rels/presentation.xml.rels")
        .map(|r| rels(r))
        .unwrap_or_default();
    let mut order: Vec<String> = parts
        .get("ppt/presentation.xml")
        .map(|xml| {
            let xml = String::from_utf8_lossy(xml);
            SLD.captures_iter(&xml)
                .filter_map(|c| {
                    attr(&c[1], "r:id")
                        .and_then(|id| pres_rels.get(id))
                        .map(|(_, t)| resolve("ppt", t))
                })
                .collect()
        })
        .unwrap_or_default();
    if order.is_empty() {
        // No readable slide list: slide files by number.
        let mut found: Vec<(u32, String)> = parts
            .keys()
            .filter_map(|k| {
                let n = k
                    .strip_prefix("ppt/slides/slide")?
                    .strip_suffix(".xml")?
                    .parse()
                    .ok()?;
                Some((n, k.clone()))
            })
            .collect();
        found.sort();
        order = found.into_iter().map(|(_, k)| k).collect();
    }
    if order.is_empty() {
        return Err(Skip::Unreadable);
    }
    let mut units = Vec::new();
    for (i, slide) in order.iter().enumerate() {
        if Instant::now() >= x.deadline {
            return Err(Skip::TimedOut);
        }
        let Some(xml) = parts.get(slide) else {
            continue;
        };
        let mut text = drawing_text(xml);
        let (dir, file) = slide.rsplit_once('/').unwrap_or(("", slide));
        if let Some(r) = parts.get(&format!("{dir}/_rels/{file}.rels")) {
            for (ty, target) in rels(r).into_values() {
                if ty.ends_with("/notesSlide")
                    && let Some(notes) = parts.get(&resolve(dir, &target))
                {
                    text.push_str(&drawing_text(notes));
                }
            }
        }
        if !text.trim().is_empty() {
            units.push(Unit::lines(format!("slide {}", i + 1), text));
        }
    }
    Ok(units)
}

/// One unit per spine document (`chapter N`, 1-based in reading order).
fn epub(x: &Extractor, bytes: &[u8]) -> Result<Vec<Unit>, Skip> {
    static ROOT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"full-path\s*=\s*"([^"]+)""#).unwrap());
    static ITEM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<(?:\w+:)?item\b([^>]*)>").unwrap());
    static ITEMREF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<(?:\w+:)?itemref\b([^>]*)>").unwrap());
    let meta = package_parts(x, bytes, |p| {
        p.ends_with(".opf") || p == "META-INF/container.xml"
    })?;
    if meta.contains_key("META-INF/encryption.xml") {
        return Err(Skip::Encrypted);
    }
    let opf_path = meta
        .get("META-INF/container.xml")
        .and_then(|c| {
            ROOT.captures(&String::from_utf8_lossy(c))
                .map(|m| m[1].to_owned())
        })
        .or_else(|| meta.keys().find(|k| k.ends_with(".opf")).cloned())
        .ok_or(Skip::Unreadable)?;
    let opf = String::from_utf8_lossy(meta.get(&opf_path).ok_or(Skip::Unreadable)?).into_owned();
    let base = opf_path.rsplit_once('/').map_or("", |(d, _)| d);
    let items: HashMap<String, String> = ITEM
        .captures_iter(&opf)
        .filter_map(|c| {
            let a = &c[1];
            let href = attr(a, "href")?;
            let href = percent_encoding::percent_decode_str(href.split('#').next().unwrap_or(href))
                .decode_utf8_lossy();
            Some((attr(a, "id")?.to_owned(), resolve(base, &unescape(&href))))
        })
        .collect();
    let spine: Vec<String> = ITEMREF
        .captures_iter(&opf)
        .filter_map(|c| attr(&c[1], "idref").and_then(|id| items.get(id)).cloned())
        .collect();
    let wanted: std::collections::HashSet<String> = spine.iter().cloned().collect();
    let docs = package_parts(x, bytes, |p| wanted.contains(p.trim_start_matches('/')))?;
    let mut units = Vec::new();
    for (i, href) in spine.iter().enumerate() {
        if Instant::now() >= x.deadline {
            return Err(Skip::TimedOut);
        }
        let Some(html) = docs.get(href) else { continue };
        let text = crate::email::html_to_markdown(&String::from_utf8_lossy(html));
        if !text.trim().is_empty() {
            units.push(Unit::lines(format!("chapter {}", i + 1), text));
        }
    }
    if units.is_empty() {
        return Err(Skip::Unreadable);
    }
    Ok(units)
}

/// Run `f` on `bytes` written to a private temp file named like the member (sources read paths).
fn in_temp_file<T>(
    name: &str,
    bytes: &[u8],
    f: impl FnOnce(&Path) -> Result<T, Skip>,
) -> Result<T, Skip> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "theuth-grep-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .filter(|b| !b.is_empty())
        .unwrap_or("member");
    let base: String = base
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || ".-_".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = dir.join(base);
    let r = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(&path, bytes))
        .map_err(|_| Skip::Unreadable)
        .and_then(|()| f(&path));
    let _ = std::fs::remove_dir_all(&dir);
    r
}

/// Decompress a single-stream file (`x.pdf.gz`) and extract what it holds as member `x.pdf`.
#[allow(clippy::too_many_arguments)]
fn unstream(
    x: &Extractor,
    src: &mut dyn std::io::Read,
    len: u64,
    codec: archives::Codec,
    name: &str,
    depth: usize,
    budget: &mut Budget,
    out: &mut Extracted,
) {
    let limits = Limits {
        deadline: Some(x.deadline),
        max_unpacked: x.bounds.unpacked.saturating_sub(budget.unpacked),
        ..Limits::default()
    };
    let decoded = match archives::decompress(src, codec, len, x.bounds.doc_bytes, &limits) {
        Ok(d) => d,
        Err(e) => {
            out.skips.push(if Instant::now() >= x.deadline {
                Skip::TimedOut
            } else if e.to_string().contains("bomb guard") {
                Skip::Limits
            } else {
                Skip::Unreadable
            });
            return;
        }
    };
    budget.unpacked += decoded.unpacked;
    if decoded.truncated {
        out.skips.push(Skip::TooLarge);
        return;
    }
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let inner = base.rsplit_once('.').map_or(base, |(stem, _)| stem);
    let inner = match archives::Codec::from_ext(&ext_of(base)) {
        // `x.tgz` holds `x.tar`.
        Some(_)
            if matches!(
                ext_of(base).as_str(),
                "tgz" | "tbz" | "tbz2" | "txz" | "tzst" | "tlz" | "taz"
            ) =>
        {
            format!("{inner}.tar")
        }
        _ => inner.to_owned(),
    };
    member(x, &inner, &decoded.bytes, depth + 1, budget, out);
}

/// Walk an archive at `depth`, extracting each member.
fn walk(
    x: &Extractor,
    src: &mut dyn archives::ReadSeek,
    kind: Kind,
    depth: usize,
    budget: &mut Budget,
    out: &mut Extracted,
) {
    struct Members<'a> {
        x: &'a Extractor,
        depth: usize,
        budget: &'a mut Budget,
        out: &'a mut Extracted,
        stopped: bool,
    }
    impl Visitor for Members<'_> {
        fn entry(&mut self, e: &Entry) -> anyhow::Result<Step> {
            if Instant::now() >= self.x.deadline {
                self.out.skips.push(Skip::TimedOut);
                self.stopped = true;
                return Ok(Step::Stop);
            }
            if e.kind != EntryKind::File {
                return Ok(Step::Skip);
            }
            self.budget.members += 1;
            if self.budget.members > self.x.bounds.members {
                self.out.skips.push(Skip::Limits);
                self.stopped = true;
                return Ok(Step::Stop);
            }
            if e.encrypted {
                self.out.skips.push(Skip::Encrypted);
                return Ok(Step::Skip);
            }
            if e.size > self.x.bounds.doc_bytes as u64 {
                if classify_core(&e.path, &ext_of(&e.path), b"").is_some() {
                    self.out.skips.push(Skip::TooLarge);
                }
                return Ok(Step::Skip);
            }
            if self.budget.unpacked.saturating_add(e.size) > self.x.bounds.unpacked {
                self.out.skips.push(Skip::Limits);
                self.stopped = true;
                return Ok(Step::Stop);
            }
            Ok(Step::Read)
        }

        fn body(&mut self, e: &Entry, copy: &mut archives::CopyBody<'_>) -> anyhow::Result<Step> {
            let mut w = CappedBuf::new(self.x.bounds.doc_bytes);
            match copy(&mut w) {
                Ok(_) => {}
                Err(err) if archives::is_cap_reached(&err) => {}
                Err(err) => return Err(err.into()),
            }
            self.budget.unpacked += w.seen;
            if w.seen > self.x.bounds.doc_bytes as u64 {
                if classify_core(&e.path, &ext_of(&e.path), &w.buf[..w.buf.len().min(HEAD)])
                    .is_some()
                {
                    self.out.skips.push(Skip::TooLarge);
                }
                return Ok(Step::Skip);
            }
            if self.budget.unpacked > self.x.bounds.unpacked {
                self.out.skips.push(Skip::Limits);
                self.stopped = true;
                return Ok(Step::Stop);
            }
            let path = e.path.trim_start_matches("./").trim_start_matches('/');
            member(self.x, path, &w.buf, self.depth + 1, self.budget, self.out);
            Ok(Step::Skip)
        }
    }
    let limits = Limits {
        deadline: Some(x.deadline),
        max_unpacked: x.bounds.unpacked.saturating_sub(budget.unpacked),
        ..Limits::default()
    };
    let mut v = Members {
        x,
        depth,
        budget,
        out,
        stopped: false,
    };
    if let Err(e) = archives::walk(src, kind, &limits, &mut v)
        && !v.stopped
    {
        let skip = if Instant::now() >= x.deadline {
            Skip::TimedOut
        } else if e.to_string().contains("bomb guard") || format!("{e:#}").contains("bomb guard") {
            Skip::Limits
        } else if format!("{e:#}").to_ascii_lowercase().contains("encrypt") {
            Skip::Encrypted
        } else {
            Skip::Unreadable
        };
        v.out.skips.push(skip);
    }
}

/// Extract archive member `path` (at nesting `depth`) into `out`, its documents suffixed `!path`.
fn member(
    x: &Extractor,
    path: &str,
    bytes: &[u8],
    depth: usize,
    budget: &mut Budget,
    out: &mut Extracted,
) {
    let head = &bytes[..bytes.len().min(HEAD)];
    let got = match classify(path, head, &x.sources) {
        None if is_text(bytes) => whole_text(bytes),
        None => return,
        Some(claim @ (Claim::Archive | Claim::Zip | Claim::Unsupported)) => {
            content(x, path, bytes, claim, depth, budget)
        }
        Some(claim) => cached_member(x, path, bytes, claim, depth, budget),
    };
    out.skips.extend(got.skips);
    out.docs.extend(got.docs.into_iter().map(|d| Doc {
        suffix: format!("!{path}{}", d.suffix),
        units: d.units,
    }));
}

/// A document member, through the content-hash cache.
fn cached_member(
    x: &Extractor,
    path: &str,
    bytes: &[u8],
    claim: Claim,
    depth: usize,
    budget: &mut Budget,
) -> Extracted {
    use sha2::{Digest, Sha256};
    use std::sync::atomic::Ordering::Relaxed;
    let key = x.cache.as_ref().map(|_| {
        let mut h = Sha256::new();
        h.update(bytes);
        format!("member\0{}\0{}", hex::encode(h.finalize()), ext_of(path))
    });
    if let (Some(cache), Some(key)) = (&x.cache, &key)
        && let Some(hit) = cache.get(key)
    {
        x.stats.cache_hits.fetch_add(1, Relaxed);
        return hit;
    }
    let got = content(x, path, bytes, claim, depth, budget);
    x.stats.extracted.fetch_add(1, Relaxed);
    if let (Some(cache), Some(key)) = (&x.cache, &key)
        && !got.skips.contains(&Skip::TimedOut)
    {
        cache.put(key, &got);
    }
    got
}
