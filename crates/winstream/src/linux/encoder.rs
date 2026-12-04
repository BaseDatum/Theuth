//! Tiered Linux video encoder shared by X11 and Wayland hosts (design 240 §2.0, §2.1, §3.6).
//!
//! Encoder priority ladder:
//! 1. **GStreamer HW** (behind Cargo feature `linux-gst`): VA-API (`vah264lpenc` / `vah264enc` /
//!    `vaapih264enc` / `vah265lpenc` / `vah265enc` / `vaapih265enc`) or NVIDIA NVENC
//!    (`nvh264enc` / `nvh265enc`), supporting both `appsrc` BGRA frames and zero-copy
//!    `pipewiresrc` DMA-BUF streams on Wayland.
//! 2. **CPU H.264 via `openh264`** (compiled unconditionally on Linux, zero external system media
//!    dependencies — primary encoder for `t --headless` and Debian+XFCE `Xtigervnc` sandbox VMs),
//!    using `UsageType::ScreenContentRealTime` and shared [`crate::avcc::AnnexBFramer`].
//! 3. **JPEG** (`image` crate `jpeg` feature, quality 75) when the client lacks WebCodecs or all
//!    video encoders fail.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;
use openh264::encoder::{
    BitRate, Encoder as OpenH264RawEncoder, EncoderConfig, FrameRate, RateControlMode,
    SpsPpsStrategy, UsageType,
};
use openh264::formats::{BgraSliceU8, YUVBuffer, YUVSource};
use openh264::{OpenH264API, Timestamp};
use tokio::sync::mpsc;

use crate::avcc::AnnexBFramer;
use crate::frame::{
    CodecKind, Frame, FrameFlags, FrameHeader, FrameType, MAX_QUEUED_FRAMES, VideoConfigPayload,
};
use crate::host::{ControlMode, EncoderBackend, HostError, StreamConfig};

/// Minimum encoder bitrate floor during congestion step-down (`500 kbps`, §3.6).
pub const MIN_BITRATE_BPS: u32 = 500_000;
/// Maximum encoder bitrate ceiling (`16 Mbps`).
pub const MAX_BITRATE_BPS: u32 = 16_000_000;
/// Default initial encoder bitrate (`4 Mbps` for local / desktop windows).
pub const DEFAULT_BITRATE_BPS: u32 = 4_000_000;
/// JPEG quality matching §2.1 (75).
pub const JPEG_QUALITY: u8 = 75;

/// Pixel layout of a captured raw video frame handed to [`LinuxEncoder`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    /// 32-bit little-endian `[B, G, R, A/X]` (X11 ZPixmap, PipeWire BGRx/BGRA, Wayland XRGB8888/ARGB8888).
    Bgra,
    /// 32-bit little-endian `[R, G, B, A/X]` (PipeWire RGBx/RGBA, Wayland XBGR8888/ABGR8888).
    Rgba,
}

/// Captured raw frame from X11, PipeWire, or wlroots capture.
#[derive(Clone, Debug)]
pub struct RawFrame {
    /// Source width in pixels.
    pub width: u32,
    /// Source height in pixels.
    pub height: u32,
    /// Row stride in bytes (`>= width * 4`).
    pub stride: u32,
    /// Pixel byte order.
    pub format: PixelFormat,
    /// Contiguous pixel bytes (`len >= stride * height`).
    pub data: Vec<u8>,
    /// Presentation timestamp in microseconds.
    pub pts_us: u64,
    /// Window logical width in display points at capture time.
    pub logical_w: f64,
    /// Window logical height in display points at capture time.
    pub logical_h: f64,
}

/// Output of encoding a single frame.
#[derive(Clone, Debug)]
pub struct EncodedPacket {
    /// Optional `VideoConfig` emitted before the first IDR or whenever SPS/PPS/VPS change.
    pub config: Option<VideoConfigPayload>,
    /// Wire frame type (`VideoKey`, `VideoDelta`, or `JpegFrame`).
    pub frame_type: FrameType,
    /// Encoded payload bytes (4-byte BE length-prefixed AVCC/HVCC or raw JPEG).
    pub data: Vec<u8>,
    /// Presentation timestamp in microseconds.
    pub pts_us: u64,
    /// Encoded physical width in pixels.
    pub width_px: u32,
    /// Encoded physical height in pixels.
    pub height_px: u32,
    /// True when the packet uses HEVC (`hvc1`).
    pub is_hevc: bool,
}

/// Shared runtime quality / IDR control block between the host handle and capture/encode loop.
#[derive(Debug)]
pub struct StreamControlState {
    /// Set to `true` to request an immediate IDR keyframe on the next encoded frame.
    pub force_idr: AtomicBool,
    /// Active maximum pixel edge cap.
    pub max_edge: AtomicU32,
    /// Active target frame rate.
    pub fps: AtomicU32,
    /// Active target bitrate in bits per second.
    pub bitrate_bps: AtomicU32,
    /// Stop flag shared with capture/encode workers.
    pub stop: AtomicBool,
}

impl StreamControlState {
    /// Create a new control state seeded from `config`.
    #[must_use]
    pub fn new(config: &StreamConfig) -> Arc<Self> {
        let initial_bitrate = if config.max_edge <= 1440 && config.fps <= 30 {
            2_500_000
        } else {
            DEFAULT_BITRATE_BPS
        };
        Arc::new(Self {
            force_idr: AtomicBool::new(true),
            max_edge: AtomicU32::new(config.max_edge.max(160)),
            fps: AtomicU32::new(config.fps.clamp(1, 120)),
            bitrate_bps: AtomicU32::new(initial_bitrate),
            stop: AtomicBool::new(false),
        })
    }

    /// Request an immediate IDR keyframe.
    pub fn request_idr(&self) {
        self.force_idr.store(true, Ordering::Release);
    }

    /// Take and clear a pending IDR request.
    pub fn take_force_idr(&self) -> bool {
        self.force_idr.swap(false, Ordering::AcqRel)
    }

    /// Step bitrate down by 25% (floor `MIN_BITRATE_BPS`) and request an IDR (§3.6).
    pub fn step_down_on_drop(&self) -> u32 {
        let prev = self.bitrate_bps.load(Ordering::Relaxed);
        let next = ((u64::from(prev) * 3) / 4).max(u64::from(MIN_BITRATE_BPS)) as u32;
        self.bitrate_bps.store(next, Ordering::Relaxed);
        self.request_idr();
        next
    }

    /// Step bitrate up by 10% (ceiling `MAX_BITRATE_BPS`) after a clean recovery interval (§3.6).
    pub fn step_up_recovery(&self) -> u32 {
        let prev = self.bitrate_bps.load(Ordering::Relaxed);
        let next = ((u64::from(prev) * 11) / 10).min(u64::from(MAX_BITRATE_BPS)) as u32;
        self.bitrate_bps.store(next, Ordering::Relaxed);
        next
    }

    /// Apply a multiplicative bitrate factor (clamped to `[MIN_BITRATE_BPS, MAX_BITRATE_BPS]`).
    pub fn apply_bitrate_factor(&self, factor: f32) -> u32 {
        if !factor.is_finite() || factor <= 0.0 {
            return self.bitrate_bps.load(Ordering::Relaxed);
        }
        let prev = self.bitrate_bps.load(Ordering::Relaxed) as f64;
        let next = (prev * f64::from(factor))
            .round()
            .clamp(f64::from(MIN_BITRATE_BPS), f64::from(MAX_BITRATE_BPS))
            as u32;
        self.bitrate_bps.store(next, Ordering::Relaxed);
        next
    }

    /// Signal workers to terminate.
    pub fn signal_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// Check whether shutdown was requested.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

/// Frame sequencer and bounded-queue sender implementing §3.4 headers and §3.6 backpressure.
pub struct FrameEmitter {
    tx: mpsc::Sender<Frame>,
    control: Arc<StreamControlState>,
    gop_id: u32,
    seq: u32,
    scale: f32,
    degraded_inplace: bool,
    control_mode: ControlMode,
    last_drop: Option<Instant>,
    last_recovery: Instant,
}

impl FrameEmitter {
    /// Create a new emitter targeting `tx` with shared `control`.
    #[must_use]
    pub fn new(
        tx: mpsc::Sender<Frame>,
        control: Arc<StreamControlState>,
        scale: f32,
        degraded_inplace: bool,
        control_mode: ControlMode,
    ) -> Self {
        Self {
            tx,
            control,
            gop_id: 0,
            seq: 0,
            scale,
            degraded_inplace,
            control_mode,
            last_drop: None,
            last_recovery: Instant::now(),
        }
    }

