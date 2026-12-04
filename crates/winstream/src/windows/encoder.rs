//! Shared D3D11 device (`BGRA_SUPPORT | VIDEO_SUPPORT`, multithread-protected),
//! GPU `ID3D11VideoContext::VideoProcessorBlt` BGRA→NV12 color conversion,
//! Media Foundation async hardware MFT H.264/HEVC encoder (NVENC / AMD AMF /
//! Intel QSV / Qualcomm ARM64), optional `openh264` CPU fallback (`sw-openh264`),
//! and binary JPEG fallback (design 240 §2.0, §2.1, §3.6, §5).

use std::io::Cursor;
use std::mem::ManuallyDrop;
use std::sync::OnceLock;

use image::codecs::jpeg::JpegEncoder;
use image::ExtendedColorType;
use tracing::{debug, info, warn};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMF2DBuffer,
    IMFActivate, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType,
    IMFSample, IMFTransform, MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, METransformHaveOutput,
    METransformNeedInput, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFCreateDXGIDeviceManager,
    MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFSTARTUP_NOSOCKET, MFStartup, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, eAVEncCommonRateControlMode_LowDelayVBR, eAVEncH264VProfile_High,
    eAVEncH265VProfile_Main_420_8,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;
use windows::core::{BOOL, Interface};

use crate::avcc::AnnexBFramer;
use crate::frame::{CodecKind, VideoConfigPayload};
use crate::host::{EncoderBackend, HostError, StreamConfig};

/// Minimum dynamic bitrate ceiling (500 kbps per §3.6).
pub const MIN_BITRATE_BPS: u32 = 500_000;
/// Maximum dynamic bitrate ceiling (25 Mbps).
pub const MAX_BITRATE_BPS: u32 = 25_000_000;
/// Default JPEG quality when running in fallback mode (§2.1).
const JPEG_QUALITY: u8 = 75;

static MF_INIT: OnceLock<Result<(), String>> = OnceLock::new();

/// Initialize Windows Media Foundation once per process (`MFSTARTUP_NOSOCKET`).
pub fn ensure_mf_startup() -> Result<(), HostError> {
    let res = MF_INIT.get_or_init(|| {
        // SAFETY: `MFStartup` is process-global and invoked exactly once via `OnceLock`.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.map_err(|e| format!("{e}"))
    });
    res.as_ref()
        .copied()
        .map_err(|e| HostError::Other(format!("MFStartup failed: {e}")))
}

/// Compute even-aligned encode dimensions `(dst_w, dst_h)` clamping the longest edge to `max_edge`.
///
/// NV12, H.264, and HEVC hardware encoders require even width and height (`>= 2`).
#[must_use]
pub fn compute_encode_dimensions(src_w: u32, src_h: u32, max_edge: u32) -> (u32, u32) {
    let sw = src_w.max(2);
    let sh = src_h.max(2);
    let cap = max_edge.max(2);
    let longest = sw.max(sh);
    let (scaled_w, scaled_h) = if longest > cap {
        let ratio = f64::from(cap) / f64::from(longest);
        (
            (f64::from(sw) * ratio).round() as u32,
            (f64::from(sh) * ratio).round() as u32,
        )
    } else {
        (sw, sh)
    };
    let even_w = (scaled_w & !1).max(2);
    let even_h = (scaled_h & !1).max(2);
    (even_w, even_h)
}

/// Estimate an appropriate initial bitrate (bps) for the target dimensions and frame rate.
#[must_use]
pub fn estimate_initial_bitrate(width: u32, height: u32, fps: u32, codec: CodecKind) -> u32 {
    let pixels = u64::from(width) * u64::from(height);
    let fps_clamped = u64::from(fps.clamp(15, 60));
    // Target ~0.12 bits/pixel for screen content H.264, ~0.085 for HEVC.
    let scale_num: u64 = if codec == CodecKind::Hvc1 { 85 } else { 120 };
    let bps = (pixels * fps_clamped * scale_num) / 1000;
    (bps as u32).clamp(1_500_000, 12_000_000)
}

/// Apply a multiplicative backpressure/recovery bitrate factor, clamped to `[MIN_BITRATE_BPS, MAX_BITRATE_BPS]`.
#[must_use]
pub fn scale_bitrate(current_bps: u32, factor: f32) -> u32 {
    if !factor.is_finite() || factor <= 0.0 {
        return current_bps.clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS);
    }
    let next = (f64::from(current_bps) * f64::from(factor)).round() as u64;
    (next.min(u64::from(u32::MAX)) as u32).clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS)
}

/// Pack two `u32` values into Media Foundation's `MFSetAttributeSize` / `MFSetAttributeRatio` `u64` layout.
#[must_use]
const fn pack_mf_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

/// Shared D3D11 + DXGI Device Manager + WinRT Direct3D device shared across WGC capture
/// and Media Foundation hardware encoding (§2.0, §5).
#[derive(Clone)]
pub struct D3d11Context {
    /// Core D3D11 hardware device (`BGRA_SUPPORT | VIDEO_SUPPORT`).
    pub device: ID3D11Device,
    /// Immediate D3D11 device context (multithread-protected).
    pub context: ID3D11DeviceContext,
    /// Media Foundation DXGI device manager bound to `device`.
    pub mf_device_manager: IMFDXGIDeviceManager,
    /// WinRT `IDirect3DDevice` wrapping `device`'s `IDXGIDevice` for WGC frame pools.
    pub winrt_device: IDirect3DDevice,
}

// SAFETY: `D3d11Context::new` enables `ID3D11Multithread::SetMultithreadProtected(true)`,
// `IMFDXGIDeviceManager` is explicitly a thread-safe cross-thread D3D11 device manager, and
// WinRT `IDirect3DDevice` is agile / free-threaded across MTA capture and encoder threads.
unsafe impl Send for D3d11Context {}
// SAFETY: See above; all contained interfaces synchronize concurrent access internally.
unsafe impl Sync for D3d11Context {}

impl D3d11Context {
    /// Create a hardware D3D11 device with `BGRA_SUPPORT | VIDEO_SUPPORT`, enable
    /// multithread protection, and bind an `IMFDXGIDeviceManager` + WinRT `IDirect3DDevice`.
    pub fn new() -> Result<Self, HostError> {
        ensure_mf_startup()?;

        let feature_levels = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];

        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;

        // SAFETY: Standard D3D11 hardware device creation with BGRA + Video support flags.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(|e| HostError::Unavailable(format!("D3D11CreateDevice failed: {e}")))?;

        let device = device.ok_or_else(|| {
            HostError::Unavailable("D3D11CreateDevice returned null device".to_owned())
        })?;
        let context = context.ok_or_else(|| {
            HostError::Unavailable("D3D11CreateDevice returned null context".to_owned())
        })?;

