//! macOS `screencapturekit 12.0.1` (`SCStream`) capture manager (design 240 §2.1, §5).
//!
//! Uses display+app filtering (`SCContentFilter::create().with_display(..).with_including_applications(..)`)
//! with `source_rect` matched to the window's frame on the virtual display when the window is
//! isolated on our virtual display (capturing native `NSMenu`/popovers/sheets cleanly), and
//! `with_window` (`desktopIndependentWindow`) when degraded to in-place mode or when multiple
//! windows of the same app share the virtual display.
//!
//! Performs zero-copy `CMSampleBuffer::image_buffer_ptr_borrowed()` handoff directly to
//! [`MacEncoder::encode_image_buffer`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use objc2_core_video::CVImageBuffer;
use screencapturekit::cg::CGRect as ScCGRect;
use screencapturekit::cm::{CMSampleBuffer, CMSampleBufferSCExt, CMTime};
use screencapturekit::error::SCError;
use screencapturekit::shareable_content::SCShareableContent;
use screencapturekit::stream::SCStream;
use screencapturekit::stream::configuration::{PixelFormat, SCStreamConfiguration};
use screencapturekit::stream::content_filter::SCContentFilter;
use screencapturekit::stream::delegate_trait::SCStreamDelegateTrait;
use screencapturekit::stream::output_trait::SCStreamOutputTrait;
use screencapturekit::stream::output_type::SCStreamOutputType;

use crate::frame::{CodecKind, Frame, REASON_WINDOW_CLOSED};
use crate::host::{ControlMode, EncoderBackend, HostError, WindowBounds};
use crate::macos::encoder::{EncodeFrameMeta, FrameSink, MacEncoder};

/// Live capture geometry & encoding parameters updated atomically on resize/quality/mode changes.
#[derive(Clone, Copy, Debug)]
pub struct CaptureParams {
    /// Target window logical bounds in global screen coordinates.
    pub bounds: WindowBounds,
    /// When isolated on a virtual display, `(vdisp_origin_x, vdisp_origin_y)`.
    pub vdisp_origin: Option<(f64, f64)>,
    /// Output physical width in pixels (even-aligned).
    pub width_px: u32,
    /// Output physical height in pixels (even-aligned).
    pub height_px: u32,
    /// Backing scale factor (`1.0` or `2.0`).
    pub scale: f32,
    /// Target frame rate (`1..=120`).
    pub fps: u32,
    /// Longest pixel edge cap.
    pub max_edge: u32,
    /// Whether streaming in-place without a virtual display.
    pub degraded_inplace: bool,
    /// Current control mode (`Pid` or `Hid`).
    pub control_mode: ControlMode,
}

impl CaptureParams {
    /// Compute physical output pixel dimensions from logical bounds, backing scale, and `max_edge`.
    #[must_use]
    pub fn compute_pixel_dims(bounds: WindowBounds, scale: f32, max_edge: u32) -> (u32, u32) {
        let mut w = (bounds.width * f64::from(scale)).round().max(2.0);
        let mut h = (bounds.height * f64::from(scale)).round().max(2.0);
        let max_e = f64::from(max_edge.max(64));
        let longest = w.max(h);
        if longest > max_e {
            let ratio = max_e / longest;
            w = (w * ratio).round().max(2.0);
            h = (h * ratio).round().max(2.0);
        }
        let w_u32 = ((w as u32) + 1) & !1;
        let h_u32 = ((h as u32) + 1) & !1;
        (w_u32.max(2), h_u32.max(2))
    }

    fn build_sc_config(&self, use_display_source_rect: bool) -> SCStreamConfiguration {
        let interval = CMTime::new(1, self.fps.clamp(1, 120) as i32);
        let mut cfg = SCStreamConfiguration::new()
            .with_width(self.width_px)
            .with_height(self.height_px)
            .with_pixel_format(PixelFormat::BGRA)
            .with_shows_cursor(self.control_mode == ControlMode::Hid)
            .with_minimum_frame_interval(&interval)
            .with_queue_depth(3);

        if use_display_source_rect
            && let Some((ox, oy)) = self.vdisp_origin
        {
            let local_x = (self.bounds.x - ox).max(0.0);
            let local_y = (self.bounds.y - oy).max(0.0);
            cfg.set_source_rect(ScCGRect::new(
                local_x,
                local_y,
                self.bounds.width.max(2.0),
                self.bounds.height.max(2.0),
            ));
        }
        cfg
    }
}

