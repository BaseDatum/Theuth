//! Linux Wayland [`Host`] implementation (`WaylandHost`, design 240 §2.0, §5).
//!
//! Combines:
//! - Compositor detection (`wm.rs`: GNOME/Mutter, KDE/KWin, Sway, Hyprland, wlroots)
//! - Direct wlroots capture & input (`wlr.rs`: `ext-image-copy-capture-v1`, `ext-foreign-toplevel-list-v1`,
//!   `zwlr_virtual_pointer_v1`, `zwp_virtual_keyboard_v1`) when advertised
//! - `xdg-desktop-portal` combined `ScreenCast` + `RemoteDesktop` (`portal.rs`: `persist_mode = 2`,
//!   atomic single-use `restore_token` rotation in `<data_dir>/window-portal-tokens.json`, `wl-pick`)
//! - `pipewire 0.10` capture thread (`pipewire.rs`) or zero-copy `linux-gst` `pipewiresrc` HW encode
//! - `reis 0.7` (`libei`) over `RemoteDesktop.ConnectToEIS` (`eis.rs`) with D-Bus notify fallback
//! - Honest `WindowCapabilities` (`background_input = false` always; `resize = false` on stock GNOME)

pub mod eis;
pub mod pipewire;
pub mod portal;
pub mod wlr;
pub mod wm;

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::frame::{Frame, GeometryPayload, REASON_WINDOW_CLOSED};
use crate::host::{
    CapturePermissionState, ControlMode, ControlModeReply, DisplayDescriptor, DriverHostKind,
    EncoderBackend, Host, HostConfig, HostError, HostPlatform, OpenedStream, QualityUpdate,
    StreamConfig, StreamMeta, WindowCapabilities, WindowId, WindowInfo, WindowInputEvent,
    WindowInputReply, WindowResizeResult, check_input_allowed,
};
use crate::linux::encoder::{
    FrameEmitter, LinuxEncoder, StreamControlState, compute_logical_and_scale,
    negotiate_linux_encoder, scaled_even_dimensions, stream_channel_capacity,
};
use crate::linux::wayland::eis::EisInputClient;
use crate::linux::wayland::pipewire::PipeWireCapture;
use crate::linux::wayland::portal::{
    PortalSession, PortalStreamInfo, PortalTokenStore, SOURCE_TYPE_MONITOR, SOURCE_TYPE_VIRTUAL,
    SOURCE_TYPE_WINDOW,
};
use crate::linux::wayland::wlr::{WlrCapture, WlrSupport, WlrVirtualInput};
use crate::linux::wayland::wm::CompositorKind;
use crate::linux::x11::input::{XkbReverseMap, dom_code_to_evdev, parse_chord};
use crate::restore::{RestoreJournal, SavedWindowFrame};

enum WaylandInputBackend {
    Eis(Arc<Mutex<EisInputClient>>),
    Wlr(Arc<Mutex<WlrVirtualInput>>),
    PortalDbus {
        session: Arc<PortalSession>,
        node_id: u32,
        xkb_map: Arc<XkbReverseMap>,
    },
    None,
}

struct ActiveWaylandStream {
    window_id: WindowId,
    title: String,
    logical_w: f64,
    logical_h: f64,
    window_origin: (f64, f64),
    scale: f32,
    control: Arc<StreamControlState>,
    tx: mpsc::Sender<Frame>,
    capabilities: WindowCapabilities,
    degraded_inplace: bool,
    input: WaylandInputBackend,
    portal_session: Option<Arc<PortalSession>>,
    headless_output: Option<String>,
    saved_frame: Option<SavedWindowFrame>,
    worker: Option<JoinHandle<()>>,
}

struct PortalOpenContext {
    session: Arc<PortalSession>,
    stream_info: PortalStreamInfo,
    pw_fd: Option<OwnedFd>,
    eis_fd: Option<OwnedFd>,
    is_virtual: bool,
}

/// Linux Wayland native window streaming [`Host`].
pub struct WaylandHost {
    compositor: CompositorKind,
    wlr_support: WlrSupport,
    token_store: PortalTokenStore,
    journal: RestoreJournal,
    xkb_map: Arc<XkbReverseMap>,
    streams: Arc<Mutex<HashMap<String, ActiveWaylandStream>>>,
}