        // Enable multithread protection (required for WGC capture + MF encoder sharing the device).
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            // SAFETY: Enabling D3D11 multithread lock on the shared device.
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        } else if let Ok(mt) = context.cast::<ID3D11Multithread>() {
            // SAFETY: Enabling D3D11 multithread lock on the immediate context.
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }

        let mut reset_token: u32 = 0;
        let mut manager: Option<IMFDXGIDeviceManager> = None;
        // SAFETY: Creating MF DXGI device manager and binding our D3D11 device.
        unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut manager) }
            .map_err(|e| HostError::Other(format!("MFCreateDXGIDeviceManager failed: {e}")))?;
        let mf_device_manager = manager.ok_or_else(|| {
            HostError::Other("MFCreateDXGIDeviceManager returned null".to_owned())
        })?;
        // SAFETY: ResetDevice attaches `device` using the matching `reset_token`.
        unsafe { mf_device_manager.ResetDevice(&device, reset_token) }.map_err(|e| {
            HostError::Other(format!("IMFDXGIDeviceManager::ResetDevice failed: {e}"))
        })?;

        let dxgi_device: IDXGIDevice = device
            .cast()
            .map_err(|e| HostError::Other(format!("ID3D11Device -> IDXGIDevice cast failed: {e}")))?;
        // SAFETY: Wrapping `IDXGIDevice` into WinRT `IDirect3DDevice` for WGC.
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }
            .map_err(|e| {
                HostError::Other(format!("CreateDirect3D11DeviceFromDXGIDevice failed: {e}"))
            })?;
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .map_err(|e| HostError::Other(format!("WinRT IDirect3DDevice cast failed: {e}")))?;

        Ok(Self {
            device,
            context,
            mf_device_manager,
            winrt_device,
        })
    }
}

/// GPU BGRA → NV12 color-space converter backed by `ID3D11VideoContext::VideoProcessorBlt`.
struct VideoProcessorBgraToNv12 {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    nv12_texture: ID3D11Texture2D,
    output_view: ID3D11VideoProcessorOutputView,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
}

impl VideoProcessorBgraToNv12 {
    fn new(
        d3d: &D3d11Context,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        fps: u32,
    ) -> Result<Self, HostError> {
        let video_device: ID3D11VideoDevice = d3d.device.cast().map_err(|e| {
            HostError::Unavailable(format!("ID3D11VideoDevice unavailable on GPU: {e}"))
        })?;
        let video_context: ID3D11VideoContext = d3d.context.cast().map_err(|e| {
            HostError::Unavailable(format!("ID3D11VideoContext unavailable on GPU: {e}"))
        })?;

        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: fps.max(1),
                Denominator: 1,
            },
            InputWidth: src_w,
            InputHeight: src_h,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: fps.max(1),
                Denominator: 1,
            },
            OutputWidth: dst_w,
            OutputHeight: dst_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };

        // SAFETY: Creating D3D11 video processor enumerator & processor for BGRA -> NV12.
        let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content_desc) }
            .map_err(|e| {
                HostError::Unavailable(format!("CreateVideoProcessorEnumerator failed: {e}"))
            })?;
        let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }.map_err(|e| {
            HostError::Unavailable(format!("CreateVideoProcessor failed: {e}"))
        })?;

        let nv12_desc = D3D11_TEXTURE2D_DESC {
            Width: dst_w,
            Height: dst_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };

        let mut nv12_tex: Option<ID3D11Texture2D> = None;
        // SAFETY: Creating GPU NV12 target texture.
        unsafe {
            d3d.device
                .CreateTexture2D(&nv12_desc, None, Some(&mut nv12_tex))
        }
        .map_err(|e| HostError::Other(format!("CreateTexture2D(NV12) failed: {e}")))?;
        let nv12_texture = nv12_tex
            .ok_or_else(|| HostError::Other("CreateTexture2D(NV12) returned null".to_owned()))?;

        let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut out_view: Option<ID3D11VideoProcessorOutputView> = None;
        // SAFETY: Binding NV12 texture as video processor output view.
        unsafe {
            video_device.CreateVideoProcessorOutputView(
                &nv12_texture,
                &enumerator,
                &out_desc,
                Some(&mut out_view),
            )
        }
        .map_err(|e| {
            HostError::Other(format!("CreateVideoProcessorOutputView(NV12) failed: {e}"))
        })?;
        let output_view = out_view.ok_or_else(|| {
            HostError::Other("CreateVideoProcessorOutputView returned null".to_owned())
        })?;

        // Configure explicit source and destination rects (disable auto processing for crisp text).
        let src_rect = RECT {
            left: 0,
            top: 0,
            right: src_w as i32,
            bottom: src_h as i32,
        };
        let dst_rect = RECT {
            left: 0,
            top: 0,
            right: dst_w as i32,
            bottom: dst_h as i32,
        };
        // SAFETY: Configuring video processor rects and disabling auto-processing.
        unsafe {
            video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src_rect));
            video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst_rect));
            video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dst_rect));
            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
        }

        Ok(Self {
            video_device,
            video_context,
            enumerator,
            processor,
            nv12_texture,
            output_view,
            src_w,
            src_h,
            dst_w,
            dst_h,
        })
    }

    fn convert(&self, bgra_tex: &ID3D11Texture2D) -> Result<&ID3D11Texture2D, HostError> {
        let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        let mut in_view: Option<ID3D11VideoProcessorInputView> = None;
        // SAFETY: Creating transient input view for the captured WGC BGRA texture.
        unsafe {
            self.video_device.CreateVideoProcessorInputView(
                bgra_tex,
                &self.enumerator,
                &in_desc,
                Some(&mut in_view),
            )
        }
        .map_err(|e| {
            HostError::Other(format!("CreateVideoProcessorInputView(BGRA) failed: {e}"))
        })?;
        let input_view = in_view.ok_or_else(|| {
            HostError::Other("CreateVideoProcessorInputView returned null".to_owned())
        })?;

        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: BOOL(1),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: ManuallyDrop::new(Some(input_view)),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        };

        // SAFETY: Executing GPU BGRA -> NV12 blit; `input_view` is dropped explicitly afterwards.
        let blt_res = unsafe {
            self.video_context.VideoProcessorBlt(
                &self.processor,
                &self.output_view,
                0,
                std::slice::from_ref(&stream),
            )
        };

        // SAFETY: Releasing the `ID3D11VideoProcessorInputView` COM ref after `VideoProcessorBlt`.
        unsafe {
            ManuallyDrop::drop(&mut stream.pInputSurface);
        }

        blt_res.map_err(|e| HostError::Other(format!("VideoProcessorBlt failed: {e}")))?;
        Ok(&self.nv12_texture)
    }
}

