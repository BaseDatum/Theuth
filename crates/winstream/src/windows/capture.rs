//! Windows.Graphics.Capture (WGC) per-window capture on a shared `ID3D11Device`,
//! runtime WinRT capability probing (`ApiInformation::IsPropertyPresent`),
//! pool recreation on resize, and `WTS_SESSION_LOCK` / `OpenInputDesktop` UAC
//! Secure Desktop watcher (design 240 §2.0, §2.1, §3.4, §5).

use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use windows::Foundation::Metadata::ApiInformation;
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureAccess, GraphicsCaptureAccessKind,
    GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK,
    WTS_SESSIONSTATE_UNLOCK, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW,
    WTSRegisterSessionNotification, WTSSessionInfoEx, WTSUnRegisterSessionNotification,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, GetUserObjectInformationW,
    OpenInputDesktop, UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
    GetMessageW, GetWindowTextLengthW, GetWindowTextW, HWND_MESSAGE, IsWindow, MSG, PM_NOREMOVE,
    PeekMessageW, PostMessageW, PostQuitMessage, PostThreadMessageW, RegisterClassW,
    TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_QUIT, WM_USER, WNDCLASSW,
};
use windows::core::{GUID, HRESULT, IUnknown, Interface, PCWSTR, PWSTR, h};

use crate::frame::{
    CodecKind, Frame, FrameFlags, FrameHeader, FrameType, GeometryPayload, REASON_WINDOW_CLOSED,
};
use crate::host::{
    ControlMode, EncoderBackend, HostError, HostPlatform, QualityUpdate, StreamConfig,
    WindowCapabilities,
};
use crate::windows::encoder::{D3d11Context, WindowsEncoder};
use crate::windows::resize::{get_window_logical_bounds, window_dpi_scale};
use crate::windows::{resolve_win_monitor, windows_machine_name};

const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
const WTS_SESSION_LOCK: usize = 0x7;
const WTS_SESSION_UNLOCK: usize = 0x8;
const DESKTOP_READOBJECTS: u32 = 0x0001;
const RPC_E_CHANGED_MODE_HR: i32 = 0x8001_0106_u32 as i32;
const E_ACCESSDENIED_HR: i32 = 0x8007_0005_u32 as i32;
const E_HANDLE_HR: i32 = 0x8007_0006_u32 as i32;
const E_INVALIDARG_HR: i32 = 0x8007_0057_u32 as i32;
const HRESULT_ERROR_INVALID_WINDOW_HANDLE: i32 = 0x8007_0578_u32 as i32;

/// Maximum transient restart retries after session unlock or monitor `Closed` (~5 seconds at 250ms).
pub const MAX_UNLOCK_RESTART_ATTEMPTS: u32 = 20;

const WTS_NOTIFY_NONE: u8 = 0;
const WTS_NOTIFY_LOCKED: u8 = 1;
const WTS_NOTIFY_UNLOCKED: u8 = 2;

/// Shared runtime controls updated by `WindowsHost` methods (`request_idr`, `set_control_mode`,
/// `resize_window`, `update_quality`, `close_stream`) and observed by the WGC capture loop.
pub struct CaptureSharedState {
    stop: AtomicBool,
    force_idr: AtomicBool,
    emit_geometry: AtomicBool,
    clamped: AtomicBool,
    degraded_inplace: AtomicBool,
    control_mode: AtomicU8,
    encoder_backend: AtomicU8,
    background_input: AtomicBool,
    session_locked: AtomicBool,
    wts_notification: AtomicU8,
    wts_event_dirty: AtomicBool,
    quality_update: Mutex<Option<QualityUpdate>>,
    wake_lock: Mutex<bool>,
    wake_cv: Condvar,
}

impl CaptureSharedState {
    /// Construct initial shared capture control state.
    pub fn new(background_input: bool, degraded_inplace: bool, initial_mode: ControlMode) -> Self {
        Self {
            stop: AtomicBool::new(false),
            force_idr: AtomicBool::new(true),
            emit_geometry: AtomicBool::new(true),
            clamped: AtomicBool::new(false),
            degraded_inplace: AtomicBool::new(degraded_inplace),
            control_mode: AtomicU8::new(mode_to_u8(initial_mode)),
            encoder_backend: AtomicU8::new(encoder_to_u8(EncoderBackend::Mediafoundation)),
            background_input: AtomicBool::new(background_input),
            session_locked: AtomicBool::new(false),
            wts_notification: AtomicU8::new(WTS_NOTIFY_NONE),
            wts_event_dirty: AtomicBool::new(false),
            quality_update: Mutex::new(None),
            wake_lock: Mutex::new(false),
            wake_cv: Condvar::new(),
        }
    }

    /// Update the live active encoder backend (called on init and after runtime fallback).
    pub fn set_encoder_backend(&self, backend: EncoderBackend) {
        self.encoder_backend
            .store(encoder_to_u8(backend), Ordering::Release);
    }

    /// Read the current active encoder backend.
    #[must_use]
    pub fn encoder_backend(&self) -> EncoderBackend {
        u8_to_encoder(self.encoder_backend.load(Ordering::Acquire))
    }

    /// Wake the capture worker thread immediately.
    pub fn notify_wake(&self) {
        if let Ok(mut pending) = self.wake_lock.lock() {
            *pending = true;
            self.wake_cv.notify_one();
        }
    }

    /// Request an immediate IDR keyframe on the next captured frame.
    pub fn request_idr(&self) {
        self.force_idr.store(true, Ordering::Release);
        self.notify_wake();
    }

    /// Update active control mode (`Pid` / `Hid`) and trigger a `Geometry (0x05)` update.
    pub fn set_control_mode(&self, mode: ControlMode) {
        self.control_mode.store(mode_to_u8(mode), Ordering::Release);
        self.emit_geometry.store(true, Ordering::Release);
        self.notify_wake();
    }

    /// Read current control mode.
    #[must_use]
    pub fn control_mode(&self) -> ControlMode {
        u8_to_mode(self.control_mode.load(Ordering::Acquire))
    }

    /// Update `degraded_inplace` status (e.g. after `pop_out`) and emit `Geometry`.
    pub fn set_degraded_inplace(&self, degraded: bool) {
        self.degraded_inplace.store(degraded, Ordering::Release);
        self.emit_geometry.store(true, Ordering::Release);
        self.notify_wake();
    }

    /// Read current `degraded_inplace` status.
    #[must_use]
    pub fn degraded_inplace(&self) -> bool {
        self.degraded_inplace.load(Ordering::Acquire)
    }

    /// Record latest resize clamp state, force IDR, and emit `Geometry`.
    pub fn notify_resized(&self, clamped: bool) {
        self.clamped.store(clamped, Ordering::Release);
        self.force_idr.store(true, Ordering::Release);
        self.emit_geometry.store(true, Ordering::Release);
        self.notify_wake();
    }

    /// Trigger a `Geometry (0x05)` refresh (e.g. when focus changes).
    pub fn notify_geometry(&self) {
        self.emit_geometry.store(true, Ordering::Release);
        self.notify_wake();
    }

    /// Queue a dynamic quality/bitrate update.
    pub fn update_quality(&self, quality: QualityUpdate) {
        if let Ok(mut slot) = self.quality_update.lock() {
            *slot = Some(quality);
        }
        self.notify_wake();
    }

    /// Signal the capture loop to stop cleanly.
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.notify_wake();
    }

    pub(crate) fn set_session_locked(&self, locked: bool) {
        let next = if locked {
            WTS_NOTIFY_LOCKED
        } else {
            WTS_NOTIFY_UNLOCKED
        };
        let prev_notify = self.wts_notification.swap(next, Ordering::AcqRel);
        let prev_bool = self.session_locked.swap(locked, Ordering::AcqRel);
        if prev_bool != locked || prev_notify != next {
            self.wts_event_dirty.store(true, Ordering::Release);
            self.notify_wake();
        }
    }

    pub(crate) fn wts_notification_locked(&self) -> Option<bool> {
        match self.wts_notification.load(Ordering::Acquire) {
            WTS_NOTIFY_LOCKED => Some(true),
            WTS_NOTIFY_UNLOCKED => Some(false),
            _ => None,
        }
    }

    fn take_wts_event_dirty(&self) -> bool {
        self.wts_event_dirty.swap(false, Ordering::AcqRel)
    }

    #[cfg(test)]
    pub(crate) fn is_session_locked(&self) -> bool {
        self.session_locked.load(Ordering::Acquire)
    }

    fn wait_for_wake(&self, timeout: Duration) {
        if let Ok(mut pending) = self.wake_lock.lock() {
            if *pending {
                *pending = false;
                return;
            }
            if let Ok((mut guard, _)) = self.wake_cv.wait_timeout(pending, timeout) {
                *guard = false;
            }
        }
    }
}

const fn mode_to_u8(mode: ControlMode) -> u8 {
    match mode {
        ControlMode::Pid => 0,
        ControlMode::Hid => 1,
    }
}

const fn u8_to_mode(v: u8) -> ControlMode {
    match v {
        0 => ControlMode::Pid,
        _ => ControlMode::Hid,
    }
}

const fn encoder_to_u8(backend: EncoderBackend) -> u8 {
    match backend {
        EncoderBackend::Videotoolbox => 0,
        EncoderBackend::Mediafoundation => 1,
        EncoderBackend::Vaapi => 2,
        EncoderBackend::Nvenc => 3,
        EncoderBackend::Openh264 => 4,
        EncoderBackend::Jpeg => 5,
    }
}

const fn u8_to_encoder(v: u8) -> EncoderBackend {
    match v {
        0 => EncoderBackend::Videotoolbox,
        1 => EncoderBackend::Mediafoundation,
        2 => EncoderBackend::Vaapi,
        3 => EncoderBackend::Nvenc,
        4 => EncoderBackend::Openh264,
        _ => EncoderBackend::Jpeg,
    }
}

/// Initialization summary returned synchronously once WGC + encoder are running.
#[derive(Clone, Copy, Debug)]
pub struct CaptureInitInfo {
    /// Negotiated wire codec (`Avc1`, `Hvc1`, `Jpeg`).
    pub codec: CodecKind,
    /// Active encoder backend (`Mediafoundation`, `Openh264`, `Jpeg`).
    pub encoder: EncoderBackend,
    /// Initial encoded frame width in physical pixels.
    pub width_px: u32,
    /// Initial encoded frame height in physical pixels.
    pub height_px: u32,
    /// Initial logical window width.
    pub logical_w: f64,
    /// Initial logical window height.
    pub logical_h: f64,
    /// Initial window DPI scale factor.
    pub scale: f32,
}

