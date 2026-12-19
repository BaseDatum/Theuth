//! Headless / agent `deck_render` responder (`DecksRenderRequested` -> `AnswerDeckRender`).
//!
//! Port of `crates/desktop/ui/src/components/decks/deck-render-client.tsx`.
//!
//! Renders all 5 Deck section kinds offscreen without blocking the UI thread:
//! - `JsonRender`: applies live bindings (`deck::bind::apply_deck_bindings`), validates via
//!   `surface::parse::parse_spec_detailed`, and captures via an off-thread `rune::Runtime<State>`
//!   CPU worker with bundled fonts and `SnapshotModeGuard`.
//! - `Openui`: validates 64 KiB cap and renders via the off-thread Rune CPU worker using
//!   `surface::openui::view_openui_fence`.
//! - `Note`: interpolates `{{path}}` placeholders against the request frame and renders via
//!   the off-thread Rune CPU worker using `rune_kit::Markdown`.
//! - `Model3d`: interpolates `.scene3d` templates (`interpolate_model3d_template_lite`) and
//!   captures via `crate::three_d::render_png`.
//! - `Html`: builds a sandboxed HTML snapshot shell with `window.theuthDeck` pre-injected +
//!   theme CSS override and captures via `crate::web::web_snapshot` (also exposes a coordination
//!   hook for `crate::deck::html_snapshot`).
//!
//! Timeout management: arms `crate::bg::wake_keys::DECK_SNAP_TIMEOUT` strictly while jobs are
//! in flight (18 s total deadline inside the engine's 20 s window) and cancels immediately when
//! idle or resolved via `DecksRenderResolved`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use rune::text::TextSystem;
use rune::{Cx, El, Env, Runtime, Tx, col};
use serde_json::{Value, json};

use crate::app::State;
use crate::bg::wake_keys;
use crate::deck::bind::{
    apply_deck_bindings, interpolate_template_string, resolve_bind_path, sanitize_json,
};
use crate::rpc::Rpc;
use crate::session::diagram_frame::b64_encode;
use crate::session::surface;
use crate::snapshot::{
    MAX_FRAME, MAX_PNG_BYTES, MAX_SIDE, PAD_X, SnapshotModeGuard, composite_rgba_over,
    inject_html_appearance_override, png_dimensions, scale_ladder, wake_ui,
};
use crate::theme::{self, tok};
use crate::theme_kit;
use crate::three_d::{ModelFormat, ModelSource, ViewerSpec, render_png};
use crate::web::{WebHeight, WebSandbox, WebSource, WebSpec, web_snapshot};
use crate::wire;
use crate::wire::methods::AnswerDeckRender;
use crate::wire::types::{
    ArtifactAppearance, BindStatus, Client, DeckRenderAnswer, DeckRenderId, DeckRenderRequested,
    DeckRenderSectionAnswer, DeckRenderSectionInput, DeckRuntimeStatus, SectionKind, SessionId,
};

/// Maximum sections rendered per `deck_render` request (`deck-render-client.tsx`).
pub const MAX_RENDER_SECTIONS: usize = 12;

/// Client-side render timeout in seconds (`deck-render-client.tsx`: `TOTAL_RENDER_MS = 18_000`,
/// inside the engine's 20 s extended deadline after `Started`).
pub const TOTAL_RENDER_SECS: f64 = 18.0;

/// Maximum OpenUI source size accepted by Deck OpenUI sections (64 KiB).
pub const MAX_OPENUI_BYTES: usize = 64 * 1024;

const CAPTURE_KEY: &str = "snap/deck/capture";
const MAX_VIEWPORT_H: f32 = 16_000.0;
const DEFAULT_WIDTH: u32 = 960;
const DEFAULT_SECTION_HEIGHT: u32 = 320;

// ---------------------------------------------------------------------------
// Active job tracking
// ---------------------------------------------------------------------------

struct ActiveDeckRenderJob {
    id: DeckRenderId,
    deck_id: String,
    session: SessionId,
    started_at: Instant,
    cancelled: Arc<AtomicBool>,
    rpc: Rpc,
    inputs: Vec<DeckRenderSectionInput>,
    answers: Vec<Option<DeckRenderSectionAnswer>>,
    completed: usize,
}

#[derive(Default)]
struct RenderManager {
    started: bool,
    jobs: HashMap<DeckRenderId, ActiveDeckRenderJob>,
}

fn manager() -> &'static Mutex<RenderManager> {
    static MGR: OnceLock<Mutex<RenderManager>> = OnceLock::new();
    MGR.get_or_init(|| Mutex::new(RenderManager::default()))
}

// ---------------------------------------------------------------------------
// Frozen seams: `start`, `on_event`, `poll`
// ---------------------------------------------------------------------------

/// Frozen seam: mark the headless deck render client initialized.
pub fn start(_s: &mut State) {
    if let Ok(mut mgr) = manager().lock() {
        mgr.started = true;
    }
}

