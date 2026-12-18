//! Per-Monitor V2 DPI-aware window geometry, DWM invisible-border compensation,
//! and programmatic move/resize/restore on Windows 10/11 (design 240 §2.0, §5).

use std::mem::size_of;
use std::sync::Once;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, GetWindowRect, IsIconic, IsWindow, IsZoomed, SW_MINIMIZE,
    SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SetWindowPos, ShowWindow, WINDOWPLACEMENT,
};

use crate::host::{HostError, WindowBounds, WindowResizeResult};
use crate::restore::SavedWindowFrame;

/// Standard Windows 100% DPI baseline (96 DPI).
pub const BASE_DPI: f32 = 96.0;

/// Tolerance in logical pixels when judging whether a resize was clamped by the OS or app.
const CLAMP_TOLERANCE_LOGICAL_PX: f64 = 2.0;

static DPI_INIT: Once = Once::new();

/// Ensure the process has Per-Monitor V2 DPI awareness (idempotent, best-effort).
///
/// If the host process already set a manifest or earlier DPI context, Windows returns
/// `ERROR_ACCESS_DENIED`, which is intentionally ignored.
pub fn ensure_per_monitor_dpi_v2() {
    DPI_INIT.call_once(|| {
        // SAFETY: Setting process-wide DPI awareness context is thread-safe and idempotent.
        let _ =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    });
}

/// Simple integer rectangle in physical screen pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RectI32 {
    /// Left coordinate in physical pixels.
    pub left: i32,
    /// Top coordinate in physical pixels.
    pub top: i32,
    /// Right coordinate (exclusive) in physical pixels.
    pub right: i32,
    /// Bottom coordinate (exclusive) in physical pixels.
    pub bottom: i32,
}

const fn max_i32(a: i32, b: i32) -> i32 {
    if a > b { a } else { b }
}

impl RectI32 {
    /// Width in physical pixels (clamped to `>= 0`).
    #[must_use]
    pub const fn width(self) -> i32 {
        max_i32(self.right.saturating_sub(self.left), 0)
    }

    /// Height in physical pixels (clamped to `>= 0`).
    #[must_use]
    pub const fn height(self) -> i32 {
        max_i32(self.bottom.saturating_sub(self.top), 0)
    }
}

impl From<RECT> for RectI32 {
    fn from(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

/// Invisible DWM drop-shadow / resize frame insets (`GetWindowRect - DWMWA_EXTENDED_FRAME_BOUNDS`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DwmInsets {
    /// Invisible left border thickness in physical pixels.
    pub left: i32,
    /// Invisible top border thickness in physical pixels.
    pub top: i32,
    /// Invisible right border thickness in physical pixels.
    pub right: i32,
    /// Invisible bottom border thickness in physical pixels.
    pub bottom: i32,
}

/// Compute DWM invisible border insets from `GetWindowRect` and `DWMWA_EXTENDED_FRAME_BOUNDS`.
///
/// Negative values are clamped to `0` so custom non-DWM windows never shrink unexpectedly.
#[must_use]
pub const fn compute_dwm_insets(window_rect: RectI32, extended_bounds: RectI32) -> DwmInsets {
    DwmInsets {
        left: max_i32(extended_bounds.left.saturating_sub(window_rect.left), 0),
        top: max_i32(extended_bounds.top.saturating_sub(window_rect.top), 0),
        right: max_i32(window_rect.right.saturating_sub(extended_bounds.right), 0),
        bottom: max_i32(window_rect.bottom.saturating_sub(extended_bounds.bottom), 0),
    }
}

/// Expand a desired visible physical size by `insets` for passing to `SetWindowPos`.
#[must_use]
pub const fn compensate_size_for_dwm(
    visible_w_px: i32,
    visible_h_px: i32,
    insets: DwmInsets,
) -> (i32, i32) {
    (
        max_i32(visible_w_px, 1)
            .saturating_add(insets.left)
            .saturating_add(insets.right),
        max_i32(visible_h_px, 1)
            .saturating_add(insets.top)
            .saturating_add(insets.bottom),
    )
}

/// Shift a desired visible physical top-left origin by `insets` for passing to `SetWindowPos`.
#[must_use]
pub const fn compensate_pos_for_dwm(
    visible_x_px: i32,
    visible_y_px: i32,
    insets: DwmInsets,
) -> (i32, i32) {
    (
        visible_x_px.saturating_sub(insets.left),
        visible_y_px.saturating_sub(insets.top),
    )
}

/// Determine whether a window resize was clamped relative to the requested logical size.
#[must_use]
pub fn is_resize_clamped(requested_w: f64, requested_h: f64, actual_w: f64, actual_h: f64) -> bool {
    (actual_w - requested_w).abs() > CLAMP_TOLERANCE_LOGICAL_PX
        || (actual_h - requested_h).abs() > CLAMP_TOLERANCE_LOGICAL_PX
}

/// Convert a physical visible rectangle into logical [`WindowBounds`] using `scale`.
#[must_use]
pub fn physical_rect_to_logical(rect: RectI32, scale: f32) -> WindowBounds {
    let s = f64::from(if scale > 0.0 { scale } else { 1.0 });
    WindowBounds {
        x: f64::from(rect.left) / s,
        y: f64::from(rect.top) / s,
        width: f64::from(rect.width()) / s,
        height: f64::from(rect.height()) / s,
    }
}

/// Query the DPI scale factor (`GetDpiForWindow(hwnd) / 96.0`) for `hwnd`.
///
/// Falls back to `1.0` if `GetDpiForWindow` returns `0`.
#[must_use]
pub fn window_dpi_scale(hwnd: HWND) -> f32 {
    // SAFETY: `GetDpiForWindow` tolerates any HWND and returns 0 on failure.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        1.0
    } else {
        (dpi as f32) / BASE_DPI
    }
}

