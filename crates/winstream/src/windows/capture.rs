//! Windows.Graphics.Capture (WGC) per-window capture on a shared `ID3D11Device`,
//! runtime WinRT capability probing (`ApiInformation::IsPropertyPresent`),
//! pool recreation on resize, and `WTS_SESSION_LOCK` / `OpenInputDesktop` UAC
//! Secure Desktop watcher (design 240 §2.0, §2.1, §3.4, §5).

use std::ffi::OsStr;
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
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, OpenInputDesktop,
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
use windows::core::{GUID, HRESULT, IUnknown, Interface, PCWSTR, h};

use crate::frame::{
    CodecKind, Frame, FrameFlags, FrameHeader, FrameType, GeometryPayload, REASON_WINDOW_CLOSED,
};
use crate::host::{
    ControlMode, EncoderBackend, HostError, HostPlatform, QualityUpdate, StreamConfig,
    WindowCapabilities,
};
use crate::windows::encoder::{D3d11Context, WindowsEncoder};
use crate::windows::resize::{get_window_logical_bounds, window_dpi_scale};

const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
const WTS_SESSION_LOCK: usize = 0x7;
const WTS_SESSION_UNLOCK: usize = 0x8;
const NOTIFY_FOR_THIS_SESSION: u32 = 0;
const DESKTOP_READOBJECTS: u32 = 0x0001;
const RPC_E_CHANGED_MODE_HR: i32 = 0x8001_0106_u32 as i32;

// Local FFI binding for `wtsapi32.dll` session lock notifications (`Win32_System_RemoteDesktop`
// is not enabled in Wave 0 `crates/winstream/Cargo.toml`).
#[link(name = "wtsapi32")]
unsafe extern "system" {
    fn WTSRegisterSessionNotification(hwnd: HWND, dwflags: u32) -> i32;
    fn WTSUnRegisterSessionNotification(hwnd: HWND) -> i32;
}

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
    quality_update: Mutex<Option<QualityUpdate>>,
    wake_lock: Mutex<bool>,
    wake_cv: Condvar,
}