    /// Update dynamic flags carried on emitted headers.
    pub fn set_flags_state(
        &mut self,
        scale: f32,
        degraded_inplace: bool,
        control_mode: ControlMode,
    ) {
        self.scale = scale;
        self.degraded_inplace = degraded_inplace;
        self.control_mode = control_mode;
    }

    /// Emit a non-droppable metadata/lifecycle frame (`Geometry`, `Closed`, `Error`).
    /// Returns `false` if the receiver has disconnected.
    pub fn emit_control_frame(&self, frame: Frame) -> bool {
        if self.tx.is_closed() {
            return false;
        }
        // Try non-blocking first; if temporarily full with queued frames, yield briefly
        // via blocking_send so lifecycle/metadata frames are never dropped (§3.6).
        self.tx.blocking_send(frame).is_ok()
    }

    /// Emit an encoded video or JPEG packet with §3.6 3-frame backpressure handling.
    ///
    /// Returns `false` when the downstream receiver has disconnected.
    pub fn emit_packet(&mut self, packet: EncodedPacket, logical_w: f64, logical_h: f64) -> bool {
        if self.tx.is_closed() {
            return false;
        }

        let mut base_flags = FrameFlags::NONE;
        if packet.is_hevc {
            base_flags = base_flags.with(FrameFlags::CODEC_HEVC);
        }
        if self.scale > 1.0 {
            base_flags = base_flags.with(FrameFlags::HIDPI_2X);
        }
        if self.degraded_inplace {
            base_flags = base_flags.with(FrameFlags::DEGRADED_INPLACE);
        }
        if self.control_mode == ControlMode::Hid {
            base_flags = base_flags.with(FrameFlags::CONTROL_HID);
        }

        let width_px = packet.width_px.min(u32::from(u16::MAX)) as u16;
        let height_px = packet.height_px.min(u32::from(u16::MAX)) as u16;
        let logical_w_u16 = logical_w.round().clamp(0.0, f64::from(u16::MAX)) as u16;
        let logical_h_u16 = logical_h.round().clamp(0.0, f64::from(u16::MAX)) as u16;

        if packet.frame_type == FrameType::VideoKey && !packet.data.is_empty() {
            self.gop_id = self.gop_id.wrapping_add(1);
        }

        // Send VideoConfig immediately before the IDR whenever parameter sets appear or change.
        if let Some(cfg) = packet.config {
            self.seq = self.seq.wrapping_add(1);
            let cfg_hdr = FrameHeader {
                version: crate::frame::WIRE_VERSION,
                frame_type: FrameType::VideoConfig,
                flags: base_flags,
                gop_id: self.gop_id,
                seq: self.seq,
                pts_us: packet.pts_us,
                width_px,
                height_px,
                logical_w: logical_w_u16,
                logical_h: logical_h_u16,
                payload_len: 0,
            };
            if let Ok(cfg_frame) = Frame::video_config(cfg_hdr, &cfg)
                && self.tx.blocking_send(cfg_frame).is_err()
            {
                return false;
            }
        }

        // Never emit 0-byte VideoKey / VideoDelta / JpegFrame media packets (e.g. parameter-set-only buffers).
        if packet.data.is_empty() {
            return true;
        }

        self.seq = self.seq.wrapping_add(1);
        let hdr = FrameHeader {
            version: crate::frame::WIRE_VERSION,
            frame_type: packet.frame_type,
            flags: base_flags,
            gop_id: self.gop_id,
            seq: self.seq,
            pts_us: packet.pts_us,
            width_px,
            height_px,
            logical_w: logical_w_u16,
            logical_h: logical_h_u16,
            payload_len: 0,
        };
        let Ok(frame) = Frame::new(hdr, Bytes::from(packet.data)) else {
            return true;
        };

        // §3.6 bounded 3-frame backpressure: drop VideoDelta when queue is full,
        // step bitrate down 25%, and force an IDR keyframe on recovery.
        if packet.frame_type.is_video_delta() {
            match self.tx.try_send(frame) {
                Ok(()) => {
                    self.maybe_recover_bitrate();
                    true
                }
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.last_drop = Some(Instant::now());
                    let new_bps = self.control.step_down_on_drop();
                    tracing::debug!(new_bps, "dropping VideoDelta under backpressure");
                    true
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            }
        } else {
            match self.tx.try_send(frame) {
                Ok(()) => {
                    self.maybe_recover_bitrate();
                    true
                }
                Err(mpsc::error::TrySendError::Full(f)) => {
                    // For keyframes / JPEG, allow one bounded blocking wait; if still
                    // congested, step bitrate down.
                    self.last_drop = Some(Instant::now());
                    self.control.step_down_on_drop();
                    self.tx.blocking_send(f).is_ok()
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            }
        }
    }

    fn maybe_recover_bitrate(&mut self) {
        let now = Instant::now();
        let no_recent_drop = self
            .last_drop
            .is_none_or(|d| now.duration_since(d) >= Duration::from_secs(2));
        if no_recent_drop && now.duration_since(self.last_recovery) >= Duration::from_secs(2) {
            self.last_recovery = now;
            self.control.step_up_recovery();
        }
    }
}

/// Recommended bounded channel capacity for frame streams (`MAX_QUEUED_FRAMES = 3`, §3.6).
#[must_use]
pub const fn stream_channel_capacity() -> usize {
    MAX_QUEUED_FRAMES
}

/// Compute scaled even output dimensions respecting `max_edge` (H.264/HEVC 4:2:0 requires even sizes).
#[must_use]
pub fn scaled_even_dimensions(src_w: u32, src_h: u32, max_edge: u32) -> (u32, u32) {
    let w = src_w.max(2);
    let h = src_h.max(2);
    let cap = max_edge.max(16);
    let longest = w.max(h);
    let (sw, sh) = if longest > cap {
        let ratio = f64::from(cap) / f64::from(longest);
        (
            (f64::from(w) * ratio).round() as u32,
            (f64::from(h) * ratio).round() as u32,
        )
    } else {
        (w, h)
    };
    let even_w = (sw & !1).max(2);
    let even_h = (sh & !1).max(2);
    (even_w, even_h)
}

/// Convert and optionally nearest-scale a [`RawFrame`] into tightly packed BGRA (`dst_w * dst_h * 4`).
pub fn convert_to_packed_bgra(frame: &RawFrame, dst_w: u32, dst_h: u32, out: &mut Vec<u8>) {
    let dst_len = (dst_w as usize) * (dst_h as usize) * 4;
    out.resize(dst_len, 0);

    let src_w = frame.width as usize;
    let src_h = frame.height as usize;
    let stride = (frame.stride as usize).max(src_w * 4);
    if src_w == 0
        || src_h == 0
        || frame.data.len() < stride.saturating_mul(src_h.saturating_sub(1)) + src_w * 4
    {
        return;
    }

    let dw = dst_w as usize;
    let dh = dst_h as usize;

    if src_w == dw && src_h == dh {
        match frame.format {
            PixelFormat::Bgra => {
                for y in 0..dh {
                    let s_off = y * stride;
                    let d_off = y * dw * 4;
                    out[d_off..d_off + dw * 4].copy_from_slice(&frame.data[s_off..s_off + dw * 4]);
                }
            }
            PixelFormat::Rgba => {
                for y in 0..dh {
                    let s_row = &frame.data[y * stride..y * stride + dw * 4];
                    let d_row = &mut out[y * dw * 4..(y + 1) * dw * 4];
                    for (sp, dp) in s_row
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(d_row.as_chunks_mut::<4>().0.iter_mut())
                    {
                        dp[0] = sp[2];
                        dp[1] = sp[1];
                        dp[2] = sp[0];
                        dp[3] = sp[3];
                    }
                }
            }
        }
        return;
    }

    // Fast nearest-neighbor downsample/crop with channel swizzle if needed.
    for dy in 0..dh {
        let sy = (dy * src_h) / dh;
        let s_row_off = sy * stride;
        let d_row_off = dy * dw * 4;
        for dx in 0..dw {
            let sx = (dx * src_w) / dw;
            let si = s_row_off + sx * 4;
            let di = d_row_off + dx * 4;
            match frame.format {
                PixelFormat::Bgra => {
                    out[di] = frame.data[si];
                    out[di + 1] = frame.data[si + 1];
                    out[di + 2] = frame.data[si + 2];
                    out[di + 3] = frame.data[si + 3];
                }
                PixelFormat::Rgba => {
                    out[di] = frame.data[si + 2];
                    out[di + 1] = frame.data[si + 1];
                    out[di + 2] = frame.data[si];
                    out[di + 3] = frame.data[si + 3];
                }
            }
        }
    }
}

/// Convert packed BGRA (`w * h * 4`) to packed RGB (`w * h * 3`) for JPEG encoding.
fn bgra_to_rgb(bgra: &[u8], out: &mut Vec<u8>) {
    let pixels = bgra.len() / 4;
    out.clear();
    out.reserve(pixels * 3);
    for px in bgra.as_chunks::<4>().0 {
        out.push(px[2]); // R
        out.push(px[1]); // G
        out.push(px[0]); // B
    }
}

/// Negotiate the best `(CodecKind, EncoderBackend)` available on this Linux host (§3.6).
#[must_use]
pub fn negotiate_linux_encoder(config: &StreamConfig) -> (CodecKind, EncoderBackend) {
    #[cfg(feature = "linux-gst")]
    {
        let hw_avc = gst_hw::probe_hw_encoder(CodecKind::Avc1);
        let hw_hevc = gst_hw::probe_hw_encoder(CodecKind::Hvc1);
        let chosen = config.negotiate_codec(true, hw_hevc.is_some());
        match chosen {
            CodecKind::Hvc1 => {
                if let Some((backend, _)) = hw_hevc {
                    return (CodecKind::Hvc1, backend);
                }
            }
            CodecKind::Avc1 => {
                if let Some((backend, _)) = hw_avc {
                    return (CodecKind::Avc1, backend);
                }
                return (CodecKind::Avc1, EncoderBackend::Openh264);
            }
            CodecKind::Jpeg => return (CodecKind::Jpeg, EncoderBackend::Jpeg),
        }
    }

    // Without `linux-gst` (or if GStreamer HW probe found no hardware encoder):
    // openh264 provides unconditional H.264 (`avc1`), falling back to JPEG if client omits `avc1`.
    let chosen = config.negotiate_codec(true, false);
    match chosen {
        CodecKind::Avc1 => (CodecKind::Avc1, EncoderBackend::Openh264),
        CodecKind::Hvc1 | CodecKind::Jpeg => (CodecKind::Jpeg, EncoderBackend::Jpeg),
    }
}

/// Active Linux encoder instance wrapping GStreamer HW (`linux-gst`), `openh264`, or `image` JPEG.
pub struct LinuxEncoder {
    backend: EncoderBackend,
    codec: CodecKind,
    allow_avc1: bool,
    inner: EncoderImpl,
    bgra_scratch: Vec<u8>,
    rgb_scratch: Vec<u8>,
}

enum EncoderImpl {
    #[cfg(feature = "linux-gst")]
    GstHw(Box<gst_hw::GstAppsrcEncoder>),
    OpenH264(Box<OpenH264State>),
    Jpeg,
}

struct OpenH264State {
    encoder: OpenH264RawEncoder,
    framer: AnnexBFramer,
    pending_config: Option<VideoConfigPayload>,
    yuv: Option<YUVBuffer>,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    bitstream_scratch: Vec<u8>,
}

/// Per-frame parameters passed into video encoder backends.
#[derive(Clone, Copy, Debug)]
pub struct EncodeFrameParams {
    /// Encoded frame width in pixels (even).
    pub width: u32,
    /// Encoded frame height in pixels (even).
    pub height: u32,
    /// Presentation timestamp in microseconds.
    pub pts_us: u64,
    /// Active target frame rate.
    pub fps: u32,
    /// Active target bitrate in bits per second.
    pub bitrate_bps: u32,
    /// Force an immediate IDR keyframe for this frame.
    pub force_idr: bool,
}

impl OpenH264State {
    fn new(fps: u32, bitrate_bps: u32) -> Result<Self, HostError> {
        let encoder = build_openh264(fps, bitrate_bps)?;
        let framer = AnnexBFramer::new(CodecKind::Avc1)
            .map_err(|e| HostError::Other(format!("AnnexBFramer init: {e}")))?;
        Ok(Self {
            encoder,
            framer,
            pending_config: None,
            yuv: None,
            width: 0,
            height: 0,
            fps,
            bitrate_bps,
            bitstream_scratch: Vec::with_capacity(128 * 1024),
        })
    }