impl WaylandHost {
    /// Initialize the Wayland window host, probing compositor family and wlroots globals.
    pub fn new(config: HostConfig) -> Result<Self, HostError> {
        let compositor = CompositorKind::detect();
        let wlr_support = wlr::probe_wlr_support();
        let token_store = PortalTokenStore::new(&config.data_dir, config.linux_portal_tokens);
        let journal = RestoreJournal::new(&config.data_dir);
        let xkb_map = Arc::new(XkbReverseMap::from_default_keymap());

        tracing::info!(
            ?compositor,
            wlr_direct_capture = wlr_support.can_direct_capture(),
            wlr_direct_input = wlr_support.can_direct_input(),
            "initialized Linux Wayland host"
        );

        Ok(Self {
            compositor,
            wlr_support,
            token_store,
            journal,
            xkb_map,
            streams: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    fn build_capabilities(
        &self,
        encoder: EncoderBackend,
        virtual_display: bool,
        take_control: bool,
        can_resize_window: bool,
    ) -> WindowCapabilities {
        let comp_caps = self.compositor.caps();
        WindowCapabilities {
            // Wayland never permits background per-window input without driving the seat cursor (§2.0, §5).
            background_input: false,
            resize: comp_caps.resize && can_resize_window,
            virtual_display,
            take_control,
            encoder,
            platform: HostPlatform::LinuxWayland,
        }
    }

    async fn cleanup_sway_parking(
        &self,
        headless_output: Option<String>,
        saved_frame: Option<SavedWindowFrame>,
    ) {
        if let Some(ref sf) = saved_frame
            && self.compositor == CompositorKind::Sway
        {
            let _ = wm::sway_restore_window(sf.native_wid as i64, sf.width, sf.height).await;
        }
        if let Some(out_name) = headless_output {
            match self.compositor {
                CompositorKind::Sway => wm::sway_destroy_headless_output(&out_name).await,
                CompositorKind::Hyprland => wm::hyprland_destroy_headless_output(&out_name).await,
                _ => {}
            }
        }
        if let Some(sf) = saved_frame {
            let _ = self.journal.remove(sf.native_wid, sf.pid);
        }
    }

    fn find_stream_for_window(&self, window_id: &WindowId) -> Option<String> {
        self.streams.lock().ok().and_then(|map| {
            map.iter()
                .find(|(_, s)| &s.window_id == window_id)
                .map(|(k, _)| k.clone())
        })
    }

    fn emit_geometry(&self, stream_id: &str, logical_w: f64, logical_h: f64, clamped: bool) {
        let payload = self.streams.lock().ok().and_then(|mut map| {
            let s = map.get_mut(stream_id)?;
            s.logical_w = logical_w;
            s.logical_h = logical_h;
            let geom = GeometryPayload {
                logical_w,
                logical_h,
                window_x: s.window_origin.0,
                window_y: s.window_origin.1,
                scale: s.scale,
                clamped,
                title: s.title.clone(),
                focused: true,
                control_mode: ControlMode::Hid,
                degraded_inplace: s.degraded_inplace,
                capabilities: s.capabilities,
            };
            Some((s.tx.clone(), geom))
        });

        if let Some((tx, geom)) = payload
            && let Ok(frame) = Frame::geometry(&geom)
        {
            let _ = tx.try_send(frame);
        }
    }

    async fn open_wlr_direct_stream(
        &self,
        wl_id: &str,
        config: StreamConfig,
    ) -> Result<OpenedStream, HostError> {
        let windows = self.list_windows(None).await.unwrap_or_default();
        let target_wid = WindowId::Wayland(wl_id.to_owned());
        let matched = windows.into_iter().find(|w| w.window_id == target_wid);
        let title = matched
            .as_ref()
            .map(|w| w.title.clone())
            .unwrap_or_else(|| format!("wl-{wl_id}"));
        let app = matched
            .as_ref()
            .map(|w| w.app.clone())
            .unwrap_or_else(|| title.clone());
        let scale = matched.as_ref().map_or(1.0, |w| w.scale);
        let initial_bounds = matched.as_ref().and_then(|w| w.bounds);
        let mut origin = initial_bounds.map_or((0.0, 0.0), |b| (b.x, b.y));

        // Optionally park on a Sway headless output when supported so the window is unoccluded.
        // Journal the original window state BEFORE moving it, refresh `origin` after move, and
        // roll back cleanly on any subsequent setup error.
        let mut headless_output = None;
        let mut saved_frame: Option<SavedWindowFrame> = None;
        if self.compositor == CompositorKind::Sway
            && let Some(con_id) = wm::parse_sway_con_id(wl_id)
            && let Ok(out_name) = wm::sway_create_headless_output(1920, 1080).await
        {
            let sf = SavedWindowFrame {
                native_wid: con_id as u64,
                pid: matched.as_ref().map_or(0, |w| w.pid),
                x: initial_bounds.map_or(0.0, |b| b.x),
                y: initial_bounds.map_or(0.0, |b| b.y),
                width: initial_bounds.map_or(1280.0, |b| b.width),
                height: initial_bounds.map_or(720.0, |b| b.height),
                display_id: 0,
                was_minimized: matched.as_ref().is_some_and(|w| w.minimized),
                vdd_activated: false,
            };
            let _ = self.journal.upsert(sf.clone());
            if wm::sway_move_to_output(wl_id, &out_name).await.is_ok() {
                headless_output = Some(out_name);
                saved_frame = Some(sf);
                // Refresh window origin now that Sway placed the window on HEADLESS-*.
                if let Ok(Some(moved_bounds)) = wm::sway_get_window_bounds(wl_id).await {
                    origin = (moved_bounds.x, moved_bounds.y);
                }
            } else {
                let _ = self.journal.remove(sf.native_wid, sf.pid);
                wm::sway_destroy_headless_output(&out_name).await;
            }
        }
        let virtual_display = headless_output.is_some();

        let target_id_owned = wl_id.to_owned();
        let title_for_cap = Some(title.clone());
        let fps = config.fps.clamp(1, 120);
        let cap_res = tokio::task::spawn_blocking(move || {
            WlrCapture::start(target_id_owned, title_for_cap, fps)
        })
        .await
        .map_err(|e| HostError::Other(format!("wlr capture join: {e}")))
        .and_then(|r| r);
        let (cap, cap_w, cap_h) = match cap_res {
            Ok(v) => v,
            Err(e) => {
                self.cleanup_sway_parking(headless_output, saved_frame)
                    .await;
                return Err(e);
            }
        };

        let vinput = if self.wlr_support.can_direct_input() {
            tokio::task::spawn_blocking(WlrVirtualInput::connect)
                .await
                .ok()
                .and_then(Result::ok)
        } else {
            None
        };
        let take_control = vinput.is_some();
        let input_backend = match vinput {
            Some(vi) => WaylandInputBackend::Wlr(Arc::new(Mutex::new(vi))),
            None => WaylandInputBackend::None,
        };

        let control = StreamControlState::new(&config);
        let initial_bitrate = control
            .bitrate_bps
            .load(std::sync::atomic::Ordering::Relaxed);
        let mut encoder = match LinuxEncoder::new(&config, initial_bitrate) {
            Ok(enc) => enc,
            Err(e) => {
                drop(cap);
                self.cleanup_sway_parking(headless_output, saved_frame)
                    .await;
                return Err(e);
            }
        };
        let codec = encoder.codec();
        let capabilities =
            self.build_capabilities(encoder.backend(), virtual_display, take_control, true);
        let (width_px, height_px) = scaled_even_dimensions(cap_w, cap_h, config.max_edge);
        let logical_w = f64::from(cap_w) / f64::from(scale.max(1.0));
        let logical_h = f64::from(cap_h) / f64::from(scale.max(1.0));

        let stream_id = format!("wl-{wl_id}-{}", hex::encode(rand::random::<[u8; 6]>()));
        let (tx, rx) = mpsc::channel(stream_channel_capacity());

        let worker_tx = tx.clone();
        let worker_ctrl = Arc::clone(&control);
        let worker_title = title.clone();
        let mut worker_caps = capabilities;
        let worker_streams = Arc::clone(&self.streams);
        let worker_sid = stream_id.clone();
        let degraded = !virtual_display;

        let worker = match thread::Builder::new()
            .name(format!("winstream-wlr-enc-{wl_id}"))
            .spawn(move || {
                let mut cap = cap;
                let mut emitter = FrameEmitter::new(
                    worker_tx,
                    Arc::clone(&worker_ctrl),
                    scale,
                    degraded,
                    ControlMode::Hid,
                );
                let mut sent_geom = false;
                while !worker_ctrl.is_stopped() {
                    match cap.frames_rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(raw) => {
                            let prev_backend = encoder.backend();
                            match encoder.encode(&raw, &worker_ctrl) {
                                Ok(Some(pkt)) => {
                                    let backend_changed = encoder.backend() != prev_backend;
                                    if backend_changed {
                                        worker_caps.encoder = encoder.backend();
                                        if let Ok(mut map) = worker_streams.lock()
                                            && let Some(s) = map.get_mut(&worker_sid)
                                        {
                                            s.capabilities.encoder = encoder.backend();
                                        }
                                    }
                                    let lw = f64::from(raw.width) / f64::from(scale.max(1.0));
                                    let lh = f64::from(raw.height) / f64::from(scale.max(1.0));
                                    if !emitter.emit_packet(pkt, lw, lh) {
                                        break;
                                    }
                                    if !sent_geom || backend_changed {
                                        sent_geom = true;
                                        let geom = GeometryPayload {
                                            logical_w: lw,
                                            logical_h: lh,
                                            window_x: origin.0,
                                            window_y: origin.1,
                                            scale,
                                            clamped: false,
                                            title: worker_title.clone(),
                                            focused: true,
                                            control_mode: ControlMode::Hid,
                                            degraded_inplace: degraded,
                                            capabilities: worker_caps,
                                        };
                                        if let Ok(gf) = Frame::geometry(&geom) {
                                            let _ = emitter.emit_control_frame(gf);
                                        }
                                    }
                                }
                                Ok(None) => {}
                                Err(e) => {
                                    tracing::warn!(error = %e, "wlr frame encode failed");
                                }
                            }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            if let Ok(closed) = Frame::closed(REASON_WINDOW_CLOSED) {
                                let _ = emitter.emit_control_frame(closed);
                            }
                            break;
                        }
                    }
                }
                cap.stop();
            }) {
            Ok(h) => h,
            Err(e) => {
                self.cleanup_sway_parking(headless_output, saved_frame)
                    .await;
                return Err(HostError::Other(format!("spawn wlr encoder thread: {e}")));
            }
        };

        let resolved_wid = WindowId::Wayland(wl_id.to_owned());
        if let Ok(mut map) = self.streams.lock() {
            map.insert(
                stream_id.clone(),
                ActiveWaylandStream {
                    window_id: resolved_wid.clone(),
                    title: title.clone(),
                    logical_w,
                    logical_h,
                    window_origin: origin,
                    scale,
                    control,
                    tx,
                    capabilities,
                    degraded_inplace: degraded,
                    input: input_backend,
                    portal_session: None,
                    headless_output,
                    saved_frame,
                    worker: Some(worker),
                },
            );
        }

        Ok(OpenedStream {
            meta: StreamMeta {
                stream_id,
                window_id: resolved_wid,
                codec,
                width_px,
                height_px,
                logical_w,
                logical_h,
                scale,
                title,
                app,
                control_mode: ControlMode::Hid,
                degraded_inplace: degraded,
                capabilities,
            },
            frames: rx,
        })
    }

    async fn open_portal_stream(
        &self,
        requested: &WindowId,
        config: StreamConfig,
    ) -> Result<OpenedStream, HostError> {
        let token_key = requested.to_string();
        let source_types = if requested.is_display() {
            SOURCE_TYPE_MONITOR
        } else if self.compositor == CompositorKind::KdeKwin {
            SOURCE_TYPE_WINDOW | SOURCE_TYPE_VIRTUAL
        } else {
            SOURCE_TYPE_WINDOW
        };

        let mut session =
            PortalSession::open(&self.token_store, &token_key, source_types, "").await?;
        let Some(stream_info) = session.streams.first().cloned() else {
            session.close().await;
            return Err(HostError::Unavailable(
                "portal returned no PipeWire stream".to_owned(),
            ));
        };
        let pw_fd = session.pipewire_fd.take();
        let eis_fd = session.eis_fd.take();
        let is_virtual = session.is_virtual;
        let session = Arc::new(session);

        let ctx = PortalOpenContext {
            session: Arc::clone(&session),
            stream_info,
            pw_fd,
            eis_fd,
            is_virtual,
        };
        let res = self.open_portal_stream_inner(requested, config, ctx).await;
        if res.is_err() {
            session.close().await;
        }
        res
    }

    async fn open_portal_stream_inner(
        &self,
        requested: &WindowId,
        config: StreamConfig,
        ctx: PortalOpenContext,
    ) -> Result<OpenedStream, HostError> {
        let PortalOpenContext {
            session,
            stream_info,
            pw_fd,
            eis_fd,
            is_virtual,
        } = ctx;

        // Bind EIS input via `reis` over `ConnectToEIS` FD, falling back to D-Bus RemoteDesktop notify.
        let mapping_id = stream_info.mapping_id.clone();
        let mut eis_scale: Option<f32> = None;
        let input_backend = match eis_fd {
            Some(fd) => {
                match tokio::task::spawn_blocking(move || EisInputClient::connect(fd, mapping_id))
                    .await
                {
                    Ok(Ok(eis_client)) => {
                        eis_scale = eis_client.region_scale();
                        WaylandInputBackend::Eis(Arc::new(Mutex::new(eis_client)))
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(error = %e, "reis ConnectToEIS handshake failed; using D-Bus notify fallback");
                        WaylandInputBackend::PortalDbus {
                            session: Arc::clone(&session),
                            node_id: stream_info.node_id,
                            xkb_map: Arc::clone(&self.xkb_map),
                        }
                    }
                    Err(_) => WaylandInputBackend::PortalDbus {
                        session: Arc::clone(&session),
                        node_id: stream_info.node_id,
                        xkb_map: Arc::clone(&self.xkb_map),
                    },
                }
            }
            None => WaylandInputBackend::PortalDbus {
                session: Arc::clone(&session),
                node_id: stream_info.node_id,
                xkb_map: Arc::clone(&self.xkb_map),
            },
        };

        let resolved_id_suffix = stream_info
            .id
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("pw-{}", stream_info.node_id));
        let safe_suffix: String = resolved_id_suffix
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let is_display = requested.is_display();
        let resolved_wid = match requested {
            WindowId::Wayland(existing) => WindowId::Wayland(existing.clone()),
            WindowId::Display(key) => WindowId::Display(key.clone()),
            _ => WindowId::Wayland(safe_suffix),
        };

        // On KWin portal streams, only advertise `resize = true` when a real KWin window ID is known.
        let can_resize_window = if is_display {
            false
        } else {
            match (&self.compositor, &resolved_wid) {
                (CompositorKind::KdeKwin, WindowId::Wayland(id)) => wm::is_real_kwin_window_id(id),
                (CompositorKind::KdeKwin, _) => false,
                _ => true,
            }
        };

        let portal_logical_size = stream_info
            .size
            .map(|(w, h)| (f64::from(w.max(2)), f64::from(h.max(2))));
        let (init_logical_w, init_logical_h) = portal_logical_size.unwrap_or((1280.0, 720.0));
        let init_scale = eis_scale
            .filter(|&s| s.is_finite() && s >= 1.0)
            .unwrap_or(1.0);
        let init_phys_w = (init_logical_w * f64::from(init_scale)).round().max(2.0) as u32;
        let init_phys_h = (init_logical_h * f64::from(init_scale)).round().max(2.0) as u32;
        let origin = stream_info
            .position
            .map_or((0.0, 0.0), |(x, y)| (f64::from(x), f64::from(y)));
        let (negotiated_codec, negotiated_backend) = negotiate_linux_encoder(&config);
        let (width_px, height_px) =
            scaled_even_dimensions(init_phys_w, init_phys_h, config.max_edge);
        let stream_id = format!(
            "wl-pw-{}-{}",
            stream_info.node_id,
            hex::encode(rand::random::<[u8; 6]>())
        );

        let degraded_inplace = if is_display { false } else { !is_virtual };
        let title = if is_display {
            "Desktop".to_owned()
        } else {
            format!("Wayland Window ({})", stream_info.node_id)
        };
        let app = if is_display {
            "Desktop".to_owned()
        } else {
            "Wayland".to_owned()
        };

        // Fast zero-copy DMA-BUF path when `linux-gst` feature + `pipewiresrc` + VA-API/NVENC are available.
        // Wait for the pipeline to actually reach `Playing` before returning; on any startup error,
        // tear it down and fall back to PipeWireCapture + LinuxEncoder using the preserved `pw_fd`.
        #[cfg(feature = "linux-gst")]
        if matches!(
            negotiated_backend,
            EncoderBackend::Vaapi | EncoderBackend::Nvenc
        ) && crate::linux::encoder::gst_hw::has_pipewiresrc()
            && let Some((hw_backend, factory)) =
                crate::linux::encoder::gst_hw::probe_hw_encoder(negotiated_codec)
        {
            let cloned_fd = match &pw_fd {
                Some(fd) => fd.try_clone().ok().map(Some),
                None => Some(None),
            };
            if let Some(hw_pw_fd) = cloned_fd {
                let hw_control = StreamControlState::new(&config);
                let (hw_tx, hw_rx) = mpsc::channel(stream_channel_capacity());
                let capabilities =
                    self.build_capabilities(hw_backend, is_virtual, true, can_resize_window);
                let worker_tx = hw_tx.clone();
                let worker_ctrl = Arc::clone(&hw_control);
                let worker_title = title.clone();
                let node_id = stream_info.node_id;
                let (startup_tx, startup_rx) = std::sync::mpsc::channel::<Result<(), HostError>>();

                if let Ok(worker) = thread::Builder::new()
                    .name(format!("winstream-gst-pw-{node_id}"))
                    .spawn(move || {
                        let emitter = FrameEmitter::new(
                            worker_tx,
                            Arc::clone(&worker_ctrl),
                            init_scale,
                            degraded_inplace,
                            ControlMode::Hid,
                        );
                        if let Err(e) = crate::linux::encoder::gst_hw::run_pipewire_hw_pipeline(
                            crate::linux::encoder::gst_hw::PipeWireHwConfig {
                                pw_fd: hw_pw_fd,
                                node_id,
                                codec: negotiated_codec,
                                factory,
                                initial_w: width_px,
                                initial_h: height_px,
                                portal_logical_size,
                                known_scale: eis_scale,
                                window_origin: origin,
                                title: worker_title,
                                degraded_inplace,
                                capabilities,
                            },
                            worker_ctrl,
                            emitter,
                            startup_tx,
                        ) {
                            tracing::warn!(error = %e, "GStreamer pipewiresrc HW pipeline ended");
                        }
                    })
                {
                    let started = tokio::task::spawn_blocking(move || {
                        startup_rx.recv_timeout(Duration::from_secs(4))
                    })
                    .await;
                    if matches!(started, Ok(Ok(Ok(())))) {
                        if let Ok(mut map) = self.streams.lock() {
                            map.insert(
                                stream_id.clone(),
                                ActiveWaylandStream {
                                    window_id: resolved_wid.clone(),
                                    title: title.clone(),
                                    logical_w: init_logical_w,
                                    logical_h: init_logical_h,
                                    window_origin: origin,
                                    scale: init_scale,
                                    control: hw_control,
                                    tx: hw_tx,
                                    capabilities,
                                    degraded_inplace,
                                    input: input_backend,
                                    portal_session: Some(session),
                                    headless_output: None,
                                    saved_frame: None,
                                    worker: Some(worker),
                                },
                            );
                        }

                        return Ok(OpenedStream {
                            meta: StreamMeta {
                                stream_id,
                                window_id: resolved_wid,
                                codec: negotiated_codec,
                                width_px,
                                height_px,
                                logical_w: init_logical_w,
                                logical_h: init_logical_h,
                                scale: init_scale,
                                title,
                                app,
                                control_mode: ControlMode::Hid,
                                degraded_inplace,
                                capabilities,
                            },
                            frames: hw_rx,
                        });
                    }
                    tracing::warn!(
                        factory,
                        "GStreamer pipewiresrc HW pipeline did not reach Playing; falling back to PipeWireCapture + LinuxEncoder"
                    );
                    hw_control.signal_stop();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = worker.join();
                    })
                    .await;
                }
            }
        }

