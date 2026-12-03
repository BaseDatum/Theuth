//! Runtime-only (Python-callable) 3D modeling tools: `model_eval`, `model_render`,
//! `model_export` (contract §4, design §5.1).
//!
//! `scene3d_build` belongs to P3 and is intentionally not registered here.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use artifact::{ARTIFACT_ACTOR, Artifact, ArtifactActor, CommitWithSidecars, Kind};
use kameo::actor::ActorRef;
use runtime::{Runtime, SessionId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{RegisterTool, Risk, Tool, ToolCx, ToolOutput, ToolRegistry};

use crate::backend::{CpuRenderOpts, CpuView, Dialect, EvalOpts, Format, KernelError};
use crate::eval::ThreeD;
use crate::limits::{HARD_MAX_PREVIEW_SIZE, MIN_PREVIEW_SIZE, Renderer};
use crate::render::RenderOpts;
use crate::scene::{Camera, Unit};

/// Maximum image edge length returned in `ToolOutput::files` for VLM inspection (contract §4).
const VLM_MAX_PREVIEW_PX: u32 = 1024;

/// Artifact handle inside a [`Receipt`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    /// Content hash id (`sha256[..16]`).
    pub id: String,
    /// Display filename (e.g. `flange.glb`).
    pub name: String,
    /// Absolute path on disk inside the artifact store.
    pub path: String,
    /// Wire kind string (e.g. `"model"`, `"image"`).
    pub kind: String,
}

impl ArtifactRef {
    fn from_artifact(a: &Artifact) -> Self {
        Self {
            id: a.id.clone(),
            name: a.name.clone(),
            path: a.path.display().to_string(),
            kind: a.kind.as_str().to_owned(),
        }
    }
}

/// Summary of one scene layer inside a [`Receipt`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerSummary {
    /// Layer kind (`points`, `lines`, `mesh`, `surface`, `graph`, `bars`, `labels`).
    pub kind: String,
    /// Primary primitive count.
    pub count: usize,
}

/// Uniform structured receipt returned by all 3D tools (contract §4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    /// Whether the call succeeded.
    pub ok: bool,
    /// Primary produced artifact (GLB, PNG, export, or `.scene3d`).
    pub artifact: Option<ArtifactRef>,
    /// Preview PNG sidecar artifact reference, when produced.
    pub preview: Option<ArtifactRef>,
    /// Compact text observation from the modeling kernel (`model_eval`).
    pub observation: Option<String>,
    /// Number of parts in the evaluated/rendered model.
    pub parts: Option<usize>,
    /// Total triangle/face count across all parts.
    pub faces: Option<usize>,
    /// Layer summaries (`scene3d_build`, P3).
    pub layers: Option<Vec<LayerSummary>>,
    /// End-to-end wall-clock duration in milliseconds.
    pub ms: u64,
    /// Non-fatal warnings or fallback notes.
    pub notes: Vec<String>,
}

/// Arguments for [`ModelEvalTool`] (contract §4).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct ModelEvalArgs {
    /// Parametric forma script source.
    pub script: String,
    /// Script dialect: `"pipe"` (default) or `"compact"`.
    #[serde(default)]
    pub dialect: Option<String>,
    /// Reject non-manifold or invalid solids when `true` (default `false`).
    #[serde(default)]
    pub strict: Option<bool>,
    /// Coordinate unit (`"m"`, `"cm"`, `"mm"`, `"um"`, `"in"`, `"ft"`).
    #[serde(default)]
    pub unit: Option<String>,
    /// Optional previous model artifact id/name/call_id loaded into `load("base.glb")`.
    #[serde(default)]
    pub base: Option<String>,
    /// Human-readable model title / filename stem (defaults to `"model"`).
    #[serde(default)]
    pub title: Option<String>,
    /// Render and attach a contact-sheet preview PNG (default `true`).
    #[serde(default)]
    pub render: Option<bool>,
    /// Preview PNG edge size in pixels (default `1024`, clamped to `128..=1024`).
    #[serde(default)]
    pub size: Option<u32>,
}

