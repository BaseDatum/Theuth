//! Private Unix domain socket host server and [`RemoteHost`] proxy client
//! (`<data_dir>/window-driver.sock`, mode `0600`, `<data_dir>/window-driver.json`,
//! design 240 §2.1–§2.2).
//!
//! Used on macOS (signed `theuth-desktop` `.app`) and Linux Wayland desktops
//! (`theuth-desktop` `.desktop` app-id + portal token binding). Peer UID is
//! enforced via `tokio::net::UnixStream::peer_cred()` (`getpeereid`/`LOCAL_PEERPID`
//! on macOS, `SO_PEERCRED` on Linux) alongside a constant-time 32-byte token check.

#![cfg(unix)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, mpsc, watch};

use crate::frame::{Frame, FrameHeader, HEADER_LEN, PointerTarget};
use crate::host::{
    CapturePermissionState, ControlMode, ControlModeReply, DisplayDescriptor, DriverHostKind,
    HeldModifiers, Host, HostError, HostPlatform, OpenedStream, QualityUpdate, StreamConfig,
    StreamMeta, WindowId, WindowInfo, WindowInputEvent, WindowInputReply, WindowResizeResult,
};
use crate::restore::SavedWindowFrame;

/// Filename of the private Unix domain socket inside `data_dir`.
pub const UDS_SOCK_FILE: &str = "window-driver.sock";
/// Filename of the owner-only driver discovery metadata inside `data_dir`.
pub const UDS_META_FILE: &str = "window-driver.json";
/// UDS wire protocol version.
pub const UDS_PROTOCOL_VERSION: u32 = 1;
/// Maximum time allowed for the initial UDS authentication handshake (hello + ack).
pub const UDS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum JSON control message size over UDS (`4 MiB`).
const MAX_JSON_MSG_BYTES: usize = 4 * 1024 * 1024;
/// Channel buffer depth for decoded frames on a [`RemoteHost`] stream subscription.
const REMOTE_STREAM_CHANNEL_CAP: usize = 16;

/// Peer credentials verified on an accepted Unix domain socket connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerCred {
    /// Effective UID of the connecting process.
    pub uid: u32,
    /// Effective GID of the connecting process.
    pub gid: u32,
    /// PID of the connecting process when reported by the OS (`LOCAL_PEERPID` / `SO_PEERCRED`).
    pub pid: Option<i32>,
}

/// Discovery metadata persisted atomically at `<data_dir>/window-driver.json` (mode `0600`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverMeta {
    /// PID of the hosting `theuth-desktop` process.
    pub pid: u32,
    /// Path to `<data_dir>/window-driver.sock`.
    pub sock: PathBuf,
    /// 32-byte hex-encoded authentication token.
    pub token: String,
    /// UDS protocol version (`UDS_PROTOCOL_VERSION`).
    pub version: u32,
}

impl DriverMeta {
    /// Read `<data_dir>/window-driver.json`, returning `Ok(None)` if absent.
    pub fn read(data_dir: &Path) -> Result<Option<Self>, HostError> {
        let path = data_dir.join(UDS_META_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => {
                let meta: Self = serde_json::from_slice(&bytes)
                    .map_err(|e| HostError::Protocol(format!("invalid {UDS_META_FILE}: {e}")))?;
                Ok(Some(meta))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(HostError::Io(e)),
        }
    }

    /// Atomically write `<data_dir>/window-driver.json` with mode `0600`.
    pub fn write(data_dir: &Path, meta: &Self) -> Result<(), HostError> {
        platform::files::private_dir(data_dir)?;
        let bytes = serde_json::to_vec_pretty(meta)
            .map_err(|e| HostError::Protocol(format!("serialize {UDS_META_FILE}: {e}")))?;
        platform::files::write_private(&data_dir.join(UDS_META_FILE), &bytes)?;
        Ok(())
    }

    /// Best-effort removal of `<data_dir>/window-driver.json`.
    pub fn remove(data_dir: &Path) {
        let _ = std::fs::remove_file(data_dir.join(UDS_META_FILE));
    }

    /// Check whether the recorded hosting process `pid` is still alive.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        platform::process::pid_alive(self.pid)
    }
}