    fn reconfigure(&mut self, fps: u32, bitrate_bps: u32) -> Result<(), HostError> {
        self.encoder = build_openh264(fps, bitrate_bps)?;
        self.framer = AnnexBFramer::new(CodecKind::Avc1)
            .map_err(|e| HostError::Other(format!("AnnexBFramer reinit: {e}")))?;
        self.pending_config = None;
        self.fps = fps;
        self.bitrate_bps = bitrate_bps;
        Ok(())
    }

    fn encode_bgra(
        &mut self,
        bgra: &[u8],
        params: EncodeFrameParams,
    ) -> Result<Option<EncodedPacket>, HostError> {
        let bitrate_delta = self.bitrate_bps.abs_diff(params.bitrate_bps);
        let needs_reinit = self.width != params.width
            || self.height != params.height
            || self.fps != params.fps
            || bitrate_delta >= 200_000;

        if needs_reinit && self.width != 0 {
            self.reconfigure(params.fps, params.bitrate_bps)?;
        }
        self.width = params.width;
        self.height = params.height;

        let slice = BgraSliceU8::new(bgra, (params.width as usize, params.height as usize));
        match self.yuv.as_mut() {
            Some(yuv) if yuv.dimensions() == (params.width as usize, params.height as usize) => {
                yuv.read_bgra8(slice);
            }
            _ => {
                self.yuv = Some(YUVBuffer::from_bgra8_source(slice));
            }
        }

        if params.force_idr || needs_reinit {
            self.encoder.force_intra_frame();
        }

        let yuv = self.yuv.as_ref().expect("YUV buffer initialized");
        let ts = Timestamp::from_millis(params.pts_us / 1000);
        let bs = self
            .encoder
            .encode_at(yuv, ts)
            .map_err(|e| HostError::Other(format!("openh264 encode failed: {e}")))?;

        self.bitstream_scratch.clear();
        bs.write_vec(&mut self.bitstream_scratch);

        let framed = self
            .framer
            .push_annex_b(&self.bitstream_scratch)
            .map_err(|e| HostError::Other(format!("openh264 AVCC framing failed: {e}")))?;

        if framed.data.is_empty() {
            if framed.config.is_some() {
                self.pending_config = framed.config;
            }
            return Ok(None);
        }

        let config = framed.config.or_else(|| self.pending_config.take());
        let frame_type = if framed.is_keyframe {
            FrameType::VideoKey
        } else {
            FrameType::VideoDelta
        };

        Ok(Some(EncodedPacket {
            config,
            frame_type,
            data: framed.data,
            pts_us: params.pts_us,
            width_px: params.width,
            height_px: params.height,
            is_hevc: false,
        }))
    }
}

fn build_openh264(fps: u32, bitrate_bps: u32) -> Result<OpenH264RawEncoder, HostError> {
    let cfg = EncoderConfig::new()
        .usage_type(UsageType::ScreenContentRealTime)
        .rate_control_mode(RateControlMode::Bitrate)
        .sps_pps_strategy(SpsPpsStrategy::ConstantId)
        .bitrate(BitRate::from_bps(
            bitrate_bps.clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS),
        ))
        .max_frame_rate(FrameRate::from_hz(fps.clamp(1, 120) as f32))
        .skip_frames(false)
        .long_term_reference(false);

