//! Off-thread Typst block snapshot renderer.
//!
//! Compiles Typst source through the engine's `typst_compile` RPC (`methods::TypstCompile`,
//! which invokes the workspace `typeset` crate with full package/font support) using the exact
//! requested theme (`Dark` / `Light`), then rasterizes page 1 SVG to a D4-bounded PNG on a
//! background worker thread with an opaque theme background and optional standalone SVG.

use std::thread;

use crate::rpc::Rpc;
use crate::session::diagram_frame::color_hex;
use crate::snapshot::{fit_svg, rasterize_svg_d4, standalone_svg};
use crate::theme::{self, Tok};
use crate::wire::{methods, types};

/// Completed Typst block snapshot payload.
#[derive(Clone, Debug)]
pub struct TypstSnapshotResult {
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
    pub svg: Option<String>,
}

/// Build the `types::Theme` payload for `methods::TypstCompile` from the given appearance.
pub fn build_typst_theme(dark: bool) -> types::Theme {
    let t: &Tok = if dark {
        theme::dark()
    } else {
        theme::light()
    };
    types::Theme {
        accent: color_hex(t.fg_accent),
        appearance: if dark {
            types::TypstAppearance::Dark
        } else {
            types::TypstAppearance::Light
        },
        bg: color_hex(t.bg_page),
        fg: color_hex(t.fg_primary),
        font: Some("Inter, system-ui, sans-serif".into()),
        mono_font: Some("ui-monospace, monospace".into()),
        muted: color_hex(t.fg_tertiary),
        size_pt: Some(11.0),
    }
}

/// Compile a Typst snippet via `methods::TypstCompile` and rasterize its first page off-thread
/// under D4 caps (`MAX_SIDE`, `MAX_PNG_BYTES`, `MAX_SVG_BYTES`).
pub fn render_typst_block(
    rpc: &Rpc,
    source: String,
    width: u32,
    scale: u32,
    appearance: types::ArtifactAppearance,
    done: impl FnOnce(Result<TypstSnapshotResult, String>) + Send + 'static,
) {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        done(Err("empty typst source".into()));
        return;
    }

    let dark = matches!(appearance, types::ArtifactAppearance::Dark);
    let typst_theme = build_typst_theme(dark);
    let done = std::sync::Mutex::new(Some(done));

    rpc.call::<methods::TypstCompile>(
        (
            source,
            types::Layout::Inline,
            Some(typst_theme),
            None,
            None,
        ),
        move |_s, res, _tx| {
            let Some(cb) = done.lock().ok().and_then(|mut g| g.take()) else {
                return;
            };
            match res {
                Ok(output) => {
                    if !output.ok {
                        let msg = output
                            .diagnostics
                            .iter()
                            .find(|d| d.severity == "error")
                            .or_else(|| output.diagnostics.first())
                            .map(|d| {
                                if d.line > 0 {
                                    format!("line {}: {}", d.line, d.message)
                                } else {
                                    d.message.clone()
                                }
                            })
                            .unwrap_or_else(|| "Typst compile failed".into());
                        cb(Err(msg));
                        return;
                    }
                    let Some(page) = output.pages.into_iter().next() else {
                        cb(Err("Typst compile produced no pages".into()));
                        return;
                    };
                    if page.svg.is_empty() {
                        cb(Err("Typst page SVG was empty".into()));
                        return;
                    }
                    thread::spawn(move || {
                        cb(rasterize_typst_svg(&page.svg, width, scale, dark));
                    });
                }
                Err(err) => cb(Err(format!("Typst compile RPC failed: {}", err.message))),
            }
        },
    );
}

/// Synchronously rasterize an already-compiled Typst page SVG into a D4-bounded PNG + standalone
/// SVG. Call from a background worker thread (never the UI thread).
pub fn rasterize_typst_svg(
    raw_svg: &str,
    width: u32,
    scale: u32,
    dark: bool,
) -> Result<TypstSnapshotResult, String> {
    let bg = if dark {
        theme::dark().bg_page
    } else {
        theme::light().bg_page
    };
    let standalone = standalone_svg(raw_svg, bg);
    let (w, h, png) = rasterize_svg_d4(&standalone, width, scale, bg)?;
    Ok(TypstSnapshotResult {
        width: w,
        height: h,
        png,
        svg: fit_svg(Some(standalone)),
    })
}
