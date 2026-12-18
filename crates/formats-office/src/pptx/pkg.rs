//! OPC package access for PowerPoint files: read parts, change some, write the rest back byte for byte
//! (`ZipWriter::raw_copy_file`), relationships, content types and the slide list.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Write};

use formats::FmtError;
use zip::ZipArchive;
use zip::write::SimpleFileOptions;

/// Relationship types used here.
pub const REL_SLIDE_MASTER: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster";
pub const REL_SLIDE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide";
pub const REL_LAYOUT: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout";
pub const REL_NOTES: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide";
pub const REL_NOTES_MASTER: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesMaster";
pub const REL_IMAGE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";

pub const CT_SLIDE: &str = "application/vnd.openxmlformats-officedocument.presentationml.slide+xml";
pub const CT_NOTES: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.notesSlide+xml";

/// Main-part content type for an output extension (`pptx`, `potx`, `ppsx`, `pptm`, `potm`, `ppsm`).
pub fn main_content_type(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "pptx" => {
            "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"
        }
        "potx" => "application/vnd.openxmlformats-officedocument.presentationml.template.main+xml",
        "ppsx" => "application/vnd.openxmlformats-officedocument.presentationml.slideshow.main+xml",
        "pptm" => "application/vnd.ms-powerpoint.presentation.macroEnabled.main+xml",
        "potm" => "application/vnd.ms-powerpoint.template.macroEnabled.main+xml",
        "ppsm" => "application/vnd.ms-powerpoint.slideshow.macroEnabled.main+xml",
        _ => return None,
    })
}

/// One relationship.
#[derive(Clone, Debug)]
pub struct Rel {
    pub id: String,
    pub typ: String,
    pub target: String,
    pub external: bool,
}

/// A package opened from bytes; changed parts are kept in memory until `finish`.
pub struct Pkg {
    zip: ZipArchive<Cursor<Vec<u8>>>,
    names: Vec<String>,
    changed: BTreeMap<String, Vec<u8>>,
    deleted: BTreeSet<String>,
}

fn perr(e: impl std::fmt::Display) -> FmtError {
    FmtError::Parse(format!("not a PowerPoint package: {e}"))
}

impl Pkg {
    /// Open package bytes; checks for `ppt/presentation.xml`.
    pub fn open(bytes: Vec<u8>) -> Result<Self, FmtError> {
        let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(perr)?;
        let mut names = Vec::with_capacity(zip.len());
        for i in 0..zip.len() {
            names.push(
                zip.by_index_raw(i)
                    .map_err(perr)?
                    .name()
                    .map_err(perr)?
                    .into_owned(),
            );
        }
        let pkg = Self {
            zip,
            names,
            changed: BTreeMap::new(),
            deleted: BTreeSet::new(),
        };
        if !pkg.has("ppt/presentation.xml") {
            return Err(FmtError::Parse(
                "not a PowerPoint package: ppt/presentation.xml is missing".into(),
            ));
        }
        Ok(pkg)
    }

    /// Whether `name` exists (after edits).
    pub fn has(&self, name: &str) -> bool {
        !self.deleted.contains(name)
            && (self.changed.contains_key(name) || self.names.iter().any(|n| n == name))
    }

    /// Every part name (after edits).
    pub fn part_names(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .names
            .iter()
            .filter(|n| !self.deleted.contains(*n))
            .cloned()
            .collect();
        for k in self.changed.keys() {
            if !v.contains(k) {
                v.push(k.clone());
            }
        }
        v
    }

    /// Raw bytes of a part.
    pub fn read(&mut self, name: &str) -> Result<Vec<u8>, FmtError> {
        if self.deleted.contains(name) {
            return Err(FmtError::Parse(format!("part {name} is missing")));
        }
        if let Some(b) = self.changed.get(name) {
            return Ok(b.clone());
        }
        let mut f = self
            .zip
            .by_name(name)
            .map_err(|e| FmtError::Parse(format!("part {name}: {e}")))?;
        let mut out = Vec::new();
        f.read_to_end(&mut out)
            .map_err(|e| FmtError::Parse(format!("part {name}: {e}")))?;
        Ok(out)
    }

