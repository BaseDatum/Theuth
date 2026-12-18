//! OPC package level: read every part of a zip, rewrite some, copy the rest byte for byte.

use std::io::{Cursor, Read, Write};
use std::path::Path;

use formats::FmtError;

/// Upper bound on one part's uncompressed size (zip bombs).
const MAX_PART: u64 = 256 << 20;

/// One zip entry.
pub(crate) struct Part {
    pub name: String,
    pub data: Vec<u8>,
    /// Untouched entries are re-written from their raw compressed bytes.
    pub dirty: bool,
}

/// An opened package (entries in archive order).
pub(crate) struct Package {
    pub parts: Vec<Part>,
    raw: Vec<u8>,
}

impl Package {
    pub fn open(path: &Path) -> Result<Self, FmtError> {
        Self::from_bytes(std::fs::read(path)?)
    }

    pub fn from_bytes(raw: Vec<u8>) -> Result<Self, FmtError> {
        let mut zip = zip::ZipArchive::new(Cursor::new(&raw))
            .map_err(|e| FmtError::Parse(format!("not a zip package: {e}")))?;
        let mut parts = Vec::with_capacity(zip.len());
        for i in 0..zip.len() {
            let mut f = zip
                .by_index(i)
                .map_err(|e| FmtError::Parse(format!("zip entry {i}: {e}")))?;
            if f.size() > MAX_PART {
                return Err(FmtError::TooLarge(format!(
                    "zip entry {i} is {} bytes",
                    f.size()
                )));
            }
            let name = f
                .name()
                .map_err(|e| FmtError::Parse(format!("zip entry {i} name: {e}")))?
                .into_owned();
            let mut data = Vec::with_capacity(f.size() as usize);
            f.by_ref()
                .take(MAX_PART)
                .read_to_end(&mut data)
                .map_err(|e| FmtError::Parse(format!("zip entry {name}: {e}")))?;
            parts.push(Part {
                name,
                data,
                dirty: false,
            });
        }
        let pkg = Self { parts, raw };
        if pkg.get("word/document.xml").is_none() && pkg.main_document().is_none() {
            return Err(FmtError::Parse(
                "no word/document.xml: not a Word package".into(),
            ));
        }
        Ok(pkg)
    }

    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.parts
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.data.as_slice())
    }

    pub fn get_str(&self, name: &str) -> Option<String> {
        self.get(name)
            .map(|b| String::from_utf8_lossy(b).into_owned())
    }

    pub fn set(&mut self, name: &str, data: Vec<u8>) {
        match self.parts.iter_mut().find(|p| p.name == name) {
            Some(p) => {
                p.data = data;
                p.dirty = true;
            }
            None => self.parts.push(Part {
                name: name.to_string(),
                data,
                dirty: true,
            }),
        }
    }

    /// The main document part name from the package relationships (`word/document.xml` normally).
    pub fn main_document(&self) -> Option<String> {
        let rels = self.get_str("_rels/.rels")?;
        rels_entries(&rels)
            .into_iter()
            .find(|r| r.ty.ends_with("/officeDocument"))
            .map(|r| r.target.trim_start_matches('/').to_string())
    }

    pub fn doc_name(&self) -> String {
        self.main_document()
            .filter(|n| self.get(n).is_some())
            .unwrap_or_else(|| "word/document.xml".into())
    }

    /// Header and footer part names referenced by the main document's relationships.
    pub fn header_footer_parts(&self) -> Vec<String> {
        let doc = self.doc_name();
        let rels = self.get_str(&rels_name(&doc)).unwrap_or_default();
        rels_entries(&rels)
            .into_iter()
            .filter(|r| r.ty.ends_with("/header") || r.ty.ends_with("/footer"))
            .map(|r| resolve(&doc, &r.target))
            .filter(|n| self.get(n).is_some())
            .collect()
    }

    /// Write the package. Parts not marked dirty are copied with their original compressed bytes.
    pub fn write(&self, out: &Path) -> Result<(), FmtError> {
        let bytes = self.to_bytes()?;
        if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = out.with_extension("tmp-docx");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, out)?;
        Ok(())
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, FmtError> {
        let mut src = zip::ZipArchive::new(Cursor::new(&self.raw))
            .map_err(|e| FmtError::Parse(e.to_string()))?;
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let err = |e: zip::result::ZipError| FmtError::Other(format!("zip write: {e}"));
        for p in &self.parts {
            if !p.dirty
                && let Ok(f) = src.by_name(&p.name)
            {
                w.raw_copy_file(f).map_err(err)?;
                continue;
            }
            w.start_file(p.name.as_str(), opts).map_err(err)?;
            w.write_all(&p.data)?;
        }
        Ok(w.finish().map_err(err)?.into_inner())
    }

    /// Make sure `[Content_Types].xml` has a Default for `ext`.
    pub fn ensure_default_ct(&mut self, ext: &str, ct: &str) {
        let mut x = self.get_str("[Content_Types].xml").unwrap_or_default();
        if x.contains(&format!("Extension=\"{ext}\""))
            || x.contains(&format!("Extension=\"{}\"", ext.to_ascii_uppercase()))
        {
            return;
        }
        if let Some(at) = x.rfind("</Types>") {
            x.insert_str(
                at,
                &format!("<Default Extension=\"{ext}\" ContentType=\"{ct}\"/>"),
            );
            self.set("[Content_Types].xml", x.into_bytes());
        }
    }

    /// Make sure `[Content_Types].xml` has an Override for `/part`.
    pub fn ensure_override_ct(&mut self, part: &str, ct: &str) {
        let mut x = self.get_str("[Content_Types].xml").unwrap_or_default();
        if x.contains(&format!("PartName=\"/{part}\"")) {
            return;
        }
        if let Some(at) = x.rfind("</Types>") {
            x.insert_str(
                at,
                &format!("<Override PartName=\"/{part}\" ContentType=\"{ct}\"/>"),
            );
            self.set("[Content_Types].xml", x.into_bytes());
        }
    }

    /// Add a relationship to `source`'s rels part; returns the new id.
    pub fn add_rel(&mut self, source: &str, ty: &str, target: &str, external: bool) -> String {
        let name = rels_name(source);
        let mut x = self.get_str(&name).unwrap_or_else(|| {
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"></Relationships>".into()
        });
        let used: Vec<String> = rels_entries(&x).into_iter().map(|r| r.id).collect();
        let mut n = used.len() + 1;
        let id = loop {
            let c = format!("rIdT{n}");
            if !used.contains(&c) {
                break c;
            }
            n += 1;
        };
        let mode = if external {
            " TargetMode=\"External\""
        } else {
            ""
        };
        let rel = format!(
            "<Relationship Id=\"{id}\" Type=\"{ty}\" Target=\"{}\"{mode}/>",
            xml_escape(target)
        );
        match x.rfind("</Relationships>") {
            Some(at) => x.insert_str(at, &rel),
            None => x = x.replace("/>", &format!(">{rel}</Relationships>")),
        }
        self.set(&name, x.into_bytes());
        id
    }
}

