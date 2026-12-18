//! Engine window hub (`WindowHub`), loopback binary WebSocket transport,
//! sender-side bounded backpressure queue (`MAX_QUEUED_FRAMES = 3`),
//! [`winstream::WindowBridge`] (Link Noise Mode 4), and mesh `ALPN_WINDOW`
//! (`"theuth/window/1"`) server/client bridging (design 240 §2–§3).

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use browser::OwnOrigins;
use bytes::Bytes;
use futures::{SinkExt as _, StreamExt as _};
use runtime::Runtime;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Notify, OnceCell, mpsc};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_util::sync::CancellationToken;
use winstream::{
    BridgedWindowStream, CapturePermissionState, ClientControlMsg, ClosedPayload, ControlMode,
    ControlModeReply, DisplayDescriptor, ErrorPayload, Frame, FrameHeader, FrameType,
    GeometryPayload, HEADER_LEN, HeldModifiers, Host, HostConfig, HostError, HostPlatform,
    KeyModifiers, LocalHost, MAX_QUEUED_FRAMES, PointerTarget, QualityUpdate, REASON_APP_QUIT,
    REASON_REVOKED, RestoreJournal, StreamConfig, WindowBridge, WindowId, WindowInfo,
    WindowInputEvent, WindowInputReply, WindowOpenReply, WindowOpenReq, WindowResizeResult,
    WindowSummary, split_engine_prefix,
};

use crate::ax::{self, AxFront};
use crate::show_window::DesktopViewingEvent;
use crate::tools::refuse_while_human_only;
use crate::{ComputerConfig, RemoteWindowPolicy, WindowsVddMode};

#[cfg(unix)]
use winstream::{DriverMeta, RemoteHost};

/// Canonical refusal message when targeting `theuth`'s own window (240 §3.1).
pub const SELF_WINDOW_REFUSED: &str = "refused: cannot open theuth's own window in a pane";
/// Canonical refusal message when `computer.remote_windows == off` (240 §3.3).
pub const REMOTE_WINDOWS_DISABLED: &str = "remote windows are disabled";
/// Canonical refusal message when `computer.remote_windows == view_only` (240 §3.3).
pub const REMOTE_INPUT_DISABLED: &str = "remote window input is disabled (view_only)";

/// Single-use loopback WebSocket grant lifetime (240 §3.7).
const WS_GRANT_TTL: Duration = Duration::from_secs(30);
/// Maximum queued control/metadata frames before coalescing older geometry updates.
const MAX_CONTROL_FRAMES: usize = 64;
/// Multiplicative encoder bitrate step-down on sender queue overflow (240 §3.6: -25%).
const BITRATE_STEP_DOWN: f32 = 0.75;
/// Multiplicative encoder bitrate recovery step after drop-free interval (240 §3.6: +10%).
const BITRATE_RECOVER_STEP: f32 = 1.10;
/// Drop-free interval before stepping encoder bitrate back up (240 §3.6: 2 s).
const BITRATE_RECOVER_INTERVAL: Duration = Duration::from_secs(2);
/// Minimum spacing between consecutive overflow step-down + IDR requests during a stall.
const DROP_COOLDOWN: Duration = Duration::from_millis(250);
/// Maximum JSON handshake/control message size on `ALPN_WINDOW` (240 §3.7: 64 KiB).
#[cfg(not(target_os = "ios"))]
const MAX_ALPN_JSON_BYTES: usize = 64 * 1024;
/// Maximum time allowed for an `ALPN_WINDOW` Stream-0 handshake read/write.
#[cfg(not(target_os = "ios"))]
const ALPN_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum time a mesh client waits for `WindowOpenAck` after sending `WindowOpenReq`.
#[cfg(not(target_os = "ios"))]
const ALPN_OPEN_TIMEOUT: Duration = Duration::from_secs(30);

/// Whole-desktop viewing availability, permissions, attached displays, and live viewer count
/// for a mesh node (`desktop_status` RPC).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct DesktopStatus {
    /// True when the node has a display, capture permission is granted, and policy allows viewing.
    pub available: bool,
    /// True when at least one display is attached on this node.
    pub has_display: bool,
    /// True when the driver process holds OS screen capture permission.
    pub capture_permission: bool,
    /// True when the driver process holds OS input injection permission (Accessibility on macOS).
    pub input_permission: bool,
    /// True when taking control (interactive input) is permitted for this caller.
    pub interactive: bool,
    /// Human-readable reason when `!available` (e.g. no display, missing permission, policy off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub reason: Option<String>,
    /// Display platform reported by the node's driver, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub platform: Option<HostPlatform>,
    /// Attached displays on this node (primary first, 1-based `index`).
    pub displays: Vec<DisplayDescriptor>,
    /// Number of active whole-desktop viewer streams currently open on this node.
    pub viewing_count: u32,
}

/// Authenticated caller classification for `computer.remote_windows` policy enforcement (240 §3.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallerKind {
    /// Local owner session (`!peer.remote() && ext.get::<Forwarded>().is_none()`).
    Local,
    /// Authenticated remote owner device (Link Noise IK, Link Mode 4, mesh `Forwarded`, or `ALPN_WINDOW`).
    RemoteOwner,
    /// Share-link guest (`peer.guest().is_some()`): unconditionally refused.
    Guest,
}

/// Enforce read/stream access against `computer.remote_windows` (240 §3.3).
///
/// Returns `Ok(interactive)` indicating whether interactive control is allowed for this caller.
pub fn check_read_policy(
    caller: CallerKind,
    policy: RemoteWindowPolicy,
) -> Result<bool, HostError> {
    match caller {
        CallerKind::Guest => Err(HostError::PermissionDenied(
            "guest sessions cannot access native windows".to_owned(),
        )),
        CallerKind::Local => Ok(true),
        CallerKind::RemoteOwner => match policy {
            RemoteWindowPolicy::Allow => Ok(true),
            RemoteWindowPolicy::ViewOnly => Ok(false),
            RemoteWindowPolicy::Off => Err(HostError::PermissionDenied(
                REMOTE_WINDOWS_DISABLED.to_owned(),
            )),
        },
    }
}

/// Enforce mutating control access (`window_input`, `window_resize`, `window_focus`,
/// `window_control_mode`) against `computer.remote_windows` (240 §3.3).
pub fn check_mutate_policy(
    caller: CallerKind,
    policy: RemoteWindowPolicy,
) -> Result<(), HostError> {
    match caller {
        CallerKind::Guest => Err(HostError::PermissionDenied(
            "guest sessions cannot control native windows".to_owned(),
        )),
        CallerKind::Local => Ok(()),
        CallerKind::RemoteOwner => match policy {
            RemoteWindowPolicy::Allow => Ok(()),
            RemoteWindowPolicy::ViewOnly => Err(HostError::PermissionDenied(
                REMOTE_INPUT_DISABLED.to_owned(),
            )),
            RemoteWindowPolicy::Off => Err(HostError::PermissionDenied(
                REMOTE_WINDOWS_DISABLED.to_owned(),
            )),
        },
    }
}

/// Pure check whether a discovered [`WindowInfo`] belongs to `theuth` itself or displays
/// one of `theuth`'s own web origins (240 §3.1, §3.2; 210 §7.2).
#[must_use]
pub fn is_self_window(
    info: &WindowInfo,
    driver_pid: Option<u32>,
    origins: &OwnOrigins,
    document_url: Option<&str>,
) -> bool {
    if info.pid != 0 && info.pid == std::process::id() {
        return true;
    }
    if let Some(dpid) = driver_pid
        && dpid != 0
        && info.pid == dpid
    {
        return true;
    }
    let front = AxFront {
        pid: info.pid as i32,
        app: info.app.clone(),
        bundle_id: info.app_id.clone(),
        window_title: Some(info.title.clone()),
        document_url: document_url.map(str::to_owned),
    };
    if ax::is_self(&front) {
        return true;
    }
    if is_theuth_app_or_id(&info.app, info.app_id.as_deref()) {
        return true;
    }
    if document_url.is_some_and(|u| origins.contains(u)) {
        return true;
    }
    title_references_own_origin(&info.title, origins)
}

fn strip_exe_suffix(s: &str) -> &str {
    s.strip_suffix(".exe")
        .or_else(|| s.strip_suffix(".EXE"))
        .unwrap_or(s)
}

fn is_theuth_app_or_id(app: &str, app_id: Option<&str>) -> bool {
    if let Some(id) = app_id {
        let trimmed = id.trim();
        let lower = trimmed.to_ascii_lowercase();
        let stem = strip_exe_suffix(&lower);
        if lower.starts_with("io.theuth.")
            || lower == "theuth"
            || lower == "theuth-desktop"
            || lower == "theuth.desktop"
            || ax::is_theuth_exe(stem)
        {
            return true;
        }
    }
    let trimmed = app.trim();
    let app_lower = trimmed.to_ascii_lowercase();
    let stem = strip_exe_suffix(&app_lower);
    ax::is_theuth_exe(stem)
        || app_lower == "theuth"
        || app_lower.starts_with("theuth-")
        || app_lower.starts_with("theuth.")
        || app_lower.starts_with("theuth ")
}

/// Whether `(app, app_id)` identifies a web browser process whose active tab URL
/// could navigate to one of `theuth`'s own web origins at any time.
#[must_use]
pub fn is_browser_app(app: &str, app_id: Option<&str>) -> bool {
    let app_trimmed = app.trim();
    let app_lower = app_trimmed.to_ascii_lowercase();
    let app_stem = strip_exe_suffix(&app_lower);
    if ax::is_browser(app_stem) {
        return true;
    }
    if matches!(
        app_stem,
        "safari"
            | "google chrome"
            | "microsoft edge"
            | "brave browser"
            | "firefox"
            | "firefox-esr"
            | "firefox developer edition"
            | "firefox nightly"
            | "google-chrome"
            | "google-chrome-stable"
            | "chromium-browser"
            | "brave-browser"
            | "microsoft-edge"
            | "orion"
            | "zen"
            | "zen browser"
            | "zen-browser"
            | "epiphany"
            | "librewolf"
            | "waterfox"
            | "floorp"
            | "tor browser"
            | "dia"
            | "comet"
    ) || app_lower.contains("safari")
        || app_lower.contains("chrome")
        || app_lower.contains("chromium")
        || app_lower.contains("firefox")
        || app_lower.contains("msedge")
        || app_lower.contains("microsoft edge")
        || app_lower.contains("brave")
        || app_lower.contains("vivaldi")
        || app_lower.contains("opera")
        || app_lower.contains("librewolf")
        || app_lower.contains("waterfox")
        || app_lower.contains("tor browser")
    {
        return true;
    }
    if let Some(id) = app_id {
        let id_lower = id.trim().to_ascii_lowercase();
        let id_stem = strip_exe_suffix(&id_lower);
        if ax::is_browser(id_stem)
            || id_lower.contains("safari")
            || id_lower.contains("chrome")
            || id_lower.contains("chromium")
            || id_lower.contains("firefox")
            || id_lower.contains("mozilla")
            || id_lower.contains("edge")
            || id_lower.contains("brave")
            || id_lower.contains("vivaldi")
            || id_lower.contains("opera")
            || id_lower.contains("thebrowser")
            || id_lower.contains("zen-browser")
            || id_lower.contains("kagimacos")
            || id_lower.contains("epiphany")
            || id_lower.contains("librewolf")
            || id_lower.contains("waterfox")
        {
            return true;
        }
    }
    false
}

/// Check whether a raw URL (or schemeless address-bar text like `127.0.0.1:7777/#/chat`)
/// matches one of `theuth`'s own web origins.
#[must_use]
pub fn url_matches_own_origins(raw: &str, origins: &OwnOrigins) -> bool {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '"' | '\'' | ','));
    if trimmed.is_empty() {
        return false;
    }
    if origins.contains(trimmed) {
        return true;
    }
    if !trimmed.contains("://") {
        return origins.contains(&format!("http://{trimmed}"))
            || origins.contains(&format!("https://{trimmed}"));
    }
    false
}

fn title_references_own_origin(title: &str, origins: &OwnOrigins) -> bool {
    for raw in title.split_whitespace() {
        let trimmed =
            raw.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '"' | '\'' | ','));
        if trimmed.contains("://") && origins.contains(trimmed) {
            return true;
        }
        if (trimmed.starts_with("localhost:")
            || trimmed.starts_with("127.0.0.1:")
            || trimmed.starts_with("[::1]:"))
            && origins.contains(&format!("http://{trimmed}"))
        {
            return true;
        }
    }
    false
}

/// Optional test hook overriding the OS AX/UIA browser URL probe.
type BrowserUrlProbeFn = dyn Fn(i32, Option<u64>, Option<&str>) -> Vec<String> + Send + Sync;

/// Live check combining [`is_self_window`] with an unfocused-capable browser URL probe.
async fn is_self_window_live_with(
    info: &WindowInfo,
    driver_pid: Option<u32>,
    origins: &OwnOrigins,
    url_probe: Option<Arc<BrowserUrlProbeFn>>,
) -> bool {
    if is_self_window(info, driver_pid, origins, None) {
        return true;
    }
    // Probe browser window URL(s) even when the browser window is NOT focused
    // (e.g. while `theuth-desktop` is frontmost or the browser is parked on a virtual display).
    if is_browser_app(&info.app, info.app_id.as_deref()) {
        let pid = info.pid as i32;
        let native_hwnd = match info.window_id {
            WindowId::Windows(h) => Some(h),
            _ => None,
        };
        let title = (!info.title.is_empty()).then(|| info.title.clone());
        let origins = origins.clone();
        let matches_origin = tokio::task::spawn_blocking(move || {
            if pid <= 0 {
                return false;
            }
            let urls = match url_probe {
                Some(probe) => probe(pid, native_hwnd, title.as_deref()),
                None => ax::browser_window_urls(pid, native_hwnd, title.as_deref()),
            };
            if urls.iter().any(|u| url_matches_own_origins(u, &origins)) {
                return true;
            }
            if let Some(front) = ax::frontmost()
                && front.pid == pid
                && front
                    .document_url
                    .as_deref()
                    .is_some_and(|u| url_matches_own_origins(u, &origins))
            {
                return true;
            }
            false
        })
        .await
        .unwrap_or(false);
        if matches_origin {
            return true;
        }
    }
    false
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// Bounded per-subscriber outbound frame queue (240 §3.6, MAX_QUEUED_FRAMES = 3)
// ---------------------------------------------------------------------------

/// Result of pushing a [`Frame`] into a [`BoundedFrameQueue`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    /// Frame queued without dropping any media frames.
    Enqueued,
    /// Media queue reached `MAX_QUEUED_FRAMES`; `dropped` delta/stale media frames were evicted.
    Overflow {
        /// Number of dropped media frames (including incoming `VideoDelta` if dropped).
        dropped: usize,
    },
    /// Receiver was closed; frame was discarded.
    Closed,
}

struct QueueInner {
    frames: VecDeque<Frame>,
    closed: bool,
    overflow_reset_pending: bool,
    awaiting_key: bool,
    max_media: usize,
}

/// Shared backing state for a bounded per-subscriber frame queue.
struct BoundedQueueState {
    inner: std::sync::Mutex<QueueInner>,
    notify: Notify,
}

/// Sender half of the bounded per-subscriber frame queue (`MAX_QUEUED_FRAMES = 3`).
#[derive(Clone)]
pub struct FrameQueueTx(Arc<BoundedQueueState>);

/// Receiver half of the bounded per-subscriber frame queue.
pub struct FrameQueueRx(Arc<BoundedQueueState>);

/// Create a bounded per-subscriber frame queue capped at `max_media` queued media frames
/// (normally [`MAX_QUEUED_FRAMES`] = 3).
#[must_use]
pub fn bounded_frame_queue(max_media: usize) -> (FrameQueueTx, FrameQueueRx) {
    let state = Arc::new(BoundedQueueState {
        inner: std::sync::Mutex::new(QueueInner {
            frames: VecDeque::with_capacity(max_media + 4),
            closed: false,
            overflow_reset_pending: false,
            awaiting_key: false,
            max_media: max_media.max(1),
        }),
        notify: Notify::new(),
    });
    (FrameQueueTx(Arc::clone(&state)), FrameQueueRx(state))
}

impl FrameQueueTx {
    /// Push `frame` enforcing §3.6 backpressure rules:
    /// - Non-droppable frames (`VideoConfig`, `Geometry`, `Closed`, `Error`) are preserved.
    /// - When queued media frames reach `MAX_QUEUED_FRAMES`, queued `VideoDelta` frames are
    ///   dropped (along with an incoming `VideoDelta`), `awaiting_key` latches so subsequent
    ///   deltas of the broken GOP are dropped until a fresh `VideoKey` or `JpegFrame` arrives,
    ///   and `overflow_reset_pending` is armed so QUIC uni-stream pumps reset the stalled GOP.
    pub fn push(&self, frame: Frame) -> PushOutcome {
        let mut inner = self
            .0
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.closed {
            return PushOutcome::Closed;
        }

        let ft = frame.header.frame_type;
        if ft.is_non_droppable() {
            // Coalesce superseded Geometry frames if control backlog grows.
            if ft == FrameType::Geometry {
                inner
                    .frames
                    .retain(|f| f.header.frame_type != FrameType::Geometry);
            }
            if inner.frames.len() >= inner.max_media + MAX_CONTROL_FRAMES {
                // Evict oldest non-Closed control frame if consumer is completely wedged.
                if let Some(pos) = inner
                    .frames
                    .iter()
                    .position(|f| f.header.frame_type != FrameType::Closed)
                {
                    inner.frames.remove(pos);
                }
            }
            inner.frames.push_back(frame);
            drop(inner);
            self.0.notify.notify_one();
            return PushOutcome::Enqueued;
        }

        if ft.is_video_delta() && inner.awaiting_key {
            // Drop trailing deltas of the broken GOP until a fresh keyframe arrives.
            return PushOutcome::Overflow { dropped: 1 };
        }

        if matches!(ft, FrameType::VideoKey | FrameType::JpegFrame) {
            inner.awaiting_key = false;
        }

        let media_count = inner
            .frames
            .iter()
            .filter(|f| !f.header.frame_type.is_non_droppable())
            .count();

        if media_count < inner.max_media {
            inner.frames.push_back(frame);
            drop(inner);
            self.0.notify.notify_one();
            return PushOutcome::Enqueued;
        }

        // Overflow: evict all queued VideoDelta frames while preserving VideoConfig/Geometry/Closed/Error.
        let before = inner.frames.len();
        inner
            .frames
            .retain(|f| !f.header.frame_type.is_video_delta());
        let mut dropped = before - inner.frames.len();
        inner.overflow_reset_pending = true;

        if ft.is_video_delta() {
            // Drop incoming delta and latch awaiting_key until the next IDR/JPEG arrives.
            inner.awaiting_key = true;
            dropped += 1;
        } else {
            // VideoKey or JpegFrame: ensure room by dropping oldest media frame if still full.
            let remaining_media = inner
                .frames
                .iter()
                .filter(|f| !f.header.frame_type.is_non_droppable())
                .count();
            if remaining_media >= inner.max_media
                && let Some(pos) = inner
                    .frames
                    .iter()
                    .position(|f| !f.header.frame_type.is_non_droppable())
            {
                inner.frames.remove(pos);
                dropped += 1;
            }
            inner.frames.push_back(frame);
            self.0.notify.notify_one();
        }
        PushOutcome::Overflow { dropped }
    }

    /// Close the queue so receivers finish after draining any already-queued frames.
    pub fn close(&self) {
        let mut inner = self
            .0
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.closed = true;
        drop(inner);
        self.0.notify.notify_waiters();
    }
}

impl FrameQueueRx {
    /// Receive the next frame, returning `None` when closed and drained.
    pub async fn recv(&mut self) -> Option<Frame> {
        loop {
            let notified = self.0.notify.notified();
            {
                let mut inner = self
                    .0
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(frame) = inner.frames.pop_front() {
                    return Some(frame);
                }
                if inner.closed {
                    return None;
                }
            }
            notified.await;
        }
    }

    /// Atomically take and clear the `overflow_reset_pending` flag (used by QUIC uni-stream pumps
    /// to call `SendStream::reset(0u32.into())` on a stalled GOP).
    pub fn take_overflow_reset(&self) -> bool {
        let mut inner = self
            .0
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::replace(&mut inner.overflow_reset_pending, false)
    }

    /// Current number of queued frames (diagnostic / testing).
    #[must_use]
    pub fn len(&self) -> usize {
        self.0
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .frames
            .len()
    }

    /// Whether the queue currently holds no frames.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Drop for FrameQueueRx {
    fn drop(&mut self) {
        let mut inner = self
            .0
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.closed = true;
        inner.frames.clear();
    }
}