        // Standard PipeWire capture thread -> LinuxEncoder (GStreamer appsrc HW / openh264 / JPEG).
        let _ = (negotiated_codec, negotiated_backend);
        let control = StreamControlState::new(&config);
        let initial_bitrate = control
            .bitrate_bps
            .load(std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(stream_channel_capacity());
        let mut encoder = LinuxEncoder::new(&config, initial_bitrate)?;
        let codec = encoder.codec();
        let capabilities =
            self.build_capabilities(encoder.backend(), is_virtual, true, can_resize_window);
        let node_id = stream_info.node_id;
        let fps = config.fps.clamp(1, 120);

        let pw_cap = PipeWireCapture::start(pw_fd, node_id, fps)?;

        let worker_tx = tx.clone();
        let worker_ctrl = Arc::clone(&control);
        let worker_title = title.clone();
        let mut worker_caps = capabilities;
        let worker_streams = Arc::clone(&self.streams);
        let worker_sid = stream_id.clone();

        let worker = thread::Builder::new()
            .name(format!("winstream-pw-enc-{node_id}"))
            .spawn(move || {
                let mut pw_cap = pw_cap;
                let mut emitter = FrameEmitter::new(
                    worker_tx,
                    Arc::clone(&worker_ctrl),
                    init_scale,
                    degraded_inplace,
                    ControlMode::Hid,
                );
                let mut sent_geom = false;
                let mut last_dims = (0u32, 0u32);
                let mut sticky_scale = eis_scale.filter(|&s| s.is_finite() && s > 1.0);
                while !worker_ctrl.is_stopped() {
                    match pw_cap.frames_rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(raw) => {
                            let prev_backend = encoder.backend();
                            let dims = (raw.width, raw.height);
                            let dims_changed = dims != last_dims;
                            last_dims = dims;
                            let (lw, lh, eff_scale) = compute_logical_and_scale(
                                raw.width,
                                raw.height,
                                portal_logical_size,
                                sticky_scale,
                            );
                            if sticky_scale.is_none() && eff_scale > 1.0 {
                                sticky_scale = Some(eff_scale);
                            }
                            emitter.set_flags_state(eff_scale, degraded_inplace, ControlMode::Hid);
                            match encoder.encode(&raw, &worker_ctrl) {
                                Ok(Some(pkt)) => {
                                    let backend_changed = encoder.backend() != prev_backend;
                                    if backend_changed || dims_changed {
                                        worker_caps.encoder = encoder.backend();
                                        if let Ok(mut map) = worker_streams.lock()
                                            && let Some(s) = map.get_mut(&worker_sid)
                                        {
                                            s.capabilities.encoder = encoder.backend();
                                            s.logical_w = lw;
                                            s.logical_h = lh;
                                            s.scale = eff_scale;
                                        }
                                    }
                                    if !emitter.emit_packet(pkt, lw, lh) {
                                        break;
                                    }
                                    if !sent_geom || backend_changed || dims_changed {
                                        sent_geom = true;
                                        let geom = GeometryPayload {
                                            logical_w: lw,
                                            logical_h: lh,
                                            window_x: origin.0,
                                            window_y: origin.1,
                                            scale: eff_scale,
                                            clamped: false,
                                            title: worker_title.clone(),
                                            focused: true,
                                            control_mode: ControlMode::Hid,
                                            degraded_inplace,
                                            capabilities: worker_caps,
                                        };
                                        if let Ok(gf) = Frame::geometry(&geom) {
                                            let _ = emitter.emit_control_frame(gf);
                                        }
                                    }
                                }
                                Ok(None) => {}
                                Err(e) => {
                                    tracing::warn!(error = %e, "PipeWire frame encode failed");
                                }
                            }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            if let Ok(closed) = Frame::closed(REASON_WINDOW_CLOSED) {
                                let _ = emitter.emit_control_frame(closed);
                            }
                            break;
                        }
                    }
                }
                pw_cap.stop();
            })
            .map_err(|e| HostError::Other(format!("spawn PipeWire encoder thread: {e}")))?;

