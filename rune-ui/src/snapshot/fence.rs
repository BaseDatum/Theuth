//! Engine `ArtifactFenceSnapshotRequested` queue, timeout manager, and off-thread renderers.
//!
//! Mirrors `crates/desktop/ui/src/lib/fence-snapshot.ts` and
//! `crates/desktop/ui/src/components/chat/FenceSnapshot.tsx`:
//! - Bounded concurrency (`MAX_RUNNING = 2`) with FIFO waiting queue and id deduplication.
//! - Cancellation on `ArtifactFenceSnapshotResolved` so abandoned renders stop cleanly and
//!   free their queue slot immediately.
//! - 15 s client-side timeout (`FAIL_SECS`), inside the engine's 20 s limit.
//! - Real off-thread rendering for every `FenceLang`:
//!   - `JsonRender` & `Openui`: off-thread `rune::Runtime<State>` CPU renderer with bundled fonts,
//!     exact requested appearance (`Dark` / `Light`), `SnapshotModeGuard` (no hover toolbars),
//!     D4 width probing, and D4 scale ladder `[requested, 1.5, 1.0]`.
//!   - `Mermaid`: off-thread `rune_kit::mermaid::try_svg_bare` -> `standalone_svg` (opaque
//!     background + `xmlns`) -> D4 scale-ladder PNG rasterization + `fit_svg` attachment, with
//!     fallback to the Rune CPU renderer if bare SVG parsing fails.
//!   - `Html`: offscreen `crate::web::web_snapshot` (SEAM W) with requested-appearance theme CSS
//!     override and D4 scale-ladder retry on `MAX_PNG_BYTES` / `MAX_SIDE`.
//!   - `Model3d`: offscreen `crate::three_d::render_png` (SEAM D) for Scene3D JSON specs and
//!     Forma sources with D4 scale-ladder retry.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use rune::text::TextSystem;
use rune::{Cx, El, Env, Runtime, Tx, col};

use crate::app::State;
use crate::rpc::Rpc;
use crate::session::diagram_frame::b64_encode;
use crate::session::{mermaid_card, surface};
use crate::snapshot::{
    FAIL_SECS, MAX_FRAME, MAX_PNG_BYTES, MAX_RUNNING, MAX_SIDE, PAD_X, SnapshotModeGuard,
    composite_rgba_over, fit_svg, inject_html_appearance_override, png_dimensions,
    rasterize_svg_d4, scale_ladder, standalone_svg, wake_ui,
};
use crate::theme::{self, tok};
use crate::theme_kit;
use crate::three_d::{ModelFormat, ModelSource, ViewerSpec, render_png};
use crate::web::{WebHeight, WebSandbox, WebSource, WebSpec, web_snapshot};
use crate::wire::{methods, types};

const CAPTURE_KEY: &str = "snap/fence/capture";
const MAX_VIEWPORT_H: f32 = 16_000.0;

// ---------------------------------------------------------------------------
// Bounded queue & lifecycle state
// ---------------------------------------------------------------------------

struct RunningEntry {
    session: Option<types::SessionId>,
    started_at: Instant,
    cancelled: Arc<AtomicBool>,
    rpc: Rpc,
}

struct FenceQueue {
    queued: VecDeque<types::FenceSnapshotRequested>,
    running: HashMap<types::FenceSnapshotId, RunningEntry>,
}

impl FenceQueue {
    fn new() -> Self {
        Self {
            queued: VecDeque::new(),
            running: HashMap::new(),
        }
    }

    fn contains(&self, id: &str) -> bool {
        self.running.contains_key(id) || self.queued.iter().any(|r| r.id == id)
    }
}

fn queue() -> &'static Mutex<FenceQueue> {
    static Q: OnceLock<Mutex<FenceQueue>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(FenceQueue::new()))
}

/// Enqueue an incoming `ArtifactFenceSnapshotRequested` event.
pub fn on_requested(s: &mut State, req: &types::FenceSnapshotRequested, tx: &mut Tx) {
    let rpc = s.rpc.clone();
    let mut to_start = Vec::new();
    {
        let Ok(mut q) = queue().lock() else {
            return;
        };
        if q.contains(&req.id) {
            return;
        }
        q.queued.push_back(req.clone());
        collect_admittable(&mut q, &rpc, &mut to_start);
    }

    for (item, cancelled) in to_start {
        dispatch_render(item, cancelled, rpc.clone());
    }

    // Arm a timeout wake so even a wedged backend fails cleanly at FAIL_SECS.
    tx.wake_after(Duration::from_secs_f64(FAIL_SECS));
}