// ---------------------------------------------------------------------------
// Outbound mesh ALPN_WINDOW dialer extension slot (wired by Lane 5)
// ---------------------------------------------------------------------------

/// Outbound dialer for mesh `ALPN_WINDOW` (`"theuth/window/1"`) connections (240 §3.7).
///
/// Installed on `Runtime::extension(WindowDialerSlot::default)` once `mesh::DialWindow`
/// is wired in `rpc-compose::acp::serve_mesh` (or in tests with an in-process endpoint).
#[cfg(not(target_os = "ios"))]
#[async_trait]
pub trait WindowMeshDialer: Send + Sync {
    /// Open a dedicated `iroh::endpoint::Connection` to paired peer `peer` on `ALPN_WINDOW`.
    async fn dial_window(
        &self,
        peer: &replica::PeerId,
    ) -> anyhow::Result<iroh::endpoint::Connection>;
}

/// Cloneable `Runtime::extension` slot holding the registered [`WindowMeshDialer`].
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Default)]
pub struct WindowDialerSlot(Arc<std::sync::RwLock<Option<Arc<dyn WindowMeshDialer>>>>);

#[cfg(not(target_os = "ios"))]
impl WindowDialerSlot {
    /// Register or replace the active [`WindowMeshDialer`].
    pub fn set(&self, dialer: Arc<dyn WindowMeshDialer>) {
        if let Ok(mut guard) = self.0.write() {
            *guard = Some(dialer);
        }
    }

    /// Clear the registered [`WindowMeshDialer`].
    pub fn clear(&self) {
        if let Ok(mut guard) = self.0.write() {
            *guard = None;
        }
    }

    /// Retrieve the currently registered [`WindowMeshDialer`], if mesh is running.
    #[must_use]
    pub fn get(&self) -> Option<Arc<dyn WindowMeshDialer>> {
        self.0.read().ok().and_then(|g| g.clone())
    }
}

// ---------------------------------------------------------------------------
// WindowHub core state & lifecycle
// ---------------------------------------------------------------------------

struct HostGen {
    id: u64,
    host: Arc<dyn Host>,
    is_local: bool,
    #[cfg(unix)]
    driver_pid: Option<u32>,
    #[cfg(unix)]
    watchdog_cancel: Option<CancellationToken>,
}

impl HostGen {
    fn driver_pid(&self) -> Option<u32> {
        #[cfg(unix)]
        {
            self.driver_pid
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    fn cancel_watchdog(&mut self) {
        #[cfg(unix)]
        if let Some(cancel) = self.watchdog_cancel.take() {
            cancel.cancel();
        }
    }
}

struct ActiveStreamEntry {
    window_id: WindowId,
    #[cfg_attr(not(unix), allow(dead_code))]
    host_gen_id: u64,
    remote_mesh: bool,
    is_browser: bool,
    held_modifiers: HeldModifiers,
    cancel: CancellationToken,
    close_tx: Option<FrameQueueTx>,
}

struct HubState {
    generation: Option<HostGen>,
    active_streams: HashMap<String, ActiveStreamEntry>,
    /// Held modifiers from unary JSON-RPC `window_input` calls (not bound to a stream_id).
    rpc_held_modifiers: HashMap<WindowId, HeldModifiers>,
}

enum WsStreamBackend {
    Local {
        window_id: WindowId,
        caller: CallerKind,
        interactive: bool,
        outbound: FrameQueueRx,
    },
    Mesh {
        interactive: bool,
        outbound: mpsc::Receiver<Frame>,
        inbound: mpsc::Sender<Frame>,
    },
}

struct PendingGrant {
    grant: String,
    expires_at: Instant,
    stream_id: String,
    cancel: CancellationToken,
    backend: WsStreamBackend,
}

struct LocalStreamOpened {
    reply: WindowOpenReply,
    window_id: WindowId,
    stream_id: String,
    outbound: FrameQueueRx,
    cancel: CancellationToken,
    interactive: bool,
}

/// Engine-side manager for live native window panes (`show_window`, `window_*` RPCs,
/// loopback binary WebSocket server, Link Mode 4 [`WindowBridge`], and mesh `ALPN_WINDOW`).
pub struct WindowHub {
    self_weak: std::sync::Weak<Self>,
    rt: Runtime,
    cfg: ComputerConfig,
    origins: OwnOrigins,
    data_dir: PathBuf,
    override_host: Option<Arc<dyn Host>>,
    url_probe: Option<Arc<BrowserUrlProbeFn>>,
    next_gen_id: AtomicU64,
    next_bridge_id: AtomicU64,
    state: Mutex<HubState>,
    grants: Arc<std::sync::Mutex<HashMap<String, PendingGrant>>>,
    ws_addr: OnceCell<SocketAddr>,
    shutdown: CancellationToken,
}

impl WindowHub {
    /// Construct a production [`WindowHub`] using per-OS host routing.
    #[must_use]
    pub fn new(rt: Runtime, cfg: &ComputerConfig, origins: OwnOrigins) -> Arc<Self> {
        let data_dir = rt.data_dir.clone();
        Arc::new_cyclic(|weak| Self {
            self_weak: weak.clone(),
            rt,
            cfg: cfg.clone(),
            origins,
            data_dir,
            override_host: None,
            url_probe: None,
            next_gen_id: AtomicU64::new(1),
            next_bridge_id: AtomicU64::new(1),
            state: Mutex::new(HubState {
                generation: None,
                active_streams: HashMap::new(),
                rpc_held_modifiers: HashMap::new(),
            }),
            grants: Arc::new(std::sync::Mutex::new(HashMap::new())),
            ws_addr: OnceCell::new(),
            shutdown: CancellationToken::new(),
        })
    }

    /// Construct a [`WindowHub`] pinned to an explicit [`Host`] implementation (for unit tests).
    #[must_use]
    pub fn with_host(
        rt: Runtime,
        cfg: &ComputerConfig,
        origins: OwnOrigins,
        host: Arc<dyn Host>,
    ) -> Arc<Self> {
        Self::with_host_and_probe(rt, cfg, origins, host, None)
    }

    fn with_host_and_probe(
        rt: Runtime,
        cfg: &ComputerConfig,
        origins: OwnOrigins,
        host: Arc<dyn Host>,
        url_probe: Option<Arc<BrowserUrlProbeFn>>,
    ) -> Arc<Self> {
        let data_dir = rt.data_dir.clone();
        Arc::new_cyclic(|weak| Self {
            self_weak: weak.clone(),
            rt,
            cfg: cfg.clone(),
            origins,
            data_dir,
            override_host: Some(host),
            url_probe,
            next_gen_id: AtomicU64::new(1),
            next_bridge_id: AtomicU64::new(1),
            state: Mutex::new(HubState {
                generation: None,
                active_streams: HashMap::new(),
                rpc_held_modifiers: HashMap::new(),
            }),
            grants: Arc::new(std::sync::Mutex::new(HashMap::new())),
            ws_addr: OnceCell::new(),
            shutdown: CancellationToken::new(),
        })
    }

    async fn is_self_window_live_checked(
        &self,
        info: &WindowInfo,
        driver_pid: Option<u32>,
    ) -> bool {
        is_self_window_live_with(info, driver_pid, &self.origins, self.url_probe.clone()).await
    }

    fn upgrade_self(&self) -> Result<Arc<Self>, HostError> {
        self.self_weak
            .upgrade()
            .ok_or_else(|| HostError::Unavailable("window hub is shutting down".to_owned()))
    }

    /// Runtime associated with this hub.
    #[must_use]
    pub fn runtime(&self) -> &Runtime {
        &self.rt
    }

    /// Computer configuration snapshot held by this hub.
    #[must_use]
    pub fn config(&self) -> &ComputerConfig {
        &self.cfg
    }

    /// Own web origins used for self-window refusal.
    #[must_use]
    pub fn origins(&self) -> &OwnOrigins {
        &self.origins
    }

    fn host_config(&self) -> HostConfig {
        HostConfig {
            data_dir: self.data_dir.clone(),
            window_hevc: self.cfg.window_hevc,
            windows_vdd_auto: self.cfg.windows_vdd == WindowsVddMode::Auto,
            linux_portal_tokens: self.cfg.linux_portal_tokens.clone(),
        }
    }

    /// Whether this OS prefers connecting to `theuth-desktop`'s private UDS driver
    /// when `<data_dir>/window-driver.json` is live (240 §2.2).
    #[cfg(unix)]
    fn prefer_desktop_uds() -> bool {
        if cfg!(target_os = "macos") {
            return true;
        }
        if cfg!(target_os = "linux") {
            return std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        }
        false
    }

    /// Acquire the single active [`Host`] generation without ever splitting brain (240 §2.2).
    ///
    /// Switching between `RemoteHost` (desktop UDS) and `LocalHost` (in-process engine)
    /// occurs ONLY when active local window stream count is 0 (or after a driver crash).
    async fn acquire_host(
        self: &Arc<Self>,
    ) -> Result<(u64, Arc<dyn Host>, Option<u32>), HostError> {
        if let Some(host) = &self.override_host {
            return Ok((0, Arc::clone(host), None));
        }

        let mut state = self.state.lock().await;
        let has_active_local = state.active_streams.values().any(|s| !s.remote_mesh);

        if let Some(host_gen) = state.generation.as_ref() {
            if has_active_local {
                // Never switch host generations while streams are active.
                return Ok((
                    host_gen.id,
                    Arc::clone(&host_gen.host),
                    host_gen.driver_pid(),
                ));
            }
            if !self.should_replace_idle_gen(host_gen) {
                return Ok((
                    host_gen.id,
                    Arc::clone(&host_gen.host),
                    host_gen.driver_pid(),
                ));
            }
            if let Some(mut old) = state.generation.take() {
                old.cancel_watchdog();
            }
        }

        let gen_id = self.next_gen_id.fetch_add(1, Ordering::Relaxed);
        let new_gen = self.build_host_gen(gen_id).await?;
        let ret = (new_gen.id, Arc::clone(&new_gen.host), new_gen.driver_pid());
        state.generation = Some(new_gen);
        Ok(ret)
    }

    fn should_replace_idle_gen(&self, host_gen: &HostGen) -> bool {
        #[cfg(unix)]
        {
            if let Some(pid) = host_gen.driver_pid {
                // Desktop driver disappeared or restarted with a different PID.
                if !platform::process::pid_alive(pid) {
                    return true;
                }
                return match DriverMeta::read(&self.data_dir) {
                    Ok(Some(meta)) => meta.pid != pid,
                    _ => true,
                };
            }
            // Currently on LocalHost: switch to desktop UDS if preferred and now live.
            if Self::prefer_desktop_uds()
                && let Ok(Some(meta)) = DriverMeta::read(&self.data_dir)
                && meta.is_alive()
            {
                return true;
            }
        }
        #[cfg(not(unix))]
        let _ = host_gen;
        false
    }

    async fn build_host_gen(self: &Arc<Self>, gen_id: u64) -> Result<HostGen, HostError> {
        #[cfg(unix)]
        if Self::prefer_desktop_uds() {
            match RemoteHost::connect(&self.data_dir).await {
                Ok(remote) => {
                    let driver_pid = remote.driver_pid();
                    let watchdog_cancel = self.shutdown.child_token();
                    self.spawn_driver_watchdog(gen_id, driver_pid, watchdog_cancel.clone());
                    tracing::info!(
                        driver_pid,
                        gen_id,
                        "window_hub: connected to desktop UDS window driver"
                    );
                    return Ok(HostGen {
                        id: gen_id,
                        host: Arc::new(remote),
                        is_local: false,
                        driver_pid: Some(driver_pid),
                        watchdog_cancel: Some(watchdog_cancel),
                    });
                }
                Err(e) => {
                    tracing::debug!(
                        error = %e,
                        "window_hub: desktop UDS window driver unavailable; using in-process LocalHost"
                    );
                }
            }
        }

        let local = LocalHost::new(self.host_config())?;
        Ok(HostGen {
            id: gen_id,
            host: Arc::new(local),
            is_local: true,
            #[cfg(unix)]
            driver_pid: None,
            #[cfg(unix)]
            watchdog_cancel: None,
        })
    }

    /// Watch `driver_pid` for unexpected exit; on crash, notify viewers (`driver_exited`)
    /// and immediately sweep `<data_dir>/window-pane-restore.json` (240 §2.3).
    #[cfg(unix)]
    fn spawn_driver_watchdog(
        self: &Arc<Self>,
        gen_id: u64,
        driver_pid: u32,
        cancel: CancellationToken,
    ) {
        let hub = Arc::clone(self);
        tokio::spawn(async move {
            let exited = wait_for_pid_exit(driver_pid, cancel.clone()).await;
            if exited && !cancel.is_cancelled() {
                tracing::warn!(
                    driver_pid,
                    gen_id,
                    "window_hub: desktop window driver exited unexpectedly; running crash recovery"
                );
                hub.handle_driver_exit(gen_id).await;
            }
        });
    }

    #[cfg(unix)]
    async fn handle_driver_exit(self: &Arc<Self>, gen_id: u64) {
        let closed_frame = Frame::closed(winstream::REASON_DRIVER_EXITED).ok();
        let affected_cancels: Vec<CancellationToken> = {
            let mut state = self.state.lock().await;
            if state.generation.as_ref().is_some_and(|g| g.id == gen_id)
                && let Some(mut old) = state.generation.take()
            {
                old.cancel_watchdog();
            }
            let ids: Vec<String> = state
                .active_streams
                .iter()
                .filter(|(_, e)| !e.remote_mesh && e.host_gen_id == gen_id)
                .map(|(k, _)| k.clone())
                .collect();
            let mut cancels = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(entry) = state.active_streams.remove(&id) {
                    if let (Some(tx), Some(frame)) = (&entry.close_tx, &closed_frame) {
                        let _ = tx.push(frame.clone());
                        tx.close();
                    }
                    cancels.push(entry.cancel);
                }
            }
            cancels
        };
        for c in affected_cancels {
            c.cancel();
        }
        self.sweep_restore_journal_with_local_host().await;
    }

    /// Startup sweep for `<data_dir>/window-pane-restore.json` left by a crashed host (240 §2.3).
    pub async fn startup_restore_sweep(self: &Arc<Self>) {
        self.sweep_restore_journal_with_local_host().await;
    }

    async fn sweep_restore_journal_with_local_host(self: &Arc<Self>) {
        let journal = RestoreJournal::new(&self.data_dir);
        let stale = match journal.read_stale() {
            Ok(Some(data)) => data,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(error = %e, "window_hub: failed reading restore journal");
                return;
            }
        };
        if stale.windows.is_empty() {
            let _ = journal.clear_if_host_pid(stale.host_pid);
            return;
        }
        tracing::info!(
            dead_pid = stale.host_pid,
            count = stale.windows.len(),
            "window_hub: sweeping orphaned windows from restore journal"
        );
        let host: Result<Arc<dyn Host>, HostError> = if let Some(h) = &self.override_host {
            Ok(Arc::clone(h))
        } else {
            LocalHost::new(self.host_config()).map(|h| Arc::new(h) as Arc<dyn Host>)
        };
        match host {
            Ok(h) => match h.restore_orphaned(&stale.windows).await {
                Ok(()) => {
                    if let Err(e) = journal.clear_if_host_pid(stale.host_pid) {
                        tracing::warn!(error = %e, "window_hub: failed clearing restore journal");
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "window_hub: restore_orphaned returned error; preserving restore journal"
                    );
                }
            },
            Err(e) => {
                tracing::warn!(error = %e, "window_hub: cannot instantiate host for restore sweep");
            }
        }
    }

    /// Gracefully stop all active streams, cancel background loops, release held modifiers,
    /// and shut down local host.
    pub async fn shutdown(&self) {
        self.shutdown.cancel();

        // Drain any unredeemed WS grants.
        if let Ok(mut grants) = self.grants.lock() {
            for (_, g) in grants.drain() {
                g.cancel.cancel();
            }
        }

        let closed_frame = Frame::closed(REASON_APP_QUIT).ok();
        let mut had_desktop_viewers = false;
        let (host_to_close, stream_ids, pending_releases, is_local) = {
            let mut state = self.state.lock().await;
            let mut ids = Vec::new();
            let mut releases: Vec<(WindowId, Vec<WindowInputEvent>)> = Vec::new();
            for (id, mut entry) in state.active_streams.drain() {
                if !entry.remote_mesh {
                    if entry.window_id.is_display() {
                        had_desktop_viewers = true;
                    }
                    ids.push(id);
                    let evs = entry.held_modifiers.drain_release_events();
                    if !evs.is_empty() {
                        releases.push((entry.window_id.clone(), evs));
                    }
                }
                if let (Some(tx), Some(frame)) = (&entry.close_tx, &closed_frame) {
                    let _ = tx.push(frame.clone());
                    tx.close();
                }
                entry.cancel.cancel();
            }
            for (wid, mut held) in state.rpc_held_modifiers.drain() {
                let evs = held.drain_release_events();
                if !evs.is_empty() {
                    releases.push((wid, evs));
                }
            }
            let host_gen = state.generation.take();
            match host_gen {
                Some(mut g) => {
                    g.cancel_watchdog();
                    (Some(g.host), ids, releases, g.is_local)
                }
                None => (
                    self.override_host.clone(),
                    ids,
                    releases,
                    self.override_host.is_some(),
                ),
            }
        };

        if had_desktop_viewers {
            self.rt
                .publish(DesktopViewingEvent::DesktopViewingChanged {
                    active_viewers: 0,
                    displays: Vec::new(),
                })
                .await;
        }

        if let Some(host) = host_to_close {
            for (wid, evs) in pending_releases {
                for ev in evs {
                    let _ = host.send_input(&wid, ev).await;
                }
            }
            for id in stream_ids {
                let _ = host.close_stream(&id).await;
            }
            if is_local && let Err(e) = host.shutdown().await {
                tracing::debug!(error = %e, "window_hub: local host shutdown error");
            }
        }
    }

    // -----------------------------------------------------------------------
    // High-level operations used by ScreensApi RPC, ShowWindowTool, WS, ALPN
    // -----------------------------------------------------------------------

    /// Snapshot active local whole-desktop viewers `(count, sorted_display_ids)`.
    async fn active_desktop_viewers(&self) -> (u32, Vec<String>) {
        let state = self.state.lock().await;
        let mut count = 0u32;
        let mut displays = std::collections::BTreeSet::new();
        for entry in state.active_streams.values() {
            if !entry.remote_mesh && entry.window_id.is_display() {
                count = count.saturating_add(1);
                displays.insert(entry.window_id.to_string());
            }
        }
        (count, displays.into_iter().collect())
    }

    async fn publish_desktop_viewing_changed(&self) {
        let (active_viewers, displays) = self.active_desktop_viewers().await;
        self.rt
            .publish(DesktopViewingEvent::DesktopViewingChanged {
                active_viewers,
                displays,
            })
            .await;
    }

    /// Inspect whether whole-desktop viewing is available on this host, its attached displays,
    /// OS capture/input permissions, and live viewer count (`desktop_status` RPC).
    ///
    /// When `prompt_permission` is `true` and capture permission is missing, asks the host
    /// driver to surface the OS permission prompt on this node.
    pub async fn desktop_status(
        self: &Arc<Self>,
        caller: CallerKind,
        prompt_permission: bool,
    ) -> Result<DesktopStatus, HostError> {
        let (viewing_count, _) = self.active_desktop_viewers().await;
        let policy_interactive = match check_read_policy(caller, self.cfg.remote_windows) {
            Ok(i) => i,
            Err(HostError::PermissionDenied(msg)) if caller == CallerKind::RemoteOwner => {
                return Ok(DesktopStatus {
                    available: false,
                    has_display: true,
                    capture_permission: false,
                    input_permission: false,
                    interactive: false,
                    reason: Some(msg),
                    platform: None,
                    displays: Vec::new(),
                    viewing_count,
                });
            }
            Err(e) => return Err(e),
        };

        let (_gen_id, host, _dpid) = match self.acquire_host().await {
            Ok(h) => h,
            Err(e) => {
                return Ok(DesktopStatus {
                    available: false,
                    has_display: false,
                    capture_permission: false,
                    input_permission: false,
                    interactive: false,
                    reason: Some(e.to_string()),
                    platform: None,
                    displays: Vec::new(),
                    viewing_count,
                });
            }
        };

        let platform = Some(host.platform());
        let perm =
            host.capture_permission(prompt_permission)
                .await
                .unwrap_or(CapturePermissionState {
                    capture_granted: false,
                    input_granted: false,
                    reason: Some("Could not check screen capture permission".to_owned()),
                });
        let displays = host.list_displays().await.unwrap_or_default();
        let has_display = !displays.is_empty();
        let available = has_display && perm.capture_granted;
        let reason = if !has_display {
            Some(
                perm.reason
                    .unwrap_or_else(|| "No display attached on this node".to_owned()),
            )
        } else if !perm.capture_granted {
            Some(perm.reason.unwrap_or_else(|| {
                "Screen capture permission is not granted on this node".to_owned()
            }))
        } else {
            None
        };

        Ok(DesktopStatus {
            available,
            has_display,
            capture_permission: perm.capture_granted,
            input_permission: perm.input_granted,
            interactive: available && policy_interactive && perm.input_granted,
            reason,
            platform,
            displays,
            viewing_count,
        })
    }