        if let Ok(mut map) = self.streams.lock() {
            map.insert(
                stream_id.clone(),
                ActiveWaylandStream {
                    window_id: resolved_wid.clone(),
                    title: title.clone(),
                    logical_w: init_logical_w,
                    logical_h: init_logical_h,
                    window_origin: origin,
                    scale: init_scale,
                    control,
                    tx,
                    capabilities,
                    degraded_inplace,
                    input: input_backend,
                    portal_session: Some(session),
                    headless_output: None,
                    saved_frame: None,
                    worker: Some(worker),
                },
            );
        }

        Ok(OpenedStream {
            meta: StreamMeta {
                stream_id,
                window_id: resolved_wid,
                codec,
                width_px,
                height_px,
                logical_w: init_logical_w,
                logical_h: init_logical_h,
                scale: init_scale,
                title,
                app,
                control_mode: ControlMode::Hid,
                degraded_inplace,
                capabilities,
            },
            frames: rx,
        })
    }
}

#[async_trait]
impl Host for WaylandHost {
    fn driver_host(&self) -> DriverHostKind {
        DriverHostKind::Engine
    }

    fn platform(&self) -> HostPlatform {
        HostPlatform::LinuxWayland
    }

    async fn list_windows(&self, app_filter: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
        match self.compositor {
            CompositorKind::Sway => wm::sway_list_windows(app_filter).await,
            CompositorKind::Hyprland => wm::hyprland_list_windows(app_filter).await,
            _ if self.wlr_support.has_toplevel_list => {
                let filter = app_filter.map(str::to_owned);
                tokio::task::spawn_blocking(move || wlr::list_toplevels(filter.as_deref()))
                    .await
                    .map_err(|e| HostError::Other(format!("wlr list_toplevels join: {e}")))?
            }
            // Stock GNOME / KWin without toplevel-list returns [] so the UI offers "Pick a window..." (`wl-pick`).
            _ => Ok(Vec::new()),
        }
    }

