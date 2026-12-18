//! Agent control of live media cards (`media_control` runtime function, media-kit contract §2).
//!
//! Reuses the same engine-to-client request/response broker pattern as [`crate::layout`],
//! [`crate::preview`], and [`crate::webview`]:
//! 1. Publishes [`MediaControlRequested`] on wire topic `media:control` (`media:control@1`).
//! 2. Waits up to 10 s for the UI card to answer via RPC `media_control_reply` ([`reply`]).
//! 3. Publishes [`MediaControlResolved`] on `media:control-resolved` (`media:control-resolved@1`)
//!    on completion, timeout, or drop.
//! 4. On timeout or no connected client, returns error `"no client showing that card"`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use base64::Engine as _;
use runtime::{Runtime, SessionId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::media_notes;
use crate::store::Stores;

/// Maximum time to wait for a UI card to answer a `media:control` request (contract §2).
pub const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
/// Exact contract error string when no client answers within the timeout.
pub const NO_CLIENT_ERROR: &str = "no client showing that card";
/// Maximum decoded PNG snapshot size accepted from a UI card (8 MiB).
const MAX_SNAPSHOT_PNG_BYTES: usize = 8 * 1024 * 1024;

/// Supported action names for `media_control` (media-kit contract §2).
pub const VALID_ACTIONS: &[&str] = &[
    "play",
    "pause",
    "seek",
    "frame_step",
    "rate",
    "loop",
    "mute",
    "volume",
    "captions",
    "zoom",
    "region",
    "open",
    "compare",
    "snapshot",
    "state",
];

/// Correlation id linking a [`MediaControlRequested`] event to its [`MediaControlReply`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(transparent)]
pub struct MediaControlRequestId(pub String);

impl MediaControlRequestId {
    /// Generate a fresh unique request id.
    pub fn new() -> Self {
        Self(uuid::Uuid::now_v7().to_string())
    }
}

impl Default for MediaControlRequestId {
    fn default() -> Self {
        Self::new()
    }
}

/// Wire event emitted from Rust → UI on topic `media:control` (`media:control@1`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct MediaControlRequested {
    /// Correlation id echoed back in [`MediaControlReply::request_id`].
    pub request_id: MediaControlRequestId,
    /// Owning session of the calling tool.
    pub session: SessionId,
    /// Target artifact card id (`call_id` or content `id`).
    pub card: String,
    /// Action name (`play`, `pause`, `seek`, `frame_step`, `rate`, `loop`, `mute`,
    /// `volume`, `captions`, `zoom`, `region`, `open`, `compare`, `snapshot`, `state`).
    pub action: String,
    /// Action arguments JSON object.
    #[cfg_attr(feature = "ts", ts(type = "unknown"))]
    pub args: serde_json::Value,
}

impl wire::WireEvent for MediaControlRequested {
    const TOPIC: &'static str = "media:control";
    const EXPOSURE: wire::Exposure = wire::Exposure::Internal;
}

/// Wire event emitted when a [`MediaControlRequested`] completes, times out, or is dropped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct MediaControlResolved {
    /// Correlation id of the resolved request.
    pub request_id: MediaControlRequestId,
}

impl wire::WireEvent for MediaControlResolved {
    const TOPIC: &'static str = "media:control-resolved";
    const EXPOSURE: wire::Exposure = wire::Exposure::Internal;
}

/// Reply sent from UI → Rust (`media:reply` payload over RPC `media_control_reply`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MediaControlReply {
    /// Correlation id from [`MediaControlRequested::request_id`].
    pub request_id: MediaControlRequestId,
    /// `true` when the card executed the action; `false` when it failed.
    pub ok: bool,
    /// Optional structured result payload (e.g. state object or snapshot data/path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "unknown"))]
    pub result: Option<serde_json::Value>,
    /// Error message when `ok` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Outcome of one [`dispatch`] round trip.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// The UI card succeeded and returned an optional JSON result.
    Ok(serde_json::Value),
    /// The UI card reported an error.
    Error(String),
    /// No external client stream is connected.
    NoClient,
    /// No UI card replied within the timeout.
    TimedOut,
}

/// Pending `media:control` waiters on this engine.
static PENDING: LazyLock<
    Mutex<HashMap<MediaControlRequestId, oneshot::Sender<MediaControlReply>>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Whether `request_id` is currently waiting on this engine.
#[must_use]
pub fn pending_here(request_id: &MediaControlRequestId) -> bool {
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(request_id)
}