    /// Immediately disconnect all active whole-desktop viewer streams on this node (invoked from
    /// the local viewing indicator pill or tray menu). Returns how many streams were closed.
    pub async fn stop_all_desktop_streams(self: &Arc<Self>) -> u32 {
        let target_ids: Vec<String> = {
            let state = self.state.lock().await;
            state
                .active_streams
                .iter()
                .filter(|(_, entry)| !entry.remote_mesh && entry.window_id.is_display())
                .map(|(sid, _)| sid.clone())
                .collect()
        };
        if target_ids.is_empty() {
            return 0;
        }
        let revoked_frame = Frame::closed(REASON_REVOKED).ok();
        {
            let state = self.state.lock().await;
            for sid in &target_ids {
                if let Some(entry) = state.active_streams.get(sid)
                    && let (Some(tx), Some(frame)) = (&entry.close_tx, &revoked_frame)
                {
                    let _ = tx.push(frame.clone());
                }
            }
        }
        let mut stopped = 0u32;
        for sid in target_ids {
            if self.teardown_active_stream(&sid).await {
                stopped = stopped.saturating_add(1);
            }
        }
        stopped
    }

    /// Raw local window list including self flags (used by `show_window` to distinguish
    /// "refused: cannot open theuth's own window" from "window not found").
    pub async fn list_windows_with_self_flag(
        self: &Arc<Self>,
        app_filter: Option<&str>,
    ) -> Result<Vec<(WindowInfo, bool)>, HostError> {
        let (_gen_id, host, driver_pid) = self.acquire_host().await?;
        let raw = host.list_windows(app_filter).await?;
        let mut out = Vec::with_capacity(raw.len());
        for info in raw {
            let is_self = self.is_self_window_live_checked(&info, driver_pid).await;
            out.push((info, is_self));
        }
        Ok(out)
    }

    /// List non-self discoverable native windows on this host (240 §3.2 `window_list`).
    pub async fn list_windows(
        self: &Arc<Self>,
        app_filter: Option<&str>,
        caller: CallerKind,
    ) -> Result<Vec<WindowSummary>, HostError> {
        let _interactive = check_read_policy(caller, self.cfg.remote_windows)?;
        let items = self.list_windows_with_self_flag(app_filter).await?;
        Ok(items
            .into_iter()
            .filter_map(|(info, is_self)| (!is_self).then(|| info.into_summary()))
            .collect())
    }

    /// Open a local or remote-mesh window stream for `window_open` JSON-RPC (240 §3.2).
    ///
    /// Strictly for `CallerKind::Local`, allocating a single-use loopback WebSocket grant
    /// (`ws_url: Some(...)`). Remote owner devices must open streams over Link Noise Mode 4
    /// (`open_remote_window`) or mesh `ALPN_WINDOW` so JSON-RPC never leaks an orphan capture
    /// without a binary channel.
    pub async fn open_window_rpc(
        self: &Arc<Self>,
        req: WindowOpenReq,
        caller: CallerKind,
        remote_peer: Option<replica::PeerId>,
    ) -> Result<WindowOpenReply, HostError> {
        let _interactive = check_read_policy(caller, self.cfg.remote_windows)?;
        if caller != CallerKind::Local {
            return Err(HostError::PermissionDenied(
                "remote window streams must be opened over Link Mode 4 or ALPN_WINDOW, not JSON-RPC window_open"
                    .to_owned(),
            ));
        }

        // Bind loopback WS listener BEFORE opening any host/mesh capture so bind failures never leak a stream.
        let addr = self.ensure_ws_server().await?;

        if let Some(peer) = remote_peer {
            #[cfg(not(target_os = "ios"))]
            {
                let mut bare_req = req;
                let (_, bare_wid) = split_engine_prefix(&bare_req.window_id);
                bare_req.window_id = bare_wid.to_owned();
                bare_req.engine = None;

                let bridged = self.open_mesh_stream(&peer, bare_req).await?;
                let mut reply = bridged.reply;
                let local_stream_id = format!(
                    "mesh-{}",
                    self.next_bridge_id.fetch_add(1, Ordering::Relaxed)
                );
                let cancel = self.shutdown.child_token();
                let ws_url = self.allocate_ws_grant(
                    addr,
                    local_stream_id.clone(),
                    cancel.clone(),
                    WsStreamBackend::Mesh {
                        interactive: reply.interactive,
                        outbound: bridged.outbound,
                        inbound: bridged.inbound,
                    },
                );
                let parsed_wid = reply
                    .stream_id
                    .parse::<WindowId>()
                    .unwrap_or(WindowId::Wayland(local_stream_id.clone()));
                self.state.lock().await.active_streams.insert(
                    local_stream_id.clone(),
                    ActiveStreamEntry {
                        window_id: parsed_wid,
                        host_gen_id: 0,
                        remote_mesh: true,
                        is_browser: false,
                        held_modifiers: HeldModifiers::default(),
                        cancel,
                        close_tx: None,
                    },
                );
                reply.stream_id = local_stream_id;
                reply.ws_url = Some(ws_url);
                return Ok(reply);
            }
            #[cfg(target_os = "ios")]
            {
                let _ = peer;
                return Err(HostError::UnsupportedPlatform(
                    "mesh ALPN_WINDOW dialing is unavailable on iOS".to_owned(),
                ));
            }
        }

        let opened = self.open_local_stream_session(req, caller).await?;
        let mut reply = opened.reply;
        let ws_url = self.allocate_ws_grant(
            addr,
            opened.stream_id.clone(),
            opened.cancel,
            WsStreamBackend::Local {
                window_id: opened.window_id,
                caller,
                interactive: opened.interactive,
                outbound: opened.outbound,
            },
        );
        reply.ws_url = Some(ws_url);
        Ok(reply)
    }

    /// Close a stream by `stream_id` if tracked locally (returns `true` if found locally).
    /// Also releases any modifier keys held by the closing stream.
    pub async fn close_local_stream_if_present(
        self: &Arc<Self>,
        stream_id: &str,
        caller: CallerKind,
    ) -> Result<bool, HostError> {
        let _interactive = check_read_policy(caller, self.cfg.remote_windows)?;
        Ok(self.teardown_active_stream(stream_id).await)
    }

    /// Internal teardown helper used by explicit close, WS/ALPN/Mode-4 disconnects,
    /// pump exit, and expired grant reaping. Always removes the `active_streams` entry,
    /// releases held modifiers via synthetic `KeyUp`, and closes the underlying host stream.
    async fn teardown_active_stream(self: &Arc<Self>, stream_id: &str) -> bool {
        // Drop unredeemed WS grant if still waiting.
        if let Ok(mut grants) = self.grants.lock()
            && let Some(g) = grants.remove(stream_id)
        {
            g.cancel.cancel();
        }

        let (entry, release_events) = {
            let mut state = self.state.lock().await;
            let Some(mut entry) = state.active_streams.remove(stream_id) else {
                return false;
            };
            let mut releases = entry.held_modifiers.drain_release_events();
            let other_active_for_wid = state
                .active_streams
                .values()
                .any(|e| !e.remote_mesh && e.window_id == entry.window_id);
            if !entry.remote_mesh
                && !other_active_for_wid
                && let Some(mut rpc_held) = state.rpc_held_modifiers.remove(&entry.window_id)
            {
                releases.extend(rpc_held.drain_release_events());
            }
            (entry, releases)
        };

        if let Some(tx) = &entry.close_tx {
            tx.close();
        }
        entry.cancel.cancel();
        if !entry.remote_mesh
            && let Ok((_gen_id, host, _dpid)) = self.acquire_host().await
        {
            for ev in release_events {
                let _ = host.send_input(&entry.window_id, ev).await;
            }
            let _ = host.close_stream(stream_id).await;
        }
        if !entry.remote_mesh && entry.window_id.is_display() {
            self.publish_desktop_viewing_changed().await;
        }
        true
    }

    /// Explicit `window_close` on this host (240 §3.2).
    pub async fn close_stream(
        self: &Arc<Self>,
        stream_id: &str,
        caller: CallerKind,
    ) -> Result<(), HostError> {
        if self
            .close_local_stream_if_present(stream_id, caller)
            .await?
        {
            return Ok(());
        }
        // Idempotent fallback to host in case host tracks it directly.
        let (_gen_id, host, _dpid) = self.acquire_host().await?;
        match host.close_stream(stream_id).await {
            Ok(()) | Err(HostError::StreamNotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Deliver one [`WindowInputEvent`] to `window_id` enforcing policy, self-window refusal,
    /// design 210 §7.2 human-only guard, and held-modifier-aware dangerous-chord filter (240 §3.2).
    pub async fn send_input(
        self: &Arc<Self>,
        window_id: &WindowId,
        event: WindowInputEvent,
        caller: CallerKind,
    ) -> Result<WindowInputReply, HostError> {
        self.send_input_for_stream(None, window_id, event, caller)
            .await
    }

    async fn check_and_record_input(
        &self,
        stream_id: Option<&str>,
        window_id: &WindowId,
        event: &WindowInputEvent,
        platform: HostPlatform,
    ) -> Result<(), HostError> {
        let mut state = self.state.lock().await;
        let mut extra_held = KeyModifiers::default();
        for (sid, entry) in &state.active_streams {
            if !entry.remote_mesh
                && &entry.window_id == window_id
                && stream_id != Some(sid.as_str())
            {
                extra_held = extra_held.union(entry.held_modifiers.modifiers());
            }
        }
        if let Some(sid) = stream_id
            && state.active_streams.contains_key(sid)
        {
            if let Some(rpc_held) = state.rpc_held_modifiers.get(window_id) {
                extra_held = extra_held.union(rpc_held.modifiers());
            }
            let entry = state
                .active_streams
                .get_mut(sid)
                .expect("verified active stream exists");
            entry
                .held_modifiers
                .check_and_apply_with_extra(event, extra_held, platform)
        } else {
            let res = state
                .rpc_held_modifiers
                .entry(window_id.clone())
                .or_default()
                .check_and_apply_with_extra(event, extra_held, platform);
            if state
                .rpc_held_modifiers
                .get(window_id)
                .is_some_and(HeldModifiers::is_empty)
            {
                state.rpc_held_modifiers.remove(window_id);
            }
            res
        }
    }

    async fn send_input_for_stream(
        self: &Arc<Self>,
        stream_id: Option<&str>,
        window_id: &WindowId,
        event: WindowInputEvent,
        caller: CallerKind,
    ) -> Result<WindowInputReply, HostError> {
        check_mutate_policy(caller, self.cfg.remote_windows)?;
        refuse_while_human_only()
            .await
            .map_err(HostError::PermissionDenied)?;
        let (_gen_id, host, driver_pid) = self.acquire_host().await?;
        self.reject_if_self_window(&host, driver_pid, window_id)
            .await?;
        self.check_and_record_input(stream_id, window_id, &event, host.platform())
            .await?;
        host.send_input(window_id, event).await
    }

    /// Best-effort resize of `window_id` enforcing policy, self-window refusal, and human-only guard.
    pub async fn resize_window(
        self: &Arc<Self>,
        window_id: &WindowId,
        width: f64,
        height: f64,
        caller: CallerKind,
    ) -> Result<WindowResizeResult, HostError> {
        check_mutate_policy(caller, self.cfg.remote_windows)?;
        refuse_while_human_only()
            .await
            .map_err(HostError::PermissionDenied)?;
        let (_gen_id, host, driver_pid) = self.acquire_host().await?;
        self.reject_if_self_window(&host, driver_pid, window_id)
            .await?;
        let res = host.resize_window(window_id, width, height).await?;
        // Force a fresh IDR after resize so clients converge cleanly (240 §2.3, §3.2).
        let _ = host.request_idr(window_id).await;
        Ok(res)
    }

    /// Focus/raise `window_id` (optionally popping out back to main display), then, when
    /// `warp_to` is set, warp the host pointer into it. The warp is best-effort: a failure is
    /// logged and never fails the focus.
    pub async fn focus_window(
        self: &Arc<Self>,
        window_id: &WindowId,
        pop_out: bool,
        warp_to: Option<PointerTarget>,
        caller: CallerKind,
    ) -> Result<(), HostError> {
        check_mutate_policy(caller, self.cfg.remote_windows)?;
        refuse_while_human_only()
            .await
            .map_err(HostError::PermissionDenied)?;
        let (_gen_id, host, driver_pid) = self.acquire_host().await?;
        self.reject_if_self_window(&host, driver_pid, window_id)
            .await?;
        host.focus_window(window_id, pop_out).await?;
        if let Some(target) = warp_to
            && let Err(e) = host.warp_pointer(window_id, target).await
        {
            tracing::warn!(error = %e, window_id = %window_id, "pointer warp after focus failed");
        }
        Ok(())
    }

    /// Switch input control mode (`pid` ↔ `hid`), clamping to `hid` when `!capabilities.background_input`.
    pub async fn set_control_mode(
        self: &Arc<Self>,
        window_id: &WindowId,
        mode: ControlMode,
        caller: CallerKind,
    ) -> Result<ControlModeReply, HostError> {
        check_mutate_policy(caller, self.cfg.remote_windows)?;
        refuse_while_human_only()
            .await
            .map_err(HostError::PermissionDenied)?;
        let (_gen_id, host, driver_pid) = self.acquire_host().await?;
        self.reject_if_self_window(&host, driver_pid, window_id)
            .await?;
        let mut reply = host.set_control_mode(window_id, mode).await?;
        reply.mode = reply.capabilities.clamp_control_mode(reply.mode);
        Ok(reply)
    }

    /// Force an immediate IDR keyframe on active stream(s) for `window_id`.
    pub async fn request_idr(
        self: &Arc<Self>,
        window_id: &WindowId,
        caller: CallerKind,
    ) -> Result<(), HostError> {
        let _interactive = check_read_policy(caller, self.cfg.remote_windows)?;
        let (_gen_id, host, driver_pid) = self.acquire_host().await?;
        self.reject_if_self_window(&host, driver_pid, window_id)
            .await?;
        host.request_idr(window_id).await
    }

    /// Update live stream quality parameters (`max_edge`, `fps`, `scale`).
    pub async fn update_quality(
        self: &Arc<Self>,
        window_id: &WindowId,
        quality: QualityUpdate,
        caller: CallerKind,
    ) -> Result<(), HostError> {
        let _interactive = check_read_policy(caller, self.cfg.remote_windows)?;
        let (_gen_id, host, _driver_pid) = self.acquire_host().await?;
        host.update_quality(window_id, quality).await
    }

    /// Dispatch a [`ClientControlMsg`] arriving over loopback WS, Link Mode 4, or `ALPN_WINDOW`.
    async fn handle_client_control(
        self: &Arc<Self>,
        stream_id: &str,
        window_id: &WindowId,
        caller: CallerKind,
        interactive: bool,
        msg: ClientControlMsg,
    ) -> Result<(), HostError> {
        match msg {
            ClientControlMsg::Input { event } => {
                if !interactive {
                    return Err(HostError::PermissionDenied(
                        REMOTE_INPUT_DISABLED.to_owned(),
                    ));
                }
                let _ = self
                    .send_input_for_stream(Some(stream_id), window_id, event, caller)
                    .await?;
                Ok(())
            }
            ClientControlMsg::Resize { width, height } => {
                if !interactive {
                    return Err(HostError::PermissionDenied(
                        REMOTE_INPUT_DISABLED.to_owned(),
                    ));
                }
                let _ = self.resize_window(window_id, width, height, caller).await?;
                Ok(())
            }
            ClientControlMsg::Focus { pop_out, warp_to } => {
                if !interactive {
                    return Err(HostError::PermissionDenied(
                        REMOTE_INPUT_DISABLED.to_owned(),
                    ));
                }
                self.focus_window(window_id, pop_out, warp_to, caller).await
            }
            ClientControlMsg::ControlMode { mode } => {
                if !interactive {
                    return Err(HostError::PermissionDenied(
                        REMOTE_INPUT_DISABLED.to_owned(),
                    ));
                }
                let _ = self.set_control_mode(window_id, mode, caller).await?;
                Ok(())
            }
            ClientControlMsg::RequestIdr => self.request_idr(window_id, caller).await,
            ClientControlMsg::Quality {
                max_edge,
                fps,
                scale,
            } => {
                self.update_quality(
                    window_id,
                    QualityUpdate {
                        max_edge,
                        fps,
                        scale,
                        bitrate_factor: None,
                    },
                    caller,
                )
                .await
            }
        }
    }

    async fn reject_if_self_window(
        &self,
        host: &Arc<dyn Host>,
        driver_pid: Option<u32>,
        window_id: &WindowId,
    ) -> Result<(), HostError> {
        if window_id.is_wayland_pick() || window_id.is_display() {
            return Ok(());
        }
        // Fast path: if this window is already an active verified NON-BROWSER stream, skip
        // re-listing on every 60 Hz mouse move. Browser processes NEVER take the fast path
        // because a user or agent could navigate an already-open browser tab to theuth's own UI.
        {
            let state = self.state.lock().await;
            let mut has_active = false;
            let mut is_browser = false;
            for entry in state.active_streams.values() {
                if !entry.remote_mesh && &entry.window_id == window_id {
                    has_active = true;
                    if entry.is_browser {
                        is_browser = true;
                    }
                }
            }
            if has_active && !is_browser {
                return Ok(());
            }
        }
        // Fail closed when `list_windows` errors or cannot verify a non-`wl-pick` target.
        let windows = host.list_windows(None).await?;
        let Some(info) = windows.iter().find(|w| &w.window_id == window_id) else {
            return Err(HostError::WindowNotFound(format!(
                "window `{window_id}` could not be verified in window list"
            )));
        };
        if self.is_self_window_live_checked(info, driver_pid).await {
            return Err(HostError::PermissionDenied(SELF_WINDOW_REFUSED.to_owned()));
        }
        Ok(())
    }

    async fn open_local_stream_session(
        self: &Arc<Self>,
        req: WindowOpenReq,
        caller: CallerKind,
    ) -> Result<LocalStreamOpened, HostError> {
        let interactive = check_read_policy(caller, self.cfg.remote_windows)?;
        let (_, bare_wid) = split_engine_prefix(&req.window_id);
        let window_id: WindowId = bare_wid.parse()?;

        let (gen_id, host, driver_pid) = self.acquire_host().await?;
        let mut is_browser = false;
        let is_display = window_id.is_display();
        if !window_id.is_wayland_pick() && !is_display {
            // Fail closed when `list_windows` cannot enumerate or verify a non-`wl-pick` target.
            let windows = host.list_windows(None).await?;
            let Some(info) = windows.iter().find(|w| w.window_id == window_id) else {
                return Err(HostError::WindowNotFound(format!(
                    "window `{window_id}` could not be verified in window list"
                )));
            };
            if self.is_self_window_live_checked(info, driver_pid).await {
                return Err(HostError::PermissionDenied(SELF_WINDOW_REFUSED.to_owned()));
            }
            is_browser = is_browser_app(&info.app, info.app_id.as_deref());
        }

        let stream_cfg = StreamConfig::from_req(
            &req,
            caller == CallerKind::RemoteOwner,
            self.cfg.window_hevc,
        );
        let opened = host.open_stream(&window_id, stream_cfg).await?;

        // Re-verify after open (essential for Wayland `"wl-pick"` where target is picked interactively).
        if !is_display
            && (is_theuth_app_or_id(&opened.meta.app, None)
                || title_references_own_origin(&opened.meta.title, &self.origins))
        {
            let _ = host.close_stream(&opened.meta.stream_id).await;
            return Err(HostError::PermissionDenied(SELF_WINDOW_REFUSED.to_owned()));
        }
        if !is_display && is_browser_app(&opened.meta.app, None) {
            is_browser = true;
        }
        if window_id.is_wayland_pick()
            && let Ok(windows) = host.list_windows(None).await
            && let Some(info) = windows
                .iter()
                .find(|w| w.window_id == opened.meta.window_id)
        {
            if is_browser_app(&info.app, info.app_id.as_deref()) {
                is_browser = true;
            }
            if self.is_self_window_live_checked(info, driver_pid).await {
                let _ = host.close_stream(&opened.meta.stream_id).await;
                return Err(HostError::PermissionDenied(SELF_WINDOW_REFUSED.to_owned()));
            }
        }

        let driver_host = host.driver_host();
        let resolved_wid = opened.meta.window_id.clone();
        let stream_id = opened.meta.stream_id.clone();
        let reply = opened.meta.into_open_reply(None, interactive, driver_host);

        let (tx, rx) = bounded_frame_queue(MAX_QUEUED_FRAMES);
        let cancel = self.shutdown.child_token();

        {
            let mut state = self.state.lock().await;
            state.active_streams.insert(
                stream_id.clone(),
                ActiveStreamEntry {
                    window_id: resolved_wid.clone(),
                    host_gen_id: gen_id,
                    remote_mesh: false,
                    is_browser,
                    held_modifiers: HeldModifiers::default(),
                    cancel: cancel.clone(),
                    close_tx: Some(tx.clone()),
                },
            );
        }
        if resolved_wid.is_display() {
            self.publish_desktop_viewing_changed().await;
        }

        // Spawn bounded backpressure pump with bitrate step-down/recovery + IDR trigger (240 §3.6).
        let hub = Arc::clone(self);
        let pump_host = Arc::clone(&host);
        let pump_wid = resolved_wid.clone();
        let pump_sid = stream_id.clone();
        let pump_cancel = cancel.clone();
        let mut host_rx = opened.frames;
        tokio::spawn(async move {
            let mut last_drop_at: Option<Instant> = None;
            let mut last_step_down_at: Option<Instant> = None;
            let mut last_recover_at = Instant::now();
            let mut bitrate_scale: f32 = 1.0;

            loop {
                let maybe_frame = tokio::select! {
                    () = pump_cancel.cancelled() => None,
                    f = host_rx.recv() => f,
                };
                let Some(frame) = maybe_frame else {
                    break;
                };
                match tx.push(frame) {
                    PushOutcome::Enqueued => {
                        let now = Instant::now();
                        if bitrate_scale < 0.999
                            && last_drop_at
                                .is_none_or(|d| now.duration_since(d) >= BITRATE_RECOVER_INTERVAL)
                            && now.duration_since(last_recover_at) >= BITRATE_RECOVER_INTERVAL
                        {
                            bitrate_scale = (bitrate_scale * BITRATE_RECOVER_STEP).min(1.0);
                            last_recover_at = now;
                            let _ = pump_host
                                .update_quality(
                                    &pump_wid,
                                    QualityUpdate {
                                        bitrate_factor: Some(BITRATE_RECOVER_STEP),
                                        ..Default::default()
                                    },
                                )
                                .await;
                        }
                    }
                    PushOutcome::Overflow { dropped } => {
                        let now = Instant::now();
                        last_drop_at = Some(now);
                        if last_step_down_at.is_none_or(|t| now.duration_since(t) >= DROP_COOLDOWN)
                        {
                            last_step_down_at = Some(now);
                            bitrate_scale = (bitrate_scale * BITRATE_STEP_DOWN).max(0.25);
                            tracing::debug!(
                                stream_id = %pump_sid,
                                dropped,
                                bitrate_scale,
                                "window_hub: sender queue overflow; stepping down bitrate and forcing IDR"
                            );
                            let _ = pump_host
                                .update_quality(
                                    &pump_wid,
                                    QualityUpdate {
                                        bitrate_factor: Some(BITRATE_STEP_DOWN),
                                        ..Default::default()
                                    },
                                )
                                .await;
                            let _ = pump_host.request_idr(&pump_wid).await;
                        }
                    }
                    PushOutcome::Closed => break,
                }
            }

            tx.close();
            let _ = hub.teardown_active_stream(&pump_sid).await;
        });

        Ok(LocalStreamOpened {
            reply,
            window_id: resolved_wid,
            stream_id,
            outbound: rx,
            cancel,
            interactive,
        })
    }

    // -----------------------------------------------------------------------
    // Loopback binary WebSocket server (127.0.0.1:0, single-use 32-byte grants)
    // -----------------------------------------------------------------------

    async fn ensure_ws_server(self: &Arc<Self>) -> Result<SocketAddr, HostError> {
        let hub = Arc::clone(self);
        self.ws_addr
            .get_or_try_init(|| async move {
                let listener = TcpListener::bind("127.0.0.1:0").await?;
                let addr = listener.local_addr()?;
                let shutdown = hub.shutdown.clone();
                let accept_hub = Arc::clone(&hub);
                tokio::spawn(async move {
                    loop {
                        let accepted = tokio::select! {
                            () = shutdown.cancelled() => break,
                            res = listener.accept() => res,
                        };
                        match accepted {
                            Ok((tcp, _peer_addr)) => {
                                let conn_hub = Arc::clone(&accept_hub);
                                tokio::spawn(async move {
                                    if let Err(e) = handle_ws_tcp(conn_hub, tcp).await {
                                        tracing::debug!(
                                            error = %e,
                                            "window_hub: loopback WS connection ended"
                                        );
                                    }
                                });
                            }
                            Err(e) => {
                                tracing::warn!(
                                    error = %e,
                                    "window_hub: loopback WS accept error"
                                );
                            }
                        }
                    }
                });
                tracing::debug!(%addr, "window_hub: loopback binary WS server bound");
                Ok(addr)
            })
            .await
            .copied()
    }

    fn allocate_ws_grant(
        self: &Arc<Self>,
        addr: SocketAddr,
        stream_id: String,
        cancel: CancellationToken,
        backend: WsStreamBackend,
    ) -> String {
        let raw_grant: [u8; 32] = rand::random();
        let grant = hex::encode(raw_grant);
        let now = Instant::now();
        let expires_at = now + WS_GRANT_TTL;

        let expired_entries: Vec<(String, CancellationToken, WsStreamBackend)> = {
            let mut grants = self
                .grants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let expired_keys: Vec<String> = grants
                .iter()
                .filter(|(_, pending)| pending.expires_at <= now)
                .map(|(k, _)| k.clone())
                .collect();
            let mut expired = Vec::with_capacity(expired_keys.len());
            for key in expired_keys {
                if let Some(pending) = grants.remove(&key) {
                    expired.push((pending.stream_id, pending.cancel, pending.backend));
                }
            }
            grants.insert(
                stream_id.clone(),
                PendingGrant {
                    grant: grant.clone(),
                    expires_at,
                    stream_id: stream_id.clone(),
                    cancel: cancel.clone(),
                    backend,
                },
            );
            expired
        };
        if !expired_entries.is_empty() {
            let hub = Arc::clone(self);
            tokio::spawn(async move {
                for (sid, c, backend) in expired_entries {
                    c.cancel();
                    drop(backend);
                    let _ = hub.teardown_active_stream(&sid).await;
                }
            });
        }

        // Reap unredeemed grant after WS_GRANT_TTL so streams and active_streams entries never leak.
        let hub = Arc::clone(self);
        let sid_for_reap = stream_id.clone();
        let hub_shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = hub_shutdown.cancelled() => {}
                () = tokio::time::sleep(WS_GRANT_TTL + Duration::from_secs(1)) => {}
            }
            let expired = {
                let mut grants = hub
                    .grants
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if grants
                    .get(&sid_for_reap)
                    .is_some_and(|p| p.expires_at <= Instant::now() || hub_shutdown.is_cancelled())
                {
                    grants.remove(&sid_for_reap)
                } else {
                    None
                }
            };
            if let Some(pending) = expired {
                pending.cancel.cancel();
                drop(pending.backend);
                let _ = hub.teardown_active_stream(&pending.stream_id).await;
            }
        });

        format!(
            "ws://127.0.0.1:{}/window/{stream_id}?grant={grant}",
            addr.port()
        )
    }

