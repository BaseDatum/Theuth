//! macOS native window streaming driver (design 240 §2.1, §5).
//!
//! Assembles:
//! - [`vdisplay`]: On-demand runtime-resolved `CGVirtualDisplay` (diagonal origin, `keep_main`)
//! - [`ax_resize`]: Direct `AXUIElement` window enumeration, `AXEnhancedUserInterface` guard,
//!   `Size → Position → Size` move/resize, and post-move readback
//! - [`skylight`]: Runtime `dlopen`/`dlsym` SkyLight `SLEventPostToPid` background input,
//!   HID "Take control" input, `FocusGuard`, and W3C `dom_code` → `CGKeyCode` mapping
//! - [`encoder`]: VideoToolbox H.264/HEVC low-latency hardware encoder + CPU JPEG fallback
//! - [`capture`]: `screencapturekit 12.0.1` `SCStream` manager with zero-copy pixel handoff

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGAssociateMouseAndMouseCursorPosition, CGDirectDisplayID, CGDisplayBounds,
    CGDisplayCopyDisplayMode, CGDisplayMode, CGError, CGEvent, CGEventSource, CGEventSourceStateID,
    CGGetActiveDisplayList, CGMainDisplayID, CGPreflightScreenCaptureAccess,
    CGRequestScreenCaptureAccess, CGWarpMouseCursorPosition, CGWindowID,
};
use tokio::sync::mpsc;

use crate::frame::{CodecKind, Frame, GeometryPayload, PointerTarget, REASON_DRIVER_EXITED};
use crate::host::{
    CapturePermissionState, ControlMode, ControlModeReply, DisplayDescriptor, DriverHostKind, Host,
    HostConfig, HostError, HostPlatform, OpenedStream, QualityUpdate, StreamConfig, StreamMeta,
    WindowBounds, WindowCapabilities, WindowId, WindowInfo, WindowInputEvent, WindowInputReply,
    WindowResizeResult, check_input_allowed, pointer_target_point,
};
use crate::restore::{RestoreJournal, SavedWindowFrame};

pub mod ax_resize;
pub mod capture;
pub mod encoder;
pub mod skylight;
pub mod vdisplay;

pub use vdisplay::{MainThreadRunner, register_main_thread_executor};

/// Outbound per-subscriber media capacity inside `MacOsHost`.
/// The hub enforces the 3-frame drop policy; this small bound keeps local memory bounded.
const SUBSCRIBER_MEDIA_CAP: usize = 16;
/// Dedicated channel slots always reserved for non-droppable control frames
/// (`VideoConfig`, `Geometry`, `Closed`, `Error`) so media traffic never starves them.
const SUBSCRIBER_CONTROL_RESERVE: usize = 8;
/// Total per-subscriber `mpsc::channel` capacity (`media + control reserve`).
const SUBSCRIBER_CHANNEL_CAP: usize = SUBSCRIBER_MEDIA_CAP + SUBSCRIBER_CONTROL_RESERVE;

static NEXT_STREAM_ID: AtomicU64 = AtomicU64::new(1);

fn alloc_stream_id(wid: u32) -> String {
    let n = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
    let rand_suffix: u32 = rand::random();
    format!("mac-{wid}-{n}-{rand_suffix:08x}")
}

struct Subscriber {
    stream_id: String,
    codecs: Vec<CodecKind>,
    tx: mpsc::Sender<Frame>,
}

fn effective_subscriber_codecs(config: &StreamConfig) -> Vec<CodecKind> {
    if config.codecs.is_empty() {
        vec![CodecKind::Avc1, CodecKind::Jpeg]
    } else {
        config.codecs.clone()
    }
}

fn codec_allowed_by_config(codec: CodecKind, config: &StreamConfig, allow_hevc: bool) -> bool {
    if codec == CodecKind::Hvc1 && !allow_hevc {
        return false;
    }
    effective_subscriber_codecs(config).contains(&codec)
}

fn negotiate_shared_codec(
    existing_codecs: &[Vec<CodecKind>],
    incoming: &StreamConfig,
    allow_hevc: bool,
) -> Option<CodecKind> {
    let incoming_codecs = effective_subscriber_codecs(incoming);
    let is_common = |c: CodecKind| -> bool {
        if c == CodecKind::Hvc1 && !allow_hevc {
            return false;
        }
        incoming_codecs.contains(&c) && existing_codecs.iter().all(|set| set.contains(&c))
    };

    if incoming.prefer_hevc && is_common(CodecKind::Hvc1) {
        return Some(CodecKind::Hvc1);
    }
    if is_common(CodecKind::Avc1) {
        return Some(CodecKind::Avc1);
    }
    if is_common(CodecKind::Hvc1) {
        return Some(CodecKind::Hvc1);
    }
    if is_common(CodecKind::Jpeg) {
        return Some(CodecKind::Jpeg);
    }
    None
}

fn resolve_was_minimized(ax_trusted: bool, ax_minimized: impl FnOnce() -> bool) -> bool {
    ax_trusted && ax_minimized()
}

/// RAII guard rolling back window move/un-minimize, restore journal entry, and unused
/// virtual display if `open_stream` fails before committing the active stream (security #8.1).
struct OpenRollbackGuard<'a> {
    state: &'a Arc<Mutex<DriverState>>,
    journal: &'a RestoreJournal,
    saved_frame: Option<SavedWindowFrame>,
    armed: bool,
}

impl<'a> OpenRollbackGuard<'a> {
    fn new(state: &'a Arc<Mutex<DriverState>>, journal: &'a RestoreJournal) -> Self {
        Self {
            state,
            journal,
            saved_frame: None,
            armed: true,
        }
    }

    fn set_saved_frame(&mut self, saved: SavedWindowFrame) {
        self.saved_frame = Some(saved);
    }

    fn disarm(&mut self) -> Option<SavedWindowFrame> {
        self.armed = false;
        self.saved_frame.take()
    }
}

impl Drop for OpenRollbackGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(ref saved) = self.saved_frame {
            let _ = restore_single_window(saved, true);
            let _ = self.journal.remove(saved.native_wid, saved.pid);
        }
        let vdisp = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.windows.values().all(|w| w.session.degraded_inplace) {
                guard.vdisplay.take()
            } else {
                None
            }
        };
        if let Some(vd) = vdisp {
            vd.destroy();
        }
    }
}

/// Seam for reading a macOS window's current global logical bounds.
pub trait WindowBoundsReader: Send + Sync {
    /// Read the live logical bounds of `(pid, wid)` in global Quartz screen coordinates.
    fn bounds(&self, pid: u32, wid: CGWindowID) -> Option<WindowBounds>;
}

/// Real macOS [`WindowBoundsReader`] querying `CGWindowListCopyWindowInfo` (`kCGWindowBounds`),
/// falling back to `AXUIElement` bounds if Quartz lookup returns `None`.
pub struct SystemWindowBoundsReader;

impl WindowBoundsReader for SystemWindowBoundsReader {
    fn bounds(&self, pid: u32, wid: CGWindowID) -> Option<WindowBounds> {
        ax_resize::lookup_cg_window(wid)
            .and_then(|w| w.bounds)
            .or_else(|| ax_resize::read_window_bounds(pid, wid))
    }
}

/// Returns `true` when the center of `bounds` lies within the virtual display rect `vdisp`.
#[must_use]
pub fn bounds_on_virtual_display(bounds: WindowBounds, vdisp: WindowBounds) -> bool {
    if vdisp.width <= 0.0 || vdisp.height <= 0.0 {
        return false;
    }
    let cx = bounds.x + bounds.width * 0.5;
    let cy = bounds.y + bounds.height * 0.5;
    cx >= vdisp.x && cx < vdisp.x + vdisp.width && cy >= vdisp.y && cy < vdisp.y + vdisp.height
}

/// Outcome of refreshing bounds and checking virtual-display containment before posting HID input.
#[derive(Clone, Copy, Debug)]
enum HidPrepOutcome {
    /// Bounds refreshed; proceed to post the HID event using `target`.
    Dispatch(skylight::InputTarget),
    /// Window left the virtual display; switched to background (`ControlMode::Pid`) and emitted
    /// `Geometry`. Caller must NOT post any HID event.
    DroppedToBackground,
}

/// Pure session state for an active macOS streamed window (separated from `SCStream` capture so
/// eject and HID bounds/mode transitions are unit-testable without WindowServer or SkyLight).
struct WindowSessionState {
    pid: u32,
    wid: CGWindowID,
    title: String,
    app: String,
    codec: CodecKind,
    capabilities: WindowCapabilities,
    control_mode: ControlMode,
    degraded_inplace: bool,
    bounds: WindowBounds,
    scale: f32,
    saved_frame: Option<SavedWindowFrame>,
    /// True once AppKit background activation + `(-1,-1)` decoy has been sent in PID mode.
    pid_activated: bool,
    subscribers: Arc<Mutex<Vec<Subscriber>>>,
}

impl WindowSessionState {
    /// Apply the eject (`pop_out = true`) transition when a parked window is restored onto a
    /// physical display: marks the stream in-place, records `restored_bounds`, drops Take Control
    /// (`ControlMode::Hid`) back to background (`ControlMode::Pid`) if supported, and broadcasts
    /// a `Geometry (0x05)` frame so the UI updates its control mode.
    fn apply_pop_out(&mut self, restored_bounds: WindowBounds, restored_scale: f32) -> bool {
        self.degraded_inplace = true;
        self.capabilities.virtual_display = false;
        self.saved_frame = None;
        self.bounds = restored_bounds;
        self.scale = self.scale.min(restored_scale.max(1.0));
        let dropped_to_bg = if self.control_mode == ControlMode::Hid
            && self.capabilities.clamp_control_mode(ControlMode::Pid) == ControlMode::Pid
        {
            self.control_mode = ControlMode::Pid;
            true
        } else {
            false
        };
        emit_session_geometry(self, false);
        dropped_to_bg
    }

    /// Apply freshly read bounds before posting a HID event.
    ///
    /// - Updates `self.bounds` whenever `fresh_bounds` is `Some`.
    /// - If this session was parked on the virtual display (`!self.degraded_inplace`) and the
    ///   window's center has left `vdisp_bounds` (or no virtual display exists), switches
    ///   `self.control_mode` to `ControlMode::Pid` (when `background_input` is supported),
    ///   broadcasts `Geometry (0x05)`, and returns [`HidPrepOutcome::DroppedToBackground`].
    /// - Otherwise returns [`HidPrepOutcome::Dispatch`] carrying the freshly updated bounds.
    fn apply_hid_bounds_check(
        &mut self,
        fresh_bounds: Option<WindowBounds>,
        vdisp_bounds: Option<WindowBounds>,
    ) -> HidPrepOutcome {
        if let Some(fresh) = fresh_bounds {
            self.bounds = fresh;
        }

        let left_vdisplay = !self.degraded_inplace
            && !vdisp_bounds.is_some_and(|vd| bounds_on_virtual_display(self.bounds, vd));

        if left_vdisplay
            && self.capabilities.clamp_control_mode(ControlMode::Pid) == ControlMode::Pid
        {
            self.control_mode = ControlMode::Pid;
            emit_session_geometry(self, false);
            return HidPrepOutcome::DroppedToBackground;
        }

        HidPrepOutcome::Dispatch(skylight::InputTarget {
            pid: self.pid,
            wid: self.wid,
            bounds: self.bounds,
            mode: ControlMode::Hid,
            degraded_inplace: self.degraded_inplace,
            needs_activation: false,
        })
    }
}

/// Refresh window bounds via `bounds_reader`, apply the virtual-display drop-to-background check,
/// and dispatch a HID event through `hid_poster`.
#[cfg_attr(not(test), allow(dead_code))]
fn dispatch_hid_for_session(
    session: &mut WindowSessionState,
    vdisp_bounds: Option<WindowBounds>,
    bounds_reader: &dyn WindowBoundsReader,
    hid_poster: &dyn skylight::HidEventPoster,
    occlusion_probe: impl FnOnce(CGWindowID, CGPoint) -> bool,
    event: &WindowInputEvent,
) -> Result<(HidPrepOutcome, WindowInputReply), HostError> {
    check_input_allowed(event, HostPlatform::Macos)?;
    let fresh_bounds = bounds_reader.bounds(session.pid, session.wid);
    match session.apply_hid_bounds_check(fresh_bounds, vdisp_bounds) {
        HidPrepOutcome::DroppedToBackground => Ok((
            HidPrepOutcome::DroppedToBackground,
            WindowInputReply {
                ok: false,
                occluded_by_self: None,
            },
        )),
        HidPrepOutcome::Dispatch(target) => {
            let reply =
                skylight::dispatch_hid_with_poster(target, event, hid_poster, occlusion_probe)?;
            Ok((HidPrepOutcome::Dispatch(target), reply))
        }
    }
}