/// Arguments for [`ModelRenderTool`] (contract §4).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct ModelRenderArgs {
    /// Existing model artifact id, call_id, name, or path (mutually exclusive with `script`).
    #[serde(default)]
    pub artifact: Option<String>,
    /// Inline forma script to evaluate and render (mutually exclusive with `artifact`).
    #[serde(default)]
    pub script: Option<String>,
    /// Camera preset: `quad|front|back|left|right|top|iso|hero` (default `"iso"`).
    #[serde(default)]
    pub view: Option<String>,
    /// Output PNG edge length in pixels (default `1024`, clamped `128..=2048`).
    #[serde(default)]
    pub size: Option<u32>,
    /// Optional part name filter when rendering a multi-part model.
    #[serde(default)]
    pub part: Option<String>,
    /// Optional perspective/ortho camera (used when GPU hero path is available).
    #[serde(default)]
    pub camera: Option<Camera>,
    /// Draw axes/labels overlay (default `false`; requires GPU path in P3).
    #[serde(default)]
    pub labels: Option<bool>,
}

/// Arguments for [`ModelExportTool`] (contract §4).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct ModelExportArgs {
    /// Existing model artifact id, call_id, name, or path.
    pub artifact: String,
    /// Target export format: `"glb"`, `"stl"`, `"3mf"`, `"step"`, `"obj"`, or `"svg"`.
    pub format: String,
    /// Optional coordinate unit override (`"m"`, `"cm"`, `"mm"`, `"um"`, `"in"`, `"ft"`).
    #[serde(default)]
    pub unit: Option<String>,
}

/// `model_eval`: evaluate a forma script into a GLB model artifact with optional preview.
pub struct ModelEvalTool(pub Arc<ThreeD>);

#[async_trait::async_trait]
impl Tool for ModelEvalTool {
    const NAME: &'static str = "model_eval";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = false;
    const CONSUMES_SECRETS: bool = false;
    type Args = ModelEvalArgs;

    fn description(&self) -> String {
        "Evaluate a parametric forma 3D modeling script into a GLB artifact (with optional \
         contact-sheet preview PNG and .source.forma sidecar). Pass `base` (an artifact id) \
         to expose an existing model as `load(\"base.glb\")` inside the sandbox, or `render=false` \
         in loops."
            .to_owned()
    }

    async fn call(&self, a: ModelEvalArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let t0 = Instant::now();
        let dialect = match a.dialect.as_deref() {
            Some(d) => match Dialect::parse(d) {
                Ok(d) => d,
                Err(e) => return Ok(ToolOutput::err(e)),
            },
            None => Dialect::Pipe,
        };
        let unit = match a.unit.as_deref() {
            Some(u) => match Unit::parse(u) {
                Ok(u) => u,
                Err(e) => return Ok(ToolOutput::err(e)),
            },
            None => Unit::Metre,
        };

        let base_glb = match a.base.as_deref() {
            Some(ref_str) => match load_artifact_bytes(&self.0, cx.session, ref_str).await {
                Ok((bytes, _art)) => Some(bytes),
                Err(e) => return Ok(ToolOutput::err(format!("base artifact '{ref_str}': {e}"))),
            },
            None => None,
        };

        let opts = EvalOpts {
            max_statements: self.0.limits().max_statements,
            max_faces_per_part: self.0.limits().max_faces_per_part,
            unit,
            strict_manifold: a.strict.unwrap_or(false),
            base_glb,
        };

        let eval_out = match self
            .0
            .eval_script(cx.session, a.script.clone(), dialect, opts)
            .await
        {
            Ok(out) => out,
            Err(e) => return Ok(ToolOutput::err(format_kernel_error(&e))),
        };

        let part_count = eval_out.model.parts.len();
        let face_count = eval_out.model.total_faces();
        let glb_bytes = match self.0.export_model(eval_out.model.clone(), Format::Glb).await {
            Ok(b) => b,
            Err(e) => return Ok(ToolOutput::err(format_kernel_error(&e))),
        };

        let do_render = a.render.unwrap_or(true);
        let preview_bytes = if do_render {
            let size = a
                .size
                .unwrap_or(self.0.limits().preview_size)
                .clamp(MIN_PREVIEW_SIZE, VLM_MAX_PREVIEW_PX);
            match self
                .0
                .render_model_cpu(
                    eval_out.model.clone(),
                    CpuRenderOpts {
                        size,
                        view: CpuView::Quad,
                    },
                )
                .await
            {
                Ok(png) => Some(png),
                Err(e) => return Ok(ToolOutput::err(format_kernel_error(&e))),
            }
        } else {
            None
        };

        let slug = slug_from_title(
            a.title
                .as_deref()
                .or_else(|| eval_out.model.parts.last().map(|p| p.name.as_str())),
        );
        let file_name = format!("{slug}.glb");
        let title = a
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| file_name.clone());