    /// Reap all currently expired unredeemed WS grants, cancelling them, dropping their backends,
    /// and removing their `active_streams` entries.
    #[cfg(test)]
    async fn reap_expired_grants(self: &Arc<Self>) -> usize {
        let now = Instant::now();
        let expired: Vec<PendingGrant> = {
            let mut grants = self
                .grants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let keys: Vec<String> = grants
                .iter()
                .filter(|(_, p)| p.expires_at <= now)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter().filter_map(|k| grants.remove(&k)).collect()
        };
        let count = expired.len();
        for pending in expired {
            pending.cancel.cancel();
            drop(pending.backend);
            let _ = self.teardown_active_stream(&pending.stream_id).await;
        }
        count
    }

    // -----------------------------------------------------------------------
    // Mesh ALPN_WINDOW ("theuth/window/1") server & client (240 §3.7)
    // -----------------------------------------------------------------------

    /// Serve an inbound `ALPN_WINDOW` (`"theuth/window/1"`) QUIC connection from a paired mesh peer.
    ///
    /// Wire protocol (§3.7):
    /// - Stream 0 (client-opened bidi): `u32 BE` len + JSON `WindowOpenReq` → `WindowOpenAck`,
    ///   then `ClientControlMsg` (client→server) and `ServerControlMsg` (server→client).
    /// - Server-opened uni streams (1 per `gop_id`): 32-byte binary frames (`VideoConfig`,
    ///   `VideoKey`, `VideoDelta`, or `JpegFrame`). Calls `SendStream::reset(0u32.into())` on
    ///   stalled GOPs on backpressure overflow.
    #[cfg(not(target_os = "ios"))]
    pub async fn handle_alpn_connection(
        self: Arc<Self>,
        peer: replica::PeerId,
        conn: iroh::endpoint::Connection,
    ) {
        if let Err(e) = self.serve_alpn_connection_inner(&peer, &conn).await {
            tracing::debug!(%peer, error = %e, "window_hub: ALPN_WINDOW connection ended");
        }
    }

    #[cfg(not(target_os = "ios"))]
    async fn serve_alpn_connection_inner(
        self: &Arc<Self>,
        peer: &replica::PeerId,
        conn: &iroh::endpoint::Connection,
    ) -> anyhow::Result<()> {
        let (mut ctrl_send, mut ctrl_recv) =
            tokio::time::timeout(ALPN_HANDSHAKE_TIMEOUT, conn.accept_bi())
                .await
                .map_err(|_| anyhow::anyhow!("ALPN_WINDOW accept_bi handshake timed out"))??;
        let Some(mut req) = tokio::time::timeout(
            ALPN_HANDSHAKE_TIMEOUT,
            read_quinn_json::<winstream::WindowOpenReq>(&mut ctrl_recv),
        )
        .await
        .map_err(|_| anyhow::anyhow!("ALPN_WINDOW open request handshake timed out"))??
        else {
            return Ok(());
        };
        // Never forward a second hop across the mesh.
        req.engine = None;

        let opened = match self
            .open_local_stream_session(req, CallerKind::RemoteOwner)
            .await
        {
            Ok(o) => o,
            Err(e) => {
                let _ = tokio::time::timeout(
                    ALPN_HANDSHAKE_TIMEOUT,
                    write_quinn_json(
                        &mut ctrl_send,
                        &winstream::WindowOpenAck::err(e.to_string()),
                    ),
                )
                .await;
                let _ = ctrl_send.finish();
                return Ok(());
            }
        };

        let stream_id = opened.stream_id.clone();
        let window_id = opened.window_id.clone();
        let interactive = opened.interactive;
        let cancel = opened.cancel.clone();

        // Install a RAII cleanup guard immediately after opening so every early return or
        // external task abort cancels and tears down the stream without leaking capture/vdisplay.
        let mut cleanup_guard =
            StreamCleanupGuard::new(Arc::clone(self), stream_id.clone(), cancel.clone());

        let mut reply = opened.reply;
        reply.ws_url = None;
        let ack_res = tokio::time::timeout(
            ALPN_HANDSHAKE_TIMEOUT,
            write_quinn_json(&mut ctrl_send, &winstream::WindowOpenAck::ok(reply)),
        )
        .await;
        if !matches!(ack_res, Ok(Ok(()))) {
            let _ = ctrl_send.finish();
            cancel.cancel();
            cleanup_guard.disarm();
            let _ = self.teardown_active_stream(&stream_id).await;
            return match ack_res {
                Ok(Err(e)) => Err(e),
                Err(_) => Err(anyhow::anyhow!("ALPN_WINDOW open ack write timed out")),
                Ok(Ok(())) => unreachable!(),
            };
        }

        let ctrl_send = Arc::new(Mutex::new(ctrl_send));

        // Task A: inbound ClientControlMsg on bidi stream 0.
        let in_hub = Arc::clone(self);
        let in_sid = stream_id.clone();
        let in_wid = window_id.clone();
        let in_ctrl_send = Arc::clone(&ctrl_send);
        let in_cancel = cancel.clone();
        let in_task = tokio::spawn(async move {
            loop {
                let maybe_msg = tokio::select! {
                    () = in_cancel.cancelled() => break,
                    res = read_quinn_json::<ClientControlMsg>(&mut ctrl_recv) => match res {
                        Ok(Some(m)) => m,
                        Ok(None) | Err(_) => break,
                    },
                };
                if let Err(e) = in_hub
                    .handle_client_control(
                        &in_sid,
                        &in_wid,
                        CallerKind::RemoteOwner,
                        interactive,
                        maybe_msg,
                    )
                    .await
                {
                    let err_msg = winstream::ServerControlMsg::Error(ErrorPayload {
                        message: e.to_string(),
                        recoverable: true,
                        code: None,
                    });
                    let mut guard = in_ctrl_send.lock().await;
                    if write_quinn_json(&mut guard, &err_msg).await.is_err() {
                        break;
                    }
                }
            }
            in_cancel.cancel();
        });
        cleanup_guard.set_abort_handle(in_task.abort_handle());

        // Task B: outbound media (1 uni stream per GOP) + control (ServerControlMsg on bidi stream 0).
        let mut outbound = opened.outbound;
        let mut current_uni: Option<(u32, iroh::endpoint::SendStream)> = None;
        let mut last_video_config: Option<Frame> = None;
        let mut loop_err: Option<anyhow::Error> = None;

        while let Some(frame) = tokio::select! {
            () = cancel.cancelled() => None,
            f = outbound.recv() => f,
        } {
            if outbound.take_overflow_reset()
                && let Some((_, mut prev)) = current_uni.take()
            {
                let _ = prev.reset(0u32.into());
            }

            match frame.header.frame_type {
                FrameType::Geometry => {
                    if let Ok(geom) = serde_json::from_slice::<GeometryPayload>(&frame.payload) {
                        let mut guard = ctrl_send.lock().await;
                        if write_quinn_json(
                            &mut guard,
                            &winstream::ServerControlMsg::Geometry(geom),
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                    }
                }
                FrameType::Closed => {
                    if let Ok(closed) = serde_json::from_slice::<ClosedPayload>(&frame.payload) {
                        let mut guard = ctrl_send.lock().await;
                        let _ = write_quinn_json(
                            &mut guard,
                            &winstream::ServerControlMsg::Closed(closed),
                        )
                        .await;
                    }
                    break;
                }
                FrameType::Error => {
                    if let Ok(err_p) = serde_json::from_slice::<ErrorPayload>(&frame.payload) {
                        let mut guard = ctrl_send.lock().await;
                        if write_quinn_json(&mut guard, &winstream::ServerControlMsg::Error(err_p))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                FrameType::VideoConfig => {
                    last_video_config = Some(frame.clone());
                    if let Some((gop_id, ref mut send)) = current_uni
                        && gop_id == frame.header.gop_id
                        && write_quinn_frame(send, &frame).await.is_err()
                        && let Some((_, mut prev)) = current_uni.take()
                    {
                        let _ = prev.reset(0u32.into());
                    }
                }
                FrameType::VideoKey => {
                    if let Some((_, mut prev)) = current_uni.take() {
                        // Finish cleanly on normal GOP rollover; reset if peer stalled.
                        if prev.finish().is_err() {
                            let _ = prev.reset(0u32.into());
                        }
                    }
                    let mut uni = match conn.open_uni().await {
                        Ok(u) => u,
                        Err(e) => {
                            loop_err = Some(e.into());
                            break;
                        }
                    };
                    if let Some(cfg_frame) = &last_video_config
                        && write_quinn_frame(&mut uni, cfg_frame).await.is_err()
                    {
                        let _ = uni.reset(0u32.into());
                        break;
                    }
                    if write_quinn_frame(&mut uni, &frame).await.is_err() {
                        let _ = uni.reset(0u32.into());
                        break;
                    }
                    current_uni = Some((frame.header.gop_id, uni));
                }
                FrameType::VideoDelta => {
                    if let Some((gop_id, ref mut send)) = current_uni
                        && gop_id == frame.header.gop_id
                        && write_quinn_frame(send, &frame).await.is_err()
                        && let Some((_, mut prev)) = current_uni.take()
                    {
                        let _ = prev.reset(0u32.into());
                    }
                }
                FrameType::JpegFrame => {
                    let need_new = current_uni
                        .as_ref()
                        .is_none_or(|(g, _)| *g != frame.header.gop_id);
                    if need_new {
                        if let Some((_, mut prev)) = current_uni.take() {
                            let _ = prev.finish();
                        }
                        let uni = match conn.open_uni().await {
                            Ok(u) => u,
                            Err(e) => {
                                loop_err = Some(e.into());
                                break;
                            }
                        };
                        current_uni = Some((frame.header.gop_id, uni));
                    }
                    if let Some((_, ref mut send)) = current_uni
                        && write_quinn_frame(send, &frame).await.is_err()
                    {
                        if let Some((_, mut prev)) = current_uni.take() {
                            let _ = prev.reset(0u32.into());
                        }
                        break;
                    }
                }
                FrameType::ClientControl => {}
            }
        }

        if let Some((_, mut prev)) = current_uni.take() {
            let _ = prev.finish();
        }
        {
            let mut guard = ctrl_send.lock().await;
            let _ = guard.finish();
        }
        cancel.cancel();
        in_task.abort();
        cleanup_guard.disarm();
        let _ = self.teardown_active_stream(&stream_id).await;
        tracing::debug!(%peer, stream_id = %stream_id, "window_hub: ALPN_WINDOW stream closed");
        if let Some(err) = loop_err {
            return Err(err);
        }
        Ok(())
    }

    /// Dial a paired mesh peer over `ALPN_WINDOW` using either a registered test
    /// [`WindowMeshDialer`] or the live [`mesh::Mesh`] actor (`mesh::DialWindow`),
    /// and bridge its bidi control + uni-per-GOP media streams into a [`BridgedWindowStream`].
    #[cfg(not(target_os = "ios"))]
    pub async fn open_mesh_stream(
        &self,
        peer: &replica::PeerId,
        req: WindowOpenReq,
    ) -> Result<BridgedWindowStream, HostError> {
        let conn = if let Some(dialer) = self.rt.extension(WindowDialerSlot::default).get() {
            dialer
                .dial_window(peer)
                .await
                .map_err(|e| HostError::Unavailable(format!("dial mesh peer {peer}: {e:#}")))?
        } else {
            let mesh = kameo::actor::ActorRef::<mesh::Mesh>::lookup(mesh::MESH_ACTOR)
                .ok()
                .flatten()
                .ok_or_else(|| {
                    HostError::Unavailable(
                        "mesh plugin is not running; cannot dial remote window".to_owned(),
                    )
                })?;
            mesh.ask(mesh::DialWindow(peer.clone()))
                .await
                .map_err(|e| HostError::Unavailable(format!("dial mesh peer {peer}: {e}")))?
        };
        Self::bridge_mesh_connection(conn, req).await
    }

    /// Client half of the `ALPN_WINDOW` protocol over an already-connected `iroh::endpoint::Connection`.
    #[cfg(not(target_os = "ios"))]
    pub async fn bridge_mesh_connection(
        conn: iroh::endpoint::Connection,
        mut req: WindowOpenReq,
    ) -> Result<BridgedWindowStream, HostError> {
        req.engine = None;
        let (mut ctrl_send, mut ctrl_recv) =
            tokio::time::timeout(ALPN_HANDSHAKE_TIMEOUT, conn.open_bi())
                .await
                .map_err(|_| HostError::Unavailable("ALPN_WINDOW open_bi timed out".to_owned()))?
                .map_err(|e| HostError::Unavailable(format!("ALPN_WINDOW open_bi: {e}")))?;
        tokio::time::timeout(
            ALPN_HANDSHAKE_TIMEOUT,
            write_quinn_json(&mut ctrl_send, &req),
        )
        .await
        .map_err(|_| HostError::Unavailable("ALPN_WINDOW write open req timed out".to_owned()))?
        .map_err(|e| HostError::Protocol(format!("ALPN_WINDOW write open req: {e}")))?;
        let ack: winstream::WindowOpenAck =
            tokio::time::timeout(ALPN_OPEN_TIMEOUT, read_quinn_json(&mut ctrl_recv))
                .await
                .map_err(|_| HostError::Unavailable("ALPN_WINDOW open ack timed out".to_owned()))?
                .map_err(|e| HostError::Protocol(format!("ALPN_WINDOW read open ack: {e}")))?
                .ok_or_else(|| {
                    HostError::Unavailable("ALPN_WINDOW peer closed before open ack".to_owned())
                })?;
        let reply = match ack {
            winstream::WindowOpenAck::Ok { ok: true, reply } => reply,
            winstream::WindowOpenAck::Ok { ok: false, .. } => {
                return Err(HostError::Other(
                    "remote peer rejected window open".to_owned(),
                ));
            }
            winstream::WindowOpenAck::Err { error } => {
                return Err(HostError::Other(error));
            }
        };

        let (outbound_tx, outbound_rx) = mpsc::channel::<Frame>(MAX_QUEUED_FRAMES + 4);
        let (inbound_tx, mut inbound_rx) = mpsc::channel::<Frame>(32);
        let cancel = CancellationToken::new();

        // Task 1: client inbound ClientControl frames -> bidi stream 0 JSON.
        let in_cancel = cancel.clone();
        let in_conn = conn.clone();
        tokio::spawn(async move {
            while let Some(frame) = tokio::select! {
                () = in_cancel.cancelled() => None,
                f = inbound_rx.recv() => f,
            } {
                if frame.header.frame_type != FrameType::ClientControl {
                    continue;
                }
                if let Ok(msg) = serde_json::from_slice::<ClientControlMsg>(&frame.payload)
                    && write_quinn_json(&mut ctrl_send, &msg).await.is_err()
                {
                    break;
                }
            }
            let _ = ctrl_send.finish();
            in_cancel.cancel();
            in_conn.close(0u32.into(), b"client closed");
        });

        // Task 2: server ServerControlMsg on bidi stream 0 -> outbound Frame.
        let ctrl_out_tx = outbound_tx.clone();
        let ctrl_cancel = cancel.clone();
        tokio::spawn(async move {
            loop {
                let maybe_msg = tokio::select! {
                    () = ctrl_cancel.cancelled() => break,
                    res = read_quinn_json::<winstream::ServerControlMsg>(&mut ctrl_recv) => match res {
                        Ok(Some(m)) => m,
                        Ok(None) | Err(_) => break,
                    },
                };
                let frame = match maybe_msg {
                    winstream::ServerControlMsg::Geometry(g) => Frame::geometry(&g).ok(),
                    winstream::ServerControlMsg::Closed(c) => Frame::closed(c.reason).ok(),
                    winstream::ServerControlMsg::Error(e) => Frame::from_error_payload(&e).ok(),
                };
                if let Some(frame) = frame
                    && ctrl_out_tx.send(frame).await.is_err()
                {
                    break;
                }
            }
            ctrl_cancel.cancel();
        });

        // Task 3: accept server-opened uni streams (1 per GOP) and pump 32-byte frames.
        let uni_cancel = cancel.clone();
        tokio::spawn(async move {
            let latest_gop = Arc::new(AtomicU64::new(0));
            loop {
                let recv = tokio::select! {
                    () = uni_cancel.cancelled() => break,
                    res = conn.accept_uni() => match res {
                        Ok(r) => r,
                        Err(_) => break,
                    },
                };
                let out_tx = outbound_tx.clone();
                let gop_tracker = Arc::clone(&latest_gop);
                let task_cancel = uni_cancel.clone();
                tokio::spawn(async move {
                    let mut recv = recv;
                    while let Ok(Some(frame)) = tokio::select! {
                        () = task_cancel.cancelled() => Ok(None),
                        r = read_quinn_frame(&mut recv) => r,
                    } {
                        let gop = u64::from(frame.header.gop_id);
                        if frame.header.frame_type == FrameType::VideoKey {
                            gop_tracker.fetch_max(gop, Ordering::Relaxed);
                        } else if frame.header.frame_type == FrameType::VideoDelta
                            && gop < gop_tracker.load(Ordering::Relaxed)
                        {
                            // Stale GOP after rollover; stop draining this uni stream.
                            break;
                        }
                        if out_tx.send(frame).await.is_err() {
                            task_cancel.cancel();
                            break;
                        }
                    }
                });
            }
            uni_cancel.cancel();
        });

        Ok(BridgedWindowStream {
            reply,
            outbound: outbound_rx,
            inbound: inbound_tx,
        })
    }
}

/// Top-level `ALPN_WINDOW` (`"theuth/window/1"`) connection handler for Lane 5 (`mesh::WindowAlpn`
/// / `rpc-compose::acp::serve_mesh`).
///
/// Resolves the live [`WindowHub`] from the registered [`crate::Computer`] actor; if the `computer`
/// plugin is disabled or not running, answers stream 0 with `WindowOpenAck::err(...)`.
#[cfg(not(target_os = "ios"))]
pub async fn handle_window_alpn(peer: replica::PeerId, conn: iroh::endpoint::Connection) {
    let hub = match kameo::actor::ActorRef::<crate::Computer>::lookup(crate::COMPUTER_ACTOR) {
        Ok(Some(actor)) => actor.ask(crate::GetWindowHub).await.ok().map(|h| h.0),
        _ => None,
    };
    let Some(hub) = hub else {
        let _ = tokio::time::timeout(ALPN_HANDSHAKE_TIMEOUT, async {
            if let Ok((mut send, mut recv)) = conn.accept_bi().await {
                let _ = read_quinn_json::<WindowOpenReq>(&mut recv).await;
                let _ = write_quinn_json(
                    &mut send,
                    &winstream::WindowOpenAck::err("computer plugin is not running"),
                )
                .await;
                let _ = send.finish();
            }
        })
        .await;
        return;
    };
    hub.handle_alpn_connection(peer, conn).await;
}

/// [`mesh::WindowAlpn`] implementation delegating each admitted `ALPN_WINDOW` connection
/// to the live [`WindowHub`] (via [`handle_window_alpn`]).
#[cfg(not(target_os = "ios"))]
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowAlpnHandler;

#[cfg(not(target_os = "ios"))]
impl mesh::WindowAlpn for WindowAlpnHandler {
    fn accept(
        &self,
        peer: mesh::PeerId,
        conn: iroh::endpoint::Connection,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(handle_window_alpn(peer, conn))
    }
}

#[cfg(not(target_os = "ios"))]
impl mesh::WindowAlpn for WindowHub {
    fn accept(
        &self,
        peer: mesh::PeerId,
        conn: iroh::endpoint::Connection,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        match self.upgrade_self() {
            Ok(hub) => Box::pin(hub.handle_alpn_connection(peer, conn)),
            Err(_) => Box::pin(handle_window_alpn(peer, conn)),
        }
    }
}

/// Construct the [`mesh::WindowAlpn`] handler installed on [`mesh::Mesh`] via
/// `mesh::SetWindowHandler` in `rpc-compose::acp::serve_mesh` (240 §3.7, §5).
#[cfg(not(target_os = "ios"))]
#[must_use]
pub fn window_alpn_handler() -> Arc<dyn mesh::WindowAlpn> {
    Arc::new(WindowAlpnHandler)
}

/// RAII cleanup guard ensuring an active stream is always cancelled and torn down
/// on early return or external task abort (preventing leaked captures/vdisplays).
struct StreamCleanupGuard {
    hub: Option<Arc<WindowHub>>,
    stream_id: String,
    cancel: CancellationToken,
    abort_handle: Option<tokio::task::AbortHandle>,
}

impl StreamCleanupGuard {
    fn new(hub: Arc<WindowHub>, stream_id: String, cancel: CancellationToken) -> Self {
        Self {
            hub: Some(hub),
            stream_id,
            cancel,
            abort_handle: None,
        }
    }

    #[cfg(not(target_os = "ios"))]
    fn set_abort_handle(&mut self, handle: tokio::task::AbortHandle) {
        self.abort_handle = Some(handle);
    }

    fn disarm(&mut self) {
        self.hub = None;
        self.abort_handle = None;
    }
}

impl Drop for StreamCleanupGuard {
    fn drop(&mut self) {
        if let Some(hub) = self.hub.take() {
            self.cancel.cancel();
            if let Some(handle) = self.abort_handle.take() {
                handle.abort();
            }
            let stream_id = std::mem::take(&mut self.stream_id);
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    let _ = hub.teardown_active_stream(&stream_id).await;
                });
            }
        }
    }
}