    /// A part as UTF-8 text.
    pub fn read_str(&mut self, name: &str) -> Result<String, FmtError> {
        String::from_utf8(self.read(name)?)
            .map_err(|_| FmtError::Parse(format!("part {name} is not UTF-8")))
    }

    /// A part as text, or None when missing.
    pub fn try_str(&mut self, name: &str) -> Option<String> {
        if self.has(name) {
            self.read_str(name).ok()
        } else {
            None
        }
    }

    /// Replace or add a part.
    pub fn write(&mut self, name: &str, data: impl Into<Vec<u8>>) {
        self.deleted.remove(name);
        self.changed.insert(name.to_string(), data.into());
    }

    /// Delete a part.
    pub fn delete(&mut self, name: &str) {
        self.changed.remove(name);
        self.deleted.insert(name.to_string());
    }

    /// Serialise: unchanged parts are raw-copied (compressed bytes untouched), changed parts deflated.
    pub fn finish(&mut self) -> Result<Vec<u8>, FmtError> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let werr = |e: zip::result::ZipError| FmtError::Other(format!("zip write: {e}"));
        let mut written = BTreeSet::new();
        for i in 0..self.names.len() {
            let name = self.names[i].clone();
            if self.deleted.contains(&name) || !written.insert(name.clone()) {
                continue;
            }
            if let Some(data) = self.changed.get(&name) {
                w.start_file(name.as_str(), opts).map_err(werr)?;
                w.write_all(data)?;
            } else {
                let f = self.zip.by_index_raw(i).map_err(perr)?;
                w.raw_copy_file(f).map_err(werr)?;
            }
        }
        for (name, data) in &self.changed {
            if written.contains(name) {
                continue;
            }
            w.start_file(name.as_str(), opts).map_err(werr)?;
            w.write_all(data)?;
        }
        Ok(w.finish().map_err(werr)?.into_inner())
    }

    // ---- relationships ----

    /// Relationships of `part` (empty when it has none).
    pub fn rels(&mut self, part: &str) -> Vec<Rel> {
        let Some(xml) = self.try_str(&rels_name(part)) else {
            return Vec::new();
        };
        parse_rels(&xml)
    }

    /// Resolved target part of the first relationship of `typ` from `part`.
    pub fn rel_target(&mut self, part: &str, typ: &str) -> Option<String> {
        self.rels(part)
            .into_iter()
            .find(|r| r.typ == typ && !r.external)
            .map(|r| resolve(part, &r.target))
    }

    /// Add a relationship from `part`; returns its id.
    pub fn add_rel(&mut self, part: &str, typ: &str, target: &str) -> String {
        let rn = rels_name(part);
        let xml = self.try_str(&rn).unwrap_or_else(|| {
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"></Relationships>".to_string()
        });
        let existing = parse_rels(&xml);
        let mut n = existing.len() + 1;
        while existing.iter().any(|r| r.id == format!("rId{n}")) {
            n += 1;
        }
        let id = format!("rId{n}");
        let el = format!(
            "<Relationship Id=\"{id}\" Type=\"{typ}\" Target=\"{}\"/>",
            xml_escape(target)
        );
        let xml = insert_before_close(&xml, "</Relationships>", &el)
            .unwrap_or_else(|| xml.replace("/>", &format!("/>{el}")));
        self.write(&rn, xml);
        id
    }

    /// Remove the relationship `id` from `part`.
    pub fn remove_rel(&mut self, part: &str, id: &str) {
        let rn = rels_name(part);
        if let Some(xml) = self.try_str(&rn)
            && let Some(out) = remove_element_with_attr(&xml, "<Relationship ", "Id", id)
        {
            self.write(&rn, out);
        }
    }

    // ---- content types ----

    /// Add an Override for `/part`.
    pub fn add_override(&mut self, part: &str, ct: &str) {
        let Ok(xml) = self.read_str("[Content_Types].xml") else {
            return;
        };
        let pn = format!("/{part}");
        if xml.contains(&format!("PartName=\"{pn}\"")) {
            return;
        }
        let el = format!("<Override PartName=\"{pn}\" ContentType=\"{ct}\"/>");
        if let Some(x) = insert_before_close(&xml, "</Types>", &el) {
            self.write("[Content_Types].xml", x);
        }
    }

    /// Remove the Override for `/part`.
    pub fn remove_override(&mut self, part: &str) {
        let Ok(xml) = self.read_str("[Content_Types].xml") else {
            return;
        };
        if let Some(x) =
            remove_element_with_attr(&xml, "<Override ", "PartName", &format!("/{part}"))
        {
            self.write("[Content_Types].xml", x);
        }
    }

    /// Ensure a Default entry for an extension.
    pub fn ensure_default(&mut self, ext: &str, ct: &str) {
        let Ok(xml) = self.read_str("[Content_Types].xml") else {
            return;
        };
        let lower = xml.to_ascii_lowercase();
        if lower.contains(&format!("extension=\"{}\"", ext.to_ascii_lowercase())) {
            return;
        }
        let el = format!("<Default Extension=\"{ext}\" ContentType=\"{ct}\"/>");
        if let Some(x) = insert_before_close(&xml, "</Types>", &el) {
            self.write("[Content_Types].xml", x);
        }
    }

    /// Set the main part's content type (`/ppt/presentation.xml`) for an output extension; true when changed.
    pub fn set_main_content_type(&mut self, ext: &str) -> bool {
        let Some(ct) = main_content_type(ext) else {
            return false;
        };
        let Ok(xml) = self.read_str("[Content_Types].xml") else {
            return false;
        };
        let Some(pos) = xml.find("PartName=\"/ppt/presentation.xml\"") else {
            return false;
        };
        let start = xml[..pos].rfind('<').unwrap_or(0);
        let end = pos + xml[pos..].find('>').map(|e| e + 1).unwrap_or(0);
        let el = format!("<Override PartName=\"/ppt/presentation.xml\" ContentType=\"{ct}\"/>");
        if xml[start..end] == el {
            return false;
        }
        let out = format!("{}{}{}", &xml[..start], el, &xml[end..]);
        self.write("[Content_Types].xml", out);
        true
    }

    // ---- slides ----

    /// The slide list in show order: (sldId id, rel id, part name).
    pub fn slides(&mut self) -> Result<Vec<(u32, String, String)>, FmtError> {
        let pres = self.read_str("ppt/presentation.xml")?;
        let rels = self.rels("ppt/presentation.xml");
        let mut out = Vec::new();
        let Some(lst) = section(&pres, "sldIdLst") else {
            return Ok(out);
        };
        for el in elements(lst, "sldId") {
            let id = attr(el, "id").and_then(|v| v.parse().ok()).unwrap_or(0);
            let Some(rid) = attr(el, "r:id") else {
                continue;
            };
            let Some(rel) = rels.iter().find(|r| r.id == rid) else {
                return Err(FmtError::Parse(format!(
                    "slide relationship {rid} is missing"
                )));
            };
            out.push((
                id,
                rid.to_string(),
                resolve("ppt/presentation.xml", &rel.target),
            ));
        }
        Ok(out)
    }

    /// Write a new `<p:sldIdLst>` in this order (entries are `(id, rel id)`).
    pub fn set_slide_list(&mut self, entries: &[(u32, String)]) -> Result<(), FmtError> {
        let pres = self.read_str("ppt/presentation.xml")?;
        let inner: String = entries
            .iter()
            .map(|(id, rid)| format!("<p:sldId id=\"{id}\" r:id=\"{rid}\"/>"))
            .collect();
        let new_lst = if entries.is_empty() {
            String::new()
        } else {
            format!("<p:sldIdLst>{inner}</p:sldIdLst>")
        };
        let out = if let Some((s, e)) = section_span(&pres, "p:sldIdLst") {
            format!("{}{}{}", &pres[..s], new_lst, &pres[e..])
        } else {
            // After the last of sldMasterIdLst / notesMasterIdLst / handoutMasterIdLst.
            let mut at = None;
            for tag in [
                "p:handoutMasterIdLst",
                "p:notesMasterIdLst",
                "p:sldMasterIdLst",
            ] {
                if let Some((_, e)) = section_span(&pres, tag) {
                    at = Some(e);
                    break;
                }
            }
            let at =
                at.ok_or_else(|| FmtError::Parse("presentation.xml has no sldMasterIdLst".into()))?;
            format!("{}{}{}", &pres[..at], new_lst, &pres[at..])
        };
        self.write("ppt/presentation.xml", out);
        Ok(())
    }

    /// Renumber `presentation.xml.rels` the way PowerPoint (and ppt-rs's validator) lays it out: slide masters
    /// first, then the slides in show order, then everything else; every `r:id` in presentation.xml follows.
    pub fn normalize_presentation_rels(&mut self) -> Result<(), FmtError> {
        let rels = self.rels("ppt/presentation.xml");
        let order: Vec<String> = self.slides()?.into_iter().map(|s| s.1).collect();
        let mut sorted: Vec<&Rel> = rels.iter().filter(|r| r.typ == REL_SLIDE_MASTER).collect();
        for rid in &order {
            sorted.extend(rels.iter().filter(|r| &r.id == rid));
        }
        sorted.extend(
            rels.iter()
                .filter(|r| r.typ != REL_SLIDE_MASTER && !order.contains(&r.id)),
        );
        let map: BTreeMap<&str, String> = sorted
            .iter()
            .enumerate()
            .map(|(i, r)| (r.id.as_str(), format!("rId{}", i + 1)))
            .collect();
        let mut xml = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
        );
        for r in &sorted {
            let mode = if r.external {
                " TargetMode=\"External\""
            } else {
                ""
            };
            xml.push_str(&format!(
                "<Relationship Id=\"{}\" Type=\"{}\" Target=\"{}\"{mode}/>",
                map[r.id.as_str()],
                r.typ,
                xml_escape(&r.target)
            ));
        }
        xml.push_str("</Relationships>");
        let pres = self.read_str("ppt/presentation.xml")?;
        let mut out = String::with_capacity(pres.len());
        let mut i = 0;
        while let Some(off) = pres[i..].find("r:id=\"") {
            let s = i + off + 6;
            out.push_str(&pres[i..s]);
            let e = pres[s..].find('"').map(|e| e + s).unwrap_or(s);
            let old = &pres[s..e];
            out.push_str(map.get(old).map(String::as_str).unwrap_or(old));
            i = e;
        }
        out.push_str(&pres[i..]);
        self.write("ppt/_rels/presentation.xml.rels", xml);
        self.write("ppt/presentation.xml", out);
        Ok(())
    }

    /// A fresh part name `<dir><stem>N.<ext>`.
    pub fn fresh_name(&self, dir: &str, stem: &str, ext: &str) -> String {
        let mut n = 1;
        loop {
            let name = format!("{dir}{stem}{n}.{ext}");
            if !self.has(&name) {
                return name;
            }
            n += 1;
        }
    }
}