struct CaptureOutputHandler {
    encoder: Arc<Mutex<MacEncoder>>,
    params: Arc<Mutex<CaptureParams>>,
    started_at: Instant,
}

impl SCStreamOutputTrait for CaptureOutputHandler {
    fn did_output_sample_buffer(&self, sample: CMSampleBuffer, of_type: SCStreamOutputType) {
        if of_type != SCStreamOutputType::Screen {
            return;
        }
        if let Some(status) = sample.frame_status()
            && !status.has_content()
        {
            return;
        }

        // Zero-copy borrowed `CVImageBufferRef` handoff directly to VideoToolbox (§2.1).
        let raw_img = sample.image_buffer_ptr_borrowed();
        if raw_img.is_null() {
            return;
        }

        let params = *self.params.lock().unwrap_or_else(|e| e.into_inner());
        let pts_us = self.started_at.elapsed().as_micros() as u64;
        let meta = EncodeFrameMeta {
            width_px: params.width_px.min(u32::from(u16::MAX)) as u16,
            height_px: params.height_px.min(u32::from(u16::MAX)) as u16,
            logical_w: params
                .bounds
                .width
                .round()
                .clamp(0.0, f64::from(u16::MAX)) as u16,
            logical_h: params
                .bounds
                .height
                .round()
                .clamp(0.0, f64::from(u16::MAX)) as u16,
            scale: params.scale,
            degraded_inplace: params.degraded_inplace,
            control_mode: params.control_mode,
        };

        // SAFETY: `raw_img` is a valid `CVImageBufferRef` borrowed from `sample` for the
        // duration of this callback; `encode_image_buffer` retains it inside VideoToolbox if async.
        let img_ref = unsafe { &*(raw_img.cast::<CVImageBuffer>()) };
        if let Ok(mut enc) = self.encoder.lock()
            && let Err(e) = enc.encode_image_buffer(img_ref, pts_us, meta)
        {
            tracing::debug!(error = %e, "macOS encoder dropped frame");
        }
    }
}

struct CaptureDelegate {
    wid: u32,
    sink: FrameSink,
}

impl SCStreamDelegateTrait for CaptureDelegate {
    fn did_stop_with_error(&self, error: SCError) {
        tracing::warn!(wid = self.wid, error = %error, "SCStream stopped with error");
        if let Ok(frame) = Frame::closed(REASON_WINDOW_CLOSED) {
            (self.sink)(frame);
        }
    }
}

/// Active ScreenCaptureKit `SCStream` feeding a [`MacEncoder`].
pub struct WindowCapture {
    wid: u32,
    stream: SCStream,
    encoder: Arc<Mutex<MacEncoder>>,
    params: Arc<Mutex<CaptureParams>>,
    using_display_filter: AtomicBool,
    stopped: AtomicBool,
}

impl WindowCapture {
    /// Start capturing `wid` (owned by `pid`) and feeding encoded frames into `encoder`.
    ///
    /// When `isolated_vdisplay` is `Some(display_id)`, attempts a display+app content filter
    /// with `source_rect` so menus/popovers within the window's bounds on the virtual display
    /// render seamlessly; otherwise uses `desktopIndependentWindow`.
    pub fn start(
        wid: u32,
        pid: u32,
        isolated_vdisplay: Option<u32>,
        params: CaptureParams,
        encoder: Arc<Mutex<MacEncoder>>,
        sink: FrameSink,
    ) -> Result<Self, HostError> {
        let content = SCShareableContent::get().map_err(|e| {
            let msg = e.to_string();
            if msg.to_ascii_lowercase().contains("permission")
                || msg.to_ascii_lowercase().contains("declined")
                || msg.to_ascii_lowercase().contains("authorized")
            {
                HostError::PermissionDenied(format!(
                    "Screen Recording permission required for ScreenCaptureKit (grant in System Settings → Privacy & Security → Screen & System Audio Recording): {msg}"
                ))
            } else {
                HostError::Other(format!("SCShareableContent::get failed: {msg}"))
            }
        })?;

        let (filter, using_display_filter) =
            build_content_filter(&content, wid, pid, isolated_vdisplay)?;
        let sc_cfg = params.build_sc_config(using_display_filter);

        let delegate = CaptureDelegate {
            wid,
            sink: Arc::clone(&sink),
        };
        let mut stream = SCStream::new_with_delegate(&filter, &sc_cfg, delegate)
            .map_err(|e| HostError::Other(format!("SCStream::new_with_delegate failed: {e}")))?;

        let shared_params = Arc::new(Mutex::new(params));
        let handler = CaptureOutputHandler {
            encoder: Arc::clone(&encoder),
            params: Arc::clone(&shared_params),
            started_at: Instant::now(),
        };
        stream
            .add_output_handler(handler, SCStreamOutputType::Screen)
            .map_err(|e| HostError::Other(format!("SCStream::add_output_handler failed: {e}")))?;

        stream
            .start_capture()
            .map_err(|e| HostError::Other(format!("SCStream::start_capture failed: {e}")))?;

        Ok(Self {
            wid,
            stream,
            encoder,
            params: shared_params,
            using_display_filter: AtomicBool::new(using_display_filter),
            stopped: AtomicBool::new(false),
        })
    }

