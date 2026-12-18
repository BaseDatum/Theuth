//! Microsoft Office formats (contract: docs/design/office-formats-contract.md).
//!
//! `register` adds the read/edit formats to the `formats` registry; `create` writes a new file from a JSON spec
//! (the `office_create` tool). Lanes own `xlsx/`, `docx/` and `pptx/`; this file is the contract's and changes
//! only at integration.

use std::collections::HashSet;
use std::io::{Cursor, Read};
use std::path::Path;

use formats::{FmtError, Registry};
use serde_json::Value;

pub mod docx;
pub mod pptx;
pub mod xlsx;

/// Register every Office format.
pub fn register(reg: &mut Registry) {
    xlsx::register(reg);
    docx::register(reg);
    pptx::register(reg);
}

/// Which kind of file `create` writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OfficeKind {
    /// Excel workbook (`.xlsx`; `.xltx` when `out` ends so).
    Xlsx,
    /// Word document (`.docx`; `.dotx` when `out` ends so).
    Docx,
    /// PowerPoint deck (`.pptx`; `.potx`/`.ppsx` when `out` ends so).
    Pptx,
}

impl OfficeKind {
    /// The default extension.
    pub fn ext(self) -> &'static str {
        match self {
            OfficeKind::Xlsx => "xlsx",
            OfficeKind::Docx => "docx",
            OfficeKind::Pptx => "pptx",
        }
    }
}

/// What `create` wrote.
#[derive(Debug, Default, serde::Serialize)]
pub struct CreateReport {
    /// Counts and names for the agent: `{"sheets": 2, "charts": 1}`, `{"paragraphs": 12, "tables": 1}`, ...
    pub summary: Value,
    /// Non-fatal notes (an unknown style name, an image that could not be read and was skipped).
    pub warnings: Vec<String>,
}

/// Write a new `kind` file at `out` from `spec` (schemas: `spec_schema`). Must not panic on bad specs.
pub fn create(kind: OfficeKind, spec: &Value, out: &Path) -> Result<CreateReport, FmtError> {
    match kind {
        OfficeKind::Xlsx => xlsx::create(spec, out),
        OfficeKind::Docx => docx::create(spec, out),
        OfficeKind::Pptx => pptx::create(spec, out),
    }
}

/// JSON Schema of `create`'s `spec` for `kind` (agents read it: make it good).
pub fn spec_schema(kind: OfficeKind) -> Value {
    match kind {
        OfficeKind::Xlsx => xlsx::spec_schema(),
        OfficeKind::Docx => docx::spec_schema(),
        OfficeKind::Pptx => pptx::spec_schema(),
    }
}

/// Structure check of an OOXML package (contract §9c): every part `[Content_Types].xml` names and every internal
/// relationship target exists, and every `.xml`/`.rels` part parses. Returns the number of parts in the package.
pub fn check_package(bytes: &[u8]) -> Result<usize, String> {
    let mut z =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("not a zip package: {e}"))?;
    let names: HashSet<String> = z
        .file_names()
        .map(|n| n.map(|s| s.into_owned()))
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    let mut read = |n: &str| -> Result<String, String> {
        let mut s = String::new();
        z.by_name(n)
            .map_err(|e| format!("{n}: {e}"))?
            .read_to_string(&mut s)
            .map_err(|e| format!("{n}: {e}"))?;
        Ok(s)
    };
    let ct = read("[Content_Types].xml")?;
    let mut xml = Vec::new();
    for n in names
        .iter()
        .filter(|n| n.ends_with(".xml") || n.ends_with(".rels"))
    {
        xml.push((n.clone(), read(n)?));
    }
    for (n, x) in &xml {
        let mut r = quick_xml::Reader::from_str(x);
        loop {
            match r.read_event() {
                Ok(quick_xml::events::Event::Eof) => break,
                Ok(_) => {}
                Err(e) => return Err(format!("{n} does not parse: {e}")),
            }
        }
    }
    for part in ct.split("PartName=\"").skip(1) {
        let p = part
            .split('"')
            .next()
            .unwrap_or_default()
            .trim_start_matches('/');
        if !names.contains(p) {
            return Err(format!("[Content_Types].xml names missing part {p}"));
        }
    }
    for (n, x) in xml.iter().filter(|(n, _)| n.ends_with(".rels")) {
        // `word/_rels/document.xml.rels` describes `word/document.xml`; targets resolve against `word/`.
        let dir = n
            .split("_rels/")
            .next()
            .unwrap_or_default()
            .trim_end_matches('/');
        for rel in x.split("<Relationship ").skip(1) {
            let tag = rel.split('>').next().unwrap_or_default();
            if tag.contains("TargetMode=\"External\"") {
                continue;
            }
            let Some(t) = tag
                .split("Target=\"")
                .nth(1)
                .and_then(|r| r.split('"').next())
            else {
                continue;
            };
            let full = match t.strip_prefix('/') {
                Some(abs) => normalize_part(abs),
                None if dir.is_empty() => normalize_part(t),
                None => normalize_part(&format!("{dir}/{t}")),
            };
            if !names.contains(&full) {
                return Err(format!("{n}: relationship target {t} ({full}) is missing"));
            }
        }
    }
    Ok(names.len())
}

/// `a/./b/../c` → `a/c` (zip part names have no leading slash).
fn normalize_part(p: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    out.join("/")
}
