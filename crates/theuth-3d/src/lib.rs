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

/// Engine plugin wiring `agent.three_d` config, the artifact preview callback,
/// and the Python-callable 3D runtime tools.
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

        let preview_size = Limits::from_config(&cfg).preview_size;
        artifact::install_model_preview(Arc::new(move |bytes, ext| {
            render::cpu::render_model_bytes_png(bytes, ext, preview_size)
                .map_err(|e| e.to_string())
        }));

        let three_d = Arc::new(ThreeD::new(&cfg));
        let rt = rt.clone();
        tokio::spawn(async move {
            tools::register(&rt, three_d).await;
        });
        Ok(())
    }
}
