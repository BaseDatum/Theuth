//! macOS VideoToolbox hardware H.264/HEVC encoder (`VTCompressionSession`)
//! with CPU JPEG fallback (`image` crate, quality 75) emitting 32-byte wire
//! frames per `crates/winstream/src/frame.rs` (design 240 §2.1, §3.4, §3.6).

use std::ffi::c_void;
use std::io::Cursor;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use bytes::Bytes;
use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFMutableDictionary, CFNumber, CFRetained, CFString, CFType,
    kCFBooleanFalse, kCFBooleanTrue, kCFTypeDictionaryKeyCallBacks,
    kCFTypeDictionaryValueCallBacks,
};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMTime,
    kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms, kCMSampleAttachmentKey_NotSync,
    kCMTimeInvalid, kCMVideoCodecType_H264, kCMVideoCodecType_HEVC,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVPixelFormatType_32BGRA,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionSetProperty,
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AllowOpenGOP,
    kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_EnableLTR,
    kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxFrameDelayCount,
    kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, kVTCompressionPropertyKey_ProfileLevel,
    kVTCompressionPropertyKey_RealTime, kVTEncodeFrameOptionKey_ForceKeyFrame,
    kVTProfileLevel_H264_High_AutoLevel, kVTProfileLevel_HEVC_Main_AutoLevel,
    kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder,
    kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
};

use crate::frame::{
    CodecKind, Frame, FrameFlags, FrameHeader, FrameType, VideoConfigPayload, WIRE_VERSION,
};
use crate::host::{ControlMode, EncoderBackend, HostError};

/// JPEG quality used for the software fallback path (§2.1).
const JPEG_QUALITY: u8 = 75;
/// Minimum encoder bitrate floor in bits per second (`500 kbps`, §3.6).
const MIN_BITRATE_BPS: u32 = 500_000;
/// Maximum encoder bitrate ceiling in bits per second (`24 Mbps`).
const MAX_BITRATE_BPS: u32 = 24_000_000;
/// Consecutive VideoToolbox resize/rebuild failures before explicitly transitioning to JPEG.
const MAX_VT_REBUILD_FAILURES: u32 = 3;

/// Per-frame metadata attached to each `encode_image_buffer` call and propagated into
/// the emitted [`FrameHeader`].
#[derive(Clone, Copy, Debug)]
pub struct EncodeFrameMeta {
    /// Physical encoded pixel width.
    pub width_px: u16,
    /// Physical encoded pixel height.
    pub height_px: u16,
    /// Logical window width in points.
    pub logical_w: u16,
    /// Logical window height in points.
    pub logical_h: u16,
    /// Backing scale factor (`1.0` or `2.0`).
    pub scale: f32,
    /// True when streaming in-place without a virtual display.
    pub degraded_inplace: bool,
    /// Active input control mode.
    pub control_mode: ControlMode,
}

impl EncodeFrameMeta {
    fn to_flags(self, codec: CodecKind) -> FrameFlags {
        let mut flags = FrameFlags::NONE;
        if codec == CodecKind::Hvc1 {
            flags = flags.with(FrameFlags::CODEC_HEVC);
        }
        if self.scale > 1.0 {
            flags = flags.with(FrameFlags::HIDPI_2X);
        }
        if self.degraded_inplace {
            flags = flags.with(FrameFlags::DEGRADED_INPLACE);
        }
        if self.control_mode == ControlMode::Hid {
            flags = flags.with(FrameFlags::CONTROL_HID);
        }
        flags
    }
}

/// Callback sink invoked for every encoded wire frame (`VideoConfig`, `VideoKey`,
/// `VideoDelta`, or `JpegFrame`).
pub type FrameSink = Arc<dyn Fn(Frame) + Send + Sync>;

/// Callback invoked when the encoder transitions codec/backend at runtime
/// (e.g. VideoToolbox rebuild failure falling back to JPEG) so the host can
/// update `ActiveWindow` capabilities and emit a fresh `Geometry (0x05)` frame.
pub type CodecChangeCallback = Arc<dyn Fn(CodecKind, EncoderBackend) + Send + Sync>;

const fn codec_to_u8(codec: CodecKind) -> u8 {
    match codec {
        CodecKind::Avc1 => 0,
        CodecKind::Hvc1 => 1,
        CodecKind::Jpeg => 2,
    }
}

const fn codec_from_u8(raw: u8) -> CodecKind {
    match raw {
        1 => CodecKind::Hvc1,
        2 => CodecKind::Jpeg,
        _ => CodecKind::Avc1,
    }
}

/// Shared state owned by the encoder via a raw heap pointer (`Box::into_raw`) and passed
/// to the VideoToolbox C output callback.
///
/// Using `NonNull<OutputState>` instead of `Box<OutputState>` avoids violating Rust's
/// `Box` `noalias` uniqueness invariant when `MacEncoder` is moved by value while a
/// VideoToolbox session holds `refcon`.
///
/// Lifetime invariant: `VTCompressionSession::complete_frames` + `invalidate` are ALWAYS
/// called in `MacEncoder::teardown_vt_session` before `OutputState` is reclaimed in `Drop`.
struct OutputState {
    codec: AtomicU8,
    sink: FrameSink,
    gop_id: AtomicU32,
    seq: AtomicU32,
    last_extradata: std::sync::Mutex<Option<Vec<u8>>>,
    last_video_config: std::sync::Mutex<Option<Frame>>,
}

impl OutputState {
    fn codec(&self) -> CodecKind {
        codec_from_u8(self.codec.load(Ordering::Acquire))
    }

    fn set_codec(&self, codec: CodecKind) {
        self.codec.store(codec_to_u8(codec), Ordering::Release);
    }

