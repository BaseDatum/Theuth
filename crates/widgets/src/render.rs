//! Offscreen widget PNG preview rendering (`widget_preview`, T-820).
//!
//! Mirrors [`decks::render`] and [`artifact::preview`]: publishes [`WidgetRenderRequested`],
//! waits for a connected desktop/web renderer to answer via `answer_widget_render`, saves the
//! decoded PNG to `<data_dir>/artifacts/widget-previews/<sha256>.png`, and publishes
//! [`WidgetRenderResolved`] on completion, timeout, or drop.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use base64::Engine as _;
use runtime::{Runtime, SessionId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

pub use artifact::preview::{Appearance, Client};

use crate::model::{WidgetFamily, WidgetSnapshot};

/// Maximum accepted PNG byte size (2 MiB).
pub const MAX_PNG_BYTES: usize = 2 * 1024 * 1024;
/// Longest base64 string that can decode to [`MAX_PNG_BYTES`].
const MAX_PNG_BASE64: usize = MAX_PNG_BYTES.div_ceil(3) * 4 + 64;
/// Maximum error lines retained per render.
pub const MAX_RENDER_ERRORS: usize = 20;

/// Wait before declaring `"no renderer connected"` if no `Started` reply arrives.
const NO_RENDERER: Duration = Duration::from_secs(2);
/// Overall deadline once `Started` arrives.
const TOTAL: Duration = Duration::from_secs(15);

/// Error message returned when no desktop/web renderer stream is attached.
pub const NO_RENDERER_MSG: &str =
    "widget_preview: no renderer connected — open the theuth desktop or web app";

/// Correlates a [`WidgetRenderRequested`] event with its [`WidgetRenderAnswer`] replies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct WidgetRenderId(pub uuid::Uuid);

/// Wire event: an agent `widget_preview` call wants a widget rendered offscreen to PNG.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct WidgetRenderRequested {
    pub id: WidgetRenderId,
    pub session: SessionId,
    pub widget_id: String,
    pub name: String,
    pub family: WidgetFamily,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance: Option<Appearance>,
    pub snapshot: WidgetSnapshot,
}

impl wire::WireEvent for WidgetRenderRequested {
    const TOPIC: &'static str = "widgets.render-requested";
    const EXPOSURE: wire::Exposure = wire::Exposure::Internal;
}

/// Wire event: a `widget_preview` request completed or timed out; tear down offscreen mounts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct WidgetRenderResolved {
    pub id: WidgetRenderId,
}

impl wire::WireEvent for WidgetRenderResolved {
    const TOPIC: &'static str = "widgets.render-resolved";
    const EXPOSURE: wire::Exposure = wire::Exposure::Internal;
}

/// A client's answer to [`WidgetRenderRequested`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WidgetRenderAnswer {
    /// Extends the timeout from 2 s to 15 s.
    Started { client: Client },
    /// Finished rendering; first terminal answer wins.
    Done {
        width: u32,
        height: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        png_base64: Option<String>,
        #[serde(default)]
        errors: Vec<String>,
        client: Client,
    },
    /// Client could not render the widget.
    Failed { reason: String },
}

/// Structured result payload returned by `widget_preview`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WidgetPreviewResult {
    pub widget_id: String,
    pub name: String,
    pub rev: u64,
    pub family: WidgetFamily,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<Client>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_path: Option<String>,
    #[serde(default)]
    pub errors: Vec<String>,
    pub snapshot: WidgetSnapshot,
}

static PENDING: LazyLock<
    Mutex<HashMap<WidgetRenderId, mpsc::UnboundedSender<WidgetRenderAnswer>>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Whether render request `id` is currently waiting on this engine.
#[must_use]
pub fn pending_here(id: WidgetRenderId) -> bool {
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&id)
}

/// Deliver a client's answer. Returns `true` if `id` was pending.
pub fn answer(id: WidgetRenderId, ans: WidgetRenderAnswer) -> bool {
    let mut map = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let terminal = !matches!(ans, WidgetRenderAnswer::Started { .. });
    let Some(tx) = map.get(&id) else {
        return false;
    };
    let delivered = tx.send(ans).is_ok();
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

#[cfg(test)]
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
        width: u32,
        height: u32,
        png_base64: Option<String>,
        errors: Vec<String>,
        client: Client,
    },
    NoRenderer,
    Failed(String),
    TimedOut,
    Cancelled,
}

