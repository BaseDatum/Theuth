//! Shared D3D11 device (`BGRA_SUPPORT | VIDEO_SUPPORT`, multithread-protected),
//! GPU `ID3D11VideoContext::VideoProcessorBlt` BGRA→NV12 color conversion,
//! Media Foundation async hardware MFT H.264/HEVC encoder (NVENC / AMD AMF /
//! Intel QSV / Qualcomm ARM64), Media Foundation synchronous software MFT
//! fallback (Microsoft H.264 Encoder), optional `openh264` CPU fallback
//! (`sw-openh264`), and binary JPEG fallback (design 240 §2.0, §2.1, §3.6, §5).

use std::collections::VecDeque;
use std::io::Cursor;
use std::mem::ManuallyDrop;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;
use tracing::{debug, info, warn};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Win32::Foundation::{LUID, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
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
    IMFSample, IMFTransform, MEError, METransformHaveOutput, METransformNeedInput,
    MF_E_NO_EVENTS_AVAILABLE, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT, MF_LOW_LATENCY,
    MF_MT_ALL_SAMPLES_INDEPENDENT, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_SA_D3D11_AWARE,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFCreateDXGIDeviceManager,
    MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFSTARTUP_NOSOCKET, MFStartup, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE, MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, eAVEncCommonRateControlMode_CBR,
    eAVEncCommonRateControlMode_LowDelayVBR, eAVEncH264VProfile_Base, eAVEncH264VProfile_High,
    eAVEncH264VProfile_Main, eAVEncH265VProfile_Main_420_8,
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
/// Number of rotating GPU NV12 output surfaces so in-flight async HW MFT frames are never clobbered.
const NV12_RING_SIZE: usize = 4;
/// Minimum allocated output buffer size (1 MiB) when MFT does not provide its own samples.
const MIN_MFT_OUTPUT_BUFFER_BYTES: u32 = 1024 * 1024;
/// Maximum input frames fed to a HW MFT without producing any output before falling back (Session 1+).
const HW_MFT_STALL_FRAME_LIMIT: u32 = 16;
/// Stricter stall limit when running in Windows Session 0 (e.g. SSH/WMI/service session).
const HW_MFT_SESSION0_STALL_FRAME_LIMIT: u32 = 8;
/// Maximum input frames fed to a SW MFT without producing any output before falling back.
const SW_MFT_STALL_FRAME_LIMIT: u32 = 24;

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

/// Clamp requested source dimensions `(src_w, src_h)` against the actual `ID3D11Texture2D`
/// descriptor dimensions `(tex_w, tex_h)` so `VideoProcessorBlt` never receives an out-of-bounds
/// source rect during transient WGC resize transitions (hosts #13).
#[must_use]
pub(crate) fn clamp_src_to_texture(src_w: u32, src_h: u32, tex_w: u32, tex_h: u32) -> (u32, u32) {
    let eff_w = if tex_w > 0 { src_w.min(tex_w) } else { src_w }.max(1);
    let eff_h = if tex_h > 0 { src_h.min(tex_h) } else { src_h }.max(1);
    (eff_w, eff_h)
}

fn query_texture_dims(tex: &ID3D11Texture2D) -> (u32, u32) {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: Querying actual D3D11 texture bounds on a valid `ID3D11Texture2D`.
    unsafe {
        tex.GetDesc(&mut desc);
    }
    (desc.Width, desc.Height)
}

/// Convert BGRA8 (`src_w × src_h`) into RGB8 (`dst_w × dst_h`), downsampling via nearest-neighbor
/// so fallback JPEG frames obey `max_edge` and match `StreamMeta` dimensions (hosts #16).
pub(crate) fn convert_bgra_to_rgb_scaled(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    rgb_out: &mut Vec<u8>,
) {
    let sw = src_w.max(1) as usize;
    let sh = src_h.max(1) as usize;
    let dw = dst_w.max(1) as usize;
    let dh = dst_h.max(1) as usize;
    rgb_out.resize(dw * dh * 3, 0);

    if sw == dw && sh == dh {
        let pixel_count = dw * dh;
        for (i, chunk) in bgra.as_chunks::<4>().0.iter().take(pixel_count).enumerate() {
            let o = i * 3;
            rgb_out[o] = chunk[2]; // R
            rgb_out[o + 1] = chunk[1]; // G
            rgb_out[o + 2] = chunk[0]; // B
        }
        return;
    }

    for y in 0..dh {
        let sy = (y * sh) / dh;
        let src_row = sy * sw;
        let dst_row = y * dw;
        for x in 0..dw {
            let sx = (x * sw) / dw;
            let si = (src_row + sx) * 4;
            let di = (dst_row + x) * 3;
            if si + 2 < bgra.len() {
                rgb_out[di] = bgra[si + 2]; // R
                rgb_out[di + 1] = bgra[si + 1]; // G
                rgb_out[di + 2] = bgra[si]; // B
            } else {
                rgb_out[di] = 0;
                rgb_out[di + 1] = 0;
                rgb_out[di + 2] = 0;
            }
        }
    }
}

/// Scale BGRA8 (`src_w × src_h`) into tightly packed BGRA8 (`dst_w × dst_h`) for OpenH264
/// software fallback so output dimensions respect `max_edge` and `StreamMeta` (hosts #16).
#[cfg_attr(not(feature = "sw-openh264"), allow(dead_code))]
pub(crate) fn scale_bgra_buffer(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    out: &mut Vec<u8>,
) {
    let sw = src_w.max(1) as usize;
    let sh = src_h.max(1) as usize;
    let dw = dst_w.max(1) as usize;
    let dh = dst_h.max(1) as usize;
    out.resize(dw * dh * 4, 0);

    if sw == dw && sh == dh {
        let len = (dw * dh * 4).min(bgra.len());
        out[..len].copy_from_slice(&bgra[..len]);
        return;
    }

    for y in 0..dh {
        let sy = (y * sh) / dh;
        let src_row = sy * sw;
        let dst_row = y * dw;
        for x in 0..dw {
            let sx = (x * sw) / dw;
            let si = (src_row + sx) * 4;
            let di = (dst_row + x) * 4;
            if si + 3 < bgra.len() {
                out[di..di + 4].copy_from_slice(&bgra[si..si + 4]);
            } else {
                out[di..di + 4].fill(0);
            }
        }
    }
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

/// Pack a Win32 `LUID` into the `UINT64` representation used by `MFT_ENUM_ADAPTER_LUID`.
#[must_use]
const fn pack_luid_u64(luid: LUID) -> u64 {
    ((luid.HighPart as u32 as u64) << 32) | (luid.LowPart as u64)
}

/// Priority rank for sorting `MFTEnumEx` hardware activates against the active D3D11 adapter LUID.
///
/// Lower value means higher priority:
/// - `0`: exact adapter LUID match (essential on dual-GPU Optimus hosts)
/// - `1`: adapter-agnostic (no `MFT_ENUM_ADAPTER_LUID` attribute)
/// - `2`: different adapter LUID
#[must_use]
const fn adapter_match_priority(device_luid: Option<u64>, mft_luid: Option<u64>) -> u8 {
    match (device_luid, mft_luid) {
        (Some(dev), Some(mft)) if dev == mft => 0,
        (_, None) => 1,
        (None, Some(_)) => 1,
        (Some(_), Some(_)) => 2,
    }
}

fn is_session_zero() -> bool {
    crate::windows::current_session_id().ok() == Some(0)
}

fn d3d_adapter_luid(device: &ID3D11Device) -> Option<u64> {
    let dxgi_dev: IDXGIDevice = device.cast().ok()?;
    // SAFETY: Querying parent DXGI adapter and descriptor from valid `IDXGIDevice`.
    let adapter = unsafe { dxgi_dev.GetAdapter() }.ok()?;
    let desc = unsafe { adapter.GetDesc() }.ok()?;
    Some(pack_luid_u64(desc.AdapterLuid))
}

fn read_activate_friendly_name(activate: &IMFActivate) -> String {
    // SAFETY: Querying UTF-16 `MFT_FRIENDLY_NAME_Attribute` string length and value.
    let Ok(len) = (unsafe { activate.GetStringLength(&MFT_FRIENDLY_NAME_Attribute) }) else {
        return "unknown MFT".to_owned();
    };
    if len == 0 {
        return "unknown MFT".to_owned();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let mut actual_len: u32 = 0;
    if unsafe {
        activate.GetString(
            &MFT_FRIENDLY_NAME_Attribute,
            &mut buf,
            Some(&mut actual_len),
        )
    }
    .is_ok()
    {
        let used = (actual_len as usize).min(buf.len());
        let trimmed = buf[..used]
            .iter()
            .position(|&c| c == 0)
            .map_or(&buf[..used], |nul| &buf[..nul]);
        String::from_utf16_lossy(trimmed)
    } else {
        "unknown MFT".to_owned()
    }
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

        let dxgi_device: IDXGIDevice = device.cast().map_err(|e| {
            HostError::Other(format!("ID3D11Device -> IDXGIDevice cast failed: {e}"))
        })?;
        // SAFETY: Wrapping `IDXGIDevice` into WinRT `IDirect3DDevice` for WGC.
        let inspectable =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }.map_err(|e| {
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

/// GPU BGRA → NV12 color-space converter backed by `ID3D11VideoContext::VideoProcessorBlt`
/// with a ring buffer of NV12 textures so in-flight async MFT samples are not overwritten.
struct VideoProcessorBgraToNv12 {
    d3d_context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    nv12_ring: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next_slot: usize,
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
        let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }
            .map_err(|e| HostError::Unavailable(format!("CreateVideoProcessor failed: {e}")))?;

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

        let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };

        let mut nv12_ring = Vec::with_capacity(NV12_RING_SIZE);
        for _ in 0..NV12_RING_SIZE {
            let mut nv12_tex: Option<ID3D11Texture2D> = None;
            // SAFETY: Creating GPU NV12 target texture for ring slot.
            unsafe {
                d3d.device
                    .CreateTexture2D(&nv12_desc, None, Some(&mut nv12_tex))
            }
            .map_err(|e| HostError::Other(format!("CreateTexture2D(NV12) failed: {e}")))?;
            let nv12_texture = nv12_tex.ok_or_else(|| {
                HostError::Other("CreateTexture2D(NV12) returned null".to_owned())
            })?;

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

            nv12_ring.push((nv12_texture, output_view));
        }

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
            d3d_context: d3d.context.clone(),
            video_device,
            video_context,
            enumerator,
            processor,
            nv12_ring,
            next_slot: 0,
            src_w,
            src_h,
            dst_w,
            dst_h,
        })
    }

    fn convert(&mut self, bgra_tex: &ID3D11Texture2D) -> Result<ID3D11Texture2D, HostError> {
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

        let slot = self.next_slot % self.nv12_ring.len();
        self.next_slot = (slot + 1) % self.nv12_ring.len();
        let (nv12_texture, output_view) = &self.nv12_ring[slot];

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
                output_view,
                0,
                std::slice::from_ref(&stream),
            )
        };

        // SAFETY: Releasing the `ID3D11VideoProcessorInputView` COM ref after `VideoProcessorBlt`.
        unsafe {
            ManuallyDrop::drop(&mut stream.pInputSurface);
        }

        blt_res.map_err(|e| HostError::Other(format!("VideoProcessorBlt failed: {e}")))?;

        // Flush GPU command queue so the MFT's video engine sees the completed NV12 blit.
        // SAFETY: Standard D3D11 immediate context flush.
        unsafe {
            self.d3d_context.Flush();
        }

        Ok(nv12_texture.clone())
    }
}

