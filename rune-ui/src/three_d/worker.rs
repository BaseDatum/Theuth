//! Persistent viewer registry, background model/scene loading, and 60 fps
//! demand-driven `wgpu` rendering loop publishing to `rune::native_surface::NativeSurface`.
//!
//! Performance guarantees:
//! - Zero blocking I/O, parsing, or GPU work on the Rune UI thread.
//! - Render worker thread sleeps on a `Condvar` when idle (0% CPU at rest) and
//!   wakes only on camera input, damping motion, resize, or content changes.
//! - Frames are pushed directly to `NativeSurface` via `Format::Rgbx` (zero R/B
//!   channel swizzle, zero view/layout commits while orbiting).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rune::Waker;
use rune::native_surface::{ByteFrame, ColorInfo, Format, NativeSurface};

use crate::three_d::camera::{
    Bounds3, CameraSpec, OrbitController, ViewPreset, project_world_to_pixel, view_proj_f32,
};
use crate::three_d::geometry::{RenderScene, WorldLabelKind};
use crate::three_d::gpu::{RenderParams, encode_png_rgba, render_frame_rgba};
use crate::three_d::loaders::{fingerprint_source, fnv1a_bytes, load_model};
use crate::three_d::measure::{
    MeasureState, Measurement, clear_measure_points, compute_measurement, push_measure_point,
};
use crate::three_d::pick::{PickHit, build_overlay_lines, pick_scene};
use crate::three_d::scene3d;
use crate::three_d::theme::{ModelTheme, resolve_model_theme};
use crate::three_d::{ModelSource, ViewerCmd, ViewerEvent, ViewerSpec};

static APP_WAKER: OnceLock<Mutex<Option<Waker>>> = OnceLock::new();
static ANY_UI_DIRTY: AtomicBool = AtomicBool::new(false);
static UI_REVISION: AtomicU64 = AtomicU64::new(0);
static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);

fn next_revision() -> u64 {
    NEXT_REVISION.fetch_add(1, Ordering::Relaxed)
}

/// Monotonic revision bumped only when a 3D viewer changes visible overlay/load UI state.
pub fn ui_revision() -> u64 {
    UI_REVISION.load(Ordering::Relaxed)
}

/// Register the Rune application [`Waker`] (called from `app.rs::setup`).
/// Attached automatically to all existing and future 3D `NativeSurface`s.
pub fn init_waker(waker: Waker) {
    let slot = APP_WAKER.get_or_init(|| Mutex::new(None));
    if let Ok(mut g) = slot.lock() {
        *g = Some(waker.clone());
    }
    if let Ok(reg) = registry().lock() {
        for handle in reg.values() {
            handle.surface.set_waker(waker.clone());
        }
    }
}

fn current_waker() -> Option<Waker> {
    APP_WAKER
        .get()
        .and_then(|m| m.lock().ok())
        .and_then(|g| g.clone())
}

pub fn wake_app() {
    if let Some(w) = current_waker() {
        w();
    }
}

/// Returns `true` (and clears the flag) if any 3D viewer changed visible overlay state
/// or queued a `ViewerEvent` that needs a Rune `view()` commit.
pub fn take_pending_ui_updates() -> bool {
    ANY_UI_DIRTY.swap(false, Ordering::AcqRel)
}

fn mark_ui_dirty() {
    UI_REVISION.fetch_add(1, Ordering::Relaxed);
    ANY_UI_DIRTY.store(true, Ordering::Release);
    wake_app();
}

/// Lifecycle state of the viewer's loaded 3D content.
#[derive(Clone, Debug)]
pub enum LoadState {
    Idle,
    Loading,
    Ready(Arc<RenderScene>),
    Error(String),
}

/// Projected 2D overlay label ready for `mod.rs` to position in viewport coordinates.
#[derive(Clone, Debug)]
pub struct ProjectedLabel {
    pub x: f32,
    pub y: f32,
    pub text: String,
    pub color_rgb: Option<[f32; 3]>,
    pub kind: WorldLabelKind,
}

/// Lightweight snapshot read by `viewer()` during Rune `view()` without blocking.
#[derive(Clone, Debug)]
pub struct UiSnapshot {
    pub loading: bool,
    pub error: Option<String>,
    pub scene: Option<Arc<RenderScene>>,
    pub active_preset: Option<ViewPreset>,
    pub wireframe: bool,
    pub measure_active: bool,
    pub measure_count: usize,
    pub measurement: Option<(Measurement, Option<[f32; 2]>)>,
    pub show_labels: bool,
    pub hover: Option<(PickHit, Option<[f32; 2]>)>,
    pub projected_labels: Vec<ProjectedLabel>,
    pub status_banner: Option<String>,
    pub event_seq: u64,
    pub has_pending_events: bool,
    pub viewport_w: f32,
    pub viewport_h: f32,
}