/// Read the raw `GetWindowRect` in physical screen pixels.
pub fn get_window_rect(hwnd: HWND) -> Result<RectI32, HostError> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid out-pointer for `GetWindowRect`.
    unsafe { GetWindowRect(hwnd, &mut rect) }
        .map_err(|e| HostError::Other(format!("GetWindowRect failed: {e}")))?;
    Ok(RectI32::from(rect))
}

/// Read `DWMWA_EXTENDED_FRAME_BOUNDS` in physical screen pixels, falling back to `GetWindowRect`.
pub fn get_extended_frame_bounds(hwnd: HWND) -> Result<RectI32, HostError> {
    let mut rect = RECT::default();
    // SAFETY: Passing properly sized `RECT` buffer to `DwmGetWindowAttribute`.
    let res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if res.is_ok() {
        let r = RectI32::from(rect);
        if r.width() > 0 && r.height() > 0 {
            return Ok(r);
        }
    }
    get_window_rect(hwnd)
}

/// Compute the live DWM invisible frame insets for `hwnd`.
#[must_use]
pub fn get_dwm_insets(hwnd: HWND) -> DwmInsets {
    match (get_window_rect(hwnd), get_extended_frame_bounds(hwnd)) {
        (Ok(win), Ok(ext)) => compute_dwm_insets(win, ext),
        _ => DwmInsets::default(),
    }
}

/// Convert a `WINDOWPLACEMENT::rcNormalPosition` workspace rect into physical screen coordinates
/// given the hosting monitor's full rect and work-area rect (handles top/left taskbars cleanly).
#[must_use]
pub const fn workspace_rect_to_screen(
    normal_rect: RectI32,
    monitor_rect: RectI32,
    work_rect: RectI32,
) -> RectI32 {
    let dx = work_rect.left.saturating_sub(monitor_rect.left);
    let dy = work_rect.top.saturating_sub(monitor_rect.top);
    RectI32 {
        left: normal_rect.left.saturating_add(dx),
        top: normal_rect.top.saturating_add(dy),
        right: normal_rect.right.saturating_add(dx),
        bottom: normal_rect.bottom.saturating_add(dy),
    }
}