    OpenH264RawEncoder::with_api_config(OpenH264API::from_source(), cfg)
        .map_err(|e| HostError::Other(format!("openh264 init failed: {e}")))
}

/// Build the GStreamer hardware encoder + parser pipeline fragment for `factory` and `codec`.
///
/// Low-power VA-API factories (`vah264lpenc` / `vah265lpenc`) do not expose a `b-frames`
/// property in GStreamer `va` (they are inherently IP-only) and fail `gst::parse::launch`
/// if `b-frames=0` is supplied.
#[cfg_attr(not(feature = "linux-gst"), allow(dead_code))]
pub(crate) fn build_gst_encoder_fragment(
    factory: &str,
    codec: CodecKind,
    bitrate_kbps: u32,
) -> String {
    let enc_opts = match factory {
        "nvh264enc" | "nvh265enc" => format!(
            "{factory} name=enc bitrate={bitrate_kbps} rc-mode=cbr zerolatency=true preset=low-latency-hq"
        ),
        "vaapih264enc" | "vaapih265enc" => format!(
            "{factory} name=enc bitrate={bitrate_kbps} rate-control=cbr tune=low-power max-bframes=0"
        ),
        "vah264lpenc" | "vah265lpenc" => {
            format!("{factory} name=enc bitrate={bitrate_kbps} rate-control=cbr")
        }
        _ => format!("{factory} name=enc bitrate={bitrate_kbps} rate-control=cbr b-frames=0"),
    };
    let parser = match codec {
        CodecKind::Hvc1 => {
            "h265parse config-interval=-1 ! video/x-h265,stream-format=byte-stream,alignment=au"
        }
        _ => "h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au",
    };
    format!("{enc_opts} ! {parser}")
}

impl LinuxEncoder {
    /// Construct the highest-priority working encoder for `config`, falling back down
    /// the ladder (GStreamer HW → `openh264` → JPEG) if initialization fails.
    pub fn new(config: &StreamConfig, initial_bitrate_bps: u32) -> Result<Self, HostError> {
        let (codec, preferred_backend) = negotiate_linux_encoder(config);
        #[cfg(not(feature = "linux-gst"))]
        let _ = codec;
        let allow_avc1 = config.codecs.contains(&CodecKind::Avc1);
        let fps = config.fps.clamp(1, 120);

        #[cfg(feature = "linux-gst")]
        if matches!(
            preferred_backend,
            EncoderBackend::Vaapi | EncoderBackend::Nvenc
        ) && let Some((backend, factory_name)) = gst_hw::probe_hw_encoder(codec)
        {
            match gst_hw::GstAppsrcEncoder::new(codec, factory_name, fps, initial_bitrate_bps) {
                Ok(gst_enc) => {
                    tracing::info!(
                        ?codec,
                        ?backend,
                        factory = factory_name,
                        "initialized Linux GStreamer HW encoder"
                    );
                    return Ok(Self {
                        backend,
                        codec,
                        allow_avc1,
                        inner: EncoderImpl::GstHw(Box::new(gst_enc)),
                        bgra_scratch: Vec::new(),
                        rgb_scratch: Vec::new(),
                    });
                }
                Err(e) => {
                    tracing::warn!(error = %e, factory = factory_name, "GStreamer HW encoder init failed; falling back to openh264");
                }
            }
        }

        if allow_avc1 && !matches!(preferred_backend, EncoderBackend::Jpeg) {
            match OpenH264State::new(fps, initial_bitrate_bps) {
                Ok(oh) => {
                    return Ok(Self {
                        backend: EncoderBackend::Openh264,
                        codec: CodecKind::Avc1,
                        allow_avc1,
                        inner: EncoderImpl::OpenH264(Box::new(oh)),
                        bgra_scratch: Vec::new(),
                        rgb_scratch: Vec::new(),
                    });
                }
                Err(e) => {
                    tracing::warn!(error = %e, "openh264 init failed; falling back to JPEG");
                }
            }
        }

        Ok(Self {
            backend: EncoderBackend::Jpeg,
            codec: CodecKind::Jpeg,
            allow_avc1,
            inner: EncoderImpl::Jpeg,
            bgra_scratch: Vec::new(),
            rgb_scratch: Vec::new(),
        })
    }

    /// Active [`EncoderBackend`] reported in [`crate::host::WindowCapabilities::encoder`].
    #[must_use]
    pub const fn backend(&self) -> EncoderBackend {
        self.backend
    }

    /// Negotiated [`CodecKind`] reported in [`crate::host::StreamMeta::codec`].
    #[must_use]
    pub const fn codec(&self) -> CodecKind {
        self.codec
    }

    fn encode_jpeg(
        &mut self,
        dst_w: u32,
        dst_h: u32,
        pts_us: u64,
    ) -> Result<Option<EncodedPacket>, HostError> {
        bgra_to_rgb(&self.bgra_scratch, &mut self.rgb_scratch);
        let mut jpeg_buf = Vec::with_capacity(64 * 1024);
        let mut enc = JpegEncoder::new_with_quality(&mut jpeg_buf, JPEG_QUALITY);
        enc.encode(&self.rgb_scratch, dst_w, dst_h, ExtendedColorType::Rgb8)
            .map_err(|e| HostError::Other(format!("JPEG encode failed: {e}")))?;
        Ok(Some(EncodedPacket {
            config: None,
            frame_type: FrameType::JpegFrame,
            data: jpeg_buf,
            pts_us,
            width_px: dst_w,
            height_px: dst_h,
            is_hevc: false,
        }))
    }

    /// Transition this encoder to JPEG fallback (used when HW and/or OpenH264 fail at runtime).
    fn fallback_to_jpeg(&mut self) {
        self.backend = EncoderBackend::Jpeg;
        self.codec = CodecKind::Jpeg;
        self.inner = EncoderImpl::Jpeg;
    }

    /// Transition from a failed GStreamer HW encoder to `openh264` (if `avc1` is allowed) or JPEG.
    #[cfg_attr(not(feature = "linux-gst"), allow(dead_code))]
    fn fallback_after_hw_failure(&mut self, fps: u32, bitrate_bps: u32) {
        if self.allow_avc1 {
            match OpenH264State::new(fps, bitrate_bps) {
                Ok(oh) => {
                    self.backend = EncoderBackend::Openh264;
                    self.codec = CodecKind::Avc1;
                    self.inner = EncoderImpl::OpenH264(Box::new(oh));
                    return;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "openh264 runtime fallback init failed; falling back to JPEG");
                }
            }
        }
        self.fallback_to_jpeg();
    }

    /// Encode one raw captured frame according to current `control` parameters.
    ///
    /// Automatically falls back down the ladder (`GstHw` → `OpenH264` → `Jpeg`) on runtime
    /// encoder failure, updating [`Self::backend`] and [`Self::codec`] so callers can emit
    /// an updated `Geometry` frame.
    ///
    /// Returns `Ok(None)` if the encoder buffered the frame without emitting output yet.
    pub fn encode(
        &mut self,
        frame: &RawFrame,
        control: &StreamControlState,
    ) -> Result<Option<EncodedPacket>, HostError> {
        let max_edge = control.max_edge.load(Ordering::Relaxed);
        let fps = control.fps.load(Ordering::Relaxed).clamp(1, 120);
        let bitrate_bps = control.bitrate_bps.load(Ordering::Relaxed);
        let force_idr = control.take_force_idr();

        let (dst_w, dst_h) = scaled_even_dimensions(frame.width, frame.height, max_edge);
        convert_to_packed_bgra(frame, dst_w, dst_h, &mut self.bgra_scratch);

        #[cfg_attr(not(feature = "linux-gst"), allow(unused_mut))]
        let mut params = EncodeFrameParams {
            width: dst_w,
            height: dst_h,
            pts_us: frame.pts_us,
            fps,
            bitrate_bps,
            force_idr,
        };

        #[cfg(feature = "linux-gst")]
        if let EncoderImpl::GstHw(gst_enc) = &mut self.inner {
            match gst_enc.encode_bgra(&self.bgra_scratch, params) {
                Ok(pkt) => return Ok(pkt),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        backend = ?self.backend,
                        "GStreamer HW encode failed at runtime; falling back"
                    );
                    self.fallback_after_hw_failure(fps, bitrate_bps);
                    params.force_idr = true;
                }
            }
        }

        if let EncoderImpl::OpenH264(oh) = &mut self.inner {
            match oh.encode_bgra(&self.bgra_scratch, params) {
                Ok(pkt) => return Ok(pkt),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "openh264 encode failed at runtime; falling back to JPEG"
                    );
                    self.fallback_to_jpeg();
                }
            }
        }

        self.encode_jpeg(dst_w, dst_h, frame.pts_us)
    }
}