/// Deliver a UI card's [`MediaControlReply`] to a pending waiter.
///
/// Returns `true` if `request_id` was still pending and received the reply.
pub fn reply(answer: MediaControlReply) -> bool {
    let tx = PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&answer.request_id);
    let Some(tx) = tx else { return false };
    tx.send(answer).is_ok()
}

struct Unresolved {
    rt: Option<Runtime>,
    request_id: MediaControlRequestId,
}

impl Drop for Unresolved {
    fn drop(&mut self) {
        use runtime::kameo_actors::message_bus::Publish;
        let Some(rt) = self.rt.take() else { return };
        PENDING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.request_id);
        let _ = rt
            .bus
            .tell(Publish(MediaControlResolved {
                request_id: self.request_id.clone(),
            }))
            .try_send();
    }
}

/// Dispatch a `media:control` request to connected UI clients and wait up to 10 s.
pub async fn dispatch(
    rt: &Runtime,
    session: SessionId,
    card: String,
    action: String,
    args: serde_json::Value,
) -> Outcome {
    if !crate::preview::feed_live() {
        return Outcome::NoClient;
    }
    dispatch_with_timeout(rt, session, card, action, args, CONTROL_TIMEOUT).await
}

/// Dispatch with an explicit timeout (also used by unit tests).
pub async fn dispatch_with_timeout(
    rt: &Runtime,
    session: SessionId,
    card: String,
    action: String,
    args: serde_json::Value,
    timeout: Duration,
) -> Outcome {
    let request_id = MediaControlRequestId::new();
    let (tx, rx) = oneshot::channel();
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(request_id.clone(), tx);
    let mut guard = Unresolved {
        rt: Some(rt.clone()),
        request_id: request_id.clone(),
    };
    rt.publish(MediaControlRequested {
        request_id: request_id.clone(),
        session,
        card,
        action,
        args,
    })
    .await;
    let out = match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(rep)) if rep.ok => Outcome::Ok(rep.result.unwrap_or(serde_json::Value::Null)),
        Ok(Ok(rep)) => Outcome::Error(
            rep.error
                .unwrap_or_else(|| "media card rejected command".to_owned()),
        ),
        Ok(Err(_)) | Err(_) => Outcome::TimedOut,
    };
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&request_id);
    guard.rt = None;
    rt.publish(MediaControlResolved { request_id }).await;
    out
}

/// Arguments of `media_control(card, action, ...)`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct MediaControlArgs {
    /// Artifact card id (`call_id` or artifact `id`) of the shown media card.
    pub card: String,
    /// Action name: `play`, `pause`, `seek`, `frame_step`, `rate`, `loop`, `mute`, `volume`,
    /// `captions`, `zoom`, `region`, `open`, `compare`, `snapshot`, or `state`.
    pub action: String,
    /// Optional action argument dictionary (merged with top-level keyword arguments below).
    #[serde(default)]
    pub args: Option<serde_json::Map<String, serde_json::Value>>,
    /// Seek position in milliseconds (`seek`).
    #[serde(default)]
    pub ms: Option<u64>,
    /// Signed frame step count (`frame_step`, e.g. `1` or `-1`).
    #[serde(default)]
    pub n: Option<i32>,
    /// Playback rate multiplier (`rate`, e.g. `0.5`, `1.0`, `2.0`).
    #[serde(default)]
    pub x: Option<f64>,
    /// Loop or region start time in milliseconds (`loop`, `region`).
    #[serde(default)]
    pub a_ms: Option<u64>,
    /// Loop or region end time in milliseconds (`loop`, `region`).
    #[serde(default)]
    pub b_ms: Option<u64>,
    /// Turn loop or captions off (`loop`, `captions`).
    #[serde(default)]
    pub off: Option<bool>,
    /// Mute boolean (`mute`).
    #[serde(default)]
    pub muted: Option<bool>,
    /// Audio volume in `0.0..=1.0` (`volume`).
    #[serde(default)]
    pub volume: Option<f64>,
    /// Caption language code or `"off"` (`captions`).
    #[serde(default)]
    pub lang: Option<String>,
    /// Audio waveform zoom factor (`zoom`).
    #[serde(default)]
    pub factor: Option<f64>,
    /// Region marker label (`region`).
    #[serde(default)]
    pub label: Option<String>,
    /// 0-based gallery image index (`open`).
    #[serde(default)]
    pub index: Option<usize>,
    /// Before/after compare slider position in `0.0..=1.0` (`compare`).
    #[serde(default)]
    pub position: Option<f64>,
    /// Generic scalar value fallback (e.g. `value=True` for `mute` or `value=0.5` for `volume`).
    #[serde(default)]
    pub value: Option<serde_json::Value>,
}

