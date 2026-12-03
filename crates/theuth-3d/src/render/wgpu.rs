// 236-STUB(P3): offscreen wgpu perspective renderer owned by P3.

//! Offscreen wgpu perspective renderer (stub for P3).

use crate::backend::KernelError;
use crate::render::{Png, RenderOpts};
use crate::scene::Scene3d;

/// Render a [`Scene3d`] via wgpu (implemented in P3).
pub fn render_scene_png(_scene: &Scene3d, _opts: RenderOpts) -> Result<Png, KernelError> {
    Err(KernelError::Failed(
        "wgpu scene renderer is not enabled yet (implemented in P3)".into(),
    ))
}