/// Verify that the peer on `stream` has the exact same effective UID as this process.
pub fn verify_peer_uid(stream: &UnixStream) -> Result<PeerCred, HostError> {
    let cred = stream.peer_cred()?;
    // SAFETY: `libc::geteuid` is an always-safe POSIX syscall with no preconditions.
    let my_uid = unsafe { libc::geteuid() };
    if cred.uid() != my_uid {
        return Err(HostError::PermissionDenied(format!(
            "UDS peer uid {} does not match owner uid {my_uid}",
            cred.uid()
        )));
    }
    Ok(PeerCred {
        uid: cred.uid(),
        gid: cred.gid(),
        pid: cred.pid(),
    })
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

#[derive(Serialize, Deserialize)]
struct UdsHello {
    token: String,
    version: u32,
}

#[derive(Serialize, Deserialize)]
struct UdsHelloAck {
    ok: bool,
    platform: HostPlatform,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum UdsRequest {
    ListWindows {
        app_filter: Option<String>,
    },
    ListDisplays,
    CapturePermission {
        prompt: bool,
    },
    OpenStream {
        window_id: WindowId,
        config: StreamConfig,
    },
    CloseStream {
        stream_id: String,
    },
    SendInput {
        window_id: WindowId,
        event: WindowInputEvent,
    },
    ResizeWindow {
        window_id: WindowId,
        width: f64,
        height: f64,
    },
    FocusWindow {
        window_id: WindowId,
        pop_out: bool,
    },
    WarpPointer {
        window_id: WindowId,
        target: PointerTarget,
    },
    SetControlMode {
        window_id: WindowId,
        mode: ControlMode,
    },
    RequestIdr {
        window_id: WindowId,
    },
    UpdateQuality {
        window_id: WindowId,
        quality: QualityUpdate,
    },
    RestoreOrphaned {
        entries: Vec<SavedWindowFrame>,
    },
    Shutdown,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum UdsResponse {
    Ok,
    Windows { windows: Vec<WindowInfo> },
    Displays { displays: Vec<DisplayDescriptor> },
    CapturePermission { state: CapturePermissionState },
    StreamOpened { meta: StreamMeta },
    Input { reply: WindowInputReply },
    Resize { result: WindowResizeResult },
    ControlMode { reply: ControlModeReply },
    Error { code: UdsErrorCode, message: String },
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum UdsErrorCode {
    UnsupportedPlatform,
    WindowNotFound,
    StreamNotFound,
    PermissionDenied,
    RefusedInput,
    Unavailable,
    Protocol,
    Other,
}

impl UdsResponse {
    fn from_host_error(err: HostError) -> Self {
        let code = match &err {
            HostError::UnsupportedPlatform(_) => UdsErrorCode::UnsupportedPlatform,
            HostError::WindowNotFound(_) => UdsErrorCode::WindowNotFound,
            HostError::StreamNotFound(_) => UdsErrorCode::StreamNotFound,
            HostError::PermissionDenied(_) => UdsErrorCode::PermissionDenied,
            HostError::RefusedInput(_) => UdsErrorCode::RefusedInput,
            HostError::Unavailable(_) => UdsErrorCode::Unavailable,
            HostError::Protocol(_) | HostError::InvalidWindowId(_) => UdsErrorCode::Protocol,
            HostError::Io(_) | HostError::Other(_) => UdsErrorCode::Other,
        };
        Self::Error {
            code,
            message: err.to_string(),
        }
    }

    fn into_host_error(code: UdsErrorCode, message: String) -> HostError {
        match code {
            UdsErrorCode::UnsupportedPlatform => HostError::UnsupportedPlatform(message),
            UdsErrorCode::WindowNotFound => HostError::WindowNotFound(message),
            UdsErrorCode::StreamNotFound => HostError::StreamNotFound(message),
            UdsErrorCode::PermissionDenied => HostError::PermissionDenied(message),
            UdsErrorCode::RefusedInput => HostError::RefusedInput(message),
            UdsErrorCode::Unavailable => HostError::Unavailable(message),
            UdsErrorCode::Protocol => HostError::Protocol(message),
            UdsErrorCode::Other => HostError::Other(message),
        }
    }
}

async fn write_json<T: Serialize>(stream: &mut UnixStream, msg: &T) -> Result<(), HostError> {
    let body = serde_json::to_vec(msg)
        .map_err(|e| HostError::Protocol(format!("UDS JSON encode: {e}")))?;
    if body.len() > MAX_JSON_MSG_BYTES {
        return Err(HostError::Protocol(format!(
            "UDS JSON message {} bytes exceeds {MAX_JSON_MSG_BYTES}",
            body.len()
        )));
    }
    let len = (body.len() as u32).to_be_bytes();
    stream.write_all(&len).await?;
    stream.write_all(&body).await?;
    stream.flush().await?;
    Ok(())
}

async fn read_json<T: for<'de> Deserialize<'de>>(
    stream: &mut UnixStream,
) -> Result<Option<T>, HostError> {
    let mut len_buf = [0u8; 4];
    match stream.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(HostError::Io(e)),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_JSON_MSG_BYTES {
        return Err(HostError::Protocol(format!(
            "UDS JSON message length {len} exceeds {MAX_JSON_MSG_BYTES}"
        )));
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    let val = serde_json::from_slice(&body)
        .map_err(|e| HostError::Protocol(format!("UDS JSON decode: {e}")))?;
    Ok(Some(val))
}

async fn write_binary_frame(stream: &mut UnixStream, frame: &Frame) -> Result<(), HostError> {
    let mut hdr = frame.header;
    hdr.payload_len = frame.payload.len() as u32;
    let hdr_bytes = hdr.encode();
    stream.write_all(&hdr_bytes).await?;
    stream.write_all(&frame.payload).await?;
    Ok(())
}

async fn read_binary_frame(stream: &mut UnixStream) -> Result<Option<Frame>, HostError> {
    let mut hdr_bytes = [0u8; HEADER_LEN];
    match stream.read_exact(&mut hdr_bytes).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(HostError::Io(e)),
    }
    let header = FrameHeader::decode(&hdr_bytes).map_err(|e| HostError::Protocol(e.to_string()))?;
    let mut payload = vec![0u8; header.payload_len as usize];
    stream.read_exact(&mut payload).await?;
    Ok(Some(Frame {
        header,
        payload: Bytes::from(payload),
    }))
}

/// Server-side held-modifier and active-stream tracker so direct UDS callers
/// cannot bypass refused-chord checks via split `KeyDown` sequences and never
/// leave modifiers stuck down on stream close or shutdown.
#[derive(Default)]
struct UdsInputTracker {
    held: HashMap<WindowId, HeldModifiers>,
    stream_windows: HashMap<String, WindowId>,
}

impl UdsInputTracker {
    fn register_stream(&mut self, stream_id: String, window_id: WindowId) {
        self.stream_windows.insert(stream_id, window_id);
    }

    fn check_and_apply(
        &mut self,
        window_id: &WindowId,
        event: &WindowInputEvent,
        platform: HostPlatform,
    ) -> Result<(), HostError> {
        self.held
            .entry(window_id.clone())
            .or_default()
            .check_and_apply(event, platform)
    }

    fn unregister_stream_and_drain_releases(
        &mut self,
        stream_id: &str,
    ) -> Option<(WindowId, Vec<WindowInputEvent>)> {
        let wid = self.stream_windows.remove(stream_id)?;
        let still_active = self.stream_windows.values().any(|w| w == &wid);
        if still_active {
            return None;
        }
        let mut held = self.held.remove(&wid)?;
        let events = held.drain_release_events();
        (!events.is_empty()).then_some((wid, events))
    }

    fn drain_all_releases(&mut self) -> Vec<(WindowId, Vec<WindowInputEvent>)> {
        self.stream_windows.clear();
        let mut out = Vec::new();
        for (wid, mut held) in self.held.drain() {
            let events = held.drain_release_events();
            if !events.is_empty() {
                out.push((wid, events));
            }
        }
        out
    }
}

async fn release_modifiers_for_window(
    host: &Arc<dyn Host>,
    window_id: &WindowId,
    events: Vec<WindowInputEvent>,
) {
    for ev in events {
        let _ = host.send_input(window_id, ev).await;
    }
}

async fn cleanup_uds_stream(
    host: &Arc<dyn Host>,
    tracker: &Arc<Mutex<UdsInputTracker>>,
    stream_id: &str,
) {
    let to_release = tracker
        .lock()
        .await
        .unregister_stream_and_drain_releases(stream_id);
    if let Some((wid, events)) = to_release {
        release_modifiers_for_window(host, &wid, events).await;
    }
    let _ = host.close_stream(stream_id).await;
}

/// RAII cleanup guard ensuring an opened UDS stream is always closed on the host
/// even if the connection task is aborted or returns early.
struct UdsStreamCleanupGuard {
    host: Option<Arc<dyn Host>>,
    tracker: Option<Arc<Mutex<UdsInputTracker>>>,
    stream_id: String,
}

impl UdsStreamCleanupGuard {
    fn new(host: Arc<dyn Host>, tracker: Arc<Mutex<UdsInputTracker>>, stream_id: String) -> Self {
        Self {
            host: Some(host),
            tracker: Some(tracker),
            stream_id,
        }
    }

    fn disarm(&mut self) {
        self.host = None;
        self.tracker = None;
    }
}

impl Drop for UdsStreamCleanupGuard {
    fn drop(&mut self) {
        if let (Some(host), Some(tracker)) = (self.host.take(), self.tracker.take()) {
            let stream_id = std::mem::take(&mut self.stream_id);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    cleanup_uds_stream(&host, &tracker, &stream_id).await;
                });
            }
        }
    }
}

/// Private Unix domain socket server exposing a [`Host`] implementation to the
/// local `t` engine daemon.
pub struct UdsServer {
    data_dir: PathBuf,
    meta: DriverMeta,
    host: Arc<dyn Host>,
    tracker: Arc<Mutex<UdsInputTracker>>,
    stop_tx: watch::Sender<bool>,
    accept_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl UdsServer {
    /// Bind `<data_dir>/window-driver.sock` (mode `0600`), publish `<data_dir>/window-driver.json`,
    /// and spawn the authenticated accept loop serving `host`.
    pub fn bind(data_dir: &Path, host: Arc<dyn Host>) -> Result<Self, HostError> {
        Self::bind_with_handshake_timeout(data_dir, host, UDS_HANDSHAKE_TIMEOUT)
    }

    fn bind_with_handshake_timeout(
        data_dir: &Path,
        host: Arc<dyn Host>,
        handshake_timeout: Duration,
    ) -> Result<Self, HostError> {
        platform::files::private_dir(data_dir)?;
        let sock_path = data_dir.join(UDS_SOCK_FILE);
        // Remove any stale socket file left by an earlier process.
        if sock_path.exists() {
            let _ = std::fs::remove_file(&sock_path);
        }

        let listener = UnixListener::bind(&sock_path)?;
        platform::files::set_private(&sock_path)?;

        let raw_token: [u8; 32] = rand::random();
        let meta = DriverMeta {
            pid: std::process::id(),
            sock: sock_path.clone(),
            token: hex::encode(raw_token),
            version: UDS_PROTOCOL_VERSION,
        };
        DriverMeta::write(data_dir, &meta)?;

        let (stop_tx, mut stop_rx) = watch::channel(false);
        let server_host = Arc::clone(&host);
        let tracker = Arc::new(Mutex::new(UdsInputTracker::default()));
        let server_tracker = Arc::clone(&tracker);
        let expected_token = Arc::<str>::from(meta.token.as_str());

        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _addr)) => {
                                let host = Arc::clone(&server_host);
                                let tracker = Arc::clone(&server_tracker);
                                let token = Arc::clone(&expected_token);
                                tokio::spawn(async move {
                                    if let Err(e) = handle_connection(
                                        stream,
                                        host,
                                        tracker,
                                        &token,
                                        handshake_timeout,
                                    )
                                    .await
                                    {
                                        tracing::debug!(error = %e, "winstream UDS connection ended");
                                    }
                                });
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "winstream UDS accept error");
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            data_dir: data_dir.to_path_buf(),
            meta,
            host,
            tracker,
            stop_tx,
            accept_task: Mutex::new(Some(handle)),
        })
    }

    /// Discovery metadata written for this server.
    #[must_use]
    pub fn meta(&self) -> &DriverMeta {
        &self.meta
    }

    /// Turn HID ("Take control") off for every active window session tracked by this server,
    /// switching each back to background [`ControlMode::Pid`] through the existing
    /// [`Host::set_control_mode`] path.
    pub async fn release_hid_control(&self) -> usize {
        let window_ids: Vec<WindowId> = {
            let tracker = self.tracker.lock().await;
            let mut ids: Vec<WindowId> = tracker.stream_windows.values().cloned().collect();
            ids.sort_by_key(ToString::to_string);
            ids.dedup();
            ids
        };
        let mut released = 0usize;
        for wid in window_ids {
            match self.host.set_control_mode(&wid, ControlMode::Pid).await {
                Ok(reply) if reply.mode == ControlMode::Pid => {
                    released += 1;
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(
                        window_id = %wid,
                        error = %e,
                        "release HID control failed for active window"
                    );
                }
            }
        }
        released
    }

    /// Stop accepting new UDS connections, remove socket & metadata files, and shut down the host.
    pub async fn shutdown(&self) -> Result<(), HostError> {
        let _ = self.stop_tx.send(true);
        if let Some(handle) = self.accept_task.lock().await.take() {
            handle.abort();
            let _ = handle.await;
        }
        let to_release = self.tracker.lock().await.drain_all_releases();
        for (wid, events) in to_release {
            release_modifiers_for_window(&self.host, &wid, events).await;
        }
        let _ = std::fs::remove_file(&self.meta.sock);
        DriverMeta::remove(&self.data_dir);
        self.host.shutdown().await
    }
}

