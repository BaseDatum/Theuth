//! Windows 10/11 native window capture, Media Foundation hardware encoding,
//! input injection, DWM-compensated resize, and opt-in Virtual-Display-Driver
//! host implementation (design 240 §2.0, §2.1, §5).

pub mod capture;
pub mod encoder;
pub mod input;
pub mod resize;
pub mod vdisplay;

use std::collections::HashMap;
use std::mem::size_of;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetWindowLongW,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, SetForegroundWindow, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

use crate::frame::{Frame, MAX_QUEUED_FRAMES};
use crate::host::{
    CapturePermissionState, ControlMode, ControlModeReply, DisplayDescriptor, DriverHostKind,
    EncoderBackend, Host, HostConfig, HostError, HostPlatform, OpenedStream, QualityUpdate,
    StreamConfig, StreamMeta, WindowBounds, WindowCapabilities, WindowId, WindowInfo,
    WindowInputEvent, WindowInputReply, WindowResizeResult, check_input_allowed,
};
use crate::restore::{RestoreJournal, SavedWindowFrame};
use crate::windows::capture::{CaptureSharedState, WgcCaptureHandle};
use crate::windows::encoder::D3d11Context;
use crate::windows::input::{
    FocusGuard, classify_background_input, dispatch_display_input, dispatch_input,
};
use crate::windows::resize::{
    RectI32, ensure_per_monitor_dpi_v2, get_window_logical_bounds, get_window_save_physical_rect,
    move_window_visible_px, resize_window_dwm, restore_saved_frame, unminimize_no_activate,
    window_monitor_id,
};
use crate::windows::vdisplay::{ActiveVdd, activate_vdd, reset_vdd};

/// Windows Mandatory Integrity Level RID for Medium IL (`SECURITY_MANDATORY_MEDIUM_RID`).
pub const SECURITY_MANDATORY_MEDIUM_RID: u32 = 0x2000;
/// Windows Mandatory Integrity Level RID for High / Administrator IL (`SECURITY_MANDATORY_HIGH_RID`).
pub const SECURITY_MANDATORY_HIGH_RID: u32 = 0x3000;

/// Channel capacity for frames emitted from the WGC worker into `WindowHub`.
const STREAM_CHANNEL_CAPACITY: usize = MAX_QUEUED_FRAMES * 4;

// Local FFI binding for `kernel32.dll!ProcessIdToSessionId` (`Win32_System_RemoteDesktop`
// is not enabled in Wave 0 `crates/winstream/Cargo.toml`).
#[link(name = "kernel32")]
unsafe extern "system" {
    fn ProcessIdToSessionId(dwprocessid: u32, psessionid: *mut u32) -> i32;
}

/// Validate that the Windows session ID is interactive (non-zero).
///
/// Session 0 is the non-interactive Windows Services session, which has no DWM compositor,
/// WGC capture, user HWNDs, or `SendInput` (§2.2, §5).
pub fn check_session_id(session_id: u32) -> Result<(), HostError> {
    if session_id == 0 {
        return Err(HostError::UnsupportedPlatform(
            "cannot run live window streaming in Windows Session 0 (service session has no DWM/WGC desktop); run t.exe in an interactive user logon session (Session 1+) via Task Scheduler".to_owned(),
        ));
    }
    Ok(())
}

/// Query the current process's Windows Terminal Services session ID.
pub fn current_session_id() -> Result<u32, HostError> {
    let mut sid: u32 = 0;
    // SAFETY: `GetCurrentProcessId` + `ProcessIdToSessionId` write into valid out-pointer `sid`.
    let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut sid) };
    if ok == 0 {
        return Err(HostError::Other(
            "ProcessIdToSessionId(GetCurrentProcessId()) failed".to_owned(),
        ));
    }
    Ok(sid)
}

/// Refuse targeting windows owned by the host process itself (§1, §3.1, security #3.1).
pub fn check_not_self_pid(target_pid: u32, self_pid: u32) -> Result<(), HostError> {
    if target_pid == self_pid {
        return Err(HostError::PermissionDenied(
            "refused: cannot open or control theuth's own window".to_owned(),
        ));
    }
    Ok(())
}

/// Compare host and target Windows Mandatory Integrity Levels for UIPI enforcement (§2.0, §5, §7).
pub fn check_uipi_levels(host_il: u32, target_il: u32) -> Result<(), HostError> {
    if target_il > host_il {
        return Err(HostError::PermissionDenied(format!(
            "UIPI blocked: target window runs at higher integrity level (0x{target_il:04x}) than host (0x{host_il:04x}); Medium-IL hosts cannot capture or inject input into elevated (Administrator) windows"
        )));
    }
    Ok(())
}

fn query_token_integrity_level(token: HANDLE) -> Result<u32, HostError> {
    let mut needed: u32 = 0;
    // SAFETY: First call queries required buffer size for `TokenIntegrityLevel`.
    let _ = unsafe { GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed) };
    if needed == 0 {
        return Err(HostError::Other(
            "GetTokenInformation(TokenIntegrityLevel) returned 0 length".to_owned(),
        ));
    }

    let mut buf = vec![0u8; needed as usize];
    // SAFETY: Reading `TOKEN_MANDATORY_LABEL` into properly sized buffer.
    unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }
    .map_err(|e| {
        HostError::Other(format!(
            "GetTokenInformation(TokenIntegrityLevel) failed: {e}"
        ))
    })?;

    if buf.len() < size_of::<TOKEN_MANDATORY_LABEL>() {
        return Err(HostError::Other(
            "TokenIntegrityLevel buffer smaller than TOKEN_MANDATORY_LABEL".to_owned(),
        ));
    }

    // SAFETY: `buf` contains a valid `TOKEN_MANDATORY_LABEL` written by Win32.
    let label = unsafe { &*(buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()) };
    let sid = label.Label.Sid;
    if sid.is_invalid() {
        return Err(HostError::Other("invalid integrity SID".to_owned()));
    }
    // SAFETY: Reading sub-authority count and final RID from the valid integrity SID.
    unsafe {
        let count_ptr = GetSidSubAuthorityCount(sid);
        if count_ptr.is_null() || *count_ptr == 0 {
            return Err(HostError::Other("empty integrity SID".to_owned()));
        }
        let rid_ptr = GetSidSubAuthority(sid, u32::from(*count_ptr - 1));
        if rid_ptr.is_null() {
            return Err(HostError::Other("null integrity RID pointer".to_owned()));
        }
        Ok(*rid_ptr)
    }
}

