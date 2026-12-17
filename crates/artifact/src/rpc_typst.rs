// `typst_render` takes six named params plus the connection's extensions; the RPC macro's
// generated server method trips the argument-count lint.
#![allow(clippy::too_many_arguments)]

//! Typst display surfaces (design doc 250 §2, §3, §6), RPC owner `typst`: stateless compile for
//! fences, live `.typ` document sessions over [`typeset::sessions`], export and data-bound
//! template render into artifacts, and the `typst_render` tool. Compiles run on the blocking pool.
//!
//! Artifact references (`artifact` params) accept a record `call_id`, an artifact `id` or a
//! `name`; all resolve to the latest version of that `(session, name)`. Results name artifacts by
//! `id`. A document's root directory (relative `#image`/`#read`) is the directory of the newest
//! version shown from a `path` (`Artifact::origin`), read in place, never copied.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, failed, owner, send};
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};
use typeset::{CompileOutput, CompileRequest, Diag, ExportFormat, Layout, Theme, VirtualFile};

use crate::rpc_support::artifact;
use crate::tools::ShowArgs;
use crate::{Artifact, Commit, EXPORT_SESSION, GetRecord, List, Show, kind};

/// `typst_doc_open` result.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypstDocOpened {
    /// Session id for update/save/jump/export/close.
    pub session: String,
    /// The artifact id opened (the latest version of its name).
    pub artifact: String,
    /// That artifact's version.
    pub version: u32,
    /// Artifact name (`report.typ`).
    pub name: String,
    /// The Typst source.
    pub source: String,
    /// First compile, full SVGs.
    pub output: CompileOutput,
}

/// `typst_doc_save` result: the new artifact version.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypstDocSaved {
    /// New artifact id.
    pub artifact: String,
    /// New version number.
    pub version: u32,
}

/// `typst_doc_jump` result: 1-based position in the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypstJump {
    /// 1-based line.
    pub line: u32,
    /// 1-based column.
    pub col: u32,
}

/// `typst_export` result.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypstExported {
    /// The first stored artifact's id (PNG/SVG store one artifact per page).
    pub artifact: String,
    /// Its name.
    pub name: String,
    /// Engine-local files, one per stored artifact.
    pub paths: Vec<String>,
}

/// `typst_render` result.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypstRendered {
    /// The first stored artifact's id; empty when the template did not compile.
    pub artifact: String,
    /// Engine-local files of the output.
    pub paths: Vec<String>,
    /// Page count.
    pub pages: u32,
    /// Compile errors and warnings, located in the template.
    pub diagnostics: Vec<Diag>,
}

/// Typst RPC methods.
#[rpc_core_macros::rpc_descriptors(owner = "typst", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait TypstApi {
    /// Compile `source` to SVG pages (cached by request hash). `layout` `inline` = content-sized
    /// transparent page for chat fences; `theme` = colours/fonts; `files` = virtual files
    /// (`data.json`) next to the source; `inputs` = `sys.inputs`.
    #[method(name = "typst_compile", with_extensions)]
    async fn typst_compile(
        &self,
        source: String,
        layout: Layout,
        theme: Option<Theme>,
        inputs: Option<BTreeMap<String, String>>,
        files: Option<Vec<VirtualFile>>,
    ) -> RpcResult<CompileOutput>;

    /// Open a `.typ` artifact (call id, id or name; always its latest version) as a live session.
    #[method(name = "typst_doc_open", with_extensions)]
    async fn typst_doc_open(
        &self,
        artifact: String,
        theme: Option<Theme>,
    ) -> RpcResult<TypstDocOpened>;

    /// Replace the session's source (full text) and recompile; pages the client already holds
    /// come back with `svg: ""`.
    #[method(name = "typst_doc_update", with_extensions)]
    async fn typst_doc_update(&self, session: String, source: String) -> RpcResult<CompileOutput>;

    /// Store the session's source as a new version of its artifact.
    #[method(name = "typst_doc_save", with_extensions)]
    async fn typst_doc_save(&self, session: String) -> RpcResult<TypstDocSaved>;

    /// Source position under a click at (`xPt`, `yPt`) on 0-based `page`; `null` = no source there.
    #[method(name = "typst_doc_jump", with_extensions)]
    async fn typst_doc_jump(
        &self,
        session: String,
        page: u32,
        #[argument(rename = "xPt")] x_pt: f64,
        #[argument(rename = "yPt")] y_pt: f64,
    ) -> RpcResult<Option<TypstJump>>;

    /// Close a session.
    #[method(name = "typst_doc_close", with_extensions)]
    async fn typst_doc_close(&self, session: String) -> RpcResult<()>;

    /// Export a session (its last good compile) or a `source` to `pdf`/`png`/`svg` and store it as
    /// an artifact; `page` (0-based) picks one page for png/svg, `scale` = PNG px per pt (default 2).
    #[method(name = "typst_export", with_extensions)]
    async fn typst_export(
        &self,
        session: Option<String>,
        source: Option<String>,
        format: ExportFormat,
        page: Option<u32>,
        scale: Option<f32>,
    ) -> RpcResult<TypstExported>;

    /// Render a template (inline source, `.typ` artifact, or saved template name) with `data` as
    /// `data.json` + `sys.inputs.data`, store the output as an artifact.
    #[method(name = "typst_render", with_extensions)]
    async fn typst_render(
        &self,
        template: String,
        data: Option<serde_json::Value>,
        #[argument(rename = "dataFiles")] data_files: Option<Vec<VirtualFile>>,
        inputs: Option<BTreeMap<String, String>>,
        out: ExportFormat,
        name: Option<String>,
    ) -> RpcResult<TypstRendered>;
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("typst compiler panicked: {e}"))
}