impl Drop for UdsServer {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
        let _ = std::fs::remove_file(&self.meta.sock);
        DriverMeta::remove(&self.data_dir);
    }
}

async fn handle_connection(
    mut stream: UnixStream,
    host: Arc<dyn Host>,
    tracker: Arc<Mutex<UdsInputTracker>>,
    expected_token: &str,
    handshake_timeout: Duration,
) -> Result<(), HostError> {
    let _cred = verify_peer_uid(&stream)?;

    let handshake = async {
        let Some(hello) = read_json::<UdsHello>(&mut stream).await? else {
            return Ok(false);
        };
        if hello.version != UDS_PROTOCOL_VERSION {
            let _ = write_json(
                &mut stream,
                &UdsHelloAck {
                    ok: false,
                    platform: host.platform(),
                    error: Some(format!(
                        "unsupported UDS protocol version {} (expected {UDS_PROTOCOL_VERSION})",
                        hello.version
                    )),
                },
            )
            .await;
            return Err(HostError::Protocol("UDS version mismatch".to_owned()));
        }
        if !constant_time_eq(hello.token.as_bytes(), expected_token.as_bytes()) {
            let _ = write_json(
                &mut stream,
                &UdsHelloAck {
                    ok: false,
                    platform: host.platform(),
                    error: Some("invalid UDS auth token".to_owned()),
                },
            )
            .await;
            return Err(HostError::PermissionDenied("invalid UDS token".to_owned()));
        }
        write_json(
            &mut stream,
            &UdsHelloAck {
                ok: true,
                platform: host.platform(),
                error: None,
            },
        )
        .await?;
        Ok(true)
    };

    let authed = tokio::time::timeout(handshake_timeout, handshake)
        .await
        .map_err(|_| HostError::Unavailable("UDS handshake timed out".to_owned()))??;
    if !authed {
        return Ok(());
    }

    while let Some(req) = read_json::<UdsRequest>(&mut stream).await? {
        match req {
            UdsRequest::OpenStream { window_id, config } => {
                match host.open_stream(&window_id, config).await {
                    Ok(mut opened) => {
                        let stream_id = opened.meta.stream_id.clone();
                        let resolved_wid = opened.meta.window_id.clone();
                        tracker
                            .lock()
                            .await
                            .register_stream(stream_id.clone(), resolved_wid);
                        let mut guard = UdsStreamCleanupGuard::new(
                            Arc::clone(&host),
                            Arc::clone(&tracker),
                            stream_id.clone(),
                        );

                        let ack_res = tokio::time::timeout(
                            handshake_timeout,
                            write_json(
                                &mut stream,
                                &UdsResponse::StreamOpened { meta: opened.meta },
                            ),
                        )
                        .await;
                        if matches!(ack_res, Ok(Ok(()))) {
                            // Switch this dedicated connection into raw 32-byte-framed binary streaming.
                            while let Some(frame) = opened.frames.recv().await {
                                if write_binary_frame(&mut stream, &frame).await.is_err() {
                                    break;
                                }
                            }
                        }

                        guard.disarm();
                        cleanup_uds_stream(&host, &tracker, &stream_id).await;
                        return Ok(());
                    }
                    Err(err) => {
                        write_json(&mut stream, &UdsResponse::from_host_error(err)).await?;
                    }
                }
            }
            other => {
                let resp = dispatch_unary(&host, &tracker, other).await;
                write_json(&mut stream, &resp).await?;
            }
        }
    }
    Ok(())
}