        let actor = match resolve_artifact_actor(&self.0) {
            Ok(a) => a,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let stored = match actor
            .ask(CommitWithSidecars {
                session: cx.session,
                call_id: cx.call_id.clone(),
                name: file_name,
                title,
                kind: Kind::Model,
                bytes: glb_bytes,
                source: Some(("source.forma".to_owned(), a.script.into_bytes())),
                preview: preview_bytes,
            })
            .await
        {
            Ok(art) => art,
            Err(e) => return Ok(ToolOutput::err(format!("store model artifact: {e}"))),
        };

        let ms = t0.elapsed().as_millis() as u64;
        let preview_ref = stored.preview.as_ref().map(|p| ArtifactRef {
            id: stored.id.clone(),
            name: format!("{}.preview.png", stored.id),
            path: p.display().to_string(),
            kind: Kind::Image.as_str().to_owned(),
        });
        let files: Vec<PathBuf> = stored.preview.iter().cloned().collect();
        let preview_note = if !files.is_empty() {
            " · preview attached"
        } else {
            ""
        };
        let parts_word = if part_count == 1 { "part" } else { "parts" };
        let summary = format!(
            "model_eval ok · {} · {} {} · {} · {:.1} ms{preview_note}",
            stored.name,
            part_count,
            parts_word,
            platform::fmt::bytes(stored.bytes),
            t0.elapsed().as_secs_f64() * 1000.0,
        );

        let receipt = Receipt {
            ok: true,
            artifact: Some(ArtifactRef::from_artifact(&stored)),
            preview: preview_ref,
            observation: eval_out.observation,
            parts: Some(part_count),
            faces: Some(face_count),
            layers: None,
            ms,
            notes: eval_out.warnings,
        };

        Ok(ToolOutput {
            content: summary,
            is_error: false,
            structured: serde_json::to_value(&receipt).ok(),
            files,
        })
    }
}

/// `model_render`: render a PNG view of an existing model artifact or inline script.
pub struct ModelRenderTool(pub Arc<ThreeD>);

#[async_trait::async_trait]
impl Tool for ModelRenderTool {
    const NAME: &'static str = "model_render";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = false;
    const CONSUMES_SECRETS: bool = false;
    type Args = ModelRenderArgs;

    fn description(&self) -> String {
        "Render an offscreen PNG of a 3D model from either an existing model `artifact` \
         or an inline forma `script` (pass exactly one). Supports views: quad, front, back, \
         left, right, top, iso, hero."
            .to_owned()
    }