/// Extract `(visible_x, visible_y, visible_w, visible_h)` physical screen pixels from a
/// Windows [`SavedWindowFrame`] without multiplying by the current monitor's DPI scale (hosts #15).
#[must_use]
pub fn saved_frame_to_physical_px(entry: &SavedWindowFrame) -> Option<(i32, i32, i32, i32)> {
    if !entry.x.is_finite()
        || !entry.y.is_finite()
        || !entry.width.is_finite()
        || !entry.height.is_finite()
        || entry.width <= 0.0
        || entry.height <= 0.0
    {
        return None;
    }
    Some((
        entry.x.round() as i32,
        entry.y.round() as i32,
        entry.width.round().max(1.0) as i32,
        entry.height.round().max(1.0) as i32,
    ))
}

/// Read `GetWindowPlacement(hwnd).rcNormalPosition` converted to physical screen pixels.
///
/// Used when `IsIconic(hwnd)` is true because `GetWindowRect` and `DWMWA_EXTENDED_FRAME_BOUNDS`
/// return Windows' minimized sentinel rect `(-32000, -32000)` while a window is iconic (hosts #15).
pub fn get_window_normal_physical_rect(hwnd: HWND) -> Result<RectI32, HostError> {
    let mut wp = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: `wp.length` is initialized to `size_of::<WINDOWPLACEMENT>()`.
    unsafe { GetWindowPlacement(hwnd, &mut wp) }
        .map_err(|e| HostError::Other(format!("GetWindowPlacement failed: {e}")))?;

    let ws_rect = RectI32::from(wp.rcNormalPosition);
    if ws_rect.width() <= 0 || ws_rect.height() <= 0 {
        return Err(HostError::Other(
            "GetWindowPlacement returned empty rcNormalPosition".to_owned(),
        ));
    }

    // SAFETY: Querying nearest monitor for `rcNormalPosition` to apply work-area offset.
    let screen_rect = unsafe {
        let hmon = MonitorFromRect(&wp.rcNormalPosition, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            workspace_rect_to_screen(
                ws_rect,
                RectI32::from(mi.rcMonitor),
                RectI32::from(mi.rcWork),
            )
        } else {
            ws_rect
        }
    };
    Ok(screen_rect)
}

/// Capture the physical screen-pixel rectangle to persist in [`SavedWindowFrame`] before
/// un-minimizing or moving `hwnd` onto a virtual display (hosts #15).
pub fn get_window_save_physical_rect(
    hwnd: HWND,
    was_minimized: bool,
) -> Result<RectI32, HostError> {
    if was_minimized {
        get_window_normal_physical_rect(hwnd)
    } else {
        get_extended_frame_bounds(hwnd)
    }
}

/// Read the visible logical bounds and DPI backing scale of `hwnd`.
pub fn get_window_logical_bounds(hwnd: HWND) -> Result<(WindowBounds, f32), HostError> {
    let visible = get_extended_frame_bounds(hwnd)?;
    let scale = window_dpi_scale(hwnd);
    Ok((physical_rect_to_logical(visible, scale), scale))
}

/// Return the monitor handle (`HMONITOR` cast to `u64`) currently hosting `hwnd`.
#[must_use]
pub fn window_monitor_id(hwnd: HWND) -> u64 {
    // SAFETY: `MonitorFromWindow` is safe for any HWND and returns the nearest monitor.
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    hmon.0 as usize as u64
}

/// Return the physical monitor work-area rectangle hosting `hwnd`.
pub fn window_monitor_work_rect(hwnd: HWND) -> Result<RectI32, HostError> {
    // SAFETY: `MonitorFromWindow` + `GetMonitorInfoW` with initialized `cbSize`.
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut info).as_bool() {
            return Err(HostError::Other("GetMonitorInfoW failed".to_owned()));
        }
        Ok(RectI32::from(info.rcWork))
    }
}

/// If `hwnd` is minimized (`IsIconic`), restore it without stealing foreground focus
/// (`ShowWindow(hwnd, SW_SHOWNOACTIVATE)`) and return `true`.
pub fn unminimize_no_activate(hwnd: HWND) -> bool {
    // SAFETY: `IsIconic` and `ShowWindow` are safe Win32 window state queries/updates.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            return true;
        }
    }
    false
}