struct ViewerInner {
    key: String,
    content_fingerprint: u64,
    dark: bool,
    spec_view: Option<String>,
    spec_wireframe: bool,
    spec_measure: bool,

    // User-controlled overrides
    wireframe: bool,
    measure: MeasureState,
    show_labels: bool,

    // Viewport metrics in logical pixels + DPR
    width_pt: f32,
    height_pt: f32,
    dpr: f32,
    mounted: bool,

    // 3D state
    load_state: LoadState,
    load_gen: u64,
    camera: OrbitController,
    hover: Option<PickHit>,
    last_hover_pick_at: Option<Instant>,
    status_banner: Option<(String, Instant)>,

    // Render loop tracking
    dirty_render: bool,
    frame_id: u64,
    last_step: Instant,

    // Pending `ViewerEvent`s + monotonic counter for `on_mount` delivery
    pending_events: VecDeque<ViewerEvent>,
    event_seq: u64,
    retry_nonce: u64,
}

pub struct ViewerHandle {
    pub surface: NativeSurface,
    inner: Mutex<ViewerInner>,
}

impl ViewerHandle {
    fn new(key: String, dark: bool) -> Self {
        let surface = NativeSurface::new();
        if let Some(w) = current_waker() {
            surface.set_waker(w);
        }
        Self {
            surface,
            inner: Mutex::new(ViewerInner {
                key,
                content_fingerprint: 0,
                dark,
                spec_view: None,
                spec_wireframe: false,
                spec_measure: false,
                wireframe: false,
                measure: MeasureState::default(),
                show_labels: true,
                width_pt: 640.0,
                height_pt: 380.0,
                dpr: 1.0,
                mounted: true,
                load_state: LoadState::Idle,
                load_gen: 0,
                camera: OrbitController::default(),
                hover: None,
                last_hover_pick_at: None,
                status_banner: None,
                dirty_render: false,
                frame_id: 0,
                last_step: Instant::now(),
                pending_events: VecDeque::new(),
                event_seq: 0,
                retry_nonce: 0,
            }),
        }
    }

    fn push_event_locked(st: &mut ViewerInner, ev: ViewerEvent) {
        st.pending_events.push_back(ev);
        st.event_seq = st.event_seq.wrapping_add(1);
    }