async fn dispatch_unary(
    host: &Arc<dyn Host>,
    tracker: &Arc<Mutex<UdsInputTracker>>,
    req: UdsRequest,
) -> UdsResponse {
    match req {
        UdsRequest::ListWindows { app_filter } => {
            match host.list_windows(app_filter.as_deref()).await {
                Ok(windows) => UdsResponse::Windows { windows },
                Err(e) => UdsResponse::from_host_error(e),
            }
        }
        UdsRequest::ListDisplays => match host.list_displays().await {
            Ok(displays) => UdsResponse::Displays { displays },
            Err(e) => UdsResponse::from_host_error(e),
        },
        UdsRequest::CapturePermission { prompt } => match host.capture_permission(prompt).await {
            Ok(state) => UdsResponse::CapturePermission { state },
            Err(e) => UdsResponse::from_host_error(e),
        },
        UdsRequest::CloseStream { stream_id } => {
            let to_release = tracker
                .lock()
                .await
                .unregister_stream_and_drain_releases(&stream_id);
            if let Some((wid, events)) = to_release {
                release_modifiers_for_window(host, &wid, events).await;
            }
            match host.close_stream(&stream_id).await {
                Ok(()) => UdsResponse::Ok,
                Err(e) => UdsResponse::from_host_error(e),
            }
        }
        UdsRequest::SendInput { window_id, event } => {
            if let Err(e) =
                tracker
                    .lock()
                    .await
                    .check_and_apply(&window_id, &event, host.platform())
            {
                return UdsResponse::from_host_error(e);
            }
            match host.send_input(&window_id, event).await {
                Ok(reply) => UdsResponse::Input { reply },
                Err(e) => UdsResponse::from_host_error(e),
            }
        }
        UdsRequest::ResizeWindow {
            window_id,
            width,
            height,
        } => match host.resize_window(&window_id, width, height).await {
            Ok(result) => UdsResponse::Resize { result },
            Err(e) => UdsResponse::from_host_error(e),
        },
        UdsRequest::FocusWindow { window_id, pop_out } => {
            match host.focus_window(&window_id, pop_out).await {
                Ok(()) => UdsResponse::Ok,
                Err(e) => UdsResponse::from_host_error(e),
            }
        }
        UdsRequest::WarpPointer { window_id, target } => {
            match host.warp_pointer(&window_id, target).await {
                Ok(()) => UdsResponse::Ok,
                Err(e) => UdsResponse::from_host_error(e),
            }
        }
        UdsRequest::SetControlMode { window_id, mode } => {
            match host.set_control_mode(&window_id, mode).await {
                Ok(reply) => UdsResponse::ControlMode { reply },
                Err(e) => UdsResponse::from_host_error(e),
            }
        }
        UdsRequest::RequestIdr { window_id } => match host.request_idr(&window_id).await {
            Ok(()) => UdsResponse::Ok,
            Err(e) => UdsResponse::from_host_error(e),
        },
        UdsRequest::UpdateQuality { window_id, quality } => {
            match host.update_quality(&window_id, quality).await {
                Ok(()) => UdsResponse::Ok,
                Err(e) => UdsResponse::from_host_error(e),
            }
        }
        UdsRequest::RestoreOrphaned { entries } => match host.restore_orphaned(&entries).await {
            Ok(()) => UdsResponse::Ok,
            Err(e) => UdsResponse::from_host_error(e),
        },
        UdsRequest::Shutdown => {
            let to_release = tracker.lock().await.drain_all_releases();
            for (wid, events) in to_release {
                release_modifiers_for_window(host, &wid, events).await;
            }
            match host.shutdown().await {
                Ok(()) => UdsResponse::Ok,
                Err(e) => UdsResponse::from_host_error(e),
            }
        }
        UdsRequest::OpenStream { .. } => {
            UdsResponse::from_host_error(HostError::Protocol("unexpected OpenStream".to_owned()))
        }
    }
}

