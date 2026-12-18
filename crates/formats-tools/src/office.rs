//! `office_create`: write a new Excel, Word or PowerPoint file from a JSON spec (`formats_office::create`; contract
//! docs/design/office-formats-contract.md §4–5). Reading, converting and editing existing Office files stay with
//! the `file_*` tools.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use formats::FmtError;
use formats_office::OfficeKind;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::{DEFAULT_TIMEOUT_SECS, MAX_TIMEOUT_SECS, structured_out};

/// Which kind of Office file to create.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CreateKind {
    /// Excel workbook (.xlsx; .xltx when `path` ends so).
    Xlsx,
    /// Word document (.docx; .dotx when `path` ends so).
    Docx,
    /// PowerPoint deck (.pptx; .potx / .ppsx when `path` ends so).
    Pptx,
}

impl From<CreateKind> for OfficeKind {
    fn from(k: CreateKind) -> Self {
        match k {
            CreateKind::Xlsx => OfficeKind::Xlsx,
            CreateKind::Docx => OfficeKind::Docx,
            CreateKind::Pptx => OfficeKind::Pptx,
        }
    }
}

impl CreateKind {
    /// Extensions `path` may end in for this kind (the lane decides template/show variants from it).
    fn extensions(self) -> &'static [&'static str] {
        match self {
            CreateKind::Xlsx => &["xlsx", "xltx", "xlsm", "xltm"],
            CreateKind::Docx => &["docx", "dotx", "docm", "dotm"],
            CreateKind::Pptx => &["pptx", "potx", "ppsx", "pptm", "potm", "ppsm"],
        }
    }

    /// File stem when neither `path` nor the spec's `properties.title` names one.
    fn default_stem(self) -> &'static str {
        match self {
            CreateKind::Xlsx => "workbook",
            CreateKind::Docx => "document",
            CreateKind::Pptx => "presentation",
        }
    }
}

/// `office_create` arguments.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct OfficeCreateArgs {
    /// What to write: "xlsx" (Excel), "docx" (Word) or "pptx" (PowerPoint).
    pub kind: CreateKind,
    /// The content, as a JSON object. xlsx: `{sheets: [{name, rows, cells, columns, charts, tables, ...}]}`; docx:
    /// `{blocks: [{heading, level} | {paragraph} | {list} | {table} | {image} | {page_break} | {toc}], header,
    /// footer}`; pptx: `{slides: [{layout, title, bullets | table | chart | image, notes}], template?}`. Call with
    /// an empty spec to get the full JSON Schema for `kind`.
    #[serde(default)]
    pub spec: Option<Value>,
    /// Absolute path to write (its extension picks a variant, e.g. .xltx / .dotx / .potx). Default:
    /// `<data_dir>/artifacts/formats/<session>/<title or kind>.<ext>`.
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Replace `path` when it already exists (destructive: asks for approval). Without it an existing path is
    /// refused.
    #[serde(default)]
    pub overwrite: bool,
    /// Deadline in seconds (default 120, at most 600).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// The `office_create` tool.
pub struct OfficeCreateTool;

#[async_trait::async_trait]
impl Tool for OfficeCreateTool {
    const NAME: &'static str = "office_create";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    const RISK_PER_CALL: bool = true;
    type Args = OfficeCreateArgs;

    fn risk_for(&self, _session: runtime::SessionId, a: &OfficeCreateArgs) -> Risk {
        if a.overwrite && a.path.as_deref().is_some_and(Path::exists) {
            Risk::Destructive
        } else {
            Self::RISK
        }
    }

    fn description(&self) -> String {
        "Create a new Microsoft Office file natively (no Office/LibreOffice needed): an Excel workbook (kind \"xlsx\": \
         sheets, formulas, number formats, styles, merged cells, tables, charts, frozen panes), a Word document \
         (\"docx\": headings, styled runs, links, lists, tables, images, header/footer, page breaks, TOC) or a \
         PowerPoint deck (\"pptx\": title/bullets/two-column/image/table/chart slides, speaker notes, an optional \
         .potx template with {{key}} fill). Pass `spec` (JSON object); call with an empty spec to get its JSON Schema. \
         The file is written to <data_dir>/artifacts/formats/<session>/<title>.<ext> unless `path` (absolute) is \
         given; an existing `path` is refused unless `overwrite: true` (destructive: needs approval). Returns {path, \
         kind, summary, warnings}. Read it back with file_inspect/file_query, convert with file_convert, change it \
         later with file_edit{args: {ops}}, and show it to the user with show{path}."
            .to_owned()
    }

    async fn call(&self, a: OfficeCreateArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(create(a, &cx).await)
    }
}

/// Whether the spec carries no content (absent, null, `{}`), so the agent needs the schema first.
fn spec_is_empty(spec: Option<&Value>) -> bool {
    match spec {
        None | Some(Value::Null) => true,
        Some(Value::Object(m)) => m.is_empty(),
        Some(_) => false,
    }
}

/// `Quarterly report: Q4/2026` → `Quarterly-report-Q4-2026` (file-name safe, at most 60 chars).
fn slug(title: &str) -> String {
    let mut s = String::new();
    for c in title.chars() {
        if c.is_alphanumeric() || c == '_' || c == '.' {
            s.push(c);
        } else if !s.ends_with('-') {
            s.push('-');
        }
        if s.chars().count() >= 60 {
            break;
        }
    }
    s.trim_matches(|c| c == '-' || c == '.').to_owned()
}