/// Validate and normalize [`MediaControlArgs`] into `(action, args_json)`.
pub fn normalize_action(a: &MediaControlArgs) -> Result<(String, serde_json::Value), String> {
    let action = a.action.trim().to_ascii_lowercase();
    if !VALID_ACTIONS.contains(&action.as_str()) {
        return Err(format!(
            "unsupported action {:?} (expected one of: {})",
            a.action,
            VALID_ACTIONS.join(", ")
        ));
    }
    let mut map = a.args.clone().unwrap_or_default();
    if let Some(v) = a.ms {
        map.entry("ms".to_owned()).or_insert_with(|| v.into());
    }
    if let Some(v) = a.n {
        map.entry("n".to_owned()).or_insert_with(|| v.into());
    }
    if let Some(v) = a.x {
        map.entry("x".to_owned()).or_insert_with(|| v.into());
    }
    if let Some(v) = a.a_ms {
        map.entry("a_ms".to_owned()).or_insert_with(|| v.into());
    }
    if let Some(v) = a.b_ms {
        map.entry("b_ms".to_owned()).or_insert_with(|| v.into());
    }
    if let Some(v) = a.off {
        map.entry("off".to_owned()).or_insert_with(|| v.into());
    }
    if let Some(v) = a.muted {
        map.entry("muted".to_owned()).or_insert_with(|| v.into());
    }
    if let Some(v) = a.volume {
        map.entry("volume".to_owned()).or_insert_with(|| v.into());
    }
    if let Some(v) = &a.lang {
        map.entry("lang".to_owned())
            .or_insert_with(|| v.clone().into());
    }
    if let Some(v) = a.factor {
        map.entry("factor".to_owned()).or_insert_with(|| v.into());
    }
    if let Some(v) = &a.label {
        map.entry("label".to_owned())
            .or_insert_with(|| v.clone().into());
    }
    if let Some(v) = a.index {
        map.entry("index".to_owned()).or_insert_with(|| v.into());
    }
    if let Some(v) = a.position {
        map.entry("position".to_owned()).or_insert_with(|| v.into());
    }
    if let Some(v) = &a.value {
        map.entry("value".to_owned()).or_insert_with(|| v.clone());
    }

    let normalized = match action.as_str() {
        "play" | "pause" | "snapshot" | "state" => serde_json::json!({}),
        "seek" => {
            let ms = map
                .get("ms")
                .and_then(serde_json::Value::as_u64)
                .ok_or("seek requires ms (non-negative integer milliseconds)")?;
            serde_json::json!({ "ms": ms })
        }
        "frame_step" => {
            let n = map
                .get("n")
                .and_then(serde_json::Value::as_i64)
                .ok_or("frame_step requires n (integer frame delta)")?;
            serde_json::json!({ "n": n })
        }
        "rate" => {
            let x = map
                .get("x")
                .or_else(|| map.get("rate"))
                .and_then(serde_json::Value::as_f64)
                .ok_or("rate requires x (positive playback speed)")?;
            if !x.is_finite() || x <= 0.0 || x > 16.0 {
                return Err(format!("rate x must be in (0, 16] (got {x})"));
            }
            serde_json::json!({ "x": x })
        }
        "loop" => {
            if map
                .get("off")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                serde_json::json!({ "off": true })
            } else {
                let a_ms = map
                    .get("a_ms")
                    .and_then(serde_json::Value::as_u64)
                    .ok_or("loop requires either off=true or a_ms and b_ms")?;
                let b_ms = map
                    .get("b_ms")
                    .and_then(serde_json::Value::as_u64)
                    .ok_or("loop requires b_ms")?;
                if b_ms <= a_ms {
                    return Err(format!("loop requires b_ms > a_ms (got {a_ms}..{b_ms})"));
                }
                serde_json::json!({ "a_ms": a_ms, "b_ms": b_ms })
            }
        }
        "mute" => {
            let muted = map
                .get("muted")
                .or_else(|| map.get("mute"))
                .or_else(|| map.get("value"))
                .and_then(serde_json::Value::as_bool)
                .ok_or("mute requires muted (bool)")?;
            serde_json::json!({ "muted": muted })
        }
        "volume" => {
            let vol = map
                .get("volume")
                .or_else(|| map.get("value"))
                .and_then(serde_json::Value::as_f64)
                .ok_or("volume requires volume in 0.0..=1.0")?;
            if !vol.is_finite() || !(0.0..=1.0).contains(&vol) {
                return Err(format!("volume must be in 0.0..=1.0 (got {vol})"));
            }
            serde_json::json!({ "volume": vol })
        }
        "captions" => {
            if map
                .get("off")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                serde_json::json!({ "off": true })
            } else {
                let lang = map
                    .get("lang")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("captions requires lang (language code) or off=true")?;
                if lang.eq_ignore_ascii_case("off") {
                    serde_json::json!({ "off": true })
                } else {
                    serde_json::json!({ "lang": lang })
                }
            }
        }
        "zoom" => {
            let factor = map
                .get("factor")
                .or_else(|| map.get("value"))
                .and_then(serde_json::Value::as_f64)
                .ok_or("zoom requires factor (positive number)")?;
            if !factor.is_finite() || factor <= 0.0 {
                return Err(format!("zoom factor must be > 0 (got {factor})"));
            }
            serde_json::json!({ "factor": factor })
        }
        "region" => {
            let a_ms = map
                .get("a_ms")
                .and_then(serde_json::Value::as_u64)
                .ok_or("region requires a_ms")?;
            let b_ms = map
                .get("b_ms")
                .and_then(serde_json::Value::as_u64)
                .ok_or("region requires b_ms")?;
            if b_ms < a_ms {
                return Err(format!("region requires b_ms >= a_ms (got {a_ms}..{b_ms})"));
            }
            let label = map
                .get("label")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned();
            serde_json::json!({ "a_ms": a_ms, "b_ms": b_ms, "label": label })
        }
        "open" => {
            let index = map
                .get("index")
                .and_then(serde_json::Value::as_u64)
                .ok_or("open requires index (0-based gallery index)")?;
            serde_json::json!({ "index": index })
        }
        "compare" => {
            let position = map
                .get("position")
                .or_else(|| map.get("value"))
                .and_then(serde_json::Value::as_f64)
                .ok_or("compare requires position in 0.0..=1.0")?;
            if !position.is_finite() || !(0.0..=1.0).contains(&position) {
                return Err(format!(
                    "compare position must be in 0.0..=1.0 (got {position})"
                ));
            }
            serde_json::json!({ "position": position })
        }
        _ => unreachable!("checked against VALID_ACTIONS"),
    };
    Ok((action, normalized))
}