fn process_integrity_level(process: HANDLE) -> Result<u32, HostError> {
    let mut token = HANDLE::default();
    // SAFETY: Opening process token with `TOKEN_QUERY` read-only permission.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }
        .map_err(|e| HostError::PermissionDenied(format!("OpenProcessToken failed: {e}")))?;
    let res = query_token_integrity_level(token);
    // SAFETY: Always closing token handle.
    unsafe {
        let _ = CloseHandle(token);
    }
    res
}

/// Preflight check verifying the current host process is permitted by UIPI to interact with `hwnd`.
pub fn check_uipi_access(hwnd: HWND) -> Result<u32, HostError> {
    let mut target_pid: u32 = 0;
    // SAFETY: Reading owning process ID of `hwnd`.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut target_pid));
    }
    if target_pid == 0 {
        return Err(HostError::WindowNotFound(format!(
            "hwnd-{:x} has no owning process",
            hwnd.0 as usize
        )));
    }
    check_not_self_pid(target_pid, std::process::id())?;

    // SAFETY: Querying own process integrity level.
    let self_il = process_integrity_level(unsafe { GetCurrentProcess() })
        .unwrap_or(SECURITY_MANDATORY_MEDIUM_RID);

    // SAFETY: Opening target process with minimal `PROCESS_QUERY_LIMITED_INFORMATION`.
    let target_proc = match unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, target_pid)
    } {
        Ok(h) => h,
        Err(err) => {
            if err.code() == ERROR_ACCESS_DENIED.to_hresult() {
                return Err(HostError::PermissionDenied(
                    "UIPI blocked: cannot inspect elevated (Administrator) target process; Medium-IL hosts cannot capture or inject input into High-IL windows".to_owned(),
                ));
            }
            return Err(HostError::PermissionDenied(format!(
                "UIPI preflight OpenProcess(pid={target_pid}) failed: {err}"
            )));
        }
    };

    let target_il_res = process_integrity_level(target_proc);
    // SAFETY: Always closing target process handle.
    unsafe {
        let _ = CloseHandle(target_proc);
    }

    let target_il = match target_il_res {
        Ok(il) => il,
        Err(_) => {
            return Err(HostError::PermissionDenied(
                "UIPI blocked: target process token is inaccessible (likely elevated Administrator or protected process)".to_owned(),
            ));
        }
    };

    check_uipi_levels(self_il, target_il)?;
    Ok(target_pid)
}

fn hwnd_from_window_id(window_id: &WindowId) -> Result<HWND, HostError> {
    match window_id {
        WindowId::Windows(raw) if *raw != 0 => Ok(HWND(*raw as usize as *mut core::ffi::c_void)),
        WindowId::Windows(_) => Err(HostError::WindowNotFound(
            "null Windows HWND (hwnd-0)".to_owned(),
        )),
        other => Err(HostError::WindowNotFound(format!(
            "expected Windows 'hwnd-<hex>' window_id, got {other}"
        ))),
    }
}

fn read_window_title(hwnd: HWND) -> String {
    // SAFETY: Querying UTF-16 window title into local buffer.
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

fn read_window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: Reading UTF-16 Win32 window class name.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

fn read_process_name(pid: u32) -> String {
    // SAFETY: Opening process with read-only limited query access to read its executable basename.
    let Ok(proc_handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return format!("pid-{pid}");
    };
    let mut buf = [0u16; 1024];
    let mut size = buf.len() as u32;
    let res = unsafe {
        QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
    };
    // SAFETY: Closing process handle.
    unsafe {
        let _ = CloseHandle(proc_handle);
    }
    if res.is_err() || size == 0 {
        return format!("pid-{pid}");
    }
    let full = String::from_utf16_lossy(&buf[..size as usize]);
    Path::new(&full)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(ToOwned::to_owned)
        .unwrap_or(full)
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    // SAFETY: Querying `DWMWA_CLOAKED` into valid `u32` buffer.
    let res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    res.is_ok() && cloaked != 0
}

fn is_shell_chrome_class(class_name: &str) -> bool {
    matches!(
        class_name,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
            | "EdgeUiInputTopWndClass"
            | "DummyDWMListenerWindow"
    )
}

struct ActiveStream {
    raw_hwnd: u64,
    is_display: bool,
    display_key: Option<String>,
    background_input: bool,
    capture: WgcCaptureHandle,
}

#[derive(Clone, Debug)]
pub(crate) struct WinMonitorInfo {
    pub(crate) hmonitor: HMONITOR,
    pub(crate) rect_px: RectI32,
    pub(crate) descriptor: DisplayDescriptor,
}

pub(crate) fn windows_machine_name() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub(crate) fn locked_placeholder_monitor() -> WinMonitorInfo {
    WinMonitorInfo {
        hmonitor: HMONITOR(std::ptr::null_mut()),
        rect_px: RectI32 {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 720,
        },
        descriptor: DisplayDescriptor {
            id: "display-1".to_owned(),
            index: 1,
            native_id: 0,
            name: "Primary Display".to_owned(),
            main: true,
            x: 0.0,
            y: 0.0,
            width: 1280.0,
            height: 720.0,
            scale: 1.0,
        },
    }
}

pub(crate) fn enumerate_win_monitors() -> Vec<WinMonitorInfo> {
    unsafe extern "system" fn mon_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _lprect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        // SAFETY: `lparam` points to stack-owned `Vec<WinMonitorInfo>`.
        let out = unsafe { &mut *(lparam.0 as *mut Vec<WinMonitorInfo>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: `info` has valid `cbSize`.
        let ok = unsafe { GetMonitorInfoW(hmon, (&raw mut info.monitorInfo)).as_bool() };
        if !ok {
            return BOOL(1);
        }
        let r = info.monitorInfo.rcMonitor;
        let main = (info.monitorInfo.dwFlags & 1) != 0; // MONITORINFOF_PRIMARY
        let mut dpi_x: u32 = 96;
        let mut dpi_y: u32 = 96;
        // SAFETY: Reading effective DPI for valid `HMONITOR`.
        let scale = if unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
            .is_ok()
            && dpi_x >= 48
        {
            (dpi_x as f32 / 96.0).max(1.0)
        } else {
            1.0
        };
        let w_px = (r.right - r.left).max(1);
        let h_px = (r.bottom - r.top).max(1);
        let dev_len = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let dev_name = String::from_utf16_lossy(&info.szDevice[..dev_len]);
        let name = if dev_name.is_empty() {
            String::new()
        } else {
            dev_name
        };
        out.push(WinMonitorInfo {
            hmonitor: hmon,
            rect_px: RectI32 {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            },
            descriptor: DisplayDescriptor {
                id: String::new(),
                index: 0,
                native_id: hmon.0 as usize as u64,
                name,
                main,
                x: f64::from(r.left) / f64::from(scale),
                y: f64::from(r.top) / f64::from(scale),
                width: f64::from(w_px) / f64::from(scale),
                height: f64::from(h_px) / f64::from(scale),
                scale,
            },
        });
        BOOL(1)
    }

    let mut monitors: Vec<WinMonitorInfo> = Vec::new();
    // SAFETY: Invoking `EnumDisplayMonitors` with valid stack pointer `monitors`.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(mon_proc),
            LPARAM((&raw mut monitors) as isize),
        );
    }
    monitors.sort_by(|a, b| {
        (!a.descriptor.main)
            .cmp(&(!b.descriptor.main))
            .then_with(|| a.rect_px.left.cmp(&b.rect_px.left))
            .then_with(|| a.rect_px.top.cmp(&b.rect_px.top))
    });
    for (idx, m) in monitors.iter_mut().enumerate() {
        let one_based = idx as u32 + 1;
        m.descriptor.index = one_based;
        m.descriptor.id = format!("display-{one_based}");
        if m.descriptor.name.is_empty() {
            m.descriptor.name = if m.descriptor.main {
                "Primary Display".to_owned()
            } else {
                format!("Display {one_based}")
            };
        }
    }
    monitors
}