    /// Start capturing an entire macOS display (`CGDirectDisplayID`) via `SCContentFilter::with_display`
    /// and feeding encoded frames into `encoder`.
    pub fn start_display(
        display_id: u32,
        params: CaptureParams,
        encoder: Arc<Mutex<MacEncoder>>,
        sink: FrameSink,
    ) -> Result<Self, HostError> {
        let content = SCShareableContent::get().map_err(|e| {
            let msg = e.to_string();
            if msg.to_ascii_lowercase().contains("permission")
                || msg.to_ascii_lowercase().contains("declined")
                || msg.to_ascii_lowercase().contains("authorized")
            {
                HostError::PermissionDenied(format!(
                    "Screen Recording permission required for ScreenCaptureKit (grant in System Settings → Privacy & Security → Screen & System Audio Recording): {msg}"
                ))
            } else {
                HostError::Other(format!("SCShareableContent::get failed: {msg}"))
            }
        })?;

        let sc_disp = content
            .displays()
            .into_iter()
            .find(|d| d.display_id() == display_id)
            .ok_or_else(|| {
                HostError::WindowNotFound(format!("SCDisplay not found for display {display_id}"))
            })?;

        let filter = SCContentFilter::create()
            .with_display(&sc_disp)
            .with_excluding_windows(&[])
            .with_include_menu_bar(true)
            .build()
            .map_err(|e| {
                HostError::Other(format!("SCContentFilter(display) build failed: {e}"))
            })?;

        let sc_cfg = params.build_sc_config(false);
        let delegate = CaptureDelegate {
            wid: display_id,
            sink: Arc::clone(&sink),
        };
        let mut stream = SCStream::new_with_delegate(&filter, &sc_cfg, delegate)
            .map_err(|e| HostError::Other(format!("SCStream::new_with_delegate failed: {e}")))?;

        let shared_params = Arc::new(Mutex::new(params));
        let handler = CaptureOutputHandler {
            encoder: Arc::clone(&encoder),
            params: Arc::clone(&shared_params),
            started_at: Instant::now(),
        };
        stream
            .add_output_handler(handler, SCStreamOutputType::Screen)
            .map_err(|e| HostError::Other(format!("SCStream::add_output_handler failed: {e}")))?;

        stream
            .start_capture()
            .map_err(|e| HostError::Other(format!("SCStream::start_capture failed: {e}")))?;

        Ok(Self {
            wid: display_id,
            stream,
            encoder,
            params: shared_params,
            using_display_filter: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        })
    }

    /// Update capture dimensions, `source_rect`, FPS, scale, or cursor visibility live
    /// without tearing down the `SCStream` (§2.1).
    ///
    /// When transitioning from virtual-display capture to in-place capture (`degraded_inplace`),
    /// switches the live `SCContentFilter` from `display+app` to `desktopIndependentWindow`
    /// via `SCStream::update_content_filter` before applying the updated configuration.
    pub fn update_params(&self, next: CaptureParams) -> Result<(), HostError> {
        let switched_to_window_filter = if self.using_display_filter.load(Ordering::Acquire)
            && (next.degraded_inplace || next.vdisp_origin.is_none())
        {
            let content = SCShareableContent::get().map_err(|e| {
                HostError::Other(format!(
                    "SCShareableContent::get failed while switching content filter: {e}"
                ))
            })?;
            let filter = build_window_content_filter(&content, self.wid)?;
            self.stream.update_content_filter(&filter).map_err(|e| {
                HostError::Other(format!("SCStream::update_content_filter failed: {e}"))
            })?;
            self.using_display_filter.store(false, Ordering::Release);
            true
        } else {
            false
        };

        let use_disp = self.using_display_filter.load(Ordering::Acquire);
        let sc_cfg = next.build_sc_config(use_disp);
        self.stream
            .update_configuration(&sc_cfg)
            .map_err(|e| HostError::Other(format!("SCStream::update_configuration failed: {e}")))?;

        {
            let mut guard = self.params.lock().unwrap_or_else(|e| e.into_inner());
            *guard = next;
        }
        if switched_to_window_filter {
            tracing::debug!(
                wid = self.wid,
                "switched SCContentFilter from virtual display+app to desktopIndependentWindow"
            );
        }
        if let Ok(mut enc) = self.encoder.lock() {
            enc.set_fps(next.fps);
            enc.request_idr();
        }
        Ok(())
    }