    /// Synchronize a `ViewerSpec` from `view()` (non-blocking). Triggers off-thread
    /// loading whenever model/scene source or dark theme changes.
    pub fn sync_spec(self: &Arc<Self>, spec: &ViewerSpec) {
        let content_fp = compute_spec_fingerprint(spec);
        let mut trigger_load = None;
        let mut need_render = false;

        if let Ok(mut st) = self.inner.lock() {
            st.mounted = true;
            if spec.height > 40.0 && (st.height_pt - spec.height).abs() > 1.0 && st.frame_id == 0 {
                st.height_pt = spec.height;
            }

            // Sync prop-driven wireframe / measure / view when caller changes them
            if st.spec_wireframe != spec.wireframe {
                st.spec_wireframe = spec.wireframe;
                st.wireframe = spec.wireframe;
                need_render = true;
            }
            if st.spec_measure != spec.measure {
                st.spec_measure = spec.measure;
                st.measure.active = spec.measure;
                if !spec.measure {
                    clear_measure_points(&mut st.measure);
                }
                need_render = true;
            }
            if st.spec_view != spec.view {
                st.spec_view = spec.view.clone();
                if let Some(ref vname) = spec.view {
                    if let Some(preset) = ViewPreset::from_name(vname) {
                        if let LoadState::Ready(ref scene) = st.load_state {
                            let bounds = scene.bounds;
                            let aspect = (st.width_pt / st.height_pt.max(1.0)) as f64;
                            st.camera.fit_to(&bounds, preset, aspect, false);
                            need_render = true;
                        }
                    }
                }
            }

            let theme_changed = st.dark != spec.dark;
            let content_changed = st.content_fingerprint != content_fp;
            if content_changed || theme_changed || matches!(st.load_state, LoadState::Idle) {
                st.dark = spec.dark;
                st.content_fingerprint = content_fp;
                st.load_gen = st.load_gen.wrapping_add(1);
                let load_gen = st.load_gen;
                if spec.model.is_some() || spec.scene.is_some() {
                    if content_changed || matches!(st.load_state, LoadState::Idle | LoadState::Error(_)) {
                        st.load_state = LoadState::Loading;
                    }
                    trigger_load = Some((
                        load_gen,
                        spec.model.clone(),
                        spec.scene.clone(),
                        spec.dark,
                        spec.view.clone(),
                    ));
                } else {
                    st.load_state = LoadState::Error("No 3D model or scene provided".to_owned());
                }
            }

            if need_render {
                st.dirty_render = true;
            }
        }

        if rune::is_headless() {
            if let Some((load_gen, model, scene_json, dark, view_preset)) = trigger_load {
                let theme = resolve_model_theme(dark);
                let rev = next_revision();
                let result = load_spec_content(model.as_ref(), scene_json.as_ref(), &theme, rev);
                let mut render_job = None;
                if let Ok(mut st) = self.inner.lock() {
                    if st.load_gen == load_gen {
                        match result {
                            Ok(scene) => {
                                let aspect = (st.width_pt / st.height_pt.max(1.0)) as f64;
                                if let Some(ref vname) = view_preset {
                                    if let Some(preset) = ViewPreset::from_name(vname) {
                                        st.camera.fit_to(&scene.bounds, preset, aspect, true);
                                    } else if let Some(init) = scene.initial_camera {
                                        st.camera.set_explicit(&scene.bounds, init, true);
                                    } else {
                                        st.camera.fit_to(&scene.bounds, ViewPreset::Iso, aspect, true);
                                    }
                                } else if let Some(init) = scene.initial_camera {
                                    st.camera.set_explicit(&scene.bounds, init, true);
                                } else {
                                    st.camera.fit_to(&scene.bounds, ViewPreset::Iso, aspect, true);
                                }
                                let triangles = scene.triangles;
                                let bounds_arr = scene.bounds.to_array_f32();
                                let dpr = st.dpr.clamp(1.0, 2.0);
                                let px_w = ((st.width_pt * dpr).round() as u32).clamp(32, 2560);
                                let px_h = ((st.height_pt * dpr).round() as u32).clamp(32, 2560);
                                let overlay = build_overlay_lines(
                                    st.hover.as_ref(),
                                    &st.measure.points,
                                    &scene.bounds,
                                    theme.accent,
                                );
                                st.frame_id = st.frame_id.wrapping_add(1);
                                let frame_id = st.frame_id;
                                render_job = Some((
                                    scene.clone(),
                                    st.camera.current,
                                    theme,
                                    px_w,
                                    px_h,
                                    dpr,
                                    st.wireframe,
                                    overlay,
                                    frame_id,
                                ));
                                st.load_state = LoadState::Ready(scene);
                                st.dirty_render = false;
                                ViewerHandle::push_event_locked(
                                    &mut st,
                                    ViewerEvent::Loaded {
                                        triangles,
                                        bounds: bounds_arr,
                                    },
                                );
                            }
                            Err(err) => {
                                st.load_state = LoadState::Error(err.clone());
                                ViewerHandle::push_event_locked(&mut st, ViewerEvent::Error(err));
                            }
                        }
                    }
                }
                if let Some((scene, cam, theme, px_w, px_h, dpr, wireframe, overlay, frame_id)) =
                    render_job
                {
                    let params = RenderParams {
                        scene: &scene,
                        camera: &cam,
                        theme: &theme,
                        width: px_w,
                        height: px_h,
                        dpr,
                        wireframe,
                        overlay_lines: &overlay,
                    };
                    if let Ok(rgba) = render_frame_rgba(&params) {
                        let frame = ByteFrame {
                            width: px_w,
                            height: px_h,
                            format: Format::Rgbx,
                            color: ColorInfo::default(),
                            planes: [rgba, Vec::new()],
                        };
                        let _ = self.surface.push_bytes(frame, frame_id);
                    }
                }
            }
            return;
        }

        if let Some((load_gen, model, scene, dark, view)) = trigger_load {
            spawn_load(self.clone(), load_gen, model, scene, dark, view);
        }
        if need_render {
            notify_render_worker();
        }
    }