/// Frozen seam: react to `DecksRenderRequested` and `DecksRenderResolved` wire events.
pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    match ev {
        wire::Event::DecksRenderRequested(req) => {
            on_render_requested(s, req, tx);
        }
        wire::Event::DecksRenderResolved(res) => {
            on_render_resolved(&res.id, tx);
        }
        _ => {}
    }
}

/// Frozen seam: enforce the 18 s `DECK_SNAP_TIMEOUT` deadline, drain any
/// `deck::html_snapshot` offscreen completions, and disarm the wake immediately
/// when no render jobs remain.
pub fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let html_done = crate::deck::html_snapshot::drain_offscreen_completions(s);

    let now = Instant::now();
    let timeout = Duration::from_secs_f64(TOTAL_RENDER_SECS);
    let mut expired: Vec<ActiveDeckRenderJob> = Vec::new();
    let mut soonest_remaining: Option<Duration> = None;

    {
        let Ok(mut mgr) = manager().lock() else {
            return html_done;
        };
        if mgr.jobs.is_empty() {
            tx.cancel_wake(wake_keys::DECK_SNAP_TIMEOUT);
            return html_done;
        }

        let expired_ids: Vec<String> = mgr
            .jobs
            .iter()
            .filter(|(_, job)| now.saturating_duration_since(job.started_at) >= timeout)
            .map(|(id, _)| id.clone())
            .collect();

        for id in expired_ids {
            if let Some(job) = mgr.jobs.remove(&id) {
                job.cancelled.store(true, Ordering::Release);
                expired.push(job);
            }
        }

        for job in mgr.jobs.values() {
            let elapsed = now.saturating_duration_since(job.started_at);
            let rem = timeout.saturating_sub(elapsed);
            soonest_remaining = Some(soonest_remaining.map_or(rem, |cur| cur.min(rem)));
        }
    }

    for job in expired {
        let answer = if job.completed > 0 {
            let sections = finalize_partial_sections(&job.inputs, &job.answers);
            DeckRenderAnswer::Done {
                client: Client::Desktop,
                sections,
            }
        } else {
            DeckRenderAnswer::Failed {
                reason: "Deck render timed out after 18s".into(),
            }
        };
        job.rpc
            .fire::<AnswerDeckRender>((job.id, answer, Some(job.session)));
    }

    match soonest_remaining {
        Some(rem) => {
            tx.wake_after_key(
                wake_keys::DECK_SNAP_TIMEOUT,
                rem.max(Duration::from_millis(50)),
            );
        }
        None => {
            tx.cancel_wake(wake_keys::DECK_SNAP_TIMEOUT);
        }
    }

    html_done
}

fn finalize_partial_sections(
    inputs: &[DeckRenderSectionInput],
    answers: &[Option<DeckRenderSectionAnswer>],
) -> Vec<DeckRenderSectionAnswer> {
    inputs
        .iter()
        .enumerate()
        .map(|(idx, sec)| {
            if let Some(Some(done)) = answers.get(idx) {
                done.clone()
            } else {
                DeckRenderSectionAnswer {
                    bind_status: sec.bind_status,
                    errors: Some(vec!["Section render timed out".into()]),
                    height: sec.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
                    kind: sec.kind,
                    png_base64: None,
                    section_id: sec.section_id.clone(),
                    title: sec.title.clone(),
                }
            }
        })
        .collect()
}

fn on_render_requested(s: &mut State, req: &DeckRenderRequested, tx: &mut Tx) {
    let rpc = s.rpc.clone();
    let sections: Vec<DeckRenderSectionInput> = req
        .sections
        .iter()
        .take(MAX_RENDER_SECTIONS)
        .cloned()
        .collect();

    // Immediately notify engine that Desktop accepted this render (extends deadline to 20 s).
    rpc.fire::<AnswerDeckRender>((
        req.id.clone(),
        DeckRenderAnswer::Started {
            client: Client::Desktop,
        },
        Some(req.session.clone()),
    ));

    if sections.is_empty() {
        rpc.fire::<AnswerDeckRender>((
            req.id.clone(),
            DeckRenderAnswer::Done {
                client: Client::Desktop,
                sections: Vec::new(),
            },
            Some(req.session.clone()),
        ));
        return;
    }

    let cancelled = Arc::new(AtomicBool::new(false));
    {
        let Ok(mut mgr) = manager().lock() else {
            return;
        };
        if mgr.jobs.contains_key(&req.id) {
            return;
        }
        mgr.jobs.insert(
            req.id.clone(),
            ActiveDeckRenderJob {
                id: req.id.clone(),
                deck_id: req.deck_id.clone(),
                session: req.session.clone(),
                started_at: Instant::now(),
                cancelled: Arc::clone(&cancelled),
                rpc: rpc.clone(),
                inputs: sections.clone(),
                answers: vec![None; sections.len()],
                completed: 0,
            },
        );
    }

    tx.wake_after_key(
        wake_keys::DECK_SNAP_TIMEOUT,
        Duration::from_secs_f64(TOTAL_RENDER_SECS),
    );

    let width = if req.width == 0 {
        DEFAULT_WIDTH
    } else {
        req.width.clamp(240, MAX_FRAME)
    };
    let dark = match req.appearance {
        Some(ArtifactAppearance::Dark) => true,
        Some(ArtifactAppearance::Light) => false,
        None => true,
    };

    for (idx, sec) in sections.into_iter().enumerate() {
        dispatch_section(
            req.id.clone(),
            idx,
            req.deck_id.clone(),
            sec,
            req.frame.clone(),
            req.runtime.clone(),
            width,
            dark,
            Arc::clone(&cancelled),
        );
    }
}