/// Running WGC per-window capture + encode worker.
pub struct WgcCaptureHandle {
    /// Shared controls for IDR, control mode, geometry, quality, and shutdown.
    pub shared: Arc<CaptureSharedState>,
    worker: Option<JoinHandle<()>>,
}

enum WgcCaptureTarget {
    Window(HWND),
    Monitor {
        display_key: String,
        hmonitor: HMONITOR,
        title: String,
        bounds: crate::host::WindowBounds,
        scale: f32,
    },
}

impl WgcCaptureHandle {
    /// Spawn a WGC capture + encode session for `hwnd` on the shared [`D3d11Context`].
    pub fn start(
        hwnd: HWND,
        d3d: D3d11Context,
        stream_cfg: StreamConfig,
        shared: Arc<CaptureSharedState>,
        tx: mpsc::Sender<Frame>,
    ) -> Result<(Self, CaptureInitInfo), HostError> {
        let raw_hwnd = hwnd.0 as usize;
        let (init_tx, init_rx) =
            std::sync::mpsc::sync_channel::<Result<CaptureInitInfo, HostError>>(1);
        let shared_worker = Arc::clone(&shared);

        let worker = thread::Builder::new()
            .name(format!("winstream-wgc-{raw_hwnd:x}"))
            .spawn(move || {
                let target_hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
                run_capture_thread(
                    WgcCaptureTarget::Window(target_hwnd),
                    d3d,
                    stream_cfg,
                    shared_worker,
                    tx,
                    init_tx,
                );
            })
            .map_err(|e| HostError::Other(format!("failed to spawn WGC capture thread: {e}")))?;

        let init_info = init_rx.recv().map_err(|_| {
            HostError::Other("WGC capture thread terminated before initialization".to_owned())
        })??;

        Ok((
            Self {
                shared,
                worker: Some(worker),
            },
            init_info,
        ))
    }

    /// Spawn a WGC capture + encode session for an entire monitor (`HMONITOR`) via
    /// `IGraphicsCaptureItemInterop::CreateForMonitor`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_monitor(
        display_key: String,
        hmonitor: HMONITOR,
        title: String,
        bounds: crate::host::WindowBounds,
        scale: f32,
        d3d: D3d11Context,
        stream_cfg: StreamConfig,
        shared: Arc<CaptureSharedState>,
        tx: mpsc::Sender<Frame>,
    ) -> Result<(Self, CaptureInitInfo), HostError> {
        let raw_mon = hmonitor.0 as usize;
        let (init_tx, init_rx) =
            std::sync::mpsc::sync_channel::<Result<CaptureInitInfo, HostError>>(1);
        let shared_worker = Arc::clone(&shared);

        let worker = thread::Builder::new()
            .name(format!("winstream-wgc-mon-{raw_mon:x}"))
            .spawn(move || {
                let mon = HMONITOR(raw_mon as *mut core::ffi::c_void);
                run_capture_thread(
                    WgcCaptureTarget::Monitor {
                        display_key,
                        hmonitor: mon,
                        title,
                        bounds,
                        scale,
                    },
                    d3d,
                    stream_cfg,
                    shared_worker,
                    tx,
                    init_tx,
                );
            })
            .map_err(|e| {
                HostError::Other(format!("failed to spawn WGC monitor capture thread: {e}"))
            })?;

        let init_info = init_rx.recv().map_err(|_| {
            HostError::Other(
                "WGC monitor capture thread terminated before initialization".to_owned(),
            )
        })??;

        Ok((
            Self {
                shared,
                worker: Some(worker),
            },
            init_info,
        ))
    }

    /// Stop the WGC capture session and join its worker thread.
    pub fn stop(&mut self) {
        self.shared.request_stop();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WgcCaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// RAII WinRT/COM MTA initializer for worker threads.
struct ComWinRtGuard {
    uninit_ro: bool,
    uninit_com: bool,
}

impl ComWinRtGuard {
    fn init_mta() -> Self {
        // SAFETY: Initializing WinRT MTA on this dedicated worker thread.
        let ro_res = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let uninit_ro = ro_res.is_ok();
        let mut uninit_com = false;
        if !uninit_ro {
            // SAFETY: Fallback COM MTA initialization; tolerate `RPC_E_CHANGED_MODE`.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            uninit_com = hr.is_ok() && hr.0 != RPC_E_CHANGED_MODE_HR;
        }
        Self {
            uninit_ro,
            uninit_com,
        }
    }
}

impl Drop for ComWinRtGuard {
    fn drop(&mut self) {
        if self.uninit_ro {
            // SAFETY: Matching `RoInitialize` on this thread.
            unsafe { RoUninitialize() };
        } else if self.uninit_com {
            // SAFETY: Matching `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Best-effort WinRT `GraphicsCaptureAccess::RequestAccessAsync(Borderless)` invocation
/// using raw COM vtable slot 6 on `IGraphicsCaptureAccessStatics` (`743ed370-06ec-5040-a58a-901f0f757095`),
/// avoiding any dependency on `Security_Authorization_AppCapabilityAccess` in `Cargo.toml`.
fn request_borderless_access_best_effort() {
    #[repr(C)]
    struct IGraphicsCaptureAccessStaticsVtblRaw {
        base: windows::core::IInspectable_Vtbl,
        request_access_async: unsafe extern "system" fn(
            this: *mut core::ffi::c_void,
            request: GraphicsCaptureAccessKind,
            operation: *mut *mut core::ffi::c_void,
        ) -> HRESULT,
    }

    #[repr(transparent)]
    #[derive(Clone)]
    struct RawAccessStatics(IUnknown);

    // SAFETY: Matches WinRT `IGraphicsCaptureAccessStatics` IID and vtable layout in Windows 10/11 SDK.
    unsafe impl Interface for RawAccessStatics {
        type Vtable = IGraphicsCaptureAccessStaticsVtblRaw;
        const IID: GUID = GUID::from_u128(0x743ed370_06ec_5040_a58a_901f0f757095);
    }

    let Ok(factory) = windows::core::factory::<GraphicsCaptureAccess, RawAccessStatics>() else {
        return;
    };

    let mut async_op_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: Calling `RequestAccessAsync(Borderless)` on the WinRT activation factory.
    let hr = unsafe {
        (Interface::vtable(&factory).request_access_async)(
            factory.as_raw(),
            GraphicsCaptureAccessKind::Borderless,
            &mut async_op_ptr,
        )
    };
    if hr.is_ok() && !async_op_ptr.is_null() {
        // Release the returned `IAsyncOperation` COM interface cleanly.
        // SAFETY: `async_op_ptr` is a newly AddRef'd COM interface pointer returned by WinRT.
        let _op: IUnknown = unsafe { IUnknown::from_raw(async_op_ptr) };
    }
}

/// Probe and apply optional Windows 10/11 WGC session properties via `ApiInformation::IsPropertyPresent`.
fn configure_wgc_session(session: &GraphicsCaptureSession, fps: u32, is_monitor: bool) {
    let type_name = h!("Windows.Graphics.Capture.GraphicsCaptureSession");

    // For single windows, hide OS cursor (client renders its own); for whole-desktop monitors,
    // keep the live host cursor visible.
    if ApiInformation::IsPropertyPresent(type_name, h!("IsCursorCaptureEnabled")).unwrap_or(false)
        && let Err(err) = session.SetIsCursorCaptureEnabled(is_monitor)
    {
        debug!(%err, "WGC SetIsCursorCaptureEnabled declined");
    }

    // Best-effort borderless capture (non-fatal if Windows/policy requires yellow local border).
    if ApiInformation::IsPropertyPresent(type_name, h!("IsBorderRequired")).unwrap_or(false) {
        request_borderless_access_best_effort();
        if let Err(err) = session.SetIsBorderRequired(false) {
            debug!(%err, "WGC SetIsBorderRequired(false) declined (non-fatal, local-only border)");
        }
    }

    // Win11 24H2+: include popups/menus/secondary windows belonging to the captured window.
    if !is_monitor
        && ApiInformation::IsPropertyPresent(type_name, h!("IncludeSecondaryWindows"))
            .unwrap_or(false)
        && let Err(err) = session.SetIncludeSecondaryWindows(true)
    {
        debug!(%err, "WGC SetIncludeSecondaryWindows(true) declined");
    }

    // Frame pacing via MinUpdateInterval (100ns ticks).
    if ApiInformation::IsPropertyPresent(type_name, h!("MinUpdateInterval")).unwrap_or(false) {
        let interval_100ns = (10_000_000i64 / i64::from(fps.clamp(15, 60))).max(1);
        let _ = session.SetMinUpdateInterval(TimeSpan {
            duration: interval_100ns,
        });
    }
}

/// Result of querying `WTSQuerySessionInformationW(..., WTSSessionInfoEx)` `SessionFlags`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WtsSessionLockFlag {
    /// `WTS_SESSIONSTATE_LOCK` (`0`): interactive session is locked.
    Locked,
    /// `WTS_SESSIONSTATE_UNLOCK` (`1`): interactive session is unlocked.
    Unlocked,
    /// `WTS_SESSIONSTATE_UNKNOWN` or API call failed/unavailable.
    Unknown,
}

/// Result of probing `OpenInputDesktop` + `GetUserObjectInformationW(..., UOI_NAME, ...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputDesktopState {
    /// Active input desktop is `"Default"` (unlocked interactive desktop).
    Default,
    /// Active input desktop opened, but its name is not `"Default"` (e.g. `"Winlogon"` or `"Screen-saver"`).
    OtherDesktop,
    /// `OpenInputDesktop` failed (e.g. `ERROR_ACCESS_DENIED` on secure Winlogon / UAC desktop).
    Inaccessible,
}

/// Combined Windows session lock signals for pure state evaluation and unit testing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionLockSignals {
    /// `WTSSessionInfoEx` `SessionFlags` state.
    pub wts_flag: WtsSessionLockFlag,
    /// Active input desktop state from `OpenInputDesktop` + `UOI_NAME`.
    pub input_desktop: InputDesktopState,
    /// Latest `WM_WTSSESSION_CHANGE` (`WTS_SESSION_LOCK` / `WTS_SESSION_UNLOCK`) notification, if any.
    pub wts_notification_locked: Option<bool>,
}

/// Pure lock-state evaluation across WTS session flags, input desktop probe, and WTS notifications.
///
/// Locked if:
/// - `WTSSessionInfoEx` reports `WTS_SESSIONSTATE_LOCK`, OR
/// - `OpenInputDesktop` fails or returns a desktop other than `"Default"`, OR
/// - `WTSSessionInfoEx` is unknown and the last `WM_WTSSESSION_CHANGE` event was `WTS_SESSION_LOCK`.
#[must_use]
pub const fn evaluate_session_locked(signals: SessionLockSignals) -> bool {
    if matches!(signals.wts_flag, WtsSessionLockFlag::Locked) {
        return true;
    }
    if !matches!(signals.input_desktop, InputDesktopState::Default) {
        return true;
    }
    if matches!(signals.wts_flag, WtsSessionLockFlag::Unknown)
        && matches!(signals.wts_notification_locked, Some(true))
    {
        return true;
    }
    false
}

/// Query `WTSQuerySessionInformationW(WTSSessionInfoEx)` for the current session's lock flag.
#[must_use]
pub fn query_wts_session_lock_flag() -> WtsSessionLockFlag {
    let mut buf = PWSTR::null();
    let mut bytes_returned: u32 = 0;
    // SAFETY: Querying `WTSSessionInfoEx` for the current session; buffer is freed via `WTSFreeMemory`.
    let ok = unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buf,
            &mut bytes_returned,
        )
    };
    if ok.is_err() || buf.0.is_null() {
        return WtsSessionLockFlag::Unknown;
    }
    let flag = if (bytes_returned as usize) >= size_of::<WTSINFOEXW>() {
        // SAFETY: Win32 guarantees `buf` holds a valid `WTSINFOEXW` when `bytes_returned >= size_of::<WTSINFOEXW>()`.
        let info = unsafe { &*(buf.0.cast::<WTSINFOEXW>()) };
        if info.Level == 1 {
            // SAFETY: `Level == 1` activates the `WTSInfoExLevel1` union variant.
            let session_flags = unsafe { info.Data.WTSInfoExLevel1.SessionFlags };
            if session_flags == WTS_SESSIONSTATE_LOCK as i32 {
                WtsSessionLockFlag::Locked
            } else if session_flags == WTS_SESSIONSTATE_UNLOCK as i32 {
                WtsSessionLockFlag::Unlocked
            } else {
                WtsSessionLockFlag::Unknown
            }
        } else {
            WtsSessionLockFlag::Unknown
        }
    } else {
        WtsSessionLockFlag::Unknown
    };
    // SAFETY: Freeing memory allocated by `WTSQuerySessionInformationW`.
    unsafe {
        WTSFreeMemory(buf.0.cast());
    }
    flag
}