    async fn call(&self, a: ModelRenderArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let t0 = Instant::now();
        let requested_view = a.view.as_deref().unwrap_or("iso");
        let cpu_view = match CpuView::parse(requested_view) {
            Ok(v) => v,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let use_wgpu = (requested_view.eq_ignore_ascii_case("hero") || a.camera.is_some())
            && self.0.limits().renderer != Renderer::Cpu;
        let mut notes = Vec::new();
        if !use_wgpu && (requested_view.eq_ignore_ascii_case("hero") || a.camera.is_some()) {
            notes.push("CPU ortho renderer used (agent.three_d.renderer = cpu)".to_owned());
        }
        if !use_wgpu && a.labels.unwrap_or(false) {
            notes.push("no GPU adapter: labels omitted".to_owned());
        }

        let (mut model, base_name) = match (a.artifact.as_deref(), a.script) {
            (Some(_), Some(_)) | (None, None) => {
                return Ok(ToolOutput::err(
                    "model_render requires exactly one of `artifact` or `script`",
                ));
            }
            (Some(art_ref), None) => {
                match load_model_from_artifact(&self.0, cx.session, art_ref).await {
                    Ok(res) => res,
                    Err(e) => return Ok(ToolOutput::err(e)),
                }
            }
            (None, Some(script)) => {
                let opts = EvalOpts {
                    max_statements: self.0.limits().max_statements,
                    max_faces_per_part: self.0.limits().max_faces_per_part,
                    unit: Unit::Metre,
                    strict_manifold: false,
                    base_glb: None,
                };
                match self
                    .0
                    .eval_script(cx.session, script, Dialect::Pipe, opts)
                    .await
                {
                    Ok(out) => (out.model, "model".to_owned()),
                    Err(e) => return Ok(ToolOutput::err(format_kernel_error(&e))),
                }
            }
        };

        if let Some(part_name) = a.part.as_deref() {
            let Some(filtered) = model.filter_part(part_name) else {
                let avail = model.part_names().join(", ");
                return Ok(ToolOutput::err(format!(
                    "unknown part '{part_name}' (available parts: {avail})"
                )));
            };
            model = filtered;
        }

        let part_count = model.parts.len();
        let face_count = model.total_faces();
        let size = a
            .size
            .unwrap_or(self.0.limits().preview_size)
            .clamp(MIN_PREVIEW_SIZE, HARD_MAX_PREVIEW_SIZE);

        let png_bytes = if use_wgpu {
            let appearance = self.0.limits().appearance;
            let png_cap = self.0.limits().png_max_bytes;
            let render_opts = RenderOpts {
                size,
                view: cpu_view,
                camera: a.camera.clone(),
                appearance,
                labels: a.labels.unwrap_or(false),
            };
            let png = match tokio::task::spawn_blocking(move || {
                crate::render::wgpu::render_model_png(&model, render_opts)
            })
            .await
            {
                Ok(Ok(p)) => p,
                Ok(Err(e)) => return Ok(ToolOutput::err(format_kernel_error(&e))),
                Err(join_err) => {
                    return Ok(ToolOutput::err(format!("model render panicked: {join_err}")));
                }
            };
            if png.bytes.len() as u64 > png_cap {
                return Ok(ToolOutput::err(format!(
                    "rendered PNG is {}, exceeding agent.three_d.png_max_bytes ({})",
                    platform::fmt::bytes(png.bytes.len() as u64),
                    platform::fmt::bytes(png_cap)
                )));
            }
            notes.extend(png.notes);
            png.bytes
        } else {
            match self
                .0
                .render_model_cpu(
                    model,
                    CpuRenderOpts {
                        size,
                        view: cpu_view,
                    },
                )
                .await
            {
                Ok(b) => b,
                Err(e) => return Ok(ToolOutput::err(format_kernel_error(&e))),
            }
        };

        let actor = match resolve_artifact_actor(&self.0) {
            Ok(a) => a,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let stem = slug_from_title(Some(&base_name));
        let file_name = format!("{stem}-{}.png", cpu_view.as_str());
        let stored = match actor
            .ask(CommitWithSidecars {
                session: cx.session,
                call_id: cx.call_id.clone(),
                name: file_name.clone(),
                title: file_name,
                kind: Kind::Image,
                bytes: png_bytes,
                source: None,
                preview: None,
            })
            .await
        {
            Ok(art) => art,
            Err(e) => return Ok(ToolOutput::err(format!("store rendered PNG: {e}"))),
        };

        let ms = t0.elapsed().as_millis() as u64;
        let art_ref = ArtifactRef::from_artifact(&stored);
        let summary = format!(
            "model_render ok · {} · {} · {}px · {} · {:.1} ms",
            stored.name,
            cpu_view.as_str(),
            size,
            platform::fmt::bytes(stored.bytes),
            t0.elapsed().as_secs_f64() * 1000.0,
        );
        let receipt = Receipt {
            ok: true,
            artifact: Some(art_ref.clone()),
            preview: Some(art_ref),
            observation: None,
            parts: Some(part_count),
            faces: Some(face_count),
            layers: None,
            ms,
            notes,
        };
        let files = if size <= VLM_MAX_PREVIEW_PX {
            vec![stored.path.clone()]
        } else {
            Vec::new()
        };

        Ok(ToolOutput {
            content: summary,
            is_error: false,
            structured: serde_json::to_value(&receipt).ok(),
            files,
        })
    }
}

/// `model_export`: export a stored model artifact to GLB, STL, 3MF, STEP, OBJ, or SVG blueprint.
pub struct ModelExportTool(pub Arc<ThreeD>);

#[async_trait::async_trait]
impl Tool for ModelExportTool {
    const NAME: &'static str = "model_export";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = false;
    const CONSUMES_SECRETS: bool = false;
    type Args = ModelExportArgs;

    fn description(&self) -> String {
        "Export an existing 3D model artifact to `glb`, `stl`, `3mf`, `step`, `obj`, or `svg` \
         (dimensioned blueprint) and store the exported file as a new artifact."
            .to_owned()
    }

    async fn call(&self, a: ModelExportArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let t0 = Instant::now();
        let format = match Format::parse(&a.format) {
            Ok(f) => f,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let unit_override = match a.unit.as_deref() {
            Some(u) => match Unit::parse(u) {
                Ok(u) => Some(u),
                Err(e) => return Ok(ToolOutput::err(e)),
            },
            None => None,
        };

        let (mut model, base_name) =
            match load_model_from_artifact(&self.0, cx.session, &a.artifact).await {
                Ok(res) => res,
                Err(e) => return Ok(ToolOutput::err(e)),
            };
        if let Some(u) = unit_override {
            model.unit = u;
        }

        let part_count = model.parts.len();
        let face_count = model.total_faces();
        let bytes = match self.0.export_model(model, format).await {
            Ok(b) => b,
            Err(e) => return Ok(ToolOutput::err(format_kernel_error(&e))),
        };

        let actor = match resolve_artifact_actor(&self.0) {
            Ok(a) => a,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let stem = slug_from_title(Some(&base_name));
        let file_name = format!("{stem}.{}", format.ext());
        let kind = artifact::kind::of(&file_name);
        let stored = match actor
            .ask(CommitWithSidecars {
                session: cx.session,
                call_id: cx.call_id.clone(),
                name: file_name.clone(),
                title: file_name,
                kind,
                bytes,
                source: None,
                preview: None,
            })
            .await
        {
            Ok(art) => art,
            Err(e) => return Ok(ToolOutput::err(format!("store exported artifact: {e}"))),
        };

        let ms = t0.elapsed().as_millis() as u64;
        let mut notes = Vec::new();
        if format == Format::Step {
            notes.push("STEP export is mesh-derived faceted geometry, not B-rep features".to_owned());
        }
        let summary = format!(
            "model_export ok · {} · {} · {} · {:.1} ms",
            stored.name,
            format.ext(),
            platform::fmt::bytes(stored.bytes),
            t0.elapsed().as_secs_f64() * 1000.0,
        );
        let receipt = Receipt {
            ok: true,
            artifact: Some(ArtifactRef::from_artifact(&stored)),
            preview: None,
            observation: None,
            parts: Some(part_count),
            faces: Some(face_count),
            layers: None,
            ms,
            notes,
        };

        Ok(ToolOutput {
            content: summary,
            is_error: false,
            structured: serde_json::to_value(&receipt).ok(),
            files: Vec::new(),
        })
    }
}

/// Register the 3D runtime tools on the engine's [`ToolRegistry`] (contract §1).
pub async fn register(rt: &Runtime, three_d: Arc<ThreeD>) {
    if let Some(reg) = rt
        .lookup_when::<ToolRegistry>(tools::REGISTRY_ACTOR)
        .await
    {
        register_on(&reg, three_d).await;
    }
}

/// Register `model_eval`, `model_render`, and `model_export` directly on `reg`.
pub async fn register_on(reg: &ActorRef<ToolRegistry>, three_d: Arc<ThreeD>) {
    let _ = reg
        .ask(RegisterTool(Arc::new(ModelEvalTool(Arc::clone(&three_d)))))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(ModelRenderTool(Arc::clone(&three_d)))))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(ModelExportTool(Arc::clone(&three_d)))))
        .await;
    crate::tools_scene::register_scene(reg, three_d).await;
}