/// Encoded output emitted by [`WindowsEncoder::encode_texture`].
#[derive(Clone, Debug)]
pub struct EncodedPacket {
    /// Optional updated `VideoConfig (0x01)` (`avcC`/`hvcC`) emitted immediately before the frame.
    pub config: Option<VideoConfigPayload>,
    /// Encoded frame bytes (4-byte length-prefixed AVCC/HVCC NALs, or raw JPEG bytes).
    pub data: Vec<u8>,
    /// True for H.264/HEVC IDR keyframes (always `true` for JPEG).
    pub is_keyframe: bool,
    /// Encoded physical width in pixels.
    pub width_px: u32,
    /// Encoded physical height in pixels.
    pub height_px: u32,
}

/// Zero-copy Media Foundation async hardware MFT encoder (NVENC / AMD AMF / Intel QSV / Qualcomm).
struct MfHardwareEncoder {
    d3d: D3d11Context,
    transform: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    vp: Option<VideoProcessorBgraToNv12>,
    framer: AnnexBFramer,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    mft_provides_samples: bool,
    output_buffer_min_size: u32,
    streaming_started: bool,
}

impl MfHardwareEncoder {
    fn new(
        d3d: D3d11Context,
        codec: CodecKind,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, HostError> {
        ensure_mf_startup()?;
        let out_subtype = match codec {
            CodecKind::Avc1 => MFVideoFormat_H264,
            CodecKind::Hvc1 => MFVideoFormat_HEVC,
            CodecKind::Jpeg => {
                return Err(HostError::Other(
                    "MF hardware encoder only supports avc1/hvc1".to_owned(),
                ));
            }
        };

        let in_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: out_subtype,
        };

        let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;

        // SAFETY: Enumerating hardware video encoder MFTs matching NV12 -> H.264/HEVC.
        unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&in_info),
                Some(&out_info),
                &mut activates_ptr,
                &mut count,
            )
        }
        .map_err(|e| HostError::Unavailable(format!("MFTEnumEx({codec:?}) failed: {e}")))?;

        if count == 0 || activates_ptr.is_null() {
            if !activates_ptr.is_null() {
                // SAFETY: Freeing COM task memory allocated by `MFTEnumEx`.
                unsafe { CoTaskMemFree(Some(activates_ptr.cast())) };
            }
            return Err(HostError::Unavailable(format!(
                "no Media Foundation hardware MFT found for {codec:?}"
            )));
        }

        // SAFETY: Taking ownership of the `count` `IMFActivate` entries and freeing the array.
        let activates: Vec<IMFActivate> = unsafe {
            let slice = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
            let mut out = Vec::with_capacity(count as usize);
            for slot in slice {
                if let Some(act) = slot.take() {
                    out.push(act);
                }
            }
            CoTaskMemFree(Some(activates_ptr.cast()));
            out
        };

        let mut last_err = String::from("no hardware MFT could be initialized");
        for activate in activates {
            match Self::try_init_activate(
                &activate,
                d3d.clone(),
                codec,
                width,
                height,
                fps,
                bitrate_bps,
            ) {
                Ok(enc) => {
                    info!(
                        ?codec,
                        width,
                        height,
                        fps,
                        bitrate_bps,
                        async_mft = enc.event_gen.is_some(),
                        "initialized Media Foundation hardware MFT encoder"
                    );
                    return Ok(enc);
                }
                Err(err) => {
                    debug!(?codec, %err, "candidate hardware MFT rejected; trying next");
                    last_err = err.to_string();
                }
            }
        }

        Err(HostError::Unavailable(format!(
            "failed to initialize any MF hardware MFT for {codec:?}: {last_err}"
        )))
    }

    fn try_init_activate(
        activate: &IMFActivate,
        d3d: D3d11Context,
        codec: CodecKind,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, HostError> {
        // SAFETY: Activating candidate `IMFTransform` from `IMFActivate`.
        let transform: IMFTransform = unsafe { activate.ActivateObject() }
            .map_err(|e| HostError::Other(format!("IMFActivate::ActivateObject failed: {e}")))?;

        // Check and unlock asynchronous MFT mode (mandatory for modern HW encoders).
        let mut event_gen: Option<IMFMediaEventGenerator> = None;
        // SAFETY: Querying MFT attributes for `MF_TRANSFORM_ASYNC`.
        if let Ok(attrs) = unsafe { transform.GetAttributes() } {
            let is_async = unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) != 0;
            if is_async {
                // SAFETY: Unlocking async MFT per Media Foundation contract.
                unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) }.map_err(|e| {
                    HostError::Other(format!("MF_TRANSFORM_ASYNC_UNLOCK failed: {e}"))
                })?;
                event_gen = transform.cast::<IMFMediaEventGenerator>().ok();
            }
        }

        // Bind shared D3D11 DXGI device manager so MFT consumes GPU NV12 surfaces zero-copy.
        let dm_raw = d3d.mf_device_manager.as_raw() as usize;
        // SAFETY: Passing `IMFDXGIDeviceManager` raw interface pointer via `MFT_MESSAGE_SET_D3D_MANAGER`.
        unsafe { transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, dm_raw) }
            .map_err(|e| HostError::Other(format!("MFT_MESSAGE_SET_D3D_MANAGER failed: {e}")))?;

        let codec_api = transform.cast::<ICodecAPI>().ok();

        // Configure ICodecAPI low-latency / IP-only parameters BEFORE setting media types (some
        // vendor MFTs lock B-frame count once types are negotiated).
        if let Some(ref api) = codec_api {
            apply_low_latency_codec_api(api, bitrate_bps, fps);
        }

        configure_mft_types(&transform, codec, width, height, fps, bitrate_bps)?;

        // Re-apply ICodecAPI after setting media types as some drivers reset defaults on type set.
        if let Some(ref api) = codec_api {
            apply_low_latency_codec_api(api, bitrate_bps, fps);
        }

        // Inspect output stream buffer ownership requirements.
        // SAFETY: Reading stream 0 output buffer info.
        let out_info = unsafe { transform.GetOutputStreamInfo(0) }
            .map_err(|e| HostError::Other(format!("GetOutputStreamInfo failed: {e}")))?;
        let provides_mask = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
            | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let mft_provides_samples = (out_info.dwFlags & provides_mask) != 0;
        let output_buffer_min_size = out_info.cbSize.max(512 * 1024);

        let mut framer = AnnexBFramer::new(codec)
            .map_err(|e| HostError::Other(format!("AnnexBFramer init failed: {e}")))?;
        seed_framer_from_mft_header(&transform, &mut framer);

        // Start streaming.
        // SAFETY: Sending standard Media Foundation start-of-stream messages.
        unsafe {
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
        }
        .map_err(|e| HostError::Other(format!("MFT_MESSAGE_NOTIFY_START_OF_STREAM failed: {e}")))?;

        Ok(Self {
            d3d,
            transform,
            event_gen,
            codec_api,
            vp: None,
            framer,
            width,
            height,
            fps,
            bitrate_bps,
            mft_provides_samples,
            output_buffer_min_size,
            streaming_started: true,
        })
    }

    fn set_bitrate(&mut self, bps: u32) {
        let clamped = bps.clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS);
        self.bitrate_bps = clamped;
        if let Some(ref api) = self.codec_api {
            let v = VARIANT::from(clamped);
            // SAFETY: Dynamic bitrate update via `ICodecAPI`.
            let _ = unsafe { api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &v) };
        }
    }

    fn encode_bgra(
        &mut self,
        bgra_tex: &ID3D11Texture2D,
        src_w: u32,
        src_h: u32,
        pts_us: u64,
        force_idr: bool,
    ) -> Result<Option<EncodedPacket>, HostError> {
        // Ensure VideoProcessor matches current source & target dimensions.
        let need_vp_rebuild = self.vp.as_ref().is_none_or(|vp| {
            vp.src_w != src_w
                || vp.src_h != src_h
                || vp.dst_w != self.width
                || vp.dst_h != self.height
        });
        if need_vp_rebuild {
            self.vp = Some(VideoProcessorBgraToNv12::new(
                &self.d3d,
                src_w,
                src_h,
                self.width,
                self.height,
                self.fps,
            )?);
        }

        let nv12_tex = self
            .vp
            .as_ref()
            .ok_or_else(|| HostError::Other("VideoProcessor missing".to_owned()))?
            .convert(bgra_tex)?;

        if force_idr && let Some(ref api) = self.codec_api {
            let v = VARIANT::from(1u32);
            // SAFETY: Requesting immediate IDR on the next encoded frame.
            let _ = unsafe { api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &v) };
        }

        let sample = wrap_nv12_texture_sample(nv12_tex, pts_us, self.fps)?;

        let annex_b = if self.event_gen.is_some() {
            self.pump_async(&sample)?
        } else {
            self.pump_sync(&sample)?
        };

        let Some(bytes) = annex_b else {
            return Ok(None);
        };
        if bytes.is_empty() {
            return Ok(None);
        }

        let framed = self
            .framer
            .push_annex_b(&bytes)
            .map_err(|e| HostError::Other(format!("Annex-B -> AVCC/HVCC framing failed: {e}")))?;

        if framed.data.is_empty() {
            return Ok(None);
        }

        Ok(Some(EncodedPacket {
            config: framed.config,
            data: framed.data,
            is_keyframe: framed.is_keyframe,
            width_px: self.width,
            height_px: self.height,
        }))
    }

    fn pump_async(&mut self, sample: &IMFSample) -> Result<Option<Vec<u8>>, HostError> {
        let event_gen = self
            .event_gen
            .clone()
            .ok_or_else(|| HostError::Other("missing IMFMediaEventGenerator".to_owned()))?;

        let mut fed_input = false;
        // Bounded event iterations to prevent infinite spin if a driver stalls.
        for _ in 0..32 {
            // SAFETY: Blocking wait for next async MFT event (`METransformNeedInput` / `METransformHaveOutput`).
            let event = unsafe { event_gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) }
                .map_err(|e| HostError::Other(format!("IMFMediaEventGenerator::GetEvent failed: {e}")))?;
            // SAFETY: Reading event type discriminant.
            let ev_type = unsafe { event.GetType() }
                .map_err(|e| HostError::Other(format!("IMFMediaEvent::GetType failed: {e}")))?;

            if ev_type == METransformNeedInput.0 as u32 {
                if !fed_input {
                    // SAFETY: Feeding GPU NV12 sample to async MFT stream 0.
                    unsafe { self.transform.ProcessInput(0, sample, 0) }
                        .map_err(|e| HostError::Other(format!("MFT ProcessInput failed: {e}")))?;
                    fed_input = true;
                } else {
                    // MFT wants another frame before emitting output (rare in low-latency mode).
                    return Ok(None);
                }
            } else if ev_type == METransformHaveOutput.0 as u32 {
                let bytes = self.drain_output_sample()?;
                if fed_input || bytes.is_some() {
                    return Ok(bytes);
                }
            }
        }
        Ok(None)
    }

    fn pump_sync(&mut self, sample: &IMFSample) -> Result<Option<Vec<u8>>, HostError> {
        // SAFETY: Feeding GPU NV12 sample synchronously to MFT stream 0.
        unsafe { self.transform.ProcessInput(0, sample, 0) }
            .map_err(|e| HostError::Other(format!("sync MFT ProcessInput failed: {e}")))?;
        self.drain_output_sample()
    }

    fn drain_output_sample(&mut self) -> Result<Option<Vec<u8>>, HostError> {
        let allocated_sample = if self.mft_provides_samples {
            None
        } else {
            // SAFETY: Creating output sample + memory buffer when MFT does not provide its own.
            let s = unsafe { MFCreateSample() }
                .map_err(|e| HostError::Other(format!("MFCreateSample(out) failed: {e}")))?;
            let b = unsafe { MFCreateMemoryBuffer(self.output_buffer_min_size) }
                .map_err(|e| HostError::Other(format!("MFCreateMemoryBuffer failed: {e}")))?;
            unsafe { s.AddBuffer(&b) }
                .map_err(|e| HostError::Other(format!("IMFSample::AddBuffer(out) failed: {e}")))?;
            Some(s)
        };

        let mut out_buf = MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(allocated_sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        };
        let mut status: u32 = 0;

        // SAFETY: Pulling encoded output sample from MFT stream 0.
        let res = unsafe {
            self.transform
                .ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status)
        };

        // Reclaim COM ownership of any sample/events returned in `out_buf`.
        // SAFETY: Moving out of `ManuallyDrop` fields exactly once.
        let sample_opt = unsafe { ManuallyDrop::take(&mut out_buf.pSample) };
        let _events_opt = unsafe { ManuallyDrop::take(&mut out_buf.pEvents) };

        match res {
            Ok(()) => {
                let Some(sample) = sample_opt else {
                    return Ok(None);
                };
                extract_sample_bytes(&sample).map(Some)
            }
            Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
            Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                // Re-read negotiated output type and sequence header, then retry once.
                if let Ok(new_type) = unsafe { self.transform.GetOutputAvailableType(0, 0) } {
                    let _ = unsafe { self.transform.SetOutputType(0, &new_type, 0) };
                }
                seed_framer_from_mft_header(&self.transform, &mut self.framer);
                Ok(None)
            }
            Err(err) => Err(HostError::Other(format!("MFT ProcessOutput failed: {err}"))),
        }
    }
}

