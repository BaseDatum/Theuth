//! Cross-platform native window capture, hardware video encoding, input
//! injection, crash-recovery restore journal, Unix UDS host/client transport,
//! and binary wire framing for live native window panes (`show_window`, design 240).
//!
//! This crate intentionally carries zero engine dependencies (`runtime`,
//! `kameo`, `computer`, `agent`) so both `theuth-desktop` (Tauri shell) and
//! `t` (`crates/computer`, `crates/link`) can share the exact same host trait,
//! wire format, and Annex-B → AVCC/HVCC framer.

use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use tokio::sync::mpsc;

pub mod avcc;
pub mod fallback;
pub mod frame;
pub mod host;
pub mod restore;
#[cfg(unix)]
pub mod uds;

#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;
#[cfg(target_os = "linux")]
pub mod linux;

pub use avcc::{AnnexBFramer, AvccError, FramedAccessUnit};
pub use fallback::UnsupportedHost;
pub use frame::{
    ClientControlMsg, ClosedPayload, CodecKind, ERROR_CODE_SESSION_LOCKED, ErrorPayload, Frame,
    FrameError, FrameFlags, FrameHeader, FrameType, GeometryPayload, HEADER_LEN, MAX_PAYLOAD_BYTES,
    MAX_QUEUED_FRAMES, PointerTarget, REASON_APP_QUIT, REASON_DRIVER_EXITED, REASON_REVOKED,
    REASON_WINDOW_CLOSED, ServerControlMsg, VideoConfigPayload, WIRE_VERSION, WindowOpenAck,
};
pub use host::{
    CapturePermissionState, ControlMode, ControlModeReply, DEFAULT_LOCAL_FPS,
    DEFAULT_LOCAL_MAX_EDGE, DEFAULT_LOCAL_SCALE, DEFAULT_REMOTE_FPS, DEFAULT_REMOTE_MAX_EDGE,
    DEFAULT_REMOTE_SCALE, DisplayDescriptor, DriverHostKind, EncoderBackend, HeldModifiers, Host,
    HostConfig, HostError, HostPlatform, KeyModifiers, ModifierKey, MouseButton, OpenedStream,
    QualityUpdate, StreamConfig, StreamMeta, WindowBounds, WindowCapabilities, WindowId,
    WindowIdError, WindowInfo, WindowInputEvent, WindowInputReply, WindowOpenReply, WindowOpenReq,
    WindowResizeReply, WindowResizeResult, WindowSummary, check_input_allowed, is_refused_chord,
    is_refused_chord_with_modifiers, is_refused_key_event, modifier_key_for_dom_code,
    pointer_target_point, split_engine_prefix,
};
pub use restore::{
    RESTORE_JOURNAL_FILE, RESTORE_JOURNAL_VERSION, RestoreJournal, RestoreJournalData,
    SavedWindowFrame,
};
#[cfg(unix)]
pub use uds::{
    DriverMeta, PeerCred, RemoteHost, UDS_HANDSHAKE_TIMEOUT, UDS_META_FILE, UDS_PROTOCOL_VERSION,
    UDS_SOCK_FILE, UdsServer, verify_peer_uid,
};

/// Platform-dispatched in-process [`Host`] implementation.
///
/// Dispatches statically at compile time to:
/// - `macos::MacOsHost` on macOS
/// - `windows::WindowsHost` on Windows
/// - `linux::LinuxHost` on Linux
/// - `fallback::UnsupportedHost` on other targets (iOS, Android, BSDs)
pub struct LocalHost {
    #[cfg(target_os = "macos")]
    inner: macos::MacOsHost,
    #[cfg(target_os = "windows")]
    inner: windows::WindowsHost,
    #[cfg(target_os = "linux")]
    inner: linux::LinuxHost,
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    inner: fallback::UnsupportedHost,
}

impl LocalHost {
    /// Instantiate the native [`Host`] driver for the current operating system.
    pub fn new(config: HostConfig) -> Result<Self, HostError> {
        #[cfg(target_os = "macos")]
        {
            Ok(Self {
                inner: macos::MacOsHost::new(config)?,
            })
        }
        #[cfg(target_os = "windows")]
        {
            Ok(Self {
                inner: windows::WindowsHost::new(config)?,
            })
        }
        #[cfg(target_os = "linux")]
        {
            Ok(Self {
                inner: linux::LinuxHost::new(config)?,
            })
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = config;
            Ok(Self {
                inner: fallback::UnsupportedHost::new(
                    HostPlatform::LinuxX11,
                    "live native window capture is unsupported on this target OS",
                ),
            })
        }
    }
}

#[async_trait]
impl Host for LocalHost {
    fn driver_host(&self) -> DriverHostKind {
        self.inner.driver_host()
    }

    fn platform(&self) -> HostPlatform {
        self.inner.platform()
    }