    fn next_seq(&self) -> u32 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    fn bump_gop(&self) -> u32 {
        self.gop_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn current_gop(&self) -> u32 {
        self.gop_id.load(Ordering::Relaxed)
    }

    fn clear_extradata(&self) {
        if let Ok(mut guard) = self.last_extradata.lock() {
            *guard = None;
        }
    }

    fn clear_video_config(&self) {
        self.clear_extradata();
        if let Ok(mut guard) = self.last_video_config.lock() {
            *guard = None;
        }
    }
}

/// Boxed per-frame context passed through `sourceFrameRefCon` to `vt_output_callback`.
struct PendingFrameCtx {
    pts_us: u64,
    meta: EncodeFrameMeta,
}

/// macOS video encoder supporting VideoToolbox H.264/HEVC with automatic JPEG fallback.
pub struct MacEncoder {
    codec: CodecKind,
    backend: EncoderBackend,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    force_idr: AtomicBool,
    consecutive_vt_rebuild_failures: u32,
    on_codec_change: Option<CodecChangeCallback>,
    session: Option<CFRetained<VTCompressionSession>>,
    /// Owned via `Box::into_raw`; reclaimed in `Drop` strictly after `teardown_vt_session()`.
    output_state: NonNull<OutputState>,
}

// SAFETY: `VTCompressionSession` is thread-safe when access is serialized behind `&mut self`
// (or a `Mutex<MacEncoder>`), and `OutputState` is `Send + Sync` (all fields use atomics/mutexes).
unsafe impl Send for MacEncoder {}

impl MacEncoder {
    /// Create a new encoder for `codec` at `(width, height)` and `fps`.
    ///
    /// If VideoToolbox session creation fails for H.264/HEVC, returns an error so the caller
    /// can either retry with `Avc1` or fall back cleanly to `CodecKind::Jpeg`.
    pub fn new(
        codec: CodecKind,
        width: u32,
        height: u32,
        fps: u32,
        sink: FrameSink,
    ) -> Result<Self, HostError> {
        let width = align_even(width);
        let height = align_even(height);
        let fps = fps.clamp(1, 120);
        let bitrate_bps = default_bitrate_bps(width, height, fps, codec);

        let raw_state = Box::into_raw(Box::new(OutputState {
            codec: AtomicU8::new(codec_to_u8(codec)),
            sink,
            gop_id: AtomicU32::new(0),
            seq: AtomicU32::new(1),
            last_extradata: std::sync::Mutex::new(None),
            last_video_config: std::sync::Mutex::new(None),
        }));
        // SAFETY: `Box::into_raw` never returns a null pointer.
        let output_state = unsafe { NonNull::new_unchecked(raw_state) };

        let mut enc = Self {
            codec,
            backend: if codec == CodecKind::Jpeg {
                EncoderBackend::Jpeg
            } else {
                EncoderBackend::Videotoolbox
            },
            width,
            height,
            fps,
            bitrate_bps,
            force_idr: AtomicBool::new(true),
            consecutive_vt_rebuild_failures: 0,
            on_codec_change: None,
            session: None,
            output_state,
        };

        if codec != CodecKind::Jpeg {
            enc.rebuild_vt_session_for(width, height, bitrate_bps)?;
        }

        Ok(enc)
    }

    fn output_state(&self) -> &OutputState {
        // SAFETY: `self.output_state` is valid for the entire lifetime of `self` and only
        // reclaimed in `Drop` after `teardown_vt_session()`.
        unsafe { self.output_state.as_ref() }
    }

    /// Register a callback invoked whenever the encoder transitions codec/backend at runtime.
    pub fn set_on_codec_change(&mut self, cb: CodecChangeCallback) {
        self.on_codec_change = Some(cb);
    }

    /// Active wire codec (`Avc1`, `Hvc1`, or `Jpeg`).
    #[must_use]
    pub const fn codec(&self) -> CodecKind {
        self.codec
    }

    /// Active encoder backend (`Videotoolbox` or `Jpeg`).
    #[must_use]
    pub const fn backend(&self) -> EncoderBackend {
        self.backend
    }

    /// Return the most recently emitted `VideoConfig (0x01)` frame, if any.
    #[must_use]
    pub fn latest_video_config(&self) -> Option<Frame> {
        self.output_state()
            .last_video_config
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Schedule an immediate IDR keyframe on the next encoded frame and clear cached
    /// extradata so the forced IDR always emits a fresh `VideoConfig (0x01)` first.
    pub fn request_idr(&self) {
        self.output_state().clear_extradata();
        self.force_idr.store(true, Ordering::Release);
    }

    /// Dynamically switch this encoder to `target` codec (e.g. when a new subscriber
    /// requires a lower common codec such as `Avc1` or `Jpeg`).
    pub fn switch_codec(
        &mut self,
        target: CodecKind,
    ) -> Result<(CodecKind, EncoderBackend), HostError> {
        if self.codec == target {
            self.request_idr();
            return Ok((self.codec, self.backend));
        }
        if target == CodecKind::Jpeg {
            self.teardown_vt_session();
            self.codec = CodecKind::Jpeg;
            self.backend = EncoderBackend::Jpeg;
            self.consecutive_vt_rebuild_failures = 0;
            self.output_state().set_codec(CodecKind::Jpeg);
            self.output_state().clear_video_config();
            return Ok((self.codec, self.backend));
        }

        let new_bitrate = default_bitrate_bps(self.width, self.height, self.fps, target);
        let prev_codec = self.codec;
        let prev_backend = self.backend;
        self.teardown_vt_session();
        self.codec = target;
        self.backend = EncoderBackend::Videotoolbox;
        self.output_state().set_codec(target);
        if let Err(err) = self.rebuild_vt_session_for(self.width, self.height, new_bitrate) {
            self.codec = prev_codec;
            self.backend = prev_backend;
            self.output_state().set_codec(prev_codec);
            if prev_codec != CodecKind::Jpeg {
                let _ = self.rebuild_vt_session_for(self.width, self.height, self.bitrate_bps);
            }
            return Err(err);
        }
        Ok((self.codec, self.backend))
    }

    /// Update target frame rate (affects VideoToolbox expected frame rate & keyframe interval).
    pub fn set_fps(&mut self, fps: u32) {
        let fps = fps.clamp(1, 120);
        if self.fps == fps {
            return;
        }
        self.fps = fps;
        if let Some(ref session) = self.session {
            apply_fps_properties(session, fps);
        }
    }

    /// Dynamically adjust average bitrate by `factor` (e.g. `0.75` on backpressure drop,
    /// `1.10` on recovery) within `[500 kbps, 24 Mbps]` (§3.6).
    pub fn scale_bitrate(&mut self, factor: f32) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let next = ((self.bitrate_bps as f64) * f64::from(factor))
            .round()
            .clamp(f64::from(MIN_BITRATE_BPS), f64::from(MAX_BITRATE_BPS))
            as u32;
        self.set_bitrate(next);
    }