impl Drop for MfHardwareEncoder {
    fn drop(&mut self) {
        if self.streaming_started {
            // SAFETY: Flushing and shutting down MFT stream cleanly.
            unsafe {
                let _ = self
                    .transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            }
        }
    }
}

fn apply_low_latency_codec_api(api: &ICodecAPI, bitrate_bps: u32, fps: u32) {
    let low_latency = VARIANT::from(true);
    let zero_b_frames = VARIANT::from(0u32);
    let rc_mode = VARIANT::from(eAVEncCommonRateControlMode_LowDelayVBR.0 as u32);
    let mean_br = VARIANT::from(bitrate_bps.clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS));
    let gop_size = VARIANT::from(fps.clamp(15, 60) * 2);

    // Best-effort per vendor driver; some drivers reject individual properties while accepting others.
    // SAFETY: Setting standard `ICodecAPI` properties with properly typed `VARIANT`s.
    unsafe {
        let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &low_latency);
        let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &zero_b_frames);
        let _ = api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &rc_mode);
        let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &mean_br);
        let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &gop_size);
    }
}

fn configure_mft_types(
    transform: &IMFTransform,
    codec: CodecKind,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> Result<(), HostError> {
    let out_subtype = if codec == CodecKind::Hvc1 {
        MFVideoFormat_HEVC
    } else {
        MFVideoFormat_H264
    };
    let profile = if codec == CodecKind::Hvc1 {
        eAVEncH265VProfile_Main_420_8.0 as u32
    } else {
        eAVEncH264VProfile_High.0 as u32
    };

    // Output media type MUST be set BEFORE input media type on MF video encoders.
    // SAFETY: Creating and populating Media Foundation output `IMFMediaType`.
    let out_type: IMFMediaType = unsafe { MFCreateMediaType() }
        .map_err(|e| HostError::Other(format!("MFCreateMediaType(out) failed: {e}")))?;
    (|| -> windows::core::Result<()> {
        unsafe {
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &out_subtype)?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_mf_u64(width, height))?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_mf_u64(fps.max(1), 1))?;
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, profile);
            transform.SetOutputType(0, &out_type, 0)?;
        }
        Ok(())
    })()
    .map_err(|e| HostError::Other(format!("SetOutputType({codec:?}) failed: {e}")))?;

    // Configure NV12 input media type matching the negotiated output dimensions.
    // SAFETY: Creating and populating Media Foundation input `IMFMediaType`.
    let in_type: IMFMediaType = unsafe { MFCreateMediaType() }
        .map_err(|e| HostError::Other(format!("MFCreateMediaType(in) failed: {e}")))?;
    (|| -> windows::core::Result<()> {
        unsafe {
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_mf_u64(width, height))?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_mf_u64(fps.max(1), 1))?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            transform.SetInputType(0, &in_type, 0)?;
        }
        Ok(())
    })()
    .map_err(|e| HostError::Other(format!("SetInputType(NV12) failed: {e}")))?;

    Ok(())
}