fn rpc_err(e: impl std::fmt::Display) -> jsonrpsee::types::ErrorObjectOwned {
    failed(e.to_string())
}

#[async_trait]
impl TypstApiServer for Server {
    async fn typst_compile(
        &self,
        ext: &Extensions,
        source: String,
        layout: Layout,
        theme: Option<Theme>,
        inputs: Option<BTreeMap<String, String>>,
        files: Option<Vec<VirtualFile>>,
    ) -> RpcResult<CompileOutput> {
        owner(ext)?;
        let req = CompileRequest {
            source,
            layout,
            theme,
            inputs: inputs.unwrap_or_default(),
            files: files.unwrap_or_default(),
            root: None,
        };
        blocking(move || typeset::compile(&req))
            .await
            .map_err(rpc_err)
    }

    async fn typst_doc_open(
        &self,
        ext: &Extensions,
        artifact: String,
        theme: Option<Theme>,
    ) -> RpcResult<TypstDocOpened> {
        owner(ext)?;
        let (latest, root) = resolve(&artifact, None).await.map_err(rpc_err)?;
        if latest.kind != crate::Kind::Typst {
            return Err(failed(format!("{}: not a .typ artifact", latest.name)));
        }
        let source = tokio::fs::read_to_string(&latest.path)
            .await
            .map_err(|e| failed(format!("{}: {e}", latest.name)))?;
        let req = CompileRequest {
            source: source.clone(),
            layout: Layout::Paged,
            theme,
            root,
            ..CompileRequest::default()
        };
        let call_id = latest.call_id.clone();
        let (session, output) = blocking(move || typeset::sessions().open(req, call_id))
            .await
            .map_err(rpc_err)?;
        Ok(TypstDocOpened {
            session,
            artifact: latest.id,
            version: latest.version,
            name: latest.name,
            source,
            output,
        })
    }

    async fn typst_doc_update(
        &self,
        ext: &Extensions,
        session: String,
        source: String,
    ) -> RpcResult<CompileOutput> {
        owner(ext)?;
        blocking(move || typeset::sessions().update(&session, &source))
            .await
            .map_err(rpc_err)?
            .map_err(|e| failed(format!("{e:#}")))
    }

    async fn typst_doc_save(&self, ext: &Extensions, session: String) -> RpcResult<TypstDocSaved> {
        owner(ext)?;
        let (source, call_id) = typeset::sessions()
            .snapshot(&session)
            .map_err(|e| failed(format!("{e:#}")))?;
        let actor = artifact()?;
        let record = send(&actor, GetRecord { call_id }).await?;
        let saved = send(
            &actor,
            Show {
                session: record.session,
                call_id: format!("typst-save-{}", uuid::Uuid::now_v7()),
                args: ShowArgs {
                    content: Some(source),
                    name: Some(record.name.clone()),
                    title: Some(record.title.clone()),
                    ..ShowArgs::default()
                },
            },
        )
        .await?;
        typeset::sessions()
            .set_artifact(&session, saved.call_id.clone())
            .map_err(|e| failed(format!("{e:#}")))?;
        Ok(TypstDocSaved {
            artifact: saved.id,
            version: saved.version,
        })
    }