pub(crate) fn resolve_win_monitor(key: &str) -> Result<WinMonitorInfo, HostError> {
    let monitors = enumerate_win_monitors();
    if monitors.is_empty() {
        return Err(HostError::Unavailable(
            "no active monitors attached on this Windows host".to_owned(),
        ));
    }
    if key.eq_ignore_ascii_case("main")
        || key.eq_ignore_ascii_case("primary")
        || key.eq_ignore_ascii_case("pick")
    {
        return Ok(monitors
            .iter()
            .find(|m| m.descriptor.main)
            .cloned()
            .unwrap_or_else(|| monitors[0].clone()));
    }
    if let Ok(index) = key.parse::<u32>()
        && let Some(m) = monitors.iter().find(|m| m.descriptor.index == index)
    {
        return Ok(m.clone());
    }
    if let Ok(native) = key.parse::<u64>()
        && let Some(m) = monitors.iter().find(|m| m.descriptor.native_id == native)
    {
        return Ok(m.clone());
    }
    if let Some(m) = monitors.iter().find(|m| {
        m.descriptor.id.eq_ignore_ascii_case(key) || m.descriptor.name.eq_ignore_ascii_case(key)
    }) {
        return Ok(m.clone());
    }
    Err(HostError::WindowNotFound(format!(
        "display `display-{key}` not found ({} monitor(s) attached)",
        monitors.len()
    )))
}

struct HostInner {
    d3d: Option<D3d11Context>,
    vdd: Option<ActiveVdd>,
    focus_guard: Option<FocusGuard>,
    /// Original pre-stream [`SavedWindowFrame`] keyed by `raw_hwnd` so opening a second stream
    /// on an already-parked window never overwrites its original geometry with VDD coordinates
    /// (hosts #15).
    saved_frames: HashMap<u64, SavedWindowFrame>,
    streams: HashMap<String, ActiveStream>,
}

/// Reuse the first [`SavedWindowFrame`] recorded for `raw_hwnd` while any stream is active,
/// returning `(effective_saved, inserted_new)` (hosts #15).
fn get_or_record_saved_frame(
    saved_frames: &mut HashMap<u64, SavedWindowFrame>,
    raw_hwnd: u64,
    candidate: SavedWindowFrame,
) -> (SavedWindowFrame, bool) {
    if let Some(existing) = saved_frames.get(&raw_hwnd) {
        (existing.clone(), false)
    } else {
        saved_frames.insert(raw_hwnd, candidate.clone());
        (candidate, true)
    }
}

/// Resolve whether a stream is `degraded_inplace` given optional existing stream state,
/// optional active VDD, and whether moving the window onto VDD succeeded (hosts #15).
const fn resolve_degraded_inplace(
    existing_stream_degraded: Option<bool>,
    has_vdd: bool,
    vdd_move_succeeded: bool,
) -> bool {
    match existing_stream_degraded {
        Some(prev) => prev,
        None => !has_vdd || !vdd_move_succeeded,
    }
}

/// Windows 10/11 [`Host`] driver (`t.exe` in-process `LocalHost` primary in interactive Session 1+).
pub struct WindowsHost {
    config: HostConfig,
    journal: RestoreJournal,
    next_stream_seq: AtomicU64,
    inner: Arc<Mutex<HostInner>>,
}

impl WindowsHost {
    /// Construct the Windows 10/11 window host driver.
    ///
    /// Refuses Windows Session 0 immediately (§2.2, §5) and enables Per-Monitor V2 DPI awareness.
    pub fn new(config: HostConfig) -> Result<Self, HostError> {
        let session_id = current_session_id()?;
        check_session_id(session_id)?;
        ensure_per_monitor_dpi_v2();

        let journal = RestoreJournal::new(&config.data_dir);
        Ok(Self {
            config,
            journal,
            next_stream_seq: AtomicU64::new(1),
            inner: Arc::new(Mutex::new(HostInner {
                d3d: None,
                vdd: None,
                focus_guard: None,
                saved_frames: HashMap::new(),
                streams: HashMap::new(),
            })),
        })
    }

    fn allocate_stream_id(&self) -> String {
        let seq = self.next_stream_seq.fetch_add(1, Ordering::Relaxed);
        let mut rnd = [0u8; 4];
        rand::fill(&mut rnd);
        format!("win-{seq}-{}", hex::encode(rnd))
    }

    fn ensure_d3d_locked(inner: &mut HostInner) -> Result<D3d11Context, HostError> {
        if let Some(ref d3d) = inner.d3d {
            return Ok(d3d.clone());
        }
        let d3d = D3d11Context::new()?;
        inner.d3d = Some(d3d.clone());
        Ok(d3d)
    }

    fn build_capabilities(
        background_input: bool,
        degraded_inplace: bool,
        encoder: EncoderBackend,
    ) -> WindowCapabilities {
        WindowCapabilities {
            background_input,
            resize: true,
            virtual_display: !degraded_inplace,
            take_control: true,
            encoder,
            platform: HostPlatform::Windows,
        }
    }