    pub fn snapshot(&self) -> UiSnapshot {
        let Ok(mut st) = self.inner.lock() else {
            return UiSnapshot {
                loading: false,
                error: Some("3D viewer state lock error".to_owned()),
                scene: None,
                active_preset: None,
                wireframe: false,
                measure_active: false,
                measure_count: 0,
                measurement: None,
                show_labels: true,
                hover: None,
                projected_labels: Vec::new(),
                status_banner: None,
                event_seq: 0,
                has_pending_events: false,
                viewport_w: 640.0,
                viewport_h: 380.0,
            };
        };

        // Expire transient status banner after 3s
        if let Some((_, at)) = &st.status_banner {
            if at.elapsed() > Duration::from_secs(3) {
                st.status_banner = None;
            }
        }

        let (loading, error, scene) = match &st.load_state {
            LoadState::Idle | LoadState::Loading => (true, None, None),
            LoadState::Error(e) => (false, Some(e.clone()), None),
            LoadState::Ready(s) => (false, None, Some(s.clone())),
        };

        let w = st.width_pt.max(16.0);
        let h = st.height_pt.max(16.0);
        let aspect = (w / h) as f64;

        let mut projected_labels = Vec::new();
        let mut measurement_out = None;
        let mut hover_out = None;

        if let Some(ref sc) = scene {
            let vp = view_proj_f32(&st.camera.current, &sc.bounds, aspect);

            if st.show_labels {
                for lbl in sc.axis_labels.iter().chain(sc.world_labels.iter()) {
                    if let Some([px, py, _]) = project_world_to_pixel(&vp, lbl.pos, w, h) {
                        if px >= -40.0 && px <= w + 40.0 && py >= -24.0 && py <= h + 24.0 {
                            projected_labels.push(ProjectedLabel {
                                x: px,
                                y: py,
                                text: lbl.text.clone(),
                                color_rgb: lbl.color_rgb,
                                kind: lbl.kind,
                            });
                        }
                    }
                }
            }

            if let Some(m) = compute_measurement(&st.measure.points) {
                let pt2 = project_world_to_pixel(&vp, m.midpoint, w, h).map(|p| [p[0], p[1]]);
                measurement_out = Some((m, pt2));
            }

            if let Some(ref hit) = st.hover {
                let pt2 = project_world_to_pixel(&vp, hit.world, w, h).map(|p| [p[0], p[1]]);
                hover_out = Some((hit.clone(), pt2));
            }
        }

        UiSnapshot {
            loading,
            error,
            scene,
            active_preset: st.camera.active_preset,
            wireframe: st.wireframe,
            measure_active: st.measure.active,
            measure_count: st.measure.points.len(),
            measurement: measurement_out,
            show_labels: st.show_labels,
            hover: hover_out,
            projected_labels,
            status_banner: st.status_banner.as_ref().map(|(s, _)| s.clone()),
            event_seq: st.event_seq,
            has_pending_events: !st.pending_events.is_empty(),
            viewport_w: w,
            viewport_h: h,
        }
    }

    pub fn drain_events(&self) -> Vec<ViewerEvent> {
        let Ok(mut st) = self.inner.lock() else {
            return Vec::new();
        };
        st.pending_events.drain(..).collect()
    }

    pub fn set_layout(&self, width_pt: f32, height_pt: f32, dpr: f32) {
        let w = width_pt.max(16.0);
        let h = height_pt.max(16.0);
        let dpr = dpr.clamp(1.0, 2.0);
        let mut changed = false;
        if let Ok(mut st) = self.inner.lock() {
            if (st.width_pt - w).abs() > 0.5
                || (st.height_pt - h).abs() > 0.5
                || (st.dpr - dpr).abs() > 0.05
            {
                st.width_pt = w;
                st.height_pt = h;
                st.dpr = dpr;
                st.dirty_render = true;
                changed = true;
            }
        }
        if changed {
            notify_render_worker();
        }
    }

    pub fn set_unmounted(&self) {
        if let Ok(mut st) = self.inner.lock() {
            st.mounted = false;
        }
    }

    pub fn orbit_drag(&self, dx: f32, dy: f32) {
        if let Ok(mut st) = self.inner.lock() {
            let h = st.height_pt;
            st.camera.orbit_drag(dx, dy, h);
            st.dirty_render = true;
        }
        notify_render_worker();
    }

    pub fn pan_drag(&self, dx: f32, dy: f32) {
        if let Ok(mut st) = self.inner.lock() {
            let h = st.height_pt;
            st.camera.pan_drag(dx, dy, h);
            st.dirty_render = true;
        }
        notify_render_worker();
    }

    pub fn zoom_wheel(&self, dy: f32) {
        if let Ok(mut st) = self.inner.lock() {
            st.camera.zoom_wheel(dy);
            st.dirty_render = true;
        }
        notify_render_worker();
    }

    pub fn zoom_magnify(&self, delta: f32) {
        if let Ok(mut st) = self.inner.lock() {
            st.camera.zoom_magnify(delta);
            st.dirty_render = true;
        }
        notify_render_worker();
    }