    async fn list_windows(&self, app_filter: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
        self.inner.list_windows(app_filter).await
    }

    async fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, HostError> {
        self.inner.list_displays().await
    }

    async fn capture_permission(&self, prompt: bool) -> Result<CapturePermissionState, HostError> {
        self.inner.capture_permission(prompt).await
    }

    async fn open_stream(
        &self,
        window_id: &WindowId,
        config: StreamConfig,
    ) -> Result<OpenedStream, HostError> {
        self.inner.open_stream(window_id, config).await
    }

    async fn close_stream(&self, stream_id: &str) -> Result<(), HostError> {
        self.inner.close_stream(stream_id).await
    }

    async fn send_input(
        &self,
        window_id: &WindowId,
        event: WindowInputEvent,
    ) -> Result<WindowInputReply, HostError> {
        self.inner.send_input(window_id, event).await
    }

    async fn resize_window(
        &self,
        window_id: &WindowId,
        width: f64,
        height: f64,
    ) -> Result<WindowResizeResult, HostError> {
        self.inner.resize_window(window_id, width, height).await
    }

    async fn focus_window(&self, window_id: &WindowId, pop_out: bool) -> Result<(), HostError> {
        self.inner.focus_window(window_id, pop_out).await
    }

    async fn warp_pointer(
        &self,
        window_id: &WindowId,
        target: PointerTarget,
    ) -> Result<(), HostError> {
        self.inner.warp_pointer(window_id, target).await
    }

    async fn set_control_mode(
        &self,
        window_id: &WindowId,
        mode: ControlMode,
    ) -> Result<ControlModeReply, HostError> {
        self.inner.set_control_mode(window_id, mode).await
    }

    async fn request_idr(&self, window_id: &WindowId) -> Result<(), HostError> {
        self.inner.request_idr(window_id).await
    }

    async fn update_quality(
        &self,
        window_id: &WindowId,
        quality: QualityUpdate,
    ) -> Result<(), HostError> {
        self.inner.update_quality(window_id, quality).await
    }

    async fn restore_orphaned(&self, entries: &[SavedWindowFrame]) -> Result<(), HostError> {
        self.inner.restore_orphaned(entries).await
    }

    async fn shutdown(&self) -> Result<(), HostError> {
        self.inner.shutdown().await
    }
}

/// Active bidirectional remote window stream opened through [`WindowBridge`].
///
/// Used by `crates/link` (Noise Link Mode 4) to pump 32-byte-framed binary packets
/// without depending on `crates/computer`.
pub struct BridgedWindowStream {
    /// Initial handshake reply serialized in `WindowOpenAck::ok(reply)`.
    pub reply: WindowOpenReply,
    /// Outbound wire frames (`VideoConfig`, `VideoKey`, `VideoDelta`, `JpegFrame`, `Geometry`, `Closed`, `Error`).
    pub outbound: mpsc::Receiver<Frame>,
    /// Inbound wire frames from the remote client (primarily `FrameType::ClientControl`).
    pub inbound: mpsc::Sender<Frame>,
}

/// Extension trait registered in `runtime::Runtime::extension` via [`WindowBridgeSlot`]
/// by `crates/computer` so `crates/link` can open remote window streams (Mode 4)
/// without depending on `crates/computer` (§2.1, §3.7).
#[async_trait]
pub trait WindowBridge: Send + Sync {
    /// Enforce remote window policy (`computer.remote_windows`), open a local or
    /// mesh `ALPN_WINDOW` stream for `req`, and return the bridged frame channels.
    async fn open_remote_window(
        &self,
        req: WindowOpenReq,
    ) -> Result<BridgedWindowStream, HostError>;
}

/// Cloneable `Runtime::extension` slot holding the registered [`WindowBridge`].
///
/// `crates/computer` registers its hub with `rt.extension(WindowBridgeSlot::default).set(bridge)`,
/// and `crates/link` looks it up via `rt.extension(WindowBridgeSlot::default).get()`.
#[derive(Clone, Default)]
pub struct WindowBridgeSlot(Arc<RwLock<Option<Arc<dyn WindowBridge>>>>);

impl WindowBridgeSlot {
    /// Register or replace the active [`WindowBridge`].
    pub fn set(&self, bridge: Arc<dyn WindowBridge>) {
        if let Ok(mut guard) = self.0.write() {
            *guard = Some(bridge);
        }
    }

    /// Clear the registered [`WindowBridge`] on plugin shutdown.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.0.write() {
            *guard = None;
        }
    }

    /// Retrieve the currently registered [`WindowBridge`], if `computer` is running.
    #[must_use]
    pub fn get(&self) -> Option<Arc<dyn WindowBridge>> {
        self.0.read().ok().and_then(|g| g.clone())
    }
}