// ---------------------------------------------------------------------------
// WindowBridge impl for Link Noise Mode 4 (240 §2.1, §3.7)
// ---------------------------------------------------------------------------

/// Result of resolving an `engine` specifier against this local engine and paired mesh peers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EngineTarget {
    /// Target refers to this local engine (empty, `"local"`, or matches this engine's ID or friendly name).
    Local,
    /// Target refers to a paired remote mesh peer.
    Peer(replica::PeerId),
    /// Target does not match this engine or any connected/paired mesh peer.
    NotFound,
}

/// Pure case-insensitive classifier mapping an `engine` specifier to [`EngineTarget`].
pub(crate) fn classify_engine_target(
    engine: &str,
    self_id: Option<&str>,
    self_name: Option<&str>,
    peers: &[(String, String)],
) -> EngineTarget {
    let trimmed = engine.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("local") {
        return EngineTarget::Local;
    }
    if self_id.is_some_and(|id| !id.is_empty() && id.eq_ignore_ascii_case(trimmed)) {
        return EngineTarget::Local;
    }
    if self_name.is_some_and(|name| !name.is_empty() && name.eq_ignore_ascii_case(trimmed)) {
        return EngineTarget::Local;
    }
    if let Some((id, _)) = peers
        .iter()
        .find(|(id, name)| id.eq_ignore_ascii_case(trimmed) || name.eq_ignore_ascii_case(trimmed))
    {
        return EngineTarget::Peer(replica::PeerId(id.clone()));
    }
    EngineTarget::NotFound
}

/// Resolve a mesh engine id or friendly peer name to [`EngineTarget`] (case-insensitive for
/// both self identity and paired peer names/IDs).
pub(crate) async fn resolve_engine_peer(engine: &str) -> EngineTarget {
    let trimmed = engine.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("local") {
        return EngineTarget::Local;
    }
    if mesh::self_id().is_some_and(|id| id.eq_ignore_ascii_case(trimmed)) {
        return EngineTarget::Local;
    }
    let self_name = mesh::self_name();
    if !self_name.is_empty() && self_name.eq_ignore_ascii_case(trimmed) {
        return EngineTarget::Local;
    }
    if let Ok(Some(agents)) = kameo::actor::ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
        && let Ok(store) = agents.ask(agent::DurableStore).await
        && store.engine().eq_ignore_ascii_case(trimmed)
    {
        return EngineTarget::Local;
    }

    if let Ok(Some(mesh_actor)) = kameo::actor::ActorRef::<mesh::Mesh>::lookup(mesh::MESH_ACTOR)
        && let Ok(status) = mesh_actor.ask(mesh::Status).await
    {
        let peers: Vec<(String, String)> =
            status.peers.into_iter().map(|p| (p.id.0, p.name)).collect();
        let target = classify_engine_target(
            trimmed,
            Some(&status.self_id.0),
            Some(&status.self_name),
            &peers,
        );
        if target != EngineTarget::NotFound {
            return target;
        }
    }

    let ext = jsonrpsee::Extensions::new();
    if let Ok(Some(peer)) = agent::rpc_forward::engine_peer(&ext, Some(trimmed)).await {
        return EngineTarget::Peer(peer);
    }
    EngineTarget::NotFound
}

/// Clamp `bridged.reply.interactive` against `allow_interactive` and, when the effective
/// stream is non-interactive (`view_only`), interpose a filter rejecting mutating
/// `ClientControlMsg` frames (`Input`, `Resize`, `Focus`, `ControlMode`) with a recoverable
/// `FrameType::Error` frame before they ever reach the peer.
fn clamp_bridged_interactivity(
    mut bridged: BridgedWindowStream,
    allow_interactive: bool,
) -> BridgedWindowStream {
    bridged.reply.interactive = bridged.reply.interactive && allow_interactive;
    if bridged.reply.interactive {
        return bridged;
    }

    let (in_tx, mut in_rx) = mpsc::channel::<Frame>(32);
    let (out_tx, out_rx) = mpsc::channel::<Frame>(MAX_QUEUED_FRAMES + 4);
    let mut upstream_out = bridged.outbound;
    let upstream_in = bridged.inbound;
    let err_out_tx = out_tx.clone();

    tokio::spawn(async move {
        while let Some(frame) = upstream_out.recv().await {
            if out_tx.send(frame).await.is_err() {
                break;
            }
        }
    });

    tokio::spawn(async move {
        while let Some(frame) = in_rx.recv().await {
            if frame.header.frame_type != FrameType::ClientControl {
                continue;
            }
            match serde_json::from_slice::<ClientControlMsg>(&frame.payload) {
                Ok(
                    ClientControlMsg::Input { .. }
                    | ClientControlMsg::Resize { .. }
                    | ClientControlMsg::Focus { .. }
                    | ClientControlMsg::ControlMode { .. },
                ) => {
                    if let Ok(err_frame) = Frame::error(REMOTE_INPUT_DISABLED, true) {
                        let _ = err_out_tx.try_send(err_frame);
                    }
                    continue;
                }
                Ok(ClientControlMsg::RequestIdr | ClientControlMsg::Quality { .. }) => {}
                Err(_) => {
                    if let Ok(err_frame) = Frame::error("invalid client control message", true) {
                        let _ = err_out_tx.try_send(err_frame);
                    }
                    continue;
                }
            }
            if upstream_in.send(frame).await.is_err() {
                break;
            }
        }
    });

    BridgedWindowStream {
        reply: bridged.reply,
        outbound: out_rx,
        inbound: in_tx,
    }
}

#[async_trait]
impl WindowBridge for WindowHub {
    async fn open_remote_window(
        &self,
        mut req: WindowOpenReq,
    ) -> Result<BridgedWindowStream, HostError> {
        let front_interactive =
            check_read_policy(CallerKind::RemoteOwner, self.cfg.remote_windows)?;

        let (raw_engine, bare_wid) = {
            let (prefix_engine, bare_wid) = split_engine_prefix(&req.window_id);
            let eng = req
                .engine
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("local"))
                .or_else(|| {
                    prefix_engine
                        .map(str::trim)
                        .filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("local"))
                })
                .map(str::to_owned);
            (eng, bare_wid.to_owned())
        };

        #[cfg(not(target_os = "ios"))]
        if let Some(engine_name) = raw_engine {
            match resolve_engine_peer(&engine_name).await {
                EngineTarget::Local => {
                    req.window_id = bare_wid;
                    req.engine = None;
                }
                EngineTarget::Peer(peer) => {
                    req.window_id = bare_wid;
                    req.engine = None;
                    let bridged = self.open_mesh_stream(&peer, req).await?;
                    return Ok(clamp_bridged_interactivity(bridged, front_interactive));
                }
                EngineTarget::NotFound => {
                    return Err(HostError::Unavailable(format!(
                        "remote engine `{engine_name}` not found"
                    )));
                }
            }
        }
        #[cfg(target_os = "ios")]
        if let Some(engine_name) = raw_engine {
            match resolve_engine_peer(&engine_name).await {
                EngineTarget::Local => {
                    req.window_id = bare_wid;
                    req.engine = None;
                }
                EngineTarget::Peer(_) | EngineTarget::NotFound => {
                    return Err(HostError::UnsupportedPlatform(format!(
                        "remote mesh engine `{engine_name}` is unavailable on iOS"
                    )));
                }
            }
        }

        let hub = self.upgrade_self()?;
        let bridged = hub.open_local_bridged(req, CallerKind::RemoteOwner).await?;
        Ok(clamp_bridged_interactivity(bridged, front_interactive))
    }
}

impl WindowHub {
    /// Open a local host stream as a [`BridgedWindowStream`] (bounded by `MAX_QUEUED_FRAMES`).
    pub async fn open_local_bridged(
        self: &Arc<Self>,
        req: WindowOpenReq,
        caller: CallerKind,
    ) -> Result<BridgedWindowStream, HostError> {
        let opened = self.open_local_stream_session(req, caller).await?;
        let mut reply = opened.reply;
        reply.ws_url = None;

        // Capacity 1 between BoundedFrameQueue and Mode 4 transport so TCP/Noise backpressure
        // pushes back into BoundedFrameQueue (enforcing MAX_QUEUED_FRAMES=3 delta drop + IDR).
        let (out_tx, out_rx) = mpsc::channel::<Frame>(1);
        let (in_tx, mut in_rx) = mpsc::channel::<Frame>(32);

        let cancel = opened.cancel.clone();
        let mut q_rx = opened.outbound;
        let out_cancel = cancel.clone();
        let err_out_tx = out_tx.clone();
        tokio::spawn(async move {
            while let Some(frame) = tokio::select! {
                () = out_cancel.cancelled() => None,
                f = q_rx.recv() => f,
            } {
                if out_tx.send(frame).await.is_err() {
                    break;
                }
            }
            out_cancel.cancel();
        });

        let in_hub = Arc::clone(self);
        let in_wid = opened.window_id;
        let in_sid = opened.stream_id;
        let interactive = opened.interactive;
        let in_cancel = cancel.clone();
        tokio::spawn(async move {
            while let Some(frame) = tokio::select! {
                () = in_cancel.cancelled() => None,
                f = in_rx.recv() => f,
            } {
                if frame.header.frame_type != FrameType::ClientControl {
                    continue;
                }
                if let Ok(msg) = serde_json::from_slice::<ClientControlMsg>(&frame.payload)
                    && let Err(e) = in_hub
                        .handle_client_control(&in_sid, &in_wid, caller, interactive, msg)
                        .await
                {
                    tracing::debug!(error = %e, stream_id = %in_sid, "window_hub: Mode 4 control refused");
                    if let Ok(err_frame) = Frame::error(e.to_string(), true) {
                        let _ = err_out_tx.try_send(err_frame);
                    }
                }
            }
            in_cancel.cancel();
            let _ = in_hub.teardown_active_stream(&in_sid).await;
        });

        Ok(BridgedWindowStream {
            reply,
            outbound: out_rx,
            inbound: in_tx,
        })
    }
}

// ---------------------------------------------------------------------------
// Loopback WS connection handling
// ---------------------------------------------------------------------------

fn parse_ws_target(uri: &tokio_tungstenite::tungstenite::http::Uri) -> Option<(String, String)> {
    let path = uri.path();
    let stream_id = path.strip_prefix("/window/")?;
    if stream_id.is_empty() || stream_id.contains('/') {
        return None;
    }
    let query = uri.query()?;
    let grant = query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == "grant" && !v.is_empty()).then_some(v)
    })?;
    Some((stream_id.to_owned(), grant.to_owned()))
}

fn unauthorized_response() -> ErrorResponse {
    tokio_tungstenite::tungstenite::http::Response::builder()
        .status(StatusCode::UNAUTHORIZED)
        .body(Some("unauthorized window stream grant".to_owned()))
        .expect("static HTTP 401 response")
}