struct ActiveWindow {
    session: WindowSessionState,
    capture: capture::WindowCapture,
}

#[derive(Default)]
struct DriverState {
    vdisplay: Option<vdisplay::VirtualDisplay>,
    windows: HashMap<u32, ActiveWindow>,
    stream_to_wid: HashMap<String, u32>,
    displays: HashMap<u32, ActiveWindow>,
    stream_to_display: HashMap<String, u32>,
}

/// Enumerate active physical macOS displays (excluding our own virtual display if active),
/// sorted primary-first then by `(x, y)`, with 1-based `index` and `"display-<index>"` id.
pub(crate) fn list_macos_displays(exclude_display_id: Option<u32>) -> Vec<DisplayDescriptor> {
    let mut ids = [0u32; 32];
    let mut count = 0u32;
    // SAFETY: `ids` has capacity 32 and `count` is a valid out-pointer.
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err != CGError::Success || count == 0 {
        return Vec::new();
    }
    let main_id = CGMainDisplayID();
    let mut out: Vec<DisplayDescriptor> = ids[..count as usize]
        .iter()
        .copied()
        .filter(|&did| exclude_display_id != Some(did))
        .map(|did: CGDirectDisplayID| {
            let r = CGDisplayBounds(did);
            let scale = CGDisplayCopyDisplayMode(did)
                .map(|mode| {
                    let pw = CGDisplayMode::pixel_width(Some(&mode)) as f64;
                    let lw = r.size.width.max(1.0);
                    ((pw / lw).max(1.0)) as f32
                })
                .unwrap_or(1.0);
            DisplayDescriptor {
                id: String::new(),
                index: 0,
                native_id: u64::from(did),
                name: String::new(),
                main: did == main_id,
                x: r.origin.x,
                y: r.origin.y,
                width: r.size.width,
                height: r.size.height,
                scale,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        (!a.main)
            .cmp(&(!b.main))
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.y.total_cmp(&b.y))
    });
    for (idx, d) in out.iter_mut().enumerate() {
        let one_based = idx as u32 + 1;
        d.index = one_based;
        d.id = format!("display-{one_based}");
        d.name = if d.main {
            "Main Display".to_owned()
        } else {
            format!("Display {one_based}")
        };
    }
    out
}

/// Resolve a `WindowId::Display(key)` selector (`"main"`, `"1"`, `"2"`, or native display ID)
/// against an enumerated display list.
pub(crate) fn resolve_display_descriptor(
    key: &str,
    displays: &[DisplayDescriptor],
) -> Result<DisplayDescriptor, HostError> {
    if displays.is_empty() {
        return Err(HostError::Unavailable(
            "no active displays attached on this host".to_owned(),
        ));
    }
    if key.eq_ignore_ascii_case("main")
        || key.eq_ignore_ascii_case("primary")
        || key.eq_ignore_ascii_case("pick")
    {
        return Ok(displays
            .iter()
            .find(|d| d.main)
            .cloned()
            .unwrap_or_else(|| displays[0].clone()));
    }
    if let Ok(index) = key.parse::<u32>() {
        if let Some(d) = displays.iter().find(|d| d.index == index) {
            return Ok(d.clone());
        }
        if let Some(d) = displays.iter().find(|d| d.native_id == u64::from(index)) {
            return Ok(d.clone());
        }
    }
    if let Ok(native) = key.parse::<u64>()
        && let Some(d) = displays.iter().find(|d| d.native_id == native)
    {
        return Ok(d.clone());
    }
    if let Some(d) = displays
        .iter()
        .find(|d| d.id.eq_ignore_ascii_case(key) || d.name.eq_ignore_ascii_case(key))
    {
        return Ok(d.clone());
    }
    Err(HostError::WindowNotFound(format!(
        "display `display-{key}` not found ({} display(s) attached)",
        displays.len()
    )))
}

/// macOS [`Host`] driver implementing virtual display parking, ScreenCaptureKit capture,
/// VideoToolbox H.264/HEVC encoding (with JPEG fallback), AX resize, SkyLight PID input,
/// and HID "Take control".
pub struct MacOsHost {
    config: HostConfig,
    journal: RestoreJournal,
    focus_guard: Arc<skylight::FocusGuard>,
    state: Arc<Mutex<DriverState>>,
    bounds_reader: Arc<dyn WindowBoundsReader>,
    hid_poster: Arc<dyn skylight::HidEventPoster>,
}

impl MacOsHost {
    /// Construct the macOS window host driver.
    pub fn new(config: HostConfig) -> Result<Self, HostError> {
        let journal = RestoreJournal::new(&config.data_dir);
        let focus_guard = Arc::new(skylight::FocusGuard::install());
        Ok(Self {
            config,
            journal,
            focus_guard,
            state: Arc::new(Mutex::new(DriverState::default())),
            bounds_reader: Arc::new(SystemWindowBoundsReader),
            hid_poster: Arc::new(skylight::SystemHidPoster),
        })
    }

    fn require_mac_wid(window_id: &WindowId) -> Result<u32, HostError> {
        match window_id {
            WindowId::MacOs(wid) => Ok(*wid),
            other => Err(HostError::Other(format!(
                "macOS host requires 'w-<CGWindowID>' window id, got '{other}'"
            ))),
        }
    }

    fn emit_geometry(active: &ActiveWindow, clamped: bool) {
        emit_session_geometry(&active.session, clamped);
    }

    async fn open_display_stream(
        &self,
        key: String,
        config: StreamConfig,
    ) -> Result<OpenedStream, HostError> {
        let state = Arc::clone(&self.state);
        let allow_hevc_host = self.config.window_hevc && config.allow_hevc;

        tokio::task::spawn_blocking(move || {
            if !CGPreflightScreenCaptureAccess() {
                let _ = CGRequestScreenCaptureAccess();
                return Err(HostError::PermissionDenied(
                    "Screen Recording permission required for desktop capture (grant in System Settings → Privacy & Security → Screen & System Audio Recording, then restart theuth)"
                        .to_owned(),
                ));
            }

            let vdisp_id = state
                .lock()
                .ok()
                .and_then(|g| g.vdisplay.as_ref().map(|v| v.info().display_id));
            let displays = list_macos_displays(vdisp_id);
            let desc = resolve_display_descriptor(&key, &displays)?;
            let display_id = desc.native_id as u32;
            let resolved_wid = WindowId::Display(desc.index.to_string());

            // Fast path: attach another subscriber if this display is already streaming.
            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(active) = guard.displays.get_mut(&display_id) {
                    if !codec_allowed_by_config(active.session.codec, &config, allow_hevc_host) {
                        let existing_codecs: Vec<Vec<CodecKind>> = {
                            let mut subs = active
                                .session
                                .subscribers
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            subs.retain(|s| !s.tx.is_closed());
                            subs.iter().map(|s| s.codecs.clone()).collect()
                        };
                        let Some(shared_codec) =
                            negotiate_shared_codec(&existing_codecs, &config, allow_hevc_host)
                        else {
                            return Err(HostError::Unavailable(format!(
                                "display {} is already streaming with codec {:?}, which is incompatible with requested codecs {:?}",
                                desc.id, active.session.codec, config.codecs
                            )));
                        };
                        let (next_codec, next_backend) =
                            active.capture.switch_codec(shared_codec)?;
                        active.session.codec = next_codec;
                        active.session.capabilities.encoder = next_backend;
                        Self::emit_geometry(active, false);
                    }

                    let stream_id = alloc_stream_id(display_id);
                    let (tx, rx) = mpsc::channel(SUBSCRIBER_CHANNEL_CAP);
                    let geom = GeometryPayload {
                        logical_w: active.session.bounds.width,
                        logical_h: active.session.bounds.height,
                        window_x: active.session.bounds.x,
                        window_y: active.session.bounds.y,
                        scale: active.session.scale,
                        clamped: false,
                        title: active.session.title.clone(),
                        focused: true,
                        control_mode: active.session.control_mode,
                        degraded_inplace: false,
                        capabilities: active.session.capabilities,
                    };
                    if let Some(cfg_frame) = active.capture.latest_video_config() {
                        let _ = tx.try_send(cfg_frame);
                    }
                    if let Ok(g_frame) = Frame::geometry(&geom) {
                        let _ = tx.try_send(g_frame);
                    }
                    active
                        .session
                        .subscribers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(Subscriber {
                            stream_id: stream_id.clone(),
                            codecs: effective_subscriber_codecs(&config),
                            tx,
                        });
                    active.capture.request_idr();

                    let p = active.capture.params();
                    let meta = StreamMeta {
                        stream_id: stream_id.clone(),
                        window_id: resolved_wid,
                        codec: active.session.codec,
                        width_px: p.width_px,
                        height_px: p.height_px,
                        logical_w: active.session.bounds.width,
                        logical_h: active.session.bounds.height,
                        scale: active.session.scale,
                        title: active.session.title.clone(),
                        app: active.session.app.clone(),
                        control_mode: active.session.control_mode,
                        degraded_inplace: false,
                        capabilities: active.session.capabilities,
                    };
                    guard.stream_to_display.insert(stream_id, display_id);
                    return Ok(OpenedStream { meta, frames: rx });
                }
            }

            let bounds = WindowBounds {
                x: desc.x,
                y: desc.y,
                width: desc.width,
                height: desc.height,
            };
            let effective_scale = (config.scale.clamp(1, 2) as f32).min(desc.scale.max(1.0));
            let (width_px, height_px) = capture::CaptureParams::compute_pixel_dims(
                bounds,
                effective_scale,
                config.max_edge,
            );
            let fps = config.fps.clamp(1, 120);

            let stream_id = alloc_stream_id(display_id);
            let (tx, rx) = mpsc::channel(SUBSCRIBER_CHANNEL_CAP);
            let subscribers = Arc::new(Mutex::new(vec![Subscriber {
                stream_id: stream_id.clone(),
                codecs: effective_subscriber_codecs(&config),
                tx,
            }]));
            let sink_subs = Arc::clone(&subscribers);
            let sink: encoder::FrameSink = Arc::new(move |frame| {
                broadcast_frame(&sink_subs, frame);
            });

            let mut eff_cfg = config.clone();
            eff_cfg.allow_hevc = allow_hevc_host;
            let target_codec = eff_cfg.negotiate_codec(true, allow_hevc_host);
            let mut enc = encoder::MacEncoder::new(
                target_codec,
                width_px,
                height_px,
                fps,
                Arc::clone(&sink),
            )
            .or_else(|e| {
                if target_codec == CodecKind::Hvc1 && eff_cfg.codecs.contains(&CodecKind::Avc1) {
                    tracing::warn!(error = %e, "HEVC VideoToolbox init failed for display; falling back to H.264");
                    encoder::MacEncoder::new(
                        CodecKind::Avc1,
                        width_px,
                        height_px,
                        fps,
                        Arc::clone(&sink),
                    )
                } else {
                    Err(e)
                }
            })
            .or_else(|e| {
                tracing::warn!(error = %e, "VideoToolbox init failed for display; falling back to JPEG");
                encoder::MacEncoder::new(
                    CodecKind::Jpeg,
                    width_px,
                    height_px,
                    fps,
                    Arc::clone(&sink),
                )
            })?;

            let cb_state = Arc::clone(&state);
            enc.set_on_codec_change(Arc::new(move |new_codec, new_backend| {
                let mut guard = cb_state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(active) = guard.displays.get_mut(&display_id) {
                    active.session.codec = new_codec;
                    active.session.capabilities.encoder = new_backend;
                    Self::emit_geometry(active, false);
                }
            }));

            let active_codec = enc.codec();
            let active_backend = enc.backend();
            let enc_arc = Arc::new(Mutex::new(enc));

            let ax_trusted = ax_resize::accessibility_trusted();
            let capabilities = WindowCapabilities {
                background_input: false,
                resize: false,
                virtual_display: false,
                take_control: ax_trusted,
                encoder: active_backend,
                platform: HostPlatform::Macos,
            };
            let control_mode = ControlMode::Hid;

            let capture_params = capture::CaptureParams {
                bounds,
                vdisp_origin: None,
                width_px,
                height_px,
                scale: effective_scale,
                fps,
                max_edge: config.max_edge,
                degraded_inplace: false,
                control_mode,
            };

            let capture_handle = capture::WindowCapture::start_display(
                display_id,
                capture_params,
                enc_arc,
                sink,
            )?;

            let title = desc.name.clone();
            let app = "Desktop".to_owned();
            let active = ActiveWindow {
                session: WindowSessionState {
                    pid: 0,
                    wid: display_id,
                    title: title.clone(),
                    app: app.clone(),
                    codec: active_codec,
                    capabilities,
                    control_mode,
                    degraded_inplace: false,
                    bounds,
                    scale: effective_scale,
                    saved_frame: None,
                    pid_activated: false,
                    subscribers,
                },
                capture: capture_handle,
            };

            Self::emit_geometry(&active, false);

            let meta = StreamMeta {
                stream_id: stream_id.clone(),
                window_id: resolved_wid,
                codec: active_codec,
                width_px,
                height_px,
                logical_w: bounds.width,
                logical_h: bounds.height,
                scale: effective_scale,
                title,
                app,
                control_mode,
                degraded_inplace: false,
                capabilities,
            };

            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.displays.insert(display_id, active);
                guard.stream_to_display.insert(stream_id, display_id);
            }

            Ok(OpenedStream { meta, frames: rx })
        })
        .await
        .map_err(|e| HostError::Other(format!("open_display_stream task failed: {e}")))?
    }

    fn resolve_display_id_locked(
        state: &DriverState,
        key: &str,
    ) -> Result<(u32, WindowBounds), HostError> {
        let vdisp_id = state.vdisplay.as_ref().map(|v| v.info().display_id);
        let displays = list_macos_displays(vdisp_id);
        let desc = resolve_display_descriptor(key, &displays)?;
        let did = desc.native_id as u32;
        let bounds = state
            .displays
            .get(&did)
            .map(|a| a.session.bounds)
            .unwrap_or(WindowBounds {
                x: desc.x,
                y: desc.y,
                width: desc.width,
                height: desc.height,
            });
        Ok((did, bounds))
    }
}