/// `media_control(card, action, ...)`: agent control of live media cards (video, audio,
/// image gallery, before/after compare slider).
pub struct MediaControlTool {
    /// Runtime for publishing `media:control` wire events.
    pub rt: Runtime,
    /// Artifact stores for resolving card records, persisting frame snapshots, and merging notes.
    pub stores: Arc<Stores>,
}

#[async_trait::async_trait]
impl Tool for MediaControlTool {
    const NAME: &'static str = "media_control";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = MediaControlArgs;

    fn description(&self) -> String {
        "Drive a live video, audio, gallery, or compare-slider artifact card shown in the chat \
         (`card` = artifact call_id or id). Actions: `play`, `pause`, `seek` (`ms`), \
         `frame_step` (`n`), `rate` (`x`), `loop` (`a_ms`+`b_ms` or `off=True`), `mute` (`muted`), \
         `volume` (`0..1`), `captions` (`lang` or `off=True`), `zoom` (`factor`), `region` \
         (`a_ms`, `b_ms`, `label`), `open` (`index`, gallery), `compare` (`position` `0..1`), \
         `snapshot` (returns a PNG path of the current frame and attaches the picture), and \
         `state` (returns `{time_ms, playing, rate, loop, regions, annotations}`). Times out after \
         10 s with `no client showing that card` if no client renders the card."
            .into()
    }