async fn handle_ws_tcp(hub: Arc<WindowHub>, tcp: tokio::net::TcpStream) -> anyhow::Result<()> {
    let _ = tcp.set_nodelay(true);
    let grants = Arc::clone(&hub.grants);
    let redeemed = Arc::new(std::sync::Mutex::new(None::<PendingGrant>));
    let redeemed_cb = Arc::clone(&redeemed);
    let expired_cb_hub = Arc::clone(&hub);

    #[allow(clippy::result_large_err)]
    let ws = match tokio_tungstenite::accept_hdr_async(
        tcp,
        move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
            let Some((stream_id, provided_grant)) = parse_ws_target(req.uri()) else {
                return Err(unauthorized_response());
            };
            let mut map = grants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = Instant::now();
            let valid = map.get(&stream_id).is_some_and(|pending| {
                pending.expires_at > now
                    && constant_time_eq(pending.grant.as_bytes(), provided_grant.as_bytes())
            });
            if !valid {
                // Prune expired entry if present and remove its active_streams record.
                if map
                    .get(&stream_id)
                    .is_some_and(|pending| pending.expires_at <= now)
                    && let Some(expired) = map.remove(&stream_id)
                {
                    expired.cancel.cancel();
                    let expired_sid = expired.stream_id;
                    let expired_backend = expired.backend;
                    let cleanup_hub = Arc::clone(&expired_cb_hub);
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            drop(expired_backend);
                            let _ = cleanup_hub.teardown_active_stream(&expired_sid).await;
                        });
                    }
                }
                return Err(unauthorized_response());
            }
            // Single-use: consume the grant atomically on handshake acceptance.
            let pending = map.remove(&stream_id).expect("verified grant exists");
            *redeemed_cb
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(pending);
            Ok(resp)
        },
    )
    .await
    {
        Ok(ws) => ws,
        Err(e) => {
            // If the callback already consumed the grant before writing HTTP 101 failed,
            // clean up the stream immediately so it cannot leak.
            let maybe_pending = redeemed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(pending) = maybe_pending {
                pending.cancel.cancel();
                drop(pending.backend);
                let _ = hub.teardown_active_stream(&pending.stream_id).await;
            }
            return Err(e.into());
        }
    };

    let Some(pending) = redeemed
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    else {
        return Ok(());
    };

    let (mut ws_tx, mut ws_rx) = ws.split();
    let stream_id = pending.stream_id;
    let cancel = pending.cancel;
    let mut cleanup_guard =
        StreamCleanupGuard::new(Arc::clone(&hub), stream_id.clone(), cancel.clone());

    match pending.backend {
        WsStreamBackend::Local {
            window_id,
            caller,
            interactive,
            mut outbound,
        } => {
            let (err_tx, mut err_rx) = mpsc::channel::<Frame>(8);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    maybe_frame = outbound.recv() => {
                        let Some(frame) = maybe_frame else { break };
                        if ws_tx.send(WsMessage::Binary(frame.encode())).await.is_err() {
                            break;
                        }
                    }
                    maybe_err = err_rx.recv() => {
                        let Some(frame) = maybe_err else { break };
                        if ws_tx.send(WsMessage::Binary(frame.encode())).await.is_err() {
                            break;
                        }
                    }
                    inbound = ws_rx.next() => {
                        match inbound {
                            Some(Ok(WsMessage::Binary(bytes))) => {
                                if let Ok(frame) = Frame::decode_bytes(bytes)
                                    && frame.header.frame_type == FrameType::ClientControl
                                    && let Ok(msg) = serde_json::from_slice::<ClientControlMsg>(&frame.payload)
                                    && let Err(e) = hub
                                        .handle_client_control(&stream_id, &window_id, caller, interactive, msg)
                                        .await
                                    && let Ok(err_frame) = Frame::error(e.to_string(), true)
                                {
                                    let _ = err_tx.try_send(err_frame);
                                }
                            }
                            Some(Ok(WsMessage::Ping(p))) => {
                                if ws_tx.send(WsMessage::Pong(p)).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(WsMessage::Pong(_) | WsMessage::Text(_) | WsMessage::Frame(_))) => {}
                            Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                        }
                    }
                }
            }
        }
        WsStreamBackend::Mesh {
            interactive,
            mut outbound,
            inbound: mesh_in,
        } => {
            let (err_tx, mut err_rx) = mpsc::channel::<Frame>(8);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    maybe_frame = outbound.recv() => {
                        let Some(frame) = maybe_frame else { break };
                        if ws_tx.send(WsMessage::Binary(frame.encode())).await.is_err() {
                            break;
                        }
                    }
                    maybe_err = err_rx.recv() => {
                        let Some(frame) = maybe_err else { break };
                        if ws_tx.send(WsMessage::Binary(frame.encode())).await.is_err() {
                            break;
                        }
                    }
                    inbound = ws_rx.next() => {
                        match inbound {
                            Some(Ok(WsMessage::Binary(bytes))) => {
                                if let Ok(frame) = Frame::decode_bytes(bytes) {
                                    if !interactive {
                                        if frame.header.frame_type != FrameType::ClientControl {
                                            continue;
                                        }
                                        match serde_json::from_slice::<ClientControlMsg>(&frame.payload) {
                                            Ok(
                                                ClientControlMsg::Input { .. }
                                                | ClientControlMsg::Resize { .. }
                                                | ClientControlMsg::Focus { .. }
                                                | ClientControlMsg::ControlMode { .. },
                                            ) => {
                                                if let Ok(err_frame) =
                                                    Frame::error(REMOTE_INPUT_DISABLED, true)
                                                {
                                                    let _ = err_tx.try_send(err_frame);
                                                }
                                                continue;
                                            }
                                            Ok(
                                                ClientControlMsg::RequestIdr
                                                | ClientControlMsg::Quality { .. },
                                            ) => {}
                                            Err(_) => {
                                                if let Ok(err_frame) = Frame::error(
                                                    "invalid client control message",
                                                    true,
                                                ) {
                                                    let _ = err_tx.try_send(err_frame);
                                                }
                                                continue;
                                            }
                                        }
                                    }
                                    if mesh_in.send(frame).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            Some(Ok(WsMessage::Ping(p))) => {
                                if ws_tx.send(WsMessage::Pong(p)).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(WsMessage::Pong(_) | WsMessage::Text(_) | WsMessage::Frame(_))) => {}
                            Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                        }
                    }
                }
            }
        }
    }

    cancel.cancel();
    cleanup_guard.disarm();
    let _ = hub.teardown_active_stream(&stream_id).await;
    let _ = ws_tx.close().await;
    Ok(())
}

// ---------------------------------------------------------------------------
// QUIC framing helpers for ALPN_WINDOW
// ---------------------------------------------------------------------------

#[cfg(not(target_os = "ios"))]
async fn write_quinn_json<T: serde::Serialize>(
    send: &mut iroh::endpoint::SendStream,
    msg: &T,
) -> anyhow::Result<()> {
    let body = serde_json::to_vec(msg)?;
    anyhow::ensure!(
        body.len() <= MAX_ALPN_JSON_BYTES,
        "ALPN_WINDOW JSON message {} bytes exceeds {MAX_ALPN_JSON_BYTES}",
        body.len()
    );
    let len = (body.len() as u32).to_be_bytes();
    send.write_all(&len).await?;
    send.write_all(&body).await?;
    Ok(())
}

