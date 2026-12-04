//! Linux X11 [`Host`] implementation (`X11Host`, design 240 §2.0, §5).
//!
//! Serves X11 desktops, `Xvfb`, and Debian+XFCE `Xtigervnc :1` sandbox VMs with:
//! - `XComposite` (`NameWindowPixmap`) + `XDamage` + `MIT-SHM` capture
//! - EWMH `_NET_CLIENT_LIST`, `_NET_MOVERESIZE_WINDOW`, `_NET_ACTIVE_WINDOW`, un-minimize, and RandR expand
//! - `XTest` + `xkbcommon` HID input (`capabilities.background_input = false`)
//! - Tiered GStreamer HW (`linux-gst`) → unconditional `openh264` → JPEG encoder
//! - Atomic `<data_dir>/window-pane-restore.json` crash recovery

pub mod capture;
pub mod ewmh;
pub mod input;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::mpsc;
use x11rb::rust_connection::RustConnection;

use crate::frame::{Frame, GeometryPayload, REASON_WINDOW_CLOSED};
use crate::host::{
    ControlMode, ControlModeReply, DriverHostKind, EncoderBackend, Host, HostConfig, HostError,
    HostPlatform, OpenedStream, QualityUpdate, StreamConfig, StreamMeta, WindowCapabilities,
    WindowId, WindowInfo, WindowInputEvent, WindowInputReply, WindowResizeResult,
};
use crate::linux::encoder::{
    FrameEmitter, LinuxEncoder, StreamControlState, negotiate_linux_encoder,
    scaled_even_dimensions, stream_channel_capacity,
};
use crate::linux::x11::capture::{CaptureTick, X11Capturer};
use crate::linux::x11::ewmh::Atoms;
use crate::linux::x11::input::XkbReverseMap;
use crate::restore::{RestoreJournal, SavedWindowFrame};

struct ActiveX11Stream {
    xid: u32,
    pid: u32,
    control: Arc<StreamControlState>,
    tx: mpsc::Sender<Frame>,
    encoder_backend: EncoderBackend,
    worker: Option<JoinHandle<()>>,
}

/// Linux X11 native window streaming [`Host`].
pub struct X11Host {
    conn: Arc<RustConnection>,
    screen_num: usize,
    atoms: Arc<Atoms>,
    xkb_map: Arc<XkbReverseMap>,
    journal: RestoreJournal,
    streams: Arc<Mutex<HashMap<String, ActiveX11Stream>>>,
    saved_frames: Arc<Mutex<HashMap<u32, SavedWindowFrame>>>,
}