/// Optional GStreamer hardware encoder support (`linux-gst` Cargo feature).
#[cfg(feature = "linux-gst")]
pub mod gst_hw {
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::sync::atomic::Ordering;
    use std::sync::mpsc as std_mpsc;
    use std::sync::{Arc, OnceLock};

    use gstreamer as gst;
    use gstreamer::prelude::*;
    use gstreamer_app as gst_app;
    use gstreamer_video as gst_video;

    use super::{
        EncodeFrameParams, EncodedPacket, FrameEmitter, MAX_BITRATE_BPS, MIN_BITRATE_BPS,
        StreamControlState, build_gst_encoder_fragment,
    };
    use crate::avcc::AnnexBFramer;
    use crate::frame::{
        CodecKind, Frame, FrameType, GeometryPayload, REASON_WINDOW_CLOSED, VideoConfigPayload,
    };
    use crate::host::{ControlMode, EncoderBackend, HostError, WindowCapabilities};

    static GST_INIT: OnceLock<Result<(), String>> = OnceLock::new();

    /// Ensure GStreamer is initialized once per process.
    pub fn ensure_init() -> Result<(), HostError> {
        GST_INIT
            .get_or_init(|| gst::init().map_err(|e| e.to_string()))
            .clone()
            .map_err(|e| HostError::Unavailable(format!("gstreamer init failed: {e}")))
    }

    /// Probe available VA-API / NVENC GStreamer hardware encoders for `codec`.
    #[must_use]
    pub fn probe_hw_encoder(codec: CodecKind) -> Option<(EncoderBackend, &'static str)> {
        if ensure_init().is_err() {
            return None;
        }
        let candidates: &[(EncoderBackend, &str)] = match codec {
            CodecKind::Avc1 => &[
                (EncoderBackend::Vaapi, "vah264lpenc"),
                (EncoderBackend::Vaapi, "vah264enc"),
                (EncoderBackend::Vaapi, "vaapih264enc"),
                (EncoderBackend::Nvenc, "nvh264enc"),
            ],
            CodecKind::Hvc1 => &[
                (EncoderBackend::Vaapi, "vah265lpenc"),
                (EncoderBackend::Vaapi, "vah265enc"),
                (EncoderBackend::Vaapi, "vaapih265enc"),
                (EncoderBackend::Nvenc, "nvh265enc"),
            ],
            CodecKind::Jpeg => return None,
        };
        for &(backend, name) in candidates {
            if gst::ElementFactory::find(name).is_some() {
                return Some((backend, name));
            }
        }
        None
    }

    /// True if `pipewiresrc` GStreamer element is installed for direct Wayland DMA-BUF capture.
    #[must_use]
    pub fn has_pipewiresrc() -> bool {
        ensure_init().is_ok() && gst::ElementFactory::find("pipewiresrc").is_some()
    }

    fn wait_for_playing(
        pipeline: &gst::Pipeline,
        timeout: gst::ClockTime,
        label: &str,
    ) -> Result<(), HostError> {
        let (state_res, current, _pending) = pipeline.state(timeout);
        let ok = matches!(
            state_res,
            Ok(gst::StateChangeSuccess::Success | gst::StateChangeSuccess::NoPreroll)
        ) && current == gst::State::Playing;
        if ok {
            return Ok(());
        }
        let bus_err = pipeline
            .bus()
            .and_then(|bus| bus.pop_filtered(&[gst::MessageType::Error]))
            .and_then(|msg| match msg.view() {
                gst::MessageView::Error(err) => Some(err.error().to_string()),
                _ => None,
            });
        Err(HostError::Unavailable(match bus_err {
            Some(detail) => format!("{label} failed to reach Playing: {detail}"),
            None => {
                format!("{label} failed to reach Playing (state={current:?}, res={state_res:?})")
            }
        }))
    }

    /// GStreamer `appsrc → videoconvert → <hwenc> → parser → appsink` encoder for BGRA frames.
    pub struct GstAppsrcEncoder {
        codec: CodecKind,
        factory: &'static str,
        pipeline: Option<gst::Pipeline>,
        appsrc: Option<gst_app::AppSrc>,
        appsink: Option<gst_app::AppSink>,
        enc_elem: Option<gst::Element>,
        framer: AnnexBFramer,
        pending_config: Option<VideoConfigPayload>,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    }

    impl GstAppsrcEncoder {
        /// Create a lazily-configured GStreamer HW encoder (pipeline starts on first frame size).
        pub fn new(
            codec: CodecKind,
            factory: &'static str,
            fps: u32,
            bitrate_bps: u32,
        ) -> Result<Self, HostError> {
            ensure_init()?;
            let framer = AnnexBFramer::new(codec)
                .map_err(|e| HostError::Other(format!("AnnexBFramer init: {e}")))?;
            Ok(Self {
                codec,
                factory,
                pipeline: None,
                appsrc: None,
                appsink: None,
                enc_elem: None,
                framer,
                pending_config: None,
                width: 0,
                height: 0,
                fps,
                bitrate_bps,
            })
        }

        fn rebuild_pipeline(&mut self, width: u32, height: u32, fps: u32) -> Result<(), HostError> {
            self.teardown();
            let bitrate_kbps = (self.bitrate_bps / 1000).max(500);
            let enc_frag = build_gst_encoder_fragment(self.factory, self.codec, bitrate_kbps);
            let desc = format!(
                "appsrc name=src is-live=true format=time do-timestamp=false \
                 caps=video/x-raw,format=BGRA,width={width},height={height},framerate={fps}/1 \
                 ! videoconvert ! video/x-raw,format=NV12 \
                 ! {enc_frag} \
                 ! appsink name=sink sync=false max-buffers=2 drop=true"
            );
            let elem = gst::parse::launch(&desc)
                .map_err(|e| HostError::Other(format!("gst parse_launch failed: {e}")))?;
            let pipeline = elem
                .dynamic_cast::<gst::Pipeline>()
                .map_err(|_| HostError::Other("gst element is not a Pipeline".to_owned()))?;
            let appsrc = pipeline
                .by_name("src")
                .and_then(|e| e.dynamic_cast::<gst_app::AppSrc>().ok())
                .ok_or_else(|| HostError::Other("missing appsrc in gst pipeline".to_owned()))?;
            let appsink = pipeline
                .by_name("sink")
                .and_then(|e| e.dynamic_cast::<gst_app::AppSink>().ok())
                .ok_or_else(|| HostError::Other("missing appsink in gst pipeline".to_owned()))?;
            let enc_elem = pipeline.by_name("enc");

            if let Err(e) = pipeline.set_state(gst::State::Playing) {
                let _ = pipeline.set_state(gst::State::Null);
                return Err(HostError::Other(format!(
                    "gst set_state(Playing) failed: {e}"
                )));
            }
            if let Err(e) =
                wait_for_playing(&pipeline, gst::ClockTime::from_seconds(2), "gst appsrc")
            {
                let _ = pipeline.set_state(gst::State::Null);
                return Err(e);
            }

            self.pipeline = Some(pipeline);
            self.appsrc = Some(appsrc);
            self.appsink = Some(appsink);
            self.enc_elem = enc_elem;
            self.width = width;
            self.height = height;
            self.fps = fps;
            self.pending_config = None;
            self.framer = AnnexBFramer::new(self.codec)
                .map_err(|e| HostError::Other(format!("AnnexBFramer reset: {e}")))?;
            Ok(())
        }