    /// Handle pointer click (drag release with minimal movement): measure pick or selection pick.
    pub fn handle_click(&self, px: f32, py: f32) -> Option<ViewerEvent> {
        let mut out_ev = None;
        let mut need_render = false;
        if let Ok(mut st) = self.inner.lock() {
            let w = st.width_pt;
            let h = st.height_pt;
            let cam = st.camera.current;
            let hit = match &st.load_state {
                LoadState::Ready(sc) => pick_scene(sc, &cam, px, py, w, h),
                _ => None,
            };

            if st.measure.active {
                if let Some(h_hit) = hit {
                    let p = h_hit.world;
                    push_measure_point(&mut st.measure, p);
                    out_ev = Some(ViewerEvent::Picked(Some(format!(
                        r#"{{"point":[{:.5},{:.5},{:.5}]}}"#,
                        p[0], p[1], p[2]
                    ))));
                    need_render = true;
                    mark_ui_dirty();
                }
            } else {
                let picked_label = hit
                    .as_ref()
                    .map(|h| format!("{}: {}", h.title, h.detail));
                st.hover = hit;
                out_ev = Some(ViewerEvent::Picked(picked_label));
                need_render = true;
                mark_ui_dirty();
            }
        }
        if need_render {
            notify_render_worker();
        }
        out_ev
    }

    /// Handle pointer hover movement (throttled to ~30 Hz). Returns `Some(event)` ONLY when
    /// the hovered item identity actually changed (so normal mouse motion stays `live_only`).
    pub fn handle_hover(&self, px: f32, py: f32) -> Option<ViewerEvent> {
        let mut changed_ev = None;
        let mut need_render = false;
        if let Ok(mut st) = self.inner.lock() {
            if let Some(last) = st.last_hover_pick_at {
                if last.elapsed() < Duration::from_millis(32) {
                    return None;
                }
            }
            st.last_hover_pick_at = Some(Instant::now());

            // In measure mode we do not overwrite host measure state on hover; clicks place points.
            if st.measure.active {
                return None;
            }

            let w = st.width_pt;
            let h = st.height_pt;
            let cam = st.camera.current;
            let hit = match &st.load_state {
                LoadState::Ready(sc) if sc.is_scene3d => pick_scene(sc, &cam, px, py, w, h),
                _ => None,
            };

            let prev_id = st.hover.as_ref().map(|h| h.id.as_str());
            let next_id = hit.as_ref().map(|h| h.id.as_str());
            if prev_id != next_id {
                let emit_label = hit
                    .as_ref()
                    .map(|h| format!("{}: {}", h.title, h.detail));
                st.hover = hit;
                need_render = true;
                changed_ev = Some(ViewerEvent::Picked(emit_label));
            }
        }
        if need_render {
            notify_render_worker();
        }
        changed_ev
    }

    pub fn clear_hover(&self) -> bool {
        let mut cleared = false;
        if let Ok(mut st) = self.inner.lock() {
            if st.hover.is_some() {
                st.hover = None;
                st.dirty_render = true;
                cleared = true;
            }
        }
        if cleared {
            notify_render_worker();
        }
        cleared
    }

    pub fn toggle_labels(&self) {
        if let Ok(mut st) = self.inner.lock() {
            st.show_labels = !st.show_labels;
        }
        mark_ui_dirty();
    }

    pub fn clear_measure(&self) {
        if let Ok(mut st) = self.inner.lock() {
            clear_measure_points(&mut st.measure);
            st.dirty_render = true;
        }
        notify_render_worker();
        mark_ui_dirty();
    }

    pub fn retry(self: &Arc<Self>, spec: &ViewerSpec) {
        let load_gen = {
            let Ok(mut st) = self.inner.lock() else {
                return;
            };
            st.retry_nonce = st.retry_nonce.wrapping_add(1);
            st.load_gen = st.load_gen.wrapping_add(1);
            st.load_state = LoadState::Loading;
            st.load_gen
        };
        mark_ui_dirty();
        spawn_load(
            self.clone(),
            load_gen,
            spec.model.clone(),
            spec.scene.clone(),
            spec.dark,
            spec.view.clone(),
        );
    }