fn resolve_artifact_actor(three_d: &ThreeD) -> Result<ActorRef<ArtifactActor>, String> {
    if let Some(actor) = three_d.artifact_actor() {
        return Ok(actor);
    }
    ActorRef::<ArtifactActor>::lookup(ARTIFACT_ACTOR)
        .map_err(|e| format!("artifact actor lookup failed: {e}"))?
        .ok_or_else(|| "artifact store is not running".to_owned())
}

async fn find_artifact(
    three_d: &ThreeD,
    session: SessionId,
    ident: &str,
) -> Result<Artifact, String> {
    let actor = resolve_artifact_actor(three_d)?;
    if let Ok(art) = actor
        .ask(artifact::search::Get {
            call_id: ident.to_owned(),
            session: Some(session),
        })
        .await
    {
        return Ok(art);
    }
    let list = actor
        .ask(artifact::List {
            session: Some(session),
            descendants: true,
        })
        .await
        .map_err(|e| format!("list artifacts: {e}"))?;
    list.into_iter()
        .find(|a| {
            a.id == ident
                || a.call_id == ident
                || a.name == ident
                || a.path.to_string_lossy() == ident
        })
        .ok_or_else(|| format!("artifact '{ident}' not found in this session"))
}

async fn load_artifact_bytes(
    three_d: &ThreeD,
    session: SessionId,
    ident: &str,
) -> Result<(Vec<u8>, Artifact), String> {
    let art = find_artifact(three_d, session, ident).await?;
    let bytes = tokio::fs::read(&art.path)
        .await
        .map_err(|e| format!("read {}: {e}", art.path.display()))?;
    Ok((bytes, art))
}