/// Convert a BGRA8 image (`src_w × src_h`) into tightly-packed BT.601 studio-range NV12
/// (`dst_w × dst_h`, where `dst_w` and `dst_h` are even) into `dst`.
fn convert_bgra_to_nv12(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    dst: &mut Vec<u8>,
) {
    let dw = (dst_w & !1).max(2) as usize;
    let dh = (dst_h & !1).max(2) as usize;
    let sw = src_w.max(1) as usize;
    let sh = src_h.max(1) as usize;
    let y_len = dw * dh;
    let uv_len = y_len / 2;
    dst.resize(y_len + uv_len, 0);

    let (y_plane, uv_plane) = dst.split_at_mut(y_len);
    let same_size = sw == dw && sh == dh;

    let sample_bgra = |x: usize, y: usize| -> (i32, i32, i32) {
        let sx = if same_size { x } else { (x * sw) / dw };
        let sy = if same_size { y } else { (y * sh) / dh };
        let idx = (sy * sw + sx) * 4;
        if idx + 2 < bgra.len() {
            (
                i32::from(bgra[idx + 2]), // R
                i32::from(bgra[idx + 1]), // G
                i32::from(bgra[idx]),     // B
            )
        } else {
            (0, 0, 0)
        }
    };

    for y in (0..dh).step_by(2) {
        let y_row0 = y * dw;
        let y_row1 = (y + 1) * dw;
        let uv_row = (y / 2) * dw;
        for x in (0..dw).step_by(2) {
            let (r00, g00, b00) = sample_bgra(x, y);
            let (r10, g10, b10) = sample_bgra(x + 1, y);
            let (r01, g01, b01) = sample_bgra(x, y + 1);
            let (r11, g11, b11) = sample_bgra(x + 1, y + 1);

            y_plane[y_row0 + x] = rgb_to_y(r00, g00, b00);
            y_plane[y_row0 + x + 1] = rgb_to_y(r10, g10, b10);
            y_plane[y_row1 + x] = rgb_to_y(r01, g01, b01);
            y_plane[y_row1 + x + 1] = rgb_to_y(r11, g11, b11);

            let r_avg = (r00 + r10 + r01 + r11 + 2) >> 2;
            let g_avg = (g00 + g10 + g01 + g11 + 2) >> 2;
            let b_avg = (b00 + b10 + b01 + b11 + 2) >> 2;

            uv_plane[uv_row + x] = rgb_to_u(r_avg, g_avg, b_avg);
            uv_plane[uv_row + x + 1] = rgb_to_v(r_avg, g_avg, b_avg);
        }
    }
}

#[inline]
fn rgb_to_y(r: i32, g: i32, b: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(16, 235) as u8
}