fn on_render_resolved(id: &str, tx: &mut Tx) {
    let still_active = {
        let Ok(mut mgr) = manager().lock() else {
            return;
        };
        if let Some(job) = mgr.jobs.remove(id) {
            job.cancelled.store(true, Ordering::Release);
        }
        !mgr.jobs.is_empty()
    };

    if !still_active {
        tx.cancel_wake(wake_keys::DECK_SNAP_TIMEOUT);
    }
}

/// Record one finished section result; when all sections of `job_id` complete,
/// sends `DeckRenderAnswer::Done` and removes the job.
fn complete_section(job_id: &str, idx: usize, answer: DeckRenderSectionAnswer) {
    let finished_job: Option<(DeckRenderId, SessionId, Rpc, Vec<DeckRenderSectionAnswer>)> = {
        let Ok(mut mgr) = manager().lock() else {
            return;
        };
        let Some(job) = mgr.jobs.get_mut(job_id) else {
            return;
        };
        if job.cancelled.load(Ordering::Acquire) {
            return;
        }
        if idx < job.answers.len() && job.answers[idx].is_none() {
            job.answers[idx] = Some(answer);
            job.completed += 1;
        }
        if job.completed >= job.answers.len() {
            let job = mgr.jobs.remove(job_id).unwrap();
            let sections = finalize_partial_sections(&job.inputs, &job.answers);
            Some((job.id, job.session, job.rpc, sections))
        } else {
            None
        }
    };

    if let Some((id, session, rpc, sections)) = finished_job {
        rpc.fire::<AnswerDeckRender>((
            id,
            DeckRenderAnswer::Done {
                client: Client::Desktop,
                sections,
            },
            Some(session),
        ));
        wake_ui();
    }
}

/// Optional coordination hook allowing `deck::html_snapshot` (lane `deck-sections`)
/// to supply captured PNG bytes for a pending HTML section render job.
pub fn deliver_html_section_snapshot(
    deck_id: &str,
    section_id: &str,
    png_result: Result<Vec<u8>, String>,
) {
    let target = {
        let Ok(mgr) = manager().lock() else {
            return;
        };
        mgr.jobs.values().find_map(|job| {
            if job.deck_id != deck_id {
                return None;
            }
            job.inputs
                .iter()
                .enumerate()
                .find(|(idx, sec)| sec.section_id == section_id && job.answers[*idx].is_none())
                .map(|(idx, sec)| (job.id.clone(), idx, sec.clone()))
        })
    };

    let Some((job_id, idx, sec)) = target else {
        return;
    };

    let ans = match png_result {
        Ok(png) => match png_dimensions(&png) {
            Some((_w, h)) if png.len() <= MAX_PNG_BYTES => DeckRenderSectionAnswer {
                bind_status: sec.bind_status,
                errors: None,
                height: h.max(1),
                kind: sec.kind,
                png_base64: Some(b64_encode(&png)),
                section_id: sec.section_id,
                title: sec.title,
            },
            _ => DeckRenderSectionAnswer {
                bind_status: sec.bind_status,
                errors: Some(vec!["HTML snapshot returned invalid or oversized PNG".into()]),
                height: sec.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
                kind: sec.kind,
                png_base64: None,
                section_id: sec.section_id,
                title: sec.title,
            },
        },
        Err(err) => DeckRenderSectionAnswer {
            bind_status: sec.bind_status,
            errors: Some(vec![err]),
            height: sec.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
            kind: sec.kind,
            png_base64: None,
            section_id: sec.section_id,
            title: sec.title,
        },
    };
    complete_section(&job_id, idx, ans);
}