    async fn typst_doc_jump(
        &self,
        ext: &Extensions,
        session: String,
        page: u32,
        x_pt: f64,
        y_pt: f64,
    ) -> RpcResult<Option<TypstJump>> {
        owner(ext)?;
        let hit = blocking(move || typeset::sessions().jump(&session, page, x_pt, y_pt))
            .await
            .map_err(rpc_err)?
            .map_err(|e| failed(format!("{e:#}")))?;
        Ok(hit.map(|(line, col)| TypstJump { line, col }))
    }

    async fn typst_doc_close(&self, ext: &Extensions, session: String) -> RpcResult<()> {
        owner(ext)?;
        blocking(move || typeset::sessions().close(&session))
            .await
            .map_err(rpc_err)
    }

    async fn typst_export(
        &self,
        ext: &Extensions,
        session: Option<String>,
        source: Option<String>,
        format: ExportFormat,
        page: Option<u32>,
        scale: Option<f32>,
    ) -> RpcResult<TypstExported> {
        owner(ext)?;
        let scale = scale.unwrap_or(2.0);
        let (blobs, record_session, stem) = match (session, source) {
            (Some(id), None) => {
                let (_, call_id) = typeset::sessions()
                    .snapshot(&id)
                    .map_err(|e| failed(format!("{e:#}")))?;
                let record = send(&artifact()?, GetRecord { call_id }).await?;
                let blobs = blocking(move || typeset::sessions().export(&id, format, scale))
                    .await
                    .map_err(rpc_err)?
                    .map_err(|e| failed(format!("{e:#}")))?;
                (blobs, record.session, stem_of(&record.name))
            }
            (None, Some(source)) => {
                let req = CompileRequest {
                    source,
                    ..CompileRequest::default()
                };
                let blobs = blocking(move || typeset::export(&req, format, scale))
                    .await
                    .map_err(rpc_err)?
                    .map_err(|e| failed(format!("{e:#}")))?;
                (blobs, EXPORT_SESSION, "document".to_owned())
            }
            _ => {
                return Err(failed(
                    "typst_export: pass exactly one of session or source",
                ));
            }
        };
        let call_id = format!("typst-export-{}", uuid::Uuid::now_v7());
        let stored = store_pages(record_session, &call_id, &stem, format, blobs, page)
            .await
            .map_err(failed)?;
        let first = stored
            .first()
            .ok_or_else(|| failed("typst_export: nothing to export"))?;
        Ok(TypstExported {
            artifact: first.id.clone(),
            name: first.name.clone(),
            paths: stored
                .iter()
                .map(|a| a.path.display().to_string())
                .collect(),
        })
    }