    async fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, HostError> {
        Ok(vec![DisplayDescriptor {
            id: "display-1".to_owned(),
            index: 1,
            native_id: 1,
            name: "Desktop (Wayland)".to_owned(),
            main: true,
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
            scale: 1.0,
        }])
    }

    async fn capture_permission(&self, _prompt: bool) -> Result<CapturePermissionState, HostError> {
        Ok(CapturePermissionState {
            capture_granted: true,
            input_granted: true,
            reason: None,
        })
    }

    async fn open_stream(
        &self,
        window_id: &WindowId,
        config: StreamConfig,
    ) -> Result<OpenedStream, HostError> {
        match window_id {
            WindowId::Wayland(id) if self.wlr_support.can_direct_capture() => {
                match self.open_wlr_direct_stream(id, config.clone()).await {
                    Ok(stream) => Ok(stream),
                    Err(e) => {
                        tracing::info!(
                            error = %e,
                            "direct wlroots capture unavailable for wl-{id}; falling back to xdg-desktop-portal"
                        );
                        self.open_portal_stream(window_id, config).await
                    }
                }
            }
            WindowId::Wayland(_) | WindowId::WaylandPick | WindowId::Display(_) => {
                self.open_portal_stream(window_id, config).await
            }
            other => Err(HostError::WindowNotFound(format!(
                "Wayland host expects wl-<id>, wl-pick, or display-<id>, got {other}"
            ))),
        }
    }