/// [`Host`] proxy client speaking to a `theuth-desktop` [`UdsServer`] over `<data_dir>/window-driver.sock`.
pub struct RemoteHost {
    meta: DriverMeta,
    platform: HostPlatform,
    control: Mutex<Option<UnixStream>>,
}

impl RemoteHost {
    /// Discover `<data_dir>/window-driver.json`, verify the host PID is alive, and connect.
    pub async fn connect(data_dir: &Path) -> Result<Self, HostError> {
        let meta = DriverMeta::read(data_dir)?.ok_or_else(|| {
            HostError::Unavailable(format!(
                "{UDS_META_FILE} not found in {}",
                data_dir.display()
            ))
        })?;
        if !meta.is_alive() {
            return Err(HostError::Unavailable(format!(
                "window driver pid {} is not running",
                meta.pid
            )));
        }
        Self::connect_meta(meta).await
    }

    /// Connect and authenticate directly using a known [`DriverMeta`].
    pub async fn connect_meta(meta: DriverMeta) -> Result<Self, HostError> {
        let (stream, platform) = open_authenticated_stream(&meta).await?;
        Ok(Self {
            meta,
            platform,
            control: Mutex::new(Some(stream)),
        })
    }

    /// PID of the remote `theuth-desktop` driver process (used by crash watchdogs).
    #[must_use]
    pub fn driver_pid(&self) -> u32 {
        self.meta.pid
    }

    /// Discovery metadata for this remote driver.
    #[must_use]
    pub fn meta(&self) -> &DriverMeta {
        &self.meta
    }

    async fn rpc(&self, req: &UdsRequest) -> Result<UdsResponse, HostError> {
        let mut guard = self.control.lock().await;
        if guard.is_none() {
            let (stream, _) = open_authenticated_stream(&self.meta).await?;
            *guard = Some(stream);
        }
        let stream = guard.as_mut().expect("control stream initialized");
        let send_res = async {
            write_json(stream, req).await?;
            read_json::<UdsResponse>(stream).await?.ok_or_else(|| {
                HostError::Unavailable("UDS driver closed control connection".to_owned())
            })
        }
        .await;

        match send_res {
            Ok(resp) => Ok(resp),
            Err(first_err) => {
                // Drop broken connection and retry once if the driver is still alive.
                *guard = None;
                if !self.meta.is_alive() {
                    return Err(first_err);
                }
                let (mut stream, _) = open_authenticated_stream(&self.meta).await?;
                write_json(&mut stream, req).await?;
                let resp = read_json::<UdsResponse>(&mut stream)
                    .await?
                    .ok_or_else(|| {
                        HostError::Unavailable("UDS driver closed control connection".to_owned())
                    })?;
                *guard = Some(stream);
                Ok(resp)
            }
        }
    }
}

async fn open_authenticated_stream(
    meta: &DriverMeta,
) -> Result<(UnixStream, HostPlatform), HostError> {
    tokio::time::timeout(UDS_HANDSHAKE_TIMEOUT, async {
        let mut stream = UnixStream::connect(&meta.sock).await.map_err(|e| {
            HostError::Unavailable(format!("failed to connect to {}: {e}", meta.sock.display()))
        })?;
        let _cred = verify_peer_uid(&stream)?;
        write_json(
            &mut stream,
            &UdsHello {
                token: meta.token.clone(),
                version: UDS_PROTOCOL_VERSION,
            },
        )
        .await?;
        let ack: UdsHelloAck = read_json(&mut stream).await?.ok_or_else(|| {
            HostError::Unavailable("UDS driver closed during handshake".to_owned())
        })?;
        if !ack.ok {
            return Err(HostError::PermissionDenied(
                ack.error
                    .unwrap_or_else(|| "UDS handshake rejected".to_owned()),
            ));
        }
        Ok((stream, ack.platform))
    })
    .await
    .map_err(|_| HostError::Unavailable("UDS client handshake timed out".to_owned()))?
}

#[async_trait]
impl Host for RemoteHost {
    fn driver_host(&self) -> DriverHostKind {
        DriverHostKind::Desktop
    }

    fn platform(&self) -> HostPlatform {
        self.platform
    }

    async fn list_windows(&self, app_filter: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
        match self
            .rpc(&UdsRequest::ListWindows {
                app_filter: app_filter.map(str::to_owned),
            })
            .await?
        {
            UdsResponse::Windows { windows } => Ok(windows),
            UdsResponse::Error { code, message } => {
                Err(UdsResponse::into_host_error(code, message))
            }
            _ => Err(HostError::Protocol(
                "unexpected response to list_windows".to_owned(),
            )),
        }
    }

    async fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, HostError> {
        match self.rpc(&UdsRequest::ListDisplays).await? {
            UdsResponse::Displays { displays } => Ok(displays),
            UdsResponse::Error { code, message } => {
                Err(UdsResponse::into_host_error(code, message))
            }
            _ => Err(HostError::Protocol(
                "unexpected response to list_displays".to_owned(),
            )),
        }
    }

    async fn capture_permission(&self, prompt: bool) -> Result<CapturePermissionState, HostError> {
        match self.rpc(&UdsRequest::CapturePermission { prompt }).await? {
            UdsResponse::CapturePermission { state } => Ok(state),
            UdsResponse::Error { code, message } => {
                Err(UdsResponse::into_host_error(code, message))
            }
            _ => Err(HostError::Protocol(
                "unexpected response to capture_permission".to_owned(),
            )),
        }
    }

    async fn open_stream(
        &self,
        window_id: &WindowId,
        config: StreamConfig,
    ) -> Result<OpenedStream, HostError> {
        // Dedicated UDS connection per active video stream to avoid head-of-line blocking.
        let (mut stream, _) = open_authenticated_stream(&self.meta).await?;
        write_json(
            &mut stream,
            &UdsRequest::OpenStream {
                window_id: window_id.clone(),
                config,
            },
        )
        .await?;
        let resp: UdsResponse = read_json(&mut stream).await?.ok_or_else(|| {
            HostError::Unavailable("UDS driver closed during open_stream".to_owned())
        })?;
        let meta = match resp {
            UdsResponse::StreamOpened { meta } => meta,
            UdsResponse::Error { code, message } => {
                return Err(UdsResponse::into_host_error(code, message));
            }
            _ => {
                return Err(HostError::Protocol(
                    "unexpected response to open_stream".to_owned(),
                ));
            }
        };

        let (tx, rx) = mpsc::channel(REMOTE_STREAM_CHANNEL_CAP);
        tokio::spawn(async move {
            while let Ok(Some(frame)) = read_binary_frame(&mut stream).await {
                if tx.send(frame).await.is_err() {
                    break;
                }
            }
        });

        Ok(OpenedStream { meta, frames: rx })
    }