fn seed_framer_from_mft_header(transform: &IMFTransform, framer: &mut AnnexBFramer) {
    // SAFETY: Querying optional out-of-band `MF_MT_MPEG_SEQUENCE_HEADER` from stream 0 output type.
    let Ok(out_type) = (unsafe { transform.GetOutputCurrentType(0) }) else {
        return;
    };
    let Ok(len) = (unsafe { out_type.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) }) else {
        return;
    };
    if len == 0 {
        return;
    }
    let mut blob = vec![0u8; len as usize];
    // SAFETY: Copying sequence header blob into pre-sized buffer.
    if unsafe { out_type.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None) }.is_ok() {
        let _ = framer.push_parameter_sets(&blob);
    }
}

fn wrap_nv12_texture_sample(
    nv12_tex: &ID3D11Texture2D,
    pts_us: u64,
    fps: u32,
) -> Result<IMFSample, HostError> {
    // SAFETY: Wrapping GPU NV12 texture zero-copy into an `IMFMediaBuffer`.
    let buffer: IMFMediaBuffer = unsafe {
        MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12_tex, 0, false)
    }
    .map_err(|e| HostError::Other(format!("MFCreateDXGISurfaceBuffer failed: {e}")))?;

    if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>()
        && let Ok(len) = unsafe { buf2d.GetContiguousLength() }
    {
        // SAFETY: Setting contiguous length on DXGI surface buffer as required by MF encoders.
        let _ = unsafe { buffer.SetCurrentLength(len) };
    }

    // SAFETY: Creating `IMFSample` and attaching buffer + timestamps in 100ns MF units.
    let sample = unsafe { MFCreateSample() }
        .map_err(|e| HostError::Other(format!("MFCreateSample failed: {e}")))?;
    let pts_100ns = (pts_us.saturating_mul(10)) as i64;
    let duration_100ns = (10_000_000i64 / i64::from(fps.max(1))).max(1);
    (|| -> windows::core::Result<()> {
        unsafe {
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts_100ns)?;
            sample.SetSampleDuration(duration_100ns)?;
        }
        Ok(())
    })()
    .map_err(|e| HostError::Other(format!("IMFSample setup failed: {e}")))?;

    Ok(sample)
}

fn extract_sample_bytes(sample: &IMFSample) -> Result<Vec<u8>, HostError> {
    // SAFETY: Converting sample buffers into one contiguous buffer and locking it for read.
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }
        .map_err(|e| HostError::Other(format!("ConvertToContiguousBuffer failed: {e}")))?;

    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut current_len: u32 = 0;
    // SAFETY: Locking MF memory buffer to copy out Annex-B bitstream bytes.
    unsafe { buffer.Lock(&mut ptr, None, Some(&mut current_len)) }
        .map_err(|e| HostError::Other(format!("IMFMediaBuffer::Lock failed: {e}")))?;

    let bytes = if ptr.is_null() || current_len == 0 {
        Vec::new()
    } else {
        // SAFETY: `ptr` is valid for `current_len` bytes until `Unlock`.
        unsafe { std::slice::from_raw_parts(ptr, current_len as usize) }.to_vec()
    };

    // SAFETY: Always unlock buffer after copying.
    let _ = unsafe { buffer.Unlock() };
    Ok(bytes)
}

// ---------------------------------------------------------------------------
// CPU Readback helper (shared by optional `sw-openh264` and `jpeg` fallbacks)
// ---------------------------------------------------------------------------

struct StagingReadback {
    d3d: D3d11Context,
    staging: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    bgra_buf: Vec<u8>,
}

impl StagingReadback {
    fn new(d3d: D3d11Context) -> Self {
        Self {
            d3d,
            staging: None,
            width: 0,
            height: 0,
            bgra_buf: Vec::new(),
        }
    }

