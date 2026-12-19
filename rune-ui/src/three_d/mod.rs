//! Real interactive 3D viewer and offscreen PNG renderer for models (GLB, glTF,
//! STL, OBJ, PLY, Forma) and `.scene3d` data visualizations.
//!
//! Owned by lane `gaps-3d-render` (SEAM D).
//!
//! Renders real perspective/orthographic 3D geometry via a shared headless
//! `wgpu 31` renderer (with warm-studio 3-point + hemisphere lighting, ACES
//! Filmic tone mapping, procedural power-of-10 ground grid, 4x MSAA, zero-feature
//! wireframe edges, instanced circular point sprites, and CPU software fallback)
//! published asynchronously to a Rune [`NativeSurface`](rune::native_surface::NativeSurface)
//! so 60 fps camera orbit/pan/zoom performs zero Rune view commits.

#![allow(dead_code)]

pub mod camera;
pub mod geometry;
pub mod gpu;
pub mod loaders;
pub mod measure;
pub mod pick;
pub mod scene3d;
pub mod theme;
pub mod worker;

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use rune::{
    Cursor, Cx, Drag, El, MagnifyEvent, Phase, PointerButton, PointerEvent, SurfaceFit, Tx, Waker,
    WheelEvent, col, el, row, text,
};

use crate::icons;
use crate::theme::{radius, sp, text_px, text_xs, tok_for, weight};
use crate::three_d::geometry::WorldLabelKind;
use crate::three_d::measure::format_distance;
use crate::three_d::theme::{resolve_model_theme, rgb_to_rune_color};

// ── Frozen SEAM D Public Interface ─────────────────────────────────────────

/// Supported 3D model binary/text formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModelFormat {
    Glb,
    Gltf,
    Stl,
    Obj,
    Ply,
    Forma,
}

/// Source for a 3D model asset.
#[derive(Clone, Debug)]
pub enum ModelSource {
    Bytes {
        data: Arc<[u8]>,
        format: ModelFormat,
    },
    Path(PathBuf),
    Url(String),
}

/// Declarative specification for a 3D viewport or offscreen render.
#[derive(Clone, Debug)]
pub struct ViewerSpec {
    pub key: String,
    pub model: Option<ModelSource>,
    /// Scene3D JSON spec (same JSON schema the React `Scene3DView` and `theuth-3d-spec` take).
    pub scene: Option<serde_json::Value>,
    pub view: Option<String>,
    pub wireframe: bool,
    pub measure: bool,
    pub height: f32,
    pub dark: bool,
}

/// Events emitted from an interactive 3D viewer to its caller.
#[derive(Clone, Debug, PartialEq)]
pub enum ViewerEvent {
    Loaded { triangles: u64, bounds: [f32; 6] },
    Error(String),
    Picked(Option<String>),
    CameraChanged,
}

/// Imperative commands dispatched to an active 3D viewer by key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerCmd {
    ResetView,
    SetView(String),
    Wireframe(bool),
    Measure(bool),
    Screenshot,
}

// ── App Lifecycle Integration Hooks (called from app.rs) ───────────────────

/// Register the Rune application [`Waker`] so background 3D frame renders and
/// off-thread model loads wake the window immediately. Call once in `app.rs::setup`.
pub fn init_waker(waker: Waker) {
    worker::init_waker(waker);
}

/// Returns `true` if any 3D viewer finished loading or changed visible overlay
/// state since the last poll. Call in `app.rs::poll`.
pub fn take_pending_ui_updates() -> bool {
    worker::take_pending_ui_updates()
}

/// Monotonic revision counter bumped only when 3D overlay/load UI state changes.
pub fn ui_revision() -> u64 {
    worker::ui_revision()
}

// ── Frozen SEAM D Entry Points ─────────────────────────────────────────────