    async fn typst_render(
        &self,
        ext: &Extensions,
        template: String,
        data: Option<serde_json::Value>,
        data_files: Option<Vec<VirtualFile>>,
        inputs: Option<BTreeMap<String, String>>,
        out: ExportFormat,
        name: Option<String>,
    ) -> RpcResult<TypstRendered> {
        owner(ext)?;
        let args = TypstRenderArgs {
            template,
            data,
            data_files: data_files.unwrap_or_default(),
            inputs: inputs.unwrap_or_default(),
            out: Some(out),
            name,
        };
        let call_id = format!("typst-render-{}", uuid::Uuid::now_v7());
        render(EXPORT_SESSION, &call_id, args).await.map_err(failed)
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(TypstApiServer::into_rpc(server), rpc_descriptors())
        .expect("typst RPC descriptors")
}

/// The latest version of the artifact `reference` names (call id, id or name; `session` narrows a
/// name lookup to that session first) and its document root.
async fn resolve(
    reference: &str,
    session: Option<SessionId>,
) -> Result<(Artifact, Option<PathBuf>), String> {
    let actor = artifact().map_err(|e| e.message().to_owned())?;
    let mut all = Vec::new();
    if let Some(s) = session {
        all = send(
            &actor,
            List {
                session: Some(s),
                ..List::default()
            },
        )
        .await
        .map_err(|e| e.message().to_owned())?;
    }
    let pick = |rows: &[Artifact]| {
        rows.iter()
            .find(|a| a.call_id == reference || a.id == reference)
            .or_else(|| rows.iter().find(|a| a.name == reference))
            .cloned()
    };
    let mut hit = pick(&all);
    if hit.is_none() {
        all = send(&actor, List::default())
            .await
            .map_err(|e| e.message().to_owned())?;
        hit = pick(&all);
    }
    let hit = hit.ok_or_else(|| format!("no artifact {reference}"))?;
    // Rows are newest first: the first of this (session, name) is its latest version.
    let same = |a: &&Artifact| a.session == hit.session && a.name == hit.name;
    let latest = all
        .iter()
        .find(same)
        .cloned()
        .unwrap_or_else(|| hit.clone());
    let root = all.iter().filter(same).find_map(|a| {
        a.origin
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
    });
    Ok((latest, root))
}

fn stem_of(name: &str) -> String {
    Path::new(name).file_stem().map_or_else(
        || "document".to_owned(),
        |s| s.to_string_lossy().into_owned(),
    )
}

/// Store export blobs as artifacts: one PDF, or one PNG/SVG per page (`page` keeps one).
async fn store_pages(
    session: SessionId,
    call_id: &str,
    stem: &str,
    format: ExportFormat,
    blobs: Vec<Vec<u8>>,
    page: Option<u32>,
) -> Result<Vec<Artifact>, String> {
    let ext = format.extension();
    let count = blobs.len();
    let picked: Vec<(usize, Vec<u8>)> = blobs
        .into_iter()
        .enumerate()
        .filter(|(i, _)| format == ExportFormat::Pdf || page.is_none_or(|p| p as usize == *i))
        .collect();
    if picked.is_empty() {
        return Err(format!(
            "no page {} (document has {count})",
            page.unwrap_or(0)
        ));
    }
    let single = picked.len() == 1;
    let actor = artifact().map_err(|e| e.message().to_owned())?;
    let mut stored = Vec::with_capacity(picked.len());
    for (n, (i, bytes)) in picked.into_iter().enumerate() {
        let name = if single && (format == ExportFormat::Pdf || count == 1) {
            format!("{stem}.{ext}")
        } else {
            format!("{stem}-{}.{ext}", i + 1)
        };
        let key = if n == 0 {
            call_id.to_owned()
        } else {
            format!("{call_id}-{n}")
        };
        let a = send(
            &actor,
            Commit {
                session,
                call_id: key,
                title: name.clone(),
                kind: kind::of(&name),
                name,
                bytes,
                source: None,
                expected_base: None,
            },
        )
        .await
        .map_err(|e| e.message().to_owned())?;
        stored.push(a);
    }
    Ok(stored)
}

/// `name:line:col: severity: message` (+ `hint:` lines) per diagnostic; `name` stands for the
/// main source.
pub(crate) fn diag_lines(name: &str, diags: &[Diag]) -> String {
    let mut out = String::new();
    for d in diags.iter().take(12) {
        let file = d.file.as_deref().unwrap_or(name);
        out.push_str(&format!(
            "{file}:{}:{}: {}: {}\n",
            d.line, d.col, d.severity, d.message
        ));
        for h in &d.hints {
            out.push_str(&format!("  hint: {h}\n"));
        }
    }
    if diags.len() > 12 {
        out.push_str(&format!("… and {} more\n", diags.len() - 12));
    }
    out
}

/// `show` of a `.typ` (250 §3): page count, page-1 PNG and diagnostics text.
pub(crate) struct ShowPreview {
    pub(crate) pages: u32,
    pub(crate) png: Option<Vec<u8>>,
    pub(crate) diagnostics: String,
}

/// Longest preview edge, as `.pdf` previews (17 §1).
const PREVIEW_EDGE: f64 = 1568.0;

pub(crate) fn show_preview(name: &str, source: String, root: Option<PathBuf>) -> ShowPreview {
    let p = typeset::preview(
        &CompileRequest {
            source,
            root,
            ..CompileRequest::default()
        },
        PREVIEW_EDGE,
    );
    ShowPreview {
        pages: p.pages,
        png: p.png,
        diagnostics: diag_lines(name, &p.diagnostics),
    }
}

/// Arguments of `typst_render`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct TypstRenderArgs {
    /// Inline Typst source (anything containing `#` or a newline), the name/id of a `.typ`
    /// artifact, or a saved template name: `<data_dir>/typst/templates/<name>.typ`.
    pub template: String,
    /// JSON the template reads as `json("data.json")` (also `sys.inputs.data`, a JSON string).
    #[serde(default)]
    pub data: Option<serde_json::Value>,
    /// More virtual files next to the template, e.g. `{path: "data.csv", text: "…"}`.
    #[serde(default, rename = "dataFiles", alias = "data_files")]
    pub data_files: Vec<VirtualFile>,
    /// Extra `sys.inputs` strings.
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    /// `pdf` (default), `png` or `svg` (one file per page for png/svg).
    #[serde(default)]
    pub out: Option<ExportFormat>,
    /// Output file stem or name; default the template's name.
    #[serde(default)]
    pub name: Option<String>,
}