impl CaptureSharedState {
    /// Construct initial shared capture control state.
    pub fn new(
        background_input: bool,
        degraded_inplace: bool,
        initial_mode: ControlMode,
    ) -> Self {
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
        if self.session_locked.swap(locked, Ordering::AcqRel) != locked {
            self.notify_wake();
        }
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
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<CaptureInitInfo, HostError>>(1);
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
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<CaptureInitInfo, HostError>>(1);
        let shared_worker = Arc::clone(&shared);

        let worker = thread::Builder::new()
            .name(format!("winstream-wgc-mon-{raw_mon:x}"))
            .spawn(move || {
                let mon = HMONITOR(raw_mon as *mut core::ffi::c_void);
                run_capture_thread(
                    WgcCaptureTarget::Monitor {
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
        && ApiInformation::IsPropertyPresent(type_name, h!("IncludeSecondaryWindows")).unwrap_or(false)
        && let Err(err) = session.SetIncludeSecondaryWindows(true)
    {
        debug!(%err, "WGC SetIncludeSecondaryWindows(true) declined");
    }

    // Frame pacing via MinUpdateInterval (100ns ticks).
    if ApiInformation::IsPropertyPresent(type_name, h!("MinUpdateInterval")).unwrap_or(false) {
        let interval_100ns = (10_000_000i64 / i64::from(fps.clamp(15, 60))).max(1);
        let _ = session.SetMinUpdateInterval(TimeSpan {
            Duration: interval_100ns,
        });
    }
}

/// Check whether the current thread can open the interactive input desktop.
///
/// Returns `false` when the Windows Lock Screen or UAC Secure Desktop (`Winlogon`) is active.
#[must_use]
pub fn is_input_desktop_accessible() -> bool {
    // SAFETY: Probing interactive input desktop accessibility without modifying desktop state.
    match unsafe {
        OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS),
        )
    } {
        Ok(hdesk) => {
            // SAFETY: Immediately closing opened desktop handle.
            let _ = unsafe { CloseDesktop(hdesk) };
            true
        }
        Err(_) => false,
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
                    unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) } != 0;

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

fn run_capture_thread(
    target: WgcCaptureTarget,
    d3d: D3d11Context,
    stream_cfg: StreamConfig,
    shared: Arc<CaptureSharedState>,
    tx: mpsc::Sender<Frame>,
    init_tx: std::sync::mpsc::SyncSender<Result<CaptureInitInfo, HostError>>,
) {
    let _com_guard = ComWinRtGuard::init_mta();
    let is_monitor = matches!(target, WgcCaptureTarget::Monitor { .. });
    let target_label = match &target {
        WgcCaptureTarget::Window(hwnd) => format!("hwnd-{:x}", hwnd.0 as usize),
        WgcCaptureTarget::Monitor { hmonitor, .. } => format!("hmon-{:x}", hmonitor.0 as usize),
    };

    // Create GraphicsCaptureItem for target HWND or HMONITOR.
    let item: GraphicsCaptureItem = match (|| -> Result<GraphicsCaptureItem, HostError> {
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| {
                HostError::Unavailable(format!(
                    "Windows.Graphics.Capture interop unavailable (requires Windows 10 1903+): {e}"
                ))
            })?;
        match &target {
            WgcCaptureTarget::Window(hwnd) => {
                // SAFETY: `CreateForWindow` binds a valid `HWND` to a WGC `GraphicsCaptureItem`.
                unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(*hwnd) }.map_err(|e| {
                    HostError::PermissionDenied(format!(
                        "WGC CreateForWindow(hwnd-{:x}) failed: {e}",
                        hwnd.0 as usize
                    ))
                })
            }
            WgcCaptureTarget::Monitor { hmonitor, .. } => {
                // SAFETY: `CreateForMonitor` binds a valid `HMONITOR` to a WGC `GraphicsCaptureItem`.
                unsafe { interop.CreateForMonitor::<GraphicsCaptureItem>(*hmonitor) }.map_err(
                    |e| {
                        HostError::PermissionDenied(format!(
                            "WGC CreateForMonitor(hmon-{:x}) failed: {e}",
                            hmonitor.0 as usize
                        ))
                    },
                )
            }
        }
    })() {
        Ok(i) => i,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };

    let mut pool_size: SizeInt32 = match item.Size() {
        Ok(s) if s.Width > 0 && s.Height > 0 => s,
        _ => SizeInt32 {
            Width: 640,
            Height: 480,
        },
    };

    let frame_pool = match Direct3D11CaptureFramePool::CreateFreeThreaded(
        &d3d.winrt_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        pool_size,
    ) {
        Ok(p) => p,
        Err(err) => {
            let _ = init_tx.send(Err(HostError::Other(format!(
                "Direct3D11CaptureFramePool::CreateFreeThreaded failed: {err}"
            ))));
            return;
        }
    };

    let session = match frame_pool.CreateCaptureSession(&item) {
        Ok(s) => s,
        Err(err) => {
            let _ = init_tx.send(Err(HostError::Other(format!(
                "CreateCaptureSession failed: {err}"
            ))));
            return;
        }
    };

    configure_wgc_session(&session, stream_cfg.fps, is_monitor);

    // Initialize tiered Windows encoder (MF HW MFT -> optional openh264 -> JPEG).
    let mut encoder = match WindowsEncoder::new(
        d3d.clone(),
        stream_cfg.clone(),
        pool_size.Width.max(2) as u32,
        pool_size.Height.max(2) as u32,
    ) {
        Ok(e) => e,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };
    shared.set_encoder_backend(encoder.backend());

    // Wire `item.Closed` and `frame_pool.FrameArrived` callbacks.
    let closed_flag = Arc::new(AtomicBool::new(false));
    let closed_cb_flag = Arc::clone(&closed_flag);
    let closed_shared = Arc::clone(&shared);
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
    let arrived_shared = Arc::clone(&shared);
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
        let _ = init_tx.send(Err(HostError::Other(format!(
            "GraphicsCaptureSession::StartCapture failed: {err}"
        ))));
        return;
    }