    fn read_bgra(
        &mut self,
        tex: &ID3D11Texture2D,
        width: u32,
        height: u32,
    ) -> Result<&[u8], HostError> {
        if self.staging.is_none() || self.width != width || self.height != height {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut st: Option<ID3D11Texture2D> = None;
            // SAFETY: Creating CPU-readable staging texture for SW/JPEG fallback.
            unsafe {
                self.d3d
                    .device
                    .CreateTexture2D(&desc, None, Some(&mut st))
            }
            .map_err(|e| HostError::Other(format!("CreateTexture2D(staging) failed: {e}")))?;
            self.staging = st;
            self.width = width;
            self.height = height;
            self.bgra_buf.resize((width as usize) * (height as usize) * 4, 0);
        }

        let staging = self
            .staging
            .as_ref()
            .ok_or_else(|| HostError::Other("staging texture missing".to_owned()))?;

        // SAFETY: Copying GPU texture into CPU staging texture and mapping for read.
        unsafe {
            self.d3d.context.CopyResource(staging, tex);
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: Mapping staging texture subresource 0 for CPU read.
        unsafe {
            self.d3d
                .context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .map_err(|e| HostError::Other(format!("ID3D11DeviceContext::Map failed: {e}")))?;

        let row_bytes = (width as usize) * 4;
        let pitch = mapped.RowPitch as usize;
        if !mapped.pData.is_null() && pitch >= row_bytes {
            // SAFETY: `mapped.pData` is valid for `height * pitch` bytes until `Unmap`.
            let src = unsafe {
                std::slice::from_raw_parts(mapped.pData.cast::<u8>(), (height as usize) * pitch)
            };
            for y in 0..(height as usize) {
                let s = &src[y * pitch..y * pitch + row_bytes];
                let d = &mut self.bgra_buf[y * row_bytes..(y + 1) * row_bytes];
                d.copy_from_slice(s);
            }
        }

        // SAFETY: Unmapping staging texture.
        unsafe {
            self.d3d.context.Unmap(staging, 0);
        }

        Ok(&self.bgra_buf)
    }
}

// ---------------------------------------------------------------------------
// Optional CPU H.264 fallback (`#[cfg(feature = "sw-openh264")]`)
// ---------------------------------------------------------------------------

#[cfg(feature = "sw-openh264")]
struct OpenH264SwEncoder {
    encoder: openh264::encoder::Encoder,
    framer: AnnexBFramer,
    staging: StagingReadback,
    bitrate_bps: u32,
    fps: u32,
}

#[cfg(feature = "sw-openh264")]
impl OpenH264SwEncoder {
    fn build_encoder(bitrate_bps: u32, fps: u32) -> Result<openh264::encoder::Encoder, HostError> {
        let cfg = openh264::encoder::EncoderConfig::new()
            .bitrate(openh264::encoder::BitRate::from_bps(
                bitrate_bps.clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS),
            ))
            .max_frame_rate(openh264::encoder::FrameRate::from_hz(
                fps.clamp(15, 60) as f32
            ))
            .usage_type(openh264::encoder::UsageType::ScreenContentRealTime)
            .rate_control_mode(openh264::encoder::RateControlMode::Bitrate)
            .long_term_reference(false)
            .intra_frame_period(openh264::encoder::IntraFramePeriod::from_num_frames(
                fps.clamp(15, 60) * 2,
            ));

        openh264::encoder::Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg)
            .map_err(|e| HostError::Other(format!("openh264 init failed: {e}")))
    }

    fn new(d3d: D3d11Context, bitrate_bps: u32, fps: u32) -> Result<Self, HostError> {
        let encoder = Self::build_encoder(bitrate_bps, fps)?;
        let framer = AnnexBFramer::new(CodecKind::Avc1)
            .map_err(|e| HostError::Other(format!("AnnexBFramer init failed: {e}")))?;

        Ok(Self {
            encoder,
            framer,
            staging: StagingReadback::new(d3d),
            bitrate_bps,
            fps,
        })
    }

    fn set_bitrate(&mut self, bps: u32) {
        let clamped = bps.clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS);
        if clamped == self.bitrate_bps {
            return;
        }
        self.bitrate_bps = clamped;
        if let Ok(rebuilt) = Self::build_encoder(self.bitrate_bps, self.fps) {
            self.encoder = rebuilt;
        }
    }

    fn encode_bgra(
        &mut self,
        tex: &ID3D11Texture2D,
        src_w: u32,
        src_h: u32,
        pts_us: u64,
        force_idr: bool,
    ) -> Result<Option<EncodedPacket>, HostError> {
        let even_w = (src_w & !1).max(2);
        let even_h = (src_h & !1).max(2);
        let raw_bgra = self.staging.read_bgra(tex, src_w, src_h)?;

        // Crop 1 trailing odd pixel if needed so OpenH264 receives even dimensions.
        let cropped: Vec<u8>;
        let bgra_even: &[u8] = if even_w == src_w && even_h == src_h {
            raw_bgra
        } else {
            let mut buf = Vec::with_capacity((even_w as usize) * (even_h as usize) * 4);
            let src_stride = (src_w as usize) * 4;
            let dst_stride = (even_w as usize) * 4;
            for y in 0..(even_h as usize) {
                buf.extend_from_slice(&raw_bgra[y * src_stride..y * src_stride + dst_stride]);
            }
            cropped = buf;
            &cropped
        };

        let bgra_src =
            openh264::formats::BgraSliceU8::new(bgra_even, (even_w as usize, even_h as usize));
        let yuv = openh264::formats::YUVBuffer::from_rgb8_source(bgra_src);

        if force_idr {
            self.encoder.force_intra_frame();
        }
        let ts = openh264::Timestamp::from_millis(pts_us / 1000);
        let bitstream = self
            .encoder
            .encode_at(&yuv, ts)
            .map_err(|e| HostError::Other(format!("openh264 encode failed: {e}")))?;

        let mut annex_b = Vec::new();
        bitstream.write_vec(&mut annex_b);
        if annex_b.is_empty() {
            return Ok(None);
        }

        let framed = self
            .framer
            .push_annex_b(&annex_b)
            .map_err(|e| HostError::Other(format!("openh264 Annex-B framing failed: {e}")))?;
        if framed.data.is_empty() {
            return Ok(None);
        }

        Ok(Some(EncodedPacket {
            config: framed.config,
            data: framed.data,
            is_keyframe: framed.is_keyframe,
            width_px: even_w,
            height_px: even_h,
        }))
    }
}

// ---------------------------------------------------------------------------
// JPEG fallback encoder
// ---------------------------------------------------------------------------

struct JpegFallbackEncoder {
    staging: StagingReadback,
    rgb_buf: Vec<u8>,
}

impl JpegFallbackEncoder {
    fn new(d3d: D3d11Context) -> Self {
        Self {
            staging: StagingReadback::new(d3d),
            rgb_buf: Vec::new(),
        }
    }