    pub fn apply_command(self: &Arc<Self>, cmd: ViewerCmd) {
        let mut need_render = false;
        let mut need_ui = false;
        let mut do_screenshot = false;

        if let Ok(mut st) = self.inner.lock() {
            match cmd {
                ViewerCmd::ResetView => {
                    if let LoadState::Ready(ref sc) = st.load_state {
                        let bounds = sc.bounds;
                        let init_cam = sc.initial_camera;
                        let aspect = (st.width_pt / st.height_pt.max(1.0)) as f64;
                        if let Some(init_cam) = init_cam {
                            st.camera.set_explicit(&bounds, init_cam, false);
                        } else {
                            let preset = st
                                .spec_view
                                .as_deref()
                                .and_then(ViewPreset::from_name)
                                .unwrap_or(ViewPreset::Iso);
                            st.camera.fit_to(&bounds, preset, aspect, false);
                        }
                        Self::push_event_locked(&mut st, ViewerEvent::CameraChanged);
                        need_render = true;
                        need_ui = true;
                    }
                }
                ViewerCmd::SetView(name) => {
                    if let Some(preset) = ViewPreset::from_name(&name) {
                        if let LoadState::Ready(ref sc) = st.load_state {
                            let bounds = sc.bounds;
                            let aspect = (st.width_pt / st.height_pt.max(1.0)) as f64;
                            st.camera.fit_to(&bounds, preset, aspect, false);
                            Self::push_event_locked(&mut st, ViewerEvent::CameraChanged);
                            need_render = true;
                            need_ui = true;
                        }
                    }
                }
                ViewerCmd::Wireframe(on) => {
                    if st.wireframe != on {
                        st.wireframe = on;
                        need_render = true;
                        need_ui = true;
                    }
                }
                ViewerCmd::Measure(on) => {
                    if st.measure.active != on {
                        st.measure.active = on;
                        if !on {
                            clear_measure_points(&mut st.measure);
                        }
                        need_render = true;
                        need_ui = true;
                    }
                }
                ViewerCmd::Screenshot => {
                    do_screenshot = true;
                }
            }
            if need_render {
                st.dirty_render = true;
            }
        }

        if need_render {
            notify_render_worker();
        }
        if need_ui {
            mark_ui_dirty();
        }
        if do_screenshot {
            spawn_screenshot(self.clone());
        }
    }
}

// ── Global Registry & Background Worker ────────────────────────────────────

static REGISTRY: OnceLock<Mutex<HashMap<String, Arc<ViewerHandle>>>> = OnceLock::new();
static RENDER_SIGNAL: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();
static RENDER_THREAD_STARTED: OnceLock<()> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, Arc<ViewerHandle>>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn render_signal() -> &'static (Mutex<bool>, Condvar) {
    RENDER_SIGNAL.get_or_init(|| (Mutex::new(false), Condvar::new()))
}

fn ensure_render_worker() {
    RENDER_THREAD_STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("theuth-3d-render".to_owned())
            .spawn(render_worker_loop);
    });
}

fn notify_render_worker() {
    ensure_render_worker();
    let (lock, cvar) = render_signal();
    if let Ok(mut pending) = lock.lock() {
        *pending = true;
        cvar.notify_one();
    }
}

/// Get or create the persistent `ViewerHandle` for `key`.
pub fn get_or_create(key: &str, dark: bool) -> Arc<ViewerHandle> {
    ensure_render_worker();
    let mut reg = registry().lock().expect("3d registry lock");
    if let Some(existing) = reg.get(key) {
        return existing.clone();
    }
    let handle = Arc::new(ViewerHandle::new(key.to_owned(), dark));
    reg.insert(key.to_owned(), handle.clone());
    handle
}

/// Look up an existing `ViewerHandle` by key (used by `viewer_command`).
pub fn get_existing(key: &str) -> Option<Arc<ViewerHandle>> {
    registry().lock().ok()?.get(key).cloned()
}

fn render_worker_loop() {
    let (lock, cvar) = render_signal();
    loop {
        // Wait until signaled or 16ms if any viewer is actively damping
        let any_active = step_and_render_all();
        if any_active {
            if let Ok(mut pending) = lock.lock() {
                if !*pending {
                    let (mut g, _) = cvar
                        .wait_timeout(pending, Duration::from_millis(16))
                        .unwrap_or_else(|e| e.into_inner());
                    *g = false;
                } else {
                    *pending = false;
                }
            }
        } else if let Ok(mut pending) = lock.lock() {
            while !*pending {
                pending = cvar.wait(pending).unwrap_or_else(|e| e.into_inner());
            }
            *pending = false;
        }
    }
}