#[inline]
fn rgb_to_u(r: i32, g: i32, b: i32) -> u8 {
    (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8
}

#[inline]
fn rgb_to_v(r: i32, g: i32, b: i32) -> u8 {
    (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(16, 240) as u8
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

/// Media Foundation MFT encoder supporting both:
/// - **Hardware async/sync MFTs** (`MFT_ENUM_FLAG_HARDWARE`, zero-copy D3D11 NV12 via `IMFDXGIDeviceManager`)
/// - **Software synchronous MFTs** (`MFT_ENUM_FLAG_SYNCMFT`, e.g. Microsoft H.264 Encoder via CPU NV12 buffers)
struct MfEncoder {
    d3d: D3d11Context,
    transform: IMFTransform,
    friendly_name: String,
    is_hardware: bool,
    in_stream_id: u32,
    out_stream_id: u32,
    event_gen: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    vp: Option<VideoProcessorBgraToNv12>,
    staging: Option<StagingReadback>,
    nv12_cpu_buf: Vec<u8>,
    framer: AnnexBFramer,
    pending_config: Option<VideoConfigPayload>,
    queued_outputs: VecDeque<Vec<u8>>,
    pending_need_input: usize,
    pending_have_output: usize,
    codec: CodecKind,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    mft_provides_samples: bool,
    output_buffer_min_size: u32,
    streaming_started: bool,
    need_initial_idr: bool,
    has_emitted_output: bool,
    frames_fed_without_output: u32,
}

impl MfEncoder {
    fn new_hardware(
        d3d: D3d11Context,
        codec: CodecKind,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, HostError> {
        Self::new_with_mode(d3d, codec, width, height, fps, bitrate_bps, true)
    }

    fn new_software(
        d3d: D3d11Context,
        codec: CodecKind,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, HostError> {
        Self::new_with_mode(d3d, codec, width, height, fps, bitrate_bps, false)
    }

    fn new_with_mode(
        d3d: D3d11Context,
        codec: CodecKind,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        is_hardware: bool,
    ) -> Result<Self, HostError> {
        ensure_mf_startup()?;
        let out_subtype = match codec {
            CodecKind::Avc1 => MFVideoFormat_H264,
            CodecKind::Hvc1 => MFVideoFormat_HEVC,
            CodecKind::Jpeg => {
                return Err(HostError::Other(
                    "MF encoder only supports avc1/hvc1".to_owned(),
                ));
            }
        };

        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: out_subtype,
        };

        let flags = if is_hardware {
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER
        } else {
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER
        };

        let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;

        // Pass `None` for input type so MFTs that dynamically expose NV12 via
        // `GetInputAvailableType` are not filtered out at registry enumeration time.
        // SAFETY: Enumerating video encoder MFTs matching target output subtype.
        unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                flags,
                None,
                Some(&out_info),
                &mut activates_ptr,
                &mut count,
            )
        }
        .map_err(|e| {
            HostError::Unavailable(format!(
                "MFTEnumEx({codec:?}, hardware={is_hardware}) failed: {e}"
            ))
        })?;

        if count == 0 || activates_ptr.is_null() {
            if !activates_ptr.is_null() {
                // SAFETY: Freeing COM task memory allocated by `MFTEnumEx`.
                unsafe { CoTaskMemFree(Some(activates_ptr.cast())) };
            }
            return Err(HostError::Unavailable(format!(
                "no Media Foundation {} MFT found for {codec:?}",
                if is_hardware { "hardware" } else { "software" }
            )));
        }

        // SAFETY: Taking ownership of the `count` `IMFActivate` entries and freeing the array.
        let raw_activates: Vec<IMFActivate> = unsafe {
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

        let device_luid = if is_hardware {
            d3d_adapter_luid(&d3d.device)
        } else {
            None
        };

        // Rank hardware activates so the MFT bound to the exact same GPU adapter LUID as our
        // D3D11 device is always tried first (vital on dual-GPU Intel + NVIDIA laptops).
        let mut ranked: Vec<(u8, usize, String, IMFActivate)> = raw_activates
            .into_iter()
            .enumerate()
            .map(|(idx, act)| {
                let name = read_activate_friendly_name(&act);
                let mft_luid = if is_hardware {
                    // SAFETY: Reading optional `MFT_ENUM_ADAPTER_LUID` attribute on `IMFActivate`.
                    unsafe { act.GetUINT64(&MFT_ENUM_ADAPTER_LUID) }.ok()
                } else {
                    None
                };
                let prio = if is_hardware {
                    adapter_match_priority(device_luid, mft_luid)
                } else {
                    0
                };
                debug!(
                    ?codec,
                    is_hardware,
                    idx,
                    prio,
                    name = %name,
                    device_luid = ?device_luid,
                    mft_luid = ?mft_luid,
                    "discovered Media Foundation candidate MFT"
                );
                (prio, idx, name, act)
            })
            .collect();
        ranked.sort_by_key(|(prio, idx, _, _)| (*prio, *idx));

        let mut last_err = format!(
            "no {} MFT could be initialized",
            if is_hardware { "hardware" } else { "software" }
        );
        for (_, _, name, activate) in ranked {
            match Self::try_init_activate(
                &activate,
                name.clone(),
                d3d.clone(),
                codec,
                width,
                height,
                fps,
                bitrate_bps,
                is_hardware,
            ) {
                Ok(enc) => {
                    info!(
                        ?codec,
                        is_hardware,
                        name = %enc.friendly_name,
                        width,
                        height,
                        fps,
                        bitrate_bps,
                        async_mft = enc.event_gen.is_some(),
                        in_stream = enc.in_stream_id,
                        out_stream = enc.out_stream_id,
                        seeded_config = enc.pending_config.is_some(),
                        "initialized Media Foundation MFT encoder"
                    );
                    return Ok(enc);
                }
                Err(err) => {
                    debug!(
                        ?codec,
                        is_hardware,
                        name = %name,
                        %err,
                        "candidate Media Foundation MFT rejected; trying next"
                    );
                    last_err = format!("{name}: {err}");
                }
            }
        }

        Err(HostError::Unavailable(format!(
            "failed to initialize any MF {} MFT for {codec:?}: {last_err}",
            if is_hardware { "hardware" } else { "software" }
        )))
    }

    #[allow(clippy::too_many_arguments)]
    fn try_init_activate(
        activate: &IMFActivate,
        friendly_name: String,
        d3d: D3d11Context,
        codec: CodecKind,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        is_hardware: bool,
    ) -> Result<Self, HostError> {
        // SAFETY: Activating candidate `IMFTransform` from `IMFActivate`.
        let transform: IMFTransform = unsafe { activate.ActivateObject() }
            .map_err(|e| HostError::Other(format!("IMFActivate::ActivateObject failed: {e}")))?;

        // Inspect attributes: unlock async MFT if required and enable `MF_LOW_LATENCY`.
        let mut event_gen: Option<IMFMediaEventGenerator> = None;
        // SAFETY: Querying MFT attributes for `MF_TRANSFORM_ASYNC`, `MF_LOW_LATENCY`, `MF_SA_D3D11_AWARE`.
        if let Ok(attrs) = unsafe { transform.GetAttributes() } {
            let is_async = unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) != 0;
            if is_async {
                // SAFETY: Unlocking async MFT per Media Foundation contract.
                unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) }.map_err(|e| {
                    HostError::Other(format!("MF_TRANSFORM_ASYNC_UNLOCK failed: {e}"))
                })?;
                let ev_gen = transform.cast::<IMFMediaEventGenerator>().map_err(|e| {
                    HostError::Other(format!(
                        "async MFT missing IMFMediaEventGenerator interface: {e}"
                    ))
                })?;
                event_gen = Some(ev_gen);
            }

            // Enable low-latency attribute on the MFT itself (checked by Intel QSV / AMD / Qualcomm / MS).
            // SAFETY: Best-effort attribute write on MFT attributes.
            let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };

            if is_hardware {
                let d3d11_aware = unsafe { attrs.GetUINT32(&MF_SA_D3D11_AWARE) }.unwrap_or(0);
                debug!(
                    name = %friendly_name,
                    is_async,
                    d3d11_aware,
                    "inspected hardware MFT attributes"
                );
            }
        }

        // Resolve stream IDs (`E_NOTIMPL` means stream IDs are 0..N-1 per MF contract).
        let (in_stream_id, out_stream_id) = resolve_mft_stream_ids(&transform);

        // Bind shared D3D11 DXGI device manager ONLY for hardware MFTs (software MFTs use CPU NV12).
        if is_hardware {
            let dm_raw = d3d.mf_device_manager.as_raw() as usize;
            // SAFETY: Passing `IMFDXGIDeviceManager` raw pointer via `MFT_MESSAGE_SET_D3D_MANAGER`.
            unsafe { transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, dm_raw) }.map_err(
                |e| HostError::Other(format!("MFT_MESSAGE_SET_D3D_MANAGER failed: {e}")),
            )?;
        }

        let codec_api = transform.cast::<ICodecAPI>().ok();

        // Configure ICodecAPI low-latency / IP-only parameters BEFORE setting media types (some
        // vendor MFTs lock B-frame count once types are negotiated).
        if let Some(ref api) = codec_api {
            apply_low_latency_codec_api(api, bitrate_bps, fps);
        }

        // Output media type MUST be set BEFORE input media type on MF video encoders.
        set_output_media_type(
            &transform,
            out_stream_id,
            codec,
            width,
            height,
            fps,
            bitrate_bps,
        )?;
        set_input_media_type(&transform, in_stream_id, width, height, fps, !is_hardware)?;

        // Re-apply ICodecAPI after setting media types as some drivers reset defaults on type set.
        if let Some(ref api) = codec_api {
            apply_low_latency_codec_api(api, bitrate_bps, fps);
        }

        // Inspect output stream buffer ownership requirements.
        // SAFETY: Reading output stream buffer info.
        let out_info = unsafe { transform.GetOutputStreamInfo(out_stream_id) }
            .map_err(|e| HostError::Other(format!("GetOutputStreamInfo failed: {e}")))?;
        let provides_mask =
            (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let mft_provides_samples = (out_info.dwFlags & provides_mask) != 0;
        let output_buffer_min_size = out_info.cbSize.max(MIN_MFT_OUTPUT_BUFFER_BYTES);

        let mut framer = AnnexBFramer::new(codec)
            .map_err(|e| HostError::Other(format!("AnnexBFramer init failed: {e}")))?;
        let mut pending_config =
            seed_framer_from_mft_header(&transform, out_stream_id, &mut framer);

        // Start streaming. Async MFTs require `NOTIFY_START_OF_STREAM` to begin posting
        // `METransformNeedInput`; synchronous software MFTs may return `E_NOTIMPL`.
        // SAFETY: Sending standard Media Foundation begin/start-of-stream notifications.
        unsafe {
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
        }
        let start_res = unsafe { transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0) };
        if let Err(err) = start_res {
            if event_gen.is_some() {
                return Err(HostError::Other(format!(
                    "MFT_MESSAGE_NOTIFY_START_OF_STREAM failed on async MFT: {err}"
                )));
            }
            debug!(
                name = %friendly_name,
                %err,
                "sync MFT ignored MFT_MESSAGE_NOTIFY_START_OF_STREAM (non-fatal)"
            );
        }

        // Some MFTs only populate `MF_MT_MPEG_SEQUENCE_HEADER` after `START_OF_STREAM`.
        if pending_config.is_none() {
            pending_config = seed_framer_from_mft_header(&transform, out_stream_id, &mut framer);
        }

        let staging = if is_hardware {
            None
        } else {
            Some(StagingReadback::new(d3d.clone()))
        };

        Ok(Self {
            d3d,
            transform,
            friendly_name,
            is_hardware,
            in_stream_id,
            out_stream_id,
            event_gen,
            codec_api,
            vp: None,
            staging,
            nv12_cpu_buf: Vec::new(),
            framer,
            pending_config,
            queued_outputs: VecDeque::new(),
            pending_need_input: 0,
            pending_have_output: 0,
            codec,
            width,
            height,
            fps,
            bitrate_bps,
            mft_provides_samples,
            output_buffer_min_size,
            streaming_started: true,
            need_initial_idr: true,
            has_emitted_output: false,
            frames_fed_without_output: 0,
        })
    }

    fn is_stalled(&self, limit: u32) -> bool {
        !self.has_emitted_output && self.frames_fed_without_output >= limit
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
        let request_idr = force_idr || self.need_initial_idr;
        let (tex_w, tex_h) = query_texture_dims(bgra_tex);
        let (eff_src_w, eff_src_h) = clamp_src_to_texture(src_w, src_h, tex_w, tex_h);

        let sample = if self.is_hardware {
            // Ensure GPU VideoProcessor matches clamped source & target dimensions so
            // `VideoProcessorBlt` never fails with `E_INVALIDARG` on transient resize mismatches.
            let need_vp_rebuild = self.vp.as_ref().is_none_or(|vp| {
                vp.src_w != eff_src_w
                    || vp.src_h != eff_src_h
                    || vp.dst_w != self.width
                    || vp.dst_h != self.height
            });
            if need_vp_rebuild {
                self.vp = Some(VideoProcessorBgraToNv12::new(
                    &self.d3d,
                    eff_src_w,
                    eff_src_h,
                    self.width,
                    self.height,
                    self.fps,
                )?);
            }

            let nv12_tex = self
                .vp
                .as_mut()
                .ok_or_else(|| HostError::Other("VideoProcessor missing".to_owned()))?
                .convert(bgra_tex)?;

            wrap_nv12_texture_sample(&nv12_tex, self.width, self.height, pts_us, self.fps)?
        } else {
            let staging = self
                .staging
                .get_or_insert_with(|| StagingReadback::new(self.d3d.clone()));
            let raw_bgra = staging.read_bgra(bgra_tex, eff_src_w, eff_src_h)?;
            convert_bgra_to_nv12(
                raw_bgra,
                eff_src_w,
                eff_src_h,
                self.width,
                self.height,
                &mut self.nv12_cpu_buf,
            );
            wrap_nv12_memory_sample(&self.nv12_cpu_buf, pts_us, self.fps)?
        };

        let first_output = if self.event_gen.is_some() {
            self.pump_async(&sample, request_idr)?
        } else {
            self.pump_sync(&sample, request_idr)?
        };

        let mut next_annex_b = first_output.or_else(|| self.queued_outputs.pop_front());
        while let Some(bytes) = next_annex_b {
            if !bytes.is_empty() {
                let framed = self.framer.push_annex_b(&bytes).map_err(|e| {
                    HostError::Other(format!("Annex-B -> AVCC/HVCC framing failed: {e}"))
                })?;

                // Always preserve newly parsed parameter sets even if this access unit had no VCL slice.
                if let Some(cfg) = framed.config {
                    self.pending_config = Some(cfg);
                }

                if !framed.data.is_empty() {
                    // Last-chance check of `MF_MT_MPEG_SEQUENCE_HEADER` if parameter sets were not
                    // inline and not yet seeded (some drivers populate it lazily on first output).
                    if self.pending_config.is_none()
                        && self.framer.current_config().is_none()
                        && let Some(cfg) = seed_framer_from_mft_header(
                            &self.transform,
                            self.out_stream_id,
                            &mut self.framer,
                        )
                    {
                        self.pending_config = Some(cfg);
                    }

                    self.has_emitted_output = true;
                    self.frames_fed_without_output = 0;
                    if framed.is_keyframe {
                        self.need_initial_idr = false;
                    }

                    let config = self.pending_config.take();
                    return Ok(Some(EncodedPacket {
                        config,
                        data: framed.data,
                        is_keyframe: framed.is_keyframe,
                        width_px: self.width,
                        height_px: self.height,
                    }));
                }
            }
            next_annex_b = self.queued_outputs.pop_front();
        }

        Ok(None)
    }

    fn apply_force_idr_if_requested(&self, force_idr: bool) {
        if force_idr && let Some(ref api) = self.codec_api {
            let v = VARIANT::from(1u32);
            // SAFETY: Requesting immediate IDR on the next encoded frame.
            let _ = unsafe { api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &v) };
        }
    }

    /// Non-blockingly drain all currently queued async MFT events into `pending_need_input` /
    /// `pending_have_output`, surfacing `MEError` or failed event statuses immediately.
    fn poll_events_nonblocking(&mut self) -> Result<bool, HostError> {
        let Some(event_gen) = self.event_gen.clone() else {
            return Ok(false);
        };
        let mut saw_any = false;
        for _ in 0..64 {
            // SAFETY: Non-blocking `GetEvent(MF_EVENT_FLAG_NO_WAIT)` poll.
            match unsafe { event_gen.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => {
                    saw_any = true;
                    // SAFETY: Checking asynchronous event status HRESULT.
                    if let Err(hr) = unsafe { event.GetStatus() } {
                        return Err(HostError::Other(format!(
                            "async MFT '{}' event reported failure status: {hr}",
                            self.friendly_name
                        )));
                    }
                    // SAFETY: Reading event type discriminant.
                    let ev_type = unsafe { event.GetType() }.map_err(|e| {
                        HostError::Other(format!("IMFMediaEvent::GetType failed: {e}"))
                    })?;

                    if ev_type == METransformNeedInput.0 as u32 {
                        self.pending_need_input = self.pending_need_input.saturating_add(1);
                    } else if ev_type == METransformHaveOutput.0 as u32 {
                        self.pending_have_output = self.pending_have_output.saturating_add(1);
                    } else if ev_type == MEError.0 as u32 {
                        return Err(HostError::Other(format!(
                            "async MFT '{}' emitted MEError",
                            self.friendly_name
                        )));
                    } else {
                        debug!(
                            name = %self.friendly_name,
                            ev_type,
                            "ignoring auxiliary async MFT event"
                        );
                    }
                }
                Err(err) if err.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                Err(err) => {
                    return Err(HostError::Other(format!(
                        "IMFMediaEventGenerator::GetEvent failed on '{}': {err}",
                        self.friendly_name
                    )));
                }
            }
        }
        Ok(saw_any)
    }

    fn drain_all_pending_outputs(&mut self) -> Result<(), HostError> {
        while self.pending_have_output > 0 {
            self.pending_have_output -= 1;
            if let Some(bytes) = self.drain_output_sample(false)?
                && !bytes.is_empty()
            {
                self.queued_outputs.push_back(bytes);
            }
        }
        Ok(())
    }

    fn pump_async(
        &mut self,
        sample: &IMFSample,
        force_idr: bool,
    ) -> Result<Option<Vec<u8>>, HostError> {
        // 1. Drain any already-queued events and pull ready outputs first so we never
        //    deadlock waiting for `METransformNeedInput` behind a full output queue.
        self.poll_events_nonblocking()?;
        self.drain_all_pending_outputs()?;

        // 2. Wait with a bounded timeout for a `METransformNeedInput` token before calling
        //    `ProcessInput` (MSDN async MFT contract forbids `ProcessInput` without a token).
        if self.pending_need_input == 0 {
            let wait_budget = if self.has_emitted_output {
                Duration::from_millis(100)
            } else {
                Duration::from_millis(80)
            };
            let now = Instant::now();
            let deadline = now + wait_budget;
            let spin_until = now + Duration::from_millis(2);
            while self.pending_need_input == 0 && Instant::now() < deadline {
                self.poll_events_nonblocking()?;
                self.drain_all_pending_outputs()?;
                if self.pending_need_input > 0 {
                    break;
                }
                if Instant::now() < spin_until {
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }

        // 3. Feed `sample` if we hold a `METransformNeedInput` token.
        if self.pending_need_input > 0 {
            self.apply_force_idr_if_requested(force_idr);
            self.pending_need_input -= 1;
            // SAFETY: Feeding input sample to async MFT after consuming one `METransformNeedInput`.
            match unsafe { self.transform.ProcessInput(self.in_stream_id, sample, 0) } {
                Ok(()) => {
                    self.frames_fed_without_output =
                        self.frames_fed_without_output.saturating_add(1);
                }
                Err(err) if err.code() == MF_E_NOTACCEPTING => {
                    // Drain any outputs that became ready and retry once if a token appears.
                    self.poll_events_nonblocking()?;
                    self.drain_all_pending_outputs()?;
                }
                Err(err) => {
                    return Err(HostError::Other(format!(
                        "async MFT '{}' ProcessInput failed: {err}",
                        self.friendly_name
                    )));
                }
            }
        } else if self.queued_outputs.is_empty() {
            // Timed out without NeedInput or HaveOutput — accelerate stall detection.
            self.frames_fed_without_output = self.frames_fed_without_output.saturating_add(2);
            return Ok(None);
        }

        // 4. Poll/wait briefly for `METransformHaveOutput` if no output is queued yet.
        if self.queued_outputs.is_empty() {
            let now = Instant::now();
            // If the MFT already has additional `METransformNeedInput` tokens waiting, give it a
            // brief ~3ms grace window to emit output before returning `None` so pipelined HW MFTs
            // (which need 2-6 input frames before their first output) fill their pipeline quickly.
            let initial_budget = if self.pending_need_input > 0 {
                Duration::from_millis(3)
            } else {
                Duration::from_millis(40)
            };
            let mut deadline = now + initial_budget;
            let spin_until = now + Duration::from_millis(2);

            loop {
                self.poll_events_nonblocking()?;
                self.drain_all_pending_outputs()?;
                if !self.queued_outputs.is_empty() {
                    break;
                }
                let t = Instant::now();
                if t >= deadline {
                    break;
                }
                if self.pending_need_input > 0 {
                    let short_deadline = t + Duration::from_millis(3);
                    if short_deadline < deadline {
                        deadline = short_deadline;
                    }
                }
                if t < spin_until {
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }

        Ok(self.queued_outputs.pop_front())
    }

    fn pump_sync(
        &mut self,
        sample: &IMFSample,
        force_idr: bool,
    ) -> Result<Option<Vec<u8>>, HostError> {
        self.apply_force_idr_if_requested(force_idr);

        // SAFETY: Feeding input sample synchronously to MFT.
        let mut input_res = unsafe { self.transform.ProcessInput(self.in_stream_id, sample, 0) };
        if let Err(ref err) = input_res
            && err.code() == MF_E_NOTACCEPTING
        {
            // Drain pending output(s) and retry `ProcessInput` once.
            if let Some(bytes) = self.drain_output_sample(true)?
                && !bytes.is_empty()
            {
                self.queued_outputs.push_back(bytes);
            }
            self.apply_force_idr_if_requested(force_idr);
            input_res = unsafe { self.transform.ProcessInput(self.in_stream_id, sample, 0) };
        }
        input_res.map_err(|e| {
            HostError::Other(format!(
                "sync MFT '{}' ProcessInput failed: {e}",
                self.friendly_name
            ))
        })?;
        self.frames_fed_without_output = self.frames_fed_without_output.saturating_add(1);

        // Drain any outputs ready after feeding this frame (bounded to avoid spinning).
        for _ in 0..8 {
            match self.drain_output_sample(true)? {
                Some(bytes) if !bytes.is_empty() => {
                    self.queued_outputs.push_back(bytes);
                }
                _ => break,
            }
        }

        Ok(self.queued_outputs.pop_front())
    }

    fn drain_output_sample(
        &mut self,
        retry_on_stream_change: bool,
    ) -> Result<Option<Vec<u8>>, HostError> {
        let max_attempts = if retry_on_stream_change { 2 } else { 1 };
        for _ in 0..max_attempts {
            let allocated_sample = if self.mft_provides_samples {
                None
            } else {
                // SAFETY: Creating output sample + memory buffer when MFT does not provide its own.
                let s = unsafe { MFCreateSample() }
                    .map_err(|e| HostError::Other(format!("MFCreateSample(out) failed: {e}")))?;
                let b = unsafe { MFCreateMemoryBuffer(self.output_buffer_min_size) }
                    .map_err(|e| HostError::Other(format!("MFCreateMemoryBuffer failed: {e}")))?;
                unsafe { s.AddBuffer(&b) }.map_err(|e| {
                    HostError::Other(format!("IMFSample::AddBuffer(out) failed: {e}"))
                })?;
                Some(s)
            };

            let mut out_buf = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.out_stream_id,
                pSample: ManuallyDrop::new(allocated_sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            };
            let mut status: u32 = 0;

            // SAFETY: Pulling encoded output sample from MFT output stream.
            let res = unsafe {
                self.transform
                    .ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status)
            };

            // Reclaim COM ownership of any sample/events returned in `out_buf`.
            // SAFETY: Moving out of `ManuallyDrop` fields exactly once.
            let sample_opt = unsafe { ManuallyDrop::take(&mut out_buf.pSample) };
            let _events_opt = unsafe { ManuallyDrop::take(&mut out_buf.pEvents) };
            let buf_status = out_buf.dwStatus;

            match res {
                Ok(()) => {
                    if (buf_status & (MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE.0 as u32)) != 0
                        && let Some(cfg) = seed_framer_from_mft_header(
                            &self.transform,
                            self.out_stream_id,
                            &mut self.framer,
                        )
                    {
                        self.pending_config = Some(cfg);
                    }
                    if (buf_status & (MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE.0 as u32)) != 0 {
                        return Ok(None);
                    }
                    let Some(sample) = sample_opt else {
                        return Ok(None);
                    };
                    return extract_sample_bytes(&sample).map(Some);
                }
                Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    debug!(
                        name = %self.friendly_name,
                        "MFT signaled MF_E_TRANSFORM_STREAM_CHANGE; renegotiating output type"
                    );
                    self.handle_stream_change()?;
                    if !retry_on_stream_change {
                        // Async MFTs post a new `METransformHaveOutput` after output type renegotiation.
                        return Ok(None);
                    }
                }
                Err(err) => {
                    return Err(HostError::Other(format!(
                        "MFT '{}' ProcessOutput failed: {err}",
                        self.friendly_name
                    )));
                }
            }
        }
        Ok(None)
    }

    fn handle_stream_change(&mut self) -> Result<(), HostError> {
        let target_subtype = if self.codec == CodecKind::Hvc1 {
            MFVideoFormat_HEVC
        } else {
            MFVideoFormat_H264
        };

        let mut negotiated = false;
        for idx in 0..32u32 {
            // SAFETY: Enumerating updated available output types after `MF_E_TRANSFORM_STREAM_CHANGE`.
            let Ok(avail) = (unsafe {
                self.transform
                    .GetOutputAvailableType(self.out_stream_id, idx)
            }) else {
                break;
            };
            let matches_subtype = unsafe { avail.GetGUID(&MF_MT_SUBTYPE) }
                .map(|g| g == target_subtype)
                .unwrap_or(false);
            if !matches_subtype {
                continue;
            }
            // Populate any missing core attributes on partial available types before calling `SetOutputType`.
            // SAFETY: Setting standard MF media type attributes on the enumerated output type.
            unsafe {
                if avail.GetUINT64(&MF_MT_FRAME_SIZE).is_err() {
                    let _ =
                        avail.SetUINT64(&MF_MT_FRAME_SIZE, pack_mf_u64(self.width, self.height));
                }
                if avail.GetUINT64(&MF_MT_FRAME_RATE).is_err() {
                    let _ = avail.SetUINT64(&MF_MT_FRAME_RATE, pack_mf_u64(self.fps.max(1), 1));
                }
                if avail.GetUINT32(&MF_MT_AVG_BITRATE).is_err() {
                    let _ = avail.SetUINT32(&MF_MT_AVG_BITRATE, self.bitrate_bps);
                }
                if avail.GetUINT32(&MF_MT_INTERLACE_MODE).is_err() {
                    let _ = avail
                        .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
                }
                if avail.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO).is_err() {
                    let _ = avail.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_mf_u64(1, 1));
                }
            }
            if unsafe { self.transform.SetOutputType(self.out_stream_id, &avail, 0) }.is_ok() {
                negotiated = true;
                break;
            }
        }

        if !negotiated {
            set_output_media_type(
                &self.transform,
                self.out_stream_id,
                self.codec,
                self.width,
                self.height,
                self.fps,
                self.bitrate_bps,
            )?;
        }

        // Refresh output stream buffer info after stream change.
        if let Ok(out_info) = unsafe { self.transform.GetOutputStreamInfo(self.out_stream_id) } {
            let provides_mask = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            self.mft_provides_samples = (out_info.dwFlags & provides_mask) != 0;
            self.output_buffer_min_size = out_info.cbSize.max(MIN_MFT_OUTPUT_BUFFER_BYTES);
        }

        if let Some(cfg) =
            seed_framer_from_mft_header(&self.transform, self.out_stream_id, &mut self.framer)
        {
            self.pending_config = Some(cfg);
        }
        Ok(())
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        if self.streaming_started {
            // SAFETY: Flushing and shutting down MFT stream cleanly.
            unsafe {
                let _ = self
                    .transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                if self.is_hardware {
                    let _ = self
                        .transform
                        .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                }
            }
        }
    }
}