#[cfg(not(target_os = "ios"))]
async fn read_quinn_json<T: serde::de::DeserializeOwned>(
    recv: &mut iroh::endpoint::RecvStream,
) -> anyhow::Result<Option<T>> {
    let mut len_buf = [0u8; 4];
    match recv.read_exact(&mut len_buf).await {
        Ok(()) => {}
        Err(iroh::endpoint::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    anyhow::ensure!(
        len <= MAX_ALPN_JSON_BYTES,
        "ALPN_WINDOW JSON message length {len} exceeds {MAX_ALPN_JSON_BYTES}"
    );
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await?;
    Ok(Some(serde_json::from_slice(&body)?))
}

#[cfg(not(target_os = "ios"))]
async fn write_quinn_frame(
    send: &mut iroh::endpoint::SendStream,
    frame: &Frame,
) -> anyhow::Result<()> {
    let mut hdr = frame.header;
    hdr.payload_len = frame.payload.len() as u32;
    let raw_hdr = hdr.encode();
    send.write_all(&raw_hdr).await?;
    send.write_all(&frame.payload).await?;
    Ok(())
}

#[cfg(not(target_os = "ios"))]
async fn read_quinn_frame(recv: &mut iroh::endpoint::RecvStream) -> anyhow::Result<Option<Frame>> {
    let mut hdr_bytes = [0u8; HEADER_LEN];
    match recv.read_exact(&mut hdr_bytes).await {
        Ok(()) => {}
        Err(iroh::endpoint::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let header = FrameHeader::decode(&hdr_bytes)?;
    let mut payload = vec![0u8; header.payload_len as usize];
    recv.read_exact(&mut payload).await?;
    Ok(Some(Frame {
        header,
        payload: Bytes::from(payload),
    }))
}

// ---------------------------------------------------------------------------
// Unix desktop-driver process exit watcher (kqueue EVFILT_PROC on macOS, poll on Linux)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
async fn wait_for_pid_exit(pid: u32, cancel: CancellationToken) -> bool {
    tokio::task::spawn_blocking(move || {
        // SAFETY: `kqueue()` allocates a kernel event queue fd; closed before returning.
        let kq = unsafe { libc::kqueue() };
        if kq < 0 {
            while !cancel.is_cancelled() {
                if !platform::process::pid_alive(pid) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            return false;
        }
        let kev = libc::kevent {
            ident: pid as usize,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let timeout = libc::timespec {
            tv_sec: 0,
            tv_nsec: 250_000_000,
        };
        let mut out = libc::kevent {
            ident: 0,
            filter: 0,
            flags: 0,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // Register EVFILT_PROC; ESRCH means the process already exited.
        // SAFETY: valid kevent pointers with length 1.
        let reg = unsafe { libc::kevent(kq, &kev, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        if reg < 0 {
            // SAFETY: closing our kq descriptor.
            unsafe { libc::close(kq) };
            return !platform::process::pid_alive(pid);
        }

        let exited = loop {
            if cancel.is_cancelled() {
                break false;
            }
            // SAFETY: valid kq fd, out kevent buffer of len 1, valid timespec pointer.
            let n = unsafe { libc::kevent(kq, std::ptr::null(), 0, &mut out, 1, &timeout) };
            if n > 0 {
                break true;
            }
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break !platform::process::pid_alive(pid);
            }
            if !platform::process::pid_alive(pid) {
                break true;
            }
        };
        // SAFETY: closing our kq descriptor.
        unsafe { libc::close(kq) };
        exited
    })
    .await
    .unwrap_or(false)
}

#[cfg(all(unix, not(target_os = "macos")))]
async fn wait_for_pid_exit(pid: u32, cancel: CancellationToken) -> bool {
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    loop {
        tokio::select! {
            () = cancel.cancelled() => return false,
            _ = tick.tick() => {
                if !platform::process::pid_alive(pid) {
                    return true;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests (240 §5, §6.1)
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use winstream::{
        CodecKind, DriverHostKind, EncoderBackend, HostPlatform, OpenedStream, StreamMeta,
        WindowCapabilities,
    };

    pub struct MockHost {
        pub platform: HostPlatform,
        pub driver_host: DriverHostKind,
        pub capabilities: WindowCapabilities,
        pub windows: Mutex<Vec<WindowInfo>>,
        pub displays: Mutex<Vec<DisplayDescriptor>>,
        pub permission: Mutex<CapturePermissionState>,
        pub prompt_calls: AtomicUsize,
        pub idr_requests: AtomicUsize,
        pub quality_updates: Mutex<Vec<QualityUpdate>>,
        pub inputs: Mutex<Vec<(WindowId, WindowInputEvent)>>,
        pub closed_streams: Mutex<Vec<String>>,
        pub restored_orphans: Mutex<Vec<winstream::SavedWindowFrame>>,
        pub frame_tx: Mutex<Option<mpsc::Sender<Frame>>>,
        pub fail_list_windows: AtomicBool,
        pub fail_restore: AtomicBool,
        pub open_count: AtomicUsize,
        /// Ordered `focus(<pop_out>)` / `warp(<x>,<y>)` host calls.
        pub focus_log: Mutex<Vec<String>>,
        next_stream: AtomicU64,
    }

    impl MockHost {
        pub fn new(platform: HostPlatform, capabilities: WindowCapabilities) -> Arc<Self> {
            Arc::new(Self {
                platform,
                driver_host: DriverHostKind::Engine,
                capabilities,
                windows: Mutex::new(Vec::new()),
                displays: Mutex::new(vec![DisplayDescriptor {
                    id: "display-1".to_owned(),
                    index: 1,
                    native_id: 1,
                    name: "Main Display".to_owned(),
                    main: true,
                    x: 0.0,
                    y: 0.0,
                    width: 1920.0,
                    height: 1080.0,
                    scale: 2.0,
                }]),
                permission: Mutex::new(CapturePermissionState {
                    capture_granted: true,
                    input_granted: true,
                    reason: None,
                }),
                prompt_calls: AtomicUsize::new(0),
                idr_requests: AtomicUsize::new(0),
                quality_updates: Mutex::new(Vec::new()),
                inputs: Mutex::new(Vec::new()),
                closed_streams: Mutex::new(Vec::new()),
                restored_orphans: Mutex::new(Vec::new()),
                frame_tx: Mutex::new(None),
                fail_list_windows: AtomicBool::new(false),
                fail_restore: AtomicBool::new(false),
                open_count: AtomicUsize::new(0),
                focus_log: Mutex::new(Vec::new()),
                next_stream: AtomicU64::new(1),
            })
        }

        pub fn windows_default() -> Arc<Self> {
            Self::new(
                HostPlatform::Windows,
                WindowCapabilities {
                    background_input: true,
                    resize: true,
                    virtual_display: false,
                    take_control: true,
                    encoder: EncoderBackend::Mediafoundation,
                    platform: HostPlatform::Windows,
                },
            )
        }

        pub fn macos_default() -> Arc<Self> {
            Self::new(
                HostPlatform::Macos,
                WindowCapabilities {
                    background_input: true,
                    resize: true,
                    virtual_display: true,
                    take_control: true,
                    encoder: EncoderBackend::Videotoolbox,
                    platform: HostPlatform::Macos,
                },
            )
        }

        pub fn linux_x11_default() -> Arc<Self> {
            Self::new(
                HostPlatform::LinuxX11,
                WindowCapabilities {
                    background_input: false,
                    resize: true,
                    virtual_display: false,
                    take_control: true,
                    encoder: EncoderBackend::Openh264,
                    platform: HostPlatform::LinuxX11,
                },
            )
        }
    }

    #[async_trait]
    impl Host for MockHost {
        fn driver_host(&self) -> DriverHostKind {
            self.driver_host
        }

        fn platform(&self) -> HostPlatform {
            self.platform
        }

        async fn list_windows(
            &self,
            app_filter: Option<&str>,
        ) -> Result<Vec<WindowInfo>, HostError> {
            if self.fail_list_windows.load(Ordering::Relaxed) {
                return Err(HostError::Unavailable(
                    "simulated list_windows failure".into(),
                ));
            }
            let list = self.windows.lock().await;
            let out = list
                .iter()
                .filter(|w| match app_filter {
                    Some(f) => w.app.to_ascii_lowercase().contains(&f.to_ascii_lowercase()),
                    None => true,
                })
                .cloned()
                .collect();
            Ok(out)
        }

        async fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, HostError> {
            Ok(self.displays.lock().await.clone())
        }

        async fn capture_permission(
            &self,
            prompt: bool,
        ) -> Result<CapturePermissionState, HostError> {
            if prompt {
                self.prompt_calls.fetch_add(1, Ordering::Relaxed);
            }
            Ok(self.permission.lock().await.clone())
        }

        async fn open_stream(
            &self,
            window_id: &WindowId,
            config: StreamConfig,
        ) -> Result<OpenedStream, HostError> {
            self.open_count.fetch_add(1, Ordering::Relaxed);
            let sid = format!("s-{}", self.next_stream.fetch_add(1, Ordering::Relaxed));
            let resolved_wid = if window_id.is_wayland_pick() {
                WindowId::Wayland("picked-1".to_owned())
            } else {
                window_id.clone()
            };
            let (title, app) = {
                let list = self.windows.lock().await;
                list.iter()
                    .find(|w| w.window_id == resolved_wid)
                    .map(|w| (w.title.clone(), w.app.clone()))
                    .unwrap_or_else(|| ("Mock Window".to_owned(), "MockApp".to_owned()))
            };
            let codec = config.negotiate_codec(true, true);
            let (tx, rx) = mpsc::channel(32);
            *self.frame_tx.lock().await = Some(tx);
            Ok(OpenedStream {
                meta: StreamMeta {
                    stream_id: sid,
                    window_id: resolved_wid,
                    codec,
                    width_px: 1280,
                    height_px: 720,
                    logical_w: 640.0,
                    logical_h: 360.0,
                    scale: 2.0,
                    title,
                    app,
                    control_mode: self.capabilities.default_control_mode(),
                    degraded_inplace: !self.capabilities.virtual_display,
                    capabilities: self.capabilities,
                },
                frames: rx,
            })
        }

        async fn close_stream(&self, stream_id: &str) -> Result<(), HostError> {
            self.closed_streams.lock().await.push(stream_id.to_owned());
            Ok(())
        }

        async fn send_input(
            &self,
            window_id: &WindowId,
            event: WindowInputEvent,
        ) -> Result<WindowInputReply, HostError> {
            self.inputs.lock().await.push((window_id.clone(), event));
            Ok(WindowInputReply {
                ok: true,
                occluded_by_self: None,
            })
        }

        async fn resize_window(
            &self,
            _window_id: &WindowId,
            width: f64,
            height: f64,
        ) -> Result<WindowResizeResult, HostError> {
            if !self.capabilities.resize {
                return Ok(WindowResizeResult {
                    requested_w: width,
                    requested_h: height,
                    actual_w: 640.0,
                    actual_h: 360.0,
                    clamped: true,
                });
            }
            Ok(WindowResizeResult {
                requested_w: width,
                requested_h: height,
                actual_w: width.max(320.0),
                actual_h: height.max(240.0),
                clamped: width < 320.0 || height < 240.0,
            })
        }

        async fn focus_window(
            &self,
            _window_id: &WindowId,
            pop_out: bool,
        ) -> Result<(), HostError> {
            self.focus_log
                .lock()
                .await
                .push(format!("focus({pop_out})"));
            Ok(())
        }

        async fn warp_pointer(
            &self,
            _window_id: &WindowId,
            target: PointerTarget,
        ) -> Result<(), HostError> {
            self.focus_log
                .lock()
                .await
                .push(format!("warp({},{})", target.x, target.y));
            Ok(())
        }

        async fn set_control_mode(
            &self,
            _window_id: &WindowId,
            mode: ControlMode,
        ) -> Result<ControlModeReply, HostError> {
            Ok(ControlModeReply {
                mode,
                degraded_inplace: !self.capabilities.virtual_display,
                capabilities: self.capabilities,
            })
        }

        async fn request_idr(&self, _window_id: &WindowId) -> Result<(), HostError> {
            self.idr_requests.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        async fn update_quality(
            &self,
            _window_id: &WindowId,
            quality: QualityUpdate,
        ) -> Result<(), HostError> {
            self.quality_updates.lock().await.push(quality);
            Ok(())
        }

        async fn restore_orphaned(
            &self,
            entries: &[winstream::SavedWindowFrame],
        ) -> Result<(), HostError> {
            if self.fail_restore.load(Ordering::Relaxed) {
                return Err(HostError::Other("simulated restore failure".into()));
            }
            self.restored_orphans
                .lock()
                .await
                .extend_from_slice(entries);
            Ok(())
        }

        async fn shutdown(&self) -> Result<(), HostError> {
            Ok(())
        }
    }

    pub fn sample_window(wid: WindowId, app: &str, title: &str, pid: u32) -> WindowInfo {
        WindowInfo {
            window_id: wid,
            title: title.to_owned(),
            app: app.to_owned(),
            pid,
            bounds: Some(winstream::WindowBounds {
                x: 100.0,
                y: 100.0,
                width: 800.0,
                height: 600.0,
            }),
            focused: false,
            minimized: false,
            app_id: None,
            display_id: Some(1),
            scale: 2.0,
        }
    }

    pub fn make_open_req(window_id: &str) -> WindowOpenReq {
        WindowOpenReq {
            window_id: window_id.to_owned(),
            engine: None,
            codecs: vec![CodecKind::Avc1, CodecKind::Hvc1, CodecKind::Jpeg],
            prefer_hevc: false,
            max_edge: None,
            fps: None,
            scale: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_support::{MockHost, make_open_req, sample_window};
    use winstream::{FrameFlags, KeyModifiers, VideoConfigPayload};

    fn test_runtime(dir: &std::path::Path) -> Runtime {
        Runtime::new(figment::Figment::new(), dir.to_path_buf())
    }

    #[test]
    fn remote_window_policy_enforces_allow_view_only_off_and_guest() {
        // Guest always refused across all policies.
        for policy in [
            RemoteWindowPolicy::Allow,
            RemoteWindowPolicy::ViewOnly,
            RemoteWindowPolicy::Off,
        ] {
            assert!(check_read_policy(CallerKind::Guest, policy).is_err());
            assert!(check_mutate_policy(CallerKind::Guest, policy).is_err());
        }

        // Local always allowed regardless of remote_windows setting.
        for policy in [
            RemoteWindowPolicy::Allow,
            RemoteWindowPolicy::ViewOnly,
            RemoteWindowPolicy::Off,
        ] {
            assert!(check_read_policy(CallerKind::Local, policy).unwrap());
            assert!(check_mutate_policy(CallerKind::Local, policy).is_ok());
        }

        // RemoteOwner: Allow -> interactive + mutate ok.
        assert!(check_read_policy(CallerKind::RemoteOwner, RemoteWindowPolicy::Allow).unwrap());
        assert!(check_mutate_policy(CallerKind::RemoteOwner, RemoteWindowPolicy::Allow).is_ok());

        // RemoteOwner: ViewOnly -> read ok (interactive = false), mutate refused.
        assert!(!check_read_policy(CallerKind::RemoteOwner, RemoteWindowPolicy::ViewOnly).unwrap());
        let err =
            check_mutate_policy(CallerKind::RemoteOwner, RemoteWindowPolicy::ViewOnly).unwrap_err();
        assert!(err.to_string().contains(REMOTE_INPUT_DISABLED), "{err}");

        // RemoteOwner: Off -> both read and mutate refused.
        let err = check_read_policy(CallerKind::RemoteOwner, RemoteWindowPolicy::Off).unwrap_err();
        assert!(err.to_string().contains(REMOTE_WINDOWS_DISABLED), "{err}");
        let err =
            check_mutate_policy(CallerKind::RemoteOwner, RemoteWindowPolicy::Off).unwrap_err();
        assert!(err.to_string().contains(REMOTE_WINDOWS_DISABLED), "{err}");
    }

    #[test]
    fn self_window_detection_rejects_own_pid_bundle_driver_and_origins() {
        let origins = OwnOrigins::new("127.0.0.1:7777", Some("wss://relay.theuth.io"));

        let own_pid = sample_window(WindowId::MacOs(1), "SomeApp", "Hello", std::process::id());
        assert!(is_self_window(&own_pid, None, &origins, None));

        let desktop_pid = sample_window(WindowId::MacOs(2), "SomeApp", "Hello", 42424);
        assert!(is_self_window(&desktop_pid, Some(42424), &origins, None));
        assert!(!is_self_window(&desktop_pid, Some(99999), &origins, None));

        let mut bundle = sample_window(WindowId::MacOs(3), "Theuth", "Workspace", 12345);
        bundle.app_id = Some("io.theuth.mac".to_owned());
        assert!(is_self_window(&bundle, None, &origins, None));

        let browser_own_doc = sample_window(WindowId::MacOs(4), "Safari", "Approvals", 12346);
        assert!(is_self_window(
            &browser_own_doc,
            None,
            &origins,
            Some("http://127.0.0.1:7777/#/approvals")
        ));
        assert!(is_self_window(
            &browser_own_doc,
            None,
            &origins,
            Some("https://relay.theuth.io/link")
        ));
        assert!(!is_self_window(
            &browser_own_doc,
            None,
            &origins,
            Some("https://example.com/")
        ));

        let browser_own_title = sample_window(
            WindowId::MacOs(5),
            "Chrome",
            "http://localhost:7777/#/settings - Google Chrome",
            12347,
        );
        assert!(is_self_window(&browser_own_title, None, &origins, None));

        let normal = sample_window(WindowId::MacOs(6), "TextEdit", "Notes.txt", 12348);
        assert!(!is_self_window(&normal, None, &origins, None));
    }

    #[tokio::test]
    async fn bounded_queue_drops_deltas_preserves_control_and_arms_reset() {
        let (tx, mut rx) = bounded_frame_queue(MAX_QUEUED_FRAMES);

        let cfg_frame = Frame::video_config(
            FrameHeader::control(FrameType::VideoConfig, 0),
            &VideoConfigPayload {
                codec: "avc1.640028".to_owned(),
                extradata: vec![1, 2, 3],
            },
        )
        .unwrap();
        let make_media = |ft: FrameType, seq: u32| {
            Frame::new(
                FrameHeader {
                    version: winstream::WIRE_VERSION,
                    frame_type: ft,
                    flags: FrameFlags::NONE,
                    gop_id: 1,
                    seq,
                    pts_us: u64::from(seq) * 16_666,
                    width_px: 640,
                    height_px: 360,
                    logical_w: 640,
                    logical_h: 360,
                    payload_len: 0,
                },
                vec![seq as u8; 4],
            )
            .unwrap()
        };

        assert_eq!(tx.push(cfg_frame.clone()), PushOutcome::Enqueued);
        assert_eq!(
            tx.push(make_media(FrameType::VideoKey, 1)),
            PushOutcome::Enqueued
        );
        assert_eq!(
            tx.push(make_media(FrameType::VideoDelta, 2)),
            PushOutcome::Enqueued
        );
        assert_eq!(
            tx.push(make_media(FrameType::VideoDelta, 3)),
            PushOutcome::Enqueued
        );
        // 4th media frame overflows MAX_QUEUED_FRAMES=3 -> drops the 2 queued deltas + incoming delta.
        assert_eq!(
            tx.push(make_media(FrameType::VideoDelta, 4)),
            PushOutcome::Overflow { dropped: 3 }
        );
        assert!(rx.take_overflow_reset());
        assert!(!rx.take_overflow_reset());

        // Control frame (VideoConfig) and VideoKey remain intact!
        let f0 = rx.recv().await.unwrap();
        assert_eq!(f0.header.frame_type, FrameType::VideoConfig);
        let f1 = rx.recv().await.unwrap();
        assert_eq!(f1.header.frame_type, FrameType::VideoKey);
        assert_eq!(f1.header.seq, 1);
        assert!(rx.is_empty());
    }

    #[tokio::test]
    async fn overflow_triggers_bitrate_step_down_and_idr_on_host() {
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::macos_default();
        host.windows
            .lock()
            .await
            .push(sample_window(WindowId::MacOs(42), "TextEdit", "Doc", 5000));

        let hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host) as Arc<dyn Host>,
        );

        let opened = hub
            .open_local_stream_session(make_open_req("w-42"), CallerKind::Local)
            .await
            .unwrap();
        let frame_tx = host.frame_tx.lock().await.clone().unwrap();

        let make_frame = |ft: FrameType, seq: u32| {
            Frame::new(
                FrameHeader {
                    version: winstream::WIRE_VERSION,
                    frame_type: ft,
                    flags: FrameFlags::NONE,
                    gop_id: 1,
                    seq,
                    pts_us: u64::from(seq) * 16_000,
                    width_px: 1280,
                    height_px: 720,
                    logical_w: 640,
                    logical_h: 360,
                    payload_len: 0,
                },
                vec![0u8; 8],
            )
            .unwrap()
        };

        // Push 1 key + 3 deltas without reading from `opened.outbound` -> overflow triggers IDR + 0.75 bitrate.
        frame_tx
            .send(make_frame(FrameType::VideoKey, 1))
            .await
            .unwrap();
        frame_tx
            .send(make_frame(FrameType::VideoDelta, 2))
            .await
            .unwrap();
        frame_tx
            .send(make_frame(FrameType::VideoDelta, 3))
            .await
            .unwrap();
        frame_tx
            .send(make_frame(FrameType::VideoDelta, 4))
            .await
            .unwrap();

        tokio::time::timeout(Duration::from_secs(2), async {
            while host.idr_requests.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("IDR should be requested on sender queue overflow");

        let updates = host.quality_updates.lock().await.clone();
        assert!(
            updates
                .iter()
                .any(|u| u.bitrate_factor == Some(BITRATE_STEP_DOWN)),
            "expected 0.75 bitrate step-down, got {updates:?}"
        );

        drop(opened);
        hub.shutdown().await;
    }

    #[tokio::test]
    async fn capabilities_propagate_and_control_mode_clamps_to_hid_when_no_background_input() {
        let _approval_guard = crate::tools::tests::APPROVAL_TEST_LOCK.read().await;
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::linux_x11_default();
        host.windows.lock().await.push(sample_window(
            WindowId::X11(2400007),
            "xfce4-terminal",
            "Term",
            7000,
        ));

        let hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host) as Arc<dyn Host>,
        );

        let reply = hub
            .open_window_rpc(make_open_req("x11-2400007"), CallerKind::Local, None)
            .await
            .unwrap();
        assert_eq!(reply.control_mode, ControlMode::Hid);
        assert!(!reply.capabilities.background_input);
        assert_eq!(
            reply.capabilities.platform,
            winstream::HostPlatform::LinuxX11
        );
        assert!(reply.degraded_inplace);
        assert!(reply.ws_url.is_some());

        // Attempting to switch to Pid stays clamped to Hid.
        let cm = hub
            .set_control_mode(&WindowId::X11(2400007), ControlMode::Pid, CallerKind::Local)
            .await
            .unwrap();
        assert_eq!(cm.mode, ControlMode::Hid);
        assert!(!cm.capabilities.background_input);

        hub.shutdown().await;
    }

    #[tokio::test]
    async fn loopback_ws_enforces_single_use_grant_and_pumps_frames() {
        let _approval_guard = crate::tools::tests::APPROVAL_TEST_LOCK.read().await;
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::macos_default();
        host.windows.lock().await.push(sample_window(
            WindowId::MacOs(42),
            "TextEdit",
            "Draft",
            5000,
        ));

        let hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host) as Arc<dyn Host>,
        );

        let reply = hub
            .open_window_rpc(make_open_req("w-42"), CallerKind::Local, None)
            .await
            .unwrap();
        let ws_url = reply.ws_url.expect("local caller gets loopback ws_url");
        let (base_url, _grant) = ws_url.split_once("?grant=").unwrap();

        // 1. Missing grant -> rejected.
        assert!(tokio_tungstenite::connect_async(base_url).await.is_err());

        // 2. Wrong grant -> rejected.
        assert!(
            tokio_tungstenite::connect_async(format!("{base_url}?grant=deadbeef"))
                .await
                .is_err()
        );

        // 3. Valid grant -> accepted and streams binary frames + accepts ClientControl.
        let (mut ws, _resp) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();

        // 4. Reusing the exact same grant -> rejected (single-use!).
        assert!(tokio_tungstenite::connect_async(&ws_url).await.is_err());

        // Push a frame from the mock host and verify receipt over WS.
        let host_tx = host.frame_tx.lock().await.clone().unwrap();
        let key_frame = Frame::new(
            FrameHeader {
                version: winstream::WIRE_VERSION,
                frame_type: FrameType::VideoKey,
                flags: FrameFlags::NONE.with(FrameFlags::HIDPI_2X),
                gop_id: 7,
                seq: 1,
                pts_us: 12345,
                width_px: 1280,
                height_px: 720,
                logical_w: 640,
                logical_h: 360,
                payload_len: 0,
            },
            b"idr-bytes".to_vec(),
        )
        .unwrap();
        host_tx.send(key_frame.clone()).await.unwrap();

        let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("WS frame timeout")
            .unwrap()
            .unwrap();
        let WsMessage::Binary(raw) = msg else {
            panic!("expected binary WS frame, got {msg:?}");
        };
        let decoded = Frame::decode_bytes(raw).unwrap();
        assert_eq!(decoded, key_frame);

        // Send a ClientControl input frame over WS -> reaches host.
        let ctrl = Frame::client_control(&ClientControlMsg::Input {
            event: WindowInputEvent::Move { x: 12.0, y: 34.0 },
        })
        .unwrap();
        ws.send(WsMessage::Binary(ctrl.encode())).await.unwrap();

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if !host.inputs.lock().await.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("input event should reach host");

        // Refused dangerous chord over WS returns a recoverable Error frame rather than crashing.
        let bad_ctrl = Frame::client_control(&ClientControlMsg::Input {
            event: WindowInputEvent::KeyDown {
                dom_code: "KeyQ".to_owned(),
                text: None,
                modifiers: KeyModifiers {
                    meta: true,
                    ..Default::default()
                },
                repeat: false,
            },
        })
        .unwrap();
        ws.send(WsMessage::Binary(bad_ctrl.encode())).await.unwrap();
        let err_msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("error frame timeout")
            .unwrap()
            .unwrap();
        let WsMessage::Binary(raw_err) = err_msg else {
            panic!("expected binary error frame");
        };
        let decoded_err = Frame::decode_bytes(raw_err).unwrap();
        assert_eq!(decoded_err.header.frame_type, FrameType::Error);

        // Closing WS tears down the stream on the host.
        let _ = ws.close(None).await;
        tokio::time::timeout(Duration::from_secs(2), async {
            while host.closed_streams.lock().await.is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("closing WS should close stream on host");

        hub.shutdown().await;
    }

    #[tokio::test]
    async fn startup_restore_sweep_restores_orphans_and_clears_journal() {
        let dir = tempfile::tempdir().unwrap();
        let journal = RestoreJournal::at_path(
            dir.path().join(winstream::RESTORE_JOURNAL_FILE),
            999_991, // dead PID
        );
        journal
            .upsert(winstream::SavedWindowFrame {
                native_wid: 42,
                pid: 1234,
                x: 10.0,
                y: 20.0,
                width: 640.0,
                height: 480.0,
                display_id: 1,
                was_minimized: false,
                vdd_activated: false,
            })
            .unwrap();

        let host = MockHost::macos_default();
        let hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host) as Arc<dyn Host>,
        );

        hub.startup_restore_sweep().await;
        assert_eq!(host.restored_orphans.lock().await.len(), 1);
        assert!(!journal.path().exists());
    }

    #[tokio::test]
    async fn self_window_open_is_refused_and_hidden_from_list() {
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::macos_default();
        {
            let mut list = host.windows.lock().await;
            let mut own = sample_window(WindowId::MacOs(10), "Theuth", "Main", 9001);
            own.app_id = Some("io.theuth.mac".to_owned());
            list.push(own);
            list.push(sample_window(
                WindowId::MacOs(11),
                "TextEdit",
                "Notes",
                9002,
            ));
        }

        let hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host) as Arc<dyn Host>,
        );

        let listed = hub.list_windows(None, CallerKind::Local).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].window_id, "w-11");

        let err = hub
            .open_window_rpc(make_open_req("w-10"), CallerKind::Local, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains(SELF_WINDOW_REFUSED), "{err}");
    }

    #[tokio::test]
    async fn window_bridge_enforces_remote_policy_allow_view_only_and_off() {
        let _approval_guard = crate::tools::tests::APPROVAL_TEST_LOCK.read().await;
        let dir = tempfile::tempdir().unwrap();

        // Off -> refused.
        let host_off = MockHost::macos_default();
        let cfg_off = ComputerConfig {
            remote_windows: RemoteWindowPolicy::Off,
            ..ComputerConfig::default()
        };
        let hub_off = WindowHub::with_host(
            test_runtime(dir.path()),
            &cfg_off,
            OwnOrigins::new("127.0.0.1:7777", None),
            host_off,
        );
        let err = hub_off
            .open_remote_window(make_open_req("w-42"))
            .await
            .err()
            .expect("Off policy should refuse open_remote_window");
        assert!(err.to_string().contains(REMOTE_WINDOWS_DISABLED), "{err}");

        // ViewOnly -> opens with interactive=false, refuses ClientControl Input with Error frame.
        let host_vo = MockHost::macos_default();
        host_vo.windows.lock().await.push(sample_window(
            WindowId::MacOs(42),
            "TextEdit",
            "Doc",
            5000,
        ));
        let cfg_vo = ComputerConfig {
            remote_windows: RemoteWindowPolicy::ViewOnly,
            ..ComputerConfig::default()
        };
        let hub_vo = WindowHub::with_host(
            test_runtime(dir.path()),
            &cfg_vo,
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host_vo) as Arc<dyn Host>,
        );
        let mut stream = hub_vo
            .open_remote_window(make_open_req("w-42"))
            .await
            .unwrap();
        assert!(!stream.reply.interactive);
        assert!(stream.reply.ws_url.is_none());

        stream
            .inbound
            .send(
                Frame::client_control(&ClientControlMsg::Input {
                    event: WindowInputEvent::Move { x: 5.0, y: 6.0 },
                })
                .unwrap(),
            )
            .await
            .unwrap();
        let err_frame = tokio::time::timeout(Duration::from_secs(2), stream.outbound.recv())
            .await
            .expect("expected Error frame on view_only input")
            .unwrap();
        assert_eq!(err_frame.header.frame_type, FrameType::Error);
        assert!(host_vo.inputs.lock().await.is_empty());
        hub_vo.shutdown().await;
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn unix_hub_prefers_live_desktop_uds_host_and_preserves_generation_while_active() {
        let dir = tempfile::tempdir().unwrap();
        let mock = MockHost::macos_default();
        mock.windows.lock().await.push(sample_window(
            WindowId::MacOs(77),
            "TextEdit",
            "UdsDoc",
            5555,
        ));

        let uds = winstream::UdsServer::bind(dir.path(), Arc::clone(&mock) as Arc<dyn Host>)
            .expect("bind UdsServer");

        let hub = WindowHub::new(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
        );

        let reply = hub
            .open_window_rpc(make_open_req("w-77"), CallerKind::Local, None)
            .await
            .unwrap();
        assert_eq!(reply.driver_host, winstream::DriverHostKind::Desktop);
        assert_eq!(reply.title, "UdsDoc");

        // While a stream is active, removing window-driver.json must NOT split-brain to another host gen.
        winstream::DriverMeta::remove(dir.path());
        let (gen_before, _, _) = hub.acquire_host().await.unwrap();
        let (gen_after, _, _) = hub.acquire_host().await.unwrap();
        assert_eq!(gen_before, gen_after);

        hub.shutdown().await;
        uds.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn frame_queue_awaiting_key_latch_drops_trailing_deltas_until_keyframe() {
        let (tx, mut rx) = bounded_frame_queue(MAX_QUEUED_FRAMES);
        let make_media = |ft: FrameType, seq: u32| {
            Frame::new(
                FrameHeader {
                    version: winstream::WIRE_VERSION,
                    frame_type: ft,
                    flags: FrameFlags::NONE,
                    gop_id: if ft == FrameType::VideoKey { seq } else { 1 },
                    seq,
                    pts_us: u64::from(seq) * 16_666,
                    width_px: 640,
                    height_px: 360,
                    logical_w: 640,
                    logical_h: 360,
                    payload_len: 0,
                },
                vec![seq as u8; 4],
            )
            .unwrap()
        };

        assert_eq!(
            tx.push(make_media(FrameType::VideoKey, 1)),
            PushOutcome::Enqueued
        );
        assert_eq!(
            tx.push(make_media(FrameType::VideoDelta, 2)),
            PushOutcome::Enqueued
        );
        assert_eq!(
            tx.push(make_media(FrameType::VideoDelta, 3)),
            PushOutcome::Enqueued
        );
        // Overflow: drops queued deltas (2,3) + incoming delta (4) and latches awaiting_key.
        assert_eq!(
            tx.push(make_media(FrameType::VideoDelta, 4)),
            PushOutcome::Overflow { dropped: 3 }
        );
        // Queue now has only 1 media frame (Key 1), below MAX_QUEUED_FRAMES=3, yet
        // subsequent trailing deltas MUST still be dropped while awaiting_key is latched.
        assert_eq!(
            tx.push(make_media(FrameType::VideoDelta, 5)),
            PushOutcome::Overflow { dropped: 1 }
        );
        assert_eq!(
            tx.push(make_media(FrameType::VideoDelta, 6)),
            PushOutcome::Overflow { dropped: 1 }
        );
        // Fresh VideoKey clears the awaiting_key latch.
        assert_eq!(
            tx.push(make_media(FrameType::VideoKey, 7)),
            PushOutcome::Enqueued
        );
        // Subsequent delta of the new GOP is accepted again.
        assert_eq!(
            tx.push(make_media(FrameType::VideoDelta, 8)),
            PushOutcome::Enqueued
        );

        let mut seqs = Vec::new();
        while !rx.is_empty() {
            seqs.push(rx.recv().await.unwrap().header.seq);
        }
        assert_eq!(seqs, vec![1, 7, 8]);
    }

    #[tokio::test]
    async fn focus_warps_pointer_only_when_warp_to_is_set() {
        let _approval_guard = crate::tools::tests::APPROVAL_TEST_LOCK.read().await;
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::macos_default();
        host.windows
            .lock()
            .await
            .push(sample_window(WindowId::MacOs(42), "TextEdit", "Doc", 4242));
        let hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host) as Arc<dyn Host>,
        );
        let opened = hub
            .open_local_stream_session(make_open_req("w-42"), CallerKind::Local)
            .await
            .unwrap();

        hub.handle_client_control(
            &opened.stream_id,
            &opened.window_id,
            CallerKind::Local,
            true,
            ClientControlMsg::Focus {
                pop_out: false,
                warp_to: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(*host.focus_log.lock().await, vec!["focus(false)"]);

        host.focus_log.lock().await.clear();
        hub.handle_client_control(
            &opened.stream_id,
            &opened.window_id,
            CallerKind::Local,
            true,
            ClientControlMsg::Focus {
                pop_out: true,
                warp_to: Some(PointerTarget { x: 0.5, y: 0.25 }),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            *host.focus_log.lock().await,
            vec!["focus(true)", "warp(0.5,0.25)"],
            "focus first, then exactly one warp with the requested target"
        );
        hub.shutdown().await;
    }

    #[tokio::test]
    async fn held_modifiers_in_hub_blocks_split_chords_and_releases_on_close() {
        let _approval_guard = crate::tools::tests::APPROVAL_TEST_LOCK.read().await;
        let dir = tempfile::tempdir().unwrap();

        // Windows: MetaLeft + KeyL (zeroed modifiers) refused; released on stream close.
        let win_host = MockHost::windows_default();
        win_host.windows.lock().await.push(sample_window(
            WindowId::Windows(0x1a04),
            "Notepad",
            "Notes.txt",
            5100,
        ));
        let win_hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&win_host) as Arc<dyn Host>,
        );
        let opened = win_hub
            .open_local_stream_session(make_open_req("hwnd-1a04"), CallerKind::Local)
            .await
            .unwrap();
        let kd = |code: &str| WindowInputEvent::KeyDown {
            dom_code: code.to_owned(),
            text: None,
            modifiers: KeyModifiers::default(),
            repeat: false,
        };
        win_hub
            .handle_client_control(
                &opened.stream_id,
                &opened.window_id,
                CallerKind::Local,
                true,
                ClientControlMsg::Input {
                    event: kd("MetaLeft"),
                },
            )
            .await
            .unwrap();
        let err = win_hub
            .handle_client_control(
                &opened.stream_id,
                &opened.window_id,
                CallerKind::Local,
                true,
                ClientControlMsg::Input { event: kd("KeyL") },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, HostError::RefusedInput(_)), "{err:?}");

        // Closing the stream emits synthetic KeyUp for MetaLeft.
        win_hub
            .close_local_stream_if_present(&opened.stream_id, CallerKind::Local)
            .await
            .unwrap();
        let inputs = win_host.inputs.lock().await.clone();
        assert!(
            inputs.iter().any(|(_, ev)| matches!(
                ev,
                WindowInputEvent::KeyUp { dom_code, .. } if dom_code == "MetaLeft"
            )),
            "expected synthetic MetaLeft KeyUp on stream close, got {inputs:?}"
        );
        win_hub.shutdown().await;

        // Linux: ControlLeft + AltLeft + Delete/Backspace (zeroed modifiers) refused.
        let lin_host = MockHost::linux_x11_default();
        lin_host.windows.lock().await.push(sample_window(
            WindowId::X11(42),
            "xfce4-terminal",
            "Shell",
            5200,
        ));
        let lin_hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&lin_host) as Arc<dyn Host>,
        );
        let opened = lin_hub
            .open_local_stream_session(make_open_req("x11-42"), CallerKind::Local)
            .await
            .unwrap();
        for code in ["ControlLeft", "AltLeft"] {
            lin_hub
                .handle_client_control(
                    &opened.stream_id,
                    &opened.window_id,
                    CallerKind::Local,
                    true,
                    ClientControlMsg::Input { event: kd(code) },
                )
                .await
                .unwrap();
        }
        for bad in ["Delete", "Backspace"] {
            let err = lin_hub
                .handle_client_control(
                    &opened.stream_id,
                    &opened.window_id,
                    CallerKind::Local,
                    true,
                    ClientControlMsg::Input { event: kd(bad) },
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, HostError::RefusedInput(_)),
                "expected RefusedInput for ControlLeft+AltLeft+{bad}, got {err:?}"
            );
        }
        lin_hub.shutdown().await;
    }

    #[tokio::test]
    async fn self_window_checks_theuth_exe_fails_closed_and_probes_unfocused_browsers() {
        let _approval_guard = crate::tools::tests::APPROVAL_TEST_LOCK.read().await;
        let dir = tempfile::tempdir().unwrap();
        let origins = OwnOrigins::new("127.0.0.1:7777", None);

        // 1. ax::is_theuth_exe is enforced on all platforms (including `"t"` and `"t.exe"`).
        assert!(is_self_window(
            &sample_window(WindowId::MacOs(1), "t", "Terminal", 9999),
            None,
            &origins,
            None
        ));
        assert!(is_self_window(
            &sample_window(WindowId::Windows(1), "t.exe", "Console", 9999),
            None,
            &origins,
            None
        ));

        // 2. Fail closed when list_windows errors or cannot verify a non-wl-pick target.
        let host = MockHost::macos_default();
        let hub_missing = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            origins.clone(),
            Arc::clone(&host) as Arc<dyn Host>,
        );
        // Window w-999 is not in host.windows -> refused (fail closed).
        assert!(
            hub_missing
                .open_window_rpc(make_open_req("w-999"), CallerKind::Local, None)
                .await
                .is_err()
        );
        assert_eq!(host.open_count.load(Ordering::Relaxed), 0);

        host.windows
            .lock()
            .await
            .push(sample_window(WindowId::MacOs(50), "TextEdit", "Doc", 6000));
        host.fail_list_windows.store(true, Ordering::Relaxed);
        assert!(
            hub_missing
                .open_window_rpc(make_open_req("w-50"), CallerKind::Local, None)
                .await
                .is_err()
        );
        assert_eq!(host.open_count.load(Ordering::Relaxed), 0);
        host.fail_list_windows.store(false, Ordering::Relaxed);

        // 3. Unfocused browser URL probe + NO active_streams fast path for browsers!
        let current_url = Arc::new(std::sync::Mutex::new("https://example.com".to_owned()));
        let probe_url = Arc::clone(&current_url);
        let probe: Arc<BrowserUrlProbeFn> =
            Arc::new(move |_pid, _hwnd, _title| vec![probe_url.lock().unwrap().clone()]);

        let chrome_host = MockHost::macos_default();
        let mut chrome_win =
            sample_window(WindowId::MacOs(88), "Google Chrome", "Example Domain", 7000);
        chrome_win.focused = false; // Explicitly UNFOCUSED!
        chrome_host.windows.lock().await.push(chrome_win);

        let chrome_hub = WindowHub::with_host_and_probe(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            origins,
            Arc::clone(&chrome_host) as Arc<dyn Host>,
            Some(probe),
        );

        // Initially on https://example.com -> opens and accepts input.
        let opened = chrome_hub
            .open_local_stream_session(make_open_req("w-88"), CallerKind::Local)
            .await
            .unwrap();
        chrome_hub
            .send_input(
                &opened.window_id,
                WindowInputEvent::Move { x: 10.0, y: 10.0 },
                CallerKind::Local,
            )
            .await
            .unwrap();

        // Now navigate the unfocused browser tab to theuth's own origin (without changing window title).
        // Because browsers bypass the active_streams fast path and probe URL even when unfocused,
        // the very next input MUST be refused!
        *current_url.lock().unwrap() = "127.0.0.1:7777/#/approvals".to_owned();
        let err = chrome_hub
            .send_input(
                &opened.window_id,
                WindowInputEvent::Move { x: 20.0, y: 20.0 },
                CallerKind::Local,
            )
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains(SELF_WINDOW_REFUSED),
            "expected SELF_WINDOW_REFUSED for unfocused browser on own origin, got {err:?}"
        );
        chrome_hub.shutdown().await;
    }

    #[tokio::test]
    async fn remote_owner_json_rpc_window_open_is_rejected_without_starting_capture() {
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::macos_default();
        host.windows.lock().await.push(sample_window(
            WindowId::MacOs(42),
            "TextEdit",
            "Draft",
            5000,
        ));
        let hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host) as Arc<dyn Host>,
        );

        let err = hub
            .open_window_rpc(make_open_req("w-42"), CallerKind::RemoteOwner, None)
            .await
            .unwrap_err();
        assert!(matches!(err, HostError::PermissionDenied(_)), "{err:?}");
        assert_eq!(
            host.open_count.load(Ordering::Relaxed),
            0,
            "must not start capture for RemoteOwner over JSON-RPC window_open"
        );
        assert!(hub.state.lock().await.active_streams.is_empty());
    }

    #[tokio::test]
    async fn grant_reaper_removes_active_streams_entry_and_closes_host_stream() {
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::macos_default();
        host.windows.lock().await.push(sample_window(
            WindowId::MacOs(42),
            "TextEdit",
            "Draft",
            5000,
        ));
        let hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host) as Arc<dyn Host>,
        );

        let reply = hub
            .open_window_rpc(make_open_req("w-42"), CallerKind::Local, None)
            .await
            .unwrap();
        assert!(
            hub.state
                .lock()
                .await
                .active_streams
                .contains_key(&reply.stream_id)
        );

        // Backdate the unredeemed grant so it is expired, then invoke the reaper.
        {
            let mut grants = hub.grants.lock().unwrap();
            grants.get_mut(&reply.stream_id).unwrap().expires_at =
                Instant::now() - Duration::from_secs(1);
        }
        assert_eq!(hub.reap_expired_grants().await, 1);
        assert!(
            !hub.state
                .lock()
                .await
                .active_streams
                .contains_key(&reply.stream_id),
            "grant reaper must remove active_streams entry"
        );
        assert!(
            host.closed_streams.lock().await.contains(&reply.stream_id),
            "grant reaper must close host stream"
        );
        hub.shutdown().await;
    }

    #[tokio::test]
    async fn clamp_bridged_interactivity_blocks_mutating_controls_when_view_only() {
        let (out_tx, out_rx) = mpsc::channel::<Frame>(8);
        let (in_tx, mut in_rx) = mpsc::channel::<Frame>(8);
        let reply = WindowOpenReply {
            stream_id: "s-peer".to_owned(),
            ws_url: None,
            codec: winstream::CodecKind::Avc1,
            width_px: 1280,
            height_px: 720,
            logical_w: 640.0,
            logical_h: 360.0,
            scale: 2.0,
            title: "Doc".to_owned(),
            app: "TextEdit".to_owned(),
            interactive: true, // peer allows interactive
            control_mode: ControlMode::Pid,
            degraded_inplace: false,
            capabilities: winstream::WindowCapabilities {
                background_input: true,
                resize: true,
                virtual_display: true,
                take_control: true,
                encoder: winstream::EncoderBackend::Videotoolbox,
                platform: HostPlatform::Macos,
            },
            driver_host: winstream::DriverHostKind::Engine,
        };
        let mut clamped = clamp_bridged_interactivity(
            BridgedWindowStream {
                reply,
                outbound: out_rx,
                inbound: in_tx,
            },
            false, // front-door policy is view_only
        );
        assert!(!clamped.reply.interactive);

        // Mutating ClientControl messages are rejected with Error frames and never reach upstream.
        for msg in [
            ClientControlMsg::Input {
                event: WindowInputEvent::Move { x: 1.0, y: 2.0 },
            },
            ClientControlMsg::Resize {
                width: 800.0,
                height: 600.0,
            },
            ClientControlMsg::Focus {
                pop_out: false,
                warp_to: None,
            },
            ClientControlMsg::ControlMode {
                mode: ControlMode::Hid,
            },
        ] {
            clamped
                .inbound
                .send(Frame::client_control(&msg).unwrap())
                .await
                .unwrap();
            let err = tokio::time::timeout(Duration::from_secs(2), clamped.outbound.recv())
                .await
                .expect("expected Error frame")
                .unwrap();
            assert_eq!(err.header.frame_type, FrameType::Error);
        }

        // Non-mutating RequestIdr still passes through to upstream!
        clamped
            .inbound
            .send(Frame::client_control(&ClientControlMsg::RequestIdr).unwrap())
            .await
            .unwrap();
        let forwarded = tokio::time::timeout(Duration::from_secs(2), in_rx.recv())
            .await
            .expect("RequestIdr should be forwarded")
            .unwrap();
        let parsed: ClientControlMsg = serde_json::from_slice(&forwarded.payload).unwrap();
        assert_eq!(parsed, ClientControlMsg::RequestIdr);
        drop(out_tx);
    }

    #[tokio::test]
    async fn startup_restore_sweep_preserves_journal_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let journal =
            RestoreJournal::at_path(dir.path().join(winstream::RESTORE_JOURNAL_FILE), 999_992);
        journal
            .upsert(winstream::SavedWindowFrame {
                native_wid: 55,
                pid: 4321,
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
                display_id: 1,
                was_minimized: false,
                vdd_activated: false,
            })
            .unwrap();

        let host = MockHost::macos_default();
        host.fail_restore.store(true, Ordering::Relaxed);
        let hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host) as Arc<dyn Host>,
        );

        hub.startup_restore_sweep().await;
        assert!(
            journal.path().exists(),
            "restore journal must not be cleared when restore_orphaned fails"
        );
    }

    #[test]
    fn classify_engine_target_matches_self_and_peers_case_insensitively() {
        let peers = vec![
            ("peer-p50-id".to_owned(), "P50-Workstation".to_owned()),
            ("peer-lab-id".to_owned(), "Lab".to_owned()),
        ];
        assert_eq!(
            classify_engine_target("", Some("self-id"), Some("MacBook"), &peers),
            EngineTarget::Local
        );
        assert_eq!(
            classify_engine_target("LOCAL", Some("self-id"), Some("MacBook"), &peers),
            EngineTarget::Local
        );
        assert_eq!(
            classify_engine_target("SELF-ID", Some("self-id"), Some("MacBook"), &peers),
            EngineTarget::Local
        );
        assert_eq!(
            classify_engine_target("macbook", Some("self-id"), Some("MacBook"), &peers),
            EngineTarget::Local
        );
        assert_eq!(
            classify_engine_target("p50-workstation", Some("self-id"), Some("MacBook"), &peers),
            EngineTarget::Peer(replica::PeerId("peer-p50-id".to_owned()))
        );
        assert_eq!(
            classify_engine_target("PEER-LAB-ID", Some("self-id"), Some("MacBook"), &peers),
            EngineTarget::Peer(replica::PeerId("peer-lab-id".to_owned()))
        );
        assert_eq!(
            classify_engine_target("unknown-box", Some("self-id"), Some("MacBook"), &peers),
            EngineTarget::NotFound
        );
    }

    #[derive(kameo::Actor)]
    struct ViewingSink(tokio::sync::mpsc::UnboundedSender<DesktopViewingEvent>);

    impl kameo::message::Message<DesktopViewingEvent> for ViewingSink {
        type Reply = ();

        async fn handle(
            &mut self,
            ev: DesktopViewingEvent,
            _: &mut kameo::message::Context<Self, ()>,
        ) {
            let _ = self.0.send(ev);
        }
    }

    #[tokio::test]
    async fn desktop_status_reports_displays_permissions_and_triggers_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::macos_default();
        let hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host) as Arc<dyn Host>,
        );

        let st = hub.desktop_status(CallerKind::Local, false).await.unwrap();
        assert!(st.available);
        assert!(st.has_display);
        assert!(st.capture_permission);
        assert!(st.input_permission);
        assert!(st.interactive);
        assert_eq!(st.displays.len(), 1);
        assert_eq!(st.displays[0].id, "display-1");
        assert_eq!(st.viewing_count, 0);
        assert_eq!(host.prompt_calls.load(Ordering::Relaxed), 0);

        // Missing capture permission -> unavailable with reason, and prompt_permission=true invokes prompt.
        *host.permission.lock().await = CapturePermissionState {
            capture_granted: false,
            input_granted: true,
            reason: Some("Screen Recording permission required".to_owned()),
        };
        let denied = hub.desktop_status(CallerKind::Local, true).await.unwrap();
        assert!(!denied.available);
        assert!(denied.has_display);
        assert!(!denied.capture_permission);
        assert_eq!(
            denied.reason.as_deref(),
            Some("Screen Recording permission required")
        );
        assert_eq!(host.prompt_calls.load(Ordering::Relaxed), 1);

        // No displays attached -> unavailable with display-less reason.
        *host.permission.lock().await = CapturePermissionState {
            capture_granted: true,
            input_granted: true,
            reason: None,
        };
        host.displays.lock().await.clear();
        let headless = hub.desktop_status(CallerKind::Local, false).await.unwrap();
        assert!(!headless.available);
        assert!(!headless.has_display);
        assert!(
            headless
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains("No display")
        );

        // Remote policy `off` reports unavailable reason to remote owner.
        let off_cfg = ComputerConfig {
            remote_windows: RemoteWindowPolicy::Off,
            ..Default::default()
        };
        let off_hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &off_cfg,
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host) as Arc<dyn Host>,
        );
        let remote_off = off_hub
            .desktop_status(CallerKind::RemoteOwner, false)
            .await
            .unwrap();
        assert!(!remote_off.available);
        assert!(remote_off.reason.is_some());
    }

    #[tokio::test]
    async fn desktop_stream_emits_viewing_indicator_events_and_stop_all_revokes_viewers() {
        use kameo::actor::Spawn as _;
        let _approval_guard = crate::tools::tests::APPROVAL_TEST_LOCK.read().await;

        let dir = tempfile::tempdir().unwrap();
        let rt = test_runtime(dir.path());
        crate::declare_wire(&rt).await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink = ViewingSink::spawn_with_mailbox(ViewingSink(tx), runtime::subscriber_mailbox());
        rt.subscribe::<ViewingSink, DesktopViewingEvent>(&sink)
            .await;

        let host = MockHost::macos_default();
        let hub = WindowHub::with_host(
            rt,
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host) as Arc<dyn Host>,
        );

        let reply = hub
            .open_window_rpc(
                WindowOpenReq {
                    window_id: "display-1".to_owned(),
                    engine: None,
                    codecs: vec![winstream::CodecKind::Jpeg],
                    prefer_hevc: false,
                    max_edge: None,
                    fps: Some(30),
                    scale: None,
                },
                CallerKind::Local,
                None,
            )
            .await
            .unwrap();
        assert!(!reply.stream_id.is_empty());
        assert_eq!(reply.codec, winstream::CodecKind::Jpeg);

        // Opening a whole-desktop stream emits DesktopViewingChanged with active_viewers=1.
        let ev1 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("expected DesktopViewingChanged on open")
            .unwrap();
        assert_eq!(
            ev1,
            DesktopViewingEvent::DesktopViewingChanged {
                active_viewers: 1,
                displays: vec!["display-1".to_owned()],
            }
        );

        // Input to display-1 passes through (never refused as self-window).
        hub.send_input(
            &WindowId::Display("1".to_owned()),
            WindowInputEvent::Move { x: 100.0, y: 200.0 },
            CallerKind::Local,
        )
        .await
        .unwrap();
        assert_eq!(host.inputs.lock().await.len(), 1);

        // `desktop_status` reflects the live viewer count.
        let st = hub.desktop_status(CallerKind::Local, false).await.unwrap();
        assert_eq!(st.viewing_count, 1);

        // `stop_all_desktop_streams` revokes active desktop streams and emits active_viewers=0.
        let stopped = hub.stop_all_desktop_streams().await;
        assert_eq!(stopped, 1);
        let ev2 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("expected DesktopViewingChanged on stop")
            .unwrap();
        assert_eq!(
            ev2,
            DesktopViewingEvent::DesktopViewingChanged {
                active_viewers: 0,
                displays: Vec::new(),
            }
        );
    }

    #[tokio::test]
    async fn session_locked_error_frame_preserves_code_over_ws_and_control_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::macos_default();
        let hub = WindowHub::with_host(
            test_runtime(dir.path()),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            Arc::clone(&host) as Arc<dyn Host>,
        );

        let reply = hub
            .open_window_rpc(
                WindowOpenReq {
                    window_id: "display-1".to_owned(),
                    engine: None,
                    codecs: vec![winstream::CodecKind::Jpeg],
                    prefer_hevc: false,
                    max_edge: None,
                    fps: None,
                    scale: None,
                },
                CallerKind::Local,
                None,
            )
            .await
            .unwrap();
        let ws_url = reply.ws_url.expect("expected loopback ws_url");
        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();

        let locked = Frame::session_locked(
            "P50 is locked \u{2014} unlock it to view; the view resumes automatically",
        )
        .unwrap();
        host.frame_tx
            .lock()
            .await
            .as_ref()
            .unwrap()
            .send(locked)
            .await
            .unwrap();

        let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("locked frame timeout")
            .unwrap()
            .unwrap();
        let WsMessage::Binary(raw) = msg else {
            panic!("expected binary frame");
        };
        let frame = Frame::decode_bytes(raw).unwrap();
        assert_eq!(frame.header.frame_type, FrameType::Error);
        let payload: ErrorPayload = serde_json::from_slice(&frame.payload).unwrap();
        assert!(payload.recoverable);
        assert_eq!(
            payload.code.as_deref(),
            Some(winstream::ERROR_CODE_SESSION_LOCKED)
        );
        assert!(payload.message.contains("P50 is locked"));

        // Verify ServerControlMsg::Error round-trip preserves `code`.
        let srv_msg = winstream::ServerControlMsg::Error(payload.clone());
        let json = serde_json::to_vec(&srv_msg).unwrap();
        let parsed: winstream::ServerControlMsg = serde_json::from_slice(&json).unwrap();
        let winstream::ServerControlMsg::Error(re) = parsed else {
            panic!("expected ServerControlMsg::Error");
        };
        let rebuilt = Frame::from_error_payload(&re).unwrap();
        let rebuilt_payload: ErrorPayload = serde_json::from_slice(&rebuilt.payload).unwrap();
        assert_eq!(rebuilt_payload, payload);

        let _ = ws.close(None).await;
        hub.shutdown().await;
    }
}