    async fn close_stream(&self, stream_id: &str) -> Result<(), HostError> {
        let entry = self
            .streams
            .lock()
            .ok()
            .and_then(|mut m| m.remove(stream_id));
        let Some(mut active) = entry else {
            return Ok(());
        };
        active.control.signal_stop();
        if let Some(h) = active.worker.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = h.join();
            })
            .await;
        }
        if let Some(session) = active.portal_session.take() {
            session.close().await;
        }
        self.cleanup_sway_parking(active.headless_output.take(), active.saved_frame.take())
            .await;
        Ok(())
    }

    async fn send_input(
        &self,
        window_id: &WindowId,
        event: WindowInputEvent,
    ) -> Result<WindowInputReply, HostError> {
        check_input_allowed(&event, HostPlatform::LinuxWayland)?;

        enum DispatchTarget {
            Eis(Arc<Mutex<EisInputClient>>),
            Wlr(Arc<Mutex<WlrVirtualInput>>, (f64, f64), (u32, u32)),
            PortalDbus(Arc<PortalSession>, u32, Arc<XkbReverseMap>),
            None,
        }

        let target = self
            .streams
            .lock()
            .ok()
            .and_then(|map| {
                let s = map.values().find(|s| &s.window_id == window_id)?;
                Some(match &s.input {
                    WaylandInputBackend::Eis(c) => DispatchTarget::Eis(Arc::clone(c)),
                    WaylandInputBackend::Wlr(c) => DispatchTarget::Wlr(
                        Arc::clone(c),
                        s.window_origin,
                        (
                            ((s.window_origin.0.max(0.0) + s.logical_w).round().max(1.0) as u32),
                            ((s.window_origin.1.max(0.0) + s.logical_h).round().max(1.0) as u32),
                        ),
                    ),
                    WaylandInputBackend::PortalDbus {
                        session,
                        node_id,
                        xkb_map,
                    } => DispatchTarget::PortalDbus(
                        Arc::clone(session),
                        *node_id,
                        Arc::clone(xkb_map),
                    ),
                    WaylandInputBackend::None => DispatchTarget::None,
                })
            })
            .ok_or_else(|| {
                HostError::StreamNotFound(format!("no active stream for {window_id}"))
            })?;

        match target {
            DispatchTarget::Eis(client) => tokio::task::spawn_blocking(move || {
                let guard = client
                    .lock()
                    .map_err(|_| HostError::Other("EIS lock poisoned".to_owned()))?;
                guard.send_input(event)
            })
            .await
            .map_err(|e| HostError::Other(format!("EIS send_input join: {e}")))?,
            DispatchTarget::Wlr(client, origin, extent) => tokio::task::spawn_blocking(move || {
                let guard = client
                    .lock()
                    .map_err(|_| HostError::Other("wlr input lock poisoned".to_owned()))?;
                guard.send_input(event, origin, extent)
            })
            .await
            .map_err(|e| HostError::Other(format!("wlr send_input join: {e}")))?,
            DispatchTarget::PortalDbus(session, node_id, xkb_map) => {
                dispatch_portal_dbus_input(&session, node_id, &xkb_map, event).await
            }
            DispatchTarget::None => Err(HostError::Unavailable(
                "no Wayland input backend (EIS / RemoteDesktop / wlroots virtual input) available"
                    .to_owned(),
            )),
        }
    }

    async fn resize_window(
        &self,
        window_id: &WindowId,
        width: f64,
        height: f64,
    ) -> Result<WindowResizeResult, HostError> {
        let comp_caps = self.compositor.caps();
        let stream_id = self.find_stream_for_window(window_id);

        let stream_snapshot = stream_id.as_deref().and_then(|sid| {
            self.streams.lock().ok().and_then(|m| {
                m.get(sid)
                    .map(|s| (s.logical_w, s.logical_h, s.capabilities.resize))
            })
        });

        let wl_id = match window_id {
            WindowId::Wayland(id) => id.as_str(),
            WindowId::WaylandPick | WindowId::Display(_) => {
                let (actual_w, actual_h) = stream_snapshot
                    .map(|(w, h, _)| (w, h))
                    .unwrap_or((width, height));
                return Ok(WindowResizeResult {
                    requested_w: width,
                    requested_h: height,
                    actual_w,
                    actual_h,
                    clamped: true,
                });
            }
            other => {
                return Err(HostError::WindowNotFound(format!(
                    "expected Wayland window id, got {other}"
                )));
            }
        };

        let can_resize = stream_snapshot.map(|(_, _, r)| r).unwrap_or_else(|| {
            comp_caps.resize
                && (self.compositor != CompositorKind::KdeKwin || wm::is_real_kwin_window_id(wl_id))
        });

        // §3.2: When `capabilities.resize == false` (e.g. stock GNOME Wayland or KWin portal
        // stream without a real KWin window ID), return clamped actual size without erroring.
        if !can_resize {
            let (actual_w, actual_h) = stream_snapshot
                .map(|(w, h, _)| (w, h))
                .unwrap_or((width, height));
            return Ok(WindowResizeResult {
                requested_w: width,
                requested_h: height,
                actual_w,
                actual_h,
                clamped: true,
            });
        }

        let result = match self.compositor {
            CompositorKind::Sway => {
                let r = wm::sway_resize_window(wl_id, width, height).await?;
                if let Some(ref sid) = stream_id
                    && let Ok(Some(b)) = wm::sway_get_window_bounds(wl_id).await
                    && let Ok(mut map) = self.streams.lock()
                    && let Some(s) = map.get_mut(sid)
                {
                    s.window_origin = (b.x, b.y);
                }
                r
            }
            CompositorKind::Hyprland => wm::hyprland_resize_window(wl_id, width, height).await?,
            CompositorKind::KdeKwin => wm::kwin_resize_window(wl_id, width, height).await?,
            _ => WindowResizeResult {
                requested_w: width,
                requested_h: height,
                actual_w: width,
                actual_h: height,
                clamped: true,
            },
        };

        let _ = self.request_idr(window_id).await;
        if let Some(sid) = stream_id {
            self.emit_geometry(&sid, result.actual_w, result.actual_h, result.clamped);
        }
        Ok(result)
    }

    async fn focus_window(&self, window_id: &WindowId, pop_out: bool) -> Result<(), HostError> {
        let WindowId::Wayland(wl_id) = window_id else {
            return Ok(());
        };
        match self.compositor {
            CompositorKind::Sway => {
                wm::sway_focus_window(wl_id, pop_out).await?;
                if pop_out
                    && let Some(sid) = self.find_stream_for_window(window_id)
                    && let Ok(Some(b)) = wm::sway_get_window_bounds(wl_id).await
                    && let Ok(mut map) = self.streams.lock()
                    && let Some(s) = map.get_mut(&sid)
                {
                    s.window_origin = (b.x, b.y);
                }
                Ok(())
            }
            CompositorKind::Hyprland => wm::hyprland_focus_window(wl_id).await,
            CompositorKind::KdeKwin if wm::is_real_kwin_window_id(wl_id) => {
                wm::kwin_focus_window(wl_id).await
            }
            _ => Ok(()),
        }
    }

    async fn set_control_mode(
        &self,
        window_id: &WindowId,
        mode: ControlMode,
    ) -> Result<ControlModeReply, HostError> {
        let (caps, degraded) = self
            .streams
            .lock()
            .ok()
            .and_then(|m| {
                m.values()
                    .find(|s| &s.window_id == window_id)
                    .map(|s| (s.capabilities, s.degraded_inplace))
            })
            .unwrap_or_else(|| {
                let backend = negotiate_linux_encoder(&StreamConfig {
                    codecs: vec![crate::frame::CodecKind::Avc1, crate::frame::CodecKind::Jpeg],
                    prefer_hevc: false,
                    allow_hevc: false,
                    max_edge: 1440,
                    fps: 30,
                    scale: 1,
                })
                .1;
                let can_resize = match (&self.compositor, window_id) {
                    (CompositorKind::KdeKwin, WindowId::Wayland(id)) => {
                        wm::is_real_kwin_window_id(id)
                    }
                    (CompositorKind::KdeKwin, _) => false,
                    _ => true,
                };
                (
                    self.build_capabilities(backend, false, true, can_resize),
                    true,
                )
            });

        let effective = caps.clamp_control_mode(mode);
        Ok(ControlModeReply {
            mode: effective,
            degraded_inplace: degraded,
            capabilities: caps,
        })
    }

    async fn request_idr(&self, window_id: &WindowId) -> Result<(), HostError> {
        if let Ok(map) = self.streams.lock() {
            for s in map.values().filter(|s| &s.window_id == window_id) {
                s.control.request_idr();
            }
        }
        Ok(())
    }

    async fn update_quality(
        &self,
        window_id: &WindowId,
        quality: QualityUpdate,
    ) -> Result<(), HostError> {
        if let Ok(map) = self.streams.lock() {
            for s in map.values().filter(|s| &s.window_id == window_id) {
                if let Some(edge) = quality.max_edge {
                    s.control
                        .max_edge
                        .store(edge.max(160), std::sync::atomic::Ordering::Relaxed);
                    s.control.request_idr();
                }
                if let Some(fps) = quality.fps {
                    s.control
                        .fps
                        .store(fps.clamp(1, 120), std::sync::atomic::Ordering::Relaxed);
                }
                if let Some(factor) = quality.bitrate_factor {
                    s.control.apply_bitrate_factor(factor);
                }
            }
        }
        Ok(())
    }

    async fn restore_orphaned(&self, entries: &[SavedWindowFrame]) -> Result<(), HostError> {
        if self.compositor == CompositorKind::Sway && !entries.is_empty() {
            for entry in entries {
                let _ = wm::sway_restore_window(entry.native_wid as i64, entry.width, entry.height)
                    .await;
            }
            wm::sway_unplug_empty_headless_outputs().await;
        }
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), HostError> {
        let active: Vec<ActiveWaylandStream> = self
            .streams
            .lock()
            .map(|mut m| m.drain().map(|(_, v)| v).collect())
            .unwrap_or_default();

        for mut s in active {
            s.control.signal_stop();
            if let Some(h) = s.worker.take() {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = h.join();
                })
                .await;
            }
            if let Some(session) = s.portal_session.take() {
                session.close().await;
            }
            self.cleanup_sway_parking(s.headless_output.take(), s.saved_frame.take())
                .await;
        }
        let _ = self.journal.clear();
        Ok(())
    }
}