// ---------------------------------------------------------------------------
// Per-section dispatchers
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn dispatch_section(
    job_id: String,
    idx: usize,
    deck_id: String,
    sec: DeckRenderSectionInput,
    frame: Option<Value>,
    runtime: DeckRuntimeStatus,
    width: u32,
    dark: bool,
    cancelled: Arc<AtomicBool>,
) {
    match sec.kind {
        SectionKind::JsonRender => {
            let bind_res =
                apply_deck_bindings(&sec.content, sec.data_key.as_deref(), frame.as_ref());
            let mut static_errors = Vec::new();
            if let Some(detail) = bind_res.detail.clone() {
                static_errors.push(detail);
            }
            if bind_res.bound_json.trim().is_empty() {
                static_errors.push("Empty json_render section".into());
                complete_section(
                    &job_id,
                    idx,
                    DeckRenderSectionAnswer {
                        bind_status: bind_res.status,
                        errors: Some(static_errors),
                        height: sec.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
                        kind: sec.kind,
                        png_base64: None,
                        section_id: sec.section_id,
                        title: sec.title,
                    },
                );
                return;
            }
            if let Err(err) = surface::parse::parse_spec_detailed(&bind_res.bound_json, false) {
                static_errors.push(format!("json-render parse error: {err}"));
                complete_section(
                    &job_id,
                    idx,
                    DeckRenderSectionAnswer {
                        bind_status: bind_res.status,
                        errors: Some(static_errors),
                        height: sec.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
                        kind: sec.kind,
                        png_base64: None,
                        section_id: sec.section_id,
                        title: sec.title,
                    },
                );
                return;
            }

            dispatch_rune_section(RuneSectionJob {
                job_id,
                idx,
                section: sec,
                resolved_bind_status: bind_res.status,
                source: bind_res.bound_json,
                static_errors,
                width,
                dark,
                cancelled,
            });
        }
        SectionKind::Openui => {
            let mut static_errors = Vec::new();
            if sec.content.trim().is_empty() {
                static_errors.push("Empty OpenUI section".into());
                complete_section(
                    &job_id,
                    idx,
                    DeckRenderSectionAnswer {
                        bind_status: sec.bind_status,
                        errors: Some(static_errors),
                        height: sec.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
                        kind: sec.kind,
                        png_base64: None,
                        section_id: sec.section_id,
                        title: sec.title,
                    },
                );
                return;
            }
            if sec.content.len() > MAX_OPENUI_BYTES {
                static_errors.push(format!(
                    "OpenUI section exceeds 64 KiB cap ({} bytes)",
                    sec.content.len()
                ));
                complete_section(
                    &job_id,
                    idx,
                    DeckRenderSectionAnswer {
                        bind_status: BindStatus::Unsupported,
                        errors: Some(static_errors),
                        height: sec.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
                        kind: sec.kind,
                        png_base64: None,
                        section_id: sec.section_id,
                        title: sec.title,
                    },
                );
                return;
            }

            dispatch_rune_section(RuneSectionJob {
                job_id,
                idx,
                section: sec.clone(),
                resolved_bind_status: sec.bind_status,
                source: sec.content,
                static_errors,
                width,
                dark,
                cancelled,
            });
        }
        SectionKind::Note => {
            let rendered_md = match frame.as_ref() {
                Some(f) => {
                    let scope = sec
                        .data_key
                        .as_deref()
                        .and_then(|k| resolve_bind_path(f, k))
                        .unwrap_or(f);
                    interpolate_template_string(&sec.content, scope).0
                }
                None => sec.content.clone(),
            };
            dispatch_rune_section(RuneSectionJob {
                job_id,
                idx,
                section: sec.clone(),
                resolved_bind_status: sec.bind_status,
                source: rendered_md,
                static_errors: Vec::new(),
                width,
                dark,
                cancelled,
            });
        }
        SectionKind::Model3d => {
            match interpolate_model3d_template_lite(
                &sec.content,
                sec.data_key.as_deref(),
                frame.as_ref(),
            ) {
                Ok(resolved_source) => {
                    let ladder = scale_ladder(2);
                    dispatch_model3d_step(
                        job_id,
                        idx,
                        sec,
                        resolved_source,
                        width,
                        dark,
                        ladder,
                        0,
                        cancelled,
                    );
                }
                Err(errors) => {
                    complete_section(
                        &job_id,
                        idx,
                        DeckRenderSectionAnswer {
                            bind_status: sec.bind_status,
                            errors: Some(errors),
                            height: sec.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
                            kind: sec.kind,
                            png_base64: None,
                            section_id: sec.section_id,
                            title: sec.title,
                        },
                    );
                }
            }
        }
        SectionKind::Html => {
            if sec.content.trim().is_empty() {
                complete_section(
                    &job_id,
                    idx,
                    DeckRenderSectionAnswer {
                        bind_status: sec.bind_status,
                        errors: Some(vec!["Empty HTML section".into()]),
                        height: sec.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
                        kind: sec.kind,
                        png_base64: None,
                        section_id: sec.section_id,
                        title: sec.title,
                    },
                );
                return;
            }
            let html_doc =
                build_deck_html_snapshot_doc(&deck_id, &sec, frame.as_ref(), &runtime, dark);
            let ladder = scale_ladder(2);
            dispatch_html_step(
                job_id,
                idx,
                sec,
                html_doc,
                width,
                ladder,
                0,
                cancelled,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Template helpers for `model_3d` and `html` sections (`deck-render-client.tsx`)
// ---------------------------------------------------------------------------

/// Interpolate a `.scene3d` template for `model_3d` Deck sections (`deck-render-client.tsx`).
/// Substitutes `{{path}}` placeholders from `frame` (scoped by `data_key` if set) and
/// repairs/validates JSON when the content looks like a JSON Scene3D object.
pub fn interpolate_model3d_template_lite(
    content: &str,
    data_key: Option<&str>,
    frame: Option<&Value>,
) -> Result<String, Vec<String>> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err(vec!["Empty model_3d section content".into()]);
    }

    let rendered = match frame {
        Some(f) => {
            let scope = data_key
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .and_then(|k| resolve_bind_path(f, k))
                .unwrap_or(f);
            let (out, _resolved, missing) = interpolate_template_string(trimmed, scope);
            if !missing.is_empty() && !std::ptr::eq(scope as *const Value, f as *const Value) {
                interpolate_template_string(&out, f).0
            } else {
                out
            }
        }
        None => trimmed.to_string(),
    };

    // If the section is a JSON `.scene3d` spec, validate JSON syntax up front.
    let r_trim = rendered.trim();
    if r_trim.starts_with('{') {
        if serde_json::from_str::<Value>(r_trim).is_ok() {
            return Ok(r_trim.to_string());
        }
        let repaired = sanitize_json(r_trim);
        if serde_json::from_str::<Value>(&repaired).is_ok() {
            return Ok(repaired);
        }
        return Err(vec!["Invalid .scene3d JSON after template interpolation".into()]);
    }

    Ok(rendered)
}

/// Build an isolated HTML document for offscreen `web_snapshot` capture of a Deck
/// `html` section, pre-injecting `window.theuthDeck` (`frame`, `status`, `onFrame`,
/// no-op `interact`) and theme CSS overrides (`deck-render-client.tsx`).
pub fn build_deck_html_snapshot_doc(
    deck_id: &str,
    sec: &DeckRenderSectionInput,
    frame: Option<&Value>,
    runtime: &DeckRuntimeStatus,
    dark: bool,
) -> String {
    let scoped_frame: Value = match (frame, sec.data_key.as_deref().map(str::trim).filter(|k| !k.is_empty())) {
        (Some(f), Some(k)) => resolve_bind_path(f, k).cloned().unwrap_or(Value::Null),
        (Some(f), None) => f.clone(),
        (None, _) => Value::Null,
    };

    let bootstrap_payload = json!({
        "deckId": deck_id,
        "sectionId": sec.section_id,
        "alias": sec.alias,
        "frame": scoped_frame,
        "status": runtime,
    });
    let payload_json = serde_json::to_string(&bootstrap_payload)
        .unwrap_or_else(|_| "{}".to_string())
        .replace("</", "<\\/");

    let bridge_script = format!(
        r#"<script>
(function(){{
  var __init = {payload_json};
  var __listeners = [];
  window.theuthDeck = {{
    deckId: __init.deckId,
    sectionId: __init.sectionId,
    alias: __init.alias,
    frame: __init.frame,
    status: __init.status,
    onFrame: function(fn) {{
      if (typeof fn === 'function') {{
        __listeners.push(fn);
        if (__init.frame !== null && __init.frame !== undefined) {{
          try {{ fn(__init.frame); }} catch (e) {{ console.error(e); }}
        }}
      }}
      return function() {{}};
    }},
    interact: function() {{ return Promise.resolve({{ ok: false, error: 'read-only snapshot' }}); }}
  }};
}})();
</script>"#
    );

    let trimmed = sec.content.trim();
    let combined = if trimmed.to_ascii_lowercase().contains("<head") {
        // Inject right after `<head...>` so user scripts see `window.theuthDeck`.
        if let Some(pos) = trimmed.to_ascii_lowercase().find("<head")
            && let Some(gt) = trimmed[pos..].find('>')
        {
            let insert_at = pos + gt + 1;
            format!(
                "{}{}{}",
                &trimmed[..insert_at],
                bridge_script,
                &trimmed[insert_at..]
            )
        } else {
            format!("{bridge_script}\n{trimmed}")
        }
    } else if trimmed.to_ascii_lowercase().contains("<html") {
        format!("{bridge_script}\n{trimmed}")
    } else {
        format!(
            "<!doctype html><html><head><meta charset=\"utf-8\">{bridge_script}</head><body>{trimmed}</body></html>"
        )
    };

    inject_html_appearance_override(&combined, dark)
}

// ---------------------------------------------------------------------------
// Offscreen HTML (`crate::web::web_snapshot`) & 3D (`crate::three_d::render_png`)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn dispatch_html_step(
    job_id: String,
    idx: usize,
    sec: DeckRenderSectionInput,
    html_doc: String,
    width: u32,
    ladder: Vec<f32>,
    step_idx: usize,
    cancelled: Arc<AtomicBool>,
) {
    if cancelled.load(Ordering::Acquire) {
        return;
    }

    let scale = ladder.get(step_idx).copied().unwrap_or(1.0);
    let max_h = sec.height.map(|h| h.clamp(80, 2_000) as f32);
    let height = match max_h {
        Some(h) => WebHeight::Fixed(h),
        None => WebHeight::Content {
            min: 80.0,
            max: Some(2_000.0),
        },
    };

    let spec = WebSpec {
        key: format!("deck-snap:html:{job_id}:{idx}:{step_idx}"),
        source: WebSource::Html {
            html: html_doc.clone(),
            base_url: None,
        },
        height,
        themed: true,
        sandbox: WebSandbox::Artifact,
        transparent: false,
    };

    let job_done = job_id.clone();
    web_snapshot(&spec, width as f32, scale, move |res| {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        match res {
            Ok(png) => match png_dimensions(&png) {
                Some((w, h))
                    if w <= MAX_SIDE && h <= MAX_SIDE && png.len() <= MAX_PNG_BYTES =>
                {
                    let css_h = ((h as f32) / scale).round().max(1.0) as u32;
                    complete_section(
                        &job_done,
                        idx,
                        DeckRenderSectionAnswer {
                            bind_status: sec.bind_status,
                            errors: None,
                            height: css_h,
                            kind: sec.kind,
                            png_base64: Some(b64_encode(&png)),
                            section_id: sec.section_id,
                            title: sec.title,
                        },
                    );
                }
                Some((w, h)) if step_idx + 1 < ladder.len() => {
                    let _ = (w, h);
                    dispatch_html_step(
                        job_done,
                        idx,
                        sec,
                        html_doc,
                        width,
                        ladder,
                        step_idx + 1,
                        cancelled,
                    );
                }
                Some((w, h)) => {
                    complete_section(
                        &job_done,
                        idx,
                        DeckRenderSectionAnswer {
                            bind_status: sec.bind_status,
                            errors: Some(vec![format!(
                                "HTML snapshot ({w}x{h}, {} bytes) exceeded size limits",
                                png.len()
                            )]),
                            height: sec.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
                            kind: sec.kind,
                            png_base64: None,
                            section_id: sec.section_id,
                            title: sec.title,
                        },
                    );
                }
                None => {
                    complete_section(
                        &job_done,
                        idx,
                        DeckRenderSectionAnswer {
                            bind_status: sec.bind_status,
                            errors: Some(vec!["HTML snapshot returned invalid PNG bytes".into()]),
                            height: sec.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
                            kind: sec.kind,
                            png_base64: None,
                            section_id: sec.section_id,
                            title: sec.title,
                        },
                    );
                }
            },
            Err(reason) => {
                complete_section(
                    &job_done,
                    idx,
                    DeckRenderSectionAnswer {
                        bind_status: sec.bind_status,
                        errors: Some(vec![reason]),
                        height: sec.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
                        kind: sec.kind,
                        png_base64: None,
                        section_id: sec.section_id,
                        title: sec.title,
                    },
                );
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn dispatch_model3d_step(
    job_id: String,
    idx: usize,
    sec: DeckRenderSectionInput,
    source: String,
    width: u32,
    dark: bool,
    ladder: Vec<f32>,
    step_idx: usize,
    cancelled: Arc<AtomicBool>,
) {
    if cancelled.load(Ordering::Acquire) {
        return;
    }

    let scale = ladder.get(step_idx).copied().unwrap_or(1.0);
    let logical_h = sec
        .height
        .map(|h| h.clamp(160, 1_200) as f32)
        .unwrap_or_else(|| ((width as f32) * 0.625).clamp(240.0, 900.0));
    let px_w = (((width as f32) * scale).ceil() as u32).clamp(64, MAX_SIDE);
    let px_h = ((logical_h * scale).ceil() as u32).clamp(64, MAX_SIDE);

    let trimmed = source.trim();
    let (model, scene) = match serde_json::from_str::<Value>(trimmed) {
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
        key: format!("deck-snap:3d:{job_id}:{idx}:{step_idx}"),
        model,
        scene,
        view: None,
        wireframe: false,
        measure: false,
        height: logical_h,
        dark,
    };

    let job_done = job_id.clone();
    render_png(&spec, px_w, px_h, move |res| {
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        match res {
            Ok(png) => match png_dimensions(&png) {
                Some((w, h))
                    if w <= MAX_SIDE && h <= MAX_SIDE && png.len() <= MAX_PNG_BYTES =>
                {
                    complete_section(
                        &job_done,
                        idx,
                        DeckRenderSectionAnswer {
                            bind_status: sec.bind_status,
                            errors: None,
                            height: logical_h.round() as u32,
                            kind: sec.kind,
                            png_base64: Some(b64_encode(&png)),
                            section_id: sec.section_id,
                            title: sec.title,
                        },
                    );
                }
                Some(_) if step_idx + 1 < ladder.len() => {
                    dispatch_model3d_step(
                        job_done,
                        idx,
                        sec,
                        source,
                        width,
                        dark,
                        ladder,
                        step_idx + 1,
                        cancelled,
                    );
                }
                Some((w, h)) => {
                    complete_section(
                        &job_done,
                        idx,
                        DeckRenderSectionAnswer {
                            bind_status: sec.bind_status,
                            errors: Some(vec![format!(
                                "3D snapshot ({w}x{h}, {} bytes) exceeded size limits",
                                png.len()
                            )]),
                            height: logical_h.round() as u32,
                            kind: sec.kind,
                            png_base64: None,
                            section_id: sec.section_id,
                            title: sec.title,
                        },
                    );
                }
                None => {
                    complete_section(
                        &job_done,
                        idx,
                        DeckRenderSectionAnswer {
                            bind_status: sec.bind_status,
                            errors: Some(vec!["3D snapshot returned invalid PNG bytes".into()]),
                            height: logical_h.round() as u32,
                            kind: sec.kind,
                            png_base64: None,
                            section_id: sec.section_id,
                            title: sec.title,
                        },
                    );
                }
            },
            Err(reason) => {
                complete_section(
                    &job_done,
                    idx,
                    DeckRenderSectionAnswer {
                        bind_status: sec.bind_status,
                        errors: Some(vec![reason]),
                        height: logical_h.round() as u32,
                        kind: sec.kind,
                        png_base64: None,
                        section_id: sec.section_id,
                        title: sec.title,
                    },
                );
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Dedicated off-thread Rune CPU renderer (`JsonRender`, `Openui`, `Note`)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct ActiveRuneSection {
    kind: SectionKind,
    source: String,
    rev: u64,
}

struct RuneSectionJob {
    job_id: String,
    idx: usize,
    section: DeckRenderSectionInput,
    resolved_bind_status: BindStatus,
    source: String,
    static_errors: Vec<String>,
    width: u32,
    dark: bool,
    cancelled: Arc<AtomicBool>,
}

thread_local! {
    static ACTIVE_RUNE_SECTION: RefCell<Option<ActiveRuneSection>> = const { RefCell::new(None) };
}

fn rune_section_worker_tx() -> &'static Sender<RuneSectionJob> {
    static TX: OnceLock<Sender<RuneSectionJob>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<RuneSectionJob>();
        let _ = thread::Builder::new()
            .name("theuth-deck-render".into())
            .spawn(move || {
                let text_sys = TextSystem::new(theme::font::FONTS, theme::font::FAMILIES);
                let mut rt = Runtime::with_text(
                    State::default(),
                    deck_section_rune_view,
                    (DEFAULT_WIDTH as f32, 600.0),
                    Env::new(true, 1.0),
                    text_sys,
                );
                let mut rev: u64 = 1;

                while let Ok(job) = rx.recv() {
                    if job.cancelled.load(Ordering::Acquire) {
                        continue;
                    }
                    rev = rev.wrapping_add(1);
                    let ans = render_rune_section(&mut rt, &job, rev);
                    ACTIVE_RUNE_SECTION.with(|cell| *cell.borrow_mut() = None);
                    complete_section(&job.job_id, job.idx, ans);
                }
            });
        tx
    })
}

fn dispatch_rune_section(job: RuneSectionJob) {
    let job_id = job.job_id.clone();
    let idx = job.idx;
    let sec = job.section.clone();
    let bind_status = job.resolved_bind_status;
    let mut errors = job.static_errors.clone();

    if rune_section_worker_tx().send(job).is_err() {
        errors.push("Deck offscreen render worker unavailable".into());
        complete_section(
            &job_id,
            idx,
            DeckRenderSectionAnswer {
                bind_status,
                errors: Some(errors),
                height: sec.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
                kind: sec.kind,
                png_base64: None,
                section_id: sec.section_id,
                title: sec.title,
            },
        );
    }
}

fn deck_section_rune_view(s: &State, cx: &mut Cx<State>) -> El {
    crate::ui::configure_cx(cx);
    let t = tok(cx);

    let Some(active) = ACTIVE_RUNE_SECTION.with(|cell| cell.borrow().clone()) else {
        return col().key(CAPTURE_KEY).w_full().min_w(0.0).fill(t.bg_page);
    };

    let key = format!("snap:deck:sec:{}", active.rev);
    let inner = match active.kind {
        SectionKind::JsonRender => {
            let ctx = surface::FenceCtx {
                streaming: false,
                session_id: String::new(),
                bare: true,
                deck: None,
            };
            surface::view_json_render_fence_with_ctx(s, cx, &key, &active.source, &ctx)
        }
        SectionKind::Openui => {
            surface::openui::view_openui_fence(s, cx, &key, &active.source, false, "")
        }
        SectionKind::Note => {
            let kit = theme_kit::kit(cx);
            col()
                .key(key)
                .w_full()
                .min_w(0.0)
                .child(rune_kit::Markdown::new(active.source).build(&kit))
        }
        SectionKind::Html | SectionKind::Model3d => col().key(key).w_full().min_w(0.0),
    };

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

fn render_rune_section(
    rt: &mut Runtime<State>,
    job: &RuneSectionJob,
    rev: u64,
) -> DeckRenderSectionAnswer {
    let mut errors = job.static_errors.clone();

    ACTIVE_RUNE_SECTION.with(|cell| {
        *cell.borrow_mut() = Some(ActiveRuneSection {
            kind: job.section.kind,
            source: job.source.clone(),
            rev,
        });
    });

    let _snap_guard = SnapshotModeGuard::enter();
    rt.set_system_dark(job.dark);
    rt.update(|s, _tx| {
        s.ui.close_all();
        s.ui.set_highlighted_index("__deck_snap_rev", (rev & 0xffff_ffff) as usize);
    });

    let frame_w = job.width.clamp(240, MAX_FRAME) as f32;
    let max_h = job
        .section
        .height
        .map(|h| h.clamp(80, 2_000) as f32)
        .unwrap_or(MAX_VIEWPORT_H);

    rt.set_viewport((frame_w, max_h), 1.0);
    rt.frame(0.0);

    let Some(([_, _, measured_w, measured_h], _)) = rt.presented(CAPTURE_KEY) else {
        errors.push("Section subtree was not laid out".into());
        return DeckRenderSectionAnswer {
            bind_status: job.resolved_bind_status,
            errors: Some(errors),
            height: job.section.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
            kind: job.section.kind,
            png_base64: None,
            section_id: job.section.section_id.clone(),
            title: job.section.title.clone(),
        };
    };

    if measured_w <= 1.0 || measured_h <= 1.0 {
        errors.push("Section produced empty bounds".into());
        return DeckRenderSectionAnswer {
            bind_status: job.resolved_bind_status,
            errors: Some(errors),
            height: job.section.height.unwrap_or(DEFAULT_SECTION_HEIGHT),
            kind: job.section.kind,
            png_base64: None,
            section_id: job.section.section_id.clone(),
            title: job.section.title.clone(),
        };
    }

    let bg = if job.dark {
        theme::dark().bg_page
    } else {
        theme::light().bg_page
    };
    let clamped_h = measured_h.min(max_h);
    let capture_vh = (clamped_h.ceil() + 64.0).clamp(128.0, MAX_VIEWPORT_H);
    let mut last_err = String::from("Section snapshot exceeded size limits at all scales");

    for scale in scale_ladder(2) {
        if job.cancelled.load(Ordering::Acquire) {
            errors.push("Section render cancelled".into());
            return DeckRenderSectionAnswer {
                bind_status: job.resolved_bind_status,
                errors: Some(errors),
                height: clamped_h.round().max(1.0) as u32,
                kind: job.section.kind,
                png_base64: None,
                section_id: job.section.section_id.clone(),
                title: job.section.title.clone(),
            };
        }

        let est_w = (measured_w * scale).ceil() as u32;
        let est_h = (clamped_h * scale).ceil() as u32;
        if est_w > MAX_SIDE || est_h > MAX_SIDE {
            last_err = format!("Estimated size {est_w}x{est_h} exceeds {MAX_SIDE}px limit");
            continue;
        }

        rt.set_viewport((frame_w, capture_vh), scale);
        rt.frame(0.0);

        match rt.capture_subtree_pixels(CAPTURE_KEY) {
            Ok(pixels) => match pixels.to_rgba() {
                Some((w, h, mut rgba)) => {
                    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
                        last_err = format!("Captured size {w}x{h} exceeds {MAX_SIDE}px limit");
                        continue;
                    }
                    composite_rgba_over(&mut rgba, bg);
                    match rune::encode_png_rgba8(w, h, &rgba) {
                        Ok(png) if png.len() <= MAX_PNG_BYTES => {
                            let css_h = ((h as f32) / scale).round().max(1.0) as u32;
                            return DeckRenderSectionAnswer {
                                bind_status: job.resolved_bind_status,
                                errors: (!errors.is_empty()).then_some(errors),
                                height: css_h,
                                kind: job.section.kind,
                                png_base64: Some(b64_encode(&png)),
                                section_id: job.section.section_id.clone(),
                                title: job.section.title.clone(),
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
                    last_err = "Captured subtree produced empty RGBA buffer".into();
                }
            },
            Err(err) => {
                last_err = format!("Subtree capture failed: {err}");
            }
        }
    }

    errors.push(last_err);
    DeckRenderSectionAnswer {
        bind_status: job.resolved_bind_status,
        errors: Some(errors),
        height: clamped_h.round().max(1.0) as u32,
        kind: job.section.kind,
        png_base64: None,
        section_id: job.section.section_id.clone(),
        title: job.section.title.clone(),
    }
}
