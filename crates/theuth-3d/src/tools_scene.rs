//! Runtime-only (Python-callable) `scene3d_build` tool (contract §4, design §5.1).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use artifact::{ARTIFACT_ACTOR, Artifact, ArtifactActor, CommitWithSidecars, Kind};
use kameo::actor::ActorRef;
use schemars::JsonSchema;
use serde::Deserialize;
use tools::{RegisterTool, Risk, Tool, ToolCx, ToolOutput, ToolRegistry};

use crate::backend::{CpuView, KernelError};
use crate::eval::ThreeD;
use crate::limits::{HARD_MAX_PREVIEW_SIZE, MIN_PREVIEW_SIZE, Renderer};
use crate::render::RenderOpts;
use crate::scene::camera_math::{default_camera_for_bounds, scene_bounds};
use crate::scene::{Axes, Camera, CameraMode, Layer, SCENE_VERSION, Scene3d};
use crate::spec::{resolve_graph_layouts, serialize_artifact, validate};
use crate::tools::{ArtifactRef, LayerSummary, Receipt};

/// Maximum image edge length returned in `ToolOutput::files` for VLM inspection (contract §4).
const VLM_MAX_PREVIEW_PX: u32 = 1024;

/// Arguments for [`Scene3dBuildTool`] (contract §4).
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct Scene3dBuildArgs {
    /// Complete `.scene3d` document (mutually exclusive with `layers`).
    #[serde(default)]
    pub spec: Option<Scene3d>,
    /// Ordered layer list; camera and axes are auto-framed (mutually exclusive with `spec`).
    #[serde(default)]
    pub layers: Option<Vec<Layer>>,
    /// Optional scene title / filename stem.
    #[serde(default)]
    pub title: Option<String>,
    /// Render and attach a preview PNG (default `true`).
    #[serde(default)]
    pub render: Option<bool>,
    /// Preview PNG edge size in pixels (default `1024`, clamped `128..=2048`; VLM attachment ≤ `1024`).
    #[serde(default)]
    pub size: Option<u32>,
    /// Optional explicit camera override.
    #[serde(default)]
    pub camera: Option<Camera>,
}

/// `scene3d_build`: validate, store, and optionally render a `.scene3d` data-visualization scene.
pub struct Scene3dBuildTool(pub Arc<ThreeD>);

#[async_trait::async_trait]
impl Tool for Scene3dBuildTool {
    const NAME: &'static str = "scene3d_build";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = false;
    const CONSUMES_SECRETS: bool = false;
    type Args = Scene3dBuildArgs;

    fn description(&self) -> String {
        "Validate and store a `.scene3d` 3D data visualization artifact from either a full `spec` \
         or a `layers` list (pass exactly one). Optionally renders an offscreen preview PNG \
         (default `render=true`) via wgpu + SVG labels, falling back to CPU ortho if no GPU \
         adapter is present."
            .to_owned()
    }