    let (init_bounds, init_scale) = match &target {
        WgcCaptureTarget::Window(hwnd) => get_window_logical_bounds(*hwnd).unwrap_or((
            crate::host::WindowBounds {
                x: 0.0,
                y: 0.0,
                width: f64::from(pool_size.Width),
                height: f64::from(pool_size.Height),
            },
            window_dpi_scale(*hwnd),
        )),
        WgcCaptureTarget::Monitor { bounds, scale, .. } => (*bounds, *scale),
    };
    let (enc_w, enc_h) = encoder.encoded_size();

    let init_info = CaptureInitInfo {
        codec: encoder.codec(),
        encoder: encoder.backend(),
        width_px: enc_w,
        height_px: enc_h,
        logical_w: init_bounds.width,
        logical_h: init_bounds.height,
        scale: init_scale,
    };
    if init_tx.send(Ok(init_info)).is_err() {
        let _ = session.Close();
        let _ = frame_pool.Close();
        return;
    }

    let _wts_watcher = SessionLockWatcher::start(Arc::clone(&shared));

    let start_time = Instant::now();
    let mut gop_id: u32 = 0;
    let mut seq: u32 = 0;
    let mut lock_error_emitted = false;
    let mut last_title = match &target {
        WgcCaptureTarget::Window(hwnd) => read_window_title(*hwnd),
        WgcCaptureTarget::Monitor { title, .. } => title.clone(),
    };
    let mut last_focused = match &target {
        WgcCaptureTarget::Window(hwnd) => unsafe { GetForegroundWindow() == *hwnd },
        WgcCaptureTarget::Monitor { .. } => true,
    };
    let mut last_backend = encoder.backend();
    let mut last_codec = encoder.codec();
    let mut last_desktop_probe = Instant::now();
    let mut last_recovery_step = Instant::now();
    let mut had_drop_since_recovery = false;