    async fn close_stream(&self, stream_id: &str) -> Result<(), HostError> {
        match self
            .rpc(&UdsRequest::CloseStream {
                stream_id: stream_id.to_owned(),
            })
            .await?
        {
            UdsResponse::Ok => Ok(()),
            UdsResponse::Error { code, message } => {
                Err(UdsResponse::into_host_error(code, message))
            }
            _ => Err(HostError::Protocol(
                "unexpected response to close_stream".to_owned(),
            )),
        }
    }

    async fn send_input(
        &self,
        window_id: &WindowId,
        event: WindowInputEvent,
    ) -> Result<WindowInputReply, HostError> {
        match self
            .rpc(&UdsRequest::SendInput {
                window_id: window_id.clone(),
                event,
            })
            .await?
        {
            UdsResponse::Input { reply } => Ok(reply),
            UdsResponse::Error { code, message } => {
                Err(UdsResponse::into_host_error(code, message))
            }
            _ => Err(HostError::Protocol(
                "unexpected response to send_input".to_owned(),
            )),
        }
    }

    async fn resize_window(
        &self,
        window_id: &WindowId,
        width: f64,
        height: f64,
    ) -> Result<WindowResizeResult, HostError> {
        match self
            .rpc(&UdsRequest::ResizeWindow {
                window_id: window_id.clone(),
                width,
                height,
            })
            .await?
        {
            UdsResponse::Resize { result } => Ok(result),
            UdsResponse::Error { code, message } => {
                Err(UdsResponse::into_host_error(code, message))
            }
            _ => Err(HostError::Protocol(
                "unexpected response to resize_window".to_owned(),
            )),
        }
    }

    async fn focus_window(&self, window_id: &WindowId, pop_out: bool) -> Result<(), HostError> {
        match self
            .rpc(&UdsRequest::FocusWindow {
                window_id: window_id.clone(),
                pop_out,
            })
            .await?
        {
            UdsResponse::Ok => Ok(()),
            UdsResponse::Error { code, message } => {
                Err(UdsResponse::into_host_error(code, message))
            }
            _ => Err(HostError::Protocol(
                "unexpected response to focus_window".to_owned(),
            )),
        }
    }

    async fn warp_pointer(
        &self,
        window_id: &WindowId,
        target: PointerTarget,
    ) -> Result<(), HostError> {
        match self
            .rpc(&UdsRequest::WarpPointer {
                window_id: window_id.clone(),
                target,
            })
            .await?
        {
            UdsResponse::Ok => Ok(()),
            UdsResponse::Error { code, message } => {
                Err(UdsResponse::into_host_error(code, message))
            }
            _ => Err(HostError::Protocol(
                "unexpected response to warp_pointer".to_owned(),
            )),
        }
    }

    async fn set_control_mode(
        &self,
        window_id: &WindowId,
        mode: ControlMode,
    ) -> Result<ControlModeReply, HostError> {
        match self
            .rpc(&UdsRequest::SetControlMode {
                window_id: window_id.clone(),
                mode,
            })
            .await?
        {
            UdsResponse::ControlMode { reply } => Ok(reply),
            UdsResponse::Error { code, message } => {
                Err(UdsResponse::into_host_error(code, message))
            }
            _ => Err(HostError::Protocol(
                "unexpected response to set_control_mode".to_owned(),
            )),
        }
    }

    async fn request_idr(&self, window_id: &WindowId) -> Result<(), HostError> {
        match self
            .rpc(&UdsRequest::RequestIdr {
                window_id: window_id.clone(),
            })
            .await?
        {
            UdsResponse::Ok => Ok(()),
            UdsResponse::Error { code, message } => {
                Err(UdsResponse::into_host_error(code, message))
            }
            _ => Err(HostError::Protocol(
                "unexpected response to request_idr".to_owned(),
            )),
        }
    }

    async fn update_quality(
        &self,
        window_id: &WindowId,
        quality: QualityUpdate,
    ) -> Result<(), HostError> {
        match self
            .rpc(&UdsRequest::UpdateQuality {
                window_id: window_id.clone(),
                quality,
            })
            .await?
        {
            UdsResponse::Ok => Ok(()),
            UdsResponse::Error { code, message } => {
                Err(UdsResponse::into_host_error(code, message))
            }
            _ => Err(HostError::Protocol(
                "unexpected response to update_quality".to_owned(),
            )),
        }
    }

    async fn restore_orphaned(&self, entries: &[SavedWindowFrame]) -> Result<(), HostError> {
        match self
            .rpc(&UdsRequest::RestoreOrphaned {
                entries: entries.to_vec(),
            })
            .await?
        {
            UdsResponse::Ok => Ok(()),
            UdsResponse::Error { code, message } => {
                Err(UdsResponse::into_host_error(code, message))
            }
            _ => Err(HostError::Protocol(
                "unexpected response to restore_orphaned".to_owned(),
            )),
        }
    }