/// Cancel a queued or running snapshot request when the engine resolves it (e.g. another client
/// answered or the engine timed out).
pub fn on_resolved(id: &str) {
    let mut next_batch: Vec<(types::FenceSnapshotRequested, Arc<AtomicBool>, Rpc)> = Vec::new();
    {
        let Ok(mut q) = queue().lock() else {
            return;
        };
        q.queued.retain(|r| r.id != id);
        if let Some(entry) = q.running.remove(id) {
            entry.cancelled.store(true, Ordering::Release);
            let rpc = entry.rpc;
            let mut raw = Vec::new();
            collect_admittable(&mut q, &rpc, &mut raw);
            for (item, c) in raw {
                next_batch.push((item, c, rpc.clone()));
            }
        }
    }
    for (item, cancelled, rpc) in next_batch {
        dispatch_render(item, cancelled, rpc);
    }
}

/// Enforce `FAIL_SECS` deadlines on running snapshot jobs. Arms a wake only while jobs are active.
pub fn poll(_s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let now = Instant::now();
    let timeout = Duration::from_secs_f64(FAIL_SECS);
    let mut expired: Vec<(String, RunningEntry)> = Vec::new();
    let mut next_batch: Vec<(types::FenceSnapshotRequested, Arc<AtomicBool>, Rpc)> = Vec::new();
    let mut soonest_remaining: Option<Duration> = None;

    {
        let Ok(mut q) = queue().lock() else {
            return false;
        };
        if q.running.is_empty() {
            return false;
        }

        let expired_ids: Vec<String> = q
            .running
            .iter()
            .filter(|(_, e)| now.saturating_duration_since(e.started_at) >= timeout)
            .map(|(id, _)| id.clone())
            .collect();

        for id in expired_ids {
            if let Some(entry) = q.running.remove(&id) {
                entry.cancelled.store(true, Ordering::Release);
                expired.push((id, entry));
            }
        }

        if let Some((_, first_expired)) = expired.first() {
            let rpc = first_expired.rpc.clone();
            let mut raw = Vec::new();
            collect_admittable(&mut q, &rpc, &mut raw);
            for (item, c) in raw {
                next_batch.push((item, c, rpc.clone()));
            }
        }

        for entry in q.running.values() {
            let elapsed = now.saturating_duration_since(entry.started_at);
            let rem = timeout.saturating_sub(elapsed);
            soonest_remaining = Some(match soonest_remaining {
                Some(cur) => cur.min(rem),
                None => rem,
            });
        }
    }

    for (id, entry) in expired {
        entry.rpc.fire::<methods::AnswerFenceSnapshot>((
            id,
            types::FenceSnapshotAnswer::Failed {
                client: types::Client::Desktop,
                reason: "snapshot timed out".into(),
            },
            entry.session,
        ));
    }

    for (item, cancelled, rpc) in next_batch {
        dispatch_render(item, cancelled, rpc);
    }

    if let Some(rem) = soonest_remaining {
        tx.wake_after(rem.max(Duration::from_millis(50)));
    }

    false
}