fn emit_session_geometry(session: &WindowSessionState, clamped: bool) {
    let payload = GeometryPayload {
        logical_w: session.bounds.width,
        logical_h: session.bounds.height,
        window_x: session.bounds.x,
        window_y: session.bounds.y,
        scale: session.scale,
        clamped,
        title: session.title.clone(),
        focused: false,
        control_mode: session.control_mode,
        degraded_inplace: session.degraded_inplace,
        capabilities: session.capabilities,
    };
    if let Ok(frame) = Frame::geometry(&payload) {
        broadcast_frame(&session.subscribers, frame);
    }
}

fn broadcast_frame(subs: &Arc<Mutex<Vec<Subscriber>>>, frame: Frame) {
    let non_droppable = frame.header.frame_type.is_non_droppable();
    let mut overflow_control: Vec<(mpsc::Sender<Frame>, Frame)> = Vec::new();

    {
        let mut guard = subs.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|sub| {
            if non_droppable {
                match sub.tx.try_send(frame.clone()) {
                    Ok(()) => true,
                    Err(mpsc::error::TrySendError::Full(unsent)) => {
                        overflow_control.push((sub.tx.clone(), unsent));
                        true
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => false,
                }
            } else {
                if sub.tx.is_closed() {
                    return false;
                }
                let reserve = if frame.header.frame_type.is_video_delta()
                    || frame.header.frame_type == crate::frame::FrameType::JpegFrame
                {
                    SUBSCRIBER_CONTROL_RESERVE
                } else {
                    SUBSCRIBER_CONTROL_RESERVE / 2
                };
                if sub.tx.capacity() <= reserve {
                    // Drop droppable media frames under saturation while keeping reserved
                    // slots open for VideoConfig/Geometry/Closed/Error frames.
                    return true;
                }
                match sub.tx.try_send(frame.clone()) {
                    Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => true,
                    Err(mpsc::error::TrySendError::Closed(_)) => false,
                }
            }
        });
    }

    // Deliver any overflowing non-droppable control frames after releasing `subs`.
    for (tx, unsent) in overflow_control {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = tx.send(unsent).await;
            });
        } else {
            let _ = tx.blocking_send(unsent);
        }
    }
}

fn compute_vdisplay_slot(
    vdisp: &vdisplay::VirtualDisplayInfo,
    existing_on_vdisp: usize,
    win_w: f64,
    win_h: f64,
) -> (f64, f64) {
    let offset = (existing_on_vdisp as f64) * 48.0;
    let max_x = (vdisp.origin_x + vdisp.logical_w - win_w.min(vdisp.logical_w)).max(vdisp.origin_x);
    let max_y = (vdisp.origin_y + vdisp.logical_h - win_h.min(vdisp.logical_h)).max(vdisp.origin_y);
    (
        (vdisp.origin_x + 20.0 + offset).min(max_x),
        (vdisp.origin_y + 20.0 + offset).min(max_y),
    )
}

#[async_trait]
impl Host for MacOsHost {
    fn driver_host(&self) -> DriverHostKind {
        DriverHostKind::Engine
    }

    fn platform(&self) -> HostPlatform {
        HostPlatform::Macos
    }

    async fn list_windows(&self, app_filter: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
        let filter = app_filter.map(str::to_owned);
        tokio::task::spawn_blocking(move || ax_resize::list_windows(filter.as_deref()))
            .await
            .map_err(|e| HostError::Other(format!("list_windows task failed: {e}")))
    }

    async fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, HostError> {
        let state = Arc::clone(&self.state);
        tokio::task::spawn_blocking(move || {
            let vdisp_id = state
                .lock()
                .ok()
                .and_then(|g| g.vdisplay.as_ref().map(|v| v.info().display_id));
            list_macos_displays(vdisp_id)
        })
        .await
        .map_err(|e| HostError::Other(format!("list_displays task failed: {e}")))
    }

    async fn capture_permission(&self, prompt: bool) -> Result<CapturePermissionState, HostError> {
        tokio::task::spawn_blocking(move || {
            let mut capture_granted = CGPreflightScreenCaptureAccess();
            if !capture_granted && prompt {
                let _ = CGRequestScreenCaptureAccess();
                capture_granted = CGPreflightScreenCaptureAccess();
            }
            let input_granted = ax_resize::accessibility_trusted();
            let reason = if capture_granted {
                None
            } else {
                Some(
                    "Screen Recording permission required (grant in System Settings → Privacy & Security → Screen & System Audio Recording, then restart theuth)"
                        .to_owned(),
                )
            };
            CapturePermissionState {
                capture_granted,
                input_granted,
                reason,
            }
        })
        .await
        .map_err(|e| HostError::Other(format!("capture_permission task failed: {e}")))
    }

    async fn open_stream(
        &self,
        window_id: &WindowId,
        config: StreamConfig,
    ) -> Result<OpenedStream, HostError> {
        if let WindowId::Display(key) = window_id {
            return self.open_display_stream(key.clone(), config).await;
        }
        let wid = Self::require_mac_wid(window_id)?;
        let state = Arc::clone(&self.state);
        let journal = self.journal.clone();
        let focus_guard = Arc::clone(&self.focus_guard);
        let allow_hevc_host = self.config.window_hevc && config.allow_hevc;

        tokio::task::spawn_blocking(move || {
            // Fast path: attach another subscriber if `wid` is already streaming.
            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(active) = guard.windows.get_mut(&wid) {
                    // Respect `config.codecs` (contract #1): if the active stream's codec is not
                    // accepted by the incoming subscriber, try negotiating a shared codec or reject.
                    if !codec_allowed_by_config(active.session.codec, &config, allow_hevc_host) {
                        let existing_codecs: Vec<Vec<CodecKind>> = {
                            let mut subs =
                                active.session.subscribers.lock().unwrap_or_else(|e| e.into_inner());
                            subs.retain(|s| !s.tx.is_closed());
                            subs.iter().map(|s| s.codecs.clone()).collect()
                        };
                        let Some(shared_codec) =
                            negotiate_shared_codec(&existing_codecs, &config, allow_hevc_host)
                        else {
                            return Err(HostError::Unavailable(format!(
                                "window w-{wid} is already streaming with codec {:?}, which is incompatible with requested codecs {:?}",
                                active.session.codec, config.codecs
                            )));
                        };
                        let (next_codec, next_backend) =
                            active.capture.switch_codec(shared_codec)?;
                        active.session.codec = next_codec;
                        active.session.capabilities.encoder = next_backend;
                        Self::emit_geometry(active, false);
                    }

                    let stream_id = alloc_stream_id(wid);
                    let (tx, rx) = mpsc::channel(SUBSCRIBER_CHANNEL_CAP);
                    let geom = GeometryPayload {
                        logical_w: active.session.bounds.width,
                        logical_h: active.session.bounds.height,
                        window_x: active.session.bounds.x,
                        window_y: active.session.bounds.y,
                        scale: active.session.scale,
                        clamped: false,
                        title: active.session.title.clone(),
                        focused: false,
                        control_mode: active.session.control_mode,
                        degraded_inplace: active.session.degraded_inplace,
                        capabilities: active.session.capabilities,
                    };
                    if let Ok(frame) = Frame::geometry(&geom) {
                        let _ = tx.try_send(frame);
                    }
                    // Resend cached VideoConfig immediately if available so the joining viewer
                    // can configure WebCodecs even before the forced IDR arrives (hosts #8).
                    if let Some(cfg_frame) = active.capture.latest_video_config() {
                        let _ = tx.try_send(cfg_frame);
                    }
                    {
                        let mut subs = active.session.subscribers.lock().unwrap_or_else(|e| e.into_inner());
                        subs.push(Subscriber {
                            stream_id: stream_id.clone(),
                            codecs: effective_subscriber_codecs(&config),
                            tx,
                        });
                    }
                    let params = active.capture.params();
                    // Forces an immediate IDR and clears `last_extradata` so a fresh VideoConfig
                    // precedes the new VideoKey on the same GOP (hosts #8).
                    active.capture.request_idr();
                    let meta = StreamMeta {
                        stream_id: stream_id.clone(),
                        window_id: WindowId::MacOs(wid),
                        codec: active.session.codec,
                        width_px: params.width_px,
                        height_px: params.height_px,
                        logical_w: active.session.bounds.width,
                        logical_h: active.session.bounds.height,
                        scale: active.session.scale,
                        title: active.session.title.clone(),
                        app: active.session.app.clone(),
                        control_mode: active.session.control_mode,
                        degraded_inplace: active.session.degraded_inplace,
                        capabilities: active.session.capabilities,
                    };
                    guard.stream_to_wid.insert(stream_id, wid);
                    return Ok(OpenedStream { meta, frames: rx });
                }
            }

            // Screen Recording preflight check (non-prompting).
            if !ax_resize::screen_capture_trusted() {
                return Err(HostError::PermissionDenied(
                    "Screen Recording permission is not granted (enable in System Settings → Privacy & Security → Screen & System Audio Recording)".to_owned(),
                ));
            }

            let win_info = ax_resize::lookup_cg_window(wid).ok_or_else(|| {
                HostError::WindowNotFound(format!("macOS window w-{wid} not found"))
            })?;
            let pid = win_info.pid;
            let orig_bounds = win_info.bounds.unwrap_or(WindowBounds {
                x: 100.0,
                y: 100.0,
                width: 800.0,
                height: 600.0,
            });
            let orig_display_id = win_info
                .display_id
                .unwrap_or_else(|| u64::from(CGMainDisplayID()));

            let ax_trusted = ax_resize::accessibility_trusted();
            // Query AXMinimized directly only when AX is trusted; never OR with `!kCGWindowIsOnscreen`
            // because windows on other macOS Spaces or hidden apps are offscreen without being minimized (hosts #11).
            let was_minimized =
                resolve_was_minimized(ax_trusted, || ax_resize::is_window_minimized(pid, wid));

            // Guard ensures any failure (MacEncoder::new, WindowCapture::start, etc.) rolls back
            // the moved/un-minimized window, restore journal entry, and unused vdisplay (security #8.1).
            let mut rollback = OpenRollbackGuard::new(&state, &journal);

            // Ensure or create virtual display on demand (only when AX is trusted so we can move/restore).
            let mut vdisp_info: Option<vdisplay::VirtualDisplayInfo> = None;
            let mut existing_on_vdisp = 0usize;
            let mut same_pid_on_vdisp = false;
            if ax_trusted {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if guard.vdisplay.is_none() {
                    match vdisplay::VirtualDisplay::create() {
                        Ok(vd) => {
                            guard.vdisplay = Some(vd);
                        }
                        Err(e) => {
                            tracing::info!(
                                error = %e,
                                wid,
                                "CGVirtualDisplay unavailable; degrading to in-place streaming"
                            );
                        }
                    }
                }
                if let Some(ref vd) = guard.vdisplay {
                    existing_on_vdisp = guard
                        .windows
                        .values()
                        .filter(|w| !w.session.degraded_inplace)
                        .count();
                    same_pid_on_vdisp = guard
                        .windows
                        .values()
                        .any(|w| !w.session.degraded_inplace && w.session.pid == pid);
                    vdisp_info = Some(vd.info());
                }
            } else {
                tracing::info!(
                    wid,
                    "Accessibility permission missing; streaming in-place (view-only resize/parking disabled)"
                );
            }

            // Persist pre-stream window frame to restore journal BEFORE un-minimizing or moving (§2.3).
            let mut live_bounds = orig_bounds;
            let mut degraded_inplace = true;

            if ax_trusted && (was_minimized || vdisp_info.is_some()) {
                let saved = SavedWindowFrame {
                    native_wid: u64::from(wid),
                    pid,
                    x: orig_bounds.x,
                    y: orig_bounds.y,
                    width: orig_bounds.width,
                    height: orig_bounds.height,
                    display_id: orig_display_id,
                    was_minimized,
                    vdd_activated: false,
                };
                if let Err(e) = journal.upsert(saved.clone()) {
                    tracing::warn!(error = %e, wid, "failed to write window-pane-restore.json");
                }
                rollback.set_saved_frame(saved);

                if was_minimized {
                    let _ = ax_resize::set_window_minimized(pid, wid, false);
                }

                if let Some(vd) = vdisp_info {
                    // Grow virtual display if the window is wider/taller than its current logical mode.
                    if orig_bounds.width + 40.0 > vd.logical_w
                        || orig_bounds.height + 40.0 > vd.logical_h
                    {
                        let guard = state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(ref vdisplay_handle) = guard.vdisplay
                            && let Ok(updated) = vdisplay_handle
                                .ensure_size(orig_bounds.width + 40.0, orig_bounds.height + 40.0)
                        {
                            vdisp_info = Some(updated);
                        }
                    }

                    let vd = vdisp_info.unwrap_or(vd);
                    let (slot_x, slot_y) = compute_vdisplay_slot(
                        &vd,
                        existing_on_vdisp,
                        orig_bounds.width,
                        orig_bounds.height,
                    );
                    let vd_rect = CGRect::new(
                        CGPoint::new(vd.origin_x, vd.origin_y),
                        CGSize::new(vd.logical_w, vd.logical_h),
                    );
                    match ax_resize::move_and_resize_window(
                        pid,
                        wid,
                        slot_x,
                        slot_y,
                        orig_bounds.width,
                        orig_bounds.height,
                        Some(vd_rect),
                    ) {
                        Ok((moved_bounds, _)) => {
                            live_bounds = moved_bounds;
                            degraded_inplace = false;
                        }
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                wid,
                                "failed to move window to CGVirtualDisplay; falling back to in-place"
                            );
                            degraded_inplace = true;
                        }
                    }
                }
            }