    /// Set absolute average bitrate in bits per second.
    pub fn set_bitrate(&mut self, bps: u32) {
        let clamped = bps.clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS);
        self.bitrate_bps = clamped;
        if let Some(ref session) = self.session {
            set_session_i32(
                session,
                unsafe { kVTCompressionPropertyKey_AverageBitRate },
                clamped as i32,
            );
        }
    }

    /// Encode one captured `CVImageBuffer` (zero-copy from ScreenCaptureKit or synthetic test buffer).
    pub fn encode_image_buffer(
        &mut self,
        image_buffer: &CVImageBuffer,
        pts_us: u64,
        meta: EncodeFrameMeta,
    ) -> Result<(), HostError> {
        if self.codec == CodecKind::Jpeg {
            return self.encode_jpeg(image_buffer, pts_us, meta);
        }

        let buf_w = align_even(CVPixelBufferGetWidth(image_buffer) as u32);
        let buf_h = align_even(CVPixelBufferGetHeight(image_buffer) as u32);
        if buf_w != self.width || buf_h != self.height || self.session.is_none() {
            let new_bitrate = default_bitrate_bps(buf_w, buf_h, self.fps, self.codec);
            if let Err(err) = self.rebuild_vt_session_for(buf_w, buf_h, new_bitrate) {
                self.consecutive_vt_rebuild_failures =
                    self.consecutive_vt_rebuild_failures.saturating_add(1);
                if self.consecutive_vt_rebuild_failures >= MAX_VT_REBUILD_FAILURES {
                    tracing::warn!(
                        error = %err,
                        width = buf_w,
                        height = buf_h,
                        "VideoToolbox rebuild failed repeatedly; transitioning stream explicitly to JPEG"
                    );
                    self.transition_to_jpeg(buf_w, buf_h);
                    return self.encode_jpeg(image_buffer, pts_us, meta);
                }
                return Err(err);
            }
        }

        let Some(ref session) = self.session else {
            return Err(HostError::Other(
                "VTCompressionSession unavailable for video encode".to_owned(),
            ));
        };

        let want_idr = self.force_idr.swap(false, Ordering::AcqRel);
        let frame_props = if want_idr {
            build_force_keyframe_dict()
        } else {
            None
        };

        let ctx = Box::into_raw(Box::new(PendingFrameCtx { pts_us, meta }));
        // SAFETY: `CMTime::new` is a plain value constructor.
        let pts = unsafe { CMTime::new(pts_us as i64, 1_000_000) };
        // SAFETY: `kCMTimeInvalid` is a CoreMedia static constant.
        let dur = unsafe { kCMTimeInvalid };
        let mut info_flags = VTEncodeInfoFlags(0);

        // SAFETY: `session` and `image_buffer` are valid live CF objects; `ctx` is owned by the
        // callback on success (or reclaimed immediately below if `encode_frame` returns an error).
        let status = unsafe {
            session.encode_frame(
                image_buffer,
                pts,
                dur,
                frame_props.as_deref(),
                ctx.cast::<c_void>(),
                &mut info_flags,
            )
        };
        if status != 0 {
            // SAFETY: VideoToolbox will not invoke the callback when `encode_frame` fails synchronously.
            unsafe { drop(Box::from_raw(ctx)) };
            tracing::warn!(
                status,
                "VTCompressionSessionEncodeFrame failed; requesting IDR"
            );
            self.force_idr.store(true, Ordering::Release);
            return Err(HostError::Other(format!(
                "VTCompressionSessionEncodeFrame failed with OSStatus {status}"
            )));
        }

        Ok(())
    }

    /// Flush all pending VideoToolbox frames synchronously (useful for tests & clean teardown).
    pub fn flush(&self) {
        if let Some(ref session) = self.session {
            // SAFETY: `kCMTimeInvalid` completes every pending frame before returning.
            let _ = unsafe { session.complete_frames(kCMTimeInvalid) };
        }
    }

    fn teardown_vt_session(&mut self) {
        if let Some(session) = self.session.take() {
            // SAFETY: Complete and invalidate synchronously before `output_state` can be dropped.
            unsafe {
                let _ = session.complete_frames(kCMTimeInvalid);
                session.invalidate();
            }
        }
    }

    fn transition_to_jpeg(&mut self, width: u32, height: u32) {
        self.teardown_vt_session();
        self.codec = CodecKind::Jpeg;
        self.backend = EncoderBackend::Jpeg;
        self.width = width;
        self.height = height;
        self.consecutive_vt_rebuild_failures = 0;
        self.output_state().set_codec(CodecKind::Jpeg);
        self.output_state().clear_video_config();
        if let Some(ref cb) = self.on_codec_change {
            cb(CodecKind::Jpeg, EncoderBackend::Jpeg);
        }
    }