fn collect_admittable(
    q: &mut FenceQueue,
    rpc: &Rpc,
    out: &mut Vec<(types::FenceSnapshotRequested, Arc<AtomicBool>)>,
) {
    while q.running.len() < MAX_RUNNING {
        let Some(req) = q.queued.pop_front() else {
            break;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        rpc.fire::<methods::AnswerFenceSnapshot>((
            req.id.clone(),
            types::FenceSnapshotAnswer::Started {
                client: types::Client::Desktop,
            },
            req.session.clone(),
        ));
        q.running.insert(
            req.id.clone(),
            RunningEntry {
                session: req.session.clone(),
                started_at: Instant::now(),
                cancelled: Arc::clone(&cancelled),
                rpc: rpc.clone(),
            },
        );
        out.push((req, cancelled));
    }
}

fn finish(id: &str, answer: types::FenceSnapshotAnswer) {
    let mut entry_opt = None;
    let mut next_batch: Vec<(types::FenceSnapshotRequested, Arc<AtomicBool>, Rpc)> = Vec::new();
    {
        let Ok(mut q) = queue().lock() else {
            return;
        };
        if let Some(entry) = q.running.remove(id) {
            let rpc = entry.rpc.clone();
            let mut raw = Vec::new();
            collect_admittable(&mut q, &rpc, &mut raw);
            for (item, c) in raw {
                next_batch.push((item, c, rpc.clone()));
            }
            entry_opt = Some(entry);
        }
    }

    if let Some(entry) = entry_opt
        && !entry.cancelled.load(Ordering::Acquire)
    {
        entry
            .rpc
            .fire::<methods::AnswerFenceSnapshot>((id.to_owned(), answer, entry.session));
    }

    for (item, cancelled, rpc) in next_batch {
        dispatch_render(item, cancelled, rpc);
    }

    wake_ui();
}

// ---------------------------------------------------------------------------
// Per-language dispatchers
// ---------------------------------------------------------------------------

fn dispatch_render(req: types::FenceSnapshotRequested, cancelled: Arc<AtomicBool>, _rpc: Rpc) {
    let dark = matches!(req.appearance, types::ArtifactAppearance::Dark);
    let width = req.width.clamp(320, MAX_FRAME);
    let scale = req.scale.clamp(1, 3);

    match req.lang {
        types::FenceLang::Mermaid => {
            dispatch_mermaid(req.id, req.source, width, scale, dark, cancelled);
        }
        types::FenceLang::JsonRender | types::FenceLang::Openui => {
            dispatch_rune_cpu(req.id, req.lang, req.source, width, scale, dark, cancelled);
        }
        types::FenceLang::Html => {
            let html = inject_html_appearance_override(&req.source, dark);
            let ladder = scale_ladder(scale);
            dispatch_html_step(req.id, html, width, ladder, 0, cancelled);
        }
        types::FenceLang::Model3d => {
            let ladder = scale_ladder(scale);
            dispatch_model3d_step(req.id, req.source, width, dark, ladder, 0, cancelled);
        }
    }
}

// ---------------------------------------------------------------------------
// Mermaid off-thread SVG + PNG renderer
// ---------------------------------------------------------------------------

fn dispatch_mermaid(
    id: String,
    source: String,
    width: u32,
    scale: u32,
    dark: bool,
    cancelled: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        let trimmed = source.trim();
        if trimmed.is_empty() {
            finish(
                &id,
                types::FenceSnapshotAnswer::Failed {
                    client: types::Client::Desktop,
                    reason: "empty mermaid source".into(),
                },
            );
            return;
        }

        let palette = if dark { theme::dark() } else { theme::light() };
        let kit = theme_kit::kit_for(palette, dark);
        let md_style = rune_kit::MarkdownStyle::from_kit(&kit);
        match rune_kit::mermaid::try_svg_bare(trimmed, &md_style) {
            Ok(raw_svg) => {
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                let standalone = standalone_svg(&raw_svg, palette.bg_page);
                match rasterize_svg_d4(&standalone, width, scale, palette.bg_page) {
                    Ok((w, h, png)) => {
                        finish(
                            &id,
                            types::FenceSnapshotAnswer::Done {
                                client: types::Client::Desktop,
                                width: w,
                                height: h,
                                png: b64_encode(&png),
                                svg: fit_svg(Some(standalone)),
                            },
                        );
                    }
                    Err(reason) => {
                        finish(
                            &id,
                            types::FenceSnapshotAnswer::Failed {
                                client: types::Client::Desktop,
                                reason,
                            },
                        );
                    }
                }
            }
            Err(err) => {
                finish(
                    &id,
                    types::FenceSnapshotAnswer::Failed {
                        client: types::Client::Desktop,
                        reason: format!("Mermaid render error: {err}"),
                    },
                );
            }
        }
    });
}

// ---------------------------------------------------------------------------
// HTML offscreen renderer (SEAM W: crate::web::web_snapshot)
// ---------------------------------------------------------------------------