        fn teardown(&mut self) {
            if let Some(p) = self.pipeline.take() {
                let _ = p.set_state(gst::State::Null);
            }
            self.appsrc = None;
            self.appsink = None;
            self.enc_elem = None;
            self.pending_config = None;
        }

        fn update_bitrate(&mut self, bitrate_bps: u32) {
            let clamped = bitrate_bps.clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS);
            if self.bitrate_bps.abs_diff(clamped) < 100_000 {
                return;
            }
            self.bitrate_bps = clamped;
            if let Some(enc) = &self.enc_elem
                && enc.has_property("bitrate")
            {
                enc.set_property_from_str("bitrate", &(clamped / 1000).to_string());
            }
        }

        fn send_force_key_unit(&self) {
            if let Some(sink) = &self.appsink
                && let Some(pad) = sink.static_pad("sink")
            {
                let ev = gst_video::UpstreamForceKeyUnitEvent::builder()
                    .all_headers(true)
                    .build();
                let _ = pad.push_event(ev);
            }
        }

        /// Push a BGRA frame into GStreamer and pull the encoded access unit.
        pub fn encode_bgra(
            &mut self,
            bgra: &[u8],
            params: EncodeFrameParams,
        ) -> Result<Option<EncodedPacket>, HostError> {
            if self.pipeline.is_none()
                || self.width != params.width
                || self.height != params.height
                || self.fps != params.fps
            {
                self.rebuild_pipeline(params.width, params.height, params.fps)?;
            }
            if let Some(bus) = self.pipeline.as_ref().and_then(|p| p.bus())
                && let Some(msg) = bus.pop_filtered(&[gst::MessageType::Error])
                && let gst::MessageView::Error(err) = msg.view()
            {
                let detail = err.error().to_string();
                self.teardown();
                return Err(HostError::Other(format!(
                    "gst appsrc pipeline error: {detail}"
                )));
            }
            self.update_bitrate(params.bitrate_bps);
            if params.force_idr {
                self.send_force_key_unit();
            }

            let mut buf = gst::Buffer::from_mut_slice(bgra.to_vec());
            if let Some(buf_ref) = buf.get_mut() {
                buf_ref.set_pts(gst::ClockTime::from_useconds(params.pts_us));
            }

            let appsrc = self
                .appsrc
                .as_ref()
                .ok_or_else(|| HostError::Other("gst appsrc unavailable".to_owned()))?;
            appsrc
                .push_buffer(buf)
                .map_err(|e| HostError::Other(format!("gst appsrc push_buffer: {e:?}")))?;

            let appsink = self
                .appsink
                .as_ref()
                .ok_or_else(|| HostError::Other("gst appsink unavailable".to_owned()))?;
            let Some(sample) = appsink.try_pull_sample(gst::ClockTime::from_mseconds(50)) else {
                return Ok(None);
            };
            let Some(out_buf) = sample.buffer() else {
                return Ok(None);
            };
            let map = out_buf
                .map_readable()
                .map_err(|e| HostError::Other(format!("gst buffer map_readable: {e}")))?;

            let framed = self
                .framer
                .push_annex_b(map.as_slice())
                .map_err(|e| HostError::Other(format!("gst AVCC/HVCC framing: {e}")))?;

            if framed.data.is_empty() {
                if framed.config.is_some() {
                    self.pending_config = framed.config;
                }
                return Ok(None);
            }

            let config = framed.config.or_else(|| self.pending_config.take());
            let is_key =
                framed.is_keyframe || !out_buf.flags().contains(gst::BufferFlags::DELTA_UNIT);
            let frame_type = if is_key {
                FrameType::VideoKey
            } else {
                FrameType::VideoDelta
            };

            Ok(Some(EncodedPacket {
                config,
                frame_type,
                data: framed.data,
                pts_us: params.pts_us,
                width_px: params.width,
                height_px: params.height,
                is_hevc: self.codec == CodecKind::Hvc1,
            }))
        }
    }

    impl Drop for GstAppsrcEncoder {
        fn drop(&mut self) {
            self.teardown();
        }
    }

    /// Parameters for [`run_pipewire_hw_pipeline`].
    pub struct PipeWireHwConfig {
        /// Optional PipeWire remote FD returned by `ScreenCast.OpenPipeWireRemote`.
        pub pw_fd: Option<OwnedFd>,
        /// Target PipeWire node ID.
        pub node_id: u32,
        /// Negotiated wire codec (`Avc1` or `Hvc1`).
        pub codec: CodecKind,
        /// GStreamer hardware encoder element factory name.
        pub factory: &'static str,
        /// Initial stream width in pixels.
        pub initial_w: u32,
        /// Initial stream height in pixels.
        pub initial_h: u32,
        /// Optional logical stream dimensions from the portal (`PortalStreamInfo.size`).
        pub portal_logical_size: Option<(f64, f64)>,
        /// Optional known backing scale factor (e.g. from EIS `Region.scale`).
        pub known_scale: Option<f32>,
        /// Stream window origin `(x, y)` in logical coordinates.
        pub window_origin: (f64, f64),
        /// Window title for emitted `Geometry` updates.
        pub title: String,
        /// Whether this stream is running in-place (`degraded_inplace`).
        pub degraded_inplace: bool,
        /// Capabilities advertised in emitted `Geometry` updates.
        pub capabilities: WindowCapabilities,
    }

    /// Run a zero-copy Wayland `pipewiresrc` DMA-BUF → VA-API/NVENC → `appsink` loop on a
    /// dedicated thread, signaling startup readiness on `startup_tx` once the pipeline reaches
    /// `Playing` (so callers can fall back cleanly on failure) and emitting framed packets via
    /// `emitter`.
    pub fn run_pipewire_hw_pipeline(
        cfg: PipeWireHwConfig,
        control: Arc<StreamControlState>,
        mut emitter: FrameEmitter,
        startup_tx: std_mpsc::Sender<Result<(), HostError>>,
    ) -> Result<(), HostError> {
        let PipeWireHwConfig {
            pw_fd,
            node_id,
            codec,
            factory,
            initial_w,
            initial_h,
            portal_logical_size,
            known_scale,
            window_origin,
            title,
            degraded_inplace,
            capabilities,
        } = cfg;
        let fail_startup = |err: HostError| -> Result<(), HostError> {
            let msg = err.to_string();
            let _ = startup_tx.send(Err(err));
            Err(HostError::Unavailable(msg))
        };

        if let Err(e) = ensure_init() {
            return fail_startup(e);
        }
        let bitrate_kbps = (control.bitrate_bps.load(Ordering::Relaxed) / 1000).max(500);
        let enc_frag = build_gst_encoder_fragment(factory, codec, bitrate_kbps);
        let fd_clause = match &pw_fd {
            Some(fd) => format!("fd={}", fd.as_raw_fd()),
            None => String::new(),
        };
        let desc = format!(
            "pipewiresrc {fd_clause} path={node_id} do-timestamp=true keepalive-time=1000 \
             ! videoconvert ! {enc_frag} \
             ! appsink name=sink sync=false max-buffers=2 drop=true"
        );
        let elem = match gst::parse::launch(&desc) {
            Ok(e) => e,
            Err(e) => {
                return fail_startup(HostError::Other(format!(
                    "gst pipewiresrc launch failed: {e}"
                )));
            }
        };
        let pipeline = match elem.dynamic_cast::<gst::Pipeline>() {
            Ok(p) => p,
            Err(_) => {
                return fail_startup(HostError::Other("gst element is not a Pipeline".to_owned()));
            }
        };
        let Some(appsink) = pipeline
            .by_name("sink")
            .and_then(|e| e.dynamic_cast::<gst_app::AppSink>().ok())
        else {
            return fail_startup(HostError::Other(
                "missing appsink in pipewiresrc pipeline".to_owned(),
            ));
        };
        let enc_elem = pipeline.by_name("enc");

        if let Err(e) = pipeline.set_state(gst::State::Playing) {
            let _ = pipeline.set_state(gst::State::Null);
            return fail_startup(HostError::Other(format!(
                "gst pipewiresrc Playing failed: {e}"
            )));
        }
        if let Err(e) = wait_for_playing(
            &pipeline,
            gst::ClockTime::from_seconds(3),
            "gst pipewiresrc",
        ) {
            let _ = pipeline.set_state(gst::State::Null);
            return fail_startup(e);
        }

        let mut framer = match AnnexBFramer::new(codec) {
            Ok(f) => f,
            Err(e) => {
                let _ = pipeline.set_state(gst::State::Null);
                return fail_startup(HostError::Other(format!("AnnexBFramer init: {e}")));
            }
        };

        // Pipeline has reached Playing: notify caller that HW zero-copy startup succeeded.
        let _ = startup_tx.send(Ok(()));

        let mut cur_w = initial_w.max(2);
        let mut cur_h = initial_h.max(2);
        let mut last_bitrate = control.bitrate_bps.load(Ordering::Relaxed);
        let mut pending_config: Option<VideoConfigPayload> = None;
        let mut sent_geom = false;
        let mut sticky_scale = known_scale.filter(|&s| s.is_finite() && s > 1.0);
        let start = std::time::Instant::now();
        let bus = pipeline.bus();

        while !control.is_stopped() {
            if let Some(ref b) = bus
                && let Some(msg) = b.pop_filtered(&[gst::MessageType::Error, gst::MessageType::Eos])
            {
                match msg.view() {
                    gst::MessageView::Error(err) => {
                        let detail = err.error().to_string();
                        tracing::warn!(error = %detail, "GStreamer pipewiresrc bus error");
                        if let Ok(ef) =
                            Frame::error(format!("GStreamer pipeline error: {detail}"), false)
                        {
                            let _ = emitter.emit_control_frame(ef);
                        }
                        break;
                    }
                    gst::MessageView::Eos(..) => {
                        if let Ok(closed) = Frame::closed(REASON_WINDOW_CLOSED) {
                            let _ = emitter.emit_control_frame(closed);
                        }
                        break;
                    }
                    _ => {}
                }
            }

            if control.take_force_idr()
                && let Some(pad) = appsink.static_pad("sink")
            {
                let ev = gst_video::UpstreamForceKeyUnitEvent::builder()
                    .all_headers(true)
                    .build();
                let _ = pad.push_event(ev);
            }
            let target_bps = control.bitrate_bps.load(Ordering::Relaxed);
            if last_bitrate.abs_diff(target_bps) >= 100_000 {
                last_bitrate = target_bps;
                if let Some(enc) = &enc_elem
                    && enc.has_property("bitrate")
                {
                    enc.set_property_from_str("bitrate", &(target_bps / 1000).to_string());
                }
            }

            let Some(sample) = appsink.try_pull_sample(gst::ClockTime::from_mseconds(50)) else {
                continue;
            };
            let prev_dims = (cur_w, cur_h);
            if let Some(caps) = sample.caps()
                && let Some(s) = caps.structure(0)
            {
                if let Ok(w) = s.get::<i32>("width")
                    && w > 0
                {
                    cur_w = w as u32;
                }
                if let Ok(h) = s.get::<i32>("height")
                    && h > 0
                {
                    cur_h = h as u32;
                }
            }
            let Some(buf) = sample.buffer() else {
                continue;
            };
            let Ok(map) = buf.map_readable() else {
                continue;
            };
            let Ok(framed) = framer.push_annex_b(map.as_slice()) else {
                continue;
            };
            if framed.data.is_empty() {
                if framed.config.is_some() {
                    pending_config = framed.config;
                }
                continue;
            }
            let config = framed.config.or_else(|| pending_config.take());
            let is_key = framed.is_keyframe || !buf.flags().contains(gst::BufferFlags::DELTA_UNIT);
            let pts_us = start.elapsed().as_micros() as u64;
            let (logical_w, logical_h, eff_scale) =
                super::compute_logical_and_scale(cur_w, cur_h, portal_logical_size, sticky_scale);
            if sticky_scale.is_none() && eff_scale > 1.0 {
                sticky_scale = Some(eff_scale);
            }
            emitter.set_flags_state(eff_scale, degraded_inplace, ControlMode::Hid);
            let pkt = EncodedPacket {
                config,
                frame_type: if is_key {
                    FrameType::VideoKey
                } else {
                    FrameType::VideoDelta
                },
                data: framed.data,
                pts_us,
                width_px: cur_w,
                height_px: cur_h,
                is_hevc: codec == CodecKind::Hvc1,
            };
            if !emitter.emit_packet(pkt, logical_w, logical_h) {
                break;
            }
            if !sent_geom || prev_dims != (cur_w, cur_h) {
                sent_geom = true;
                let geom = GeometryPayload {
                    logical_w,
                    logical_h,
                    window_x: window_origin.0,
                    window_y: window_origin.1,
                    scale: eff_scale,
                    clamped: false,
                    title: title.clone(),
                    focused: true,
                    control_mode: ControlMode::Hid,
                    degraded_inplace,
                    capabilities,
                };
                if let Ok(gf) = Frame::geometry(&geom)
                    && !emitter.emit_control_frame(gf)
                {
                    break;
                }
            }
        }

        let _ = pipeline.set_state(gst::State::Null);
        drop(pw_fd);
        Ok(())
    }
}