/// Probe `OpenInputDesktop` and check via `GetUserObjectInformationW(UOI_NAME)` whether the active
/// input desktop is `"Default"`.
#[must_use]
pub fn probe_input_desktop_state() -> InputDesktopState {
    // SAFETY: Probing interactive input desktop accessibility without modifying desktop state.
    let Ok(hdesk) = (unsafe {
        OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS),
        )
    }) else {
        return InputDesktopState::Inaccessible;
    };

    let mut name_buf = [0u16; 128];
    let mut needed: u32 = 0;
    // SAFETY: Querying UTF-16 desktop name (`UOI_NAME`) into stack buffer for valid `HDESK`.
    let res = unsafe {
        GetUserObjectInformationW(
            HANDLE(hdesk.0),
            UOI_NAME,
            Some(name_buf.as_mut_ptr().cast()),
            (name_buf.len() * size_of::<u16>()) as u32,
            Some(&mut needed),
        )
    };
    // SAFETY: Always closing opened desktop handle.
    let _ = unsafe { CloseDesktop(hdesk) };

    if res.is_err() {
        return InputDesktopState::Inaccessible;
    }
    let len = name_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(name_buf.len());
    let name = String::from_utf16_lossy(&name_buf[..len]);
    if name.eq_ignore_ascii_case("Default") {
        InputDesktopState::Default
    } else {
        InputDesktopState::OtherDesktop
    }
}

/// Check whether the current thread can open the interactive `"Default"` input desktop.
///
/// Returns `false` when the Windows Lock Screen or UAC Secure Desktop (`Winlogon`) is active.
#[must_use]
pub fn is_input_desktop_accessible() -> bool {
    probe_input_desktop_state() == InputDesktopState::Default
}

/// Query all live Windows session lock signals and return `true` if the session is locked
/// or on a secure desktop.
#[must_use]
pub fn is_session_locked_now() -> bool {
    evaluate_session_locked(SessionLockSignals {
        wts_flag: query_wts_session_lock_flag(),
        input_desktop: probe_input_desktop_state(),
        wts_notification_locked: None,
    })
}

/// Format the human-readable locked state message emitted in `Frame::session_locked`.
#[must_use]
pub fn format_session_locked_message(machine_name: Option<&str>) -> String {
    match machine_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => {
            format!("{name} is locked \u{2014} unlock it to view; the view resumes automatically")
        }
        None => "This machine is locked \u{2014} unlock it to view; the view resumes automatically"
            .to_owned(),
    }
}

fn session_locked_message() -> String {
    let name = windows_machine_name();
    format_session_locked_message(name.as_deref())
}

/// Classify a WGC `CreateForMonitor` / `CreateForWindow` HRESULT into the right [`HostError`].
///
/// `E_INVALIDARG` (`0x80070057`) and locked sessions are NEVER classified as `PermissionDenied`.
#[must_use]
pub fn classify_wgc_create_error(
    hr: HRESULT,
    detail: &str,
    target_label: &str,
    is_monitor: bool,
    session_locked: bool,
) -> HostError {
    if session_locked {
        return HostError::Unavailable(format!(
            "Windows session is locked ({target_label}); unlock it to view"
        ));
    }
    let code = hr.0;
    if code == E_ACCESSDENIED_HR {
        return HostError::PermissionDenied(format!(
            "WGC capture access denied for {target_label}: {detail}"
        ));
    }
    if code == E_INVALIDARG_HR {
        if is_monitor {
            return HostError::Unavailable(format!(
                "monitor {target_label} could not be captured (E_INVALIDARG 0x80070057: {detail}); \
                 the display may be detached, asleep, or the workstation may be locked"
            ));
        }
        return HostError::WindowNotFound(format!(
            "window {target_label} could not be captured (E_INVALIDARG 0x80070057: {detail})"
        ));
    }
    if code == E_HANDLE_HR || code == HRESULT_ERROR_INVALID_WINDOW_HANDLE {
        if is_monitor {
            return HostError::Unavailable(format!(
                "monitor handle {target_label} is invalid or stale (0x{:08x}): {detail}",
                code as u32
            ));
        }
        return HostError::WindowNotFound(format!(
            "window handle {target_label} is no longer valid (0x{:08x}): {detail}",
            code as u32
        ));
    }
    HostError::Unavailable(format!(
        "WGC capture creation failed for {target_label} (0x{:08x}): {detail}",
        code as u32
    ))
}

/// High-level lifecycle phase for the Windows capture worker thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapturePhase {
    /// Actively capturing and encoding frames from a live WGC session.
    Streaming,
    /// Workstation is locked or UAC Secure Desktop is active; waiting for unlock.
    LockedWaiting,
    /// Session is unlocked and the worker is (re-)enumerating monitors/targets to start WGC capture.
    Restarting {
        /// Consecutive transient restart attempts made so far.
        attempts: u32,
    },
}

/// Decision produced by [`CaptureLifecycle::next_step`] on each capture loop iteration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureStep {
    /// Active capture is running and session is unlocked: continue draining/encoding frames.
    ContinueStreaming,
    /// Session is locked: tear down any active WGC session, emit the locked state frame once,
    /// and wait for unlock.
    EnterOrStayLocked {
        /// True when an active WGC session must be closed first.
        teardown_active: bool,
        /// True on the first transition into locked state (cleared once capture resumes).
        emit_locked_frame: bool,
    },
    /// Session is unlocked and capture needs to be started or restarted (re-enumerating monitors
    /// for display targets).
    StartCapture {
        /// True when an existing WGC session must be closed before restarting.
        teardown_active: bool,
        /// True for monitor targets so `EnumDisplayMonitors` refreshes handles/bounds.
        re_enumerate_monitors: bool,
    },
    /// Non-monitor target window closed while unlocked: emit `REASON_WINDOW_CLOSED` and exit.
    CloseWindow,
}

/// Outcome of handling a failed capture start/restart attempt after unlock or monitor close.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartFailureOutcome {
    /// Workstation locked again while attempting restart; return to `LockedWaiting`.
    BackToLocked {
        /// True if the locked state frame was not yet emitted for this lock episode.
        emit_locked_frame: bool,
    },
    /// Transient unlocked failure (e.g. DWM settling after unlock); retry after a short delay.
    RetryAfterDelay {
        /// 1-based retry attempt count.
        attempt: u32,
    },
    /// Maximum retries exhausted while unlocked; report fatal error and stop the stream.
    Exhausted,
}

/// Pure, unit-testable state machine managing Windows lock/unlock pause and automatic capture restart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureLifecycle {
    phase: CapturePhase,
    is_monitor: bool,
    has_active_capture: bool,
    locked_frame_emitted: bool,
}

impl CaptureLifecycle {
    /// Create lifecycle state for a newly opened stream (`initially_locked` = opened while locked).
    #[must_use]
    pub const fn new(initially_locked: bool, is_monitor: bool) -> Self {
        Self {
            phase: if initially_locked {
                CapturePhase::LockedWaiting
            } else {
                CapturePhase::Streaming
            },
            is_monitor,
            has_active_capture: !initially_locked,
            locked_frame_emitted: false,
        }
    }

    /// Current lifecycle phase.
    #[must_use]
    pub const fn phase(&self) -> CapturePhase {
        self.phase
    }