/// Resize `hwnd` to `(requested_w, requested_h)` logical points with live DWM invisible-border
/// compensation and post-move readback (§2.0, §5).
pub fn resize_window_dwm(
    hwnd: HWND,
    requested_w: f64,
    requested_h: f64,
) -> Result<WindowResizeResult, HostError> {
    // SAFETY: Checking window liveness before manipulating geometry.
    if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return Err(HostError::WindowNotFound(format!(
            "hwnd-{:x} is no longer a valid window",
            hwnd.0 as usize
        )));
    }

    let req_w = requested_w.max(1.0);
    let req_h = requested_h.max(1.0);

    // Un-minimize or un-maximize without stealing foreground focus so SetWindowPos takes effect.
    // SAFETY: `IsIconic`, `IsZoomed`, and `ShowWindow` operate on a validated HWND.
    unsafe {
        if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }

    let scale = window_dpi_scale(hwnd);
    let target_visible_w_px = (req_w * f64::from(scale)).round().clamp(1.0, 16384.0) as i32;
    let target_visible_h_px = (req_h * f64::from(scale)).round().clamp(1.0, 16384.0) as i32;

    let insets = get_dwm_insets(hwnd);
    let (set_w, set_h) = compensate_size_for_dwm(target_visible_w_px, target_visible_h_px, insets);

    // SAFETY: `SetWindowPos` on a validated HWND with `SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE`.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            set_w,
            set_h,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    }
    .map_err(|e| HostError::Other(format!("SetWindowPos resize failed: {e}")))?;

    // Post-move readback in logical points to report exact size and clamping.
    let (actual_bounds, _) = get_window_logical_bounds(hwnd)?;
    let clamped = is_resize_clamped(req_w, req_h, actual_bounds.width, actual_bounds.height);

    Ok(WindowResizeResult {
        requested_w: req_w,
        requested_h: req_h,
        actual_w: actual_bounds.width,
        actual_h: actual_bounds.height,
        clamped,
    })
}

/// Move (and optionally resize) `hwnd` so its visible DWM frame sits at `(visible_x, visible_y)`
/// in physical screen pixels, without activating or changing Z-order.
pub fn move_window_visible_px(
    hwnd: HWND,
    visible_x: i32,
    visible_y: i32,
    visible_size: Option<(i32, i32)>,
) -> Result<(), HostError> {
    // SAFETY: Validating HWND before Win32 calls.
    if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return Err(HostError::WindowNotFound(format!(
            "hwnd-{:x} is no longer a valid window",
            hwnd.0 as usize
        )));
    }

    // SAFETY: Un-maximize without activating so repositioning across monitors succeeds.
    unsafe {
        if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }

    let insets = get_dwm_insets(hwnd);
    let (set_x, set_y) = compensate_pos_for_dwm(visible_x, visible_y, insets);
    let (set_w, set_h, flags) = match visible_size {
        Some((w, h)) => {
            let (cw, ch) = compensate_size_for_dwm(w, h, insets);
            (cw, ch, SWP_NOZORDER | SWP_NOACTIVATE)
        }
        None => (0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE),
    };

    // SAFETY: `SetWindowPos` on a validated HWND.
    unsafe { SetWindowPos(hwnd, None, set_x, set_y, set_w, set_h, flags) }
        .map_err(|e| HostError::Other(format!("SetWindowPos move failed: {e}")))?;

    Ok(())
}