    fn encode_bgra(
        &mut self,
        tex: &ID3D11Texture2D,
        src_w: u32,
        src_h: u32,
    ) -> Result<EncodedPacket, HostError> {
        let bgra = self.staging.read_bgra(tex, src_w, src_h)?;
        let pixel_count = (src_w as usize) * (src_h as usize);
        self.rgb_buf.resize(pixel_count * 3, 0);
        for (i, chunk) in bgra.as_chunks::<4>().0.iter().take(pixel_count).enumerate() {
            let o = i * 3;
            self.rgb_buf[o] = chunk[2]; // R
            self.rgb_buf[o + 1] = chunk[1]; // G
            self.rgb_buf[o + 2] = chunk[0]; // B
        }

        let mut jpeg_bytes = Vec::with_capacity(pixel_count / 4);
        let mut cursor = Cursor::new(&mut jpeg_bytes);
        let mut enc = JpegEncoder::new_with_quality(&mut cursor, JPEG_QUALITY);
        enc.encode(&self.rgb_buf, src_w, src_h, ExtendedColorType::Rgb8)
            .map_err(|e| HostError::Other(format!("JPEG encode failed: {e}")))?;

        Ok(EncodedPacket {
            config: None,
            data: jpeg_bytes,
            is_keyframe: true,
            width_px: src_w,
            height_px: src_h,
        })
    }
}

// ---------------------------------------------------------------------------
// Unified tiered Windows encoder
// ---------------------------------------------------------------------------

enum EncoderImpl {
    MfHw(Box<MfHardwareEncoder>),
    #[cfg(feature = "sw-openh264")]
    OpenH264(Box<OpenH264SwEncoder>),
    Jpeg(JpegFallbackEncoder),
}

/// Tiered Windows video encoder following §3.6:
/// 1. Media Foundation async hardware MFT (`avc1` default, `hvc1` when `prefer_hevc && allow_hevc`)
/// 2. Optional CPU `openh264` (`avc1`, behind `sw-openh264` Cargo feature)
/// 3. Binary JPEG (`image` crate, quality 75)
pub struct WindowsEncoder {
    d3d: D3d11Context,
    stream_cfg: StreamConfig,
    codec: CodecKind,
    backend: EncoderBackend,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    inner: EncoderImpl,
}

impl WindowsEncoder {
    /// Negotiate and initialize the highest-tier Windows encoder supported for `stream_cfg`.
    pub fn new(
        d3d: D3d11Context,
        stream_cfg: StreamConfig,
        src_w: u32,
        src_h: u32,
    ) -> Result<Self, HostError> {
        let (enc_w, enc_h) = compute_encode_dimensions(src_w, src_h, stream_cfg.max_edge);
        let fps = stream_cfg.fps.clamp(15, 60);

        // Try HEVC HW MFT first only if explicitly preferred and allowed.
        let want_hevc = stream_cfg.prefer_hevc
            && stream_cfg.allow_hevc
            && stream_cfg.codecs.contains(&CodecKind::Hvc1);
        let want_avc = stream_cfg.codecs.contains(&CodecKind::Avc1);
        let allow_hevc_fallback = !want_avc
            && stream_cfg.allow_hevc
            && stream_cfg.codecs.contains(&CodecKind::Hvc1);

        if want_hevc {
            let br = estimate_initial_bitrate(enc_w, enc_h, fps, CodecKind::Hvc1);
            match MfHardwareEncoder::new(d3d.clone(), CodecKind::Hvc1, enc_w, enc_h, fps, br) {
                Ok(mf) => {
                    return Ok(Self {
                        d3d,
                        stream_cfg,
                        codec: CodecKind::Hvc1,
                        backend: EncoderBackend::Mediafoundation,
                        width: enc_w,
                        height: enc_h,
                        fps,
                        bitrate_bps: br,
                        inner: EncoderImpl::MfHw(Box::new(mf)),
                    });
                }
                Err(err) => {
                    warn!(%err, "MF hardware HEVC MFT unavailable; trying H.264 HW MFT");
                }
            }
        }

        if want_avc {
            let br = estimate_initial_bitrate(enc_w, enc_h, fps, CodecKind::Avc1);
            match MfHardwareEncoder::new(d3d.clone(), CodecKind::Avc1, enc_w, enc_h, fps, br) {
                Ok(mf) => {
                    return Ok(Self {
                        d3d,
                        stream_cfg,
                        codec: CodecKind::Avc1,
                        backend: EncoderBackend::Mediafoundation,
                        width: enc_w,
                        height: enc_h,
                        fps,
                        bitrate_bps: br,
                        inner: EncoderImpl::MfHw(Box::new(mf)),
                    });
                }
                Err(err) => {
                    warn!(%err, "MF hardware H.264 MFT unavailable; trying SW/JPEG fallback");
                }
            }
        }

        if allow_hevc_fallback {
            let br = estimate_initial_bitrate(enc_w, enc_h, fps, CodecKind::Hvc1);
            if let Ok(mf) =
                MfHardwareEncoder::new(d3d.clone(), CodecKind::Hvc1, enc_w, enc_h, fps, br)
            {
                return Ok(Self {
                    d3d,
                    stream_cfg,
                    codec: CodecKind::Hvc1,
                    backend: EncoderBackend::Mediafoundation,
                    width: enc_w,
                    height: enc_h,
                    fps,
                    bitrate_bps: br,
                    inner: EncoderImpl::MfHw(Box::new(mf)),
                });
            }
        }

        #[cfg(feature = "sw-openh264")]
        if want_avc {
            let br = estimate_initial_bitrate(enc_w, enc_h, fps, CodecKind::Avc1);
            match OpenH264SwEncoder::new(d3d.clone(), br, fps) {
                Ok(sw) => {
                    info!(width = enc_w, height = enc_h, fps, "using openh264 CPU H.264 fallback");
                    return Ok(Self {
                        d3d,
                        stream_cfg,
                        codec: CodecKind::Avc1,
                        backend: EncoderBackend::Openh264,
                        width: enc_w,
                        height: enc_h,
                        fps,
                        bitrate_bps: br,
                        inner: EncoderImpl::OpenH264(Box::new(sw)),
                    });
                }
                Err(err) => {
                    warn!(%err, "openh264 fallback init failed; dropping to JPEG");
                }
            }
        }

        info!(width = enc_w, height = enc_h, "using binary JPEG fallback encoder");
        Ok(Self {
            d3d: d3d.clone(),
            stream_cfg,
            codec: CodecKind::Jpeg,
            backend: EncoderBackend::Jpeg,
            width: enc_w,
            height: enc_h,
            fps,
            bitrate_bps: 0,
            inner: EncoderImpl::Jpeg(JpegFallbackEncoder::new(d3d)),
        })
    }

    /// Negotiated wire codec (`Avc1`, `Hvc1`, or `Jpeg`).
    #[must_use]
    pub const fn codec(&self) -> CodecKind {
        self.codec
    }

    /// Active encoder backend reported in `WindowCapabilities.encoder`.
    #[must_use]
    pub const fn backend(&self) -> EncoderBackend {
        self.backend
    }