/// Where a template's source comes from.
enum Template {
    Inline(String),
    Found {
        source: String,
        root: Option<PathBuf>,
        stem: String,
    },
}

async fn load_template(reference: &str, session: SessionId) -> Result<Template, String> {
    if reference.contains('#') || reference.contains('\n') {
        return Ok(Template::Inline(reference.to_owned()));
    }
    if let Ok((a, root)) = resolve(reference, Some(session)).await
        && a.kind == crate::Kind::Typst
    {
        let source = tokio::fs::read_to_string(&a.path)
            .await
            .map_err(|e| format!("{}: {e}", a.name))?;
        return Ok(Template::Found {
            source,
            root,
            stem: stem_of(&a.name),
        });
    }
    let stem = reference.strip_suffix(".typ").unwrap_or(reference);
    let safe = !stem.is_empty()
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !stem.starts_with('.');
    let dir = typeset::config()
        .template_dir()
        .ok_or("templates need the engine's data directory")?;
    let path = dir.join(format!("{stem}.typ"));
    if !safe {
        return Err(format!("no template {reference}"));
    }
    match tokio::fs::read_to_string(&path).await {
        Ok(source) => Ok(Template::Found {
            source,
            root: Some(dir),
            stem: stem.to_owned(),
        }),
        Err(_) => Err(format!(
            "no template {reference}: not inline Typst, not a .typ artifact, and {} does not exist",
            path.display()
        )),
    }
}

/// Resolve a template and attach its data: the compile request, output stem and format.
async fn prepare(
    session: SessionId,
    args: TypstRenderArgs,
) -> Result<(CompileRequest, String, ExportFormat), String> {
    let template = load_template(&args.template, session).await?;
    let (source, root, stem) = match template {
        Template::Inline(s) => (s, None, "render".to_owned()),
        Template::Found { source, root, stem } => (source, root, stem),
    };
    let stem = args.name.as_deref().map_or(stem, stem_of);
    let mut inputs = args.inputs;
    let mut files = args.data_files;
    if let Some(data) = &args.data {
        let json = serde_json::to_string(data).map_err(|e| e.to_string())?;
        inputs.insert("data".into(), json.clone());
        files.push(VirtualFile {
            path: "data.json".into(),
            text: Some(json),
            base64: None,
        });
    }
    let req = CompileRequest {
        source,
        inputs,
        files,
        root,
        ..CompileRequest::default()
    };
    Ok((req, stem, args.out.unwrap_or_default()))
}

/// Resolve, compile and store a template render under `(session, call_id)`.
async fn render(
    session: SessionId,
    call_id: &str,
    args: TypstRenderArgs,
) -> Result<TypstRendered, String> {
    let (req, stem, format) = prepare(session, args).await?;
    let report = blocking(move || typeset::export_report(&req, format, 2.0)).await?;
    let mut rendered = TypstRendered {
        pages: report.pages,
        diagnostics: report.diagnostics,
        ..TypstRendered::default()
    };
    let Some(blobs) = report.blobs else {
        return Ok(rendered);
    };
    let stored = store_pages(session, call_id, &stem, format, blobs, None).await?;
    rendered.artifact = stored.first().map(|a| a.id.clone()).unwrap_or_default();
    rendered.paths = stored
        .iter()
        .map(|a| a.path.display().to_string())
        .collect();
    Ok(rendered)
}