/// Derive consistent `(logical_w, logical_h, scale)` from physical buffer dimensions `(phys_w, phys_h)`,
/// optional portal logical size `(portal_w, portal_h)`, and an optional known HiDPI scale
/// (e.g. from EIS `Region.scale` or a previously detected scale).
#[must_use]
pub fn compute_logical_and_scale(
    phys_w: u32,
    phys_h: u32,
    portal_logical_size: Option<(f64, f64)>,
    known_scale: Option<f32>,
) -> (f64, f64, f32) {
    let pw = f64::from(phys_w.max(1));
    let ph = f64::from(phys_h.max(1));
    if let Some(s) = known_scale
        && s.is_finite()
        && s > 1.0
    {
        let scale = s.clamp(1.0, 4.0);
        return (pw / f64::from(scale), ph / f64::from(scale), scale);
    }
    if let Some((lw, lh)) = portal_logical_size
        && lw >= 1.0
        && lh >= 1.0
    {
        let ratio_w = pw / lw;
        let ratio_h = ph / lh;
        // Treat matching aspect ratio within 5% as the same logical window at scale = ratio.
        let aspect_close = (ratio_w - ratio_h).abs() / ratio_w.max(ratio_h).max(1.0) <= 0.05;
        if aspect_close && ratio_w >= 1.0 {
            let scale = (ratio_w as f32).clamp(1.0, 4.0);
            return (pw / f64::from(scale), ph / f64::from(scale), scale);
        }
    }
    (pw, ph, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_bgra(width: u32, height: u32, seed: u8) -> RawFrame {
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                data.push(((x + u32::from(seed)) & 0xFF) as u8);
                data.push(((y * 2 + u32::from(seed)) & 0xFF) as u8);
                data.push((((x ^ y) + u32::from(seed)) & 0xFF) as u8);
                data.push(0xFF);
            }
        }
        RawFrame {
            width,
            height,
            stride: width * 4,
            format: PixelFormat::Bgra,
            data,
            pts_us: 16_666,
            logical_w: f64::from(width),
            logical_h: f64::from(height),
        }
    }

    #[test]
    fn scaled_even_dimensions_caps_and_aligns() {
        assert_eq!(scaled_even_dimensions(1921, 1081, 2560), (1920, 1080));
        assert_eq!(scaled_even_dimensions(3840, 2160, 1440), (1440, 810));
        assert_eq!(scaled_even_dimensions(1, 1, 1440), (2, 2));
    }

    #[test]
    fn openh264_encodes_synthetic_bgra_to_valid_avcc_and_idr() {
        let cfg = StreamConfig {
            codecs: vec![CodecKind::Avc1, CodecKind::Jpeg],
            prefer_hevc: false,
            allow_hevc: false,
            max_edge: 1440,
            fps: 30,
            scale: 1,
        };
        let control = StreamControlState::new(&cfg);
        let mut oh = OpenH264State::new(30, 2_000_000).expect("openh264 init");

        let f1 = synthetic_bgra(160, 120, 1);
        let pkt1 = oh
            .encode_bgra(
                &f1.data,
                EncodeFrameParams {
                    width: 160,
                    height: 120,
                    pts_us: 0,
                    fps: 30,
                    bitrate_bps: 2_000_000,
                    force_idr: control.take_force_idr(),
                },
            )
            .expect("first frame encode")
            .expect("first packet");
        assert_eq!(pkt1.frame_type, FrameType::VideoKey);
        assert!(!pkt1.data.is_empty());
        let vcfg = pkt1.config.expect("first IDR must emit VideoConfig");
        assert!(vcfg.codec.starts_with("avc1."), "got {}", vcfg.codec);
        assert_eq!(vcfg.extradata.first().copied(), Some(1), "avcC version 1");

        // Second frame with no forced IDR produces a delta frame.
        let f2 = synthetic_bgra(160, 120, 2);
        let pkt2 = oh
            .encode_bgra(
                &f2.data,
                EncodeFrameParams {
                    width: 160,
                    height: 120,
                    pts_us: 33_333,
                    fps: 30,
                    bitrate_bps: 2_000_000,
                    force_idr: false,
                },
            )
            .expect("second frame encode")
            .expect("second packet");
        assert!(!pkt2.data.is_empty());
        assert!(pkt2.config.is_none());

        // Forced IDR produces another keyframe.
        let f3 = synthetic_bgra(160, 120, 3);
        let pkt3 = oh
            .encode_bgra(
                &f3.data,
                EncodeFrameParams {
                    width: 160,
                    height: 120,
                    pts_us: 66_666,
                    fps: 30,
                    bitrate_bps: 2_000_000,
                    force_idr: true,
                },
            )
            .expect("forced IDR encode")
            .expect("third packet");
        assert_eq!(pkt3.frame_type, FrameType::VideoKey);
    }

    #[test]
    fn jpeg_fallback_encodes_valid_jpeg_markers() {
        let cfg = StreamConfig {
            codecs: vec![CodecKind::Jpeg],
            prefer_hevc: false,
            allow_hevc: false,
            max_edge: 1440,
            fps: 30,
            scale: 1,
        };
        let control = StreamControlState::new(&cfg);
        let mut enc = LinuxEncoder::new(&cfg, 2_000_000).expect("jpeg encoder");
        assert_eq!(enc.backend(), EncoderBackend::Jpeg);
        assert_eq!(enc.codec(), CodecKind::Jpeg);

        let frame = synthetic_bgra(64, 48, 7);
        let pkt = enc
            .encode(&frame, &control)
            .expect("jpeg encode")
            .expect("packet");
        assert_eq!(pkt.frame_type, FrameType::JpegFrame);
        assert!(pkt.data.len() > 4);
        assert_eq!(&pkt.data[..2], &[0xFF, 0xD8]);
        assert_eq!(&pkt.data[pkt.data.len() - 2..], &[0xFF, 0xD9]);
    }

    #[test]
    fn gst_encoder_fragment_omits_b_frames_on_low_power_vaapi() {
        let lp_h264 = build_gst_encoder_fragment("vah264lpenc", CodecKind::Avc1, 4000);
        assert!(!lp_h264.contains("b-frames"), "got {lp_h264}");
        assert!(lp_h264.contains("vah264lpenc name=enc bitrate=4000 rate-control=cbr"));

        let lp_h265 = build_gst_encoder_fragment("vah265lpenc", CodecKind::Hvc1, 4000);
        assert!(!lp_h265.contains("b-frames"), "got {lp_h265}");
        assert!(lp_h265.contains("h265parse"));

        let va_h264 = build_gst_encoder_fragment("vah264enc", CodecKind::Avc1, 4000);
        assert!(va_h264.contains("b-frames=0"), "got {va_h264}");

        let vaapi_legacy = build_gst_encoder_fragment("vaapih264enc", CodecKind::Avc1, 4000);
        assert!(vaapi_legacy.contains("max-bframes=0"), "got {vaapi_legacy}");

        let nvenc = build_gst_encoder_fragment("nvh264enc", CodecKind::Avc1, 4000);
        assert!(nvenc.contains("zerolatency=true"), "got {nvenc}");
    }

    #[test]
    fn runtime_fallback_transitions_backend_and_codec_to_jpeg_and_openh264() {
        let cfg = StreamConfig {
            codecs: vec![CodecKind::Avc1, CodecKind::Jpeg],
            prefer_hevc: false,
            allow_hevc: false,
            max_edge: 1440,
            fps: 30,
            scale: 1,
        };
        let control = StreamControlState::new(&cfg);
        let mut enc = LinuxEncoder::new(&cfg, 2_000_000).expect("encoder");

        // Simulate HW failure falling back to OpenH264.
        enc.fallback_after_hw_failure(30, 2_000_000);
        assert_eq!(enc.backend(), EncoderBackend::Openh264);
        assert_eq!(enc.codec(), CodecKind::Avc1);

        // Simulate OpenH264 runtime failure falling back to JPEG.
        enc.fallback_to_jpeg();
        assert_eq!(enc.backend(), EncoderBackend::Jpeg);
        assert_eq!(enc.codec(), CodecKind::Jpeg);

        let frame = synthetic_bgra(64, 48, 3);
        let pkt = enc
            .encode(&frame, &control)
            .expect("jpeg encode after fallback")
            .expect("jpeg packet");
        assert_eq!(pkt.frame_type, FrameType::JpegFrame);
        assert_eq!(&pkt.data[..2], &[0xFF, 0xD8]);
    }

    #[test]
    fn frame_emitter_skips_empty_media_packets() {
        let cfg = StreamConfig {
            codecs: vec![CodecKind::Avc1],
            prefer_hevc: false,
            allow_hevc: false,
            max_edge: 1440,
            fps: 30,
            scale: 1,
        };
        let control = StreamControlState::new(&cfg);
        let (tx, mut rx) = mpsc::channel(4);
        let mut emitter = FrameEmitter::new(tx, control, 1.0, true, ControlMode::Hid);

        let empty_pkt = EncodedPacket {
            config: Some(VideoConfigPayload {
                codec: "avc1.42E01E".to_owned(),
                extradata: vec![1, 0x42, 0xE0, 0x1E],
            }),
            frame_type: FrameType::VideoKey,
            data: Vec::new(),
            pts_us: 1000,
            width_px: 160,
            height_px: 120,
            is_hevc: false,
        };
        assert!(emitter.emit_packet(empty_pkt, 160.0, 120.0));

        // Only VideoConfig should be emitted; the 0-byte VideoKey must be skipped.
        let first = rx.try_recv().expect("VideoConfig emitted");
        assert_eq!(first.header.frame_type, FrameType::VideoConfig);
        assert!(
            rx.try_recv().is_err(),
            "0-byte VideoKey must not be emitted"
        );
    }

    #[test]
    fn compute_logical_and_scale_handles_hidpi_and_known_scale() {
        // 2x HiDPI from portal logical size 800x600 vs physical 1600x1200.
        let (lw, lh, s) = compute_logical_and_scale(1600, 1200, Some((800.0, 600.0)), None);
        assert!((lw - 800.0).abs() < 0.01);
        assert!((lh - 600.0).abs() < 0.01);
        assert!((s - 2.0).abs() < 0.01);

        // Known EIS scale 2.0 persists even if window resized to 1000x800 physical.
        let (lw2, lh2, s2) = compute_logical_and_scale(1000, 800, Some((800.0, 600.0)), Some(2.0));
        assert!((lw2 - 500.0).abs() < 0.01);
        assert!((lh2 - 400.0).abs() < 0.01);
        assert!((s2 - 2.0).abs() < 0.01);

        // Without portal size or known scale, defaults to 1.0.
        let (lw3, lh3, s3) = compute_logical_and_scale(1280, 720, None, None);
        assert!((lw3 - 1280.0).abs() < 0.01);
        assert!((lh3 - 720.0).abs() < 0.01);
        assert!((s3 - 1.0).abs() < 0.01);
    }
}
