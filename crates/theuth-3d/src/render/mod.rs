//! Offscreen picture rendering without a DOM (design §7, contract §1).

pub mod cpu;
pub mod labels;
pub mod wgpu;

use crate::backend::{CpuView, KernelError};
use crate::limits::{Appearance, DEFAULT_PREVIEW_SIZE};
use crate::scene::{Camera, Model, Scene3d};

/// Rendered PNG image bytes plus dimensions and any fallback notes.
#[derive(Clone, Debug)]
pub struct Png {
    /// Encoded PNG bytes.
    pub bytes: Vec<u8>,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Optional notes (e.g. fallback explanations).
    pub notes: Vec<String>,
}

/// Options for [`render_model_png`] and [`render_scene_png`].
#[derive(Clone, Debug)]
pub struct RenderOpts {
    /// Square output edge length in pixels (`128..=2048`, default `1024`).
    pub size: u32,
    /// Named model view preset (`quad`, `front`, `back`, `left`, `right`, `top`, `iso`, `hero`).
    pub view: CpuView,
    /// Optional explicit camera (used by wgpu path in P3).
    pub camera: Option<Camera>,
    /// Background appearance.
    pub appearance: Appearance,
    /// Whether to draw SVG labels/axes overlay (wgpu path in P3).
    pub labels: bool,
}

impl Default for RenderOpts {
    fn default() -> Self {
        Self {
            size: DEFAULT_PREVIEW_SIZE,
            view: CpuView::Quad,
            camera: None,
            appearance: Appearance::Auto,
            labels: false,
        }
    }
}

/// Render a [`Model`] to an offscreen PNG using the pure-Rust CPU path.
pub fn render_model_png(model: &Model, opts: RenderOpts) -> Result<Png, KernelError> {
    cpu::render_model_png(model, opts)
}

/// Render a [`Scene3d`] to an offscreen PNG.
///
/// Full GPU + SVG overlay rendering lands in P3 (`render::wgpu`, `render::labels`).
pub fn render_scene_png(scene: &Scene3d, opts: RenderOpts) -> Result<Png, KernelError> {
    wgpu::render_scene_png(scene, opts)
}