/// Advance camera damping and render any dirty/animating viewers.
/// Returns `true` if any viewer is still animating and needs another frame.
fn step_and_render_all() -> bool {
    let handles: Vec<Arc<ViewerHandle>> = registry()
        .lock()
        .map(|r| r.values().cloned().collect())
        .unwrap_or_default();

    let mut any_animating = false;

    for handle in handles {
        let job = {
            let Ok(mut st) = handle.inner.lock() else {
                continue;
            };
            if !st.mounted {
                continue;
            }
            let now = Instant::now();
            let dt = (now - st.last_step).as_secs_f64().clamp(0.001, 0.1);
            st.last_step = now;

            let moving = st.camera.step(dt);
            if moving {
                any_animating = true;
            }
            if !st.dirty_render && !moving {
                continue;
            }
            st.dirty_render = false;

            let LoadState::Ready(ref scene_arc) = st.load_state else {
                continue;
            };
            let scene = scene_arc.clone();

            let dpr = st.dpr.clamp(1.0, 2.0);
            let px_w = ((st.width_pt * dpr).round() as u32).clamp(32, 2560);
            let px_h = ((st.height_pt * dpr).round() as u32).clamp(32, 2560);
            let theme = resolve_model_theme(st.dark);
            let overlay = build_overlay_lines(
                st.hover.as_ref(),
                &st.measure.points,
                &scene.bounds,
                theme.accent,
            );
            st.frame_id = st.frame_id.wrapping_add(1);
            let frame_id = st.frame_id;
            let has_world_overlays = (st.show_labels
                && (!scene.world_labels.is_empty() || !scene.axis_labels.is_empty()))
                || st.measure.points.len() >= 2
                || st.hover.is_some();

            // When camera finishes damping and world-anchored 2D overlays exist, refresh them once.
            if !moving && has_world_overlays {
                mark_ui_dirty();
            }

            Some((
                scene,
                st.camera.current,
                theme,
                px_w,
                px_h,
                dpr,
                st.wireframe,
                overlay,
                frame_id,
            ))
        };

        if let Some((scene, cam, theme, px_w, px_h, dpr, wireframe, overlay, frame_id)) = job {
            let params = RenderParams {
                scene: &scene,
                camera: &cam,
                theme: &theme,
                width: px_w,
                height: px_h,
                dpr,
                wireframe,
                overlay_lines: &overlay,
            };
            if let Ok(rgba) = render_frame_rgba(&params) {
                let frame = ByteFrame {
                    width: px_w,
                    height: px_h,
                    format: Format::Rgbx,
                    color: ColorInfo::default(),
                    planes: [rgba, Vec::new()],
                };
                let _ = handle.surface.push_bytes(frame, frame_id);
            }
        }
    }

    any_animating
}

fn spawn_load(
    handle: Arc<ViewerHandle>,
    load_gen: u64,
    model: Option<ModelSource>,
    scene_json: Option<serde_json::Value>,
    dark: bool,
    view_preset: Option<String>,
) {
    let _ = std::thread::Builder::new()
        .name("theuth-3d-load".to_owned())
        .spawn(move || {
            let theme = resolve_model_theme(dark);
            let rev = next_revision();
            let result = load_spec_content(model.as_ref(), scene_json.as_ref(), &theme, rev);

            let mut loaded = false;
            if let Ok(mut st) = handle.inner.lock() {
                if st.load_gen != load_gen {
                    return; // Stale load superseded by newer spec
                }
                match result {
                    Ok(scene) => {
                        let aspect = (st.width_pt / st.height_pt.max(1.0)) as f64;
                        if let Some(ref vname) = view_preset {
                            if let Some(preset) = ViewPreset::from_name(vname) {
                                st.camera.fit_to(&scene.bounds, preset, aspect, true);
                            } else if let Some(init) = scene.initial_camera {
                                st.camera.set_explicit(&scene.bounds, init, true);
                            } else {
                                st.camera.fit_to(&scene.bounds, ViewPreset::Iso, aspect, true);
                            }
                        } else if let Some(init) = scene.initial_camera {
                            st.camera.set_explicit(&scene.bounds, init, true);
                        } else {
                            st.camera.fit_to(&scene.bounds, ViewPreset::Iso, aspect, true);
                        }

                        let triangles = scene.triangles;
                        let bounds_arr = scene.bounds.to_array_f32();
                        st.load_state = LoadState::Ready(scene);
                        st.dirty_render = true;
                        ViewerHandle::push_event_locked(
                            &mut st,
                            ViewerEvent::Loaded {
                                triangles,
                                bounds: bounds_arr,
                            },
                        );
                        loaded = true;
                    }
                    Err(err) => {
                        st.load_state = LoadState::Error(err.clone());
                        ViewerHandle::push_event_locked(&mut st, ViewerEvent::Error(err));
                    }
                }
            }

            if loaded {
                notify_render_worker();
            }
            mark_ui_dirty();
        });
}