fn dispatch_html_step(
    id: String,
    html: String,
    width: u32,
    ladder: Vec<f32>,
    idx: usize,
    cancelled: Arc<AtomicBool>,
) {
    if cancelled.load(Ordering::Acquire) {
        return;
    }
    let scale = ladder.get(idx).copied().unwrap_or(1.0);
    let spec = WebSpec {
        key: format!("snap:html:{id}:{idx}"),
        source: WebSource::Html {
            html: html.clone(),
            base_url: None,
        },
        height: WebHeight::Fixed(800.0),
        themed: true,
        sandbox: WebSandbox::Artifact,
        transparent: false,
    };

    let id_done = id.clone();
    web_snapshot(&spec, width as f32, scale, move |res| {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        match res {
            Ok(png) => match png_dimensions(&png) {
                Some((w, h))
                    if w <= MAX_SIDE && h <= MAX_SIDE && png.len() <= MAX_PNG_BYTES =>
                {
                    finish(
                        &id_done,
                        types::FenceSnapshotAnswer::Done {
                            client: types::Client::Desktop,
                            width: w,
                            height: h,
                            png: b64_encode(&png),
                            svg: None,
                        },
                    );
                }
                Some((w, h)) => {
                    if idx + 1 < ladder.len() {
                        dispatch_html_step(id_done, html, width, ladder, idx + 1, cancelled);
                    } else {
                        finish(
                            &id_done,
                            types::FenceSnapshotAnswer::Failed {
                                client: types::Client::Desktop,
                                reason: format!(
                                    "HTML snapshot ({w}x{h}, {} bytes) exceeded size limits",
                                    png.len()
                                ),
                            },
                        );
                    }
                }
                None => {
                    finish(
                        &id_done,
                        types::FenceSnapshotAnswer::Failed {
                            client: types::Client::Desktop,
                            reason: "HTML snapshot returned invalid PNG bytes".into(),
                        },
                    );
                }
            },
            Err(reason) => {
                finish(
                    &id_done,
                    types::FenceSnapshotAnswer::Failed {
                        client: types::Client::Desktop,
                        reason,
                    },
                );
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Model3D / Scene3D offscreen renderer (SEAM D: crate::three_d::render_png)
// ---------------------------------------------------------------------------

fn dispatch_model3d_step(
    id: String,
    source: String,
    width: u32,
    dark: bool,
    ladder: Vec<f32>,
    idx: usize,
    cancelled: Arc<AtomicBool>,
) {
    if cancelled.load(Ordering::Acquire) {
        return;
    }
    let trimmed = source.trim();
    if trimmed.is_empty() {
        finish(
            &id,
            types::FenceSnapshotAnswer::Failed {
                client: types::Client::Desktop,
                reason: "empty model3d source".into(),
            },
        );
        return;
    }

    let scale = ladder.get(idx).copied().unwrap_or(1.0);
    let logical_h = ((width as f32) * 0.625).clamp(240.0, 900.0);
    let px_w = (((width as f32) * scale).ceil() as u32).clamp(64, MAX_SIDE);
    let px_h = ((logical_h * scale).ceil() as u32).clamp(64, MAX_SIDE);

    let (model, scene) = match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(val) if val.is_object() => (None, Some(val)),
        _ => (
            Some(ModelSource::Bytes {
                data: Arc::from(trimmed.as_bytes()),
                format: ModelFormat::Forma,
            }),
            None,
        ),
    };

    let spec = ViewerSpec {
        key: format!("snap:3d:{id}:{idx}"),
        model,
        scene,
        view: None,
        wireframe: false,
        measure: false,
        height: logical_h,
        dark,
    };

    let id_done = id.clone();
    render_png(&spec, px_w, px_h, move |res| {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        match res {
            Ok(png) => match png_dimensions(&png) {
                Some((w, h))
                    if w <= MAX_SIDE && h <= MAX_SIDE && png.len() <= MAX_PNG_BYTES =>
                {
                    finish(
                        &id_done,
                        types::FenceSnapshotAnswer::Done {
                            client: types::Client::Desktop,
                            width: w,
                            height: h,
                            png: b64_encode(&png),
                            svg: None,
                        },
                    );
                }
                Some((w, h)) => {
                    if idx + 1 < ladder.len() {
                        dispatch_model3d_step(
                            id_done,
                            source,
                            width,
                            dark,
                            ladder,
                            idx + 1,
                            cancelled,
                        );
                    } else {
                        finish(
                            &id_done,
                            types::FenceSnapshotAnswer::Failed {
                                client: types::Client::Desktop,
                                reason: format!(
                                    "3D snapshot ({w}x{h}, {} bytes) exceeded size limits",
                                    png.len()
                                ),
                            },
                        );
                    }
                }
                None => {
                    finish(
                        &id_done,
                        types::FenceSnapshotAnswer::Failed {
                            client: types::Client::Desktop,
                            reason: "3D snapshot returned invalid PNG bytes".into(),
                        },
                    );
                }
            },
            Err(reason) => {
                finish(
                    &id_done,
                    types::FenceSnapshotAnswer::Failed {
                        client: types::Client::Desktop,
                        reason,
                    },
                );
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Dedicated off-thread Rune CPU renderer (`JsonRender`, `Openui`)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct ActiveRuneJob {
    lang: types::FenceLang,
    source: String,
    rev: u64,
}

struct RuneWorkerJob {
    id: String,
    lang: types::FenceLang,
    source: String,
    width: u32,
    scale: u32,
    dark: bool,
    cancelled: Arc<AtomicBool>,
}

thread_local! {
    static ACTIVE_RUNE_JOB: RefCell<Option<ActiveRuneJob>> = const { RefCell::new(None) };
}

fn rune_worker_tx() -> &'static Sender<RuneWorkerJob> {
    static TX: OnceLock<Sender<RuneWorkerJob>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<RuneWorkerJob>();
        let _ = thread::Builder::new()
            .name("theuth-fence-snapshot".into())
            .spawn(move || {
                let text_sys = TextSystem::new(theme::font::FONTS, theme::font::FAMILIES);
                let mut rt = Runtime::with_text(
                    State::default(),
                    snapshot_rune_view,
                    (800.0, 600.0),
                    Env::new(true, 1.0),
                    text_sys,
                );
                let mut rev: u64 = 1;

                while let Ok(job) = rx.recv() {
                    if job.cancelled.load(Ordering::Acquire) {
                        continue;
                    }
                    rev = rev.wrapping_add(1);
                    let answer = render_rune_job(&mut rt, &job, rev);
                    ACTIVE_RUNE_JOB.with(|cell| *cell.borrow_mut() = None);
                    finish(&job.id, answer);
                }
            });
        tx
    })
}

fn dispatch_rune_cpu(
    id: String,
    lang: types::FenceLang,
    source: String,
    width: u32,
    scale: u32,
    dark: bool,
    cancelled: Arc<AtomicBool>,
) {
    let job = RuneWorkerJob {
        id: id.clone(),
        lang,
        source,
        width,
        scale,
        dark,
        cancelled,
    };
    if rune_worker_tx().send(job).is_err() {
        finish(
            &id,
            types::FenceSnapshotAnswer::Failed {
                client: types::Client::Desktop,
                reason: "snapshot worker unavailable".into(),
            },
        );
    }
}

fn snapshot_rune_view(s: &State, cx: &mut Cx<State>) -> El {
    crate::ui::configure_cx(cx);
    let t = tok(cx);

    let Some(job) = ACTIVE_RUNE_JOB.with(|cell| cell.borrow().clone()) else {
        return col().key(CAPTURE_KEY).w_full().min_w(0.0).fill(t.bg_page);
    };

    let fence_key = format!("snap:fence:{}", job.rev);
    let inner = match job.lang {
        types::FenceLang::JsonRender => {
            let ctx = surface::FenceCtx {
                streaming: false,
                session_id: String::new(),
                bare: false,
                deck: None,
            };
            surface::view_json_render_fence_with_ctx(s, cx, &fence_key, &job.source, &ctx)
        }
        types::FenceLang::Openui => {
            surface::openui::view_openui_fence(s, cx, &fence_key, &job.source, false, "")
        }
        types::FenceLang::Mermaid => mermaid_card::view(s, cx, &fence_key, &job.source, ""),
        types::FenceLang::Html | types::FenceLang::Model3d => {
            col().key(fence_key).w_full().min_w(0.0)
        }
    };

    // Outer container fills viewport width; inner `CAPTURE_KEY` shrinks tightly to content height
    // with 16 px padding and opaque theme `--background` fill (matching `FenceSnapshot.tsx`).
    col().w_full().min_w(0.0).child(
        col()
            .key(CAPTURE_KEY)
            .w_full()
            .min_w(0.0)
            .px(PAD_X)
            .py(PAD_X)
            .fill(t.bg_page)
            .child(inner),
    )
}

fn render_rune_job(
    rt: &mut Runtime<State>,
    job: &RuneWorkerJob,
    rev: u64,
) -> types::FenceSnapshotAnswer {
    // Validate syntax up-front so invalid specs report a clear failure rather than snapping
    // an inline error disclosure.
    let trimmed = job.source.trim();
    if trimmed.is_empty() {
        return types::FenceSnapshotAnswer::Failed {
            client: types::Client::Desktop,
            reason: format!("empty {:?} source", job.lang),
        };
    }
    if matches!(job.lang, types::FenceLang::JsonRender)
        && let Err(err) = surface::parse::parse_spec_detailed(trimmed, false)
    {
        return types::FenceSnapshotAnswer::Failed {
            client: types::Client::Desktop,
            reason: format!("json-render parse error: {err}"),
        };
    }

    ACTIVE_RUNE_JOB.with(|cell| {
        *cell.borrow_mut() = Some(ActiveRuneJob {
            lang: job.lang,
            source: job.source.clone(),
            rev,
        });
    });

    let _snap_guard = SnapshotModeGuard::enter();
    rt.set_system_dark(job.dark);
    rt.update(|s, _tx| {
        s.ui.close_all();
        s.ui.set_highlighted_index("__snap_rev", (rev & 0xffff_ffff) as usize);
    });

    let mut frame_w = job.width.clamp(320, MAX_FRAME) as f32;
    rt.set_viewport((frame_w, MAX_VIEWPORT_H), 1.0);
    rt.frame(0.0);

    let Some(([_, _, mut measured_w, mut measured_h], _)) = rt.presented(CAPTURE_KEY) else {
        return types::FenceSnapshotAnswer::Failed {
            client: types::Client::Desktop,
            reason: "snapshot subtree was not laid out".into(),
        };
    };

    if measured_w <= 1.0 || measured_h <= 1.0 {
        return types::FenceSnapshotAnswer::Failed {
            client: types::Client::Desktop,
            reason: "snapshot produced empty bounds".into(),
        };
    }

    // Mirror `FenceSnapshot.tsx`: if natural content width exceeds the requested frame width,
    // widen up to `MAX_FRAME` and re-measure once.
    if measured_w > frame_w + 1.0 && frame_w < MAX_FRAME as f32 {
        frame_w = measured_w.ceil().min(MAX_FRAME as f32);
        rt.set_viewport((frame_w, MAX_VIEWPORT_H), 1.0);
        rt.frame(0.0);
        if let Some(([_, _, w2, h2], _)) = rt.presented(CAPTURE_KEY)
            && w2 > 1.0
            && h2 > 1.0
        {
            measured_w = w2;
            measured_h = h2;
        }
    }

    let bg = if job.dark {
        theme::dark().bg_page
    } else {
        theme::light().bg_page
    };
    let capture_vh = (measured_h.ceil() + 64.0).clamp(128.0, MAX_VIEWPORT_H);
    let mut last_err = String::from("snapshot exceeded D4 size limits at all scales");

    for scale in scale_ladder(job.scale) {
        if job.cancelled.load(Ordering::Acquire) {
            return types::FenceSnapshotAnswer::Failed {
                client: types::Client::Desktop,
                reason: "snapshot cancelled".into(),
            };
        }

        let est_w = (measured_w * scale).ceil() as u32;
        let est_h = (measured_h * scale).ceil() as u32;
        if est_w > MAX_SIDE || est_h > MAX_SIDE {
            last_err = format!("estimated size {est_w}x{est_h} exceeds {MAX_SIDE}px limit");
            continue;
        }

        rt.set_viewport((frame_w, capture_vh), scale);
        rt.frame(0.0);

        match rt.capture_subtree_pixels(CAPTURE_KEY) {
            Ok(pixels) => match pixels.to_rgba() {
                Some((w, h, mut rgba)) => {
                    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
                        last_err = format!("captured size {w}x{h} exceeds {MAX_SIDE}px limit");
                        continue;
                    }
                    composite_rgba_over(&mut rgba, bg);
                    match rune::encode_png_rgba8(w, h, &rgba) {
                        Ok(png) if png.len() <= MAX_PNG_BYTES => {
                            return types::FenceSnapshotAnswer::Done {
                                client: types::Client::Desktop,
                                width: w,
                                height: h,
                                png: b64_encode(&png),
                                svg: None,
                            };
                        }
                        Ok(png) => {
                            last_err = format!(
                                "PNG size {} bytes exceeds {} byte cap",
                                png.len(),
                                MAX_PNG_BYTES
                            );
                        }
                        Err(err) => {
                            last_err = format!("PNG encode failed: {err}");
                        }
                    }
                }
                None => {
                    last_err = "captured subtree produced empty RGBA buffer".into();
                }
            },
            Err(err) => {
                last_err = format!("subtree capture failed: {err}");
            }
        }
    }

    types::FenceSnapshotAnswer::Failed {
        client: types::Client::Desktop,
        reason: last_err,
    }
}

/// Synchronous single-shot fence snapshot renderer for CLI verification (`--snap-diagrams`)
/// covering `JsonRender`, `Openui`, `Mermaid`, and `Model3d` using the exact same production
/// rendering pipeline as `ArtifactFenceSnapshotRequested`.
pub fn render_fence_sync(
    lang: types::FenceLang,
    source: &str,
    width: u32,
    scale: u32,
    dark: bool,
) -> Result<(u32, u32, Vec<u8>), String> {
    let width = width.clamp(320, MAX_FRAME);
    let scale = scale.clamp(1, 3);
    match lang {
        types::FenceLang::Mermaid => {
            let trimmed = source.trim();
            if trimmed.is_empty() {
                return Err("empty mermaid source".into());
            }
            let palette = if dark { theme::dark() } else { theme::light() };
            let kit = theme_kit::kit_for(palette, dark);
            let md_style = rune_kit::MarkdownStyle::from_kit(&kit);
            let raw_svg = rune_kit::mermaid::try_svg_bare(trimmed, &md_style)
                .map_err(|e| format!("Mermaid render error: {e}"))?;
            let standalone = standalone_svg(&raw_svg, palette.bg_page);
            rasterize_svg_d4(&standalone, width, scale, palette.bg_page)
        }
        types::FenceLang::JsonRender | types::FenceLang::Openui => {
            let text_sys = TextSystem::new(theme::font::FONTS, theme::font::FAMILIES);
            let mut rt = Runtime::with_text(
                State::default(),
                snapshot_rune_view,
                (width as f32, 600.0),
                Env::new(dark, 1.0),
                text_sys,
            );
            let job = RuneWorkerJob {
                id: "sync".into(),
                lang,
                source: source.to_owned(),
                width,
                scale,
                dark,
                cancelled: Arc::new(AtomicBool::new(false)),
            };
            let ans = render_rune_job(&mut rt, &job, 1);
            ACTIVE_RUNE_JOB.with(|cell| *cell.borrow_mut() = None);
            match ans {
                types::FenceSnapshotAnswer::Done {
                    width: w,
                    height: h,
                    png,
                    ..
                } => {
                    let bytes = crate::session::diagram_frame::b64_decode(&png)
                        .ok_or_else(|| "base64 decode failed".to_owned())?;
                    Ok((w, h, bytes))
                }
                types::FenceSnapshotAnswer::Failed { reason, .. } => Err(reason),
                types::FenceSnapshotAnswer::Started { .. } => {
                    Err("unexpected Started answer".into())
                }
            }
        }
        types::FenceLang::Model3d => {
            let trimmed = source.trim();
            if trimmed.is_empty() {
                return Err("empty model3d source".into());
            }
            let logical_h = ((width as f32) * 0.625).clamp(240.0, 900.0);
            let px_w = (((width as f32) * (scale as f32)).ceil() as u32).clamp(64, MAX_SIDE);
            let px_h = ((logical_h * (scale as f32)).ceil() as u32).clamp(64, MAX_SIDE);
            let (model, scene) = match serde_json::from_str::<serde_json::Value>(trimmed) {
                Ok(val) if val.is_object() => (None, Some(val)),
                _ => (
                    Some(ModelSource::Bytes {
                        data: Arc::from(trimmed.as_bytes()),
                        format: ModelFormat::Forma,
                    }),
                    None,
                ),
            };
            let spec = ViewerSpec {
                key: "snap:3d:sync".into(),
                model,
                scene,
                view: None,
                wireframe: false,
                measure: false,
                height: logical_h,
                dark,
            };
            let (tx, rx) = mpsc::channel();
            render_png(&spec, px_w, px_h, move |res| {
                let _ = tx.send(res);
            });
            let png = rx
                .recv_timeout(Duration::from_secs(15))
                .map_err(|_| "3D render_png timed out".to_owned())??;
            let (w, h) =
                png_dimensions(&png).ok_or_else(|| "invalid PNG from 3D render_png".to_owned())?;
            Ok((w, h, png))
        }
        types::FenceLang::Html => Err("Html snapshot requires AppKit main-thread pump".into()),
    }
}
