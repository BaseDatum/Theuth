//! Offscreen Deck rendering (`deck_render`, design doc 229): lets an agent SEE a live Deck
//! (per-section PNG screenshots + render/console errors + bind status + rendered height +
//! deck-level `runtime_summary`) without borrowing or disturbing the user's screen.
//!
//! Mirrors [`artifact::preview`] (`page_preview`): publish [`DeckRenderRequested`], wait for
//! client answers through [`answer`] (RPC `answer_deck_render`), and publish [`DeckRenderResolved`]
//! on completion, timeout, or drop. Fails fast with `"no renderer connected"` when no desktop/web
//! client stream is attached.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use base64::Engine as _;
use document::deck::{DeckSection, SectionKind};
use runtime::{Runtime, SessionId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;
use tools::ToolOutput;

pub use artifact::preview::{Appearance, Client};

use crate::model::{BindStatus, DeckDetail, DeckRuntimeStatus, RuntimeSummary, ScriptRevision};

/// Maximum sections rendered in a single `deck_render` call.
pub const MAX_SECTIONS: usize = 12;
/// Default offscreen render width in CSS px.
pub const DEFAULT_WIDTH: u32 = 960;
/// Allowed offscreen render widths in CSS px.
pub const WIDTH: std::ops::RangeInclusive<u32> = 240..=1600;
/// Largest raw PNG accepted per section (4 MiB, matching `fence_snapshot`).
pub const MAX_PNG_BYTES: usize = 4 * 1024 * 1024;
/// Longest base64 string that can decode to [`MAX_PNG_BYTES`].
const MAX_PNG_BASE64: usize = MAX_PNG_BYTES.div_ceil(3) * 4 + 64;
/// Maximum errors retained per section.
pub const MAX_SECTION_ERRORS: usize = 20;
/// Maximum chars retained per error line.
pub const MAX_ERROR_CHARS: usize = 500;

/// No `Started` within this → "no renderer connected" (mirrors `page_preview`).
const NO_RENDERER: Duration = Duration::from_secs(2);
/// A `Started` extends the wait to this, measured from the request.
const TOTAL: Duration = Duration::from_secs(20);

/// Error message returned when no desktop/web renderer is connected.
pub const NO_RENDERER_MSG: &str =
    "deck_render: no renderer connected — open the theuth desktop or web app";

/// Correlates a [`DeckRenderRequested`] event with its [`DeckRenderAnswer`] replies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct DeckRenderId(pub uuid::Uuid);

/// One Deck section payload sent to the connected client for offscreen rendering.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeckRenderSectionInput {
    pub section_id: String,
    pub alias: String,
    pub title: String,
    pub kind: SectionKind,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    pub bind_status: BindStatus,
}

/// Wire event: an agent `deck_render` tool call wants a Deck's sections rendered offscreen.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct DeckRenderRequested {
    /// Request correlation ID to pass back in `answer_deck_render`.
    pub id: DeckRenderId,
    /// Owning agent session (used for mesh forwarding of `answer_deck_render`).
    pub session: SessionId,
    /// Deck identifier.
    pub deck_id: String,
    /// Deck title.
    pub title: String,
    /// Offscreen container width in CSS px (`240..=1600`, default `960`).
    pub width: u32,
    /// Requested appearance (`dark` / `light`); `None` uses the client's current appearance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance: Option<Appearance>,
    /// Last-good frame payload (`live_frame.data` if present, else `last_snapshot.data`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<Value>,
    /// Timestamp of the latest frame/snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_frame_at: Option<String>,
    /// Deck runtime status for OpenUI `$deck_status` and HTML `window.theuthDeck.status`.
    pub runtime: DeckRuntimeStatus,
    /// Approved active script revision (for OpenUI static analysis / declared actions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_script: Option<ScriptRevision>,
    /// Ordered sections to render (already filtered and capped at [`MAX_SECTIONS`]).
    pub sections: Vec<DeckRenderSectionInput>,
}

impl wire::WireEvent for DeckRenderRequested {
    const TOPIC: &'static str = "decks.render-requested";
    /// Engine-to-shell request, not an external world event.
    const EXPOSURE: wire::Exposure = wire::Exposure::Internal;
}

