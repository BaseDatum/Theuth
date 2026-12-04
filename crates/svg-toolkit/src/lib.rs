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
use tools::{RegisterPrompt, RegisterTool, ToolRegistry};

/// Bundled SVG & image craft system skill (installed into `<data_dir>/skills/svg-craft.md`).
pub const SVG_CRAFT_SKILL: &str = include_str!("../../../skills/system/svg-craft/SKILL.md");

/// System-prompt paragraph registered as `RegisterPrompt { plugin: "svg_toolkit" }`.
pub const PROMPT: &str = "## SVG & image toolkit\n\
Create, verify, animate, trace, and export SVGs and edit raster images in-process with the \
Python runtime tools `svg_build`, `svg_verify`, `svg_export`, `svg_trace`, `svg_animate`, \
`svg_frames`, and `image_edit` (load `load_skill(\"svg-craft\")` for icon-grid discipline, \
JSON specs, and build → verify → iterate → export recipes). Never hand-write raw `<path d>` \
coordinates when `svg_build` primitives, `boolean` ops, `stroke_to_outline`, or outlined `text` \
can generate clean vector geometry; always inspect the preview PNGs and `svg_verify` contact \
sheet before handing off with `show{path}`.";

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
    let _ = reg
        .ask(RegisterPrompt {
            plugin: "svg_toolkit",
            text: PROMPT.to_owned(),
        })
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