/// The `typst_render` tool (250 §6): fill a Typst template with data and store the output.
pub struct TypstRenderTool;

#[async_trait::async_trait]
impl Tool for TypstRenderTool {
    const NAME: &'static str = "typst_render";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = TypstRenderArgs;

    fn description(&self) -> String {
        "Render a Typst template with data into a PDF (or PNG/SVG pages) shown as a file card. \
         `template` is inline Typst, the name of a `.typ` artifact, or a saved template name \
         (`<data_dir>/typst/templates/<name>.typ`; save one with write_file). `data` is readable \
         in the template as `json(\"data.json\")` and as `sys.inputs.data`; `dataFiles` adds more \
         files (`data.csv`). Returns {artifact, paths, pages, diagnostics}; on a compile error \
         nothing is stored and `diagnostics` say where (`line:col` in the template)."
            .into()
    }

    async fn call(&self, args: TypstRenderArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let rendered = match render(cx.session, &cx.call_id, args).await {
            Ok(r) => r,
            Err(e) => return Ok(ToolOutput::err(format!("typst_render: {e}"))),
        };
        let structured = serde_json::to_value(&rendered).ok();
        if rendered.artifact.is_empty() {
            return Ok(ToolOutput {
                structured,
                ..ToolOutput::err(format!(
                    "typst_render: the template did not compile\n{}",
                    diag_lines("template", &rendered.diagnostics)
                ))
            });
        }
        let mut text = format!(
            "rendered {} page{} · {}",
            rendered.pages,
            if rendered.pages == 1 { "" } else { "s" },
            rendered.paths.join(", ")
        );
        if !rendered.diagnostics.is_empty() {
            text.push('\n');
            text.push_str(&diag_lines("template", &rendered.diagnostics));
        }
        Ok(ToolOutput {
            structured,
            ..ToolOutput::ok(text)
        })
    }
}

/// Registered by the artifact plugin next to `show`.
pub(crate) fn tool() -> Arc<TypstRenderTool> {
    Arc::new(TypstRenderTool)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 250 §6: `data` reaches the template as `data.json` and `sys.inputs.data`; a template that
    /// lays out one page per row renders N pages; a broken one returns located diagnostics and
    /// no output.
    #[tokio::test]
    async fn template_reads_data_json_and_reports_errors() {
        let template = "#let d = json(\"data.json\")\n\
                        #let again = json(bytes(sys.inputs.data))\n\
                        #for (i, row) in d.rows.enumerate() {\n\
                          if i > 0 { pagebreak() }\n\
                          [= #row.name\n#again.title]\n\
                        }\n";
        let args = TypstRenderArgs {
            template: template.into(),
            data: Some(serde_json::json!({
                "title": "Report",
                "rows": [{"name": "a"}, {"name": "b"}, {"name": "c"}],
            })),
            out: Some(ExportFormat::Png),
            name: Some("weekly.png".into()),
            ..TypstRenderArgs::default()
        };
        let (req, stem, format) = prepare(SessionId::new(), args.clone()).await.unwrap();
        assert_eq!((stem.as_str(), format), ("weekly", ExportFormat::Png));
        let report = typeset::export_report(&req, format, 1.0);
        assert_eq!(report.pages, 3, "{:?}", report.diagnostics);
        assert_eq!(report.blobs.map(|b| b.len()), Some(3));

        let broken = TypstRenderArgs {
            template: "#let d = json(\"data.json\")\n#d.missing.name\n".into(),
            ..args
        };
        let (req, ..) = prepare(SessionId::new(), broken).await.unwrap();
        let report = typeset::export_report(&req, ExportFormat::Pdf, 1.0);
        assert!(report.blobs.is_none());
        assert_eq!(report.pages, 0);
        let d = &report.diagnostics[0];
        assert_eq!((d.line, d.file.as_deref()), (2, None), "{d:?}");
        assert!(diag_lines("template", &report.diagnostics).starts_with("template:2:"));
    }
}