    async fn shutdown(&self) -> Result<(), HostError> {
        match self.rpc(&UdsRequest::Shutdown).await? {
            UdsResponse::Ok => Ok(()),
            UdsResponse::Error { code, message } => {
                Err(UdsResponse::into_host_error(code, message))
            }
            _ => Err(HostError::Protocol(
                "unexpected response to shutdown".to_owned(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{CodecKind, FrameFlags, FrameType};
    use crate::host::{EncoderBackend, WindowBounds, WindowCapabilities};

    struct MockHost;

    #[async_trait]
    impl Host for MockHost {
        fn driver_host(&self) -> DriverHostKind {
            DriverHostKind::Desktop
        }

        fn platform(&self) -> HostPlatform {
            HostPlatform::Macos
        }

        async fn list_windows(&self, _app: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
            Ok(vec![WindowInfo {
                window_id: WindowId::MacOs(42),
                title: "Notes".to_owned(),
                app: "TextEdit".to_owned(),
                pid: 1234,
                bounds: Some(WindowBounds {
                    x: 10.0,
                    y: 20.0,
                    width: 640.0,
                    height: 480.0,
                }),
                focused: true,
                minimized: false,
                app_id: Some("com.apple.TextEdit".to_owned()),
                display_id: Some(1),
                scale: 2.0,
            }])
        }

        async fn open_stream(
            &self,
            window_id: &WindowId,
            _config: StreamConfig,
        ) -> Result<OpenedStream, HostError> {
            let (tx, rx) = mpsc::channel(4);
            let f1 = Frame::new(
                FrameHeader {
                    version: 1,
                    frame_type: FrameType::VideoKey,
                    flags: FrameFlags::NONE.with(FrameFlags::HIDPI_2X),
                    gop_id: 1,
                    seq: 1,
                    pts_us: 1000,
                    width_px: 1280,
                    height_px: 960,
                    logical_w: 640,
                    logical_h: 480,
                    payload_len: 4,
                },
                vec![0, 0, 0, 1],
            )
            .unwrap();
            let f2 = Frame::closed("window_closed").unwrap();
            tokio::spawn(async move {
                let _ = tx.send(f1).await;
                let _ = tx.send(f2).await;
            });

            Ok(OpenedStream {
                meta: StreamMeta {
                    stream_id: "s-1".to_owned(),
                    window_id: window_id.clone(),
                    codec: CodecKind::Avc1,
                    width_px: 1280,
                    height_px: 960,
                    logical_w: 640.0,
                    logical_h: 480.0,
                    scale: 2.0,
                    title: "Notes".to_owned(),
                    app: "TextEdit".to_owned(),
                    control_mode: ControlMode::Pid,
                    degraded_inplace: false,
                    capabilities: WindowCapabilities {
                        background_input: true,
                        resize: true,
                        virtual_display: true,
                        take_control: true,
                        encoder: EncoderBackend::Videotoolbox,
                        platform: HostPlatform::Macos,
                    },
                },
                frames: rx,
            })
        }

        async fn close_stream(&self, _stream_id: &str) -> Result<(), HostError> {
            Ok(())
        }

        async fn send_input(
            &self,
            _window_id: &WindowId,
            _event: WindowInputEvent,
        ) -> Result<WindowInputReply, HostError> {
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
            Ok(WindowResizeResult {
                requested_w: width,
                requested_h: height,
                actual_w: width,
                actual_h: height,
                clamped: false,
            })
        }

        async fn focus_window(
            &self,
            _window_id: &WindowId,
            _pop_out: bool,
        ) -> Result<(), HostError> {
            Ok(())
        }

        async fn set_control_mode(
            &self,
            _window_id: &WindowId,
            mode: ControlMode,
        ) -> Result<ControlModeReply, HostError> {
            Ok(ControlModeReply {
                mode,
                degraded_inplace: false,
                capabilities: WindowCapabilities {
                    background_input: true,
                    resize: true,
                    virtual_display: true,
                    take_control: true,
                    encoder: EncoderBackend::Videotoolbox,
                    platform: HostPlatform::Macos,
                },
            })
        }

        async fn request_idr(&self, _window_id: &WindowId) -> Result<(), HostError> {
            Ok(())
        }

        async fn shutdown(&self) -> Result<(), HostError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn uds_handshake_token_auth_and_binary_streaming() {
        let dir = tempfile::tempdir().unwrap();
        let server = UdsServer::bind(dir.path(), Arc::new(MockHost)).unwrap();

        // Socket and metadata file must be mode 0600.
        assert_eq!(
            platform::files::file_mode(&dir.path().join(UDS_META_FILE)).unwrap(),
            Some(0o600)
        );

        // Wrong token must be rejected.
        let mut bad_meta = server.meta().clone();
        bad_meta.token = "00".repeat(32);
        let err = RemoteHost::connect_meta(bad_meta).await.err().unwrap();
        assert!(matches!(err, HostError::PermissionDenied(_)));

        // Valid connection works for unary RPC + dedicated binary frame stream.
        let remote = RemoteHost::connect(dir.path()).await.unwrap();
        assert_eq!(remote.driver_host(), DriverHostKind::Desktop);
        assert_eq!(remote.platform(), HostPlatform::Macos);
        assert_eq!(remote.driver_pid(), std::process::id());

        let wins = remote.list_windows(None).await.unwrap();
        assert_eq!(wins.len(), 1);
        assert_eq!(wins[0].window_id, WindowId::MacOs(42));

        let resized = remote
            .resize_window(&WindowId::MacOs(42), 900.0, 700.0)
            .await
            .unwrap();
        assert_eq!(resized.actual_w, 900.0);

        let mut opened = remote
            .open_stream(
                &WindowId::MacOs(42),
                StreamConfig {
                    codecs: vec![CodecKind::Avc1, CodecKind::Jpeg],
                    prefer_hevc: false,
                    allow_hevc: true,
                    max_edge: 2560,
                    fps: 60,
                    scale: 2,
                },
            )
            .await
            .unwrap();
        assert_eq!(opened.meta.stream_id, "s-1");

        let f1 = opened.frames.recv().await.expect("first binary frame");
        assert_eq!(f1.header.frame_type, FrameType::VideoKey);
        assert_eq!(&f1.payload[..], &[0, 0, 0, 1]);

        let f2 = opened.frames.recv().await.expect("closed frame");
        assert_eq!(f2.header.frame_type, FrameType::Closed);

        server.shutdown().await.unwrap();
        assert!(!dir.path().join(UDS_SOCK_FILE).exists());
        assert!(!dir.path().join(UDS_META_FILE).exists());
    }

    struct RecordingHost {
        platform: HostPlatform,
        inputs: Mutex<Vec<WindowInputEvent>>,
        closed: Mutex<Vec<String>>,
        frame_tx: Mutex<Option<mpsc::Sender<Frame>>>,
        open_delay: Duration,
    }

    impl RecordingHost {
        fn new(platform: HostPlatform, open_delay: Duration) -> Arc<Self> {
            Arc::new(Self {
                platform,
                inputs: Mutex::new(Vec::new()),
                closed: Mutex::new(Vec::new()),
                frame_tx: Mutex::new(None),
                open_delay,
            })
        }
    }

    #[async_trait]
    impl Host for RecordingHost {
        fn driver_host(&self) -> DriverHostKind {
            DriverHostKind::Desktop
        }

        fn platform(&self) -> HostPlatform {
            self.platform
        }

        async fn list_windows(&self, _app: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
            Ok(Vec::new())
        }

        async fn open_stream(
            &self,
            window_id: &WindowId,
            _config: StreamConfig,
        ) -> Result<OpenedStream, HostError> {
            if !self.open_delay.is_zero() {
                tokio::time::sleep(self.open_delay).await;
            }
            let (tx, rx) = mpsc::channel(4);
            *self.frame_tx.lock().await = Some(tx);
            Ok(OpenedStream {
                meta: StreamMeta {
                    stream_id: "rec-1".to_owned(),
                    window_id: window_id.clone(),
                    codec: CodecKind::Avc1,
                    width_px: 640,
                    height_px: 480,
                    logical_w: 640.0,
                    logical_h: 480.0,
                    scale: 1.0,
                    title: "Rec".to_owned(),
                    app: "RecApp".to_owned(),
                    control_mode: ControlMode::Pid,
                    degraded_inplace: false,
                    capabilities: WindowCapabilities {
                        background_input: true,
                        resize: true,
                        virtual_display: false,
                        take_control: true,
                        encoder: EncoderBackend::Openh264,
                        platform: self.platform,
                    },
                },
                frames: rx,
            })
        }

        async fn close_stream(&self, stream_id: &str) -> Result<(), HostError> {
            self.closed.lock().await.push(stream_id.to_owned());
            Ok(())
        }

        async fn send_input(
            &self,
            _window_id: &WindowId,
            event: WindowInputEvent,
        ) -> Result<WindowInputReply, HostError> {
            self.inputs.lock().await.push(event);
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
            Ok(WindowResizeResult {
                requested_w: width,
                requested_h: height,
                actual_w: width,
                actual_h: height,
                clamped: false,
            })
        }

        async fn focus_window(
            &self,
            _window_id: &WindowId,
            _pop_out: bool,
        ) -> Result<(), HostError> {
            Ok(())
        }

        async fn set_control_mode(
            &self,
            _window_id: &WindowId,
            mode: ControlMode,
        ) -> Result<ControlModeReply, HostError> {
            Ok(ControlModeReply {
                mode,
                degraded_inplace: false,
                capabilities: WindowCapabilities {
                    background_input: true,
                    resize: true,
                    virtual_display: false,
                    take_control: true,
                    encoder: EncoderBackend::Openh264,
                    platform: self.platform,
                },
            })
        }

        async fn request_idr(&self, _window_id: &WindowId) -> Result<(), HostError> {
            Ok(())
        }

        async fn shutdown(&self) -> Result<(), HostError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn uds_handshake_times_out_for_silent_peer() {
        let dir = tempfile::tempdir().unwrap();
        let server = UdsServer::bind_with_handshake_timeout(
            dir.path(),
            Arc::new(MockHost),
            Duration::from_millis(80),
        )
        .unwrap();

        // Connect and send nothing; server must close the socket after handshake timeout.
        let mut raw = UnixStream::connect(&server.meta().sock).await.unwrap();
        let mut buf = [0u8; 16];
        let n = tokio::time::timeout(Duration::from_secs(2), raw.read(&mut buf))
            .await
            .expect("server should disconnect silent client")
            .unwrap();
        assert_eq!(n, 0, "expected EOF after handshake timeout");

        server.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn uds_open_stream_cleans_up_when_client_drops_before_ack() {
        let dir = tempfile::tempdir().unwrap();
        let host = RecordingHost::new(HostPlatform::Macos, Duration::from_millis(80));
        let server = UdsServer::bind(dir.path(), Arc::clone(&host) as Arc<dyn Host>).unwrap();

        let (mut raw, _) = open_authenticated_stream(server.meta()).await.unwrap();
        write_json(
            &mut raw,
            &UdsRequest::OpenStream {
                window_id: WindowId::MacOs(42),
                config: StreamConfig {
                    codecs: vec![CodecKind::Avc1],
                    prefer_hevc: false,
                    allow_hevc: false,
                    max_edge: 1280,
                    fps: 30,
                    scale: 1,
                },
            },
        )
        .await
        .unwrap();
        // Disconnect immediately while open_stream is still running so StreamOpened write fails.
        drop(raw);

        tokio::time::timeout(Duration::from_secs(2), async {
            while host.closed.lock().await.is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("server must close leaked stream when client drops before ack");
        assert_eq!(host.closed.lock().await.as_slice(), &["rec-1"]);

        server.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn uds_blocks_split_modifier_refused_chords_and_releases_on_close() {
        use crate::host::KeyModifiers;

        let dir = tempfile::tempdir().unwrap();
        let host = RecordingHost::new(HostPlatform::LinuxX11, Duration::ZERO);
        let server = UdsServer::bind(dir.path(), Arc::clone(&host) as Arc<dyn Host>).unwrap();
        let remote = RemoteHost::connect(dir.path()).await.unwrap();
        let wid = WindowId::X11(100);

        let opened = remote
            .open_stream(
                &wid,
                StreamConfig {
                    codecs: vec![CodecKind::Avc1],
                    prefer_hevc: false,
                    allow_hevc: false,
                    max_edge: 1280,
                    fps: 30,
                    scale: 1,
                },
            )
            .await
            .unwrap();

        let kd = |code: &str| WindowInputEvent::KeyDown {
            dom_code: code.to_owned(),
            text: None,
            modifiers: KeyModifiers::default(),
            repeat: false,
        };
        remote.send_input(&wid, kd("ControlLeft")).await.unwrap();
        remote.send_input(&wid, kd("AltLeft")).await.unwrap();

        // Both Delete and Backspace with zeroed modifiers must be refused via held modifiers.
        assert!(matches!(
            remote.send_input(&wid, kd("Delete")).await,
            Err(HostError::RefusedInput(_))
        ));
        assert!(matches!(
            remote.send_input(&wid, kd("Backspace")).await,
            Err(HostError::RefusedInput(_))
        ));

        // Closing the stream releases held ControlLeft and AltLeft via synthetic KeyUp.
        remote.close_stream(&opened.meta.stream_id).await.unwrap();
        let inputs = host.inputs.lock().await.clone();
        let key_ups: Vec<&str> = inputs
            .iter()
            .filter_map(|e| match e {
                WindowInputEvent::KeyUp { dom_code, .. } => Some(dom_code.as_str()),
                _ => None,
            })
            .collect();
        assert!(key_ups.contains(&"ControlLeft"), "key_ups={key_ups:?}");
        assert!(key_ups.contains(&"AltLeft"), "key_ups={key_ups:?}");

        server.shutdown().await.unwrap();
    }
}
