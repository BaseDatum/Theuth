//! In-process SVG and raster image toolkit (`svg-toolkit`).
//!
//! Provides runtime tools for structured SVG construction, visual/lint verification,
//! multi-format export, raster-to-SVG tracing, animation/frame rendering, and raster editing.

pub mod animate;
pub mod build;
pub mod export;
pub mod frames;
pub mod image_edit;
pub mod io;
pub mod palette_util;
pub mod trace;
pub mod verify;

use std::sync::Arc;

use kameo::actor::ActorRef;
use runtime::Runtime;
use tools::{RegisterTool, ToolRegistry};

/// Register all SVG & image toolkit runtime tools on the engine's [`ToolRegistry`].
pub async fn register(rt: &Runtime) {
    if let Some(reg) = rt
        .lookup_when::<ToolRegistry>(tools::REGISTRY_ACTOR)
        .await
    {
        register_on(&reg).await;
    }
}

/// Register all SVG & image toolkit runtime tools directly on `reg`.
pub async fn register_on(reg: &ActorRef<ToolRegistry>) {
    let _ = reg.ask(RegisterTool(Arc::new(build::SvgBuildTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(verify::SvgVerifyTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(export::SvgExportTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(trace::SvgTraceTool))).await;
    let _ = reg
        .ask(RegisterTool(Arc::new(animate::SvgAnimateTool)))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(frames::SvgFramesTool)))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(image_edit::ImageEditTool)))
        .await;
}

/// Engine plugin registering the SVG & image toolkit tools.
pub struct SvgToolkitPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for SvgToolkitPlugin {
    fn name(&self) -> &'static str {
        "svg_toolkit"
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        let rt = rt.clone();
        tokio::spawn(async move {
            register(&rt).await;
        });
        Ok(())
    }
}