    fn rebuild_vt_session_for(
        &mut self,
        width: u32,
        height: u32,
        bitrate_bps: u32,
    ) -> Result<(), HostError> {
        let codec_type = match self.codec {
            CodecKind::Avc1 => kCMVideoCodecType_H264,
            CodecKind::Hvc1 => kCMVideoCodecType_HEVC,
            CodecKind::Jpeg => return Ok(()),
        };

        let refcon = self.output_state.as_ptr().cast::<c_void>();

        // Create the replacement VTCompressionSession BEFORE committing width/height or
        // tearing down the old session so a failed resize never leaves stale committed dims.
        // Try low-latency rate control first; fall back to standard RC if rejected (§2.1).
        let session =
            create_vt_session(width, height, codec_type, true, refcon).or_else(|err| {
                tracing::debug!(
                    error = %err,
                    codec = ?self.codec,
                    "EnableLowLatencyRateControl rejected; retrying standard rate control"
                );
                create_vt_session(width, height, codec_type, false, refcon)
            })?;

        // Flush and invalidate the previous session before exposing the new one.
        self.teardown_vt_session();
        self.output_state().clear_video_config();
        self.force_idr.store(true, Ordering::Release);

        configure_vt_session(&session, self.codec, self.fps, bitrate_bps);

        // SAFETY: Pre-allocate encoder resources.
        let prep = unsafe { session.prepare_to_encode_frames() };
        if prep != 0 {
            tracing::debug!(
                status = prep,
                "VTCompressionSessionPrepareToEncodeFrames returned non-zero"
            );
        }

        self.width = width;
        self.height = height;
        self.bitrate_bps = bitrate_bps;
        self.consecutive_vt_rebuild_failures = 0;
        self.session = Some(session);
        Ok(())
    }

    fn encode_jpeg(
        &mut self,
        image_buffer: &CVImageBuffer,
        pts_us: u64,
        meta: EncodeFrameMeta,
    ) -> Result<(), HostError> {
        let jpeg_bytes = cv_pixel_buffer_to_jpeg(image_buffer, JPEG_QUALITY)?;
        let state = self.output_state();
        let header = FrameHeader {
            version: WIRE_VERSION,
            frame_type: FrameType::JpegFrame,
            flags: meta.to_flags(CodecKind::Jpeg),
            gop_id: state.current_gop(),
            seq: state.next_seq(),
            pts_us,
            width_px: meta.width_px,
            height_px: meta.height_px,
            logical_w: meta.logical_w,
            logical_h: meta.logical_h,
            payload_len: jpeg_bytes.len() as u32,
        };
        if let Ok(frame) = Frame::new(header, Bytes::from(jpeg_bytes)) {
            (state.sink)(frame);
        }
        Ok(())
    }
}

impl Drop for MacEncoder {
    fn drop(&mut self) {
        // Must complete & invalidate VTCompressionSession BEFORE `output_state` is reclaimed.
        self.teardown_vt_session();
        // SAFETY: `self.output_state` was allocated with `Box::into_raw` in `MacEncoder::new`
        // and `teardown_vt_session()` guarantees VideoToolbox can no longer access it.
        unsafe {
            drop(Box::from_raw(self.output_state.as_ptr()));
        }
    }
}

fn create_vt_session(
    width: u32,
    height: u32,
    codec_type: u32,
    low_latency_rc: bool,
    refcon: *mut c_void,
) -> Result<CFRetained<VTCompressionSession>, HostError> {
    let spec = build_encoder_spec_dict(low_latency_rc);
    let mut raw_session: *mut VTCompressionSession = ptr::null_mut();

    // SAFETY: Valid pointers and callback ABI matching `VTCompressionOutputCallback`.
    let status = unsafe {
        VTCompressionSession::create(
            None,
            width as i32,
            height as i32,
            codec_type,
            spec.as_deref(),
            None,
            None,
            Some(vt_output_callback),
            refcon,
            NonNull::from(&mut raw_session),
        )
    };
    if status != 0 || raw_session.is_null() {
        return Err(HostError::Other(format!(
            "VTCompressionSessionCreate failed (status={status}, low_latency={low_latency_rc})"
        )));
    }
    // SAFETY: `VTCompressionSessionCreate` returns a +1 retained session on success.
    Ok(unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw_session)) })
}

fn configure_vt_session(
    session: &VTCompressionSession,
    codec: CodecKind,
    fps: u32,
    bitrate_bps: u32,
) {
    // SAFETY: All `kVTCompressionPropertyKey_*` statics are valid VideoToolbox CFStrings.
    unsafe {
        set_session_bool(session, kVTCompressionPropertyKey_RealTime, true);
        set_session_bool(
            session,
            kVTCompressionPropertyKey_AllowFrameReordering,
            false,
        );
        set_session_bool(session, kVTCompressionPropertyKey_EnableLTR, false);
        set_session_bool(session, kVTCompressionPropertyKey_AllowOpenGOP, false);

        // Zero frame delay for lowest glass-to-glass latency.
        set_session_i32(session, kVTCompressionPropertyKey_MaxFrameDelayCount, 0);

        let profile = match codec {
            CodecKind::Avc1 => kVTProfileLevel_H264_High_AutoLevel,
            CodecKind::Hvc1 => kVTProfileLevel_HEVC_Main_AutoLevel,
            CodecKind::Jpeg => return,
        };
        let _ = VTSessionSetProperty(
            session.as_ref(),
            kVTCompressionPropertyKey_ProfileLevel,
            Some(profile.as_ref()),
        );

        set_session_i32(
            session,
            kVTCompressionPropertyKey_AverageBitRate,
            bitrate_bps as i32,
        );
    }
    apply_fps_properties(session, fps);
}

fn apply_fps_properties(session: &VTCompressionSession, fps: u32) {
    // SAFETY: Valid VideoToolbox property keys.
    unsafe {
        set_session_i32(
            session,
            kVTCompressionPropertyKey_ExpectedFrameRate,
            fps as i32,
        );
        set_session_i32(
            session,
            kVTCompressionPropertyKey_MaxKeyFrameInterval,
            (fps * 4) as i32,
        );
        set_session_f64(
            session,
            kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,
            4.0,
        );
    }
}