    let build_geometry_frame = |shared: &CaptureSharedState,
                                backend: EncoderBackend,
                                title: &str,
                                focused: bool|
     -> Option<Frame> {
        let (bounds, scale) = match &target {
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
    };

    info!(
        target = %target_label,
        codec = ?encoder.codec(),
        backend = ?encoder.backend(),
        width_px = enc_w,
        height_px = enc_h,
        "started Windows WGC capture loop"
    );

    while !shared.stop.load(Ordering::Acquire) {
        let target_gone = closed_flag.load(Ordering::Acquire)
            || match &target {
                WgcCaptureTarget::Window(hwnd) => unsafe { !IsWindow(Some(*hwnd)).as_bool() },
                WgcCaptureTarget::Monitor { .. } => false,
            };
        if target_gone {
            if let Ok(closed_frame) = Frame::closed(REASON_WINDOW_CLOSED) {
                let _ = send_non_droppable(&tx, closed_frame);
            }
            break;
        }

        // Apply any queued dynamic quality / bitrate update.
        if let Ok(mut slot) = shared.quality_update.lock()
            && let Some(q) = slot.take()
        {
            encoder.update_quality(q.max_edge, q.fps, q.bitrate_factor);
            if let Some(new_fps) = q.fps {
                configure_wgc_session(&session, new_fps, is_monitor);
            }
        }

        // Check WTS session lock + periodic UAC Secure Desktop (`OpenInputDesktop`) probe.
        let mut locked_now = shared.session_locked.load(Ordering::Acquire);
        if !locked_now && last_desktop_probe.elapsed() >= Duration::from_millis(500) {
            last_desktop_probe = Instant::now();
            if !is_input_desktop_accessible() {
                locked_now = true;
            }
        }
        if locked_now {
            if !lock_error_emitted {
                lock_error_emitted = true;
                if let Ok(err_frame) = Frame::error(
                    "Windows session locked or UAC Secure Desktop active; streaming will resume automatically on unlock",
                    true,
                ) && !send_non_droppable(&tx, err_frame)
                {
                    break;
                }
            }
            shared.wait_for_wake(Duration::from_millis(250));
            continue;
        } else if lock_error_emitted {
            // Session unlocked / returned from UAC Secure Desktop: force IDR + refresh geometry.
            lock_error_emitted = false;
            shared.force_idr.store(true, Ordering::Release);
            shared.emit_geometry.store(true, Ordering::Release);
            info!("Windows session unlocked / input desktop restored; resuming stream with IDR");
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
            && let Some(geom_frame) =
                build_geometry_frame(&shared, encoder.backend(), &last_title, last_focused)
            && !send_non_droppable(&tx, geom_frame)
        {
            break;
        }

        // Drain latest available WGC frame (coalesce if 2 queued so we always encode freshest).
        let mut latest_frame = None;
        while let Ok(f) = frame_pool.TryGetNextFrame() {
            if let Some(prev) = latest_frame.replace(f) {
                let _ = prev.Close();
            }
        }
        arrived_flag.store(false, Ordering::Release);

        let Some(frame) = latest_frame else {
            // Periodic gentle bitrate recovery (+10% every 2s without drops per §3.6).
            if last_recovery_step.elapsed() >= Duration::from_secs(2) {
                last_recovery_step = Instant::now();
                if !had_drop_since_recovery {
                    encoder.adjust_bitrate_factor(1.10);
                }
                had_drop_since_recovery = false;
            }
            shared.wait_for_wake(Duration::from_millis(50));
            continue;
        };

        let content_size = frame.ContentSize().unwrap_or(pool_size);
        if content_size.Width > 0
            && content_size.Height > 0
            && (content_size.Width != pool_size.Width || content_size.Height != pool_size.Height)
        {
            match frame_pool.Recreate(
                &d3d.winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                content_size,
            ) {
                Ok(()) => {
                    pool_size = content_size;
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

        let encode_res = encoder.encode_texture(
            &tex,
            pool_size.Width.max(2) as u32,
            pool_size.Height.max(2) as u32,
            pts_us,
            force_idr,
        );

        // Release WGC frame promptly so pool buffer returns to DWM.
        let _ = frame.Close();

        // Detect runtime encoder fallback transitions (e.g. MediaFoundation -> OpenH264/JPEG),
        // update shared state, and emit an updated `Geometry (0x05)` before media packets (hosts #16).
        let cur_backend = encoder.backend();
        let cur_codec = encoder.codec();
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
                build_geometry_frame(&shared, cur_backend, &last_title, last_focused)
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
        if encoder.codec() == CodecKind::Hvc1 {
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
        let frame_type = match encoder.codec() {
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
                encoder.adjust_bitrate_factor(0.75);
                shared.force_idr.store(true, Ordering::Release);
                debug!("Windows capture outbound channel full; stepping bitrate down 25% and forcing IDR");
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                break;
            }
        }
    }

    if let Some(tok) = arrived_token {
        let _ = frame_pool.RemoveFrameArrived(tok);
    }
    if let Some(tok) = closed_token {
        let _ = item.RemoveClosed(tok);
    }
    let _ = session.Close();
    let _ = frame_pool.Close();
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
        assert!(s1.is_session_locked(), "unregistered stream 1 should stay untouched");
        assert!(!s2.is_session_locked(), "stream 2 must still receive unlock notifications");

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
            extradata: vec![1, 0x64, 0x00, 0x28, 0xFF, 0xE1, 0x00, 0x01, 0x67, 0x01, 0x00, 0x01, 0x68],
        };
        let cfg_frame =
            Frame::video_config(FrameHeader::control(FrameType::VideoConfig, 0), &cfg).unwrap();

        let sender = thread::spawn(move || send_non_droppable(&tx, cfg_frame));

        // Give the sender thread a moment to hit the full channel and block rather than drop.
        thread::sleep(Duration::from_millis(20));
        let first = rx.blocking_recv().expect("filler frame");
        assert_eq!(first.header.frame_type, FrameType::Closed);

        let delivered = sender.join().expect("sender thread panicked");
        assert!(delivered, "send_non_droppable should succeed once space opens");

        let second = rx.blocking_recv().expect("VideoConfig frame must not be dropped");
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
}