            let effective_scale = if !degraded_inplace {
                let vd_scale = vdisp_info.map_or(1.0, |v| v.scale);
                (config.scale.clamp(1, 2) as f32).min(vd_scale)
            } else {
                (config.scale.clamp(1, 2) as f32).min(win_info.scale.max(1.0))
            };
            let (width_px, height_px) = capture::CaptureParams::compute_pixel_dims(
                live_bounds,
                effective_scale,
                config.max_edge,
            );
            let fps = config.fps.clamp(1, 120);

            let stream_id = alloc_stream_id(wid);
            let (tx, rx) = mpsc::channel(SUBSCRIBER_CHANNEL_CAP);
            let subscribers = Arc::new(Mutex::new(vec![Subscriber {
                stream_id: stream_id.clone(),
                codecs: effective_subscriber_codecs(&config),
                tx,
            }]));
            let sink_subs = Arc::clone(&subscribers);
            let sink: encoder::FrameSink = Arc::new(move |frame| {
                broadcast_frame(&sink_subs, frame);
            });

            // Negotiate codec with graceful fallback: preferred -> Avc1 -> Jpeg.
            let mut eff_cfg = config.clone();
            eff_cfg.allow_hevc = allow_hevc_host;
            let target_codec = eff_cfg.negotiate_codec(true, allow_hevc_host);
            let mut enc = encoder::MacEncoder::new(
                target_codec,
                width_px,
                height_px,
                fps,
                Arc::clone(&sink),
            )
            .or_else(|e| {
                if target_codec == CodecKind::Hvc1 && eff_cfg.codecs.contains(&CodecKind::Avc1) {
                    tracing::warn!(error = %e, "HEVC VideoToolbox init failed; falling back to H.264");
                    encoder::MacEncoder::new(
                        CodecKind::Avc1,
                        width_px,
                        height_px,
                        fps,
                        Arc::clone(&sink),
                    )
                } else {
                    Err(e)
                }
            })
            .or_else(|e| {
                tracing::warn!(error = %e, "VideoToolbox init failed; falling back to JPEG");
                encoder::MacEncoder::new(
                    CodecKind::Jpeg,
                    width_px,
                    height_px,
                    fps,
                    Arc::clone(&sink),
                )
            })?;

            // Notify ActiveWindow + emit Geometry if VideoToolbox transitions to JPEG at runtime (hosts #10).
            let cb_state = Arc::clone(&state);
            enc.set_on_codec_change(Arc::new(move |new_codec, new_backend| {
                let mut guard = cb_state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(active) = guard.windows.get_mut(&wid) {
                    active.session.codec = new_codec;
                    active.session.capabilities.encoder = new_backend;
                    Self::emit_geometry(active, false);
                }
            }));

            let active_codec = enc.codec();
            let active_backend = enc.backend();
            let enc_arc = Arc::new(Mutex::new(enc));

            let bg_input = ax_trusted && skylight::SkyLight::global().pid_input_available();
            let capabilities = WindowCapabilities {
                background_input: bg_input,
                resize: ax_trusted,
                virtual_display: !degraded_inplace,
                take_control: ax_trusted,
                encoder: active_backend,
                platform: HostPlatform::Macos,
            };
            let control_mode = capabilities.default_control_mode();

            // Use display+app filter only when the window is isolated on the virtual display
            // and no other streamed window of the same app shares it (§2.1).
            let isolated_vdisplay = if !degraded_inplace && !same_pid_on_vdisp {
                vdisp_info.map(|v| v.display_id)
            } else {
                None
            };
            let capture_params = capture::CaptureParams {
                bounds: live_bounds,
                vdisp_origin: if !degraded_inplace {
                    vdisp_info.map(|v| (v.origin_x, v.origin_y))
                } else {
                    None
                },
                width_px,
                height_px,
                scale: effective_scale,
                fps,
                max_edge: config.max_edge,
                degraded_inplace,
                control_mode,
            };

            let capture_handle = capture::WindowCapture::start(
                wid,
                pid,
                isolated_vdisplay,
                capture_params,
                enc_arc,
                sink,
            )?;

            // Stream is live: disarm rollback guard and take ownership of `saved_frame`.
            let saved_frame = rollback.disarm();
            // If we degraded to in-place streaming and no other window uses the virtual display,
            // tear down the unused virtual display now.
            if degraded_inplace {
                let unused_vdisp = {
                    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.windows.values().all(|w| w.session.degraded_inplace) {
                        guard.vdisplay.take()
                    } else {
                        None
                    }
                };
                if let Some(vd) = unused_vdisp {
                    vd.destroy();
                }
            }

            if control_mode == ControlMode::Pid {
                focus_guard.watch_pid(pid);
            }

            let active = ActiveWindow {
                session: WindowSessionState {
                    pid,
                    wid,
                    title: win_info.title.clone(),
                    app: win_info.app.clone(),
                    codec: active_codec,
                    capabilities,
                    control_mode,
                    degraded_inplace,
                    bounds: live_bounds,
                    scale: effective_scale,
                    saved_frame,
                    pid_activated: false,
                    subscribers,
                },
                capture: capture_handle,
            };

            Self::emit_geometry(&active, false);

