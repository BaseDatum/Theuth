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
use crate::validate_gltf::{GltfValidationReport, validate_glb};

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
    /// Structured glTF 2.0 validation findings when a GLB was validated and had findings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gltf_validation: Option<GltfValidationReport>,
}

/// Arguments for [`ModelEvalTool`] (contract §4).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct ModelEvalArgs {
    /// Parametric forma script source (may be empty when importing a `.step`/`.stp` via `base`).
    #[serde(default)]
    pub script: String,
    /// Script dialect: `"pipe"` (default) or `"compact"`.
    #[serde(default)]
    pub dialect: Option<String>,
    /// Reject non-manifold/invalid solids and clamped primitive resolutions when `true` (default `false`).
    #[serde(default)]
    pub strict: Option<bool>,
    /// Coordinate unit (`"m"`, `"cm"`, `"mm"`, `"um"`, `"in"`, `"ft"`).
    #[serde(default)]
    pub unit: Option<String>,
    /// Optional previous session artifact id/name/call_id accepting either a `.glb` or a
    /// `.step`/`.stp` artifact: `.glb` is exposed as `load("base.glb")` and `.step`/`.stp` is
    /// imported via `sculta-cad` into the initial scene.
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
         contact-sheet preview PNG and .source.forma sidecar). Pass `base` (a session artifact id) \
         to expose an existing `.glb` as `load(\"base.glb\")` or import a `.step`/`.stp` file \
         into the sandboxed scene, or `render=false` in loops."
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
        let unit_explicit = a.unit.is_some();
        let unit = match a.unit.as_deref() {
            Some(u) => match Unit::parse(u) {
                Ok(u) => u,
                Err(e) => return Ok(ToolOutput::err(e)),
            },
            None => Unit::Metre,
        };

        let (base_glb, base_step) = match a.base.as_deref() {
            Some(ref_str) => match load_artifact_bytes(&self.0, cx.session, ref_str).await {
                Ok((bytes, art)) => {
                    let ext = artifact::kind::ext(&art.name).unwrap_or_default();
                    if ext == "step" || ext == "stp" {
                        (None, Some(bytes))
                    } else {
                        (Some(bytes), None)
                    }
                }
                Err(e) => return Ok(ToolOutput::err(format!("base artifact '{ref_str}': {e}"))),
            },
            None => (None, None),
        };

        let strict = a.strict.unwrap_or(false);
        let opts = EvalOpts {
            max_statements: self.0.limits().max_statements,
            max_faces_per_part: self.0.limits().max_faces_per_part,
            unit,
            unit_explicit,
            strict_manifold: strict,
            base_glb,
            base_step,
            deadline: None,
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
        let clamps = clamp_warnings(&eval_out.warnings);
        let observation = prepend_clamp_warnings(eval_out.observation, &clamps);

        if strict && !clamps.is_empty() {
            let ms = t0.elapsed().as_millis() as u64;
            let err_msg = format!(
                "strict mode refused resolution clamp: {}",
                clamps.join("; ")
            );
            let receipt = Receipt {
                ok: false,
                artifact: None,
                preview: None,
                observation,
                parts: Some(part_count),
                faces: Some(face_count),
                layers: None,
                ms,
                notes: eval_out.warnings,
                gltf_validation: None,
            };
            return Ok(ToolOutput {
                content: err_msg,
                is_error: true,
                structured: serde_json::to_value(&receipt).ok(),
                files: Vec::new(),
            });
        }

        let glb_bytes = match self
            .0
            .export_model(eval_out.model.clone(), Format::Glb)
            .await
        {
            Ok(b) => b,
            Err(e) => return Ok(ToolOutput::err(format_kernel_error(&e))),
        };

        let mut notes = eval_out.warnings;
        let gltf_report = validate_glb(&glb_bytes);
        if !gltf_report.is_ok() {
            let ms = t0.elapsed().as_millis() as u64;
            let err_msg = gltf_report.format_error_summary();
            notes.push(gltf_report.summary_line());
            let receipt = Receipt {
                ok: false,
                artifact: None,
                preview: None,
                observation,
                parts: Some(part_count),
                faces: Some(face_count),
                layers: None,
                ms,
                notes,
                gltf_validation: Some(gltf_report),
            };
            return Ok(ToolOutput {
                content: err_msg,
                is_error: true,
                structured: serde_json::to_value(&receipt).ok(),
                files: Vec::new(),
            });
        }
        let gltf_validation = if gltf_report.is_empty() {
            None
        } else {
            notes.push(gltf_report.summary_line());
            Some(gltf_report)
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

        let source_sidecar = (!a.script.trim().is_empty())
            .then(|| ("source.forma".to_owned(), a.script.into_bytes()));
        let stored = match actor
            .ask(CommitWithSidecars {
                session: cx.session,
                call_id: cx.call_id.clone(),
                name: file_name,
                title,
                kind: Kind::Model,
                bytes: glb_bytes,
                source: source_sidecar,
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
            observation,
            parts: Some(part_count),
            faces: Some(face_count),
            layers: None,
            ms,
            notes,
            gltf_validation,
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
                    ..EvalOpts::default()
                };
                match self
                    .0
                    .eval_script(cx.session, script, Dialect::Pipe, opts)
                    .await
                {
                    Ok(out) => {
                        notes.extend(out.warnings);
                        (out.model, "model".to_owned())
                    }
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
                    return Ok(ToolOutput::err(format!(
                        "model render panicked: {join_err}"
                    )));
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
            gltf_validation: None,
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
        let used_brep = model.has_brep();
        let bytes = match self.0.export_model(model, format).await {
            Ok(b) => b,
            Err(e) => return Ok(ToolOutput::err(format_kernel_error(&e))),
        };

        let mut notes = Vec::new();
        let gltf_validation = if format == Format::Glb {
            let gltf_report = validate_glb(&bytes);
            if !gltf_report.is_ok() {
                let ms = t0.elapsed().as_millis() as u64;
                let err_msg = gltf_report.format_error_summary();
                notes.push(gltf_report.summary_line());
                let receipt = Receipt {
                    ok: false,
                    artifact: None,
                    preview: None,
                    observation: None,
                    parts: Some(part_count),
                    faces: Some(face_count),
                    layers: None,
                    ms,
                    notes,
                    gltf_validation: Some(gltf_report),
                };
                return Ok(ToolOutput {
                    content: err_msg,
                    is_error: true,
                    structured: serde_json::to_value(&receipt).ok(),
                    files: Vec::new(),
                });
            }
            if gltf_report.is_empty() {
                None
            } else {
                notes.push(gltf_report.summary_line());
                Some(gltf_report)
            }
        } else {
            None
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
        if format == Format::Step {
            if used_brep {
                notes.push("step: brep".to_owned());
            } else {
                notes.push("step: faceted (no B-rep)".to_owned());
            }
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
            gltf_validation,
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
    if let Some(reg) = rt.lookup_when::<ToolRegistry>(tools::REGISTRY_ACTOR).await {
        register_on(&reg, three_d).await;
    }
}

/// Register `model_eval`, `model_render`, and `model_export` directly on `reg`.
pub async fn register_on(reg: &ActorRef<ToolRegistry>, three_d: Arc<ThreeD>) {
    let _ = reg
        .ask(RegisterTool(Arc::new(ModelEvalTool(Arc::clone(&three_d)))))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(ModelRenderTool(Arc::clone(
            &three_d,
        )))))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(ModelExportTool(Arc::clone(
            &three_d,
        )))))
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
            ..Default::default()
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
            ..EvalOpts::default()
        };
        if let Ok(out) = three_d.eval_script(session, src, Dialect::Pipe, opts).await {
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

fn clamp_warnings(warnings: &[String]) -> Vec<&str> {
    warnings
        .iter()
        .map(String::as_str)
        .filter(|w| w.contains(" clamped to "))
        .collect()
}

fn prepend_clamp_warnings(observation: Option<String>, clamps: &[&str]) -> Option<String> {
    if clamps.is_empty() {
        return observation;
    }
    let banner = format!("WARNING: resolution clamped — {}", clamps.join("; "));
    match observation {
        Some(obs) if !obs.is_empty() => Some(format!("{banner}\n{obs}")),
        _ => Some(banner),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Kernel;
    use crate::limits::ThreeDConfig;
    use artifact::{State, Stores};
    use kameo::actor::Spawn as _;
    use tempfile::TempDir;
    use tools::SessionResources;

    async fn test_eval_tool() -> (ModelEvalTool, TempDir) {
        let dir = TempDir::new().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let state = Arc::new(State::open(dir.path(), rt, Vec::new()).await.unwrap());
        let stores = Arc::new(Stores::new(state));
        let actor = ArtifactActor::spawn(ArtifactActor::new(stores));
        let engine = Arc::new(ThreeD::new(&ThreeDConfig::default()).with_artifact_actor(actor));
        (ModelEvalTool(engine), dir)
    }

    fn test_cx(session: SessionId, call_id: &str, dir: &std::path::Path) -> ToolCx {
        ToolCx {
            session,
            call_id: call_id.to_owned(),
            quiet: false,
            resources: SessionResources::durable_arc(dir),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        }
    }

    #[test]
    fn clamp_warning_helper_only_prepends_clamp_lines() {
        let warnings = vec![
            "mesh is non-manifold".to_owned(),
            "cone: segs=320 clamped to 128 (supported range 3..=128)".to_owned(),
        ];
        let clamps = clamp_warnings(&warnings);
        assert_eq!(
            clamps,
            vec!["cone: segs=320 clamped to 128 (supported range 3..=128)"]
        );
        let obs = prepend_clamp_warnings(Some("OK parts=1".to_owned()), &clamps).unwrap();
        assert_eq!(
            obs,
            "WARNING: resolution clamped — cone: segs=320 clamped to 128 (supported range 3..=128)\nOK parts=1"
        );
        assert_eq!(
            prepend_clamp_warnings(Some("OK parts=1".to_owned()), &[]),
            Some("OK parts=1".to_owned())
        );
    }

    #[tokio::test]
    async fn model_eval_prepends_clamp_warning_to_observation() {
        let (tool, dir) = test_eval_tool().await;
        let session = SessionId::new();

        let out = tool
            .call(
                ModelEvalArgs {
                    script: "c = cyl(1, 1, segs=100000)".to_owned(),
                    dialect: None,
                    strict: Some(false),
                    unit: None,
                    base: None,
                    title: Some("Clamped Cyl".into()),
                    render: Some(false),
                    size: None,
                },
                test_cx(session, "call-clamp-warn", dir.path()),
            )
            .await
            .unwrap();

        assert!(
            !out.is_error,
            "non-strict eval should succeed: {}",
            out.content
        );
        let receipt: Receipt = serde_json::from_value(out.structured.unwrap()).unwrap();
        assert!(receipt.ok);
        assert!(
            receipt.notes.iter().any(|w| w.contains(" clamped to ")),
            "expected clamp warning in notes, got: {:?}",
            receipt.notes
        );

        let obs = receipt.observation.as_deref().expect("observation present");
        let first_line = obs.lines().next().expect("first line");
        assert!(
            first_line.starts_with("WARNING: resolution clamped — "),
            "expected clamp banner on first line, got: {obs}"
        );
        assert!(
            first_line.contains(" clamped to "),
            "expected clamp details on first line, got: {first_line}"
        );
        assert!(
            obs.lines().count() >= 2,
            "expected original observation preserved after banner, got: {obs}"
        );
    }

    #[tokio::test]
    async fn model_eval_strict_fails_on_resolution_clamp_and_names_each_clamp() {
        let (tool, dir) = test_eval_tool().await;
        let session = SessionId::new();

        let out = tool
            .call(
                ModelEvalArgs {
                    script: "c = cyl(1, 1, segs=100000)\nk = cone(1, 0.5, 1, segs=100000)"
                        .to_owned(),
                    dialect: None,
                    strict: Some(true),
                    unit: None,
                    base: None,
                    title: Some("Strict Clamped".into()),
                    render: Some(false),
                    size: None,
                },
                test_cx(session, "call-clamp-strict", dir.path()),
            )
            .await
            .unwrap();

        assert!(
            out.is_error,
            "strict=true must fail when primitive resolution is clamped"
        );
        assert!(
            out.files.is_empty(),
            "failed strict eval must attach no files"
        );

        let receipt: Receipt = serde_json::from_value(out.structured.unwrap()).unwrap();
        assert!(
            !receipt.ok,
            "receipt.ok must be false on strict clamp failure"
        );
        assert!(receipt.artifact.is_none());
        assert!(receipt.preview.is_none());

        let clamp_notes: Vec<&str> = receipt
            .notes
            .iter()
            .map(String::as_str)
            .filter(|w| w.contains(" clamped to "))
            .collect();
        assert!(
            clamp_notes.len() >= 2,
            "expected at least 2 clamp warnings (cyl + cone), got: {:?}",
            receipt.notes
        );
        for clamp in &clamp_notes {
            assert!(
                out.content.contains(clamp),
                "error content must name each clamp ({clamp}), got: {}",
                out.content
            );
        }

        let obs = receipt.observation.as_deref().expect("observation present");
        let first_line = obs.lines().next().expect("first line");
        assert!(
            first_line.starts_with("WARNING: resolution clamped — "),
            "expected clamp banner in observation, got: {obs}"
        );
        for clamp in &clamp_notes {
            assert!(
                first_line.contains(clamp),
                "observation banner must name each clamp ({clamp}), got: {first_line}"
            );
        }
    }

    fn parse_observation_faces(obs: &str) -> Option<usize> {
        let (_, tail) = obs.split_once("F=")?;
        let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse().ok()
    }

    #[tokio::test]
    async fn forma_fork_supports_high_segs_and_tol() {
        let (tool, dir) = test_eval_tool().await;
        let session = SessionId::new();

        // 1. segs=1024 evaluates cleanly with no clamp warning and >= 1024 side faces.
        let out_segs = tool
            .call(
                ModelEvalArgs {
                    script: "c = cyl(1, 1, segs=1024)".to_owned(),
                    dialect: None,
                    strict: Some(true),
                    unit: None,
                    base: None,
                    title: Some("High Segs Cyl".into()),
                    render: Some(false),
                    size: None,
                },
                test_cx(session, "call-fork-segs-1024", dir.path()),
            )
            .await
            .unwrap();
        assert!(
            !out_segs.is_error,
            "cyl(1, 1, segs=1024) should evaluate cleanly: {}",
            out_segs.content
        );
        let r_segs: Receipt = serde_json::from_value(out_segs.structured.unwrap()).unwrap();
        assert!(r_segs.ok);
        assert!(
            !r_segs.notes.iter().any(|w| w.contains(" clamped to ")),
            "expected no clamp warning for segs=1024, got: {:?}",
            r_segs.notes
        );
        let obs_segs = r_segs
            .observation
            .as_deref()
            .expect("observation present for segs=1024");
        assert!(
            !obs_segs.contains("WARNING: resolution clamped"),
            "unexpected clamp banner in observation: {obs_segs}"
        );
        let obs_faces = parse_observation_faces(obs_segs)
            .unwrap_or_else(|| panic!("expected F=<count> in observation: {obs_segs}"));
        assert!(
            obs_faces >= 1024,
            "expected >= 1024 faces in observation F=, got {obs_faces} ({obs_segs})"
        );
        assert!(
            r_segs.faces.unwrap_or(0) >= 1024,
            "expected >= 1024 triangulated faces in receipt, got {:?}",
            r_segs.faces
        );

        // 2. tol=0.0001 evaluates cleanly without error.
        let out_tol = tool
            .call(
                ModelEvalArgs {
                    script: "t = cyl(0.7, 3, tol=0.0001)".to_owned(),
                    dialect: None,
                    strict: Some(true),
                    unit: None,
                    base: None,
                    title: Some("Tol Cyl".into()),
                    render: Some(false),
                    size: None,
                },
                test_cx(session, "call-fork-tol", dir.path()),
            )
            .await
            .unwrap();
        assert!(
            !out_tol.is_error,
            "cyl(0.7, 3, tol=0.0001) should evaluate cleanly: {}",
            out_tol.content
        );
        let r_tol: Receipt = serde_json::from_value(out_tol.structured.unwrap()).unwrap();
        assert!(r_tol.ok);
        assert!(
            !r_tol.notes.iter().any(|w| w.contains(" clamped to ")),
            "expected no clamp warning for tol=0.0001, got: {:?}",
            r_tol.notes
        );
        let obs_tol = r_tol
            .observation
            .as_deref()
            .expect("observation present for tol=0.0001");
        assert!(
            !obs_tol.contains("WARNING: resolution clamped"),
            "unexpected clamp banner in observation: {obs_tol}"
        );
        let tol_faces = parse_observation_faces(obs_tol)
            .unwrap_or_else(|| panic!("expected F=<count> in observation: {obs_tol}"));
        assert!(
            tol_faces > 0 && r_tol.faces.unwrap_or(0) > 0,
            "expected positive face counts for tol=0.0001, got F={tol_faces}, receipt.faces={:?}",
            r_tol.faces
        );
    }

    struct MutatingGlbKernel {
        inner: crate::backend::FormaKernel,
        mutate: Box<dyn Fn(Vec<u8>) -> Vec<u8> + Send + Sync>,
    }

    impl crate::backend::Kernel for MutatingGlbKernel {
        fn name(&self) -> &'static str {
            "mutating-forma"
        }

        fn eval(
            &self,
            src: &str,
            dialect: Dialect,
            opts: &EvalOpts,
        ) -> Result<crate::scene::Model, KernelError> {
            self.inner.eval(src, dialect, opts)
        }

        fn eval_observed(
            &self,
            src: &str,
            dialect: Dialect,
            opts: &EvalOpts,
        ) -> Result<crate::backend::EvalOutput, KernelError> {
            self.inner.eval_observed(src, dialect, opts)
        }

        fn export(
            &self,
            model: &crate::scene::Model,
            format: Format,
        ) -> Result<Vec<u8>, KernelError> {
            let bytes = self.inner.export(model, format)?;
            if format == Format::Glb {
                Ok((self.mutate)(bytes))
            } else {
                Ok(bytes)
            }
        }

        fn render_cpu(
            &self,
            model: &crate::scene::Model,
            opts: &CpuRenderOpts,
        ) -> Result<Vec<u8>, KernelError> {
            self.inner.render_cpu(model, opts)
        }

        fn import(&self, bytes: &[u8], ext: &str) -> Result<crate::scene::Model, KernelError> {
            self.inner.import(bytes, ext)
        }
    }

    async fn test_engine_with_mutator(
        mutate: impl Fn(Vec<u8>) -> Vec<u8> + Send + Sync + 'static,
    ) -> (Arc<ThreeD>, TempDir) {
        let dir = TempDir::new().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let state = Arc::new(State::open(dir.path(), rt, Vec::new()).await.unwrap());
        let stores = Arc::new(Stores::new(state));
        let actor = ArtifactActor::spawn(ArtifactActor::new(stores));
        let kernel = Arc::new(MutatingGlbKernel {
            inner: crate::backend::FormaKernel::new(),
            mutate: Box::new(mutate),
        });
        let limits = crate::limits::Limits::from_config(&ThreeDConfig::default());
        let engine = Arc::new(ThreeD::with_kernel(kernel, limits).with_artifact_actor(actor));
        (engine, dir)
    }

    #[tokio::test]
    async fn model_eval_and_export_valid_glb_pass_byte_identical() {
        let (eval_tool, dir) = test_eval_tool().await;
        let export_tool = ModelExportTool(Arc::clone(&eval_tool.0));
        let session = SessionId::new();
        let script = "body = box(2, 1, 1) | cut(cyl(0.3, 2))";

        // Reference bytes directly from FormaKernel without tools layer.
        let direct_kernel = crate::backend::FormaKernel::new();
        let direct_model = direct_kernel
            .eval(script, Dialect::Pipe, &EvalOpts::default())
            .unwrap();
        let expected_bytes = direct_kernel.export(&direct_model, Format::Glb).unwrap();

        let eval_out = eval_tool
            .call(
                ModelEvalArgs {
                    script: script.to_owned(),
                    dialect: None,
                    strict: Some(false),
                    unit: None,
                    base: None,
                    title: Some("ValidPart".into()),
                    render: Some(false),
                    size: None,
                },
                test_cx(session, "call-valid-eval", dir.path()),
            )
            .await
            .unwrap();
        assert!(!eval_out.is_error, "{}", eval_out.content);
        let eval_json = eval_out.structured.clone().unwrap();
        assert!(
            eval_json.get("gltf_validation").is_none(),
            "clean valid export must omit gltf_validation field: {eval_json}"
        );
        let eval_receipt: Receipt = serde_json::from_value(eval_json).unwrap();
        assert!(eval_receipt.ok);
        let eval_art = eval_receipt.artifact.as_ref().unwrap();
        let eval_disk_bytes = std::fs::read(&eval_art.path).unwrap();
        assert_eq!(
            eval_disk_bytes, expected_bytes,
            "model_eval valid GLB bytes must be byte-identical"
        );

        let exp_out = export_tool
            .call(
                ModelExportArgs {
                    artifact: eval_art.id.clone(),
                    format: "glb".to_owned(),
                    unit: None,
                },
                test_cx(session, "call-valid-export", dir.path()),
            )
            .await
            .unwrap();
        assert!(!exp_out.is_error, "{}", exp_out.content);
        let exp_json = exp_out.structured.clone().unwrap();
        assert!(
            exp_json.get("gltf_validation").is_none(),
            "clean valid GLB export must omit gltf_validation field: {exp_json}"
        );
        let exp_receipt: Receipt = serde_json::from_value(exp_json).unwrap();
        assert!(exp_receipt.ok);
        let exp_disk_bytes = std::fs::read(&exp_receipt.artifact.as_ref().unwrap().path).unwrap();
        assert_eq!(
            exp_disk_bytes, expected_bytes,
            "model_export valid GLB bytes must be byte-identical"
        );
    }

    #[tokio::test]
    async fn model_eval_rejects_malformed_glb_with_structured_findings() {
        let (engine, dir) = test_engine_with_mutator(|glb| {
            crate::validate_gltf::test_support::make_accessor_overflow_glb(&glb)
        })
        .await;
        let eval_tool = ModelEvalTool(engine);
        let session = SessionId::new();

        let out = eval_tool
            .call(
                ModelEvalArgs {
                    script: "b = box(1, 1, 1)".to_owned(),
                    dialect: None,
                    strict: Some(false),
                    unit: None,
                    base: None,
                    title: Some("BrokenEval".into()),
                    render: Some(false),
                    size: None,
                },
                test_cx(session, "call-bad-eval", dir.path()),
            )
            .await
            .unwrap();

        assert!(out.is_error, "malformed GLB must fail model_eval");
        assert!(
            out.content.contains("ACCESSOR_OUT_OF_BOUNDS"),
            "error text must include code, got: {}",
            out.content
        );
        let receipt: Receipt = serde_json::from_value(out.structured.unwrap()).unwrap();
        assert!(!receipt.ok);
        assert!(receipt.artifact.is_none());
        assert!(
            receipt
                .notes
                .iter()
                .any(|n| n.starts_with("gltf: ") && n.contains("errors")),
            "expected gltf summary line in notes, got: {:?}",
            receipt.notes
        );
        let val = receipt
            .gltf_validation
            .as_ref()
            .expect("structured gltf_validation present");
        assert!(
            val.errors
                .iter()
                .any(|f| f.code == "ACCESSOR_OUT_OF_BOUNDS" && f.pointer == "/accessors/0"),
            "expected ACCESSOR_OUT_OF_BOUNDS finding, got: {:?}",
            val.errors
        );
    }

    #[tokio::test]
    async fn model_export_rejects_malformed_glb_with_structured_findings() {
        let dir = TempDir::new().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let state = Arc::new(State::open(dir.path(), rt, Vec::new()).await.unwrap());
        let stores = Arc::new(Stores::new(state));
        let actor = ArtifactActor::spawn(ArtifactActor::new(stores));
        let session = SessionId::new();

        // First commit a valid model artifact via a clean engine sharing the same ArtifactActor.
        let clean_engine =
            Arc::new(ThreeD::new(&ThreeDConfig::default()).with_artifact_actor(actor.clone()));
        let eval_out = ModelEvalTool(clean_engine)
            .call(
                ModelEvalArgs {
                    script: "b = box(1, 1, 1)".to_owned(),
                    dialect: None,
                    strict: Some(false),
                    unit: None,
                    base: None,
                    title: Some("SeedBox".into()),
                    render: Some(false),
                    size: None,
                },
                test_cx(session, "call-seed", dir.path()),
            )
            .await
            .unwrap();
        assert!(!eval_out.is_error, "{}", eval_out.content);
        let seed_receipt: Receipt = serde_json::from_value(eval_out.structured.unwrap()).unwrap();
        let art_id = seed_receipt.artifact.unwrap().id;

        // Now run model_export with a kernel that emits a malformed GLB (accessor overflow).
        let bad_kernel = Arc::new(MutatingGlbKernel {
            inner: crate::backend::FormaKernel::new(),
            mutate: Box::new(|glb| {
                crate::validate_gltf::test_support::make_accessor_overflow_glb(&glb)
            }),
        });
        let bad_engine = Arc::new(
            ThreeD::with_kernel(
                bad_kernel,
                crate::limits::Limits::from_config(&ThreeDConfig::default()),
            )
            .with_artifact_actor(actor),
        );

        let exp_out = ModelExportTool(bad_engine)
            .call(
                ModelExportArgs {
                    artifact: art_id,
                    format: "glb".to_owned(),
                    unit: None,
                },
                test_cx(session, "call-bad-export", dir.path()),
            )
            .await
            .unwrap();

        assert!(exp_out.is_error, "malformed GLB must fail model_export");
        assert!(
            exp_out.content.contains("ACCESSOR_OUT_OF_BOUNDS"),
            "error text must include code, got: {}",
            exp_out.content
        );
        let receipt: Receipt = serde_json::from_value(exp_out.structured.unwrap()).unwrap();
        assert!(!receipt.ok);
        assert!(receipt.artifact.is_none());
        assert!(
            receipt
                .notes
                .iter()
                .any(|n| n.starts_with("gltf: ") && n.contains("errors")),
            "expected gltf summary line in notes, got: {:?}",
            receipt.notes
        );
        let val = receipt
            .gltf_validation
            .as_ref()
            .expect("structured gltf_validation present");
        assert!(
            val.errors
                .iter()
                .any(|f| f.code == "ACCESSOR_OUT_OF_BOUNDS" && f.pointer == "/accessors/0"),
            "expected ACCESSOR_OUT_OF_BOUNDS finding, got: {:?}",
            val.errors
        );
    }

    #[tokio::test]
    async fn model_eval_and_export_pass_warning_only_glb_with_findings() {
        let (engine, dir) = test_engine_with_mutator(|glb| {
            crate::validate_gltf::test_support::make_warning_only_glb(&glb)
        })
        .await;
        let eval_tool = ModelEvalTool(Arc::clone(&engine));
        let export_tool = ModelExportTool(engine);
        let session = SessionId::new();

        let eval_out = eval_tool
            .call(
                ModelEvalArgs {
                    script: "b = box(1, 1, 1)".to_owned(),
                    dialect: None,
                    strict: Some(false),
                    unit: None,
                    base: None,
                    title: Some("WarnBox".into()),
                    render: Some(false),
                    size: None,
                },
                test_cx(session, "call-warn-eval", dir.path()),
            )
            .await
            .unwrap();

        assert!(
            !eval_out.is_error,
            "warning-only GLB must not fail model_eval: {}",
            eval_out.content
        );
        let eval_receipt: Receipt = serde_json::from_value(eval_out.structured.unwrap()).unwrap();
        assert!(eval_receipt.ok);
        assert!(eval_receipt.artifact.is_some());
        assert!(
            eval_receipt
                .notes
                .iter()
                .any(|n| n == "gltf: 0 errors, 1 warnings"),
            "expected gltf summary note, got: {:?}",
            eval_receipt.notes
        );
        let eval_val = eval_receipt
            .gltf_validation
            .as_ref()
            .expect("structured gltf_validation present for warning-only GLB");
        assert!(eval_val.errors.is_empty());
        assert_eq!(eval_val.warnings.len(), 1);
        assert_eq!(eval_val.warnings[0].code, "UNUSED_OBJECT");

        let art_id = eval_receipt.artifact.unwrap().id;
        let exp_out = export_tool
            .call(
                ModelExportArgs {
                    artifact: art_id,
                    format: "glb".to_owned(),
                    unit: None,
                },
                test_cx(session, "call-warn-export", dir.path()),
            )
            .await
            .unwrap();

        assert!(
            !exp_out.is_error,
            "warning-only GLB must not fail model_export: {}",
            exp_out.content
        );
        let exp_receipt: Receipt = serde_json::from_value(exp_out.structured.unwrap()).unwrap();
        assert!(exp_receipt.ok);
        assert!(exp_receipt.artifact.is_some());
        assert!(
            exp_receipt
                .notes
                .iter()
                .any(|n| n == "gltf: 0 errors, 1 warnings"),
            "expected gltf summary note, got: {:?}",
            exp_receipt.notes
        );
        let exp_val = exp_receipt
            .gltf_validation
            .as_ref()
            .expect("structured gltf_validation present for warning-only GLB export");
        assert!(exp_val.errors.is_empty());
        assert_eq!(exp_val.warnings.len(), 1);
        assert_eq!(exp_val.warnings[0].code, "UNUSED_OBJECT");
    }
}