fn set_session_bool(session: &VTCompressionSession, key: &CFString, value: bool) {
    // SAFETY: `kCFBooleanTrue`/`kCFBooleanFalse` are valid CoreFoundation constants.
    let b = unsafe {
        if value {
            kCFBooleanTrue
        } else {
            kCFBooleanFalse
        }
    };
    if let Some(b) = b {
        // SAFETY: `session` is a valid `VTCompressionSession` (`VTSession` = `CFType`).
        let _ = unsafe { VTSessionSetProperty(session.as_ref(), key, Some(b.as_ref())) };
    }
}

fn set_session_i32(session: &VTCompressionSession, key: &CFString, value: i32) {
    let num = CFNumber::new_i32(value);
    // SAFETY: `session` is a valid `VTCompressionSession`.
    let _ = unsafe { VTSessionSetProperty(session.as_ref(), key, Some(num.as_ref())) };
}

fn set_session_f64(session: &VTCompressionSession, key: &CFString, value: f64) {
    let num = CFNumber::new_f64(value);
    // SAFETY: `session` is a valid `VTCompressionSession`.
    let _ = unsafe { VTSessionSetProperty(session.as_ref(), key, Some(num.as_ref())) };
}

fn build_encoder_spec_dict(low_latency_rc: bool) -> Option<CFRetained<CFDictionary>> {
    // SAFETY: Standard CFType dictionary callbacks for CFString -> CFBoolean entries.
    let dict = unsafe {
        CFMutableDictionary::new(
            None,
            2,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )
    }?;
    // SAFETY: Static CFString keys and CFBooleanTrue value.
    unsafe {
        if let Some(cf_true) = kCFBooleanTrue {
            CFMutableDictionary::set_value(
                Some(&dict),
                (kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder
                    as *const CFString)
                    .cast::<c_void>(),
                (cf_true as *const CFBoolean).cast::<c_void>(),
            );
            if low_latency_rc {
                CFMutableDictionary::set_value(
                    Some(&dict),
                    (kVTVideoEncoderSpecification_EnableLowLatencyRateControl as *const CFString)
                        .cast::<c_void>(),
                    (cf_true as *const CFBoolean).cast::<c_void>(),
                );
            }
        }
        Some(CFRetained::cast_unchecked::<CFDictionary>(dict))
    }
}

fn build_force_keyframe_dict() -> Option<CFRetained<CFDictionary>> {
    // SAFETY: Standard CFType dictionary callbacks.
    let dict = unsafe {
        CFMutableDictionary::new(
            None,
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )
    }?;
    // SAFETY: Static CFString key and CFBooleanTrue value.
    unsafe {
        if let Some(cf_true) = kCFBooleanTrue {
            CFMutableDictionary::set_value(
                Some(&dict),
                (kVTEncodeFrameOptionKey_ForceKeyFrame as *const CFString).cast::<c_void>(),
                (cf_true as *const CFBoolean).cast::<c_void>(),
            );
        }
        Some(CFRetained::cast_unchecked::<CFDictionary>(dict))
    }
}

/// VideoToolbox C output callback. Runs on VideoToolbox's internal encoder thread.
unsafe extern "C-unwind" fn vt_output_callback(
    output_callback_ref_con: *mut c_void,
    source_frame_ref_con: *mut c_void,
    status: i32,
    info_flags: VTEncodeInfoFlags,
    sample_buffer: *mut CMSampleBuffer,
) {
    let frame_ctx = if source_frame_ref_con.is_null() {
        None
    } else {
        // SAFETY: Matches `Box::into_raw` in `encode_image_buffer`.
        Some(unsafe { Box::from_raw(source_frame_ref_con.cast::<PendingFrameCtx>()) })
    };

    if output_callback_ref_con.is_null() {
        return;
    }
    if status != 0 || sample_buffer.is_null() {
        tracing::debug!(status, "VTCompressionSession callback error or null sample");
        return;
    }
    if (info_flags.0 & VTEncodeInfoFlags::FrameDropped.0) != 0 {
        return;
    }

    // SAFETY: `output_callback_ref_con` points to `MacEncoder::output_state`, which outlives the session.
    let state = unsafe { &*(output_callback_ref_con.cast::<OutputState>()) };
    // SAFETY: `sample_buffer` is a valid non-null `CMSampleBuffer` for the duration of this callback.
    let sample = unsafe { &*sample_buffer };

    let is_key = sample_is_keyframe(sample);
    let Some(au_bytes) = extract_sample_avcc_bytes(sample) else {
        return;
    };

    let (pts_us, meta) = match frame_ctx {
        Some(ctx) => (ctx.pts_us, ctx.meta),
        None => (
            0,
            EncodeFrameMeta {
                width_px: 0,
                height_px: 0,
                logical_w: 0,
                logical_h: 0,
                scale: 1.0,
                degraded_inplace: false,
                control_mode: ControlMode::Pid,
            },
        ),
    };
    let state_codec = state.codec();
    let flags = meta.to_flags(state_codec);

    let gop_id = if is_key {
        let new_gop = state.bump_gop();
        if let Some(extradata) = extract_codec_extradata(sample, state_codec) {
            let changed = state
                .last_extradata
                .lock()
                .ok()
                .map(|mut guard| {
                    let diff = guard.as_deref() != Some(extradata.as_slice());
                    if diff {
                        *guard = Some(extradata.clone());
                    }
                    diff
                })
                .unwrap_or(true);

            // Emit `VideoConfig (0x01)` before the first IDR, on any extradata change,
            // and on every forced IDR (where `request_idr` clears `last_extradata`).
            if changed || new_gop == 1 {
                let codec_str = format_rfc6381_codec(state_codec, &extradata);
                let cfg_payload = VideoConfigPayload {
                    codec: codec_str,
                    extradata,
                };
                let cfg_hdr = FrameHeader {
                    version: WIRE_VERSION,
                    frame_type: FrameType::VideoConfig,
                    flags,
                    gop_id: new_gop,
                    seq: state.next_seq(),
                    pts_us,
                    width_px: meta.width_px,
                    height_px: meta.height_px,
                    logical_w: meta.logical_w,
                    logical_h: meta.logical_h,
                    payload_len: 0,
                };
                if let Ok(cfg_frame) = Frame::video_config(cfg_hdr, &cfg_payload) {
                    if let Ok(mut guard) = state.last_video_config.lock() {
                        *guard = Some(cfg_frame.clone());
                    }
                    (state.sink)(cfg_frame);
                }
            }
        }
        new_gop
    } else {
        state.current_gop()
    };

    let header = FrameHeader {
        version: WIRE_VERSION,
        frame_type: if is_key {
            FrameType::VideoKey
        } else {
            FrameType::VideoDelta
        },
        flags,
        gop_id,
        seq: state.next_seq(),
        pts_us,
        width_px: meta.width_px,
        height_px: meta.height_px,
        logical_w: meta.logical_w,
        logical_h: meta.logical_h,
        payload_len: au_bytes.len() as u32,
    };

    if let Ok(frame) = Frame::new(header, Bytes::from(au_bytes)) {
        (state.sink)(frame);
    }
}

