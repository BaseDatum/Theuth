//! Pure-Rust CPU orthographic renderer for model thumbnails and fallback (design §7.1).

use crate::backend::{CpuRenderOpts, FormaKernel, Kernel, KernelError};
use crate::limits::{HARD_MAX_PREVIEW_SIZE, MIN_PREVIEW_SIZE};
use crate::render::{Png, RenderOpts};
use crate::scene::Model;

/// Render `model` to a PNG via [`FormaKernel::render_cpu`] using our merged mesh (#58 workaround).
pub fn render_model_png(model: &Model, opts: RenderOpts) -> Result<Png, KernelError> {
    let size = opts.size.clamp(MIN_PREVIEW_SIZE, HARD_MAX_PREVIEW_SIZE);
    let kernel = FormaKernel::new();
    let bytes = kernel.render_cpu(
        model,
        &CpuRenderOpts {
            size,
            view: opts.view,
        },
    )?;
    Ok(Png {
        bytes,
        width: size,
        height: size,
        notes: Vec::new(),
    })
}

/// Render a model binary blob (`.glb`, `.stl`, `.obj`) to a contact-sheet PNG.
///
/// Used as the `artifact` crate's preview callback when `show{path: "part.glb"}`
/// ingests a model without a pre-rendered `.preview.png` sidecar.
pub fn render_model_bytes_png(bytes: &[u8], ext: &str, size: u32) -> Result<Vec<u8>, KernelError> {
    let kernel = FormaKernel::new();
    let model = kernel.import(bytes, ext)?;
    let png = render_model_png(
        &model,
        RenderOpts {
            size,
            ..RenderOpts::default()
        },
    )?;
    Ok(png.bytes)
}