async fn dispatch_portal_dbus_input(
    session: &PortalSession,
    node_id: u32,
    xkb_map: &XkbReverseMap,
    event: WindowInputEvent,
) -> Result<WindowInputReply, HostError> {
    match event {
        WindowInputEvent::Move { x, y } => {
            session
                .notify_pointer_motion_absolute(node_id, x, y)
                .await?;
        }
        WindowInputEvent::MouseDown { x, y, button, .. } => {
            session
                .notify_pointer_motion_absolute(node_id, x, y)
                .await?;
            session.notify_pointer_button(button, true).await?;
        }
        WindowInputEvent::MouseUp { x, y, button, .. } => {
            session
                .notify_pointer_motion_absolute(node_id, x, y)
                .await?;
            session.notify_pointer_button(button, false).await?;
        }
        WindowInputEvent::Scroll { x, y, dx, dy, .. } => {
            session
                .notify_pointer_motion_absolute(node_id, x, y)
                .await?;
            session.notify_pointer_axis(dx, dy).await?;
        }
        WindowInputEvent::KeyDown { dom_code, text, .. } => {
            if let Some(evdev) = dom_code_to_evdev(&dom_code) {
                session.notify_keyboard_keycode(evdev as i32, true).await?;
            } else if let Some(txt) = text {
                for ch in txt.chars() {
                    let sym = xkbcommon::xkb::utf32_to_keysym(ch as u32).raw() as i32;
                    session.notify_keyboard_keysym(sym, true).await?;
                    session.notify_keyboard_keysym(sym, false).await?;
                }
            }
        }
        WindowInputEvent::KeyUp { dom_code, .. } => {
            if let Some(evdev) = dom_code_to_evdev(&dom_code) {
                session.notify_keyboard_keycode(evdev as i32, false).await?;
            }
        }
        WindowInputEvent::TypeText { text } => {
            for ch in text.chars() {
                let sym = xkbcommon::xkb::utf32_to_keysym(ch as u32).raw() as i32;
                session.notify_keyboard_keysym(sym, true).await?;
                session.notify_keyboard_keysym(sym, false).await?;
            }
        }
        WindowInputEvent::Chord { chord } => {
            if let Some((mods, key_tok)) = parse_chord(&chord)
                && let Some((evdev, needs_shift)) = xkb_map.lookup_chord_key(&key_tok)
            {
                let mut eff = mods;
                if needs_shift {
                    eff.shift = true;
                }
                let mod_keys = [
                    (
                        eff.ctrl,
                        crate::linux::x11::input::EVDEV_KEY_LEFTCTRL as i32,
                    ),
                    (eff.alt, crate::linux::x11::input::EVDEV_KEY_LEFTALT as i32),
                    (
                        eff.meta,
                        crate::linux::x11::input::EVDEV_KEY_LEFTMETA as i32,
                    ),
                    (
                        eff.shift,
                        crate::linux::x11::input::EVDEV_KEY_LEFTSHIFT as i32,
                    ),
                ];
                for &(on, code) in &mod_keys {
                    if on {
                        let _ = session.notify_keyboard_keycode(code, true).await;
                    }
                }
                let _ = session.notify_keyboard_keycode(evdev as i32, true).await;
                let _ = session.notify_keyboard_keycode(evdev as i32, false).await;
                for &(on, code) in mod_keys.iter().rev() {
                    if on {
                        let _ = session.notify_keyboard_keycode(code, false).await;
                    }
                }
            }
        }
    }
    Ok(WindowInputReply {
        ok: true,
        occluded_by_self: None,
    })
}