/// `ppt/slides/slide1.xml` → `ppt/slides/_rels/slide1.xml.rels`.
pub fn rels_name(part: &str) -> String {
    match part.rfind('/') {
        Some(i) => format!("{}/_rels/{}.rels", &part[..i], &part[i + 1..]),
        None => format!("_rels/{part}.rels"),
    }
}

/// Resolve a relationship target relative to its source part.
pub fn resolve(source: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_string();
    }
    let mut parts: Vec<&str> = source.split('/').collect();
    parts.pop();
    for seg in target.split('/') {
        match seg {
            ".." => {
                parts.pop();
            }
            "." | "" => {}
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// Relative target from `source`'s folder to `target` (both package names).
pub fn relative(source: &str, target: &str) -> String {
    let src: Vec<&str> = source.split('/').collect();
    let src_dir = &src[..src.len().saturating_sub(1)];
    let tgt: Vec<&str> = target.split('/').collect();
    let mut common = 0;
    while common < src_dir.len() && common + 1 < tgt.len() && src_dir[common] == tgt[common] {
        common += 1;
    }
    let mut out: Vec<String> = vec!["..".to_string(); src_dir.len() - common];
    out.extend(tgt[common..].iter().map(|s| s.to_string()));
    out.join("/")
}

/// Parse a .rels document.
pub fn parse_rels(xml: &str) -> Vec<Rel> {
    elements(xml, "Relationship")
        .into_iter()
        .filter_map(|el| {
            Some(Rel {
                id: attr(el, "Id")?.to_string(),
                typ: attr(el, "Type")?.to_string(),
                target: xml_unescape(attr(el, "Target")?),
                external: attr(el, "TargetMode") == Some("External"),
            })
        })
        .collect()
}

// ---- small string-level XML helpers (attributes, elements by local name) ----

/// Every start/empty tag `<…name …>` (prefix optional) in `xml`, as the tag text.
pub fn elements<'a>(xml: &'a str, local: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = xml[i..].find('<') {
        let s = i + off;
        let Some(eoff) = xml[s..].find('>') else {
            break;
        };
        let tag = &xml[s..s + eoff + 1];
        i = s + 1;
        let body = &tag[1..];
        if body.starts_with('/') || body.starts_with('?') || body.starts_with('!') {
            continue;
        }
        let name_end = body
            .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
            .unwrap_or(body.len());
        let name = &body[..name_end];
        let lname = name.rsplit(':').next().unwrap_or(name);
        if lname == local {
            out.push(tag);
        }
    }
    out
}

/// Attribute value (raw, still escaped) from a tag's text.
pub fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut i = 0;
    while let Some(off) = tag[i..].find(name) {
        let s = i + off;
        i = s + name.len();
        let before_ok = s > 0 && tag.as_bytes()[s - 1].is_ascii_whitespace();
        let rest = &tag[s + name.len()..];
        if before_ok && let Some(r) = rest.strip_prefix("=\"") {
            return r.find('"').map(|e| &r[..e]);
        }
    }
    None
}