/// A `CMSampleBuffer` is a keyframe (sync sample) iff `kCMSampleAttachmentKey_NotSync`
/// is absent or `false`.
fn sample_is_keyframe(sample: &CMSampleBuffer) -> bool {
    // SAFETY: `sample` is a live `CMSampleBuffer`.
    let Some(attachments) = (unsafe { sample.sample_attachments_array(false) }) else {
        return true;
    };
    if attachments.count() == 0 {
        return true;
    }
    // SAFETY: Index 0 is valid when `count() > 0`; entries are `CFDictionaryRef`.
    let dict_ptr = unsafe { attachments.value_at_index(0) };
    if dict_ptr.is_null() {
        return true;
    }
    // SAFETY: Valid `CFDictionary` entry.
    let dict = unsafe { &*(dict_ptr.cast::<CFDictionary>()) };
    let val_ptr =
        unsafe { dict.value((kCMSampleAttachmentKey_NotSync as *const CFString).cast::<c_void>()) };
    if val_ptr.is_null() {
        return true;
    }
    // SAFETY: Value for `kCMSampleAttachmentKey_NotSync` is a `CFBoolean`.
    let val = unsafe { &*(val_ptr.cast::<CFType>()) };
    val.downcast_ref::<CFBoolean>()
        .map(|b| !b.value())
        .unwrap_or(true)
}

/// Copy AVCC/HVCC 4-byte length-prefixed NAL bytes out of `CMSampleBuffer::data_buffer()`.
fn extract_sample_avcc_bytes(sample: &CMSampleBuffer) -> Option<Vec<u8>> {
    // SAFETY: `sample` is a live `CMSampleBuffer`.
    let block: CFRetained<CMBlockBuffer> = unsafe { sample.data_buffer() }?;
    let total_len = unsafe { block.data_length() };
    if total_len == 0 {
        return None;
    }
    let mut out = vec![0u8; total_len];
    // SAFETY: `out` has capacity and length `total_len`.
    let rc = unsafe {
        block.copy_data_bytes(
            0,
            total_len,
            NonNull::new_unchecked(out.as_mut_ptr().cast::<c_void>()),
        )
    };
    if rc == 0 { Some(out) } else { None }
}

