//! Microsoft Office formats (contract: docs/design/office-formats-contract.md).
//!
//! `register` adds the read/edit formats to the `formats` registry; `create` writes a new file from a JSON spec
//! (the `office_create` tool). Lanes own `xlsx/`, `docx/` and `pptx/`; this file is the contract's and changes
//! only at integration.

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