async fn load_model_from_artifact(
    three_d: &ThreeD,
    session: SessionId,
    ident: &str,
) -> Result<(crate::scene::Model, String), String> {
    let (bytes, art) = load_artifact_bytes(three_d, session, ident).await?;
    let stem = std::path::Path::new(&art.name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("model")
        .to_owned();

    // Prefer re-evaluating the stored `.source.forma` sidecar when present so multi-part
    // names, exact materials, and units survive round-tripping through export/render.
    if let Some(src_path) = &art.source
        && let Ok(src) = tokio::fs::read_to_string(src_path).await
    {
        let opts = EvalOpts {
            max_statements: three_d.limits().max_statements,
            max_faces_per_part: crate::limits::HARD_MAX_FACES_PER_PART,
            unit: Unit::Metre,
            strict_manifold: false,
            base_glb: None,
        };
        if let Ok(out) = three_d
            .eval_script(session, src, Dialect::Pipe, opts)
            .await
        {
            return Ok((out.model, stem));
        }
    }

    let ext = artifact::kind::ext(&art.name).unwrap_or_else(|| "glb".to_owned());
    let model = three_d
        .import_model(bytes, ext)
        .await
        .map_err(|e| format_kernel_error(&e))?;
    Ok((model, stem))
}

fn format_kernel_error(err: &KernelError) -> String {
    match err {
        KernelError::Refused(msg) => msg.clone(),
        KernelError::Failed(msg) => msg.clone(),
        KernelError::Panic(msg) => msg.clone(),
        KernelError::Abandoned => {
            "eval abandoned after wall-clock deadline — simplify the script or raise agent.three_d.eval_ms".to_owned()
        }
    }
}

fn slug_from_title(title: Option<&str>) -> String {
    let raw = title.unwrap_or("model").trim();
    let stem = std::path::Path::new(raw)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(raw);
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in stem.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "model".to_owned()
    } else {
        trimmed.to_owned()
    }
}