/// Extract raw ISO 14496-15 `avcC` or `hvcC` box bytes from `CMFormatDescription`
/// `kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms`.
fn extract_codec_extradata(sample: &CMSampleBuffer, codec: CodecKind) -> Option<Vec<u8>> {
    let atom_name = match codec {
        CodecKind::Avc1 => "avcC",
        CodecKind::Hvc1 => "hvcC",
        CodecKind::Jpeg => return None,
    };
    // SAFETY: `sample` is a live `CMSampleBuffer`.
    let desc: CFRetained<CMFormatDescription> = unsafe { sample.format_description() }?;
    let exts: CFRetained<CFDictionary> = unsafe { desc.extensions() }?;
    // SAFETY: Static CFString key.
    let atoms_ptr = unsafe {
        exts.value(
            (kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms as *const CFString)
                .cast::<c_void>(),
        )
    };
    if atoms_ptr.is_null() {
        return None;
    }
    // SAFETY: Extension value is a `CFDictionary` mapping fourcc CFStrings to `CFData`.
    let atoms_type = unsafe { &*(atoms_ptr.cast::<CFType>()) };
    let atoms_dict = atoms_type.downcast_ref::<CFDictionary>()?;

    let key = CFString::from_str(atom_name);
    let data_ptr = unsafe { atoms_dict.value((&*key as *const CFString).cast::<c_void>()) };
    if data_ptr.is_null() {
        return None;
    }
    let data_type = unsafe { &*(data_ptr.cast::<CFType>()) };
    let cf_data = data_type.downcast_ref::<CFData>()?;
    let len = cf_data.length().max(0) as usize;
    if len == 0 {
        return None;
    }
    let ptr = cf_data.byte_ptr();
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` points to `len` valid bytes owned by `cf_data`.
    Some(unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec())
}

/// Derive an exact RFC 6381 codec string from `avcC` or `hvcC` extradata bytes (§3.6).
#[must_use]
pub fn format_rfc6381_codec(codec: CodecKind, extradata: &[u8]) -> String {
    match codec {
        CodecKind::Avc1 => {
            if extradata.len() >= 4 && extradata[0] == 1 {
                format!(
                    "avc1.{:02X}{:02X}{:02X}",
                    extradata[1], extradata[2], extradata[3]
                )
            } else {
                "avc1.640028".to_owned()
            }
        }
        CodecKind::Hvc1 => {
            // ISO 14496-15 HEVCDecoderConfigurationRecord (`hvcC`):
            // byte 1: [profile_space:2][tier_flag:1][profile_idc:5]
            // bytes 2..6: general_profile_compatibility_flags (reversed bit order in RFC 6381)
            // byte 12: general_level_idc
            if extradata.len() >= 13 && extradata[0] == 1 {
                let b1 = extradata[1];
                let profile_space = match (b1 >> 6) & 0x03 {
                    1 => "A",
                    2 => "B",
                    3 => "C",
                    _ => "",
                };
                let tier = if (b1 & 0x20) != 0 { 'H' } else { 'L' };
                let profile_idc = b1 & 0x1F;
                let compat =
                    u32::from_be_bytes([extradata[2], extradata[3], extradata[4], extradata[5]])
                        .reverse_bits();
                let level_idc = extradata[12];
                // Strictly `hvc1.*`, never `hev1.*` (§3.6).
                // Format `general_constraint_indicator_flags` (`extradata[6..12]`) up to the
                // last non-zero byte, matching `crate::avcc::hvc1_codec_string`.
                let mut s =
                    format!("hvc1.{profile_space}{profile_idc}.{compat:X}.{tier}{level_idc}");
                let constraints = &extradata[6..12];
                if let Some(last) = constraints.iter().rposition(|&b| b != 0) {
                    use std::fmt::Write as _;
                    for &b in &constraints[..=last] {
                        let _ = write!(s, ".{b:02X}");
                    }
                }
                s
            } else {
                "hvc1.1.6.L123.B0".to_owned()
            }
        }
        CodecKind::Jpeg => "jpeg".to_owned(),
    }
}

/// CPU BGRA `CVPixelBuffer` → RGB → JPEG encoder fallback (quality 75, §2.1).
pub fn cv_pixel_buffer_to_jpeg(
    image_buffer: &CVImageBuffer,
    quality: u8,
) -> Result<Vec<u8>, HostError> {
    let fmt = CVPixelBufferGetPixelFormatType(image_buffer);
    if fmt != kCVPixelFormatType_32BGRA {
        return Err(HostError::Other(format!(
            "JPEG fallback expects 32BGRA pixel buffer, got 0x{fmt:08X}"
        )));
    }

    // SAFETY: Lock read-only and unconditionally unlock below.
    let lock_rc =
        unsafe { CVPixelBufferLockBaseAddress(image_buffer, CVPixelBufferLockFlags::ReadOnly) };
    if lock_rc != 0 {
        return Err(HostError::Other(format!(
            "CVPixelBufferLockBaseAddress failed: {lock_rc}"
        )));
    }

    let result = (|| {
        let width = CVPixelBufferGetWidth(image_buffer);
        let height = CVPixelBufferGetHeight(image_buffer);
        let bpr = CVPixelBufferGetBytesPerRow(image_buffer);
        let base = CVPixelBufferGetBaseAddress(image_buffer) as *const u8;
        if base.is_null() || width == 0 || height == 0 || bpr < width * 4 {
            return Err(HostError::Other(
                "invalid BGRA pixel buffer geometry for JPEG encode".to_owned(),
            ));
        }

        let mut rgb = Vec::with_capacity(width * height * 3);
        // SAFETY: Pixel buffer is locked read-only with at least `height * bpr` readable bytes.
        let src = unsafe { std::slice::from_raw_parts(base, height * bpr) };
        for y in 0..height {
            let row = &src[y * bpr..y * bpr + width * 4];
            for px in row.as_chunks::<4>().0 {
                // BGRA -> RGB
                rgb.push(px[2]);
                rgb.push(px[1]);
                rgb.push(px[0]);
            }
        }

        let mut out = Cursor::new(Vec::with_capacity((width * height) / 4));
        let mut enc = JpegEncoder::new_with_quality(&mut out, quality);
        enc.encode(&rgb, width as u32, height as u32, ExtendedColorType::Rgb8)
            .map_err(|e| HostError::Other(format!("JPEG encode failed: {e}")))?;
        Ok(out.into_inner())
    })();

    // SAFETY: Balances `CVPixelBufferLockBaseAddress` above.
    unsafe {
        let _ = CVPixelBufferUnlockBaseAddress(image_buffer, CVPixelBufferLockFlags::ReadOnly);
    }
    result
}

fn align_even(v: u32) -> u32 {
    (v.max(2) + 1) & !1
}

fn default_bitrate_bps(width: u32, height: u32, fps: u32, codec: CodecKind) -> u32 {
    let pixels_per_sec = f64::from(width) * f64::from(height) * f64::from(fps);
    // Target ~0.12 bits/pixel for H.264 screen content, ~0.085 for HEVC.
    let bpp = if codec == CodecKind::Hvc1 {
        0.085
    } else {
        0.12
    };
    (pixels_per_sec * bpp)
        .round()
        .clamp(f64::from(MIN_BITRATE_BPS), f64::from(MAX_BITRATE_BPS)) as u32
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use objc2_core_video::{CVPixelBuffer, CVPixelBufferCreate};

    use super::*;

    #[test]
    fn rfc6381_codec_string_from_avcc_and_hvcc() {
        let avcc = [1u8, 0x64, 0x00, 0x28, 0xFF];
        assert_eq!(format_rfc6381_codec(CodecKind::Avc1, &avcc), "avc1.640028");

        // Standard Main profile with constraint byte 0xB0.
        let mut hvcc = [0u8; 23];
        hvcc[0] = 1;
        hvcc[1] = 1; // Main profile, Main tier
        hvcc[2..6].copy_from_slice(&0x6000_0000u32.to_be_bytes());
        hvcc[6] = 0xB0;
        hvcc[12] = 123;
        assert_eq!(
            format_rfc6381_codec(CodecKind::Hvc1, &hvcc),
            "hvc1.1.6.L123.B0"
        );

        // Non-B0 multi-byte constraint flags must be formatted from extradata[6..12].
        hvcc[6..12].copy_from_slice(&[0x90, 0x00, 0x01, 0x00, 0x00, 0x00]);
        assert_eq!(
            format_rfc6381_codec(CodecKind::Hvc1, &hvcc),
            "hvc1.1.6.L123.90.00.01"
        );

        // All-zero constraint flags omit trailing zeros, matching `avcc::hvc1_codec_string`.
        hvcc[6..12].copy_from_slice(&[0u8; 6]);
        assert_eq!(
            format_rfc6381_codec(CodecKind::Hvc1, &hvcc),
            "hvc1.1.6.L123"
        );
    }

    #[test]
    fn request_idr_clears_last_extradata_and_transition_to_jpeg_notifies_callback() {
        let sink: FrameSink = Arc::new(|_| {});
        let mut enc = MacEncoder::new(CodecKind::Jpeg, 320, 240, 30, sink).expect("init jpeg");

        // Simulate cached extradata and verify `request_idr()` clears it so next IDR emits VideoConfig.
        *enc.output_state().last_extradata.lock().unwrap() = Some(vec![1, 0x64, 0x00, 0x28]);
        enc.request_idr();
        assert!(enc.output_state().last_extradata.lock().unwrap().is_none());
        assert!(enc.force_idr.load(Ordering::Acquire));

        // Verify `transition_to_jpeg` updates codec/backend, dimensions, and notifies callback.
        let notified: Arc<Mutex<Option<(CodecKind, EncoderBackend)>>> = Arc::new(Mutex::new(None));
        let notified_cb = Arc::clone(&notified);
        enc.set_on_codec_change(Arc::new(move |codec, backend| {
            *notified_cb.lock().unwrap() = Some((codec, backend));
        }));
        enc.codec = CodecKind::Avc1;
        enc.backend = EncoderBackend::Videotoolbox;
        enc.transition_to_jpeg(640, 480);

        assert_eq!(enc.codec(), CodecKind::Jpeg);
        assert_eq!(enc.backend(), EncoderBackend::Jpeg);
        assert_eq!((enc.width, enc.height), (640, 480));
        assert_eq!(
            *notified.lock().unwrap(),
            Some((CodecKind::Jpeg, EncoderBackend::Jpeg))
        );
    }

    #[test]
    fn synthetic_pixel_buffer_jpeg_fallback_produces_valid_jpeg() {
        let mut raw_pb: *mut CVPixelBuffer = ptr::null_mut();
        // SAFETY: Allocates a 64x64 BGRA CVPixelBuffer.
        let rc = unsafe {
            CVPixelBufferCreate(
                None,
                64,
                64,
                kCVPixelFormatType_32BGRA,
                None,
                NonNull::from(&mut raw_pb),
            )
        };
        assert_eq!(rc, 0);
        // SAFETY: `CVPixelBufferCreate` returns +1 retained buffer.
        let pb = unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw_pb)) };

        let jpeg = cv_pixel_buffer_to_jpeg(&pb, JPEG_QUALITY).expect("JPEG encode");
        assert!(jpeg.len() > 16);
        assert_eq!(&jpeg[0..2], &[0xFF, 0xD8], "valid JPEG SOI marker");
    }

    /// Hardware VideoToolbox integration test encoding a synthetic BGRA `CVPixelBuffer`
    /// and verifying valid `avcC` `VideoConfig` + `VideoKey` AVCC NALs (§6.1).
    #[test]
    #[ignore = "requires macOS VideoToolbox hardware/framework encoder"]
    fn videotoolbox_encodes_synthetic_pixel_buffer_to_avcc_and_idr() {
        let frames: Arc<Mutex<Vec<Frame>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_frames = Arc::clone(&frames);
        let sink: FrameSink = Arc::new(move |f| {
            sink_frames.lock().unwrap().push(f);
        });

        let mut enc = MacEncoder::new(CodecKind::Avc1, 320, 240, 30, sink).expect("init VT");

        let mut raw_pb: *mut CVPixelBuffer = ptr::null_mut();
        let rc = unsafe {
            CVPixelBufferCreate(
                None,
                320,
                240,
                kCVPixelFormatType_32BGRA,
                None,
                NonNull::from(&mut raw_pb),
            )
        };
        assert_eq!(rc, 0);
        let pb = unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw_pb)) };

        let meta = EncodeFrameMeta {
            width_px: 320,
            height_px: 240,
            logical_w: 320,
            logical_h: 240,
            scale: 1.0,
            degraded_inplace: false,
            control_mode: ControlMode::Pid,
        };
        enc.encode_image_buffer(&pb, 0, meta).expect("encode frame");
        enc.flush();

        // Requesting IDR must re-emit VideoConfig before the forced VideoKey (hosts #8).
        enc.request_idr();
        enc.encode_image_buffer(&pb, 33_333, meta)
            .expect("encode forced IDR frame");
        enc.flush();

        assert!(
            enc.latest_video_config().is_some(),
            "latest VideoConfig should be cached on OutputState"
        );

        let emitted = frames.lock().unwrap();
        let configs: Vec<&Frame> = emitted
            .iter()
            .filter(|f| f.header.frame_type == FrameType::VideoConfig)
            .collect();
        assert!(
            configs.len() >= 2,
            "expected VideoConfig on initial IDR and forced IDR, got {}",
            configs.len()
        );
        let parsed_cfg =
            VideoConfigPayload::decode(&configs[0].payload).expect("decode VideoConfig");
        assert!(parsed_cfg.codec.starts_with("avc1."));
        assert!(parsed_cfg.extradata.len() > 6 && parsed_cfg.extradata[0] == 1);

        let keys: Vec<&Frame> = emitted
            .iter()
            .filter(|f| f.header.frame_type == FrameType::VideoKey)
            .collect();
        assert!(
            keys.len() >= 2,
            "expected initial and forced VideoKey IDR frames, got {}",
            keys.len()
        );
        let key = keys[0];
        assert!(key.payload.len() > 4);
        let nal_len = u32::from_be_bytes([
            key.payload[0],
            key.payload[1],
            key.payload[2],
            key.payload[3],
        ]) as usize;
        assert!(nal_len > 0 && 4 + nal_len <= key.payload.len());
    }
}