fn resolve_mft_stream_ids(transform: &IMFTransform) -> (u32, u32) {
    let mut in_ids = [0u32; 1];
    let mut out_ids = [0u32; 1];
    // SAFETY: Querying single-input/single-output video encoder stream IDs (`E_NOTIMPL` => 0, 0).
    if unsafe { transform.GetStreamIDs(&mut in_ids, &mut out_ids) }.is_ok() {
        (in_ids[0], out_ids[0])
    } else {
        (0, 0)
    }
}

fn apply_low_latency_codec_api(api: &ICodecAPI, bitrate_bps: u32, fps: u32) {
    let low_latency = VARIANT::from(true);
    let zero_b_frames = VARIANT::from(0u32);
    let rc_low_delay = VARIANT::from(eAVEncCommonRateControlMode_LowDelayVBR.0 as u32);
    let rc_cbr = VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32);
    let mean_br = VARIANT::from(bitrate_bps.clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS));
    let gop_size = VARIANT::from(fps.clamp(15, 60) * 2);

    // Best-effort per vendor driver; some drivers reject individual properties while accepting others.
    // SAFETY: Setting standard `ICodecAPI` properties with properly typed `VARIANT`s.
    unsafe {
        let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &low_latency);
        let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &zero_b_frames);
        if api
            .SetValue(&CODECAPI_AVEncCommonRateControlMode, &rc_low_delay)
            .is_err()
        {
            let _ = api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &rc_cbr);
        }
        let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &mean_br);
        let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &gop_size);
    }
}