    async fn call(&self, args: MediaControlArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let card = args.card.trim().to_owned();
        if card.is_empty() {
            return Ok(ToolOutput::err("media_control: card must not be empty"));
        }
        let (action, payload) = match normalize_action(&args) {
            Ok(v) => v,
            Err(e) => return Ok(ToolOutput::err(format!("media_control: {e}"))),
        };
        let session_opt = if cx.resources.is_private() {
            Some(cx.session)
        } else {
            None
        };
        let resolved_art = media_notes::resolve_card(&self.stores, session_opt, &card)
            .await
            .ok();
        let target_card = resolved_art
            .as_ref()
            .map(|a| a.call_id.clone())
            .unwrap_or(card);

        let mut result = match dispatch(
            &self.rt,
            cx.session,
            target_card.clone(),
            action.clone(),
            payload,
        )
        .await
        {
            Outcome::Ok(v) => v,
            Outcome::Error(e) => return Ok(ToolOutput::err(format!("media_control: {e}"))),
            Outcome::NoClient | Outcome::TimedOut => return Ok(ToolOutput::err(NO_CLIENT_ERROR)),
        };

        // For `state`, ensure persisted sidecar annotations and optional provenance are included
        // (contract §2, §3 & addendum §5).
        if action == "state"
            && let Some(art) = &resolved_art
        {
            if !result.is_object() {
                result = serde_json::json!({});
            }
            if let Some(obj) = result.as_object_mut() {
                if let Ok(notes) = media_notes::read_notes(&art.path).await {
                    let has_non_empty = obj
                        .get("annotations")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|arr| !arr.is_empty());
                    if !has_non_empty || !notes.is_empty() {
                        obj.insert(
                            "annotations".to_owned(),
                            serde_json::to_value(&notes).unwrap_or_else(|_| serde_json::json!([])),
                        );
                    }
                }
                if let Some(prov) = media_notes::read_provenance(&art.path).await {
                    obj.insert("provenance".to_owned(), prov);
                }
            }
        }

        // For `snapshot`, materialize base64 PNG from the webview into a real PNG file on disk
        // (or return an already-written PNG path) and attach it so the model can see the frame.
        let mut files: Vec<PathBuf> = Vec::new();
        if action == "snapshot" {
            match materialize_snapshot(
                &self.stores,
                cx.session,
                &cx.resources.root,
                cx.resources.is_private(),
                resolved_art.as_ref(),
                &mut result,
            )
            .await
            {
                Ok(Some(png_path)) => files.push(png_path),
                Ok(None) => {}
                Err(e) => return Ok(ToolOutput::err(format!("media_control snapshot: {e}"))),
            }
        }

        let summary = format!(
            "media_control {action} on {target_card}: {}",
            serde_json::to_string(&result).unwrap_or_else(|_| "ok".to_owned())
        );
        Ok(ToolOutput {
            structured: Some(result),
            files,
            ..ToolOutput::ok(summary)
        })
    }
}