    /// Read the current capture parameters.
    #[must_use]
    pub fn params(&self) -> CaptureParams {
        *self.params.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Return the latest cached `VideoConfig (0x01)` frame from the encoder, if available.
    #[must_use]
    pub fn latest_video_config(&self) -> Option<Frame> {
        self.encoder
            .lock()
            .ok()
            .and_then(|enc| enc.latest_video_config())
    }

    /// Dynamically switch the underlying encoder codec (e.g. for multi-subscriber codec
    /// renegotiation on `open_stream` fast path).
    pub fn switch_codec(
        &self,
        target: CodecKind,
    ) -> Result<(CodecKind, EncoderBackend), HostError> {
        let mut enc = self.encoder.lock().unwrap_or_else(|e| e.into_inner());
        enc.switch_codec(target)
    }

    /// Force an immediate IDR keyframe on the underlying encoder.
    pub fn request_idr(&self) {
        if let Ok(enc) = self.encoder.lock() {
            enc.request_idr();
        }
    }

    /// Scale encoder bitrate dynamically (e.g. backpressure drop/recovery).
    pub fn scale_bitrate(&self, factor: f32) {
        if let Ok(mut enc) = self.encoder.lock() {
            enc.scale_bitrate(factor);
        }
    }

    /// Stop ScreenCaptureKit capture cleanly (idempotent).
    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Err(e) = self.stream.stop_capture() {
            tracing::debug!(error = %e, "SCStream::stop_capture returned error during teardown");
        }
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn build_content_filter(
    content: &SCShareableContent,
    wid: u32,
    pid: u32,
    isolated_vdisplay: Option<u32>,
) -> Result<(SCContentFilter, bool), HostError> {
    if let Some(vdisp_id) = isolated_vdisplay {
        let sc_disp = content
            .displays()
            .into_iter()
            .find(|d| d.display_id() == vdisp_id);
        let sc_app = content
            .applications()
            .into_iter()
            .find(|a| a.process_id() as u32 == pid);

        if let (Some(disp), Some(app)) = (sc_disp, sc_app) {
            let filter = SCContentFilter::create()
                .with_display(&disp)
                .with_including_applications(&[&app], &[])
                .with_include_menu_bar(false)
                .build()
                .map_err(|e| {
                    HostError::Other(format!("SCContentFilter(display+app) build failed: {e}"))
                })?;
            return Ok((filter, true));
        }
        tracing::debug!(
            wid,
            pid,
            vdisp_id,
            "virtual display or app not yet visible in SCShareableContent; falling back to desktopIndependentWindow"
        );
    }

    let filter = build_window_content_filter(content, wid)?;
    Ok((filter, false))
}

fn build_window_content_filter(
    content: &SCShareableContent,
    wid: u32,
) -> Result<SCContentFilter, HostError> {
    let sc_win = content
        .windows()
        .into_iter()
        .find(|w| w.window_id() == wid)
        .ok_or_else(|| {
            HostError::WindowNotFound(format!("SCWindow not found for w-{wid}"))
        })?;

    SCContentFilter::create()
        .with_window(&sc_win)
        .build()
        .map_err(|e| HostError::Other(format!("SCContentFilter(window) build failed: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_pixel_dims_respects_scale_max_edge_and_even_alignment() {
        let b = WindowBounds {
            x: 0.0,
            y: 0.0,
            width: 801.0,
            height: 601.0,
        };
        let (w, h) = CaptureParams::compute_pixel_dims(b, 2.0, 2560);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        assert_eq!(w, 1602);
        assert_eq!(h, 1202);

        // Clamped to max_edge=1000
        let (w2, h2) = CaptureParams::compute_pixel_dims(b, 2.0, 1000);
        assert!(w2 <= 1000 && h2 <= 1000);
        assert_eq!(w2 % 2, 0);
        assert_eq!(h2 % 2, 0);
    }
}