/// The inner text of the first `<…local …>…</…local>` (prefix optional).
pub fn section<'a>(xml: &'a str, local: &str) -> Option<&'a str> {
    let tag = elements(xml, local).into_iter().next()?;
    let start = tag.as_ptr() as usize - xml.as_ptr() as usize + tag.len();
    if tag.ends_with("/>") {
        return Some("");
    }
    let qname = tag[1..]
        .split(|c: char| c.is_whitespace() || c == '>')
        .next()?;
    let close = format!("</{qname}>");
    let end = xml[start..].find(&close)? + start;
    Some(&xml[start..end])
}

/// Byte span of the whole element `<qname …>…</qname>` or `<qname …/>`.
pub fn section_span(xml: &str, qname: &str) -> Option<(usize, usize)> {
    let open = format!("<{qname}");
    let mut i = 0;
    loop {
        let s = xml[i..].find(&open)? + i;
        let after = xml.as_bytes().get(s + open.len()).copied()?;
        if after == b'>' || after == b'/' || after.is_ascii_whitespace() {
            let gt = xml[s..].find('>')? + s;
            if xml.as_bytes()[gt - 1] == b'/' {
                return Some((s, gt + 1));
            }
            let close = format!("</{qname}>");
            let e = xml[gt..].find(&close)? + gt + close.len();
            return Some((s, e));
        }
        i = s + open.len();
    }
}

fn insert_before_close(xml: &str, close: &str, el: &str) -> Option<String> {
    let pos = xml.rfind(close)?;
    Some(format!("{}{}{}", &xml[..pos], el, &xml[pos..]))
}

fn remove_element_with_attr(xml: &str, open: &str, name: &str, value: &str) -> Option<String> {
    let mut i = 0;
    while let Some(off) = xml[i..].find(open) {
        let s = i + off;
        let e = xml[s..].find("/>")? + s + 2;
        if attr(&xml[s..e], name) == Some(value) {
            return Some(format!("{}{}", &xml[..s], &xml[e..]));
        }
        i = e;
    }
    None
}

/// Escape text for XML content and attributes.
pub fn xml_escape(s: &str) -> String {
    quick_xml::escape::escape(s).into_owned()
}

/// Unescape XML text; returns the input on malformed entities.
pub fn xml_unescape(s: &str) -> String {
    quick_xml::escape::unescape(s)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| s.to_string())
}