    async fn call(&self, a: Scene3dBuildArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let t0 = Instant::now();
        let mut notes: Vec<String> = Vec::new();

        let scene = match (a.spec, a.layers) {
            (Some(_), Some(_)) | (None, None) => {
                return Ok(ToolOutput::err(
                    "scene3d_build requires exactly one of `spec` or `layers`",
                ));
            }
            (Some(mut spec), None) => {
                if let Some(title) = a.title.clone().filter(|t| !t.trim().is_empty())
                    && spec.title.is_none()
                {
                    spec.title = Some(title);
                }
                if let Some(cam) = a.camera {
                    spec.camera = cam;
                }
                spec
            }
            (None, Some(layers)) => {
                let placeholder_cam = Camera {
                    mode: CameraMode::Perspective,
                    target: [0.0, 0.0, 0.0],
                    distance: 4.0,
                    yaw: 35.0,
                    pitch: 22.0,
                    fov: Some(42.0),
                };
                let draft = Scene3d {
                    v: SCENE_VERSION,
                    title: a.title.clone().filter(|t| !t.trim().is_empty()),
                    camera: a.camera.clone().unwrap_or(placeholder_cam),
                    axes: Some(Axes {
                        grid: Some(true),
                        ..Axes::default()
                    }),
                    layers,
                    legend: None,
                    caption: None,
                };
                if let Err(err) = validate(&draft) {
                    return Ok(ToolOutput::err(format!(
                        "invalid .scene3d spec at {}: {} — fix the offending field and retry",
                        err.at, err.msg
                    )));
                }
                let (mut resolved, laid_out) = resolve_graph_layouts(&draft);
                if laid_out {
                    notes.push(
                        "deterministic 3D force layout applied to position-less graph".to_owned(),
                    );
                }
                if a.camera.is_none() {
                    let bounds = scene_bounds(&resolved);
                    resolved.camera = default_camera_for_bounds(&bounds);
                }
                resolved
            }
        };

        if let Err(err) = validate(&scene) {
            return Ok(ToolOutput::err(format!(
                "invalid .scene3d spec at {}: {} — fix the offending field and retry",
                err.at, err.msg
            )));
        }

        let scene_bytes = match serialize_artifact(&scene) {
            Ok(b) => b,
            Err(err) => {
                return Ok(ToolOutput::err(format!(
                    "serialize .scene3d failed ({}): {} — reduce layer counts or precision",
                    err.at, err.msg
                )));
            }
        };

        let do_render = a.render.unwrap_or(true);
        let size = a
            .size
            .unwrap_or(self.0.limits().preview_size)
            .clamp(MIN_PREVIEW_SIZE, HARD_MAX_PREVIEW_SIZE);

        let preview_bytes = if do_render {
            let appearance = self.0.limits().appearance;
            let renderer = self.0.limits().renderer;
            let scene_clone = scene.clone();
            let render_opts = RenderOpts {
                size,
                view: CpuView::Iso,
                camera: None,
                appearance,
                labels: true,
            };
            let png = match tokio::task::spawn_blocking(move || match renderer {
                Renderer::Cpu => {
                    crate::render::wgpu::render_scene_png_no_adapter(&scene_clone, render_opts)
                }
                Renderer::Auto | Renderer::Gpu => {
                    crate::render::wgpu::render_scene_png(&scene_clone, render_opts)
                }
            })
            .await
            {
                Ok(Ok(p)) => p,
                Ok(Err(e)) => return Ok(ToolOutput::err(format_kernel_error(&e))),
                Err(join_err) => {
                    return Ok(ToolOutput::err(format!(
                        "scene render panicked: {join_err}"
                    )));
                }
            };

            let png_cap = self.0.limits().png_max_bytes;
            if png.bytes.len() as u64 > png_cap {
                return Ok(ToolOutput::err(format!(
                    "rendered PNG is {} bytes, exceeding agent.three_d.png_max_bytes ({png_cap}) — pass a smaller `size`",
                    png.bytes.len()
                )));
            }
            notes.extend(png.notes);
            Some(png.bytes)
        } else {
            None
        };

        let actor = match resolve_artifact_actor(&self.0) {
            Ok(a) => a,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let slug = slug_from_title(
            a.title
                .as_deref()
                .or(scene.title.as_deref())
                .or(Some("scene")),
        );
        let file_name = format!("{slug}.scene3d");
        let title = scene
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| file_name.clone());

        let stored = match actor
            .ask(CommitWithSidecars {
                session: cx.session,
                call_id: cx.call_id.clone(),
                name: file_name,
                title,
                kind: Kind::Scene,
                bytes: scene_bytes,
                source: None,
                preview: preview_bytes,
            })
            .await
        {
            Ok(art) => art,
            Err(e) => return Ok(ToolOutput::err(format!("store .scene3d artifact: {e}"))),
        };

        let layer_summaries: Vec<LayerSummary> = scene
            .layers
            .iter()
            .map(|l| LayerSummary {
                kind: l.kind_str().to_owned(),
                count: l.item_count(),
            })
            .collect();

        let ms = t0.elapsed().as_millis() as u64;
        let preview_ref = stored.preview.as_ref().map(|p| ArtifactRef {
            id: stored.id.clone(),
            name: format!("{}.preview.png", stored.id),
            path: p.display().to_string(),
            kind: Kind::Image.as_str().to_owned(),
        });
        let files: Vec<PathBuf> = if size <= VLM_MAX_PREVIEW_PX {
            stored.preview.iter().cloned().collect()
        } else {
            Vec::new()
        };
        let preview_note = if !files.is_empty() {
            " · preview attached"
        } else {
            ""
        };
        let layer_word = if layer_summaries.len() == 1 {
            "layer"
        } else {
            "layers"
        };
        let kinds_desc = layer_summaries
            .iter()
            .map(|l| format!("{} {}", l.count, l.kind))
            .collect::<Vec<_>>()
            .join(", ");
        let summary = format!(
            "scene3d_build ok · {} · {} {} ({}) · {} · {:.1} ms{preview_note}",
            stored.name,
            layer_summaries.len(),
            layer_word,
            kinds_desc,
            platform::fmt::bytes(stored.bytes),
            t0.elapsed().as_secs_f64() * 1000.0,
        );

        let receipt = Receipt {
            ok: true,
            artifact: Some(artifact_ref(&stored)),
            preview: preview_ref,
            observation: None,
            parts: None,
            faces: None,
            layers: Some(layer_summaries),
            ms,
            notes,
            gltf_validation: None,
        };

        Ok(ToolOutput {
            content: summary,
            is_error: false,
            structured: serde_json::to_value(&receipt).ok(),
            files,
        })
    }
}

/// Register `scene3d_build` on `reg`.
pub async fn register_scene(reg: &ActorRef<ToolRegistry>, three_d: Arc<ThreeD>) {
    let _ = reg
        .ask(RegisterTool(Arc::new(Scene3dBuildTool(three_d))))
        .await;
}

fn artifact_ref(a: &Artifact) -> ArtifactRef {
    ArtifactRef {
        id: a.id.clone(),
        name: a.name.clone(),
        path: a.path.display().to_string(),
        kind: a.kind.as_str().to_owned(),
    }
}

fn resolve_artifact_actor(three_d: &ThreeD) -> Result<ActorRef<ArtifactActor>, String> {
    if let Some(actor) = three_d.artifact_actor() {
        return Ok(actor);
    }
    ActorRef::<ArtifactActor>::lookup(ARTIFACT_ACTOR)
        .map_err(|e| format!("artifact actor lookup failed: {e}"))?
        .ok_or_else(|| "artifact store is not running".to_owned())
}

fn format_kernel_error(err: &KernelError) -> String {
    match err {
        KernelError::Refused(msg) => msg.clone(),
        KernelError::Failed(msg) => msg.clone(),
        KernelError::Panic(msg) => msg.clone(),
        KernelError::Abandoned => "scene render abandoned after wall-clock deadline".to_owned(),
    }
}

fn slug_from_title(title: Option<&str>) -> String {
    let raw = title.unwrap_or("scene").trim();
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
        "scene".to_owned()
    } else {
        trimmed.to_owned()
    }
}