            let meta = StreamMeta {
                stream_id: stream_id.clone(),
                window_id: WindowId::MacOs(wid),
                codec: active_codec,
                width_px,
                height_px,
                logical_w: live_bounds.width,
                logical_h: live_bounds.height,
                scale: effective_scale,
                title: win_info.title,
                app: win_info.app,
                control_mode,
                degraded_inplace,
                capabilities,
            };

            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.windows.insert(wid, active);
                guard.stream_to_wid.insert(stream_id, wid);
            }

            Ok(OpenedStream { meta, frames: rx })
        })
        .await
        .map_err(|e| HostError::Other(format!("open_stream task failed: {e}")))?
    }

    async fn close_stream(&self, stream_id: &str) -> Result<(), HostError> {
        let stream_id = stream_id.to_owned();
        let state = Arc::clone(&self.state);
        let journal = self.journal.clone();
        let focus_guard = Arc::clone(&self.focus_guard);

        tokio::task::spawn_blocking(move || {
            // Check display streams first.
            let removed_display: Option<ActiveWindow> = {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(did) = guard.stream_to_display.remove(&stream_id) {
                    let last_sub = if let Some(active) = guard.displays.get(&did) {
                        let mut subs = active
                            .session
                            .subscribers
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        subs.retain(|s| s.stream_id != stream_id);
                        subs.is_empty()
                    } else {
                        false
                    };
                    if last_sub {
                        guard.displays.remove(&did)
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(active) = removed_display {
                active.capture.stop();
                drop(active);
                return Ok(());
            }

            let removed_window: Option<(ActiveWindow, bool, bool)> = {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                let Some(wid) = guard.stream_to_wid.remove(&stream_id) else {
                    return Ok(());
                };
                let last_sub = if let Some(active) = guard.windows.get(&wid) {
                    let mut subs = active
                        .session
                        .subscribers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    subs.retain(|s| s.stream_id != stream_id);
                    subs.is_empty()
                } else {
                    false
                };
                if last_sub {
                    let removed = guard.windows.remove(&wid);
                    let pid_still_active = removed.as_ref().is_some_and(|r| {
                        guard
                            .windows
                            .values()
                            .any(|w| w.session.pid == r.session.pid)
                    });
                    let any_on_vdisp = guard.windows.values().any(|w| !w.session.degraded_inplace);
                    removed.map(|w| (w, pid_still_active, any_on_vdisp))
                } else {
                    None
                }
            };

            if let Some((active, pid_still_active, any_on_vdisp)) = removed_window {
                let active_pid = active.session.pid;
                let saved_frame = active.session.saved_frame.clone();
                // Stop and fully release `WindowCapture` / `SCStream` (and its display content
                // filter) BEFORE restoring the window and destroying the virtual display.
                active.capture.stop();
                drop(active);

                if !pid_still_active {
                    focus_guard.unwatch_pid(active_pid);
                }
                if let Some(ref saved) = saved_frame {
                    let _ = restore_single_window(saved, true);
                    let _ = journal.remove(saved.native_wid, saved.pid);
                }
                if !any_on_vdisp {
                    let vdisp = {
                        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.windows.values().all(|w| w.session.degraded_inplace) {
                            guard.vdisplay.take()
                        } else {
                            None
                        }
                    };
                    if let Some(vd) = vdisp {
                        vd.destroy();
                    }
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| HostError::Other(format!("close_stream task failed: {e}")))?
    }

    async fn send_input(
        &self,
        window_id: &WindowId,
        event: WindowInputEvent,
    ) -> Result<WindowInputReply, HostError> {
        check_input_allowed(&event, HostPlatform::Macos)?;
        if let WindowId::Display(key) = window_id {
            let key = key.clone();
            let state = Arc::clone(&self.state);
            let hid_poster = Arc::clone(&self.hid_poster);
            return tokio::task::spawn_blocking(move || {
                if !ax_resize::accessibility_trusted() {
                    return Err(HostError::PermissionDenied(
                        "Accessibility permission is required to send input events".to_owned(),
                    ));
                }
                let bounds = {
                    let guard = state.lock().unwrap_or_else(|e| e.into_inner());
                    Self::resolve_display_id_locked(&guard, &key)?.1
                };
                skylight::dispatch_hid_with_poster(
                    skylight::InputTarget {
                        pid: 0,
                        wid: 0,
                        bounds,
                        mode: ControlMode::Hid,
                        degraded_inplace: false,
                        needs_activation: false,
                    },
                    &event,
                    hid_poster.as_ref(),
                    |_, _| false,
                )
            })
            .await
            .map_err(|e| HostError::Other(format!("send_input display task failed: {e}")))?;
        }
        let wid = Self::require_mac_wid(window_id)?;
        let state = Arc::clone(&self.state);
        let focus_guard = Arc::clone(&self.focus_guard);
        let bounds_reader = Arc::clone(&self.bounds_reader);
        let hid_poster = Arc::clone(&self.hid_poster);

        tokio::task::spawn_blocking(move || {
            if !ax_resize::accessibility_trusted() {
                return Err(HostError::PermissionDenied(
                    "Accessibility permission is required to send input events".to_owned(),
                ));
            }

            let is_key_event = matches!(
                event,
                WindowInputEvent::KeyDown { .. }
                    | WindowInputEvent::TypeText { .. }
                    | WindowInputEvent::Chord { .. }
            );
            let pid_available = skylight::SkyLight::global().pid_input_available();

            let active_snapshot = {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(active) = guard.windows.get_mut(&wid) {
                    let effective_mode =
                        if active.session.control_mode == ControlMode::Pid && !pid_available {
                            ControlMode::Hid
                        } else {
                            active.session.control_mode
                        };
                    let needs_act = effective_mode == ControlMode::Pid
                        && is_key_event
                        && !active.session.pid_activated;
                    if needs_act {
                        active.session.pid_activated = true;
                    }
                    Some((
                        active.session.pid,
                        active.session.bounds,
                        effective_mode,
                        active.session.degraded_inplace,
                        needs_act,
                    ))
                } else {
                    None
                }
            };

            let Some((pid, bounds, effective_mode, degraded_inplace, needs_activation)) =
                active_snapshot
            else {
                let info = ax_resize::lookup_cg_window(wid).ok_or_else(|| {
                    HostError::WindowNotFound(format!("macOS window w-{wid} not found"))
                })?;
                let bounds = info.bounds.ok_or_else(|| {
                    HostError::WindowNotFound(format!("macOS window w-{wid} has no bounds"))
                })?;
                let mode = if pid_available {
                    ControlMode::Pid
                } else {
                    ControlMode::Hid
                };
                if mode == ControlMode::Pid {
                    focus_guard.note_background_input();
                }
                return skylight::SkyLight::global().dispatch_input(
                    skylight::InputTarget {
                        pid: info.pid,
                        wid,
                        bounds,
                        mode,
                        degraded_inplace: true,
                        needs_activation: is_key_event,
                    },
                    &event,
                );
            };

            if effective_mode == ControlMode::Hid {
                // Re-read live bounds through the bounds-reader seam before every HID event.
                let fresh_bounds = bounds_reader.bounds(pid, wid);
                let prep = {
                    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                    let vdisp_bounds = guard
                        .vdisplay
                        .as_ref()
                        .map(|vd| vd.info().as_window_bounds());
                    if let Some(active) = guard.windows.get_mut(&wid) {
                        let outcome = active
                            .session
                            .apply_hid_bounds_check(fresh_bounds, vdisp_bounds);
                        if matches!(outcome, HidPrepOutcome::DroppedToBackground) {
                            tracing::info!(
                                wid,
                                "window left virtual display; dropping Take Control to background mode"
                            );
                            focus_guard.watch_pid(active.session.pid);
                            let mut next = active.capture.params();
                            next.control_mode = active.session.control_mode;
                            let _ = active.capture.update_params(next);
                        }
                        outcome
                    } else {
                        HidPrepOutcome::Dispatch(skylight::InputTarget {
                            pid,
                            wid,
                            bounds: fresh_bounds.unwrap_or(bounds),
                            mode: ControlMode::Hid,
                            degraded_inplace,
                            needs_activation: false,
                        })
                    }
                };
                return match prep {
                    HidPrepOutcome::DroppedToBackground => Ok(WindowInputReply {
                        ok: false,
                        occluded_by_self: None,
                    }),
                    HidPrepOutcome::Dispatch(target) => skylight::dispatch_hid_with_poster(
                        target,
                        &event,
                        hid_poster.as_ref(),
                        |w, pt| skylight::SkyLight::global().is_point_occluded_by_self(w, pt),
                    ),
                };
            }

            focus_guard.note_background_input();
            skylight::SkyLight::global().dispatch_input(
                skylight::InputTarget {
                    pid,
                    wid,
                    bounds,
                    mode: ControlMode::Pid,
                    degraded_inplace,
                    needs_activation,
                },
                &event,
            )
        })
        .await
        .map_err(|e| HostError::Other(format!("send_input task failed: {e}")))?
    }

    async fn resize_window(
        &self,
        window_id: &WindowId,
        width: f64,
        height: f64,
    ) -> Result<WindowResizeResult, HostError> {
        if let WindowId::Display(key) = window_id {
            let key = key.clone();
            let state = Arc::clone(&self.state);
            return tokio::task::spawn_blocking(move || {
                let guard = state.lock().unwrap_or_else(|e| e.into_inner());
                let (_, bounds) = Self::resolve_display_id_locked(&guard, &key)?;
                Ok(WindowResizeResult {
                    requested_w: width,
                    requested_h: height,
                    actual_w: bounds.width,
                    actual_h: bounds.height,
                    clamped: true,
                })
            })
            .await
            .map_err(|e| HostError::Other(format!("resize_window display task failed: {e}")))?;
        }
        let wid = Self::require_mac_wid(window_id)?;
        let state = Arc::clone(&self.state);

        tokio::task::spawn_blocking(move || {
            let (pid, cur_bounds, on_vdisp) = {
                let guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(active) = guard.windows.get(&wid) {
                    (
                        active.session.pid,
                        active.session.bounds,
                        !active.session.degraded_inplace,
                    )
                } else {
                    let info = ax_resize::lookup_cg_window(wid).ok_or_else(|| {
                        HostError::WindowNotFound(format!("macOS window w-{wid} not found"))
                    })?;
                    let b = info.bounds.unwrap_or(WindowBounds {
                        x: 0.0,
                        y: 0.0,
                        width,
                        height,
                    });
                    (info.pid, b, false)
                }
            };

            if !ax_resize::accessibility_trusted() {
                return Ok(WindowResizeResult {
                    requested_w: width,
                    requested_h: height,
                    actual_w: cur_bounds.width,
                    actual_h: cur_bounds.height,
                    clamped: true,
                });
            }

            // Expand virtual display dynamically if the requested resize exceeds its current bounds,
            // capturing any shifted virtual display origin so `source_rect` stays aligned (hosts #9).
            let (display_bounds, updated_vdisp_origin) = if on_vdisp {
                let guard = state.lock().unwrap_or_else(|e| e.into_inner());
                match guard.vdisplay.as_ref() {
                    Some(vd) => {
                        let info = vd
                            .ensure_size(width + 40.0, height + 40.0)
                            .unwrap_or_else(|_| vd.info());
                        (
                            Some(CGRect::new(
                                CGPoint::new(info.origin_x, info.origin_y),
                                CGSize::new(info.logical_w, info.logical_h),
                            )),
                            Some((info.origin_x, info.origin_y)),
                        )
                    }
                    None => (None, None),
                }
            } else {
                let (did, _) = ax_resize::display_for_bounds(cur_bounds);
                (Some(CGDisplayBounds(did)), None)
            };

            let (new_bounds, res) =
                ax_resize::resize_window_in_place(pid, wid, width, height, display_bounds)?;

            // Update live capture config + force IDR + emit Geometry frame.
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            let refreshed_origin = updated_vdisp_origin.or_else(|| {
                guard.vdisplay.as_ref().map(|vd| {
                    let info = vd.info();
                    (info.origin_x, info.origin_y)
                })
            });
            if let Some(active) = guard.windows.get_mut(&wid) {
                active.session.bounds = new_bounds;
                let mut next = active.capture.params();
                next.bounds = new_bounds;
                if !active.session.degraded_inplace
                    && let Some(origin) = refreshed_origin
                {
                    next.vdisp_origin = Some(origin);
                }
                let (w_px, h_px) = capture::CaptureParams::compute_pixel_dims(
                    new_bounds,
                    next.scale,
                    next.max_edge,
                );
                next.width_px = w_px;
                next.height_px = h_px;
                let _ = active.capture.update_params(next);
                Self::emit_geometry(active, res.clamped);
            }
            // Also refresh any sibling windows sharing the same virtual display if its origin shifted.
            if let Some(origin) = refreshed_origin {
                for (&other_wid, other) in guard.windows.iter_mut() {
                    if other_wid != wid && !other.session.degraded_inplace {
                        let mut other_params = other.capture.params();
                        if other_params.vdisp_origin != Some(origin) {
                            if let Some(b) =
                                ax_resize::read_window_bounds(other.session.pid, other_wid)
                            {
                                other.session.bounds = b;
                                other_params.bounds = b;
                            }
                            other_params.vdisp_origin = Some(origin);
                            let _ = other.capture.update_params(other_params);
                        }
                    }
                }
            }

            Ok(res)
        })
        .await
        .map_err(|e| HostError::Other(format!("resize_window task failed: {e}")))?
    }

    async fn focus_window(&self, window_id: &WindowId, pop_out: bool) -> Result<(), HostError> {
        if window_id.is_display() {
            return Ok(());
        }
        let wid = Self::require_mac_wid(window_id)?;
        let state = Arc::clone(&self.state);
        let journal = self.journal.clone();
        let focus_guard = Arc::clone(&self.focus_guard);

        tokio::task::spawn_blocking(move || {
            let (pid, bounds, saved_for_popout, mode) = {
                let guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(active) = guard.windows.get(&wid) {
                    (
                        active.session.pid,
                        active.session.bounds,
                        if pop_out && !active.session.degraded_inplace {
                            active.session.saved_frame.clone()
                        } else {
                            None
                        },
                        active.session.control_mode,
                    )
                } else {
                    let info = ax_resize::lookup_cg_window(wid).ok_or_else(|| {
                        HostError::WindowNotFound(format!("macOS window w-{wid} not found"))
                    })?;
                    let b = info.bounds.unwrap_or(WindowBounds {
                        x: 0.0,
                        y: 0.0,
                        width: 800.0,
                        height: 600.0,
                    });
                    (info.pid, b, None, ControlMode::Hid)
                }
            };

            if pop_out {
                focus_guard.unwatch_pid(pid);
                if let Some(ref saved) = saved_for_popout {
                    // Restore onto original monitor without re-minimizing (user asked to pop out).
                    let _ = restore_single_window(saved, false);
                    let _ = journal.remove(saved.native_wid, saved.pid);
                    let restored_bounds = ax_resize::read_window_bounds(pid, wid).unwrap_or(
                        WindowBounds {
                            x: saved.x,
                            y: saved.y,
                            width: saved.width,
                            height: saved.height,
                        },
                    );
                    let (_, restored_scale) = ax_resize::display_for_bounds(restored_bounds);

                    let vdisp_to_destroy = {
                        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(active) = guard.windows.get_mut(&wid) {
                            let dropped_to_bg =
                                active.session.apply_pop_out(restored_bounds, restored_scale);
                            if dropped_to_bg {
                                tracing::info!(
                                    wid,
                                    "dropped Take Control back to background mode on pop_out"
                                );
                            }
                            let mut next = active.capture.params();
                            next.bounds = active.session.bounds;
                            next.vdisp_origin = None;
                            next.degraded_inplace = true;
                            next.control_mode = active.session.control_mode;
                            next.scale = active.session.scale;
                            let (w_px, h_px) = capture::CaptureParams::compute_pixel_dims(
                                next.bounds,
                                next.scale,
                                next.max_edge,
                            );
                            next.width_px = w_px;
                            next.height_px = h_px;
                            // Switches SCContentFilter to `desktopIndependentWindow` BEFORE
                            // destroying the virtual display below (hosts #9).
                            if let Err(e) = active.capture.update_params(next) {
                                tracing::warn!(
                                    error = %e,
                                    wid,
                                    "failed to switch SCStream to desktopIndependentWindow on pop_out"
                                );
                            }
                        }
                        if guard.windows.values().all(|w| w.session.degraded_inplace) {
                            guard.vdisplay.take()
                        } else {
                            None
                        }
                    };
                    if let Some(vd) = vdisp_to_destroy {
                        vd.destroy();
                    }
                }
                ax_resize::activate_app(pid);
                let _ = ax_resize::raise_window(pid, wid);
            } else if mode == ControlMode::Pid && skylight::SkyLight::global().pid_input_available() {
                focus_guard.note_background_input();
                let _ = skylight::SkyLight::global().send_pid_appkit_activation(pid, wid, bounds);
                let _ = ax_resize::raise_window(pid, wid);
            } else {
                ax_resize::activate_app(pid);
                let _ = ax_resize::raise_window(pid, wid);
            }

            Ok(())
        })
        .await
        .map_err(|e| HostError::Other(format!("focus_window task failed: {e}")))?
    }

    async fn warp_pointer(
        &self,
        window_id: &WindowId,
        target: PointerTarget,
    ) -> Result<(), HostError> {
        if let WindowId::Display(key) = window_id {
            let key = key.clone();
            let state = Arc::clone(&self.state);
            return tokio::task::spawn_blocking(move || {
                let bounds = {
                    let guard = state.lock().unwrap_or_else(|e| e.into_inner());
                    Self::resolve_display_id_locked(&guard, &key)?.1
                };
                let (x, y) = pointer_target_point(bounds, &target);
                warp_cursor_to(CGPoint { x, y })
            })
            .await
            .map_err(|e| HostError::Other(format!("warp_pointer display task failed: {e}")))?;
        }
        let wid = Self::require_mac_wid(window_id)?;
        let state = Arc::clone(&self.state);

        tokio::task::spawn_blocking(move || {
            let (pid, tracked_bounds) = {
                let guard = state.lock().unwrap_or_else(|e| e.into_inner());
                match guard.windows.get(&wid) {
                    Some(active) => (Some(active.session.pid), Some(active.session.bounds)),
                    None => (None, None),
                }
            };
            let (pid, listed_bounds) = match pid {
                Some(pid) => (pid, None),
                None => {
                    let info = ax_resize::lookup_cg_window(wid).ok_or_else(|| {
                        HostError::WindowNotFound(format!("macOS window w-{wid} not found"))
                    })?;
                    (info.pid, info.bounds)
                }
            };
            // Re-read the live frame: the raise/pop_out that just ran may have moved the window.
            let bounds = ax_resize::read_window_bounds(pid, wid)
                .or(listed_bounds)
                .or(tracked_bounds)
                .ok_or_else(|| {
                    HostError::Other(format!("macOS window w-{wid} has no readable bounds"))
                })?;
            let (x, y) = pointer_target_point(bounds, &target);
            warp_cursor_to(CGPoint { x, y })
        })
        .await
        .map_err(|e| HostError::Other(format!("warp_pointer task failed: {e}")))?
    }

    async fn set_control_mode(
        &self,
        window_id: &WindowId,
        mode: ControlMode,
    ) -> Result<ControlModeReply, HostError> {
        if let WindowId::Display(key) = window_id {
            let key = key.clone();
            let state = Arc::clone(&self.state);
            return tokio::task::spawn_blocking(move || {
                let guard = state.lock().unwrap_or_else(|e| e.into_inner());
                let (did, _) = Self::resolve_display_id_locked(&guard, &key)?;
                let active = guard.displays.get(&did).ok_or_else(|| {
                    HostError::WindowNotFound(format!(
                        "no active macOS display stream for display-{key}"
                    ))
                })?;
                Ok(ControlModeReply {
                    mode: active.session.capabilities.clamp_control_mode(mode),
                    degraded_inplace: false,
                    capabilities: active.session.capabilities,
                })
            })
            .await
            .map_err(|e| HostError::Other(format!("set_control_mode display task failed: {e}")))?;
        }
        let wid = Self::require_mac_wid(window_id)?;
        let state = Arc::clone(&self.state);
        let focus_guard = Arc::clone(&self.focus_guard);

        tokio::task::spawn_blocking(move || {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.windows.get_mut(&wid).ok_or_else(|| {
                HostError::WindowNotFound(format!("no active macOS stream for w-{wid}"))
            })?;

            let effective = active.session.capabilities.clamp_control_mode(mode);
            active.session.control_mode = effective;
            if effective == ControlMode::Pid {
                focus_guard.watch_pid(active.session.pid);
            } else {
                focus_guard.unwatch_pid(active.session.pid);
            }

            let mut next = active.capture.params();
            next.control_mode = effective;
            let _ = active.capture.update_params(next);
            Self::emit_geometry(active, false);

            Ok(ControlModeReply {
                mode: effective,
                degraded_inplace: active.session.degraded_inplace,
                capabilities: active.session.capabilities,
            })
        })
        .await
        .map_err(|e| HostError::Other(format!("set_control_mode task failed: {e}")))?
    }

    async fn request_idr(&self, window_id: &WindowId) -> Result<(), HostError> {
        if let WindowId::Display(key) = window_id {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok((did, _)) = Self::resolve_display_id_locked(&guard, key)
                && let Some(active) = guard.displays.get(&did)
            {
                active.capture.request_idr();
            }
            return Ok(());
        }
        let wid = Self::require_mac_wid(window_id)?;
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = guard.windows.get(&wid) {
            active.capture.request_idr();
        }
        Ok(())
    }

    async fn update_quality(
        &self,
        window_id: &WindowId,
        quality: QualityUpdate,
    ) -> Result<(), HostError> {
        if let WindowId::Display(key) = window_id {
            let key = key.clone();
            let state = Arc::clone(&self.state);
            return tokio::task::spawn_blocking(move || {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                let Ok((did, _)) = Self::resolve_display_id_locked(&guard, &key) else {
                    return Ok(());
                };
                let Some(active) = guard.displays.get_mut(&did) else {
                    return Ok(());
                };
                if let Some(factor) = quality.bitrate_factor {
                    active.capture.scale_bitrate(factor);
                }
                let mut next = active.capture.params();
                let mut changed = false;
                if let Some(fps) = quality.fps {
                    let fps = fps.clamp(1, 120);
                    if next.fps != fps {
                        next.fps = fps;
                        changed = true;
                    }
                }
                if let Some(max_edge) = quality.max_edge {
                    let max_edge = max_edge.max(128);
                    if next.max_edge != max_edge {
                        next.max_edge = max_edge;
                        changed = true;
                    }
                }
                if let Some(scale) = quality.scale {
                    let s = scale.clamp(1, 2) as f32;
                    if (next.scale - s).abs() > 0.01 {
                        next.scale = s;
                        active.session.scale = s;
                        changed = true;
                    }
                }
                if changed {
                    let (w_px, h_px) = capture::CaptureParams::compute_pixel_dims(
                        next.bounds,
                        next.scale,
                        next.max_edge,
                    );
                    next.width_px = w_px;
                    next.height_px = h_px;
                    let _ = active.capture.update_params(next);
                    Self::emit_geometry(active, false);
                }
                Ok(())
            })
            .await
            .map_err(|e| HostError::Other(format!("update_quality display task failed: {e}")))?;
        }
        let wid = Self::require_mac_wid(window_id)?;
        let state = Arc::clone(&self.state);

        tokio::task::spawn_blocking(move || {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(active) = guard.windows.get_mut(&wid) else {
                return Ok(());
            };

            if let Some(factor) = quality.bitrate_factor {
                active.capture.scale_bitrate(factor);
            }

            let mut next = active.capture.params();
            let mut changed = false;
            if let Some(fps) = quality.fps {
                let fps = fps.clamp(1, 120);
                if next.fps != fps {
                    next.fps = fps;
                    changed = true;
                }
            }
            if let Some(max_edge) = quality.max_edge {
                let max_edge = max_edge.max(128);
                if next.max_edge != max_edge {
                    next.max_edge = max_edge;
                    changed = true;
                }
            }
            if let Some(scale) = quality.scale {
                let s = scale.clamp(1, 2) as f32;
                if (next.scale - s).abs() > 0.01 {
                    next.scale = s;
                    active.session.scale = s;
                    changed = true;
                }
            }
            if changed {
                let (w_px, h_px) = capture::CaptureParams::compute_pixel_dims(
                    next.bounds,
                    next.scale,
                    next.max_edge,
                );
                next.width_px = w_px;
                next.height_px = h_px;
                let _ = active.capture.update_params(next);
                Self::emit_geometry(active, false);
            }
            Ok(())
        })
        .await
        .map_err(|e| HostError::Other(format!("update_quality task failed: {e}")))?
    }

    async fn restore_orphaned(&self, entries: &[SavedWindowFrame]) -> Result<(), HostError> {
        let entries = entries.to_vec();
        tokio::task::spawn_blocking(move || {
            restore_orphaned_with(&entries, ax_resize::accessibility_trusted(), |entry| {
                restore_single_window(entry, true)
            })
        })
        .await
        .map_err(|e| HostError::Other(format!("restore_orphaned task failed: {e}")))?
    }

    async fn shutdown(&self) -> Result<(), HostError> {
        let state = Arc::clone(&self.state);
        let journal = self.journal.clone();
        let focus_guard = Arc::clone(&self.focus_guard);

        tokio::task::spawn_blocking(move || {
            let (windows, displays, vdisp) = {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.stream_to_wid.clear();
                guard.stream_to_display.clear();
                let windows: Vec<ActiveWindow> = guard.windows.drain().map(|(_, w)| w).collect();
                let displays: Vec<ActiveWindow> = guard.displays.drain().map(|(_, d)| d).collect();
                let vdisp = guard.vdisplay.take();
                (windows, displays, vdisp)
            };

            for active in displays {
                if let Ok(frame) = Frame::closed(REASON_DRIVER_EXITED) {
                    broadcast_frame(&active.session.subscribers, frame);
                }
                active.capture.stop();
            }

            for active in windows {
                if let Ok(frame) = Frame::closed(REASON_DRIVER_EXITED) {
                    broadcast_frame(&active.session.subscribers, frame);
                }
                active.capture.stop();
                focus_guard.unwatch_pid(active.session.pid);
                if let Some(ref saved) = active.session.saved_frame {
                    let _ = restore_single_window(saved, true);
                }
            }

            if let Some(vd) = vdisp {
                vd.destroy();
            }

            let _ = journal.clear();
        })
        .await
        .map_err(|e| HostError::Other(format!("shutdown task failed: {e}")))?;
        Ok(())
    }
}

fn restore_orphaned_with(
    entries: &[SavedWindowFrame],
    ax_trusted: bool,
    mut restore_one: impl FnMut(&SavedWindowFrame) -> Result<(), HostError>,
) -> Result<(), HostError> {
    if entries.is_empty() {
        return Ok(());
    }
    if !ax_trusted {
        return Err(HostError::PermissionDenied(
            "Accessibility permission is required to restore orphaned windows".to_owned(),
        ));
    }
    let mut permission_err: Option<String> = None;
    let mut failures: Vec<String> = Vec::new();
    for entry in entries {
        if let Err(err) = restore_one(entry) {
            tracing::warn!(
                error = %err,
                wid = entry.native_wid,
                pid = entry.pid,
                "orphaned window restore failed"
            );
            match err {
                HostError::PermissionDenied(msg) => {
                    if permission_err.is_none() {
                        permission_err = Some(msg);
                    }
                }
                other => failures.push(format!("w-{}: {other}", entry.native_wid)),
            }
        }
    }
    if let Some(msg) = permission_err {
        return Err(HostError::PermissionDenied(msg));
    }
    if !failures.is_empty() {
        return Err(HostError::Other(format!(
            "failed to restore {} orphaned window(s): {}",
            failures.len(),
            failures.join("; ")
        )));
    }
    Ok(())
}

/// Restore a single window from its persisted [`SavedWindowFrame`] after verifying
/// the surviving `CGWindowID` still belongs to the recorded `pid`.
fn restore_single_window(saved: &SavedWindowFrame, apply_minimized: bool) -> Result<(), HostError> {
    let wid = saved.native_wid as u32;
    if wid == 0 || saved.pid == 0 {
        return Ok(());
    }
    let Some(current) = ax_resize::lookup_cg_window(wid) else {
        tracing::debug!(
            wid,
            pid = saved.pid,
            "window already gone; skipping restore"
        );
        return Ok(());
    };
    if current.pid != saved.pid {
        tracing::warn!(
            wid,
            expected_pid = saved.pid,
            actual_pid = current.pid,
            "CGWindowID reused by another process; refusing restore"
        );
        return Ok(());
    }

    let orig_did = saved.display_id as u32;
    let display_bounds = if orig_did != 0 {
        let b = CGDisplayBounds(orig_did);
        if b.size.width > 1.0 && b.size.height > 1.0 {
            Some(b)
        } else {
            Some(CGDisplayBounds(CGMainDisplayID()))
        }
    } else {
        Some(CGDisplayBounds(CGMainDisplayID()))
    };

    ax_resize::move_and_resize_window(
        saved.pid,
        wid,
        saved.x,
        saved.y,
        saved.width,
        saved.height,
        display_bounds,
    )?;

    if apply_minimized && saved.was_minimized {
        ax_resize::set_window_minimized(saved.pid, wid, true)?;
    }

    Ok(())
}

/// Current global pointer position in logical points (top-left origin), if readable.
fn pointer_location() -> Option<CGPoint> {
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
    let event = CGEvent::new(source.as_deref())?;
    Some(CGEvent::location(Some(&event)))
}

/// Warp the real pointer to `point` and re-associate mouse and cursor so it keeps following the
/// physical mouse. Logs the position before and after at `info` (target `winstream::warp`).
fn warp_cursor_to(point: CGPoint) -> Result<(), HostError> {
    let before = pointer_location();
    let err = CGWarpMouseCursorPosition(point);
    // Warping can leave the cursor detached from the mouse; always re-associate.
    let assoc = CGAssociateMouseAndMouseCursorPosition(true);
    let after = pointer_location();
    tracing::info!(
        target: "winstream::warp",
        target_x = point.x,
        target_y = point.y,
        before_x = before.map(|p| p.x),
        before_y = before.map(|p| p.y),
        after_x = after.map(|p| p.x),
        after_y = after.map(|p| p.y),
        warp_err = err.0,
        associate_err = assoc.0,
        "pointer warp"
    );
    if err != CGError::Success {
        return Err(HostError::Other(format!(
            "CGWarpMouseCursorPosition failed: {}",
            err.0
        )));
    }
    if assoc != CGError::Success {
        return Err(HostError::Other(format!(
            "CGAssociateMouseAndMouseCursorPosition failed: {}",
            assoc.0
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Moves the real pointer for an instant and restores it. Run on a logged-in Mac with:
    /// `cargo test -p winstream warp_probe -- --ignored --nocapture`
    #[test]
    #[ignore = "moves the real mouse pointer; run manually"]
    fn warp_probe_moves_pointer() {
        let main = CGDisplayBounds(CGMainDisplayID());
        let original = pointer_location().expect("read pointer position");
        let target = CGPoint {
            x: main.origin.x + main.size.width * 0.5,
            y: main.origin.y + main.size.height * 0.5,
        };
        warp_cursor_to(target).expect("warp");
        let landed = pointer_location().expect("read pointer position after warp");
        // Restore before asserting so a failure does not strand the pointer.
        let _ = CGWarpMouseCursorPosition(original);
        let _ = CGAssociateMouseAndMouseCursorPosition(true);
        println!(
            "warp_probe: original=({:.1},{:.1}) target=({:.1},{:.1}) landed=({:.1},{:.1})",
            original.x, original.y, target.x, target.y, landed.x, landed.y
        );
        assert!(
            (landed.x - target.x).abs() <= 1.0 && (landed.y - target.y).abs() <= 1.0,
            "pointer landed at ({}, {}), expected ({}, {})",
            landed.x,
            landed.y,
            target.x,
            target.y
        );
    }

    #[test]
    fn vdisplay_slot_offsets_windows_within_bounds() {
        let vd = vdisplay::VirtualDisplayInfo {
            display_id: 99,
            origin_x: 1920.0,
            origin_y: 1080.0,
            logical_w: 3840.0,
            logical_h: 2160.0,
            scale: 2.0,
        };
        let (x0, y0) = compute_vdisplay_slot(&vd, 0, 800.0, 600.0);
        let (x1, y1) = compute_vdisplay_slot(&vd, 1, 800.0, 600.0);
        assert_eq!((x0, y0), (1940.0, 1100.0));
        assert_eq!((x1, y1), (1988.0, 1148.0));
    }

    #[tokio::test]
    async fn macos_host_rejects_non_macos_window_id_and_refused_chord() {
        let dir = tempfile::tempdir().unwrap();
        let host = MacOsHost::new(HostConfig::new(dir.path().to_path_buf())).unwrap();
        assert_eq!(host.platform(), HostPlatform::Macos);
        assert_eq!(host.driver_host(), DriverHostKind::Engine);

        let bad_id = WindowId::Windows(0x1234);
        assert!(host.request_idr(&bad_id).await.is_err());

        let refused = host
            .send_input(
                &WindowId::MacOs(1),
                WindowInputEvent::Chord {
                    chord: "cmd+q".to_owned(),
                },
            )
            .await;
        assert!(matches!(refused, Err(HostError::RefusedInput(_))));

        host.shutdown().await.unwrap();
    }

    #[test]
    fn broadcast_frame_preserves_non_droppable_control_frames_under_delta_flood() {
        // Regression test for hosts #10(d): flooding droppable VideoDelta frames must never
        // drop VideoConfig, Geometry, Closed, or Error frames, and closed subscribers are pruned.
        use crate::frame::{FrameHeader, FrameType, VideoConfigPayload};

        let (tx_live, mut rx_live) = mpsc::channel(SUBSCRIBER_CHANNEL_CAP);
        let (tx_dead, rx_dead) = mpsc::channel(SUBSCRIBER_CHANNEL_CAP);
        drop(rx_dead);

        let subs = Arc::new(Mutex::new(vec![
            Subscriber {
                stream_id: "live".to_owned(),
                codecs: vec![CodecKind::Avc1, CodecKind::Jpeg],
                tx: tx_live,
            },
            Subscriber {
                stream_id: "dead".to_owned(),
                codecs: vec![CodecKind::Avc1],
                tx: tx_dead,
            },
        ]));

        // Flood way past channel capacity with VideoDelta frames.
        for seq in 0..64u32 {
            let mut hdr = FrameHeader::control(FrameType::VideoDelta, 4);
            hdr.seq = seq;
            let delta = Frame::new(hdr, vec![0u8; 4]).unwrap();
            broadcast_frame(&subs, delta);
        }
        // Closed subscriber must have been pruned.
        assert_eq!(subs.lock().unwrap().len(), 1);

        // Now send all four non-droppable control frame types.
        let cfg = Frame::video_config(
            FrameHeader::control(FrameType::VideoConfig, 0),
            &VideoConfigPayload {
                codec: "avc1.640028".to_owned(),
                extradata: vec![1, 0x64, 0x00, 0x28, 0xFF],
            },
        )
        .unwrap();
        let geom = Frame::geometry(&GeometryPayload {
            logical_w: 800.0,
            logical_h: 600.0,
            window_x: 0.0,
            window_y: 0.0,
            scale: 2.0,
            clamped: false,
            title: "Test".to_owned(),
            focused: false,
            control_mode: ControlMode::Pid,
            degraded_inplace: false,
            capabilities: WindowCapabilities {
                background_input: true,
                resize: true,
                virtual_display: true,
                take_control: true,
                encoder: crate::host::EncoderBackend::Videotoolbox,
                platform: HostPlatform::Macos,
            },
        })
        .unwrap();
        let err = Frame::error("transient", true).unwrap();
        let closed = Frame::closed(REASON_DRIVER_EXITED).unwrap();

        broadcast_frame(&subs, cfg);
        broadcast_frame(&subs, geom);
        broadcast_frame(&subs, err);
        broadcast_frame(&subs, closed);

        let mut received_types = Vec::new();
        while let Ok(f) = rx_live.try_recv() {
            received_types.push(f.header.frame_type);
        }
        assert!(received_types.contains(&FrameType::VideoConfig));
        assert!(received_types.contains(&FrameType::Geometry));
        assert!(received_types.contains(&FrameType::Error));
        assert!(received_types.contains(&FrameType::Closed));
    }

    #[test]
    fn fast_path_codec_negotiation_respects_config_codecs_and_hevc_policy() {
        // Regression test for contract #1.
        let jpeg_only = StreamConfig {
            codecs: vec![CodecKind::Jpeg],
            prefer_hevc: false,
            allow_hevc: true,
            max_edge: 1440,
            fps: 30,
            scale: 1,
        };
        assert!(!codec_allowed_by_config(CodecKind::Avc1, &jpeg_only, true));
        assert!(codec_allowed_by_config(CodecKind::Jpeg, &jpeg_only, true));

        let hevc_disallowed = StreamConfig {
            codecs: vec![CodecKind::Hvc1, CodecKind::Avc1, CodecKind::Jpeg],
            prefer_hevc: true,
            allow_hevc: false,
            max_edge: 2560,
            fps: 60,
            scale: 2,
        };
        assert!(!codec_allowed_by_config(
            CodecKind::Hvc1,
            &hevc_disallowed,
            false
        ));
        assert!(codec_allowed_by_config(
            CodecKind::Avc1,
            &hevc_disallowed,
            false
        ));

        // Common codec downgrade: existing [Hvc1, Avc1, Jpeg] + incoming [Jpeg] -> Jpeg.
        let existing = vec![vec![CodecKind::Hvc1, CodecKind::Avc1, CodecKind::Jpeg]];
        assert_eq!(
            negotiate_shared_codec(&existing, &jpeg_only, true),
            Some(CodecKind::Jpeg)
        );

        // Disjoint codecs: existing [Hvc1] + incoming [Avc1] -> None.
        let avc_only = StreamConfig {
            codecs: vec![CodecKind::Avc1],
            ..jpeg_only.clone()
        };
        assert_eq!(
            negotiate_shared_codec(&[vec![CodecKind::Hvc1]], &avc_only, true),
            None
        );
    }

    #[test]
    fn was_minimized_uses_ax_only_when_trusted() {
        // Regression test for hosts #11: off-Space windows must not be treated as minimized.
        assert!(!resolve_was_minimized(false, || true));
        assert!(!resolve_was_minimized(true, || false));
        assert!(resolve_was_minimized(true, || true));
    }

    #[test]
    fn restore_orphaned_errors_when_ax_untrusted_or_any_entry_fails() {
        // Regression test for security #7.2.
        let entry = SavedWindowFrame {
            native_wid: 42,
            pid: 9999,
            x: 10.0,
            y: 20.0,
            width: 800.0,
            height: 600.0,
            display_id: 1,
            was_minimized: false,
            vdd_activated: false,
        };

        // Empty list always succeeds, even if AX is untrusted.
        assert!(restore_orphaned_with(&[], false, |_| Ok(())).is_ok());

        // Non-empty list when AX is untrusted MUST return PermissionDenied.
        assert!(matches!(
            restore_orphaned_with(std::slice::from_ref(&entry), false, |_| Ok(())),
            Err(HostError::PermissionDenied(_))
        ));

        // If one entry fails, remaining entries are still attempted and Err is returned.
        let mut entry2 = entry.clone();
        entry2.native_wid = 43;
        let mut attempted = Vec::new();
        let res = restore_orphaned_with(&[entry.clone(), entry2], true, |e| {
            attempted.push(e.native_wid);
            if e.native_wid == 42 {
                Err(HostError::Other("AX failed".to_owned()))
            } else {
                Ok(())
            }
        });
        assert_eq!(attempted, vec![42, 43]);
        assert!(res.is_err());

        // All succeed -> Ok.
        assert!(restore_orphaned_with(&[entry], true, |_| Ok(())).is_ok());
    }

    #[test]
    fn open_rollback_guard_cleans_journal_on_error_and_preserves_when_disarmed() {
        // Regression test for security #8.1: early return (e.g. MacEncoder::new failure)
        // must roll back journal entries and unused vdisplay state.
        let dir = tempfile::tempdir().unwrap();
        let journal = RestoreJournal::new(dir.path());
        let state = Arc::new(Mutex::new(DriverState::default()));

        let saved = SavedWindowFrame {
            native_wid: 0, // wid=0 avoids touching any real OS window in unit test
            pid: 0,
            x: 50.0,
            y: 60.0,
            width: 640.0,
            height: 480.0,
            display_id: 1,
            was_minimized: false,
            vdd_activated: false,
        };

        // Armed drop (simulating MacEncoder::new failure) removes the journal entry.
        journal.upsert(saved.clone()).unwrap();
        assert!(journal.load().unwrap().is_some());
        {
            let mut guard = OpenRollbackGuard::new(&state, &journal);
            guard.set_saved_frame(saved.clone());
        }
        assert!(journal.load().unwrap().is_none());

        // Disarmed drop (simulating successful open_stream) keeps the journal entry.
        journal.upsert(saved.clone()).unwrap();
        {
            let mut guard = OpenRollbackGuard::new(&state, &journal);
            guard.set_saved_frame(saved.clone());
            let taken = guard.disarm();
            assert!(taken.is_some());
        }
        assert!(journal.load().unwrap().is_some());
    }

    struct MockBoundsReader {
        bounds: Mutex<Option<WindowBounds>>,
    }

    impl MockBoundsReader {
        fn new(bounds: Option<WindowBounds>) -> Self {
            Self {
                bounds: Mutex::new(bounds),
            }
        }

        fn set(&self, bounds: Option<WindowBounds>) {
            *self.bounds.lock().unwrap() = bounds;
        }
    }

    impl WindowBoundsReader for MockBoundsReader {
        fn bounds(&self, _pid: u32, _wid: CGWindowID) -> Option<WindowBounds> {
            *self.bounds.lock().unwrap()
        }
    }

    #[derive(Default)]
    struct RecordingHidPoster {
        actions: Mutex<Vec<skylight::HidAction>>,
    }

    impl RecordingHidPoster {
        fn actions(&self) -> Vec<skylight::HidAction> {
            self.actions.lock().unwrap().clone()
        }
    }

    impl skylight::HidEventPoster for RecordingHidPoster {
        fn post_hid(&self, action: skylight::HidAction) -> Result<(), HostError> {
            self.actions.lock().unwrap().push(action);
            Ok(())
        }
    }

    fn make_test_session(
        bounds: WindowBounds,
        control_mode: ControlMode,
        degraded_inplace: bool,
    ) -> (WindowSessionState, mpsc::Receiver<Frame>) {
        let (tx, rx) = mpsc::channel(SUBSCRIBER_CHANNEL_CAP);
        let subscribers = Arc::new(Mutex::new(vec![Subscriber {
            stream_id: "test-stream".to_owned(),
            codecs: vec![CodecKind::Avc1],
            tx,
        }]));
        let session = WindowSessionState {
            pid: 4242,
            wid: 77,
            title: "Test Window".to_owned(),
            app: "TestApp".to_owned(),
            codec: CodecKind::Avc1,
            capabilities: WindowCapabilities {
                background_input: true,
                resize: true,
                virtual_display: !degraded_inplace,
                take_control: true,
                encoder: crate::host::EncoderBackend::Videotoolbox,
                platform: HostPlatform::Macos,
            },
            control_mode,
            degraded_inplace,
            bounds,
            scale: 2.0,
            saved_frame: None,
            pid_activated: false,
            subscribers,
        };
        (session, rx)
    }

    #[test]
    fn hid_move_follows_window_after_eject_and_move() {
        let initial_vd_bounds = WindowBounds {
            x: 1940.0,
            y: 1100.0,
            width: 800.0,
            height: 600.0,
        };
        let restored_bounds = WindowBounds {
            x: 100.0,
            y: 100.0,
            width: 800.0,
            height: 600.0,
        };
        let moved_bounds = WindowBounds {
            x: 2560.0,
            y: 200.0,
            width: 1000.0,
            height: 700.0,
        };

        let (mut session, mut rx) = make_test_session(initial_vd_bounds, ControlMode::Hid, false);

        // Eject (pop_out=true): records restored_bounds, marks in-place, and drops Hid -> Pid.
        let dropped_on_eject = session.apply_pop_out(restored_bounds, 2.0);
        assert!(dropped_on_eject);
        assert!(session.degraded_inplace);
        assert_eq!(session.bounds, restored_bounds);
        assert_eq!(session.control_mode, ControlMode::Pid);
        let eject_frame = rx.try_recv().expect("eject must emit Geometry frame");
        assert_eq!(
            eject_frame.header.frame_type,
            crate::frame::FrameType::Geometry
        );
        let eject_geom: GeometryPayload = serde_json::from_slice(&eject_frame.payload).unwrap();
        assert_eq!(eject_geom.control_mode, ControlMode::Pid);

        // User explicitly re-enables Take Control on the ejected window, then moves the window
        // to another display.
        session.control_mode = ControlMode::Hid;
        let reader = MockBoundsReader::new(Some(moved_bounds));
        let poster = RecordingHidPoster::default();

        let (outcome, reply) = dispatch_hid_for_session(
            &mut session,
            None,
            &reader,
            &poster,
            |_, _| false,
            &WindowInputEvent::Move { x: 120.0, y: 80.0 },
        )
        .unwrap();

        assert!(matches!(outcome, HidPrepOutcome::Dispatch(_)));
        assert!(reply.ok);
        assert_eq!(session.bounds, moved_bounds);

        let posted = poster.actions();
        assert_eq!(posted.len(), 1);
        let skylight::HidAction::MouseMove { global } = posted[0] else {
            panic!("expected MouseMove, got {:?}", posted[0]);
        };
        assert_eq!(
            global,
            skylight::window_local_to_global_point(120.0, 80.0, moved_bounds)
        );
        // Must land strictly inside the window's new bounds, NOT the stale restored_bounds.
        assert!(
            global.x >= moved_bounds.x
                && global.x < moved_bounds.x + moved_bounds.width
                && global.y >= moved_bounds.y
                && global.y < moved_bounds.y + moved_bounds.height,
            "HID move {global:?} did not land inside new bounds {moved_bounds:?}"
        );
        assert!(
            !(global.x >= restored_bounds.x
                && global.x < restored_bounds.x + restored_bounds.width
                && global.y >= restored_bounds.y
                && global.y < restored_bounds.y + restored_bounds.height),
            "HID move {global:?} landed inside stale restored_bounds {restored_bounds:?}"
        );

        // Subsequent move also tracks further window relocation.
        let fullscreen_bounds = WindowBounds {
            x: 0.0,
            y: 0.0,
            width: 1728.0,
            height: 1117.0,
        };
        reader.set(Some(fullscreen_bounds));
        let (_, reply2) = dispatch_hid_for_session(
            &mut session,
            None,
            &reader,
            &poster,
            |_, _| false,
            &WindowInputEvent::Move { x: 40.0, y: 25.0 },
        )
        .unwrap();
        assert!(reply2.ok);
        assert_eq!(
            poster.actions()[1],
            skylight::HidAction::MouseMove {
                global: CGPoint::new(40.0, 25.0)
            }
        );
    }

    #[test]
    fn take_control_drops_to_background_when_window_leaves_virtual_display() {
        let vdisp_bounds = WindowBounds {
            x: 1920.0,
            y: 1080.0,
            width: 3840.0,
            height: 2160.0,
        };
        let on_vdisp_bounds = WindowBounds {
            x: 1940.0,
            y: 1100.0,
            width: 800.0,
            height: 600.0,
        };
        let off_vdisp_bounds = WindowBounds {
            x: 100.0,
            y: 100.0,
            width: 800.0,
            height: 600.0,
        };

        let (mut session, mut rx) = make_test_session(on_vdisp_bounds, ControlMode::Hid, false);
        let reader = MockBoundsReader::new(Some(off_vdisp_bounds));
        let poster = RecordingHidPoster::default();

        let (outcome, reply) = dispatch_hid_for_session(
            &mut session,
            Some(vdisp_bounds),
            &reader,
            &poster,
            |_, _| false,
            &WindowInputEvent::Move { x: 50.0, y: 60.0 },
        )
        .unwrap();

        assert!(matches!(outcome, HidPrepOutcome::DroppedToBackground));
        assert!(!reply.ok);
        assert!(
            poster.actions().is_empty(),
            "no HID event or cursor warp may be posted once the window leaves the virtual display"
        );
        assert_eq!(session.control_mode, ControlMode::Pid);
        assert_eq!(session.bounds, off_vdisp_bounds);

        let frame = rx
            .try_recv()
            .expect("dropping to background must emit a Geometry frame to update the UI");
        assert_eq!(frame.header.frame_type, crate::frame::FrameType::Geometry);
        assert!(!frame.header.flags.is_control_hid());
        let geom: GeometryPayload = serde_json::from_slice(&frame.payload).unwrap();
        assert_eq!(geom.control_mode, ControlMode::Pid);
        assert_eq!(geom.window_x, off_vdisp_bounds.x);
        assert_eq!(geom.window_y, off_vdisp_bounds.y);
    }

    /// Hardware regression test covering headless teardown and recreation after AppKit
    /// (`FocusGuard`) + `ScreenCaptureKit` (`SCShareableContent`) freeze SkyLight's
    /// in-process `CGGetActiveDisplayList` cache when no main-thread `CFRunLoop` runs.
    ///
    /// Run manually on a desktop macOS session:
    /// `cargo test -p winstream --lib -- --ignored vdisplay_teardown_and_recreate_after_focus_guard_and_screencapturekit`
    #[test]
    #[ignore = "requires an active macOS WindowServer session with Screen Recording permission"]
    fn vdisplay_teardown_and_recreate_after_focus_guard_and_screencapturekit() {
        use objc2_core_graphics::{CGError, CGGetActiveDisplayList};
        use screencapturekit::shareable_content::SCShareableContent;

        let active_list = || {
            let mut ids = [0u32; 32];
            let mut count = 0u32;
            let err =
                unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
            assert_eq!(err, CGError::Success);
            ids[..(count as usize).min(ids.len())].to_vec()
        };

        let _fg = skylight::FocusGuard::install();

        // Cycle 1: create vdisplay, exercise SCShareableContent + CGGetActiveDisplayList, destroy.
        let vd1 = vdisplay::VirtualDisplay::create().expect("create first CGVirtualDisplay");
        let id1 = vd1.display_id();
        let content = SCShareableContent::get().expect("SCShareableContent::get");
        let _ = content.displays();
        drop(content);
        assert!(
            active_list().contains(&id1),
            "first vdisplay {id1} should be in CGGetActiveDisplayList while live"
        );
        vd1.destroy();
        drop(vd1);
        assert!(
            !active_list().contains(&id1),
            "first vdisplay {id1} must be absent from CGGetActiveDisplayList immediately after destroy()"
        );

        // Cycle 2: creating a second vdisplay in the same headless process must also see the
        // new display online and succeed in CGConfigureDisplayOrigin, then vanish on destroy.
        let vd2 = vdisplay::VirtualDisplay::create().expect("create second CGVirtualDisplay");
        let id2 = vd2.display_id();
        assert!(
            active_list().contains(&id2),
            "second vdisplay {id2} should be in CGGetActiveDisplayList while live"
        );
        vd2.destroy();
        drop(vd2);
        assert!(
            !active_list().contains(&id2),
            "second vdisplay {id2} must be absent from CGGetActiveDisplayList immediately after destroy()"
        );
    }
}