/// Wire event: a `deck_render` request completed or timed out; late clients tear down offscreen mounts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct DeckRenderResolved {
    pub id: DeckRenderId,
}

impl wire::WireEvent for DeckRenderResolved {
    const TOPIC: &'static str = "decks.render-resolved";
    /// Engine-to-shell resolution, not an external world event.
    const EXPOSURE: wire::Exposure = wire::Exposure::Internal;
}

/// Per-section result returned by the connected client renderer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeckRenderSectionAnswer {
    pub section_id: String,
    pub title: String,
    pub kind: SectionKind,
    /// Rendered section height in CSS px.
    pub height: u32,
    /// Standard base64 PNG (no `data:` prefix), or `None` if capture was unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png_base64: Option<String>,
    /// Render/console/validation errors observed while mounting and settling this section.
    #[serde(default)]
    pub errors: Vec<String>,
    /// Section bind status.
    pub bind_status: BindStatus,
}

/// A client's answer to [`DeckRenderRequested`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeckRenderAnswer {
    /// "I am rendering this Deck": extends the deadline to 20 s.
    Started { client: Client },
    /// Finished rendering all requested sections; first terminal answer wins.
    Done {
        sections: Vec<DeckRenderSectionAnswer>,
        client: Client,
    },
    /// Client could not render the Deck.
    Failed { reason: String },
}

/// Structured per-section entry returned in `ToolOutput.structured` (without inline base64 PNG).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeckRenderSectionReport {
    pub section_id: String,
    pub title: String,
    pub kind: SectionKind,
    pub height: u32,
    pub bind_status: BindStatus,
    pub errors: Vec<String>,
    /// 1-based index into attached tool result images (`ToolOutput.files`), when a PNG was captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_index: Option<usize>,
    /// Saved content-addressed image path for this section, when a PNG was captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_path: Option<String>,
}

/// Structured result payload for `deck_render`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeckRenderToolResult {
    pub deck_id: String,
    pub title: String,
    pub width: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<Client>,
    pub truncated: bool,
    pub total_sections: usize,
    pub runtime_summary: RuntimeSummary,
    pub sections: Vec<DeckRenderSectionReport>,
}

/// Waiting round trips: where each request's answers go.
static PENDING: LazyLock<Mutex<HashMap<DeckRenderId, mpsc::UnboundedSender<DeckRenderAnswer>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Whether render request `id` is currently waiting on this engine.
#[must_use]
pub fn pending_here(id: DeckRenderId) -> bool {
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&id)
}

/// Deliver a client's answer. Returns `true` if `id` was pending.
/// `Started` leaves the request pending; the first `Done`/`Failed` resolves and removes it.
pub fn answer(id: DeckRenderId, answer: DeckRenderAnswer) -> bool {
    let mut map = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let terminal = !matches!(answer, DeckRenderAnswer::Started { .. });
    let Some(tx) = map.get(&id) else {
        return false;
    };
    let delivered = tx.send(answer).is_ok();
    if terminal {
        map.remove(&id);
    }
    delivered
}

/// Whether an external renderer stream is connected to this engine.
pub fn renderer_connected(rt: &Runtime) -> bool {
    #[cfg(test)]
    {
        match TEST_FEED_OVERRIDE.load(std::sync::atomic::Ordering::SeqCst) {
            0 => return false,
            1 => return true,
            _ => {}
        }
    }
    use wire::RuntimeWire as _;
    artifact::preview::feed_live() || rt.wire_external_stream_count() > 0
}

#[cfg(test)]
static TEST_FEED_OVERRIDE: std::sync::atomic::AtomicI8 = std::sync::atomic::AtomicI8::new(-1);

#[cfg(all(test, feature = "inproc-monty"))]
pub(crate) fn set_test_feed_override(state: Option<bool>) {
    let val = match state {
        None => -1,
        Some(false) => 0,
        Some(true) => 1,
    };
    TEST_FEED_OVERRIDE.store(val, std::sync::atomic::Ordering::SeqCst);
}

/// How one [`render`] round trip ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done {
        sections: Vec<DeckRenderSectionAnswer>,
        client: Client,
    },
    NoRenderer,
    Failed(String),
    TimedOut,
    Cancelled,
}

/// Drop guard ensuring a cancelled/panicked [`render`] always removes its `PENDING` entry and
/// publishes [`DeckRenderResolved`].
struct Unresolved {
    rt: Option<Runtime>,
    id: DeckRenderId,
}