fn set_output_media_type(
    transform: &IMFTransform,
    out_stream_id: u32,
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

    let profiles: &[Option<u32>] = if codec == CodecKind::Hvc1 {
        &[Some(eAVEncH265VProfile_Main_420_8.0 as u32), None]
    } else {
        &[
            Some(eAVEncH264VProfile_High.0 as u32),
            Some(eAVEncH264VProfile_Main.0 as u32),
            Some(eAVEncH264VProfile_Base.0 as u32),
            None,
        ]
    };

    let mut last_err: Option<windows::core::Error> = None;
    for &profile_opt in profiles {
        // SAFETY: Creating and populating Media Foundation output `IMFMediaType`.
        let out_type: IMFMediaType = unsafe { MFCreateMediaType() }
            .map_err(|e| HostError::Other(format!("MFCreateMediaType(out) failed: {e}")))?;

        let res = (|| -> windows::core::Result<()> {
            unsafe {
                out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                out_type.SetGUID(&MF_MT_SUBTYPE, &out_subtype)?;
                out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)?;
                out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_mf_u64(width, height))?;
                out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_mf_u64(fps.max(1), 1))?;
                out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                let _ = out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_mf_u64(1, 1));
                if let Some(profile) = profile_opt {
                    let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, profile);
                }
                transform.SetOutputType(out_stream_id, &out_type, 0)?;
            }
            Ok(())
        })();

        match res {
            Ok(()) => return Ok(()),
            Err(err) => last_err = Some(err),
        }
    }

    Err(HostError::Other(format!(
        "SetOutputType({codec:?}) failed: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".to_owned())
    )))
}

fn set_input_media_type(
    transform: &IMFTransform,
    in_stream_id: u32,
    width: u32,
    height: u32,
    fps: u32,
    set_cpu_stride: bool,
) -> Result<(), HostError> {
    let configure_in_type = |in_type: &IMFMediaType| -> windows::core::Result<()> {
        // SAFETY: Populating standard NV12 input media type attributes.
        unsafe {
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_mf_u64(width, height))?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_mf_u64(fps.max(1), 1))?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            let _ = in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_mf_u64(1, 1));
            let _ = in_type.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1);
            if set_cpu_stride {
                let _ = in_type.SetUINT32(&MF_MT_DEFAULT_STRIDE, width);
            }
            transform.SetInputType(in_stream_id, in_type, 0)?;
        }
        Ok(())
    };

    // First try negotiating from an available NV12 input type advertised by the MFT so any
    // vendor-specific template attributes are preserved.
    for idx in 0..64u32 {
        // SAFETY: Enumerating advertised input media types on stream `in_stream_id`.
        let Ok(avail) = (unsafe { transform.GetInputAvailableType(in_stream_id, idx) }) else {
            break;
        };
        let is_nv12 = unsafe { avail.GetGUID(&MF_MT_SUBTYPE) }
            .map(|g| g == MFVideoFormat_NV12)
            .unwrap_or(false);
        if is_nv12 && configure_in_type(&avail).is_ok() {
            return Ok(());
        }
    }

    // Fallback: construct a fresh NV12 input media type directly.
    // SAFETY: Creating Media Foundation input `IMFMediaType`.
    let in_type: IMFMediaType = unsafe { MFCreateMediaType() }
        .map_err(|e| HostError::Other(format!("MFCreateMediaType(in) failed: {e}")))?;
    configure_in_type(&in_type)
        .map_err(|e| HostError::Other(format!("SetInputType(NV12) failed: {e}")))
}

fn seed_framer_from_mft_header(
    transform: &IMFTransform,
    out_stream_id: u32,
    framer: &mut AnnexBFramer,
) -> Option<VideoConfigPayload> {
    // SAFETY: Querying optional out-of-band `MF_MT_MPEG_SEQUENCE_HEADER` from output type.
    let out_type = unsafe { transform.GetOutputCurrentType(out_stream_id) }.ok()?;
    let len = unsafe { out_type.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) }.ok()?;
    if len == 0 {
        return None;
    }
    let mut blob = vec![0u8; len as usize];
    // SAFETY: Copying sequence header blob into pre-sized buffer.
    if unsafe { out_type.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None) }.is_ok() {
        framer.push_parameter_sets(&blob).ok().flatten()
    } else {
        None
    }
}