fn spawn_screenshot(handle: Arc<ViewerHandle>) {
    let _ = std::thread::Builder::new()
        .name("theuth-3d-shot".to_owned())
        .spawn(move || {
            let job = {
                let Ok(st) = handle.inner.lock() else {
                    return;
                };
                let LoadState::Ready(ref scene) = st.load_state else {
                    return;
                };
                let theme = resolve_model_theme(st.dark);
                let overlay = build_overlay_lines(
                    st.hover.as_ref(),
                    &st.measure.points,
                    &scene.bounds,
                    theme.accent,
                );
                let w = ((st.width_pt * 2.0).round() as u32).clamp(640, 2048);
                let h = ((st.height_pt * 2.0).round() as u32).clamp(400, 1536);
                (
                    st.key.clone(),
                    scene.clone(),
                    st.camera.current,
                    theme,
                    w,
                    h,
                    st.wireframe,
                    overlay,
                )
            };

            let (key, scene, cam, theme, w, h, wireframe, overlay) = job;
            let params = RenderParams {
                scene: &scene,
                camera: &cam,
                theme: &theme,
                width: w,
                height: h,
                dpr: 2.0,
                wireframe,
                overlay_lines: &overlay,
            };

            let msg = match render_frame_rgba(&params).and_then(|rgba| encode_png_rgba(w, h, &rgba))
            {
                Ok(png) => {
                    let ts = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let safe_key: String = key
                        .chars()
                        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                        .take(24)
                        .collect();
                    let dir = std::env::var_os("HOME")
                        .map(|h| std::path::PathBuf::from(h).join("Downloads"))
                        .filter(|p| p.is_dir())
                        .unwrap_or_else(std::env::temp_dir);
                    let path = dir.join(format!("theuth-3d-{safe_key}-{ts}.png"));
                    match std::fs::write(&path, &png) {
                        Ok(()) => format!(
                            "Saved {}",
                            path.file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("screenshot.png")
                        ),
                        Err(e) => format!("Save failed: {e}"),
                    }
                }
                Err(e) => format!("Screenshot failed: {e}"),
            };

            if let Ok(mut st) = handle.inner.lock() {
                st.status_banner = Some((msg, Instant::now()));
            }
            mark_ui_dirty();
        });
}

/// Shared loader used by both interactive viewers and offscreen `render_png`.
fn load_spec_content(
    model: Option<&ModelSource>,
    scene_json: Option<&serde_json::Value>,
    theme: &ModelTheme,
    revision: u64,
) -> Result<Arc<RenderScene>, String> {
    if let Some(json) = scene_json {
        let parsed = scene3d::parse_and_validate(json)?;
        return Ok(Arc::new(scene3d::build_render_scene(
            &parsed, theme, revision,
        )));
    }
    if let Some(src) = model {
        return load_model(src, theme, revision);
    }
    Err("ViewerSpec has neither model nor scene".to_owned())
}

/// Offscreen PNG renderer implementing SEAM D `render_png` on a background thread.
pub fn render_png_async(
    spec: ViewerSpec,
    width: u32,
    height: u32,
    done: impl FnOnce(Result<Vec<u8>, String>) + Send + 'static,
) {
    let _ = std::thread::Builder::new()
        .name("theuth-3d-png".to_owned())
        .spawn(move || {
            let res = render_png_sync(&spec, width, height);
            done(res);
        });
}

fn render_png_sync(spec: &ViewerSpec, width: u32, height: u32) -> Result<Vec<u8>, String> {
    let w = width.clamp(16, 4096);
    let h = height.clamp(16, 4096);
    let theme = resolve_model_theme(spec.dark);
    let rev = next_revision();
    let scene = load_spec_content(spec.model.as_ref(), spec.scene.as_ref(), &theme, rev)?;

    let aspect = w as f64 / h as f64;
    let cam: CameraSpec = if let Some(ref vname) = spec.view {
        if let Some(preset) = ViewPreset::from_name(vname) {
            crate::three_d::camera::preset_camera(&scene.bounds, preset, aspect)
        } else if let Some(init) = scene.initial_camera {
            init
        } else {
            crate::three_d::camera::preset_camera(&scene.bounds, ViewPreset::Iso, aspect)
        }
    } else if let Some(init) = scene.initial_camera {
        init
    } else {
        crate::three_d::camera::preset_camera(&scene.bounds, ViewPreset::Iso, aspect)
    };

    let params = RenderParams {
        scene: &scene,
        camera: &cam,
        theme: &theme,
        width: w,
        height: h,
        dpr: 1.0,
        wireframe: spec.wireframe,
        overlay_lines: &[],
    };
    let rgba = render_frame_rgba(&params)?;
    encode_png_rgba(w, h, &rgba)
}

fn compute_spec_fingerprint(spec: &ViewerSpec) -> u64 {
    let mut h = 0x517c_c1b7_2722_0a95_u64;
    if let Some(ref m) = spec.model {
        h ^= fingerprint_source(m);
    }
    if let Some(ref s) = spec.scene {
        if let Ok(bytes) = serde_json::to_vec(s) {
            h ^= fnv1a_bytes(&bytes).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
    }
    h
}

#[allow(dead_code)]
fn _keep_bounds_import(_: Bounds3) {}