impl Drop for Unresolved {
    fn drop(&mut self) {
        use runtime::kameo_actors::message_bus::Publish;
        let Some(rt) = self.rt.take() else { return };
        PENDING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
        let _ = rt
            .bus
            .tell(Publish(DeckRenderResolved { id: self.id }))
            .try_send();
    }
}

/// Parameters needed to initiate one offscreen Deck render request.
#[derive(Clone, Debug)]
pub struct RenderRequest {
    pub session: SessionId,
    pub deck_id: String,
    pub title: String,
    pub width: u32,
    pub appearance: Option<Appearance>,
    pub frame: Option<Value>,
    pub last_frame_at: Option<String>,
    pub runtime: DeckRuntimeStatus,
    pub active_script: Option<ScriptRevision>,
    pub sections: Vec<DeckRenderSectionInput>,
}

/// Execute one `deck_render` round trip against a connected desktop/web client.
pub async fn render(rt: &Runtime, req: RenderRequest) -> Outcome {
    if !renderer_connected(rt) {
        return Outcome::NoRenderer;
    }
    render_with_timeouts(rt, req, NO_RENDERER, TOTAL).await
}

/// Inner round trip with configurable timeouts (used directly by unit tests).
pub async fn render_with_timeouts(
    rt: &Runtime,
    req: RenderRequest,
    no_renderer_timeout: Duration,
    total_timeout: Duration,
) -> Outcome {
    let id = DeckRenderId(uuid::Uuid::now_v7());
    let (tx, mut rx) = mpsc::unbounded_channel();
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, tx);

    let mut guard = Unresolved {
        rt: Some(rt.clone()),
        id,
    };

    rt.publish(DeckRenderRequested {
        id,
        session: req.session,
        deck_id: req.deck_id,
        title: req.title,
        width: req.width,
        appearance: req.appearance,
        frame: req.frame,
        last_frame_at: req.last_frame_at,
        runtime: req.runtime,
        active_script: req.active_script,
        sections: req.sections,
    })
    .await;

    let started = tokio::time::Instant::now();
    let mut deadline = started + no_renderer_timeout;
    let mut got_started = false;
    let out = loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(DeckRenderAnswer::Started { .. })) => {
                got_started = true;
                deadline = started + total_timeout;
            }
            Ok(Some(DeckRenderAnswer::Done { sections, client })) => {
                break Outcome::Done { sections, client };
            }
            Ok(Some(DeckRenderAnswer::Failed { reason })) => break Outcome::Failed(reason),
            Ok(None) => break Outcome::Cancelled,
            Err(_) if !got_started => break Outcome::NoRenderer,
            Err(_) => break Outcome::TimedOut,
        }
    };

    // Normal completion path: disarm drop guard and explicitly clean up + publish Resolved.
    guard.rt = None;
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    rt.publish(DeckRenderResolved { id }).await;
    out
}

/// Select sections to render from a [`DeckDetail`], honoring optional `section_id` (matches id or alias)
/// and enforcing the [`MAX_SECTIONS`] cap.
///
/// Returns `(selected_inputs, total_matching_sections)` or an error message if `section_id` was not found.
pub fn select_sections(
    detail: &DeckDetail,
    section_id: Option<&str>,
) -> Result<(Vec<DeckRenderSectionInput>, usize), String> {
    let bind_by_id: HashMap<&str, BindStatus> = detail
        .bind_report
        .iter()
        .map(|b| (b.section_id.as_str(), b.status))
        .collect();

    let matching: Vec<&DeckSection> = match section_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(target) => {
            let found: Vec<&DeckSection> = detail
                .doc
                .sections
                .iter()
                .filter(|s| s.id == target || s.alias == target)
                .collect();
            if found.is_empty() {
                return Err(format!(
                    "deck_render: section {:?} not found in deck {}",
                    target, detail.doc.doc_id
                ));
            }
            found
        }
        None => detail.doc.sections.iter().collect(),
    };

    let total = matching.len();
    let inputs = matching
        .into_iter()
        .take(MAX_SECTIONS)
        .map(|s| DeckRenderSectionInput {
            section_id: s.id.clone(),
            alias: s.alias.clone(),
            title: s.title.clone(),
            kind: s.kind,
            content: s.content.clone(),
            data_key: s.data_key.clone(),
            height: s.height,
            bind_status: bind_by_id
                .get(s.id.as_str())
                .copied()
                .unwrap_or(BindStatus::Static),
        })
        .collect();

    Ok((inputs, total))
}