struct Unresolved {
    rt: Option<Runtime>,
    id: WidgetRenderId,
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
            .tell(Publish(WidgetRenderResolved { id: self.id }))
            .try_send();
    }
}

/// Parameters for one offscreen widget preview render request.
#[derive(Clone, Debug)]
pub struct RenderRequest {
    pub session: SessionId,
    pub widget_id: String,
    pub name: String,
    pub family: WidgetFamily,
    pub appearance: Option<Appearance>,
    pub snapshot: WidgetSnapshot,
}

/// Run one offscreen `widget_preview` round trip against a connected desktop/web client.
pub async fn render(rt: &Runtime, req: RenderRequest) -> Outcome {
    if !renderer_connected(rt) {
        return Outcome::NoRenderer;
    }
    render_with_timeouts(rt, req, NO_RENDERER, TOTAL).await
}

/// Inner round trip with configurable timeouts (used directly by tests).
pub async fn render_with_timeouts(
    rt: &Runtime,
    req: RenderRequest,
    no_renderer_timeout: Duration,
    total_timeout: Duration,
) -> Outcome {
    let id = WidgetRenderId(uuid::Uuid::now_v7());
    let (tx, mut rx) = mpsc::unbounded_channel();
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, tx);

    let mut guard = Unresolved {
        rt: Some(rt.clone()),
        id,
    };

    rt.publish(WidgetRenderRequested {
        id,
        session: req.session,
        widget_id: req.widget_id,
        name: req.name,
        family: req.family,
        appearance: req.appearance,
        snapshot: req.snapshot,
    })
    .await;

    let started = tokio::time::Instant::now();
    let mut deadline = started + no_renderer_timeout;
    let mut got_started = false;
    let out = loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(WidgetRenderAnswer::Started { .. })) => {
                got_started = true;
                deadline = started + total_timeout;
            }
            Ok(Some(WidgetRenderAnswer::Done {
                width,
                height,
                png_base64,
                mut errors,
                client,
            })) => {
                errors.truncate(MAX_RENDER_ERRORS);
                break Outcome::Done {
                    width,
                    height,
                    png_base64,
                    errors,
                    client,
                };
            }
            Ok(Some(WidgetRenderAnswer::Failed { reason })) => break Outcome::Failed(reason),
            Ok(None) => break Outcome::Cancelled,
            Err(_) if !got_started => break Outcome::NoRenderer,
            Err(_) => break Outcome::TimedOut,
        }
    };

    guard.rt = None;
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    rt.publish(WidgetRenderResolved { id }).await;
    out
}

/// Decode and validate a base64 PNG string and save it content-addressed under
/// `<data_dir>/artifacts/widget-previews/<sha256>.png`.
pub async fn save_preview_png(data_dir: &Path, png_base64: &str) -> Result<PathBuf, String> {
    if png_base64.len() > MAX_PNG_BASE64 {
        return Err(format!(
            "preview PNG exceeds maximum size ({MAX_PNG_BYTES} bytes)"
        ));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(png_base64.trim())
        .map_err(|e| format!("invalid preview PNG base64: {e}"))?;
    if bytes.len() > MAX_PNG_BYTES {
        return Err(format!(
            "decoded preview PNG ({} bytes) exceeds maximum ({MAX_PNG_BYTES} bytes)",
            bytes.len()
        ));
    }
    if bytes.len() < 8 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("decoded preview bytes are not a valid PNG".into());
    }
    let hash = hex::encode(Sha256::digest(&bytes));
    let dir = data_dir.join("artifacts").join("widget-previews");
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("create widget-previews dir: {e}"))?;
    let path = dir.join(format!("{hash}.png"));
    if !path.exists() {
        tokio::fs::write(&path, &bytes)
            .await
            .map_err(|e| format!("write preview PNG: {e}"))?;
    }
    Ok(path)
}