/// `word/_rels/document.xml.rels` for `word/document.xml`.
pub(crate) fn rels_name(part: &str) -> String {
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

/// Resolve a relationship target relative to its source part.
pub(crate) fn resolve(source: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_string();
    }
    let mut segs: Vec<&str> = source
        .rsplit_once('/')
        .map(|(d, _)| d.split('/').collect())
        .unwrap_or_default();
    for s in target.split('/') {
        match s {
            ".." => {
                segs.pop();
            }
            "." | "" => {}
            s => segs.push(s),
        }
    }
    segs.join("/")
}

pub(crate) struct Rel {
    pub id: String,
    pub ty: String,
    pub target: String,
    pub external: bool,
}

/// Parse a `.rels` part.
pub(crate) fn rels_entries(xml: &str) -> Vec<Rel> {
    use quick_xml::events::Event;
    let mut r = quick_xml::Reader::from_str(xml);
    let mut out = Vec::new();
    loop {
        match r.read_event() {
            Ok(Event::Empty(e)) | Ok(Event::Start(e))
                if e.local_name().as_ref() == "Relationship" =>
            {
                let mut rel = Rel {
                    id: String::new(),
                    ty: String::new(),
                    target: String::new(),
                    external: false,
                };
                for a in e.attributes().flatten() {
                    let v = a
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map(|c| c.into_owned())
                        .unwrap_or_default();
                    match a.key.as_ref() {
                        "Id" => rel.id = v,
                        "Type" => rel.ty = v,
                        "Target" => rel.target = v,
                        "TargetMode" => rel.external = v == "External",
                        _ => {}
                    }
                }
                out.push(rel);
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

pub(crate) fn xml_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c => o.push(c),
        }
    }
    o
}

const CORE_CT: &str = "application/vnd.openxmlformats-package.core-properties+xml";
const CORE_REL: &str =
    "http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties";

/// Set Dublin Core properties in `docProps/core.xml` (created if missing). `fields` are (element, value), e.g.
/// ("dc:title", "Report"). Returns the names set.
pub(crate) fn set_core_properties(pkg: &mut Package, fields: &[(&str, String)]) -> Vec<String> {
    let name = pkg
        .get_str("_rels/.rels")
        .and_then(|r| {
            rels_entries(&r)
                .into_iter()
                .find(|r| r.ty == CORE_REL)
                .map(|r| r.target.trim_start_matches('/').to_string())
        })
        .unwrap_or_else(|| "docProps/core.xml".into());
    let mut x = pkg.get_str(&name).unwrap_or_default();
    if !x.contains("coreProperties") {
        x = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:dcterms=\"http://purl.org/dc/terms/\" xmlns:dcmitype=\"http://purl.org/dc/dcmitype/\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"></cp:coreProperties>".into();
        pkg.ensure_override_ct(&name, CORE_CT);
        if pkg
            .get_str("_rels/.rels")
            .is_some_and(|r| !r.contains(CORE_REL))
        {
            pkg.add_rel("", CORE_REL, &name, false);
        }
    }
    let mut set = Vec::new();
    for (el, val) in fields {
        let v = xml_escape(val);
        let open = format!("<{el}>");
        let close = format!("</{el}>");
        let empty = format!("<{el}/>");
        if let (Some(a), Some(b)) = (x.find(&open), x.find(&close)) {
            if a < b {
                x.replace_range(a + open.len()..b, &v);
            }
        } else if let Some(a) = x.find(&empty) {
            x.replace_range(a..a + empty.len(), &format!("{open}{v}{close}"));
        } else if let Some(at) = x.rfind("</cp:coreProperties>") {
            x.insert_str(at, &format!("{open}{v}{close}"));
        }
        set.push(el.to_string());
    }
    pkg.set(&name, x.into_bytes());
    set
}

/// Main document content types.
pub(crate) const CT_DOCX: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml";
pub(crate) const CT_DOTX: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml";