impl X11Host {
    /// Connect to the active X11 `DISPLAY`, intern EWMH atoms, and initialize `xkbcommon`.
    pub fn new(config: HostConfig) -> Result<Self, HostError> {
        let (conn, screen_num) = x11rb::connect(None)
            .map_err(|e| HostError::Unavailable(format!("cannot connect to X11 DISPLAY: {e}")))?;
        let atoms = Atoms::new(&conn)
            .map_err(|e| HostError::Other(format!("X11 intern atoms: {e}")))?
            .reply()
            .map_err(|e| HostError::Other(format!("X11 intern atoms reply: {e}")))?;
        let xkb_map = XkbReverseMap::from_default_keymap();
        let journal = RestoreJournal::new(&config.data_dir);

        Ok(Self {
            conn: Arc::new(conn),
            screen_num,
            atoms: Arc::new(atoms),
            xkb_map: Arc::new(xkb_map),
            journal,
            streams: Arc::new(Mutex::new(HashMap::new())),
            saved_frames: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    fn capabilities_for(&self, encoder: EncoderBackend) -> WindowCapabilities {
        WindowCapabilities {
            background_input: false,
            resize: true,
            virtual_display: false,
            take_control: true,
            encoder,
            platform: HostPlatform::LinuxX11,
        }
    }

    fn extract_xid(window_id: &WindowId) -> Result<u32, HostError> {
        match window_id {
            WindowId::X11(xid) => Ok(*xid),
            other => Err(HostError::WindowNotFound(format!(
                "X11 host expects x11-<xid> window id, got {other}"
            ))),
        }
    }

    fn restore_window_if_unused(&self, xid: u32) {
        let still_active = self
            .streams
            .lock()
            .map(|m| m.values().any(|s| s.xid == xid))
            .unwrap_or(false);
        if still_active {
            return;
        }
        let saved = self
            .saved_frames
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&xid));
        if let Some(frame) = saved {
            let _ = ewmh::move_resize_window(
                &*self.conn,
                self.screen_num,
                &self.atoms,
                xid,
                Some(frame.x.round() as i32),
                Some(frame.y.round() as i32),
                frame.width,
                frame.height,
            );
            if frame.was_minimized {
                let _ = ewmh::minimize_window(&*self.conn, self.screen_num, &self.atoms, xid);
            }
            let _ = self.journal.remove(frame.native_wid, frame.pid);
        }
    }

    fn emit_geometry_for(&self, xid: u32, clamped: bool) {
        let Ok(info) = ewmh::get_window_info(&*self.conn, self.screen_num, &self.atoms, xid) else {
            return;
        };
        let bounds = info.bounds.unwrap_or(crate::host::WindowBounds {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        });
        let targets: Vec<(mpsc::Sender<Frame>, EncoderBackend)> = self
            .streams
            .lock()
            .map(|m| {
                m.values()
                    .filter(|s| s.xid == xid)
                    .map(|s| (s.tx.clone(), s.encoder_backend))
                    .collect()
            })
            .unwrap_or_default();

        for (tx, backend) in targets {
            let geom = GeometryPayload {
                logical_w: bounds.width,
                logical_h: bounds.height,
                window_x: bounds.x,
                window_y: bounds.y,
                scale: info.scale,
                clamped,
                title: info.title.clone(),
                focused: info.focused,
                control_mode: ControlMode::Hid,
                degraded_inplace: true,
                capabilities: self.capabilities_for(backend),
            };
            if let Ok(frame) = Frame::geometry(&geom) {
                let _ = tx.try_send(frame);
            }
        }
    }
}

#[async_trait]
impl Host for X11Host {
    fn driver_host(&self) -> DriverHostKind {
        DriverHostKind::Engine
    }

    fn platform(&self) -> HostPlatform {
        HostPlatform::LinuxX11
    }

