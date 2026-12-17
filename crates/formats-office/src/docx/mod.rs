//! Word: create (docx-rs), edit (package-level XML), read/convert docx/dotx/dotm. Lane docx owns this directory.

use std::path::Path;

use formats::{FmtError, Registry};
use serde_json::{Value, json};

use crate::CreateReport;

/// Register this lane's formats.
pub fn register(_reg: &mut Registry) {}

/// Write a new file at `out` from `spec`.
pub fn create(_spec: &Value, _out: &Path) -> Result<CreateReport, FmtError> {
    Err(FmtError::Unsupported("docx create is not built yet".into()))
}

/// JSON Schema of `create`'s spec.
pub fn spec_schema() -> Value {
    json!({"type": "object"})
}