    /// Compute the next capture worker action from current lock/target liveness signals.
    pub fn next_step(
        &mut self,
        locked_now: bool,
        item_closed: bool,
        window_exists: bool,
    ) -> CaptureStep {
        if locked_now {
            let teardown_active = self.has_active_capture;
            self.has_active_capture = false;
            let emit_locked_frame = !self.locked_frame_emitted;
            self.locked_frame_emitted = true;
            self.phase = CapturePhase::LockedWaiting;
            return CaptureStep::EnterOrStayLocked {
                teardown_active,
                emit_locked_frame,
            };
        }

        match self.phase {
            CapturePhase::LockedWaiting => {
                if !self.is_monitor && !window_exists {
                    return CaptureStep::CloseWindow;
                }
                let teardown_active = self.has_active_capture;
                self.has_active_capture = false;
                self.phase = CapturePhase::Restarting { attempts: 0 };
                CaptureStep::StartCapture {
                    teardown_active,
                    re_enumerate_monitors: self.is_monitor,
                }
            }
            CapturePhase::Restarting { .. } => {
                if !self.is_monitor && !window_exists {
                    return CaptureStep::CloseWindow;
                }
                let teardown_active = self.has_active_capture;
                self.has_active_capture = false;
                CaptureStep::StartCapture {
                    teardown_active,
                    re_enumerate_monitors: self.is_monitor,
                }
            }
            CapturePhase::Streaming => {
                if item_closed || (!self.is_monitor && !window_exists) {
                    if self.is_monitor {
                        let teardown_active = self.has_active_capture;
                        self.has_active_capture = false;
                        self.phase = CapturePhase::Restarting { attempts: 0 };
                        CaptureStep::StartCapture {
                            teardown_active,
                            re_enumerate_monitors: true,
                        }
                    } else {
                        CaptureStep::CloseWindow
                    }
                } else {
                    CaptureStep::ContinueStreaming
                }
            }
        }
    }

    /// Record that starting/restarting WGC capture succeeded.
    pub fn on_start_succeeded(&mut self) {
        self.phase = CapturePhase::Streaming;
        self.has_active_capture = true;
        self.locked_frame_emitted = false;
    }

    /// Record that starting/restarting WGC capture failed and determine the recovery action.
    pub fn on_start_failed(&mut self, locked_now: bool) -> RestartFailureOutcome {
        self.has_active_capture = false;
        if locked_now {
            let emit_locked_frame = !self.locked_frame_emitted;
            self.locked_frame_emitted = true;
            self.phase = CapturePhase::LockedWaiting;
            return RestartFailureOutcome::BackToLocked { emit_locked_frame };
        }
        let next_attempt = match self.phase {
            CapturePhase::Restarting { attempts } => attempts.saturating_add(1),
            CapturePhase::Streaming | CapturePhase::LockedWaiting => 1,
        };
        if next_attempt < MAX_UNLOCK_RESTART_ATTEMPTS {
            self.phase = CapturePhase::Restarting {
                attempts: next_attempt,
            };
            RestartFailureOutcome::RetryAfterDelay {
                attempt: next_attempt,
            }
        } else {
            RestartFailureOutcome::Exhausted
        }
    }
}

/// Process-wide registry of active stream states subscribed to `WTS_SESSION_LOCK`/`UNLOCK`.
///
/// Using `Weak<CaptureSharedState>` entries ensures multiple concurrent Windows streams all
/// receive lock/unlock transitions and closing one stream never wipes notifications for others
/// (security #12, hosts #4).
static WTS_LOCK_SUBSCRIBERS: Mutex<Vec<Weak<CaptureSharedState>>> = Mutex::new(Vec::new());

fn register_wts_subscriber(shared: &Arc<CaptureSharedState>) -> Weak<CaptureSharedState> {
    let weak = Arc::downgrade(shared);
    if let Ok(mut list) = WTS_LOCK_SUBSCRIBERS.lock() {
        list.retain(|w| w.strong_count() > 0);
        if !list.iter().any(|w| w.ptr_eq(&weak)) {
            list.push(weak.clone());
        }
    }
    weak
}

fn unregister_wts_subscriber(target: &Weak<CaptureSharedState>) {
    if let Ok(mut list) = WTS_LOCK_SUBSCRIBERS.lock() {
        list.retain(|w| w.strong_count() > 0 && !w.ptr_eq(target));
    }
}

fn broadcast_wts_session_lock(locked: bool) {
    let live: Vec<Arc<CaptureSharedState>> = match WTS_LOCK_SUBSCRIBERS.lock() {
        Ok(mut list) => {
            let mut out = Vec::with_capacity(list.len());
            list.retain(|w| match w.upgrade() {
                Some(arc) => {
                    out.push(arc);
                    true
                }
                None => false,
            });
            out
        }
        Err(_) => return,
    };
    for shared in live {
        shared.set_session_locked(locked);
    }
}

/// Background hidden `HWND_MESSAGE` thread subscribed to `WTS_SESSION_LOCK` / `WTS_SESSION_UNLOCK`.
struct SessionLockWatcher {
    subscriber: Weak<CaptureSharedState>,
    thread_id: Arc<AtomicU32>,
    msg_hwnd: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl SessionLockWatcher {
    /// Start the session lock watcher and block until its Win32 message queue and `HWND_MESSAGE`
    /// window exist so an immediate [`Drop`] can never deadlock `join()` (hosts #4, security #4).
    fn start(shared: Arc<CaptureSharedState>) -> Self {
        let subscriber = register_wts_subscriber(&shared);
        let thread_id = Arc::new(AtomicU32::new(0));
        let msg_hwnd = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let tid_clone = Arc::clone(&thread_id);
        let hwnd_clone = Arc::clone(&msg_hwnd);
        let stop_clone = Arc::clone(&stop);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<u32>(1);

        let join = thread::Builder::new()
            .name("winstream-wts-lock".to_owned())
            .spawn(move || {
                // SAFETY: Reading Win32 thread ID for clean `WM_QUIT` teardown.
                let tid = unsafe { GetCurrentThreadId() };

                // Force creation of the thread's Win32 message queue BEFORE signaling readiness so
                // `PostThreadMessageW(tid, WM_QUIT, ...)` from `Drop` can never race queue creation.
                let mut msg = MSG::default();
                // SAFETY: `PeekMessageW(..., PM_NOREMOVE)` creates the Win32 message queue.
                unsafe {
                    let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
                }

                let class_name: Vec<u16> = OsStr::new("TheuthWinStreamWtsWatcher")
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();

                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wts_wnd_proc),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..Default::default()
                };
                // SAFETY: Registering private message-only window class (idempotent if already registered).
                unsafe {
                    let _ = RegisterClassW(&wc);
                }

                // SAFETY: Creating a hidden `HWND_MESSAGE` window to receive `WM_WTSSESSION_CHANGE`.
                let created = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        PCWSTR::null(),
                        WINDOW_STYLE(0),
                        0,
                        0,
                        0,
                        0,
                        Some(HWND_MESSAGE),
                        None,
                        None,
                        None,
                    )
                };

                let Ok(hwnd) = created else {
                    let _ = ready_tx.send(0);
                    return;
                };

                // SAFETY: Subscribing hidden window to `WTS_SESSION_LOCK`/`UNLOCK` for this session.
                let registered =
                    unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) }
                        .is_ok();

                hwnd_clone.store(hwnd.0 as usize, Ordering::Release);
                tid_clone.store(tid, Ordering::Release);
                let _ = ready_tx.send(tid);

                while !stop_clone.load(Ordering::Acquire) {
                    // SAFETY: Standard Win32 message loop for WTS notifications.
                    let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                    if ret.0 <= 0 {
                        break;
                    }
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }

                if registered {
                    // SAFETY: Unregistering session notification before destroying window.
                    unsafe {
                        let _ = WTSUnRegisterSessionNotification(hwnd);
                    }
                }
                // SAFETY: Destroying message-only window on its owning thread.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            })
            .ok();

        if join.is_some() {
            // Wait until the worker thread has created its message queue and hidden window (or exited).
            let _ = ready_rx.recv();
        }

        Self {
            subscriber,
            thread_id,
            msg_hwnd,
            stop,
            join,
        }
    }
}

impl Drop for SessionLockWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let raw_hwnd = self.msg_hwnd.load(Ordering::Acquire);
        if raw_hwnd != 0 {
            let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
            // SAFETY: Posting `WM_CLOSE` to our hidden `HWND_MESSAGE` window triggers `PostQuitMessage(0)`.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            // SAFETY: Waking `GetMessageW` cleanly with `WM_QUIT` (message queue already exists).
            let _ = unsafe { PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
        unregister_wts_subscriber(&self.subscriber);
    }
}