/// Interactive perspective/orthographic 3D viewer matching `Model3DStage` / `Scene3DView`.
///
/// Controls:
/// - Left drag: orbit (with smooth exponential damping)
/// - Right drag, middle drag, or Shift + left drag: pan
/// - Scroll wheel or trackpad pinch: zoom
/// - Click (in Measure mode): pick 3D surface point to measure distance + Δx/Δy/Δz
/// - Hover / click (in Scene3D mode): raycast pick + 3D highlight
pub fn viewer<S: 'static>(
    spec: &ViewerSpec,
    _cx: &mut Cx<S>,
    on_event: impl Fn(&mut S, ViewerEvent, &mut Tx) + 'static,
) -> El {
    let handle = worker::get_or_create(&spec.key, spec.dark);
    handle.sync_spec(spec);
    let snap = handle.snapshot();
    let t = tok_for(spec.dark);
    let model_theme = resolve_model_theme(spec.dark);

    let bg_rgb = snap
        .scene
        .as_ref()
        .and_then(|s| s.bg_override)
        .unwrap_or(model_theme.bg);
    let bg_color = rgb_to_rune_color(bg_rgb);
    let stage_h = spec.height.max(120.0);

    let on_ev: Rc<dyn Fn(&mut S, ViewerEvent, &mut Tx)> = Rc::new(on_event);

    // Track incremental drag delta inside `Drag::data_xy` so orbit/pan moves smoothly
    // with zero external state allocations.
    let h_drag = handle.clone();
    let cb_drag = on_ev.clone();

    let h_wheel = handle.clone();
    let cb_wheel = on_ev.clone();

    let h_mag = handle.clone();
    let cb_mag = on_ev.clone();

    let h_move = handle.clone();
    let cb_move = on_ev.clone();

    let h_hover = handle.clone();
    let cb_hover = on_ev.clone();

    let h_layout = handle.clone();
    let h_unmount = handle.clone();

    let cursor = if snap.measure_active {
        Cursor::Crosshair
    } else {
        Cursor::Grab
    };

    let surface_el = el()
        .key(format!("3d:surface:{}", spec.key))
        .w_full()
        .h_full()
        .native_surface(&handle.surface, SurfaceFit::Fill)
        .cursor(cursor)
        .pointer_buttons([PointerButton::Secondary, PointerButton::Middle])
        .on_layout_any(move |rect: [f32; 4], tx: &mut Tx| {
            h_layout.set_layout(rect[2], rect[3], tx.scale());
            tx.live_only();
        })
        .on_unmount_any(move |tx: &mut Tx| {
            h_unmount.set_unmounted();
            tx.live_only();
        })
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            match d.phase {
                Phase::Down => {
                    d.data_xy = [d.dx, d.dy];
                    tx.live_only();
                }
                Phase::Move => {
                    let step_x = d.dx - d.data_xy[0];
                    let step_y = d.dy - d.data_xy[1];
                    d.data_xy = [d.dx, d.dy];
                    let is_pan = matches!(
                        tx.button(),
                        PointerButton::Secondary | PointerButton::Middle
                    ) || d.press_mods().shift;
                    if is_pan {
                        h_drag.pan_drag(step_x, step_y);
                    } else {
                        h_drag.orbit_drag(step_x, step_y);
                    }
                    tx.live_only();
                }
                Phase::Up => {
                    if !d.cancelled() {
                        let travel = d.dx.hypot(d.dy);
                        if travel <= 5.0 {
                            if let Some(ev) = h_drag.handle_click(d.x, d.y) {
                                cb_drag(s, ev, tx);
                                return;
                            }
                        } else {
                            cb_drag(s, ViewerEvent::CameraChanged, tx);
                            return;
                        }
                    }
                    tx.live_only();
                }
            }
        })
        .on_wheel(move |s: &mut S, ev: WheelEvent, tx: &mut Tx| {
            if ev.dy.abs() > 0.001 {
                h_wheel.zoom_wheel(ev.dy);
                for pending in h_wheel.drain_events() {
                    cb_wheel(s, pending, tx);
                }
                tx.live_only();
                true
            } else {
                false
            }
        })
        .on_magnify(move |s: &mut S, ev: MagnifyEvent, tx: &mut Tx| {
            if ev.delta.abs() > 0.0001 {
                h_mag.zoom_magnify(ev.delta);
                for pending in h_mag.drain_events() {
                    cb_mag(s, pending, tx);
                }
                tx.live_only();
                true
            } else {
                false
            }
        })
        .on_pointer_move_local(move |s: &mut S, ev: PointerEvent, tx: &mut Tx| {
            if ev.pressing {
                tx.live_only();
                return;
            }
            if let Some(picked_ev) = h_move.handle_hover(ev.x, ev.y) {
                cb_move(s, picked_ev, tx);
            } else {
                tx.live_only();
            }
        })
        .on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| {
            if !inside && h_hover.clear_hover() {
                cb_hover(s, ViewerEvent::Picked(None), tx);
            } else {
                tx.live_only();
            }
        });

    let mut stage = el()
        .key(format!("3d:viewport:{}", spec.key))
        .w_full()
        .h(stage_h)
        .min_w(0.0)
        .fill(bg_color)
        .clip_soft(0.0)
        .child(surface_el);

    // 1. Projected 3D world-anchored labels (Scene3D axis ticks, axis titles, annotations)
    if snap.show_labels && !snap.projected_labels.is_empty() {
        let mut label_layer = el()
            .key(format!("3d:labels:{}", spec.key))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .inert();

        // Cap projected DOM badges at 96 so massive scenes stay featherweight
        for (i, lbl) in snap.projected_labels.iter().take(96).enumerate() {
            let fg = lbl
                .color_rgb
                .map(rgb_to_rune_color)
                .unwrap_or(t.fg_primary);
            let badge = match lbl.kind {
                WorldLabelKind::AxisTick => el()
                    .key(format!("3d:tick:{}:{i}", spec.key))
                    .absolute(lbl.x - 14.0, lbl.y - 7.0)
                    .px(3.0)
                    .py(1.0)
                    .radius(3.0)
                    .fill(t.bg_layer_1.alpha(0.72))
                    .child(
                        text(lbl.text.clone())
                            .font(text_px(9.5, 11.0, weight::MEDIUM))
                            .color(fg),
                    ),
                WorldLabelKind::AxisTitle => el()
                    .key(format!("3d:axtitle:{}:{i}", spec.key))
                    .absolute(lbl.x - 18.0, lbl.y - 9.0)
                    .px(5.0)
                    .py(1.5)
                    .radius(4.0)
                    .fill(t.bg_layer_1.alpha(0.86))
                    .border(1.0, fg.alpha(0.45))
                    .child(
                        text(lbl.text.clone())
                            .font(text_px(10.5, 13.0, weight::SEMIBOLD))
                            .color(fg),
                    ),
                WorldLabelKind::Annotation => el()
                    .key(format!("3d:ann:{}:{i}", spec.key))
                    .absolute(lbl.x - 20.0, lbl.y - 12.0)
                    .px(6.0)
                    .py(2.0)
                    .radius(radius::SM)
                    .fill(t.bg_layer_1.alpha(0.88))
                    .border(1.0, t.border_subtle)
                    .child(
                        text(lbl.text.clone())
                            .font(text_px(10.5, 13.0, weight::MEDIUM))
                            .color(fg),
                    ),
            };
            label_layer = label_layer.child(badge);
        }
        stage = stage.child(label_layer);
    }

    // 2. Projected 3D measurement midpoint distance pill (matching `MeasureTool` in `StageCanvas.tsx`)
    if let Some((m, Some([mx, my]))) = snap.measurement {
        let clamped_x = mx.clamp(12.0, (snap.viewport_w - 150.0).max(12.0));
        let clamped_y = my.clamp(12.0, (snap.viewport_h - 46.0).max(12.0));
        let pill = col()
            .key(format!("3d:measure-mid:{}", spec.key))
            .absolute(clamped_x, clamped_y)
            .inert()
            .px(sp(2.0))
            .py(sp(1.0))
            .radius(radius::SM)
            .fill(t.bg_layer_1.alpha(0.92))
            .border(1.0, rgb_to_rune_color(model_theme.accent).alpha(0.7))
            .gap(1.0)
            .child(
                text(format_distance(m.distance, None))
                    .font(text_px(11.5, 14.0, weight::SEMIBOLD))
                    .color(t.fg_primary),
            )
            .child(
                text(format!(
                    "Δ {}, {}, {}",
                    format_distance(m.delta[0], None),
                    format_distance(m.delta[1], None),
                    format_distance(m.delta[2], None),
                ))
                .font(text_px(9.5, 12.0, weight::NORMAL))
                .color(t.fg_tertiary),
            );
        stage = stage.child(pill);
    }

    // 3. Transient screenshot confirmation badge (bottom-right)
    if let Some(ref msg) = snap.status_banner {
        let banner = row()
            .key(format!("3d:banner:{}", spec.key))
            .pin(None, None, Some(10.0), Some(10.0))
            .inert()
            .items_center()
            .gap(sp(1.5))
            .px(sp(2.5))
            .py(sp(1.0))
            .radius(radius::SM)
            .fill(t.bg_layer_1.alpha(0.92))
            .border(1.0, t.border_subtle)
            .child(icons::camera(12.0, t.fg_accent))
            .child(
                text(msg.clone())
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_primary),
            );
        stage = stage.child(banner);
    }

    // 4. Loading overlay while parsing/tessellating off-thread
    if snap.loading {
        let overlay = row()
            .key(format!("3d:loading:{}", spec.key))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .inert()
            .center()
            .fill(bg_color.alpha(0.75))
            .child(
                row()
                    .items_center()
                    .gap(sp(2.0))
                    .px(sp(3.0))
                    .py(sp(1.5))
                    .radius(radius::MD)
                    .fill(t.bg_layer_1.alpha(0.92))
                    .border(1.0, t.border_subtle)
                    .child(icons::box_icon(14.0, t.fg_accent))
                    .child(
                        text("Loading 3D scene…")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary),
                    ),
            );
        stage = stage.child(overlay);
    }

    // 5. Error fallback overlay with Retry action (matching `FallbackPanel.tsx`)
    if let Some(ref err_msg) = snap.error {
        let h_retry = handle.clone();
        let spec_retry = spec.clone();
        let err_overlay = col()
            .key(format!("3d:error:{}", spec.key))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .gap(sp(2.5))
            .padding(sp(4.0))
            .fill(bg_color.alpha(0.92))
            .child(
                row()
                    .items_center()
                    .gap(sp(1.5))
                    .child(icons::alert_triangle(16.0, t.status_danger_fg))
                    .child(
                        text("Unable to render 3D view")
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary),
                    ),
            )
            .child(
                text(err_msg.clone())
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .wrap(),
            )
            .child(
                row()
                    .key(format!("3d:retry:{}", spec.key))
                    .items_center()
                    .gap(sp(1.5))
                    .px(sp(3.0))
                    .py(sp(1.5))
                    .radius(radius::SM)
                    .fill(t.bg_layer_2)
                    .hover_fill(t.bg_layer_3)
                    .press_fill(t.border_strong)
                    .border(1.0, t.border_default)
                    .cursor(Cursor::Pointer)
                    .press_on_return()
                    .on_press(move |_s: &mut S, _tx: &mut Tx| {
                        h_retry.retry(&spec_retry);
                    })
                    .child(icons::refresh_cw(12.0, t.fg_primary))
                    .child(
                        text("Retry")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary),
                    ),
            );
        stage = stage.child(err_overlay);
    }

    // 6. Zero-size event delivery sentinel: whenever async off-thread work pushes a
    //    `ViewerEvent` (`Loaded`, `Error`, `CameraChanged`), mounting this keyed sentinel
    //    delivers every queued event to `on_event(&mut S, ViewerEvent, &mut Tx)`.
    if snap.has_pending_events {
        let h_ev = handle.clone();
        let cb_ev = on_ev.clone();
        let sentinel = el()
            .key(format!("3d:ev:{}:{}", spec.key, snap.event_seq))
            .w(0.0)
            .h(0.0)
            .inert()
            .on_mount(move |s: &mut S, tx: &mut Tx| {
                for ev in h_ev.drain_events() {
                    cb_ev(s, ev, tx);
                }
            });
        stage = stage.child(sentinel);
    }

    stage
}

/// Dispatch an imperative [`ViewerCmd`] to an active 3D viewer by key.
pub fn viewer_command(key: &str, cmd: ViewerCmd) {
    if let Some(handle) = worker::get_existing(key) {
        handle.apply_command(cmd);
    }
}

/// Render a [`ViewerSpec`] offscreen to PNG bytes on a background thread.
///
/// Works even when no interactive viewer is mounted (used for engine snapshot
/// requests and headless exports).
pub fn render_png(
    spec: &ViewerSpec,
    width: u32,
    height: u32,
    done: impl FnOnce(Result<Vec<u8>, String>) + Send + 'static,
) {
    worker::render_png_async(spec.clone(), width, height, done);
}
