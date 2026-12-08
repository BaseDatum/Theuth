//! Native 3D layer facade (`theuth-3d`, design doc 236, contract rev 1).
//!
//! Owns our scene interchange (`Scene3d`), internal `Model` types, bounded
//! modeling kernel seam (`Kernel` / `FormaKernel`), offscreen picture paths,
//! and runtime tools (`model_eval`, `model_render`, `model_export`).
//! No `forma-core` or `forma-lang` type is exposed in this crate's public API.

pub mod backend;
pub mod eval;
pub mod limits;
pub mod render;
pub mod scene;
pub mod spec;
pub mod tools;
pub mod tools_scene;

use std::sync::Arc;

use runtime::Runtime;

pub use eval::ThreeD;
pub use limits::{Appearance, Limits, Renderer, ThreeDConfig};
pub use render::{Png, RenderOpts, render_model_png, render_scene_png};
pub use scene::*;

/// Bundled Forma 3D modeling and `.scene3d` system skill (installed into `<data_dir>/skills/forma.md`).
pub const FORMA_SKILL: &str = include_str!("../../../skills/system/forma/SKILL.md");

/// Engine plugin wiring `agent.three_d` config, the artifact preview callback,
/// the `model3d` fence renderer, and the Python-callable 3D runtime tools.
pub struct ThreeDPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for ThreeDPlugin {
    fn name(&self) -> &'static str {
        "three_d"
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        let cfg: ThreeDConfig = rt
            .config
            .extract_inner("agent.three_d")
            .unwrap_or_default();
        if !cfg.enabled {
            tracing::info!(target: "theuth_3d", "agent.three_d disabled by config");
            return Ok(());
        }

        let limits = Limits::from_config(&cfg);
        let preview_size = limits.preview_size;
        artifact::install_model_preview(Arc::new(move |bytes, ext| {
            render::cpu::render_model_bytes_png(bytes, ext, preview_size)
                .map_err(|e| e.to_string())
        }));

        let fence_renderer = limits.renderer;
        let fence_png_cap = limits.png_max_bytes;
        artifact::snapshot::register_model3d_renderer(Arc::new(
            move |source_json, width_css_px, app, scale| {
                let scene = spec::parse(source_json.as_bytes()).map_err(|e| e.to_string())?;
                let size = width_css_px
                    .saturating_mul(scale.clamp(1, 3))
                    .clamp(limits::MIN_PREVIEW_SIZE, 1568.min(limits::HARD_MAX_PREVIEW_SIZE));
                let appearance = match app {
                    artifact::preview::Appearance::Dark => Appearance::Dark,
                    artifact::preview::Appearance::Light => Appearance::Light,
                };
                let opts = RenderOpts {
                    size,
                    view: backend::CpuView::Iso,
                    camera: None,
                    appearance,
                    labels: true,
                };
                let png = match fence_renderer {
                    Renderer::Cpu => render::wgpu::render_scene_png_no_adapter(&scene, opts),
                    Renderer::Auto | Renderer::Gpu => render::wgpu::render_scene_png(&scene, opts),
                }
                .map_err(|e| e.to_string())?;
                if png.bytes.len() as u64 > fence_png_cap {
                    return Err(format!(
                        "rendered PNG is {} bytes, exceeding cap ({fence_png_cap})",
                        png.bytes.len()
                    ));
                }
                Ok(png.bytes)
            },
        ));

        let three_d = Arc::new(ThreeD::new(&cfg));
        let rt = rt.clone();
        tokio::spawn(async move {
            tools::register(&rt, three_d).await;
        });
        Ok(())
    }
}