    fn restore_if_matching_pid(entry: &SavedWindowFrame) {
        if entry.native_wid == 0 {
            return;
        }
        let hwnd = HWND(entry.native_wid as usize as *mut core::ffi::c_void);
        // SAFETY: Validating HWND liveness and PID match against HWND handle recycling (§2.1, §2.3).
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool() {
                return;
            }
            let mut cur_pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut cur_pid));
            if cur_pid != entry.pid {
                debug!(
                    hwnd = format_args!("hwnd-{:x}", entry.native_wid),
                    expected_pid = entry.pid,
                    actual_pid = cur_pid,
                    "skipping window restore because HWND was recycled by a different PID"
                );
                return;
            }
        }
        if let Err(err) = restore_saved_frame(hwnd, entry) {
            warn!(
                hwnd = format_args!("hwnd-{:x}", entry.native_wid),
                %err,
                "failed to restore saved Windows window frame"
            );
        }
    }
}

#[async_trait]
impl Host for WindowsHost {
    fn driver_host(&self) -> DriverHostKind {
        DriverHostKind::Engine
    }

    fn platform(&self) -> HostPlatform {
        HostPlatform::Windows
    }

    async fn list_windows(&self, app_filter: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
        let filter_lower = app_filter.map(|s| s.trim().to_ascii_lowercase());

        struct EnumCtx {
            self_pid: u32,
            fg_hwnd: HWND,
            filter: Option<String>,
            out: Vec<WindowInfo>,
        }

        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            // SAFETY: `lparam` points to stack-owned `EnumCtx`.
            let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };

            // SAFETY: Filtering non-visible, cloaked, tool, and own-process windows.
            if unsafe { !IsWindowVisible(hwnd).as_bool() } {
                return BOOL(1);
            }
            if is_window_cloaked(hwnd) {
                return BOOL(1);
            }

            let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
            let is_tool = (ex_style & WS_EX_TOOLWINDOW.0) != 0;
            let is_app = (ex_style & WS_EX_APPWINDOW.0) != 0;
            if is_tool && !is_app {
                return BOOL(1);
            }

            let title = read_window_title(hwnd);
            if title.is_empty() {
                return BOOL(1);
            }

            let class_name = read_window_class(hwnd);
            if is_shell_chrome_class(&class_name) {
                return BOOL(1);
            }