fn wrap_nv12_texture_sample(
    nv12_tex: &ID3D11Texture2D,
    width: u32,
    height: u32,
    pts_us: u64,
    fps: u32,
) -> Result<IMFSample, HostError> {
    // SAFETY: Wrapping GPU NV12 texture zero-copy into an `IMFMediaBuffer`.
    let buffer: IMFMediaBuffer =
        unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12_tex, 0, false) }
            .map_err(|e| HostError::Other(format!("MFCreateDXGISurfaceBuffer failed: {e}")))?;

    let fallback_len = width.saturating_mul(height).saturating_mul(3) / 2;
    let contiguous_len = buffer
        .cast::<IMF2DBuffer>()
        .ok()
        .and_then(|buf2d| unsafe { buf2d.GetContiguousLength() }.ok())
        .unwrap_or(fallback_len);
    // SAFETY: Setting current length on DXGI surface buffer as required by MF encoders.
    let _ = unsafe { buffer.SetCurrentLength(contiguous_len) };

    attach_buffer_to_sample(&buffer, pts_us, fps)
}

fn wrap_nv12_memory_sample(
    nv12_bytes: &[u8],
    pts_us: u64,
    fps: u32,
) -> Result<IMFSample, HostError> {
    let byte_len = u32::try_from(nv12_bytes.len())
        .map_err(|_| HostError::Other("NV12 CPU buffer exceeds u32::MAX".to_owned()))?;
    // SAFETY: Creating CPU memory buffer and copying NV12 bytes into it.
    let buffer = unsafe { MFCreateMemoryBuffer(byte_len) }
        .map_err(|e| HostError::Other(format!("MFCreateMemoryBuffer(in) failed: {e}")))?;

    let mut dst_ptr: *mut u8 = std::ptr::null_mut();
    let mut max_len: u32 = 0;
    // SAFETY: Locking memory buffer to copy NV12 frame bytes.
    unsafe { buffer.Lock(&mut dst_ptr, Some(&mut max_len), None) }
        .map_err(|e| HostError::Other(format!("IMFMediaBuffer::Lock(in) failed: {e}")))?;

    let copy_ok = if !dst_ptr.is_null() && (max_len as usize) >= nv12_bytes.len() {
        // SAFETY: `dst_ptr` is valid for at least `nv12_bytes.len()` bytes until `Unlock`.
        unsafe {
            std::ptr::copy_nonoverlapping(nv12_bytes.as_ptr(), dst_ptr, nv12_bytes.len());
        }
        true
    } else {
        false
    };

    // SAFETY: Always unlocking buffer after copy.
    let _ = unsafe { buffer.Unlock() };
    if !copy_ok {
        return Err(HostError::Other(
            "MFCreateMemoryBuffer(in) returned undersized or null buffer".to_owned(),
        ));
    }
    // SAFETY: Marking valid byte length of the populated NV12 buffer.
    unsafe { buffer.SetCurrentLength(byte_len) }
        .map_err(|e| HostError::Other(format!("IMFMediaBuffer::SetCurrentLength failed: {e}")))?;

    attach_buffer_to_sample(&buffer, pts_us, fps)
}