/// Select the Deck's newest frame payload by `(run_epoch, seq)` across `live_frame` and `last_snapshot`.
pub fn latest_frame(detail: &DeckDetail) -> Option<Value> {
    match (&detail.live_frame, &detail.last_snapshot) {
        (Some(f), Some(s)) => {
            if (f.run_epoch, f.seq) >= (s.run_epoch, s.seq) {
                Some(f.data.clone())
            } else {
                Some(s.data.clone())
            }
        }
        (Some(f), None) => Some(f.data.clone()),
        (None, Some(s)) => Some(s.data.clone()),
        (None, None) => None,
    }
}

fn sanitize_error(raw: &str) -> String {
    let redacted = tools::secrets::redact(raw);
    let trimmed = redacted.trim();
    if trimmed.chars().count() <= MAX_ERROR_CHARS {
        trimmed.to_owned()
    } else {
        let mut s: String = trimmed.chars().take(MAX_ERROR_CHARS).collect();
        s.push('…');
        s
    }
}

fn save_section_png(b64: &str, dir: &Path) -> Result<PathBuf, String> {
    let trimmed = b64.trim();
    let payload = trimmed
        .strip_prefix("data:image/png;base64,")
        .unwrap_or(trimmed);
    if payload.is_empty() {
        return Err("empty PNG payload".into());
    }
    if payload.len() > MAX_PNG_BASE64 {
        return Err(format!(
            "PNG base64 exceeds {} MiB limit",
            MAX_PNG_BYTES >> 20
        ));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .map_err(|e| format!("invalid base64 PNG: {e}"))?;
    if bytes.len() > MAX_PNG_BYTES {
        return Err(format!("PNG exceeds {} MiB limit", MAX_PNG_BYTES >> 20));
    }
    let fitted = tools::images::fit(&bytes, tools::images::MAX_EDGE)?;
    tools::images::save_fitted(&fitted, dir).map_err(|e| format!("failed to save PNG: {e}"))
}

/// Shape the final [`ToolOutput`] (attaching every valid section PNG to `ToolOutput.files`)
/// from a Deck detail and the client's rendered section answers.
pub fn build_tool_output(
    detail: &DeckDetail,
    requested: &[DeckRenderSectionInput],
    total_matching_sections: usize,
    width: u32,
    client: Option<Client>,
    rendered: Vec<DeckRenderSectionAnswer>,
    image_dir: &Path,
) -> ToolOutput {
    let server_bind_by_id: HashMap<&str, BindStatus> = requested
        .iter()
        .map(|s| (s.section_id.as_str(), s.bind_status))
        .collect();

    let mut files: Vec<PathBuf> = Vec::new();
    let mut reports: Vec<DeckRenderSectionReport> = Vec::with_capacity(rendered.len());
    let mut total_errors = 0usize;

    for sec in rendered.into_iter().take(MAX_SECTIONS) {
        let mut errors: Vec<String> = sec
            .errors
            .into_iter()
            .filter(|e| !e.trim().is_empty())
            .take(MAX_SECTION_ERRORS)
            .map(|e| sanitize_error(&e))
            .collect();

        let (image_index, image_path) = match sec.png_base64.as_deref() {
            Some(b64) if !b64.trim().is_empty() => match save_section_png(b64, image_dir) {
                Ok(path) => {
                    let shown = path.display().to_string();
                    files.push(path);
                    (Some(files.len()), Some(shown))
                }
                Err(err) => {
                    if errors.len() < MAX_SECTION_ERRORS {
                        errors.push(sanitize_error(&format!("screenshot error: {err}")));
                    }
                    (None, None)
                }
            },
            _ => (None, None),
        };

        total_errors += errors.len();
        let bind_status = server_bind_by_id
            .get(sec.section_id.as_str())
            .copied()
            .unwrap_or(sec.bind_status);

        reports.push(DeckRenderSectionReport {
            section_id: sec.section_id,
            title: sec.title,
            kind: sec.kind,
            height: sec.height,
            bind_status,
            errors,
            image_index,
            image_path,
        });
    }

    let truncated = total_matching_sections > MAX_SECTIONS;
    let client_label = client.map(Client::as_str).unwrap_or("none");

    let mut content = format!(
        "Rendered Deck {:?} ({}) at {width} px via {client_label}: {} section(s), {} image(s), {} error(s).",
        detail.doc.title,
        detail.doc.doc_id,
        reports.len(),
        files.len(),
        total_errors,
    );
    if truncated {
        let _ = write!(
            content,
            " Capped at {MAX_SECTIONS} of {total_matching_sections} active sections (pass section_id to render others)."
        );
    }
    let rs = &detail.runtime_summary;
    let _ = write!(
        content,
        "\nRuntime: state={:?}, interval_secs={:?}, cron={:?}, last_frame_at={:?}",
        rs.state, rs.interval_secs, rs.cron, rs.last_frame_at
    );
    if let Some(err) = &rs.last_error {
        let _ = write!(content, ", last_error={:?}", err.message);
    }

    for r in &reports {
        let img = match r.image_index {
            Some(i) => format!("image #{i}"),
            None => "no image".into(),
        };
        let _ = write!(
            content,
            "\n- {} {:?} ({:?}, {}px, bind={:?}, {}): {}",
            r.section_id,
            r.title,
            r.kind,
            r.height,
            r.bind_status,
            img,
            if r.errors.is_empty() {
                "ok".to_owned()
            } else {
                format!("{} error(s)", r.errors.len())
            }
        );
        for e in &r.errors {
            let _ = write!(content, "\n  - error: {e}");
        }
    }

    let result = DeckRenderToolResult {
        deck_id: detail.doc.doc_id.clone(),
        title: detail.doc.title.clone(),
        width,
        client,
        truncated,
        total_sections: total_matching_sections,
        runtime_summary: detail.runtime_summary.clone(),
        sections: reports,
    };

    ToolOutput {
        content,
        is_error: false,
        structured: serde_json::to_value(&result).ok(),
        files,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use document::deck::{DeckDocSnapshot, DeckScriptRef};
    use kameo::actor::Spawn;
    use kameo::message::{Context, Message};
    use serde_json::json;

    use crate::model::{
        DeckRuntimeStatus, DeckTrustState, LastErrorInfo, RuntimeState, RuntimeSummaryState,
        SectionBindReport,
    };

    /// Minimal valid 1x1 red PNG bytes (70 bytes).
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    fn tiny_png_b64() -> String {
        base64::engine::general_purpose::STANDARD.encode(TINY_PNG)
    }

    fn make_section(id: &str, alias: &str, kind: SectionKind, title: &str) -> DeckSection {
        DeckSection {
            id: id.into(),
            alias: alias.into(),
            kind,
            title: title.into(),
            content: "{}".into(),
            col_span: 12,
            height: None,
            data_key: None,
            archived: false,
            rev: 1,
            rank: 1.0,
            created_at: 0,
            created_by: "owner".into(),
            updated_at: 0,
            updated_by: "owner".into(),
        }
    }

    fn sample_detail(
        sections: Vec<DeckSection>,
        bind_report: Vec<SectionBindReport>,
    ) -> DeckDetail {
        let deck_id = "deck-test-1".to_owned();
        DeckDetail {
            doc: DeckDocSnapshot {
                doc_id: deck_id.clone(),
                title: "Ops Pulse".into(),
                description: String::new(),
                layout: "grid".into(),
                columns: 12,
                focus: None,
                script_ref: DeckScriptRef::default(),
                sections,
                archived_sections: vec![],
            },
            runtime: DeckRuntimeStatus {
                deck_id,
                session_id: SessionId::new(),
                state: RuntimeState::Streaming,
                run_epoch: 1,
                active_rev: Some(1),
                pending_rev: None,
                stale: false,
                last_ok_snapshot_id: Some("snap-1".into()),
                last_ok_at: Some("2026-11-30T11:00:00Z".into()),
                last_error: None,
                last_error_at: None,
                consecutive_failures: 0,
                step_count: 3,
                checkout_alive: true,
                trusted: false,
                pending_approval: None,
                mesh: None,
            },
            runtime_summary: RuntimeSummary {
                state: RuntimeSummaryState::Live,
                interval_secs: Some(30),
                cron: None,
                next_run_at: Some("2026-11-30T11:00:30Z".into()),
                last_frame_at: Some("2026-11-30T11:00:00Z".into()),
                last_error: Some(LastErrorInfo {
                    message: "transient warning".into(),
                    at: "2026-11-30T10:59:00Z".into(),
                    line: Some(12),
                }),
            },
            bind_report,
            trust: DeckTrustState::default(),
            trust_audit: vec![],
            active_script: None,
            pending_script: None,
            last_snapshot: None,
            live_frame: None,
        }
    }

    #[derive(kameo::Actor)]
    struct CaptureReq(mpsc::UnboundedSender<DeckRenderRequested>);

    impl Message<DeckRenderRequested> for CaptureReq {
        type Reply = ();
        async fn handle(&mut self, m: DeckRenderRequested, _: &mut Context<Self, ()>) {
            let _ = self.0.send(m);
        }
    }

    #[derive(kameo::Actor)]
    struct CaptureResolved(mpsc::UnboundedSender<DeckRenderResolved>);

    impl Message<DeckRenderResolved> for CaptureResolved {
        type Reply = ();
        async fn handle(&mut self, m: DeckRenderResolved, _: &mut Context<Self, ()>) {
            let _ = self.0.send(m);
        }
    }

    #[test]
    fn answer_without_pending_id_returns_false() {
        assert!(!answer(
            DeckRenderId(uuid::Uuid::now_v7()),
            DeckRenderAnswer::Failed {
                reason: "nope".into()
            }
        ));
    }

    #[test]
    fn wire_shapes_serialize_as_expected() {
        let started = DeckRenderAnswer::Started {
            client: Client::Desktop,
        };
        assert_eq!(
            serde_json::to_value(&started).unwrap(),
            json!({"kind": "started", "client": "desktop"})
        );
        let done_json = json!({
            "kind": "done",
            "client": "web",
            "sections": [{
                "section_id": "sec-1",
                "title": "KPIs",
                "kind": "json_render",
                "height": 240,
                "png_base64": tiny_png_b64(),
                "errors": ["warn"],
                "bind_status": "bound"
            }]
        });
        let parsed: DeckRenderAnswer = serde_json::from_value(done_json).unwrap();
        assert!(matches!(
            parsed,
            DeckRenderAnswer::Done {
                client: Client::Web,
                ..
            }
        ));
        let resolved = DeckRenderResolved {
            id: DeckRenderId(uuid::Uuid::nil()),
        };
        assert_eq!(
            serde_json::to_value(&resolved).unwrap()["type"],
            "DeckRenderResolved"
        );
    }

    #[test]
    fn select_sections_filters_by_id_or_alias_and_caps_at_12() {
        let sections: Vec<DeckSection> = (1..=15)
            .map(|i| {
                make_section(
                    &format!("sec-{i}"),
                    &format!("s{i}"),
                    SectionKind::Note,
                    &format!("S{i}"),
                )
            })
            .collect();
        let binds: Vec<SectionBindReport> = sections
            .iter()
            .map(|s| SectionBindReport {
                section_id: s.id.clone(),
                title: s.title.clone(),
                kind: s.kind,
                bind: None,
                status: BindStatus::Bound,
                last_frame_at: None,
                detail: None,
                binds: vec![],
            })
            .collect();
        let detail = sample_detail(sections, binds);

        // Capped at MAX_SECTIONS (12)
        let (all, total) = select_sections(&detail, None).unwrap();
        assert_eq!(total, 15);
        assert_eq!(all.len(), MAX_SECTIONS);
        assert_eq!(all[0].section_id, "sec-1");
        assert_eq!(all[11].section_id, "sec-12");

        // Filter by id
        let (by_id, total_id) = select_sections(&detail, Some("sec-14")).unwrap();
        assert_eq!(total_id, 1);
        assert_eq!(by_id.len(), 1);
        assert_eq!(by_id[0].section_id, "sec-14");

        // Filter by alias
        let (by_alias, total_alias) = select_sections(&detail, Some("s15")).unwrap();
        assert_eq!(total_alias, 1);
        assert_eq!(by_alias[0].section_id, "sec-15");

        // Unknown section fails cleanly
        assert!(select_sections(&detail, Some("missing")).is_err());
    }

    #[tokio::test]
    async fn round_trip_started_extends_and_done_resolves() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), tmp.path().to_path_buf());
        let (req_tx, mut req_rx) = mpsc::unbounded_channel();
        let (res_tx, mut res_rx) = mpsc::unbounded_channel();
        let cap_req = CaptureReq::spawn(CaptureReq(req_tx));
        let cap_res = CaptureResolved::spawn(CaptureResolved(res_tx));
        rt.subscribe::<CaptureReq, DeckRenderRequested>(&cap_req)
            .await;
        rt.subscribe::<CaptureResolved, DeckRenderResolved>(&cap_res)
            .await;
        tokio::time::sleep(Duration::from_millis(15)).await;

        let detail = sample_detail(
            vec![make_section("sec-1", "s1", SectionKind::JsonRender, "KPIs")],
            vec![],
        );
        let (inputs, _) = select_sections(&detail, None).unwrap();
        let req = RenderRequest {
            session: SessionId::new(),
            deck_id: detail.doc.doc_id.clone(),
            title: detail.doc.title.clone(),
            width: DEFAULT_WIDTH,
            appearance: Some(Appearance::Dark),
            frame: Some(json!({"total": 42})),
            last_frame_at: Some("2026-11-30T11:00:00Z".into()),
            runtime: detail.runtime.clone(),
            active_script: None,
            sections: inputs,
        };

        let render_fut =
            render_with_timeouts(&rt, req, Duration::from_millis(150), Duration::from_secs(2));
        let reply_fut = async {
            let received = req_rx.recv().await.expect("requested event");
            assert!(pending_here(received.id));
            assert_eq!(received.width, DEFAULT_WIDTH);
            assert_eq!(received.sections.len(), 1);
            // Send Started to extend past the 150ms no_renderer window.
            assert!(answer(
                received.id,
                DeckRenderAnswer::Started {
                    client: Client::Desktop
                }
            ));
            assert!(pending_here(received.id));
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(answer(
                received.id,
                DeckRenderAnswer::Done {
                    client: Client::Desktop,
                    sections: vec![DeckRenderSectionAnswer {
                        section_id: "sec-1".into(),
                        title: "KPIs".into(),
                        kind: SectionKind::JsonRender,
                        height: 320,
                        png_base64: Some(tiny_png_b64()),
                        errors: vec![],
                        bind_status: BindStatus::Bound,
                    }],
                }
            ));
            // Duplicate terminal answer is rejected.
            assert!(!answer(
                received.id,
                DeckRenderAnswer::Failed {
                    reason: "late".into()
                }
            ));
            received.id
        };

        let (outcome, id) = tokio::join!(render_fut, reply_fut);
        match outcome {
            Outcome::Done { sections, client } => {
                assert_eq!(client, Client::Desktop);
                assert_eq!(sections.len(), 1);
                assert_eq!(sections[0].height, 320);
            }
            other => panic!("expected Done, got {other:?}"),
        }
        assert!(!pending_here(id));
        let resolved = tokio::time::timeout(Duration::from_secs(1), res_rx.recv())
            .await
            .expect("resolved within 1s")
            .expect("resolved event");
        assert_eq!(resolved.id, id);
    }

    #[tokio::test]
    async fn round_trip_no_started_returns_no_renderer() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), tmp.path().to_path_buf());
        let detail = sample_detail(vec![], vec![]);
        let req = RenderRequest {
            session: SessionId::new(),
            deck_id: detail.doc.doc_id.clone(),
            title: detail.doc.title.clone(),
            width: DEFAULT_WIDTH,
            appearance: None,
            frame: None,
            last_frame_at: None,
            runtime: detail.runtime.clone(),
            active_script: None,
            sections: vec![],
        };
        let out = render_with_timeouts(
            &rt,
            req,
            Duration::from_millis(50),
            Duration::from_millis(200),
        )
        .await;
        assert_eq!(out, Outcome::NoRenderer);
    }

    #[test]
    fn build_tool_output_attaches_png_images_and_shapes_errors_and_runtime_summary() {
        let tmp = tempfile::tempdir().unwrap();
        let img_dir = tmp.path().join("images");
        let sections = vec![
            make_section("sec-1", "s1", SectionKind::JsonRender, "KPIs"),
            make_section("sec-2", "s2", SectionKind::Html, "Custom Chart"),
        ];
        let binds = vec![
            SectionBindReport {
                section_id: "sec-1".into(),
                title: "KPIs".into(),
                kind: SectionKind::JsonRender,
                bind: Some("kpis".into()),
                status: BindStatus::Bound,
                last_frame_at: Some("2026-11-30T11:00:00Z".into()),
                detail: None,
                binds: vec![],
            },
            SectionBindReport {
                section_id: "sec-2".into(),
                title: "Custom Chart".into(),
                kind: SectionKind::Html,
                bind: Some("chart".into()),
                status: BindStatus::MissingKey,
                last_frame_at: None,
                detail: None,
                binds: vec![],
            },
        ];
        let detail = sample_detail(sections, binds);
        let (inputs, total) = select_sections(&detail, None).unwrap();

        let rendered = vec![
            DeckRenderSectionAnswer {
                section_id: "sec-1".into(),
                title: "KPIs".into(),
                kind: SectionKind::JsonRender,
                height: 280,
                png_base64: Some(tiny_png_b64()),
                errors: vec![],
                bind_status: BindStatus::Static, // server-authoritative Bound should win
            },
            DeckRenderSectionAnswer {
                section_id: "sec-2".into(),
                title: "Custom Chart".into(),
                kind: SectionKind::Html,
                height: 410,
                png_base64: Some("not-valid-base64!!!".into()),
                errors: vec!["ReferenceError: chartData is not defined".into()],
                bind_status: BindStatus::MissingKey,
            },
        ];

        let out = build_tool_output(
            &detail,
            &inputs,
            total,
            960,
            Some(Client::Desktop),
            rendered,
            &img_dir,
        );

        assert!(!out.is_error);
        // Only the valid PNG is attached as an image file.
        assert_eq!(out.files.len(), 1);
        assert!(out.files[0].exists());
        assert_eq!(
            out.files[0].extension().and_then(|e| e.to_str()),
            Some("png")
        );

        assert!(out.content.contains("Rendered Deck \"Ops Pulse\""));
        assert!(
            out.content
                .contains("960 px via desktop: 2 section(s), 1 image(s), 2 error(s)")
        );
        assert!(out.content.contains("Runtime: state=Live"));
        assert!(
            out.content
                .contains("ReferenceError: chartData is not defined")
        );
        assert!(out.content.contains("screenshot error:"));

        let structured = out.structured.expect("structured JSON");
        assert_eq!(structured["deck_id"], "deck-test-1");
        assert_eq!(structured["width"], 960);
        assert_eq!(structured["client"], "desktop");
        assert_eq!(structured["truncated"], false);
        assert_eq!(structured["runtime_summary"]["state"], "live");
        assert_eq!(structured["sections"][0]["bind_status"], "bound");
        assert_eq!(structured["sections"][0]["image_index"], 1);
        assert!(structured["sections"][0]["png_base64"].is_null());
        assert_eq!(structured["sections"][1]["bind_status"], "missing_key");
        assert!(structured["sections"][1]["image_index"].is_null());
        assert_eq!(
            structured["sections"][1]["errors"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn latest_frame_prefers_higher_run_epoch_and_seq_between_live_and_snapshot() {
        let mut detail = sample_detail(vec![], vec![]);
        detail.live_frame = Some(crate::model::LiveFrame {
            deck_id: "deck-test-1".into(),
            script_rev: 1,
            run_epoch: 1,
            seq: 9,
            data: json!({"stage": "writing"}),
            section: Some("page".into()),
            emitted_at: "2026-12-17T00:00:09Z".into(),
        });
        detail.last_snapshot = Some(crate::model::DeckSnapshot {
            snapshot_id: "snap-1".into(),
            deck_id: "deck-test-1".into(),
            script_rev: 1,
            run_epoch: 1,
            seq: 10,
            data: json!({"stage": "published"}),
            section: Some("page".into()),
            created_at: "2026-12-17T00:00:10Z".into(),
        });
        assert_eq!(latest_frame(&detail), Some(json!({"stage": "published"})));

        detail.live_frame.as_mut().unwrap().seq = 11;
        assert_eq!(latest_frame(&detail), Some(json!({"stage": "writing"})));
    }
}