/// `<dir>/<stem>.<ext>`, or `<stem>-2`, `-3`, … when that exists.
fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("{stem}-{n}.{ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

/// Where the default output goes for this session.
pub fn default_dir(cx: &ToolCx) -> PathBuf {
    cx.resources
        .dir("artifacts")
        .join("formats")
        .join(cx.session.to_string())
}

/// Resolve the output path, or say why the call is refused.
fn target(a: &OfficeCreateArgs, spec: &Value, cx: &ToolCx) -> Result<PathBuf, String> {
    let kind = a.kind;
    let ext = OfficeKind::from(kind).ext();
    let Some(p) = a.path.as_ref().filter(|p| !p.as_os_str().is_empty()) else {
        let title = spec
            .pointer("/properties/title")
            .and_then(Value::as_str)
            .map(slug)
            .unwrap_or_default();
        let stem = if title.is_empty() {
            kind.default_stem()
        } else {
            title.as_str()
        };
        return Ok(unique_path(&default_dir(cx), stem, ext));
    };
    if !p.is_absolute() {
        return Err(format!("`path` must be absolute, got {}", p.display()));
    }
    let p = match p
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
    {
        None => p.with_extension(ext),
        Some(e) if kind.extensions().contains(&e.as_str()) => p.clone(),
        Some(e) => {
            return Err(format!(
                "`path` ends in .{e}, which is not a {ext} file; use one of .{}",
                kind.extensions().join(", .")
            ));
        }
    };
    if p.is_dir() {
        return Err(format!("`path` {} is a directory", p.display()));
    }
    if p.exists() && !a.overwrite {
        return Err(format!(
            "{} already exists; pass overwrite: true to replace it, or another `path` (or edit it with file_edit)",
            p.display()
        ));
    }
    Ok(p)
}

/// A sibling scratch name with the same extension (lanes pick the variant from it), so a failed or late create
/// never leaves a half-written file at `out`.
fn scratch_path(out: &Path) -> PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let stem = out
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = out
        .extension()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    out.with_file_name(format!(".{stem}.theuth-{}-{n}.{ext}", std::process::id()))
}

async fn create(a: OfficeCreateArgs, cx: &ToolCx) -> ToolOutput {
    let kind = a.kind;
    let ok = OfficeKind::from(kind);
    let ext = ok.ext();
    if spec_is_empty(a.spec.as_ref()) {
        let schema = formats_office::spec_schema(ok);
        return ToolOutput {
            structured: Some(json!({"kind": ext, "spec_schema": schema})),
            ..ToolOutput::err(format!(
                "office_create {ext}: `spec` is empty. Pass a spec object matching this JSON Schema:\n{schema}"
            ))
        };
    }
    let spec = a.spec.clone().unwrap_or_default();
    let out = match target(&a, &spec, cx) {
        Ok(p) => p,
        Err(m) => return ToolOutput::err(format!("office_create {ext}: {m}")),
    };
    let secs = a
        .timeout_secs
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .clamp(1, MAX_TIMEOUT_SECS);
    let abandoned = Arc::new(AtomicBool::new(false));
    let flag = abandoned.clone();
    let dest = out.clone();
    let task =
        tokio::task::spawn_blocking(move || -> Result<formats_office::CreateReport, FmtError> {
            if let Some(dir) = dest.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let scratch = scratch_path(&dest);
            let r = formats_office::create(ok, &spec, &scratch);
            let r = r.and_then(|rep| {
                if flag.load(Ordering::Acquire) {
                    return Err(FmtError::Timeout);
                }
                std::fs::rename(&scratch, &dest)?;
                Ok(rep)
            });
            if r.is_err() {
                let _ = std::fs::remove_file(&scratch);
            }
            r
        });
    let outcome = match tokio::time::timeout(Duration::from_secs(secs), task).await {
        Err(_) => {
            abandoned.store(true, Ordering::Release);
            Err(FmtError::Timeout)
        }
        Ok(Err(join)) => {
            let msg = if join.is_panic() {
                let p = join.into_panic();
                p.downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".into())
            } else {
                "worker cancelled".into()
            };
            Err(FmtError::Other(format!("the {ext} writer crashed: {msg}")))
        }
        Ok(Ok(r)) => r,
    };
    match outcome {
        Ok(rep) => {
            let mut v =
                json!({"path": out, "kind": ext, "summary": rep.summary, "warnings": rep.warnings});
            if let Ok(m) = std::fs::metadata(&out) {
                v["bytes"] = json!(m.len());
            }
            structured_out(v)
        }
        Err(FmtError::Args(m)) => ToolOutput::err(format!(
            "office_create {ext}: bad spec: {m}. Call office_create{{kind: \"{ext}\"}} with an empty spec for the JSON Schema."
        )),
        Err(FmtError::Timeout) => ToolOutput::err(format!(
            "office_create {ext}: timed out after {secs} s. Pass a larger timeout_secs (max {MAX_TIMEOUT_SECS}) or a smaller spec."
        )),
        Err(e) => ToolOutput::err(format!("office_create {ext} {}: {e}", out.display())),
    }
}