    /// Current target encoded dimensions `(width_px, height_px)`.
    #[must_use]
    pub const fn encoded_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Update dynamic bitrate by multiplicative factor (e.g. `0.75` on backpressure, `1.10` on recovery).
    pub fn adjust_bitrate_factor(&mut self, factor: f32) {
        if self.bitrate_bps == 0 {
            return;
        }
        let next = scale_bitrate(self.bitrate_bps, factor);
        self.bitrate_bps = next;
        match &mut self.inner {
            EncoderImpl::MfHw(mf) => mf.set_bitrate(next),
            #[cfg(feature = "sw-openh264")]
            EncoderImpl::OpenH264(sw) => sw.set_bitrate(next),
            EncoderImpl::Jpeg(_) => {}
        }
    }

    /// Update quality constraints (`max_edge` / `fps`) and rebuild hardware MFT if target dimensions changed.
    pub fn update_quality(
        &mut self,
        max_edge: Option<u32>,
        fps: Option<u32>,
        bitrate_factor: Option<f32>,
    ) {
        if let Some(edge) = max_edge {
            self.stream_cfg.max_edge = edge.max(160);
        }
        if let Some(new_fps) = fps {
            self.fps = new_fps.clamp(15, 60);
            self.stream_cfg.fps = self.fps;
        }
        if let Some(factor) = bitrate_factor {
            self.adjust_bitrate_factor(factor);
        }
    }

    /// Encode one captured BGRA D3D11 texture, automatically rebuilding the MFT on resolution change.
    pub fn encode_texture(
        &mut self,
        bgra_tex: &ID3D11Texture2D,
        src_w: u32,
        src_h: u32,
        pts_us: u64,
        mut force_idr: bool,
    ) -> Result<Option<EncodedPacket>, HostError> {
        let (target_w, target_h) =
            compute_encode_dimensions(src_w, src_h, self.stream_cfg.max_edge);

        if target_w != self.width || target_h != self.height {
            self.reconfigure_dimensions(target_w, target_h)?;
            force_idr = true;
        }

        match &mut self.inner {
            EncoderImpl::MfHw(mf) => mf.encode_bgra(bgra_tex, src_w, src_h, pts_us, force_idr),
            #[cfg(feature = "sw-openh264")]
            EncoderImpl::OpenH264(sw) => sw.encode_bgra(bgra_tex, src_w, src_h, pts_us, force_idr),
            EncoderImpl::Jpeg(jpg) => jpg.encode_bgra(bgra_tex, src_w, src_h).map(Some),
        }
    }

    fn reconfigure_dimensions(&mut self, new_w: u32, new_h: u32) -> Result<(), HostError> {
        self.width = new_w;
        self.height = new_h;
        if let EncoderImpl::MfHw(_) = &self.inner {
            let br = if self.bitrate_bps > 0 {
                self.bitrate_bps
            } else {
                estimate_initial_bitrate(new_w, new_h, self.fps, self.codec)
            };
            match MfHardwareEncoder::new(self.d3d.clone(), self.codec, new_w, new_h, self.fps, br) {
                Ok(mf) => {
                    self.inner = EncoderImpl::MfHw(Box::new(mf));
                }
                Err(err) => {
                    warn!(%err, new_w, new_h, "MF MFT reconfigure failed; falling back to JPEG");
                    self.codec = CodecKind::Jpeg;
                    self.backend = EncoderBackend::Jpeg;
                    self.inner = EncoderImpl::Jpeg(JpegFallbackEncoder::new(self.d3d.clone()));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_dimensions_clamp_max_edge_and_even_align() {
        assert_eq!(compute_encode_dimensions(1920, 1080, 2560), (1920, 1080));
        assert_eq!(compute_encode_dimensions(1921, 1081, 2560), (1920, 1080));
        assert_eq!(compute_encode_dimensions(3840, 2160, 1440), (1440, 810));
        assert_eq!(compute_encode_dimensions(1001, 2001, 1000), (500, 1000));
        assert_eq!(compute_encode_dimensions(1, 1, 1440), (2, 2));
    }

    #[test]
    fn bitrate_scaling_clamps_to_floor_and_ceiling() {
        assert_eq!(scale_bitrate(4_000_000, 0.75), 3_000_000);
        assert_eq!(scale_bitrate(600_000, 0.5), MIN_BITRATE_BPS);
        assert_eq!(scale_bitrate(24_000_000, 1.5), MAX_BITRATE_BPS);
    }

    /// Hardware GPU integration test run on a real Windows host (P50) with `cargo test -- --ignored`:
    /// verifies shared `ID3D11Device` (`BGRA_SUPPORT | VIDEO_SUPPORT` + multithread) +
    /// `VideoProcessorBlt` BGRA→NV12 + Media Foundation async HW MFT producing valid `avcC` + IDR
    /// via shared `avcc.rs` (§6.1).
    #[test]
    #[ignore = "requires a Windows GPU with Media Foundation hardware H.264 MFT"]
    fn d3d11_video_processor_and_mf_hw_mft_produce_avcc_and_idr() {
        let d3d = D3d11Context::new().expect("D3D11Context::new should succeed on Windows GPU");
        let width = 640u32;
        let height = 360u32;

        // Create a synthetic BGRA texture initialized with a solid color gradient.
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let idx = ((y * width + x) * 4) as usize;
                pixels[idx] = (x % 256) as u8; // B
                pixels[idx + 1] = (y % 256) as u8; // G
                pixels[idx + 2] = 0x80; // R
                pixels[idx + 3] = 0xFF; // A
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init_data = windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr().cast(),
            SysMemPitch: width * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex_opt: Option<ID3D11Texture2D> = None;
        unsafe {
            d3d.device
                .CreateTexture2D(&desc, Some(&init_data), Some(&mut tex_opt))
                .expect("CreateTexture2D(BGRA)");
        }
        let tex = tex_opt.expect("synthetic BGRA texture");

        let cfg = StreamConfig {
            codecs: vec![CodecKind::Avc1, CodecKind::Jpeg],
            prefer_hevc: false,
            allow_hevc: false,
            max_edge: 1440,
            fps: 30,
            scale: 1,
        };
        let mut enc = WindowsEncoder::new(d3d, cfg, width, height).expect("WindowsEncoder::new");
        assert_eq!(enc.backend(), EncoderBackend::Mediafoundation);
        assert_eq!(enc.codec(), CodecKind::Avc1);

        let mut got_config = false;
        let mut got_keyframe = false;
        for i in 0..10u64 {
            if let Some(pkt) = enc
                .encode_texture(&tex, width, height, i * 33_333, i == 0)
                .expect("encode_texture")
            {
                if let Some(cfg_payload) = pkt.config {
                    assert!(cfg_payload.codec.starts_with("avc1."));
                    assert!(!cfg_payload.extradata.is_empty());
                    got_config = true;
                }
                if pkt.is_keyframe {
                    assert!(!pkt.data.is_empty());
                    got_keyframe = true;
                }
                if got_config && got_keyframe {
                    break;
                }
            }
        }
        assert!(got_config, "expected avcC VideoConfig from MF HW MFT");
        assert!(got_keyframe, "expected IDR keyframe from MF HW MFT");
    }
}