/// If the UI returned `png_base64` (or `data_url`) for `snapshot{}`, decode and save it as a PNG
/// under the artifact store and set `result.path`; if it already returned `path`, validate it.
async fn materialize_snapshot(
    stores: &Stores,
    session: SessionId,
    scratch_root: &std::path::Path,
    is_private: bool,
    art: Option<&crate::Artifact>,
    result: &mut serde_json::Value,
) -> Result<Option<PathBuf>, String> {
    let b64 = result
        .get("png_base64")
        .or_else(|| result.get("data_url"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);

    if let Some(raw) = b64 {
        let stripped = raw
            .strip_prefix("data:image/png;base64,")
            .unwrap_or(raw.as_str())
            .trim();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(stripped)
            .map_err(|e| format!("invalid snapshot base64: {e}"))?;
        if bytes.len() > MAX_SNAPSHOT_PNG_BYTES {
            return Err(format!(
                "snapshot PNG ({} bytes) exceeds limit ({MAX_SNAPSHOT_PNG_BYTES})",
                bytes.len()
            ));
        }
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err("snapshot payload is not a PNG".into());
        }
        let dir = if is_private {
            scratch_root.join("artifacts")
        } else {
            stores
                .state_for(session)
                .map(|s| s.dir.clone())
                .unwrap_or_else(|_| stores.durable().dir.clone())
        };
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| format!("create {}: {e}", dir.display()))?;
        let stem = art.map(|a| a.id.as_str()).unwrap_or("snapshot");
        let name = format!("{stem}.snapshot-{}.png", uuid::Uuid::now_v7());
        let path = dir.join(name);
        tokio::fs::write(&path, &bytes)
            .await
            .map_err(|e| format!("write {}: {e}", path.display()))?;
        if let Some(obj) = result.as_object_mut() {
            obj.remove("png_base64");
            obj.remove("data_url");
            obj.insert("path".to_owned(), path.display().to_string().into());
        } else {
            *result = serde_json::json!({ "path": path.display().to_string() });
        }
        return Ok(Some(path));
    }

    if let Some(p) = result.get("path").and_then(serde_json::Value::as_str) {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Ok(Some(pb));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kameo::actor::Spawn;
    use kameo::message::{Context, Message};
    use tokio::sync::mpsc;

    #[derive(kameo::Actor)]
    struct Capture {
        tx: mpsc::UnboundedSender<MediaControlRequested>,
    }

    impl Message<MediaControlRequested> for Capture {
        type Reply = ();

        async fn handle(&mut self, m: MediaControlRequested, _: &mut Context<Self, Self::Reply>) {
            let _ = self.tx.send(m);
        }
    }

    #[tokio::test]
    async fn media_control_times_out_when_no_client_replies() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let out = dispatch_with_timeout(
            &rt,
            SessionId::new(),
            "toolu_card1".into(),
            "play".into(),
            serde_json::json!({}),
            Duration::from_millis(50),
        )
        .await;
        assert_eq!(out, Outcome::TimedOut);
        assert_eq!(NO_CLIENT_ERROR, "no client showing that card");
        rt.shutdown.cancel();
    }

    #[tokio::test]
    async fn media_control_round_trip_delivers_reply() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let actor = Capture::spawn(Capture { tx });
        rt.subscribe::<Capture, MediaControlRequested>(&actor).await;

        let rt_clone = rt.clone();
        let session = SessionId::new();
        let handle = tokio::spawn(async move {
            dispatch_with_timeout(
                &rt_clone,
                session,
                "toolu_video1".into(),
                "seek".into(),
                serde_json::json!({ "ms": 4200 }),
                Duration::from_secs(2),
            )
            .await
        });

        let req = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("request arrived")
            .expect("channel open");
        assert_eq!(req.card, "toolu_video1");
        assert_eq!(req.action, "seek");
        assert_eq!(req.args, serde_json::json!({ "ms": 4200 }));
        assert!(pending_here(&req.request_id));

        assert!(reply(MediaControlReply {
            request_id: req.request_id.clone(),
            ok: true,
            result: Some(serde_json::json!({ "time_ms": 4200, "playing": false })),
            error: None,
        }));
        // Second reply for the same request id is ignored.
        assert!(!reply(MediaControlReply {
            request_id: req.request_id,
            ok: false,
            result: None,
            error: Some("duplicate".into()),
        }));

        let out = handle.await.unwrap();
        assert_eq!(
            out,
            Outcome::Ok(serde_json::json!({ "time_ms": 4200, "playing": false }))
        );
        rt.shutdown.cancel();
    }

    #[test]
    fn normalizes_and_validates_all_contract_actions() {
        assert_eq!(
            normalize_action(&MediaControlArgs {
                card: "c".into(),
                action: "play".into(),
                ..Default::default()
            })
            .unwrap(),
            ("play".into(), serde_json::json!({}))
        );
        assert_eq!(
            normalize_action(&MediaControlArgs {
                card: "c".into(),
                action: "seek".into(),
                ms: Some(1500),
                ..Default::default()
            })
            .unwrap(),
            ("seek".into(), serde_json::json!({ "ms": 1500 }))
        );
        assert_eq!(
            normalize_action(&MediaControlArgs {
                card: "c".into(),
                action: "loop".into(),
                a_ms: Some(100),
                b_ms: Some(500),
                ..Default::default()
            })
            .unwrap(),
            (
                "loop".into(),
                serde_json::json!({ "a_ms": 100, "b_ms": 500 })
            )
        );
        assert_eq!(
            normalize_action(&MediaControlArgs {
                card: "c".into(),
                action: "loop".into(),
                off: Some(true),
                ..Default::default()
            })
            .unwrap(),
            ("loop".into(), serde_json::json!({ "off": true }))
        );
        assert_eq!(
            normalize_action(&MediaControlArgs {
                card: "c".into(),
                action: "captions".into(),
                lang: Some("en".into()),
                ..Default::default()
            })
            .unwrap(),
            ("captions".into(), serde_json::json!({ "lang": "en" }))
        );
        assert_eq!(
            normalize_action(&MediaControlArgs {
                card: "c".into(),
                action: "compare".into(),
                position: Some(0.5),
                ..Default::default()
            })
            .unwrap(),
            ("compare".into(), serde_json::json!({ "position": 0.5 }))
        );
        assert!(
            normalize_action(&MediaControlArgs {
                card: "c".into(),
                action: "volume".into(),
                volume: Some(1.5),
                ..Default::default()
            })
            .is_err()
        );
        assert!(
            normalize_action(&MediaControlArgs {
                card: "c".into(),
                action: "unknown_op".into(),
                ..Default::default()
            })
            .is_err()
        );
    }
}