unsafe extern "system" fn wts_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_WTSSESSION_CHANGE => {
            match wparam.0 {
                WTS_SESSION_LOCK => broadcast_wts_session_lock(true),
                WTS_SESSION_UNLOCK => broadcast_wts_session_lock(false),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: Exiting the worker thread's `GetMessageW` loop cleanly without destroying
            // the window prematurely (the worker unregisters WTS and calls `DestroyWindow`).
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: Forwarding all other messages to `DefWindowProcW`.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Deliver a non-droppable wire frame (`VideoConfig`, `Geometry`, `Closed`, `Error`) using
/// `blocking_send` so control/config frames are never silently dropped on transient channel
/// backpressure (hosts #16, contract #12). Returns `false` if the receiver has closed.
pub(crate) fn send_non_droppable(tx: &mpsc::Sender<Frame>, frame: Frame) -> bool {
    debug_assert!(frame.header.frame_type.is_non_droppable());
    tx.blocking_send(frame).is_ok()
}

fn read_window_title(hwnd: HWND) -> String {
    // SAFETY: Querying window text length and UTF-16 title into a local buffer.
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

/// Active WGC capture session + encoder owned by the capture worker thread.
///
/// Closed automatically on drop (including on workstation lock, monitor re-enumeration restart,
/// or thread exit) so WinRT event handlers and DWM frame pools never leak.
struct ActiveWgcCapture {
    item: GraphicsCaptureItem,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    pool_size: SizeInt32,
    closed_flag: Arc<AtomicBool>,
    arrived_flag: Arc<AtomicBool>,
    closed_token: Option<i64>,
    arrived_token: Option<i64>,
    encoder: WindowsEncoder,
}

impl Drop for ActiveWgcCapture {
    fn drop(&mut self) {
        if let Some(tok) = self.arrived_token.take() {
            let _ = self.frame_pool.RemoveFrameArrived(tok);
        }
        if let Some(tok) = self.closed_token.take() {
            let _ = self.item.RemoveClosed(tok);
        }
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

fn target_label_of(target: &WgcCaptureTarget) -> String {
    match target {
        WgcCaptureTarget::Window(hwnd) => format!("hwnd-{:x}", hwnd.0 as usize),
        WgcCaptureTarget::Monitor { hmonitor, .. } => format!("hmon-{:x}", hmonitor.0 as usize),
    }
}

fn refresh_monitor_target(target: &mut WgcCaptureTarget) -> Result<(), HostError> {
    if let WgcCaptureTarget::Monitor {
        display_key,
        hmonitor,
        title,
        bounds,
        scale,
    } = target
    {
        let mon = resolve_win_monitor(display_key)?;
        *hmonitor = mon.hmonitor;
        *title = mon.descriptor.name;
        *bounds = crate::host::WindowBounds {
            x: mon.descriptor.x,
            y: mon.descriptor.y,
            width: mon.descriptor.width,
            height: mon.descriptor.height,
        };
        *scale = mon.descriptor.scale;
    }
    Ok(())
}

fn create_wgc_item_for_target(
    interop: &IGraphicsCaptureItemInterop,
    target: &mut WgcCaptureTarget,
    re_enumerate_monitors: bool,
) -> Result<GraphicsCaptureItem, HostError> {
    if re_enumerate_monitors {
        refresh_monitor_target(target)?;
    }

    match target {
        WgcCaptureTarget::Window(hwnd) => {
            let label = format!("hwnd-{:x}", hwnd.0 as usize);
            // SAFETY: `CreateForWindow` binds a valid `HWND` to a WGC `GraphicsCaptureItem`.
            unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(*hwnd) }.map_err(|e| {
                classify_wgc_create_error(
                    e.code(),
                    &e.to_string(),
                    &label,
                    false,
                    is_session_locked_now(),
                )
            })
        }
        WgcCaptureTarget::Monitor { hmonitor, .. } => {
            let prev_mon = *hmonitor;
            let label = format!("hmon-{:x}", prev_mon.0 as usize);
            // SAFETY: `CreateForMonitor` binds a valid `HMONITOR` to a WGC `GraphicsCaptureItem`.
            match unsafe { interop.CreateForMonitor::<GraphicsCaptureItem>(prev_mon) } {
                Ok(item) => Ok(item),
                Err(first_err) => {
                    let locked = is_session_locked_now();
                    // On E_INVALIDARG while unlocked, re-enumerate monitors once in case the
                    // `HMONITOR` handle changed right before capture start.
                    if !locked
                        && first_err.code().0 == E_INVALIDARG_HR
                        && refresh_monitor_target(target).is_ok()
                        && let WgcCaptureTarget::Monitor {
                            hmonitor: refreshed,
                            ..
                        } = target
                        && *refreshed != prev_mon
                    {
                        let retry_label = format!("hmon-{:x}", refreshed.0 as usize);
                        return unsafe {
                            interop.CreateForMonitor::<GraphicsCaptureItem>(*refreshed)
                        }
                        .map_err(|e| {
                            classify_wgc_create_error(
                                e.code(),
                                &e.to_string(),
                                &retry_label,
                                true,
                                is_session_locked_now(),
                            )
                        });
                    }
                    Err(classify_wgc_create_error(
                        first_err.code(),
                        &first_err.to_string(),
                        &label,
                        true,
                        locked,
                    ))
                }
            }
        }
    }
}

fn start_active_wgc_capture(
    target: &mut WgcCaptureTarget,
    d3d: &D3d11Context,
    stream_cfg: &StreamConfig,
    shared: &Arc<CaptureSharedState>,
    re_enumerate_monitors: bool,
) -> Result<ActiveWgcCapture, HostError> {
    let is_monitor = matches!(target, WgcCaptureTarget::Monitor { .. });
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|e| {
            HostError::Unavailable(format!(
                "Windows.Graphics.Capture interop unavailable (requires Windows 10 1903+): {e}"
            ))
        })?;

    let item = create_wgc_item_for_target(&interop, target, re_enumerate_monitors)?;

    let pool_size: SizeInt32 = match item.Size() {
        Ok(s) if s.Width > 0 && s.Height > 0 => s,
        _ => SizeInt32 {
            Width: 640,
            Height: 480,
        },
    };

    let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &d3d.winrt_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        pool_size,
    )
    .map_err(|err| {
        HostError::Other(format!(
            "Direct3D11CaptureFramePool::CreateFreeThreaded failed: {err}"
        ))
    })?;

    let session = frame_pool
        .CreateCaptureSession(&item)
        .map_err(|err| HostError::Other(format!("CreateCaptureSession failed: {err}")))?;

    configure_wgc_session(&session, stream_cfg.fps, is_monitor);

    // Initialize tiered Windows encoder (MF HW MFT -> optional openh264 -> JPEG).
    let encoder = WindowsEncoder::new(
        d3d.clone(),
        stream_cfg.clone(),
        pool_size.Width.max(2) as u32,
        pool_size.Height.max(2) as u32,
    )?;
    shared.set_encoder_backend(encoder.backend());

    // Wire `item.Closed` and `frame_pool.FrameArrived` callbacks.
    let closed_flag = Arc::new(AtomicBool::new(false));
    let closed_cb_flag = Arc::clone(&closed_flag);
    let closed_shared = Arc::clone(shared);
    let closed_token = item
        .Closed(&TypedEventHandler::<GraphicsCaptureItem, _>::new(
            move |_, _| {
                closed_cb_flag.store(true, Ordering::Release);
                closed_shared.notify_wake();
                Ok(())
            },
        ))
        .ok();

    let arrived_flag = Arc::new(AtomicBool::new(false));
    let arrived_cb_flag = Arc::clone(&arrived_flag);
    let arrived_shared = Arc::clone(shared);
    let arrived_token = frame_pool
        .FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, _>::new(
            move |_, _| {
                arrived_cb_flag.store(true, Ordering::Release);
                arrived_shared.notify_wake();
                Ok(())
            },
        ))
        .ok();

    if let Err(err) = session.StartCapture() {
        if let Some(tok) = arrived_token {
            let _ = frame_pool.RemoveFrameArrived(tok);
        }
        if let Some(tok) = closed_token {
            let _ = item.RemoveClosed(tok);
        }
        let _ = session.Close();
        let _ = frame_pool.Close();
        return Err(HostError::Other(format!(
            "GraphicsCaptureSession::StartCapture failed: {err}"
        )));
    }

    Ok(ActiveWgcCapture {
        item,
        frame_pool,
        session,
        pool_size,
        closed_flag,
        arrived_flag,
        closed_token,
        arrived_token,
        encoder,
    })
}

fn provisional_init_info(target: &WgcCaptureTarget, stream_cfg: &StreamConfig) -> CaptureInitInfo {
    let (bounds, scale) = match target {
        WgcCaptureTarget::Window(hwnd) => get_window_logical_bounds(*hwnd).unwrap_or((
            crate::host::WindowBounds {
                x: 0.0,
                y: 0.0,
                width: 1280.0,
                height: 720.0,
            },
            window_dpi_scale(*hwnd),
        )),
        WgcCaptureTarget::Monitor { bounds, scale, .. } => (*bounds, *scale),
    };
    let width_px = ((bounds.width * f64::from(scale)).round() as u32).max(2);
    let height_px = ((bounds.height * f64::from(scale)).round() as u32).max(2);
    let codec = stream_cfg.negotiate_codec(true, true);
    let encoder = if codec == CodecKind::Jpeg {
        EncoderBackend::Jpeg
    } else {
        EncoderBackend::Mediafoundation
    };
    CaptureInitInfo {
        codec,
        encoder,
        width_px,
        height_px,
        logical_w: bounds.width.max(1.0),
        logical_h: bounds.height.max(1.0),
        scale: scale.max(1.0),
    }
}

fn init_info_from_active(target: &WgcCaptureTarget, active: &ActiveWgcCapture) -> CaptureInitInfo {
    let (init_bounds, init_scale) = match target {
        WgcCaptureTarget::Window(hwnd) => get_window_logical_bounds(*hwnd).unwrap_or((
            crate::host::WindowBounds {
                x: 0.0,
                y: 0.0,
                width: f64::from(active.pool_size.Width),
                height: f64::from(active.pool_size.Height),
            },
            window_dpi_scale(*hwnd),
        )),
        WgcCaptureTarget::Monitor { bounds, scale, .. } => (*bounds, *scale),
    };
    let (enc_w, enc_h) = active.encoder.encoded_size();
    CaptureInitInfo {
        codec: active.encoder.codec(),
        encoder: active.encoder.backend(),
        width_px: enc_w,
        height_px: enc_h,
        logical_w: init_bounds.width,
        logical_h: init_bounds.height,
        scale: init_scale,
    }
}

fn build_geometry_frame(
    target: &WgcCaptureTarget,
    shared: &CaptureSharedState,
    backend: EncoderBackend,
    title: &str,
    focused: bool,
) -> Option<Frame> {
    let is_monitor = matches!(target, WgcCaptureTarget::Monitor { .. });
    let (bounds, scale) = match target {
        WgcCaptureTarget::Window(hwnd) => get_window_logical_bounds(*hwnd).ok()?,
        WgcCaptureTarget::Monitor { bounds, scale, .. } => (*bounds, *scale),
    };
    let degraded = if is_monitor {
        false
    } else {
        shared.degraded_inplace()
    };
    let mode = if is_monitor {
        ControlMode::Hid
    } else {
        shared.control_mode()
    };
    let caps = WindowCapabilities {
        background_input: if is_monitor {
            false
        } else {
            shared.background_input.load(Ordering::Acquire)
        },
        resize: !is_monitor,
        virtual_display: !is_monitor && !degraded,
        take_control: true,
        encoder: backend,
        platform: HostPlatform::Windows,
    };
    let geom = GeometryPayload {
        logical_w: bounds.width,
        logical_h: bounds.height,
        window_x: bounds.x,
        window_y: bounds.y,
        scale,
        clamped: shared.clamped.load(Ordering::Acquire),
        title: title.to_owned(),
        focused,
        control_mode: mode,
        degraded_inplace: degraded,
        capabilities: caps,
    };
    Frame::geometry(&geom).ok()
}

fn run_capture_thread(
    mut target: WgcCaptureTarget,
    d3d: D3d11Context,
    stream_cfg: StreamConfig,
    shared: Arc<CaptureSharedState>,
    tx: mpsc::Sender<Frame>,
    init_tx: std::sync::mpsc::SyncSender<Result<CaptureInitInfo, HostError>>,
) {
    let _com_guard = ComWinRtGuard::init_mta();
    let is_monitor = matches!(target, WgcCaptureTarget::Monitor { .. });

    // Subscribe to `WTS_SESSION_LOCK` / `WTS_SESSION_UNLOCK` BEFORE initial lock probe and capture
    // start so we never miss an unlock or lock transition during startup.
    let _wts_watcher = SessionLockWatcher::start(Arc::clone(&shared));

    let (mut active, mut lifecycle, init_info): (
        Option<ActiveWgcCapture>,
        CaptureLifecycle,
        CaptureInitInfo,
    ) = if is_session_locked_now() {
        let info = provisional_init_info(&target, &stream_cfg);
        info!(
            target = %target_label_of(&target),
            "Windows session is locked at stream open; waiting for unlock to start WGC capture"
        );
        (None, CaptureLifecycle::new(true, is_monitor), info)
    } else {
        match start_active_wgc_capture(&mut target, &d3d, &stream_cfg, &shared, is_monitor) {
            Ok(cap) => {
                let info = init_info_from_active(&target, &cap);
                (Some(cap), CaptureLifecycle::new(false, is_monitor), info)
            }
            Err(err) => {
                // Handle race where the workstation locked right between our pre-check and
                // `CreateForMonitor` / `CreateForWindow`.
                if is_session_locked_now() {
                    let info = provisional_init_info(&target, &stream_cfg);
                    info!(
                        target = %target_label_of(&target),
                        %err,
                        "Windows session locked during initial WGC setup; waiting for unlock"
                    );
                    (None, CaptureLifecycle::new(true, is_monitor), info)
                } else {
                    let _ = init_tx.send(Err(err));
                    return;
                }
            }
        }
    };

    if init_tx.send(Ok(init_info)).is_err() {
        drop(active);
        return;
    }

    let start_time = Instant::now();
    let mut gop_id: u32 = 0;
    let mut seq: u32 = 0;
    let mut target_label = target_label_of(&target);
    let mut last_title = match &target {
        WgcCaptureTarget::Window(hwnd) => read_window_title(*hwnd),
        WgcCaptureTarget::Monitor { title, .. } => title.clone(),
    };
    let mut last_focused = match &target {
        WgcCaptureTarget::Window(hwnd) => unsafe { GetForegroundWindow() == *hwnd },
        WgcCaptureTarget::Monitor { .. } => true,
    };
    let mut last_backend = init_info.encoder;
    let mut last_codec = init_info.codec;
    let mut last_lock_probe = Instant::now();
    let mut cached_locked = lifecycle.phase() == CapturePhase::LockedWaiting;
    let mut last_recovery_step = Instant::now();
    let mut had_drop_since_recovery = false;

    if active.is_some() {
        info!(
            target = %target_label,
            codec = ?last_codec,
            backend = ?last_backend,
            width_px = init_info.width_px,
            height_px = init_info.height_px,
            "started Windows WGC capture loop"
        );
    }

    while !shared.stop.load(Ordering::Acquire) {
        let item_closed = active
            .as_ref()
            .is_some_and(|cap| cap.closed_flag.load(Ordering::Acquire));

        // Check live session lock state:
        // - Always probe immediately when in LockedWaiting/Restarting, when WTS notified us,
        //   or when WGC closed the capture item (which can race ahead of `WTS_SESSION_LOCK`).
        // - Probe every 500ms while streaming to catch UAC Secure Desktop or missed WTS events.
        let need_lock_probe = lifecycle.phase() != CapturePhase::Streaming
            || item_closed
            || shared.take_wts_event_dirty()
            || last_lock_probe.elapsed() >= Duration::from_millis(500);
        if need_lock_probe {
            last_lock_probe = Instant::now();
            cached_locked = evaluate_session_locked(SessionLockSignals {
                wts_flag: query_wts_session_lock_flag(),
                input_desktop: probe_input_desktop_state(),
                wts_notification_locked: shared.wts_notification_locked(),
            });
        }

        let window_exists = match &target {
            WgcCaptureTarget::Window(hwnd) => unsafe { IsWindow(Some(*hwnd)).as_bool() },
            WgcCaptureTarget::Monitor { .. } => true,
        };

        match lifecycle.next_step(cached_locked, item_closed, window_exists) {
            CaptureStep::CloseWindow => {
                if let Ok(closed_frame) = Frame::closed(REASON_WINDOW_CLOSED) {
                    let _ = send_non_droppable(&tx, closed_frame);
                }
                break;
            }
            CaptureStep::EnterOrStayLocked {
                teardown_active,
                emit_locked_frame,
            } => {
                if teardown_active {
                    active = None;
                    info!(
                        target = %target_label,
                        "Windows session locked; paused WGC capture until unlock"
                    );
                }
                if emit_locked_frame
                    && let Ok(locked_frame) = Frame::session_locked(session_locked_message())
                    && !send_non_droppable(&tx, locked_frame)
                {
                    break;
                }
                shared.wait_for_wake(Duration::from_millis(250));
                continue;
            }
            CaptureStep::StartCapture {
                teardown_active,
                re_enumerate_monitors,
            } => {
                if teardown_active {
                    active = None;
                }
                match start_active_wgc_capture(
                    &mut target,
                    &d3d,
                    &stream_cfg,
                    &shared,
                    re_enumerate_monitors,
                ) {
                    Ok(new_cap) => {
                        target_label = target_label_of(&target);
                        last_backend = new_cap.encoder.backend();
                        last_codec = new_cap.encoder.codec();
                        if let WgcCaptureTarget::Monitor { title, .. } = &target {
                            last_title = title.clone();
                        }
                        let (enc_w, enc_h) = new_cap.encoder.encoded_size();
                        shared.set_encoder_backend(last_backend);
                        shared.force_idr.store(true, Ordering::Release);
                        shared.emit_geometry.store(true, Ordering::Release);
                        active = Some(new_cap);
                        lifecycle.on_start_succeeded();
                        info!(
                            target = %target_label,
                            codec = ?last_codec,
                            backend = ?last_backend,
                            width_px = enc_w,
                            height_px = enc_h,
                            "Windows WGC capture resumed after unlock / monitor refresh"
                        );
                    }
                    Err(err) => {
                        let locked_after = is_session_locked_now();
                        cached_locked = locked_after;
                        match lifecycle.on_start_failed(locked_after) {
                            RestartFailureOutcome::BackToLocked { emit_locked_frame } => {
                                if emit_locked_frame
                                    && let Ok(locked_frame) =
                                        Frame::session_locked(session_locked_message())
                                    && !send_non_droppable(&tx, locked_frame)
                                {
                                    break;
                                }
                                shared.wait_for_wake(Duration::from_millis(250));
                                continue;
                            }
                            RestartFailureOutcome::RetryAfterDelay { attempt } => {
                                debug!(
                                    %err,
                                    attempt,
                                    target = %target_label,
                                    "Windows WGC capture restart deferred; retrying"
                                );
                                shared.wait_for_wake(Duration::from_millis(250));
                                continue;
                            }
                            RestartFailureOutcome::Exhausted => {
                                warn!(
                                    %err,
                                    target = %target_label,
                                    "Windows WGC capture restart failed after retries"
                                );
                                if let Ok(err_frame) = Frame::error(err.to_string(), false) {
                                    let _ = send_non_droppable(&tx, err_frame);
                                }
                                break;
                            }
                        }
                    }
                }
            }
            CaptureStep::ContinueStreaming => {}
        }

        let Some(cap) = active.as_mut() else {
            shared.wait_for_wake(Duration::from_millis(50));
            continue;
        };

        // Apply any queued dynamic quality / bitrate update.
        if let Ok(mut slot) = shared.quality_update.lock()
            && let Some(q) = slot.take()
        {
            cap.encoder
                .update_quality(q.max_edge, q.fps, q.bitrate_factor);
            if let Some(new_fps) = q.fps {
                configure_wgc_session(&cap.session, new_fps, is_monitor);
            }
        }

        // Detect title or focus changes periodically and emit `Geometry (0x05)`.
        if let WgcCaptureTarget::Window(hwnd) = &target {
            let cur_title = read_window_title(*hwnd);
            let cur_focused = unsafe { GetForegroundWindow() == *hwnd };
            if cur_title != last_title || cur_focused != last_focused {
                last_title = cur_title;
                last_focused = cur_focused;
                shared.emit_geometry.store(true, Ordering::Release);
            }
        }

        if shared.emit_geometry.swap(false, Ordering::AcqRel)
            && let Some(geom_frame) = build_geometry_frame(
                &target,
                &shared,
                cap.encoder.backend(),
                &last_title,
                last_focused,
            )
            && !send_non_droppable(&tx, geom_frame)
        {
            break;
        }

        // Drain latest available WGC frame (coalesce if 2 queued so we always encode freshest).
        let mut latest_frame = None;
        while let Ok(f) = cap.frame_pool.TryGetNextFrame() {
            if let Some(prev) = latest_frame.replace(f) {
                let _ = prev.Close();
            }
        }
        cap.arrived_flag.store(false, Ordering::Release);

        let Some(frame) = latest_frame else {
            // Periodic gentle bitrate recovery (+10% every 2s without drops per §3.6).
            if last_recovery_step.elapsed() >= Duration::from_secs(2) {
                last_recovery_step = Instant::now();
                if !had_drop_since_recovery {
                    cap.encoder.adjust_bitrate_factor(1.10);
                }
                had_drop_since_recovery = false;
            }
            shared.wait_for_wake(Duration::from_millis(50));
            continue;
        };

        let content_size = frame.ContentSize().unwrap_or(cap.pool_size);
        if content_size.Width > 0
            && content_size.Height > 0
            && (content_size.Width != cap.pool_size.Width
                || content_size.Height != cap.pool_size.Height)
        {
            match cap.frame_pool.Recreate(
                &d3d.winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                content_size,
            ) {
                Ok(()) => {
                    cap.pool_size = content_size;
                    shared.force_idr.store(true, Ordering::Release);
                    shared.emit_geometry.store(true, Ordering::Release);
                    // Close and skip this stale pre-Recreate frame so the texture dimensions
                    // match `pool_size` on the next frame (hosts #13).
                    let _ = frame.Close();
                    continue;
                }
                Err(err) => {
                    warn!(%err, width = content_size.Width, height = content_size.Height, "WGC frame pool Recreate failed");
                }
            }
        }

        let surface = match frame.Surface() {
            Ok(s) => s,
            Err(_) => {
                let _ = frame.Close();
                continue;
            }
        };
        let access: IDirect3DDxgiInterfaceAccess = match surface.cast() {
            Ok(a) => a,
            Err(_) => {
                let _ = frame.Close();
                continue;
            }
        };
        // SAFETY: Extracting underlying `ID3D11Texture2D` from WinRT `IDirect3DSurface`.
        let tex: ID3D11Texture2D = match unsafe { access.GetInterface() } {
            Ok(t) => t,
            Err(_) => {
                let _ = frame.Close();
                continue;
            }
        };

        let pts_us = start_time.elapsed().as_micros() as u64;
        let force_idr = shared.force_idr.swap(false, Ordering::AcqRel);

        let encode_res = cap.encoder.encode_texture(
            &tex,
            cap.pool_size.Width.max(2) as u32,
            cap.pool_size.Height.max(2) as u32,
            pts_us,
            force_idr,
        );

        // Release WGC frame promptly so pool buffer returns to DWM.
        let _ = frame.Close();

        // Detect runtime encoder fallback transitions (e.g. MediaFoundation -> OpenH264/JPEG),
        // update shared state, and emit an updated `Geometry (0x05)` before media packets (hosts #16).
        let cur_backend = cap.encoder.backend();
        let cur_codec = cap.encoder.codec();
        if cur_backend != last_backend || cur_codec != last_codec {
            last_backend = cur_backend;
            last_codec = cur_codec;
            shared.set_encoder_backend(cur_backend);
            info!(
                target = %target_label,
                codec = ?cur_codec,
                backend = ?cur_backend,
                "Windows encoder transitioned backend/codec; emitting updated Geometry"
            );
            if let Some(geom_frame) =
                build_geometry_frame(&target, &shared, cur_backend, &last_title, last_focused)
                && !send_non_droppable(&tx, geom_frame)
            {
                break;
            }
        }

        let encoded = match encode_res {
            Ok(Some(pkt)) => pkt,
            Ok(None) => continue,
            Err(err) => {
                warn!(%err, "Windows frame encode error");
                continue;
            }
        };

        let (bounds, scale) = match &target {
            WgcCaptureTarget::Window(hwnd) => get_window_logical_bounds(*hwnd).unwrap_or((
                crate::host::WindowBounds {
                    x: 0.0,
                    y: 0.0,
                    width: f64::from(encoded.width_px),
                    height: f64::from(encoded.height_px),
                },
                1.0,
            )),
            WgcCaptureTarget::Monitor { bounds, scale, .. } => (*bounds, *scale),
        };

        let mut flags = FrameFlags::NONE;
        if cap.encoder.codec() == CodecKind::Hvc1 {
            flags = flags.with(FrameFlags::CODEC_HEVC);
        }
        if scale > 1.0 {
            flags = flags.with(FrameFlags::HIDPI_2X);
        }
        if shared.degraded_inplace() {
            flags = flags.with(FrameFlags::DEGRADED_INPLACE);
        }
        if shared.control_mode() == ControlMode::Hid {
            flags = flags.with(FrameFlags::CONTROL_HID);
        }

        if encoded.is_keyframe || encoded.config.is_some() {
            gop_id = gop_id.wrapping_add(1).max(1);
        }

        let base_header = FrameHeader {
            version: crate::frame::WIRE_VERSION,
            frame_type: FrameType::VideoDelta,
            flags,
            gop_id,
            seq,
            pts_us,
            width_px: encoded.width_px.min(u32::from(u16::MAX)) as u16,
            height_px: encoded.height_px.min(u32::from(u16::MAX)) as u16,
            logical_w: bounds.width.round().clamp(0.0, f64::from(u16::MAX)) as u16,
            logical_h: bounds.height.round().clamp(0.0, f64::from(u16::MAX)) as u16,
            payload_len: 0,
        };

        if let Some(cfg_payload) = encoded.config
            && let Ok(cfg_frame) = Frame::video_config(base_header, &cfg_payload)
            && !send_non_droppable(&tx, cfg_frame)
        {
            break;
        }

        seq = seq.wrapping_add(1);
        let frame_type = match cap.encoder.codec() {
            CodecKind::Jpeg => FrameType::JpegFrame,
            CodecKind::Avc1 | CodecKind::Hvc1 => {
                if encoded.is_keyframe {
                    FrameType::VideoKey
                } else {
                    FrameType::VideoDelta
                }
            }
        };
        let mut media_hdr = base_header;
        media_hdr.frame_type = frame_type;
        media_hdr.seq = seq;

        let Ok(media_frame) = Frame::new(media_hdr, encoded.data) else {
            continue;
        };

        match tx.try_send(media_frame) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                // Bounded backpressure (§3.6): drop frame, step bitrate down 25%, request IDR.
                had_drop_since_recovery = true;
                cap.encoder.adjust_bitrate_factor(0.75);
                shared.force_idr.store(true, Ordering::Release);
                debug!(
                    "Windows capture outbound channel full; stepping bitrate down 25% and forcing IDR"
                );
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                break;
            }
        }
    }

    drop(active);
    debug!(target = %target_label, "stopped Windows WGC capture loop");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::VideoConfigPayload;

    /// Serialize tests that exercise the process-global `WTS_LOCK_SUBSCRIBERS` registry
    /// so parallel `cargo test` threads cannot interleave `broadcast_wts_session_lock` calls.
    static WTS_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn wts_subscriber_registry_notifies_all_streams_and_isolates_unregister() {
        let _guard = WTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let s1 = Arc::new(CaptureSharedState::new(true, true, ControlMode::Pid));
        let s2 = Arc::new(CaptureSharedState::new(false, true, ControlMode::Hid));
        let w1 = register_wts_subscriber(&s1);
        let w2 = register_wts_subscriber(&s2);

        broadcast_wts_session_lock(true);
        assert!(s1.is_session_locked());
        assert!(s2.is_session_locked());

        // Dropping/unregistering stream 1 must NOT wipe WTS notifications for stream 2.
        unregister_wts_subscriber(&w1);
        broadcast_wts_session_lock(false);
        assert!(
            s1.is_session_locked(),
            "unregistered stream 1 should stay untouched"
        );
        assert!(
            !s2.is_session_locked(),
            "stream 2 must still receive unlock notifications"
        );

        broadcast_wts_session_lock(true);
        assert!(s2.is_session_locked());

        unregister_wts_subscriber(&w2);
    }

    #[test]
    fn wts_subscriber_registry_prunes_dropped_weak_entries() {
        let _guard = WTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let s_drop = Arc::new(CaptureSharedState::new(true, true, ControlMode::Pid));
        let s_keep = Arc::new(CaptureSharedState::new(true, true, ControlMode::Pid));
        let _w_drop = register_wts_subscriber(&s_drop);
        let w_keep = register_wts_subscriber(&s_keep);

        drop(s_drop);
        broadcast_wts_session_lock(true);
        assert!(s_keep.is_session_locked());
        unregister_wts_subscriber(&w_keep);
    }

    #[test]
    fn session_lock_watcher_immediate_drop_does_not_deadlock() {
        let _guard = WTS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Regression test for hosts #4 / security #4: rapidly starting and immediately dropping
        // `SessionLockWatcher` must synchronize readiness before returning and exit cleanly.
        let shared = Arc::new(CaptureSharedState::new(true, true, ControlMode::Pid));
        for _ in 0..8 {
            let watcher = SessionLockWatcher::start(Arc::clone(&shared));
            drop(watcher);
        }
    }

    #[test]
    fn send_non_droppable_blocks_instead_of_dropping_on_full_channel() {
        let (tx, mut rx) = mpsc::channel::<Frame>(1);
        let filler = Frame::closed(REASON_WINDOW_CLOSED).unwrap();
        tx.try_send(filler).unwrap();

        let cfg = VideoConfigPayload {
            codec: "avc1.640028".to_owned(),
            extradata: vec![
                1, 0x64, 0x00, 0x28, 0xFF, 0xE1, 0x00, 0x01, 0x67, 0x01, 0x00, 0x01, 0x68,
            ],
        };
        let cfg_frame =
            Frame::video_config(FrameHeader::control(FrameType::VideoConfig, 0), &cfg).unwrap();

        let sender = thread::spawn(move || send_non_droppable(&tx, cfg_frame));

        // Give the sender thread a moment to hit the full channel and block rather than drop.
        thread::sleep(Duration::from_millis(20));
        let first = rx.blocking_recv().expect("filler frame");
        assert_eq!(first.header.frame_type, FrameType::Closed);

        let delivered = sender.join().expect("sender thread panicked");
        assert!(
            delivered,
            "send_non_droppable should succeed once space opens"
        );

        let second = rx
            .blocking_recv()
            .expect("VideoConfig frame must not be dropped");
        assert_eq!(second.header.frame_type, FrameType::VideoConfig);
    }

    #[test]
    fn capture_shared_state_tracks_encoder_backend_transitions() {
        let shared = CaptureSharedState::new(true, true, ControlMode::Pid);
        assert_eq!(shared.encoder_backend(), EncoderBackend::Mediafoundation);
        shared.set_encoder_backend(EncoderBackend::Openh264);
        assert_eq!(shared.encoder_backend(), EncoderBackend::Openh264);
        shared.set_encoder_backend(EncoderBackend::Jpeg);
        assert_eq!(shared.encoder_backend(), EncoderBackend::Jpeg);
    }

    #[test]
    fn evaluate_session_locked_combines_wts_flag_input_desktop_and_notifications() {
        // Unlocked across all signals.
        assert!(!evaluate_session_locked(SessionLockSignals {
            wts_flag: WtsSessionLockFlag::Unlocked,
            input_desktop: InputDesktopState::Default,
            wts_notification_locked: None,
        }));
        assert!(!evaluate_session_locked(SessionLockSignals {
            wts_flag: WtsSessionLockFlag::Unlocked,
            input_desktop: InputDesktopState::Default,
            wts_notification_locked: Some(false),
        }));
        // Live kernel state proves unlock even if a WTS_SESSION_UNLOCK notification was missed.
        assert!(!evaluate_session_locked(SessionLockSignals {
            wts_flag: WtsSessionLockFlag::Unlocked,
            input_desktop: InputDesktopState::Default,
            wts_notification_locked: Some(true),
        }));

        // WTSSessionInfoEx SessionFlags == WTS_SESSIONSTATE_LOCK => locked.
        assert!(evaluate_session_locked(SessionLockSignals {
            wts_flag: WtsSessionLockFlag::Locked,
            input_desktop: InputDesktopState::Default,
            wts_notification_locked: Some(false),
        }));

        // OpenInputDesktop != "Default" (e.g. Winlogon or Screen-saver) => locked.
        assert!(evaluate_session_locked(SessionLockSignals {
            wts_flag: WtsSessionLockFlag::Unlocked,
            input_desktop: InputDesktopState::OtherDesktop,
            wts_notification_locked: Some(false),
        }));

        // OpenInputDesktop failed (e.g. ERROR_ACCESS_DENIED on secure desktop) => locked.
        assert!(evaluate_session_locked(SessionLockSignals {
            wts_flag: WtsSessionLockFlag::Unlocked,
            input_desktop: InputDesktopState::Inaccessible,
            wts_notification_locked: None,
        }));

        // When WTSSessionInfoEx is Unknown, fall back to WTS_SESSION_LOCK notification.
        assert!(evaluate_session_locked(SessionLockSignals {
            wts_flag: WtsSessionLockFlag::Unknown,
            input_desktop: InputDesktopState::Default,
            wts_notification_locked: Some(true),
        }));
        assert!(!evaluate_session_locked(SessionLockSignals {
            wts_flag: WtsSessionLockFlag::Unknown,
            input_desktop: InputDesktopState::Default,
            wts_notification_locked: Some(false),
        }));
    }

    #[test]
    fn classify_wgc_create_error_never_labels_invalidarg_or_locked_as_permission_denied() {
        let invalid_arg = HRESULT(0x8007_0057_u32 as i32);
        let access_denied = HRESULT(0x8007_0005_u32 as i32);
        let invalid_handle = HRESULT(0x8007_0006_u32 as i32);
        let generic_fail = HRESULT(0x8000_4005_u32 as i32);

        // E_INVALIDARG (0x80070057) for monitor is Unavailable, NEVER PermissionDenied.
        let mon_err = classify_wgc_create_error(
            invalid_arg,
            "Could not capture the given monitor. (0x80070057)",
            "hmon-10001",
            true,
            false,
        );
        assert!(matches!(mon_err, HostError::Unavailable(_)), "{mon_err:?}");
        assert!(
            !mon_err
                .to_string()
                .to_ascii_lowercase()
                .contains("permission denied"),
            "E_INVALIDARG must not say permission denied: {mon_err}"
        );

        // E_INVALIDARG for window is WindowNotFound, NEVER PermissionDenied.
        let win_err = classify_wgc_create_error(
            invalid_arg,
            "The parameter is incorrect.",
            "hwnd-1234",
            false,
            false,
        );
        assert!(
            matches!(win_err, HostError::WindowNotFound(_)),
            "{win_err:?}"
        );

        // Locked session is NEVER PermissionDenied, even if HRESULT is E_ACCESSDENIED or E_INVALIDARG.
        for hr in [invalid_arg, access_denied, generic_fail] {
            let err = classify_wgc_create_error(hr, "detail", "hmon-10001", true, true);
            assert!(matches!(err, HostError::Unavailable(_)), "{err:?}");
            assert!(
                !err.to_string()
                    .to_ascii_lowercase()
                    .contains("permission denied"),
                "locked session error must not say permission denied: {err}"
            );
            assert!(err.to_string().contains("locked"), "{err}");
        }

        // Genuine E_ACCESSDENIED while unlocked maps to PermissionDenied.
        let perm_err =
            classify_wgc_create_error(access_denied, "Access is denied.", "hwnd-42", false, false);
        assert!(
            matches!(perm_err, HostError::PermissionDenied(_)),
            "{perm_err:?}"
        );

        // Stale handles and unknown HRESULTs are not PermissionDenied.
        let stale_mon =
            classify_wgc_create_error(invalid_handle, "invalid handle", "hmon-10001", true, false);
        assert!(
            matches!(stale_mon, HostError::Unavailable(_)),
            "{stale_mon:?}"
        );
        let other_mon =
            classify_wgc_create_error(generic_fail, "E_FAIL", "hmon-10001", true, false);
        assert!(
            matches!(other_mon, HostError::Unavailable(_)),
            "{other_mon:?}"
        );
    }

    #[test]
    fn format_session_locked_message_uses_machine_name_or_fallback() {
        assert_eq!(
            format_session_locked_message(Some("P50")),
            "P50 is locked \u{2014} unlock it to view; the view resumes automatically"
        );
        assert_eq!(
            format_session_locked_message(Some("  ")),
            "This machine is locked \u{2014} unlock it to view; the view resumes automatically"
        );
        assert_eq!(
            format_session_locked_message(None),
            "This machine is locked \u{2014} unlock it to view; the view resumes automatically"
        );
    }

    #[test]
    fn capture_lifecycle_starts_locked_then_restarts_with_monitor_reenum_on_unlock() {
        let mut lc = CaptureLifecycle::new(true, true);
        assert_eq!(lc.phase(), CapturePhase::LockedWaiting);

        // First locked tick emits locked frame once without tearing down nonexistent capture.
        assert_eq!(
            lc.next_step(true, false, true),
            CaptureStep::EnterOrStayLocked {
                teardown_active: false,
                emit_locked_frame: true,
            }
        );
        // Subsequent locked ticks do not re-emit the locked frame.
        assert_eq!(
            lc.next_step(true, false, true),
            CaptureStep::EnterOrStayLocked {
                teardown_active: false,
                emit_locked_frame: false,
            }
        );

        // Unlock triggers monitor re-enumeration and WGC capture start.
        assert_eq!(
            lc.next_step(false, false, true),
            CaptureStep::StartCapture {
                teardown_active: false,
                re_enumerate_monitors: true,
            }
        );
        assert_eq!(lc.phase(), CapturePhase::Restarting { attempts: 0 });

        // First transient DWM failure retries after delay.
        assert_eq!(
            lc.on_start_failed(false),
            RestartFailureOutcome::RetryAfterDelay { attempt: 1 }
        );
        assert_eq!(
            lc.next_step(false, false, true),
            CaptureStep::StartCapture {
                teardown_active: false,
                re_enumerate_monitors: true,
            }
        );

        // Second attempt succeeds and resumes streaming.
        lc.on_start_succeeded();
        assert_eq!(lc.phase(), CapturePhase::Streaming);
        assert_eq!(
            lc.next_step(false, false, true),
            CaptureStep::ContinueStreaming
        );
    }

    #[test]
    fn capture_lifecycle_locks_mid_session_tears_down_and_resumes_repeatedly() {
        let mut lc = CaptureLifecycle::new(false, true);
        assert_eq!(lc.phase(), CapturePhase::Streaming);
        assert_eq!(
            lc.next_step(false, false, true),
            CaptureStep::ContinueStreaming
        );

        // Workstation locks mid-session: tears down active WGC session and emits locked frame once.
        assert_eq!(
            lc.next_step(true, false, true),
            CaptureStep::EnterOrStayLocked {
                teardown_active: true,
                emit_locked_frame: true,
            }
        );
        assert_eq!(lc.phase(), CapturePhase::LockedWaiting);
        assert_eq!(
            lc.next_step(true, false, true),
            CaptureStep::EnterOrStayLocked {
                teardown_active: false,
                emit_locked_frame: false,
            }
        );

        // Workstation unlocks: re-enumerates monitors and restarts WGC capture.
        assert_eq!(
            lc.next_step(false, false, true),
            CaptureStep::StartCapture {
                teardown_active: false,
                re_enumerate_monitors: true,
            }
        );
        lc.on_start_succeeded();
        assert_eq!(lc.phase(), CapturePhase::Streaming);

        // A second lock episode emits the locked frame again.
        assert_eq!(
            lc.next_step(true, false, true),
            CaptureStep::EnterOrStayLocked {
                teardown_active: true,
                emit_locked_frame: true,
            }
        );
    }

    #[test]
    fn capture_lifecycle_monitor_item_closed_reenumerates_while_window_closes() {
        // Monitor target: item.Closed while unlocked triggers monitor re-enumeration & restart.
        let mut mon = CaptureLifecycle::new(false, true);
        assert_eq!(
            mon.next_step(false, true, true),
            CaptureStep::StartCapture {
                teardown_active: true,
                re_enumerate_monitors: true,
            }
        );

        // If workstation locks while restarting, return cleanly to LockedWaiting.
        assert_eq!(
            mon.on_start_failed(true),
            RestartFailureOutcome::BackToLocked {
                emit_locked_frame: true,
            }
        );
        assert_eq!(mon.phase(), CapturePhase::LockedWaiting);

        // Exhausting retries while unlocked terminates cleanly.
        let _ = mon.next_step(false, false, true);
        for expected in 1..MAX_UNLOCK_RESTART_ATTEMPTS {
            assert_eq!(
                mon.on_start_failed(false),
                RestartFailureOutcome::RetryAfterDelay { attempt: expected }
            );
        }
        assert_eq!(mon.on_start_failed(false), RestartFailureOutcome::Exhausted);

        // Single-window target: closed while unlocked emits CloseWindow.
        let mut win = CaptureLifecycle::new(false, false);
        assert_eq!(win.next_step(false, true, false), CaptureStep::CloseWindow);

        // Single-window target closed while locked waits for unlock, then closes on unlock.
        let mut win2 = CaptureLifecycle::new(false, false);
        assert_eq!(
            win2.next_step(true, true, false),
            CaptureStep::EnterOrStayLocked {
                teardown_active: true,
                emit_locked_frame: true,
            }
        );
        assert_eq!(
            win2.next_step(false, false, false),
            CaptureStep::CloseWindow
        );
    }
}