/// Restore a window to its persisted [`SavedWindowFrame`] (physical screen pixels and minimized state).
///
/// The caller MUST already have verified `GetWindowThreadProcessId(hwnd) == entry.pid` to guard
/// against Windows `HWND` handle recycling (§2.1, §2.3).
pub fn restore_saved_frame(hwnd: HWND, entry: &SavedWindowFrame) -> Result<(), HostError> {
    // SAFETY: Validating HWND before Win32 calls.
    if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return Ok(());
    }

    // Windows `SavedWindowFrame` persists physical screen pixels directly so restoring across
    // monitors with different DPI scales (e.g. 1.0x VDD -> 2.0x primary) never rescales the
    // window by the wrong monitor's DPI (hosts #15).
    if let Some((vis_x, vis_y, vis_w, vis_h)) = saved_frame_to_physical_px(entry) {
        let _ = move_window_visible_px(hwnd, vis_x, vis_y, Some((vis_w, vis_h)));
    }

    if entry.was_minimized {
        // SAFETY: Re-minimizing without stealing focus.
        unsafe {
            if !ShowWindow(hwnd, SW_SHOWMINNOACTIVE).as_bool() {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dwm_insets_and_compensation_math() {
        // Typical Win10/11 window with 7px left/right/bottom invisible borders and 0px top border.
        let win_rect = RectI32 {
            left: 93,
            top: 100,
            right: 907,
            bottom: 707,
        };
        let ext_bounds = RectI32 {
            left: 100,
            top: 100,
            right: 900,
            bottom: 700,
        };
        let insets = compute_dwm_insets(win_rect, ext_bounds);
        assert_eq!(
            insets,
            DwmInsets {
                left: 7,
                top: 0,
                right: 7,
                bottom: 7
            }
        );

        assert_eq!(compensate_size_for_dwm(800, 600, insets), (814, 607));
        assert_eq!(compensate_pos_for_dwm(100, 100, insets), (93, 100));
    }

    #[test]
    fn dwm_insets_clamp_negative_values() {
        let win_rect = RectI32 {
            left: 105,
            top: 105,
            right: 895,
            bottom: 695,
        };
        let ext_bounds = RectI32 {
            left: 100,
            top: 100,
            right: 900,
            bottom: 700,
        };
        let insets = compute_dwm_insets(win_rect, ext_bounds);
        assert_eq!(insets, DwmInsets::default());
    }

    #[test]
    fn physical_to_logical_scales_at_150_and_200_dpi() {
        let r = RectI32 {
            left: 300,
            top: 150,
            right: 1800,
            bottom: 1050,
        };
        let b150 = physical_rect_to_logical(r, 1.5);
        assert!((b150.x - 200.0).abs() < 1e-6);
        assert!((b150.y - 100.0).abs() < 1e-6);
        assert!((b150.width - 1000.0).abs() < 1e-6);
        assert!((b150.height - 600.0).abs() < 1e-6);

        let b200 = physical_rect_to_logical(r, 2.0);
        assert!((b200.width - 750.0).abs() < 1e-6);
        assert!((b200.height - 450.0).abs() < 1e-6);
    }

    #[test]
    fn resize_clamp_detection_allows_small_rounding() {
        assert!(!is_resize_clamped(800.0, 600.0, 801.0, 599.5));
        assert!(is_resize_clamped(800.0, 600.0, 850.0, 600.0));
        assert!(is_resize_clamped(300.0, 200.0, 300.0, 400.0));
    }

    #[test]
    fn workspace_rect_to_screen_handles_bottom_and_top_taskbar() {
        let normal = RectI32 {
            left: 100,
            top: 50,
            right: 900,
            bottom: 650,
        };
        let mon = RectI32 {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        // Standard bottom taskbar: work top/left matches monitor top/left -> unchanged.
        let work_bottom = RectI32 {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(workspace_rect_to_screen(normal, mon, work_bottom), normal);

        // Top taskbar (40px) + left dock (60px): workspace coords shift into screen space.
        let work_top_left = RectI32 {
            left: 60,
            top: 40,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(
            workspace_rect_to_screen(normal, mon, work_top_left),
            RectI32 {
                left: 160,
                top: 90,
                right: 960,
                bottom: 690,
            }
        );
    }

    #[test]
    fn saved_frame_to_physical_px_preserves_exact_pixels_without_dpi_rescaling() {
        let entry = SavedWindowFrame {
            native_wid: 0x1234,
            pid: 999,
            x: 300.0,
            y: 150.0,
            width: 1920.0,
            height: 1080.0,
            display_id: 1,
            was_minimized: false,
            vdd_activated: true,
        };
        assert_eq!(
            saved_frame_to_physical_px(&entry),
            Some((300, 150, 1920, 1080))
        );

        let empty = SavedWindowFrame {
            width: 0.0,
            ..entry.clone()
        };
        assert_eq!(saved_frame_to_physical_px(&empty), None);

        let nan = SavedWindowFrame {
            x: f64::NAN,
            ..entry
        };
        assert_eq!(saved_frame_to_physical_px(&nan), None);
    }
}