            let mut pid: u32 = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
            }
            if pid == 0 || pid == ctx.self_pid {
                return BOOL(1);
            }

            let minimized = unsafe { IsIconic(hwnd).as_bool() };
            let (bounds, scale) = match get_window_logical_bounds(hwnd) {
                Ok((b, s)) if minimized || (b.width >= 16.0 && b.height >= 16.0) => (Some(b), s),
                Ok(_) => return BOOL(1),
                Err(_) if minimized => (None, 1.0),
                Err(_) => return BOOL(1),
            };

            let app = read_process_name(pid);
            if let Some(ref flt) = ctx.filter
                && !flt.is_empty()
                && !app.to_ascii_lowercase().contains(flt)
                && !title.to_ascii_lowercase().contains(flt)
            {
                return BOOL(1);
            }

            ctx.out.push(WindowInfo {
                window_id: WindowId::Windows(hwnd.0 as usize as u64),
                title,
                app,
                pid,
                bounds,
                focused: hwnd == ctx.fg_hwnd,
                minimized,
                app_id: if class_name.is_empty() {
                    None
                } else {
                    Some(class_name)
                },
                display_id: Some(window_monitor_id(hwnd)),
                scale,
            });
            BOOL(1)
        }

        let mut ctx = EnumCtx {
            self_pid: std::process::id(),
            fg_hwnd: unsafe { GetForegroundWindow() },
            filter: filter_lower,
            out: Vec::new(),
        };

        // SAFETY: Invoking `EnumWindows` with valid callback and stack pointer.
        unsafe {
            let _ = EnumWindows(Some(enum_proc), LPARAM((&raw mut ctx) as isize));
        }

        Ok(ctx.out)
    }

    async fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, HostError> {
        let mut displays: Vec<DisplayDescriptor> = enumerate_win_monitors()
            .into_iter()
            .map(|m| m.descriptor)
            .collect();
        if displays.is_empty() && capture::is_session_locked_now() {
            // While the workstation is locked on some lid-closed/headless setups, Win32 may
            // temporarily report zero active monitors until unlock. Expose a primary placeholder
            // so clients can open the stream directly into the locked state and auto-resume.
            displays.push(locked_placeholder_monitor().descriptor);
        }
        Ok(displays)
    }

    async fn capture_permission(&self, _prompt: bool) -> Result<CapturePermissionState, HostError> {
        match current_session_id().and_then(check_session_id) {
            Ok(()) => Ok(CapturePermissionState {
                capture_granted: true,
                input_granted: true,
                reason: None,
            }),
            Err(e) => Ok(CapturePermissionState {
                capture_granted: false,
                input_granted: false,
                reason: Some(e.to_string()),
            }),
        }
    }

    async fn open_stream(
        &self,
        window_id: &WindowId,
        config: StreamConfig,
    ) -> Result<OpenedStream, HostError> {
        if let WindowId::Display(key) = window_id {
            let mon = match resolve_win_monitor(key) {
                Ok(m) => m,
                Err(_) if capture::is_session_locked_now() => locked_placeholder_monitor(),
                Err(e) => return Err(e),
            };
            let d3d = {
                let mut inner = self
                    .inner
                    .lock()
                    .map_err(|_| HostError::Other("WindowsHost mutex poisoned".to_owned()))?;
                Self::ensure_d3d_locked(&mut inner)?
            };
            let bounds = WindowBounds {
                x: mon.descriptor.x,
                y: mon.descriptor.y,
                width: mon.descriptor.width,
                height: mon.descriptor.height,
            };
            let shared = Arc::new(CaptureSharedState::new(false, false, ControlMode::Hid));
            let (tx, rx) = mpsc::channel::<Frame>(STREAM_CHANNEL_CAPACITY);
            let (capture, init_info) = WgcCaptureHandle::start_monitor(
                key.clone(),
                mon.hmonitor,
                mon.descriptor.name.clone(),
                bounds,
                mon.descriptor.scale,
                d3d,
                config,
                Arc::clone(&shared),
                tx,
            )?;
            let capabilities = WindowCapabilities {
                background_input: false,
                resize: false,
                virtual_display: false,
                take_control: true,
                encoder: init_info.encoder,
                platform: HostPlatform::Windows,
            };
            let stream_id = self.allocate_stream_id();
            {
                let mut inner = self
                    .inner
                    .lock()
                    .map_err(|_| HostError::Other("WindowsHost mutex poisoned".to_owned()))?;
                inner.streams.insert(
                    stream_id.clone(),
                    ActiveStream {
                        raw_hwnd: mon.descriptor.native_id,
                        is_display: true,
                        display_key: Some(key.clone()),
                        background_input: false,
                        capture,
                    },
                );
            }
            let meta = StreamMeta {
                stream_id,
                window_id: WindowId::Display(mon.descriptor.index.to_string()),
                codec: init_info.codec,
                width_px: init_info.width_px,
                height_px: init_info.height_px,
                logical_w: init_info.logical_w,
                logical_h: init_info.logical_h,
                scale: init_info.scale,
                title: mon.descriptor.name,
                app: "Desktop".to_owned(),
                control_mode: ControlMode::Hid,
                degraded_inplace: false,
                capabilities,
            };
            return Ok(OpenedStream { meta, frames: rx });
        }
        let hwnd = hwnd_from_window_id(window_id)?;
        // SAFETY: Validating target HWND exists before preflight and capture.
        if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            return Err(HostError::WindowNotFound(format!("{window_id}")));
        }

        let target_pid = check_uipi_access(hwnd)?;
        // Defense-in-depth: never open a stream targeting the host's own process (security #3.1).
        check_not_self_pid(target_pid, std::process::id())?;
        let raw_hwnd = hwnd.0 as usize as u64;
        let title = read_window_title(hwnd);
        let class_name = read_window_class(hwnd);
        let app = read_process_name(target_pid);
        let background_input = classify_background_input(&class_name, &app);

        // Record original physical screen pixels BEFORE un-minimizing or moving (§2.3, hosts #15).
        // When iconic, read `GetWindowPlacement::rcNormalPosition` instead of Windows' minimized
        // `(-32000, -32000)` sentinel rect.
        let was_minimized = unsafe { IsIconic(hwnd).as_bool() };
        let orig_rect = get_window_save_physical_rect(hwnd, was_minimized).unwrap_or(RectI32 {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        });
        let orig_display_id = window_monitor_id(hwnd);

        // Lock host state for D3D11, optional VDD activation, and per-HWND saved-frame reuse.
        let (d3d, vdd_active, saved, is_first_for_hwnd, existing_stream_degraded) = {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| HostError::Other("WindowsHost mutex poisoned".to_owned()))?;
            let d3d = Self::ensure_d3d_locked(&mut inner)?;

            let vdd_opt = if self.config.windows_vdd_auto {
                if let Some(existing) = inner.vdd {
                    Some(existing)
                } else {
                    let activated = activate_vdd().unwrap_or(None);
                    inner.vdd = activated;
                    activated
                }
            } else {
                None
            };

            let candidate_saved = SavedWindowFrame {
                native_wid: raw_hwnd,
                pid: target_pid,
                x: f64::from(orig_rect.left),
                y: f64::from(orig_rect.top),
                width: f64::from(orig_rect.width()),
                height: f64::from(orig_rect.height()),
                display_id: orig_display_id,
                was_minimized,
                vdd_activated: vdd_opt.is_some(),
            };
            let (saved, is_first) =
                get_or_record_saved_frame(&mut inner.saved_frames, raw_hwnd, candidate_saved);
            let existing_degraded = inner
                .streams
                .values()
                .find(|s| s.raw_hwnd == raw_hwnd)
                .map(|s| s.capture.shared.degraded_inplace());
            (d3d, vdd_opt, saved, is_first, existing_degraded)
        };

        if is_first_for_hwnd {
            // Atomically persist crash-recovery journal BEFORE modifying window state.
            if let Err(err) = self.journal.upsert(saved.clone()) {
                warn!(%err, "failed to persist window-pane-restore.json");
            }

            // Un-minimize without stealing focus so WGC can capture live frames.
            if was_minimized {
                let _ = unminimize_no_activate(hwnd);
            }
        }

        // Park window onto the already-installed diagonal VDD monitor when active and not already
        // managed by an existing stream; fall back to `degraded_inplace = true` if move fails (hosts #15).
        let vdd_move_succeeded = if existing_stream_degraded.is_some() {
            true
        } else if let Some(vmon) = vdd_active {
            match move_window_visible_px(hwnd, vmon.rect.left, vmon.rect.top, None) {
                Ok(()) => true,
                Err(err) => {
                    warn!(%err, "failed to move window onto VDD monitor; continuing in-place");
                    false
                }
            }
        } else {
            false
        };
        let degraded_inplace = resolve_degraded_inplace(
            existing_stream_degraded,
            vdd_active.is_some(),
            vdd_move_succeeded,
        );

        let initial_mode = if background_input {
            ControlMode::Pid
        } else {
            ControlMode::Hid
        };
        let shared = Arc::new(CaptureSharedState::new(
            background_input,
            degraded_inplace,
            initial_mode,
        ));
        let (tx, rx) = mpsc::channel::<Frame>(STREAM_CHANNEL_CAPACITY);

        let (capture, init_info) =
            match WgcCaptureHandle::start(hwnd, d3d, config, Arc::clone(&shared), tx) {
                Ok(pair) => pair,
                Err(err) => {
                    // Roll back saved frame, window position/minimized state, journal entry, and
                    // VDD (when no active streams remain) on capture start failure (security #9, hosts #15).
                    let (rollback_saved, should_reset_vdd) = match self.inner.lock() {
                        Ok(mut inner) => {
                            let still_has_hwnd =
                                inner.streams.values().any(|s| s.raw_hwnd == raw_hwnd);
                            let removed_saved = if !still_has_hwnd {
                                inner.saved_frames.remove(&raw_hwnd)
                            } else {
                                None
                            };
                            let reset_vdd_now =
                                inner.streams.is_empty() && inner.vdd.take().is_some();
                            (removed_saved, reset_vdd_now)
                        }
                        Err(_) => (if is_first_for_hwnd { Some(saved) } else { None }, false),
                    };
                    if let Some(to_restore) = rollback_saved {
                        Self::restore_if_matching_pid(&to_restore);
                        let _ = self.journal.remove(to_restore.native_wid, to_restore.pid);
                    }
                    if should_reset_vdd && let Err(vdd_err) = reset_vdd() {
                        warn!(%vdd_err, "failed to reset Windows VDD after capture start failure");
                    }
                    return Err(err);
                }
            };

        let capabilities =
            Self::build_capabilities(background_input, degraded_inplace, init_info.encoder);
        let control_mode = capabilities.default_control_mode();
        shared.set_control_mode(control_mode);

        let stream_id = self.allocate_stream_id();
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| HostError::Other("WindowsHost mutex poisoned".to_owned()))?;
            if degraded_inplace && inner.focus_guard.is_none() {
                inner.focus_guard = Some(FocusGuard::start(None));
            }
            inner.streams.insert(
                stream_id.clone(),
                ActiveStream {
                    raw_hwnd,
                    is_display: false,
                    display_key: None,
                    background_input,
                    capture,
                },
            );
        }

        let meta = StreamMeta {
            stream_id,
            window_id: window_id.clone(),
            codec: init_info.codec,
            width_px: init_info.width_px,
            height_px: init_info.height_px,
            logical_w: init_info.logical_w,
            logical_h: init_info.logical_h,
            scale: init_info.scale,
            title,
            app,
            control_mode,
            degraded_inplace,
            capabilities,
        };

        info!(
            stream_id = %meta.stream_id,
            window_id = %meta.window_id,
            codec = ?meta.codec,
            encoder = ?meta.capabilities.encoder,
            background_input = meta.capabilities.background_input,
            virtual_display = meta.capabilities.virtual_display,
            "opened Windows live window stream"
        );

        Ok(OpenedStream { meta, frames: rx })
    }

    async fn close_stream(&self, stream_id: &str) -> Result<(), HostError> {
        let (removed, saved_to_restore, remaining_streams, should_reset_vdd) = {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| HostError::Other("WindowsHost mutex poisoned".to_owned()))?;
            let Some(stream) = inner.streams.remove(stream_id) else {
                return Err(HostError::StreamNotFound(stream_id.to_owned()));
            };
            let still_has_hwnd = inner
                .streams
                .values()
                .any(|s| s.raw_hwnd == stream.raw_hwnd);
            let saved_to_restore = if !stream.is_display && !still_has_hwnd {
                inner.saved_frames.remove(&stream.raw_hwnd)
            } else {
                None
            };
            let remaining = inner.streams.len();
            let reset_vdd_now = remaining == 0 && inner.vdd.take().is_some();
            if remaining == 0 {
                inner.focus_guard = None;
            }
            (stream, saved_to_restore, remaining, reset_vdd_now)
        };

        let mut removed = removed;
        removed.capture.stop();

        if let Some(saved) = saved_to_restore {
            Self::restore_if_matching_pid(&saved);
            let _ = self.journal.remove(saved.native_wid, saved.pid);
        }

        if should_reset_vdd && let Err(err) = reset_vdd() {
            warn!(%err, "failed to reset Windows VDD on last stream close");
        }
        if remaining_streams == 0 {
            let _ = self.journal.clear();
        }
        Ok(())
    }

    async fn send_input(
        &self,
        window_id: &WindowId,
        event: WindowInputEvent,
    ) -> Result<WindowInputReply, HostError> {
        check_input_allowed(&event, HostPlatform::Windows)?;
        if let WindowId::Display(key) = window_id {
            if capture::is_session_locked_now() {
                return Err(HostError::Unavailable(
                    "Windows session is locked; unlock the workstation before sending input"
                        .to_owned(),
                ));
            }
            let mon = resolve_win_monitor(key)?;
            return dispatch_display_input(
                mon.rect_px.left,
                mon.rect_px.top,
                mon.descriptor.scale,
                event,
            );
        }
        let hwnd = hwnd_from_window_id(window_id)?;
        // SAFETY: Validating target HWND exists.
        if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            return Err(HostError::WindowNotFound(format!("{window_id}")));
        }

        // Unconditionally refuse sending input to our own process's windows (security #3.1).
        let mut target_pid: u32 = 0;
        // SAFETY: Reading owning PID of validated HWND.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut target_pid));
        }
        if target_pid == 0 {
            return Err(HostError::WindowNotFound(format!("{window_id}")));
        }
        check_not_self_pid(target_pid, std::process::id())?;

        let raw_hwnd = hwnd.0 as usize as u64;
        let (mode, occluded_by_self, has_active_stream) = {
            let inner = self
                .inner
                .lock()
                .map_err(|_| HostError::Other("WindowsHost mutex poisoned".to_owned()))?;
            let active = inner.streams.values().find(|s| s.raw_hwnd == raw_hwnd);
            match active {
                Some(s) => {
                    let occ = if s.capture.shared.degraded_inplace() {
                        inner
                            .focus_guard
                            .as_ref()
                            .map(|fg| fg.is_occluded_by_self(hwnd))
                    } else {
                        Some(false)
                    };
                    (s.capture.shared.control_mode(), occ, true)
                }
                None => (ControlMode::Hid, None, false),
            }
        };

        if !has_active_stream {
            let _ = check_uipi_access(hwnd)?;
            let class_name = read_window_class(hwnd);
            let app = read_process_name(target_pid);
            let default_mode = if classify_background_input(&class_name, &app) {
                ControlMode::Pid
            } else {
                ControlMode::Hid
            };
            return dispatch_input(hwnd, default_mode, event, None);
        }

        dispatch_input(hwnd, mode, event, occluded_by_self)
    }

    async fn resize_window(
        &self,
        window_id: &WindowId,
        width: f64,
        height: f64,
    ) -> Result<WindowResizeResult, HostError> {
        if let WindowId::Display(key) = window_id {
            let mon = match resolve_win_monitor(key) {
                Ok(m) => m,
                Err(_) if capture::is_session_locked_now() => locked_placeholder_monitor(),
                Err(e) => return Err(e),
            };
            return Ok(WindowResizeResult {
                requested_w: width,
                requested_h: height,
                actual_w: mon.descriptor.width,
                actual_h: mon.descriptor.height,
                clamped: true,
            });
        }
        let hwnd = hwnd_from_window_id(window_id)?;
        let _ = check_uipi_access(hwnd)?;
        let result = resize_window_dwm(hwnd, width, height)?;

        let raw_hwnd = hwnd.0 as usize as u64;
        if let Ok(inner) = self.inner.lock() {
            for s in inner.streams.values().filter(|s| s.raw_hwnd == raw_hwnd) {
                s.capture.shared.notify_resized(result.clamped);
            }
        }
        Ok(result)
    }

    async fn focus_window(&self, window_id: &WindowId, pop_out: bool) -> Result<(), HostError> {
        if window_id.is_display() {
            return Ok(());
        }
        let hwnd = hwnd_from_window_id(window_id)?;
        // SAFETY: Checking window existence before focus/pop-out.
        if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            return Err(HostError::WindowNotFound(format!("{window_id}")));
        }
        let _ = check_uipi_access(hwnd)?;

        let raw_hwnd = hwnd.0 as usize as u64;
        if pop_out {
            let saved_opt = self.inner.lock().ok().and_then(|mut inner| {
                let mut matched = false;
                for s in inner.streams.values().filter(|s| s.raw_hwnd == raw_hwnd) {
                    s.capture.shared.set_degraded_inplace(true);
                    matched = true;
                }
                if matched && inner.focus_guard.is_none() {
                    inner.focus_guard = Some(FocusGuard::start(None));
                }
                inner.saved_frames.get(&raw_hwnd).cloned()
            });
            if let Some(mut saved) = saved_opt {
                saved.was_minimized = false;
                Self::restore_if_matching_pid(&saved);
            }
        }

        let _ = unminimize_no_activate(hwnd);
        // SAFETY: Raising and focusing the validated HWND.
        unsafe {
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
        }

        if let Ok(inner) = self.inner.lock() {
            for s in inner.streams.values().filter(|s| s.raw_hwnd == raw_hwnd) {
                s.capture.shared.notify_geometry();
            }
        }
        Ok(())
    }

    async fn set_control_mode(
        &self,
        window_id: &WindowId,
        mode: ControlMode,
    ) -> Result<ControlModeReply, HostError> {
        if let WindowId::Display(key) = window_id {
            let native_id = resolve_win_monitor(key)
                .ok()
                .map(|m| m.descriptor.native_id);
            let encoder = self
                .inner
                .lock()
                .ok()
                .and_then(|inner| {
                    inner
                        .streams
                        .values()
                        .find(|s| {
                            s.is_display
                                && (s.display_key.as_deref() == Some(key.as_str())
                                    || native_id.is_some_and(|nid| s.raw_hwnd == nid))
                        })
                        .map(|s| s.capture.shared.encoder_backend())
                })
                .unwrap_or(EncoderBackend::Mediafoundation);
            let caps = WindowCapabilities {
                background_input: false,
                resize: false,
                virtual_display: false,
                take_control: true,
                encoder,
                platform: HostPlatform::Windows,
            };
            return Ok(ControlModeReply {
                mode: caps.clamp_control_mode(mode),
                degraded_inplace: false,
                capabilities: caps,
            });
        }
        let hwnd = hwnd_from_window_id(window_id)?;
        let raw_hwnd = hwnd.0 as usize as u64;

        let inner = self
            .inner
            .lock()
            .map_err(|_| HostError::Other("WindowsHost mutex poisoned".to_owned()))?;

        let matching: Vec<&ActiveStream> = inner
            .streams
            .values()
            .filter(|s| s.raw_hwnd == raw_hwnd)
            .collect();

        if let Some(first) = matching.first() {
            let degraded = first.capture.shared.degraded_inplace();
            let encoder = first.capture.shared.encoder_backend();
            let caps = Self::build_capabilities(first.background_input, degraded, encoder);
            let effective = caps.clamp_control_mode(mode);
            for s in matching {
                s.capture.shared.set_control_mode(effective);
            }
            return Ok(ControlModeReply {
                mode: effective,
                degraded_inplace: degraded,
                capabilities: caps,
            });
        }

        // Fallback when called without an active stream for this HWND.
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid != 0 {
            check_not_self_pid(pid, std::process::id())?;
        }
        let class_name = read_window_class(hwnd);
        let app = read_process_name(pid);
        let bg = classify_background_input(&class_name, &app);
        let caps = Self::build_capabilities(bg, true, EncoderBackend::Mediafoundation);
        Ok(ControlModeReply {
            mode: caps.clamp_control_mode(mode),
            degraded_inplace: true,
            capabilities: caps,
        })
    }

    async fn request_idr(&self, window_id: &WindowId) -> Result<(), HostError> {
        if let WindowId::Display(key) = window_id {
            let native_id = resolve_win_monitor(key)
                .ok()
                .map(|m| m.descriptor.native_id);
            if let Ok(inner) = self.inner.lock() {
                for s in inner.streams.values().filter(|s| {
                    s.is_display
                        && (s.display_key.as_deref() == Some(key.as_str())
                            || native_id.is_some_and(|nid| s.raw_hwnd == nid))
                }) {
                    s.capture.shared.request_idr();
                }
            }
            return Ok(());
        }
        let hwnd = hwnd_from_window_id(window_id)?;
        let raw_hwnd = hwnd.0 as usize as u64;
        if let Ok(inner) = self.inner.lock() {
            for s in inner.streams.values().filter(|s| s.raw_hwnd == raw_hwnd) {
                s.capture.shared.request_idr();
            }
        }
        Ok(())
    }

    async fn update_quality(
        &self,
        window_id: &WindowId,
        quality: QualityUpdate,
    ) -> Result<(), HostError> {
        if let WindowId::Display(key) = window_id {
            let native_id = resolve_win_monitor(key)
                .ok()
                .map(|m| m.descriptor.native_id);
            if let Ok(inner) = self.inner.lock() {
                for s in inner.streams.values().filter(|s| {
                    s.is_display
                        && (s.display_key.as_deref() == Some(key.as_str())
                            || native_id.is_some_and(|nid| s.raw_hwnd == nid))
                }) {
                    s.capture.shared.update_quality(quality);
                }
            }
            return Ok(());
        }
        let hwnd = hwnd_from_window_id(window_id)?;
        let raw_hwnd = hwnd.0 as usize as u64;
        if let Ok(inner) = self.inner.lock() {
            for s in inner.streams.values().filter(|s| s.raw_hwnd == raw_hwnd) {
                s.capture.shared.update_quality(quality);
            }
        }
        Ok(())
    }

    async fn restore_orphaned(&self, entries: &[SavedWindowFrame]) -> Result<(), HostError> {
        let mut need_vdd_reset = false;
        for entry in entries {
            if entry.vdd_activated {
                need_vdd_reset = true;
            }
            Self::restore_if_matching_pid(entry);
        }
        if need_vdd_reset && let Err(err) = reset_vdd() {
            warn!(%err, "failed to reset Windows VDD during orphaned restore sweep");
        }
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), HostError> {
        let (streams, saved_frames, should_reset_vdd) = {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| HostError::Other("WindowsHost mutex poisoned".to_owned()))?;
            let streams: Vec<ActiveStream> = inner.streams.drain().map(|(_, v)| v).collect();
            let saved_frames: Vec<SavedWindowFrame> =
                inner.saved_frames.drain().map(|(_, v)| v).collect();
            let reset_vdd_now = inner.vdd.take().is_some();
            inner.focus_guard = None;
            (streams, saved_frames, reset_vdd_now)
        };

        for mut stream in streams {
            stream.capture.stop();
        }
        for saved in saved_frames {
            Self::restore_if_matching_pid(&saved);
        }

        if should_reset_vdd && let Err(err) = reset_vdd() {
            warn!(%err, "failed to reset Windows VDD during shutdown");
        }

        let _ = self.journal.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_zero_is_refused_and_interactive_sessions_allowed() {
        let err = check_session_id(0).unwrap_err();
        assert!(matches!(err, HostError::UnsupportedPlatform(_)));
        assert!(err.to_string().contains("Session 0"));

        assert!(check_session_id(1).is_ok());
        assert!(check_session_id(2).is_ok());
    }

    #[test]
    fn self_pid_is_refused_and_other_pids_allowed() {
        // Regression test for security #3.1: host must refuse its own PID.
        let self_pid = std::process::id();
        let err = check_not_self_pid(self_pid, self_pid).unwrap_err();
        assert!(matches!(err, HostError::PermissionDenied(_)));
        assert!(check_not_self_pid(self_pid.wrapping_add(1), self_pid).is_ok());
    }

    #[test]
    fn check_uipi_access_refuses_own_process_window() {
        // Regression test for security #3.1: `check_uipi_access` must refuse a real HWND owned
        // by the host process itself rather than allowing self-PID.
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;

        // SAFETY: Creating a temporary built-in `"STATIC"` message-only window owned by this test.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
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
        }
        .expect("CreateWindowExW(HWND_MESSAGE) should succeed");

        let res = check_uipi_access(hwnd);
        // SAFETY: Always destroying the temporary window on this thread.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        let err = res.expect_err("check_uipi_access must refuse the host's own PID");
        assert!(matches!(err, HostError::PermissionDenied(_)));
    }

    #[test]
    fn uipi_blocks_higher_integrity_targets_and_allows_equal_or_lower() {
        // Medium -> High (Admin) refused
        let err = check_uipi_levels(SECURITY_MANDATORY_MEDIUM_RID, SECURITY_MANDATORY_HIGH_RID)
            .unwrap_err();
        assert!(matches!(err, HostError::PermissionDenied(_)));
        assert!(err.to_string().contains("UIPI"));

        // Medium -> Medium allowed
        assert!(
            check_uipi_levels(SECURITY_MANDATORY_MEDIUM_RID, SECURITY_MANDATORY_MEDIUM_RID).is_ok()
        );
        // High -> Medium allowed
        assert!(
            check_uipi_levels(SECURITY_MANDATORY_HIGH_RID, SECURITY_MANDATORY_MEDIUM_RID).is_ok()
        );
        // High -> High allowed
        assert!(
            check_uipi_levels(SECURITY_MANDATORY_HIGH_RID, SECURITY_MANDATORY_HIGH_RID).is_ok()
        );
    }

    #[test]
    fn windows_capabilities_clamp_chromium_to_hid_and_allow_win32_pid() {
        let chrome_caps =
            WindowsHost::build_capabilities(false, true, EncoderBackend::Mediafoundation);
        assert_eq!(chrome_caps.platform, HostPlatform::Windows);
        assert_eq!(chrome_caps.default_control_mode(), ControlMode::Hid);
        assert_eq!(
            chrome_caps.clamp_control_mode(ControlMode::Pid),
            ControlMode::Hid
        );
        assert!(!chrome_caps.virtual_display);

        let notepad_caps =
            WindowsHost::build_capabilities(true, false, EncoderBackend::Mediafoundation);
        assert_eq!(notepad_caps.default_control_mode(), ControlMode::Pid);
        assert_eq!(
            notepad_caps.clamp_control_mode(ControlMode::Pid),
            ControlMode::Pid
        );
        assert_eq!(
            notepad_caps.clamp_control_mode(ControlMode::Hid),
            ControlMode::Hid
        );
        assert!(notepad_caps.virtual_display);
    }

    #[test]
    fn saved_frame_registry_reuses_first_frame_per_hwnd() {
        // Regression test for hosts #15: opening a second stream on an already-parked HWND must
        // keep the original pre-VDD coordinates instead of overwriting them with VDD coordinates.
        let mut map = HashMap::new();
        let orig = SavedWindowFrame {
            native_wid: 0x1a04f2,
            pid: 4242,
            x: 100.0,
            y: 200.0,
            width: 1280.0,
            height: 720.0,
            display_id: 1,
            was_minimized: true,
            vdd_activated: true,
        };
        let parked = SavedWindowFrame {
            native_wid: 0x1a04f2,
            pid: 4242,
            x: 2560.0,
            y: 1440.0,
            width: 1280.0,
            height: 720.0,
            display_id: 2,
            was_minimized: false,
            vdd_activated: true,
        };

        let (first, inserted1) = get_or_record_saved_frame(&mut map, 0x1a04f2, orig.clone());
        assert!(inserted1);
        assert_eq!(first, orig);

        let (second, inserted2) = get_or_record_saved_frame(&mut map, 0x1a04f2, parked);
        assert!(!inserted2);
        assert_eq!(second, orig);
        assert_eq!(map.get(&0x1a04f2), Some(&orig));
    }

    #[test]
    fn degraded_inplace_flag_reflects_vdd_move_outcome() {
        // Regression test for hosts #15: if moving onto VDD fails, degraded_inplace must be true.
        assert!(!resolve_degraded_inplace(None, true, true));
        assert!(resolve_degraded_inplace(None, true, false));
        assert!(resolve_degraded_inplace(None, false, false));
        assert!(!resolve_degraded_inplace(Some(false), true, false));
        assert!(resolve_degraded_inplace(Some(true), true, true));
    }

    #[test]
    fn hwnd_window_id_validation() {
        let id = WindowId::Windows(0x1a04f2);
        let hwnd = hwnd_from_window_id(&id).unwrap();
        assert_eq!(hwnd.0 as usize as u64, 0x1a04f2);

        assert!(hwnd_from_window_id(&WindowId::Windows(0)).is_err());
        assert!(hwnd_from_window_id(&WindowId::MacOs(42)).is_err());
    }
}