    async fn list_windows(&self, app_filter: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
        let conn = Arc::clone(&self.conn);
        let screen_num = self.screen_num;
        let atoms = Arc::clone(&self.atoms);
        let filter = app_filter.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            ewmh::list_windows(&*conn, screen_num, &atoms, filter.as_deref())
        })
        .await
        .map_err(|e| HostError::Other(format!("X11 list_windows join: {e}")))?
    }

    async fn open_stream(
        &self,
        window_id: &WindowId,
        config: StreamConfig,
    ) -> Result<OpenedStream, HostError> {
        let xid = Self::extract_xid(window_id)?;
        let conn = Arc::clone(&self.conn);
        let screen_num = self.screen_num;
        let atoms = Arc::clone(&self.atoms);

        let info = tokio::task::spawn_blocking(move || {
            let info = ewmh::get_window_info(&*conn, screen_num, &atoms, xid)?;
            if info.minimized {
                ewmh::unminimize_window(&*conn, screen_num, &atoms, xid)?;
                thread::sleep(Duration::from_millis(40));
            }
            ewmh::get_window_info(&*conn, screen_num, &atoms, xid)
        })
        .await
        .map_err(|e| HostError::Other(format!("X11 open_stream inspect join: {e}")))??;

        let bounds = info.bounds.ok_or_else(|| {
            HostError::WindowNotFound(format!("window x11-{xid} has no geometry"))
        })?;

        // Save pre-stream frame to crash-recovery journal before modifying minimized/geometry state.
        let saved = SavedWindowFrame {
            native_wid: u64::from(xid),
            pid: info.pid,
            x: bounds.x,
            y: bounds.y,
            width: bounds.width,
            height: bounds.height,
            display_id: info.display_id.unwrap_or(0),
            was_minimized: info.minimized,
            vdd_activated: false,
        };
        if let Ok(mut map) = self.saved_frames.lock() {
            map.entry(xid).or_insert_with(|| {
                let _ = self.journal.upsert(saved.clone());
                saved
            });
        }

        let control = StreamControlState::new(&config);
        let initial_bitrate = control.bitrate_bps.load(std::sync::atomic::Ordering::Relaxed);
        let mut encoder = LinuxEncoder::new(&config, initial_bitrate)?;
        let encoder_backend = encoder.backend();
        let codec = encoder.codec();
        let capabilities = self.capabilities_for(encoder_backend);

        let capturer = tokio::task::spawn_blocking(move || X11Capturer::open(xid))
            .await
            .map_err(|e| HostError::Other(format!("X11 capturer open join: {e}")))??;

        let (cap_w, cap_h) = capturer.dimensions();
        let (width_px, height_px) = scaled_even_dimensions(
            cap_w.max(bounds.width.round() as u32),
            cap_h.max(bounds.height.round() as u32),
            config.max_edge,
        );

        let stream_id = format!("x11-{xid}-{}", hex::encode(rand::random::<[u8; 6]>()));
        let (tx, rx) = mpsc::channel(stream_channel_capacity());

        let worker_tx = tx.clone();
        let worker_ctrl = Arc::clone(&control);
        let worker_conn = Arc::clone(&self.conn);
        let worker_atoms = Arc::clone(&self.atoms);
        let worker_screen = self.screen_num;
        let worker_scale = info.scale;
        let worker_caps = capabilities;

        let worker = thread::Builder::new()
            .name(format!("winstream-x11-{xid}"))
            .spawn(move || {
                let mut capturer = capturer;
                let mut emitter = FrameEmitter::new(
                    worker_tx,
                    Arc::clone(&worker_ctrl),
                    worker_scale,
                    true,
                    ControlMode::Hid,
                );
                let start = Instant::now();
                let mut last_frame_at = Instant::now() - Duration::from_secs(1);
                let mut last_dims = (0u32, 0u32);
                let mut first_frame = true;

                while !worker_ctrl.is_stopped() {
                    let fps = worker_ctrl
                        .fps
                        .load(std::sync::atomic::Ordering::Relaxed)
                        .clamp(1, 120);
                    let frame_interval = Duration::from_nanos(1_000_000_000 / u64::from(fps));
                    let tick_start = Instant::now();

                    let force_capture = first_frame
                        || worker_ctrl
                            .force_idr
                            .load(std::sync::atomic::Ordering::Acquire)
                        || last_frame_at.elapsed() >= Duration::from_secs(1);
                    let pts_us = start.elapsed().as_micros() as u64;

                    match capturer.capture(pts_us, force_capture) {
                        CaptureTick::WindowClosed => {
                            if let Ok(closed) = Frame::closed(REASON_WINDOW_CLOSED) {
                                let _ = emitter.emit_control_frame(closed);
                            }
                            break;
                        }
                        CaptureTick::Unchanged => {}
                        CaptureTick::Frame(raw) => {
                            let dims = (raw.width, raw.height);
                            let dims_changed = dims != last_dims;
                            if dims_changed {
                                last_dims = dims;
                                worker_ctrl.request_idr();
                            }

                            match encoder.encode(&raw, &worker_ctrl) {
                                Ok(Some(pkt)) => {
                                    last_frame_at = Instant::now();
                                    if !emitter.emit_packet(pkt, raw.logical_w, raw.logical_h) {
                                        break;
                                    }
                                    if first_frame || dims_changed {
                                        first_frame = false;
                                        if let Ok(wi) = ewmh::get_window_info(
                                            &*worker_conn,
                                            worker_screen,
                                            &worker_atoms,
                                            xid,
                                        ) && let Some(b) = wi.bounds
                                        {
                                            let geom = GeometryPayload {
                                                logical_w: b.width,
                                                logical_h: b.height,
                                                window_x: b.x,
                                                window_y: b.y,
                                                scale: wi.scale,
                                                clamped: false,
                                                title: wi.title,
                                                focused: wi.focused,
                                                control_mode: ControlMode::Hid,
                                                degraded_inplace: true,
                                                capabilities: worker_caps,
                                            };
                                            if let Ok(gf) = Frame::geometry(&geom)
                                                && !emitter.emit_control_frame(gf)
                                            {
                                                break;
                                            }
                                        }
                                    }
                                }
                                Ok(None) => {}
                                Err(e) => {
                                    tracing::warn!(xid, error = %e, "X11 frame encode failed");
                                }
                            }
                        }
                    }

                    let elapsed = tick_start.elapsed();
                    if elapsed < frame_interval {
                        thread::sleep(frame_interval - elapsed);
                    }
                }
            })
            .map_err(|e| HostError::Other(format!("spawn X11 capture thread: {e}")))?;

        if let Ok(mut streams) = self.streams.lock() {
            streams.insert(
                stream_id.clone(),
                ActiveX11Stream {
                    xid,
                    pid: info.pid,
                    control,
                    tx,
                    encoder_backend,
                    worker: Some(worker),
                },
            );
        }

        let meta = StreamMeta {
            stream_id,
            window_id: WindowId::X11(xid),
            codec,
            width_px,
            height_px,
            logical_w: bounds.width,
            logical_h: bounds.height,
            scale: info.scale,
            title: info.title,
            app: info.app,
            control_mode: ControlMode::Hid,
            degraded_inplace: true,
            capabilities,
        };

        Ok(OpenedStream { meta, frames: rx })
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
        let xid = active.xid;
        let _pid = active.pid;
        if let Some(handle) = active.worker.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = handle.join();
            })
            .await;
        }
        self.restore_window_if_unused(xid);
        Ok(())
    }

    async fn send_input(
        &self,
        window_id: &WindowId,
        event: WindowInputEvent,
    ) -> Result<WindowInputReply, HostError> {
        let xid = Self::extract_xid(window_id)?;
        let conn = Arc::clone(&self.conn);
        let screen_num = self.screen_num;
        let atoms = Arc::clone(&self.atoms);
        let xkb_map = Arc::clone(&self.xkb_map);
        tokio::task::spawn_blocking(move || {
            input::dispatch_x11_input(&*conn, screen_num, &atoms, &xkb_map, xid, event)
        })
        .await
        .map_err(|e| HostError::Other(format!("X11 send_input join: {e}")))?
    }

    async fn resize_window(
        &self,
        window_id: &WindowId,
        width: f64,
        height: f64,
    ) -> Result<WindowResizeResult, HostError> {
        let xid = Self::extract_xid(window_id)?;
        let conn = Arc::clone(&self.conn);
        let screen_num = self.screen_num;
        let atoms = Arc::clone(&self.atoms);
        let res = tokio::task::spawn_blocking(move || {
            ewmh::move_resize_window(&*conn, screen_num, &atoms, xid, None, None, width, height)
        })
        .await
        .map_err(|e| HostError::Other(format!("X11 resize_window join: {e}")))??;

        let _ = self.request_idr(window_id).await;
        self.emit_geometry_for(xid, res.clamped);
        Ok(res)
    }

    async fn focus_window(&self, window_id: &WindowId, _pop_out: bool) -> Result<(), HostError> {
        let xid = Self::extract_xid(window_id)?;
        let conn = Arc::clone(&self.conn);
        let screen_num = self.screen_num;
        let atoms = Arc::clone(&self.atoms);
        tokio::task::spawn_blocking(move || ewmh::focus_window(&*conn, screen_num, &atoms, xid))
            .await
            .map_err(|e| HostError::Other(format!("X11 focus_window join: {e}")))?
    }

    async fn set_control_mode(
        &self,
        window_id: &WindowId,
        mode: ControlMode,
    ) -> Result<ControlModeReply, HostError> {
        let xid = Self::extract_xid(window_id)?;
        let backend = self
            .streams
            .lock()
            .ok()
            .and_then(|m| {
                m.values()
                    .find(|s| s.xid == xid)
                    .map(|s| s.encoder_backend)
            })
            .unwrap_or_else(|| {
                negotiate_linux_encoder(&StreamConfig {
                    codecs: vec![crate::frame::CodecKind::Avc1, crate::frame::CodecKind::Jpeg],
                    prefer_hevc: false,
                    allow_hevc: false,
                    max_edge: 1440,
                    fps: 30,
                    scale: 1,
                })
                .1
            });
        let caps = self.capabilities_for(backend);
        let effective = caps.clamp_control_mode(mode);
        self.emit_geometry_for(xid, false);
        Ok(ControlModeReply {
            mode: effective,
            degraded_inplace: true,
            capabilities: caps,
        })
    }

    async fn request_idr(&self, window_id: &WindowId) -> Result<(), HostError> {
        let xid = Self::extract_xid(window_id)?;
        if let Ok(streams) = self.streams.lock() {
            for s in streams.values().filter(|s| s.xid == xid) {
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
        let xid = Self::extract_xid(window_id)?;
        if let Ok(streams) = self.streams.lock() {
            for s in streams.values().filter(|s| s.xid == xid) {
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
        let conn = Arc::clone(&self.conn);
        let screen_num = self.screen_num;
        let atoms = Arc::clone(&self.atoms);
        let entries = entries.to_vec();
        tokio::task::spawn_blocking(move || {
            for entry in entries {
                let Ok(xid) = u32::try_from(entry.native_wid) else {
                    continue;
                };
                if let Ok(info) = ewmh::get_window_info(&*conn, screen_num, &atoms, xid)
                    && (entry.pid == 0 || info.pid == 0 || info.pid == entry.pid)
                {
                    let _ = ewmh::move_resize_window(
                        &*conn,
                        screen_num,
                        &atoms,
                        xid,
                        Some(entry.x.round() as i32),
                        Some(entry.y.round() as i32),
                        entry.width,
                        entry.height,
                    );
                    if entry.was_minimized {
                        let _ = ewmh::minimize_window(&*conn, screen_num, &atoms, xid);
                    }
                }
            }
        })
        .await
        .map_err(|e| HostError::Other(format!("X11 restore_orphaned join: {e}")))?;
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), HostError> {
        let active: Vec<ActiveX11Stream> = self
            .streams
            .lock()
            .map(|mut m| m.drain().map(|(_, v)| v).collect())
            .unwrap_or_default();

        let mut xids = Vec::new();
        for mut s in active {
            s.control.signal_stop();
            xids.push(s.xid);
            if let Some(h) = s.worker.take() {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = h.join();
                })
                .await;
            }
        }
        for xid in xids {
            self.restore_window_if_unused(xid);
        }
        let _ = self.journal.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires an active X11 DISPLAY (Xvfb or Xtigervnc :1)"]
    async fn x11_integration_list_and_capture_under_xvfb() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = X11Host::new(HostConfig::new(dir.path().to_path_buf()))
            .expect("connect to X11 DISPLAY");
        assert_eq!(host.platform(), HostPlatform::LinuxX11);
        let windows = host.list_windows(None).await.expect("list_windows");
        if let Some(first) = windows.first() {
            let cfg = StreamConfig {
                codecs: vec![crate::frame::CodecKind::Avc1, crate::frame::CodecKind::Jpeg],
                prefer_hevc: false,
                allow_hevc: false,
                max_edge: 1440,
                fps: 30,
                scale: 1,
            };
            let mut opened = host
                .open_stream(&first.window_id, cfg)
                .await
                .expect("open_stream");
            assert!(!opened.meta.capabilities.background_input);
            assert!(opened.meta.capabilities.resize);
            let frame = tokio::time::timeout(Duration::from_secs(3), opened.frames.recv())
                .await
                .expect("timeout waiting for frame");
            assert!(frame.is_some());
            host.close_stream(&opened.meta.stream_id)
                .await
                .expect("close_stream");
        }
        host.shutdown().await.expect("shutdown");
    }
}