fn attach_buffer_to_sample(
    buffer: &IMFMediaBuffer,
    pts_us: u64,
    fps: u32,
) -> Result<IMFSample, HostError> {
    // SAFETY: Creating `IMFSample` and attaching buffer + timestamps in 100ns MF units.
    let sample = unsafe { MFCreateSample() }
        .map_err(|e| HostError::Other(format!("MFCreateSample failed: {e}")))?;
    let pts_100ns = (pts_us.saturating_mul(10)) as i64;
    let duration_100ns = (10_000_000i64 / i64::from(fps.max(1))).max(1);
    (|| -> windows::core::Result<()> {
        unsafe {
            sample.AddBuffer(buffer)?;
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
// CPU Readback helper (shared by MF SW MFT, optional `sw-openh264`, and `jpeg`)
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
        // Match staging texture dimensions to the actual source texture so `CopyResource`
        // never silently drops frames during transient WGC resize transitions.
        let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Querying texture descriptor on valid `ID3D11Texture2D`.
        unsafe {
            tex.GetDesc(&mut tex_desc);
        }
        let st_w = tex_desc.Width.max(1);
        let st_h = tex_desc.Height.max(1);
        let st_fmt = if tex_desc.Format.0 == 0 {
            DXGI_FORMAT_B8G8R8A8_UNORM
        } else {
            tex_desc.Format
        };

        if self.staging.is_none() || self.width != st_w || self.height != st_h {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: st_w,
                Height: st_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: st_fmt,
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
            unsafe { self.d3d.device.CreateTexture2D(&desc, None, Some(&mut st)) }
                .map_err(|e| HostError::Other(format!("CreateTexture2D(staging) failed: {e}")))?;
            self.staging = st;
            self.width = st_w;
            self.height = st_h;
        }
        let out_row_bytes = (width as usize) * 4;
        self.bgra_buf.resize(out_row_bytes * (height as usize), 0);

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

        let copy_w = width.min(st_w) as usize;
        let copy_h = height.min(st_h) as usize;
        let copy_row_bytes = copy_w * 4;
        let pitch = mapped.RowPitch as usize;
        if !mapped.pData.is_null() && pitch >= copy_row_bytes {
            // SAFETY: `mapped.pData` is valid for `st_h * pitch` bytes until `Unmap`.
            let src = unsafe {
                std::slice::from_raw_parts(mapped.pData.cast::<u8>(), (st_h as usize) * pitch)
            };
            for y in 0..copy_h {
                let s = &src[y * pitch..y * pitch + copy_row_bytes];
                let d = &mut self.bgra_buf[y * out_row_bytes..y * out_row_bytes + copy_row_bytes];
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
    scaled_bgra_buf: Vec<u8>,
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
            scaled_bgra_buf: Vec::new(),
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

    #[allow(clippy::too_many_arguments)]
    fn encode_bgra(
        &mut self,
        tex: &ID3D11Texture2D,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        pts_us: u64,
        force_idr: bool,
    ) -> Result<Option<EncodedPacket>, HostError> {
        let (tex_w, tex_h) = query_texture_dims(tex);
        let (eff_src_w, eff_src_h) = clamp_src_to_texture(src_w, src_h, tex_w, tex_h);
        let even_w = (dst_w & !1).max(2);
        let even_h = (dst_h & !1).max(2);
        let raw_bgra = self.staging.read_bgra(tex, eff_src_w, eff_src_h)?;

        let bgra_even: &[u8] = if even_w == eff_src_w && even_h == eff_src_h {
            raw_bgra
        } else {
            scale_bgra_buffer(
                raw_bgra,
                eff_src_w,
                eff_src_h,
                even_w,
                even_h,
                &mut self.scaled_bgra_buf,
            );
            &self.scaled_bgra_buf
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
        dst_w: u32,
        dst_h: u32,
    ) -> Result<EncodedPacket, HostError> {
        let (tex_w, tex_h) = query_texture_dims(tex);
        let (eff_src_w, eff_src_h) = clamp_src_to_texture(src_w, src_h, tex_w, tex_h);
        let target_w = dst_w.max(2);
        let target_h = dst_h.max(2);
        let bgra = self.staging.read_bgra(tex, eff_src_w, eff_src_h)?;
        convert_bgra_to_rgb_scaled(
            bgra,
            eff_src_w,
            eff_src_h,
            target_w,
            target_h,
            &mut self.rgb_buf,
        );

        let pixel_count = (target_w as usize) * (target_h as usize);
        let mut jpeg_bytes = Vec::with_capacity(pixel_count / 4);
        let mut cursor = Cursor::new(&mut jpeg_bytes);
        let mut enc = JpegEncoder::new_with_quality(&mut cursor, JPEG_QUALITY);
        enc.encode(&self.rgb_buf, target_w, target_h, ExtendedColorType::Rgb8)
            .map_err(|e| HostError::Other(format!("JPEG encode failed: {e}")))?;

        Ok(EncodedPacket {
            config: None,
            data: jpeg_bytes,
            is_keyframe: true,
            width_px: target_w,
            height_px: target_h,
        })
    }
}

// ---------------------------------------------------------------------------
// Unified tiered Windows encoder
// ---------------------------------------------------------------------------

enum EncoderImpl {
    MfHw(Box<MfEncoder>),
    MfSw(Box<MfEncoder>),
    #[cfg(feature = "sw-openh264")]
    OpenH264(Box<OpenH264SwEncoder>),
    Jpeg(JpegFallbackEncoder),
}

/// Tiered Windows video encoder following §3.6:
/// 1. Media Foundation async hardware MFT (`avc1` default, `hvc1` when `prefer_hevc && allow_hevc`)
/// 2. Media Foundation synchronous software MFT (`avc1`, Microsoft H.264 Encoder)
/// 3. Optional CPU `openh264` (`avc1`, behind `sw-openh264` Cargo feature)
/// 4. Binary JPEG (`image` crate, quality 75)
pub struct WindowsEncoder {
    d3d: D3d11Context,
    stream_cfg: StreamConfig,
    codec: CodecKind,
    backend: EncoderBackend,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    in_session_zero: bool,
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
        let in_session_zero = is_session_zero();
        if in_session_zero {
            info!(
                "WindowsEncoder running in Session 0; HW MFT will fall back cleanly to MF software MFT if restricted or stalled"
            );
        }

        // Try HEVC HW MFT first only if explicitly preferred and allowed.
        let want_hevc = stream_cfg.prefer_hevc
            && stream_cfg.allow_hevc
            && stream_cfg.codecs.contains(&CodecKind::Hvc1);
        let want_avc = stream_cfg.codecs.contains(&CodecKind::Avc1);
        let allow_hevc_fallback =
            !want_avc && stream_cfg.allow_hevc && stream_cfg.codecs.contains(&CodecKind::Hvc1);

        if want_hevc {
            let br = estimate_initial_bitrate(enc_w, enc_h, fps, CodecKind::Hvc1);
            match MfEncoder::new_hardware(d3d.clone(), CodecKind::Hvc1, enc_w, enc_h, fps, br) {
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
                        in_session_zero,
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
            match MfEncoder::new_hardware(d3d.clone(), CodecKind::Avc1, enc_w, enc_h, fps, br) {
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
                        in_session_zero,
                        inner: EncoderImpl::MfHw(Box::new(mf)),
                    });
                }
                Err(err) => {
                    warn!(%err, "MF hardware H.264 MFT unavailable; trying MF software MFT");
                }
            }
        }

        if allow_hevc_fallback {
            let br = estimate_initial_bitrate(enc_w, enc_h, fps, CodecKind::Hvc1);
            if let Ok(mf) =
                MfEncoder::new_hardware(d3d.clone(), CodecKind::Hvc1, enc_w, enc_h, fps, br)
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
                    in_session_zero,
                    inner: EncoderImpl::MfHw(Box::new(mf)),
                });
            }
        }

        // Software Media Foundation MFT fallback (Microsoft H.264 Encoder, synchronous).
        if want_avc {
            let br = estimate_initial_bitrate(enc_w, enc_h, fps, CodecKind::Avc1);
            match MfEncoder::new_software(d3d.clone(), CodecKind::Avc1, enc_w, enc_h, fps, br) {
                Ok(mf_sw) => {
                    return Ok(Self {
                        d3d,
                        stream_cfg,
                        codec: CodecKind::Avc1,
                        backend: EncoderBackend::Mediafoundation,
                        width: enc_w,
                        height: enc_h,
                        fps,
                        bitrate_bps: br,
                        in_session_zero,
                        inner: EncoderImpl::MfSw(Box::new(mf_sw)),
                    });
                }
                Err(err) => {
                    warn!(%err, "MF software H.264 MFT unavailable; trying openh264/JPEG fallback");
                }
            }
        }

        #[cfg(feature = "sw-openh264")]
        if want_avc {
            let br = estimate_initial_bitrate(enc_w, enc_h, fps, CodecKind::Avc1);
            match OpenH264SwEncoder::new(d3d.clone(), br, fps) {
                Ok(sw) => {
                    info!(
                        width = enc_w,
                        height = enc_h,
                        fps,
                        "using openh264 CPU H.264 fallback"
                    );
                    return Ok(Self {
                        d3d,
                        stream_cfg,
                        codec: CodecKind::Avc1,
                        backend: EncoderBackend::Openh264,
                        width: enc_w,
                        height: enc_h,
                        fps,
                        bitrate_bps: br,
                        in_session_zero,
                        inner: EncoderImpl::OpenH264(Box::new(sw)),
                    });
                }
                Err(err) => {
                    warn!(%err, "openh264 fallback init failed; dropping to JPEG");
                }
            }
        }

        info!(
            width = enc_w,
            height = enc_h,
            "using binary JPEG fallback encoder"
        );
        Ok(Self {
            d3d: d3d.clone(),
            stream_cfg,
            codec: CodecKind::Jpeg,
            backend: EncoderBackend::Jpeg,
            width: enc_w,
            height: enc_h,
            fps,
            bitrate_bps: 0,
            in_session_zero,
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

    /// Human-readable name of the active concrete encoder implementation (for diagnostics).
    #[must_use]
    pub fn active_encoder_name(&self) -> &str {
        match &self.inner {
            EncoderImpl::MfHw(mf) | EncoderImpl::MfSw(mf) => &mf.friendly_name,
            #[cfg(feature = "sw-openh264")]
            EncoderImpl::OpenH264(_) => "openh264",
            EncoderImpl::Jpeg(_) => "jpeg",
        }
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
            EncoderImpl::MfHw(mf) | EncoderImpl::MfSw(mf) => mf.set_bitrate(next),
            #[cfg(feature = "sw-openh264")]
            EncoderImpl::OpenH264(sw) => sw.set_bitrate(next),
            EncoderImpl::Jpeg(_) => {}
        }
    }

    /// Update quality constraints (`max_edge` / `fps`) and rebuild MFT on next frame if dimensions changed.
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

    /// Encode one captured BGRA D3D11 texture, automatically rebuilding on resolution change and
    /// falling back down the encoder ladder if a hardware/software MFT errors or stalls.
    pub fn encode_texture(
        &mut self,
        bgra_tex: &ID3D11Texture2D,
        src_w: u32,
        src_h: u32,
        pts_us: u64,
        mut force_idr: bool,
    ) -> Result<Option<EncodedPacket>, HostError> {
        let (tex_w, tex_h) = query_texture_dims(bgra_tex);
        let (eff_src_w, eff_src_h) = clamp_src_to_texture(src_w, src_h, tex_w, tex_h);
        let (target_w, target_h) =
            compute_encode_dimensions(eff_src_w, eff_src_h, self.stream_cfg.max_edge);

        if target_w != self.width || target_h != self.height {
            self.reconfigure_dimensions(target_w, target_h)?;
            force_idr = true;
        }

        let hw_stall_limit = if self.in_session_zero {
            HW_MFT_SESSION0_STALL_FRAME_LIMIT
        } else {
            HW_MFT_STALL_FRAME_LIMIT
        };

        // Bounded cascade across fallback tiers (MfHw -> MfSw -> OpenH264 -> Jpeg) so a
        // runtime error or stall on one tier seamlessly falls through without dropping the stream.
        for _ in 0..3 {
            let fallback_reason: Option<(bool, String)> = match &mut self.inner {
                EncoderImpl::MfHw(mf) => {
                    match mf.encode_bgra(bgra_tex, eff_src_w, eff_src_h, pts_us, force_idr) {
                        Ok(Some(pkt)) => return Ok(Some(pkt)),
                        Ok(None) => {
                            if mf.is_stalled(hw_stall_limit) {
                                Some((
                                    true,
                                    format!(
                                        "MF hardware MFT '{}' produced no output after {} frames",
                                        mf.friendly_name, mf.frames_fed_without_output
                                    ),
                                ))
                            } else {
                                return Ok(None);
                            }
                        }
                        Err(err) => Some((
                            true,
                            format!("MF hardware MFT '{}' failed: {err}", mf.friendly_name),
                        )),
                    }
                }
                EncoderImpl::MfSw(mf) => {
                    match mf.encode_bgra(bgra_tex, eff_src_w, eff_src_h, pts_us, force_idr) {
                        Ok(Some(pkt)) => return Ok(Some(pkt)),
                        Ok(None) => {
                            if mf.is_stalled(SW_MFT_STALL_FRAME_LIMIT) {
                                Some((
                                    false,
                                    format!(
                                        "MF software MFT '{}' produced no output after {} frames",
                                        mf.friendly_name, mf.frames_fed_without_output
                                    ),
                                ))
                            } else {
                                return Ok(None);
                            }
                        }
                        Err(err) => Some((
                            false,
                            format!("MF software MFT '{}' failed: {err}", mf.friendly_name),
                        )),
                    }
                }
                #[cfg(feature = "sw-openh264")]
                EncoderImpl::OpenH264(sw) => {
                    return sw.encode_bgra(
                        bgra_tex,
                        eff_src_w,
                        eff_src_h,
                        self.width,
                        self.height,
                        pts_us,
                        force_idr,
                    );
                }
                EncoderImpl::Jpeg(jpg) => {
                    return jpg
                        .encode_bgra(bgra_tex, eff_src_w, eff_src_h, self.width, self.height)
                        .map(Some);
                }
            };

            let Some((from_hw, reason)) = fallback_reason else {
                return Ok(None);
            };
            warn!(%reason, "falling back Windows video encoder tier");
            self.activate_fallback(from_hw);
            force_idr = true;
        }

        Ok(None)
    }

    fn activate_fallback(&mut self, allow_mf_sw: bool) {
        let want_avc = self.stream_cfg.codecs.contains(&CodecKind::Avc1);
        let br = if self.bitrate_bps > 0 {
            self.bitrate_bps
        } else {
            estimate_initial_bitrate(self.width, self.height, self.fps, CodecKind::Avc1)
        };

        // Release current MFT first before activating the replacement.
        self.inner = EncoderImpl::Jpeg(JpegFallbackEncoder::new(self.d3d.clone()));
        self.codec = CodecKind::Jpeg;
        self.backend = EncoderBackend::Jpeg;
        self.bitrate_bps = 0;

        if allow_mf_sw && want_avc {
            match MfEncoder::new_software(
                self.d3d.clone(),
                CodecKind::Avc1,
                self.width,
                self.height,
                self.fps,
                br,
            ) {
                Ok(mf_sw) => {
                    info!(
                        name = %mf_sw.friendly_name,
                        width = self.width,
                        height = self.height,
                        "switched Windows encoder to Media Foundation software MFT"
                    );
                    self.codec = CodecKind::Avc1;
                    self.backend = EncoderBackend::Mediafoundation;
                    self.bitrate_bps = br;
                    self.inner = EncoderImpl::MfSw(Box::new(mf_sw));
                    return;
                }
                Err(err) => {
                    warn!(%err, "MF software H.264 MFT fallback init failed; trying openh264/JPEG");
                }
            }
        }

        #[cfg(feature = "sw-openh264")]
        if want_avc {
            match OpenH264SwEncoder::new(self.d3d.clone(), br, self.fps) {
                Ok(sw) => {
                    info!(
                        width = self.width,
                        height = self.height,
                        "switched Windows encoder to openh264 CPU H.264 fallback"
                    );
                    self.codec = CodecKind::Avc1;
                    self.backend = EncoderBackend::Openh264;
                    self.bitrate_bps = br;
                    self.inner = EncoderImpl::OpenH264(Box::new(sw));
                    return;
                }
                Err(err) => {
                    warn!(%err, "openh264 fallback init failed; dropping to JPEG");
                }
            }
        }

        info!(
            width = self.width,
            height = self.height,
            "switched Windows encoder to binary JPEG fallback"
        );
    }

    fn reconfigure_dimensions(&mut self, new_w: u32, new_h: u32) -> Result<(), HostError> {
        self.width = new_w;
        self.height = new_h;
        let br = if self.bitrate_bps > 0 {
            self.bitrate_bps
        } else {
            estimate_initial_bitrate(new_w, new_h, self.fps, self.codec)
        };
        match &self.inner {
            EncoderImpl::MfHw(_) => {
                match MfEncoder::new_hardware(
                    self.d3d.clone(),
                    self.codec,
                    new_w,
                    new_h,
                    self.fps,
                    br,
                ) {
                    Ok(mf) => {
                        self.inner = EncoderImpl::MfHw(Box::new(mf));
                    }
                    Err(err) => {
                        warn!(%err, new_w, new_h, "MF hardware MFT reconfigure failed; falling back");
                        self.activate_fallback(true);
                    }
                }
            }
            EncoderImpl::MfSw(_) => {
                match MfEncoder::new_software(
                    self.d3d.clone(),
                    self.codec,
                    new_w,
                    new_h,
                    self.fps,
                    br,
                ) {
                    Ok(mf) => {
                        self.inner = EncoderImpl::MfSw(Box::new(mf));
                    }
                    Err(err) => {
                        warn!(%err, new_w, new_h, "MF software MFT reconfigure failed; falling back");
                        self.activate_fallback(false);
                    }
                }
            }
            #[cfg(feature = "sw-openh264")]
            EncoderImpl::OpenH264(_) => {}
            EncoderImpl::Jpeg(_) => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

    struct TestComGuard {
        should_uninit: bool,
    }

    impl TestComGuard {
        fn init_mta() -> Self {
            const RPC_E_CHANGED_MODE_HR: i32 = 0x8001_0106_u32 as i32;
            // SAFETY: Initializing COM MTA on this test thread.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            Self {
                should_uninit: hr.is_ok() && hr.0 != RPC_E_CHANGED_MODE_HR,
            }
        }
    }

    impl Drop for TestComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: Matching `CoInitializeEx` on this test thread.
                unsafe { CoUninitialize() };
            }
        }
    }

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

    #[test]
    fn luid_packing_and_adapter_priority() {
        let luid = LUID {
            LowPart: 0xDEAD_BEEF,
            HighPart: 0x0000_0012,
        };
        let packed = pack_luid_u64(luid);
        assert_eq!(packed, 0x0000_0012_DEAD_BEEF);
        assert_eq!(adapter_match_priority(Some(packed), Some(packed)), 0);
        assert_eq!(adapter_match_priority(Some(packed), None), 1);
        assert_eq!(adapter_match_priority(Some(packed), Some(packed + 1)), 2);
    }

    #[test]
    fn bgra_to_nv12_produces_expected_layout_and_values() {
        // 4x4 pure white BGRA frame -> Y=235, U=128, V=128.
        let white_bgra = vec![255u8; 4 * 4 * 4];
        let mut nv12 = Vec::new();
        convert_bgra_to_nv12(&white_bgra, 4, 4, 4, 4, &mut nv12);
        assert_eq!(nv12.len(), 4 * 4 * 3 / 2);
        assert!(nv12[..16].iter().all(|&y| y == 235));
        assert!(nv12[16..].iter().all(|&uv| uv == 128));

        // Downscale 8x8 black frame to 4x4 -> Y=16, U=128, V=128.
        let black_bgra = vec![0u8; 8 * 8 * 4];
        convert_bgra_to_nv12(&black_bgra, 8, 8, 4, 4, &mut nv12);
        assert_eq!(nv12.len(), 4 * 4 * 3 / 2);
        assert!(nv12[..16].iter().all(|&y| y == 16));
        assert!(nv12[16..].iter().all(|&uv| uv == 128));
    }

    #[test]
    fn clamp_src_to_texture_prevents_out_of_bounds_src_rect() {
        // Window grew to 1920x1080 while pre-Recreate pool texture is still 1280x720.
        assert_eq!(clamp_src_to_texture(1920, 1080, 1280, 720), (1280, 720));
        // Window shrank to 800x600 inside a 1280x720 texture -> keep 800x600 crop.
        assert_eq!(clamp_src_to_texture(800, 600, 1280, 720), (800, 600));
        // Zero descriptor dimensions fall back to requested dimensions (clamped >= 1).
        assert_eq!(clamp_src_to_texture(640, 480, 0, 0), (640, 480));
        assert_eq!(clamp_src_to_texture(0, 0, 640, 480), (1, 1));
    }

    #[test]
    fn fallback_scalers_downsample_to_target_max_edge_dimensions() {
        // 8x4 BGRA solid red (B=0, G=0, R=255, A=255) downscaled to 4x2.
        let mut bgra = Vec::with_capacity(8 * 4 * 4);
        for _ in 0..(8 * 4) {
            bgra.extend_from_slice(&[0u8, 0u8, 255u8, 255u8]);
        }

        let mut rgb = Vec::new();
        convert_bgra_to_rgb_scaled(&bgra, 8, 4, 4, 2, &mut rgb);
        assert_eq!(rgb.len(), 4 * 2 * 3);
        for px in rgb.as_chunks::<3>().0 {
            assert_eq!(px, &[255, 0, 0]);
        }

        let mut scaled_bgra = Vec::new();
        scale_bgra_buffer(&bgra, 8, 4, 4, 2, &mut scaled_bgra);
        assert_eq!(scaled_bgra.len(), 4 * 2 * 4);
        for px in scaled_bgra.as_chunks::<4>().0 {
            assert_eq!(px, &[0, 0, 255, 255]);
        }
    }

    /// Hardware/MF GPU integration test run on a real Windows host (P50) with `cargo test -- --ignored`:
    /// verifies shared `ID3D11Device` (`BGRA_SUPPORT | VIDEO_SUPPORT` + multithread) +
    /// `VideoProcessorBlt` BGRA→NV12 + Media Foundation MFT (hardware async MFT preferred, cleanly
    /// falling back to Microsoft H.264 software MFT if HW MFT is restricted in Session 0) producing
    /// valid ISO 14496-15 `avcC` `VideoConfig` + AVCC IDR keyframe via shared `avcc.rs` (§6.1).
    #[test]
    #[ignore = "requires a Windows host with D3D11 + Media Foundation H.264 MFT"]
    fn d3d11_video_processor_and_mf_hw_mft_produce_avcc_and_idr() {
        let _com = TestComGuard::init_mta();
        let d3d = D3d11Context::new().expect("D3D11Context::new should succeed on Windows GPU");
        let width = 640u32;
        let height = 360u32;

        // Create a synthetic BGRA texture initialized with a color gradient.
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
        // SAFETY: Creating test BGRA texture with valid initial pixel data.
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

        let started = Instant::now();
        let deadline = started + Duration::from_secs(15);
        let mut got_config = false;
        let mut got_keyframe = false;
        let mut frames_fed = 0u64;
        let mut packets_seen = 0u64;

        for i in 0..60u64 {
            if Instant::now() >= deadline {
                break;
            }
            frames_fed += 1;
            if let Some(pkt) = enc
                .encode_texture(&tex, width, height, i * 33_333, i == 0)
                .expect("encode_texture")
            {
                packets_seen += 1;
                if let Some(cfg_payload) = pkt.config {
                    assert!(
                        cfg_payload.codec.starts_with("avc1."),
                        "unexpected codec string: {}",
                        cfg_payload.codec
                    );
                    assert!(
                        cfg_payload.extradata.len() >= 7 && cfg_payload.extradata[0] == 1,
                        "expected valid ISO 14496-15 avcC extradata box, got {} bytes",
                        cfg_payload.extradata.len()
                    );
                    got_config = true;
                }
                if pkt.is_keyframe {
                    assert!(pkt.data.len() > 4, "empty IDR payload");
                    let first_nal_len =
                        u32::from_be_bytes([pkt.data[0], pkt.data[1], pkt.data[2], pkt.data[3]])
                            as usize;
                    assert!(
                        first_nal_len > 0 && first_nal_len <= pkt.data.len() - 4,
                        "expected valid 4-byte length-prefixed AVCC IDR, got first_nal_len={first_nal_len} total={}",
                        pkt.data.len()
                    );
                    got_keyframe = true;
                }
                if got_config && got_keyframe {
                    break;
                }
            }
        }

        let elapsed_ms = started.elapsed().as_millis();
        assert_eq!(
            enc.backend(),
            EncoderBackend::Mediafoundation,
            "expected MediaFoundation (HW or SW) backend, degraded to {:?} ({}) after {frames_fed} frames / {elapsed_ms} ms",
            enc.backend(),
            enc.active_encoder_name()
        );
        assert_eq!(enc.codec(), CodecKind::Avc1);
        assert!(
            got_config,
            "expected avcC VideoConfig from MF MFT '{}' (frames_fed={frames_fed}, packets_seen={packets_seen}, elapsed_ms={elapsed_ms})",
            enc.active_encoder_name()
        );
        assert!(
            got_keyframe,
            "expected IDR keyframe from MF MFT '{}' (frames_fed={frames_fed}, packets_seen={packets_seen}, elapsed_ms={elapsed_ms})",
            enc.active_encoder_name()
        );
    }
}
