//! macOS Accessibility (`AXUIElement`) window enumeration, move/resize,
//! `AXEnhancedUserInterface` RAII guard, Rectangle 3-step `Size → Position → Size`,
//! title-bar clamping, and post-move readback (design 240 §2.1, §5).

use std::ffi::{c_char, c_void};
use std::ptr::{self, NonNull};
use std::sync::OnceLock;

use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_application_services::{AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect,
    CGSize,
};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode,
    CGGetActiveDisplayList, CGMainDisplayID, CGWindowID, CGWindowListCopyWindowInfo,
    CGWindowListOption, kCGNullWindowID, kCGWindowBounds, kCGWindowIsOnscreen, kCGWindowLayer,
    kCGWindowName, kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID,
};

use crate::host::{HostError, WindowBounds, WindowId, WindowInfo, WindowResizeResult};

/// Per-call AX IPC timeout in seconds (§2.1).
const AX_MESSAGING_TIMEOUT_SECS: f32 = 1.0;
/// Minimum legal logical window width.
const MIN_WINDOW_WIDTH: f64 = 120.0;
/// Minimum legal logical window height.
const MIN_WINDOW_HEIGHT: f64 = 80.0;
/// Tolerance in logical points before marking a resize as clamped.
const CLAMP_TOLERANCE_PT: f64 = 2.0;

unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn CGPreflightScreenCaptureAccess() -> bool;
}

/// Check whether this process has macOS Accessibility TCC trust.
#[must_use]
pub fn accessibility_trusted() -> bool {
    // SAFETY: `AXIsProcessTrusted` is a standard thread-safe ApplicationServices query.
    unsafe { AXIsProcessTrusted() }
}

/// Check whether this process has macOS Screen Recording TCC trust (non-prompting).
#[must_use]
pub fn screen_capture_trusted() -> bool {
    // SAFETY: `CGPreflightScreenCaptureAccess` is a non-prompting CoreGraphics query.
    unsafe { CGPreflightScreenCaptureAccess() }
}

type AxGetWindowFn = unsafe extern "C" fn(*const AXUIElement, *mut CGWindowID) -> AXError;

/// Dynamically probe the semi-private `_AXUIElementGetWindow` symbol via `dlsym(RTLD_DEFAULT, ...)`.
fn ax_get_window_fn() -> Option<AxGetWindowFn> {
    static SYM: OnceLock<Option<AxGetWindowFn>> = OnceLock::new();
    *SYM.get_or_init(|| {
        const NAME: &[u8] = b"_AXUIElementGetWindow\0";
        // SAFETY: `dlsym` on `RTLD_DEFAULT` with a NUL-terminated ASCII symbol name.
        let ptr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, NAME.as_ptr().cast::<c_char>()) };
        if ptr.is_null() {
            None
        } else {
            // SAFETY: `_AXUIElementGetWindow` has ABI `AXError (*)(AXUIElementRef, CGWindowID *)`.
            Some(unsafe { std::mem::transmute::<*mut c_void, AxGetWindowFn>(ptr) })
        }
    })
}

/// Read the `CGWindowID` backing an `AXUIElement` window when `_AXUIElementGetWindow` is available.
pub fn ax_window_id(win: &AXUIElement) -> Option<CGWindowID> {
    let f = ax_get_window_fn()?;
    let mut wid: CGWindowID = 0;
    // SAFETY: `win` is a live `AXUIElement` reference; `wid` is a valid out-pointer.
    let err = unsafe { f(win as *const AXUIElement, &mut wid) };
    if err == AXError::Success && wid != 0 {
        Some(wid)
    } else {
        None
    }
}

/// RAII guard that disables `AXEnhancedUserInterface` on an application element while
/// moving/resizing a window and restores it on drop (Chromium/Electron resize lag fix).
struct EnhancedUiGuard {
    app: CFRetained<AXUIElement>,
    was_enabled: bool,
}

impl EnhancedUiGuard {
    fn acquire(app: &CFRetained<AXUIElement>) -> Self {
        let attr_name = CFString::from_str("AXEnhancedUserInterface");
        let was_enabled = ax_copy_attr(app, "AXEnhancedUserInterface")
            .and_then(|v| v.downcast_ref::<CFBoolean>().map(|b| b.value()))
            .unwrap_or(false);
        if was_enabled {
            let cf_false = CFBoolean::new(false);
            // SAFETY: `app` is a live `AXUIElement`; `cf_false` is a `CFType`.
            let _ = unsafe { app.set_attribute_value(&attr_name, cf_false.as_ref()) };
        }
        Self {
            app: app.clone(),
            was_enabled,
        }
    }
}

impl Drop for EnhancedUiGuard {
    fn drop(&mut self) {
        if self.was_enabled {
            let attr_name = CFString::from_str("AXEnhancedUserInterface");
            let cf_true = CFBoolean::new(true);
            // SAFETY: Restoring `AXEnhancedUserInterface` to its pre-resize state.
            let _ = unsafe { self.app.set_attribute_value(&attr_name, cf_true.as_ref()) };
        }
    }
}

fn ax_copy_attr(el: &AXUIElement, name: &str) -> Option<CFRetained<CFType>> {
    let mut out: *const CFType = ptr::null();
    // SAFETY: `el` is live and `out` is a valid out-pointer.
    let err =
        unsafe { el.copy_attribute_value(&CFString::from_str(name), NonNull::from(&mut out)) };
    if err != AXError::Success {
        return None;
    }
    // SAFETY: `AXUIElementCopyAttributeValue` returns a +1 retained CFType.
    NonNull::new(out.cast_mut()).map(|p| unsafe { CFRetained::from_raw(p) })
}

fn ax_is_settable(el: &AXUIElement, name: &str) -> bool {
    let mut settable: u8 = 0;
    // SAFETY: `el` is live and `settable` is a valid `Boolean` out-pointer.
    let err = unsafe {
        el.is_attribute_settable(&CFString::from_str(name), NonNull::from(&mut settable))
    };
    err == AXError::Success && settable != 0
}

fn ax_get_point(el: &AXUIElement, name: &str) -> Option<CGPoint> {
    let val = ax_copy_attr(el, name)?;
    let ax_val = val.downcast_ref::<AXValue>()?;
    let mut pt = CGPoint::new(0.0, 0.0);
    // SAFETY: `AXValueType::CGPoint` writes a `CGPoint` into `pt`.
    let ok = unsafe {
        ax_val.value(
            AXValueType::CGPoint,
            NonNull::from(&mut pt).cast::<c_void>(),
        )
    };
    ok.then_some(pt)
}

fn ax_get_size(el: &AXUIElement, name: &str) -> Option<CGSize> {
    let val = ax_copy_attr(el, name)?;
    let ax_val = val.downcast_ref::<AXValue>()?;
    let mut sz = CGSize::new(0.0, 0.0);
    // SAFETY: `AXValueType::CGSize` writes a `CGSize` into `sz`.
    let ok = unsafe { ax_val.value(AXValueType::CGSize, NonNull::from(&mut sz).cast::<c_void>()) };
    ok.then_some(sz)
}

fn ax_set_point(el: &AXUIElement, name: &str, pt: CGPoint) -> AXError {
    // SAFETY: `AXValue::new` copies `pt` into a new `AXValue` of type `CGPoint`.
    let Some(val) =
        (unsafe { AXValue::new(AXValueType::CGPoint, NonNull::from(&pt).cast::<c_void>()) })
    else {
        return AXError::Failure;
    };
    // SAFETY: `el` is live and `val` is a retained `AXValue` (`CFType`).
    unsafe { el.set_attribute_value(&CFString::from_str(name), val.as_ref()) }
}

fn ax_set_size(el: &AXUIElement, name: &str, sz: CGSize) -> AXError {
    // SAFETY: `AXValue::new` copies `sz` into a new `AXValue` of type `CGSize`.
    let Some(val) =
        (unsafe { AXValue::new(AXValueType::CGSize, NonNull::from(&sz).cast::<c_void>()) })
    else {
        return AXError::Failure;
    };
    // SAFETY: `el` is live and `val` is a retained `AXValue` (`CFType`).
    unsafe { el.set_attribute_value(&CFString::from_str(name), val.as_ref()) }
}

fn make_ax_app(pid: i32) -> CFRetained<AXUIElement> {
    // SAFETY: `AXUIElementCreateApplication` creates a retained application element.
    let app = unsafe { AXUIElement::new_application(pid) };
    // SAFETY: Bound every AX IPC call to 1.0 s.
    let _ = unsafe { app.set_messaging_timeout(AX_MESSAGING_TIMEOUT_SECS) };
    app
}

/// Locate the `AXUIElement` for `(pid, wid)` (and its owning application element).
pub fn find_ax_window(
    pid: u32,
    wid: CGWindowID,
) -> Result<(CFRetained<AXUIElement>, CFRetained<AXUIElement>), HostError> {
    if !accessibility_trusted() {
        return Err(HostError::PermissionDenied(
            "Accessibility permission is required to move or resize windows (grant in System Settings → Privacy & Security → Accessibility)".to_owned(),
        ));
    }

    let app = make_ax_app(pid as i32);
    let Some(raw_windows) = ax_copy_attr(&app, "AXWindows") else {
        return Err(HostError::WindowNotFound(format!(
            "pid {pid} exposed no AXWindows for w-{wid}"
        )));
    };
    let Some(arr) = raw_windows.downcast_ref::<CFArray>() else {
        return Err(HostError::WindowNotFound(format!(
            "pid {pid} AXWindows attribute is not a CFArray"
        )));
    };

    let expected_cg = lookup_cg_window(wid);
    let count = arr.count();
    let mut fallback_match: Option<CFRetained<AXUIElement>> = None;

    for i in 0..count {
        // SAFETY: `i < count` in a valid `CFArray`.
        let ptr = unsafe { arr.value_at_index(i) };
        if ptr.is_null() {
            continue;
        }
        // SAFETY: Elements of `AXWindows` are `AXUIElementRef`s; retain for owned use.
        let win: CFRetained<AXUIElement> =
            unsafe { CFRetained::retain(NonNull::new_unchecked(ptr as *mut AXUIElement)) };
        let _ = unsafe { win.set_messaging_timeout(AX_MESSAGING_TIMEOUT_SECS) };

        if ax_window_id(&win) == Some(wid) {
            return Ok((app, win));
        }

        // Fallback matching when `_AXUIElementGetWindow` is unavailable: match by title + bounds.
        if fallback_match.is_none()
            && let Some(ref cg) = expected_cg
        {
            let title_matches = ax_copy_attr(&win, "AXTitle")
                .and_then(|v| v.downcast_ref::<CFString>().map(|s| s.to_string()))
                .is_some_and(|t| !cg.title.is_empty() && t == cg.title);
            let bounds_match = match (
                cg.bounds,
                ax_get_point(&win, "AXPosition"),
                ax_get_size(&win, "AXSize"),
            ) {
                (Some(b), Some(p), Some(s)) => {
                    (p.x - b.x).abs() < 4.0
                        && (p.y - b.y).abs() < 4.0
                        && (s.width - b.width).abs() < 4.0
                        && (s.height - b.height).abs() < 4.0
                }
                _ => false,
            };
            if bounds_match || title_matches {
                fallback_match = Some(win);
            }
        }
    }

    if let Some(win) = fallback_match {
        return Ok((app, win));
    }

    Err(HostError::WindowNotFound(format!(
        "AX window not found for w-{wid} (pid {pid})"
    )))
}

/// Read current logical bounds of an AX window, falling back to CGWindowList bounds.
pub fn read_window_bounds(pid: u32, wid: CGWindowID) -> Option<WindowBounds> {
    if let Ok((_app, win)) = find_ax_window(pid, wid)
        && let (Some(pt), Some(sz)) = (
            ax_get_point(&win, "AXPosition"),
            ax_get_size(&win, "AXSize"),
        )
        && sz.width > 0.0
        && sz.height > 0.0
    {
        return Some(WindowBounds {
            x: pt.x,
            y: pt.y,
            width: sz.width,
            height: sz.height,
        });
    }
    lookup_cg_window(wid).and_then(|w| w.bounds)
}

/// Move and resize `(pid, wid)` using the `AXEnhancedUserInterface` guard and
/// Rectangle's 3-step `Size → Position → Size` sequence with title-bar clamping
/// and post-move readback.
pub fn move_and_resize_window(
    pid: u32,
    wid: CGWindowID,
    target_x: f64,
    target_y: f64,
    target_w: f64,
    target_h: f64,
    display_bounds: Option<CGRect>,
) -> Result<(WindowBounds, WindowResizeResult), HostError> {
    let (app, win) = find_ax_window(pid, wid)?;
    let _guard = EnhancedUiGuard::acquire(&app);

    let req_w = target_w.max(MIN_WINDOW_WIDTH).round();
    let req_h = target_h.max(MIN_WINDOW_HEIGHT).round();

    let (clamped_x, clamped_y) =
        clamp_titlebar_position(target_x, target_y, req_w, req_h, display_bounds);

    let can_size = ax_is_settable(&win, "AXSize");
    let can_pos = ax_is_settable(&win, "AXPosition");

    // Step 1: Size (shrink first if moving to a smaller display so macOS doesn't clamp pos).
    if can_size {
        let _ = ax_set_size(&win, "AXSize", CGSize::new(req_w, req_h));
    }
    // Step 2: Position (move onto target display / coordinates).
    if can_pos {
        let _ = ax_set_point(&win, "AXPosition", CGPoint::new(clamped_x, clamped_y));
    }
    // Step 3: Size again (now that the window lives on the target display, apply final size).
    if can_size {
        let _ = ax_set_size(&win, "AXSize", CGSize::new(req_w, req_h));
    }

    // Readback actual geometry.
    let actual_pt = ax_get_point(&win, "AXPosition").unwrap_or(CGPoint::new(clamped_x, clamped_y));
    let actual_sz = ax_get_size(&win, "AXSize").unwrap_or(CGSize::new(req_w, req_h));

    let bounds = WindowBounds {
        x: actual_pt.x,
        y: actual_pt.y,
        width: actual_sz.width,
        height: actual_sz.height,
    };
    let clamped = !can_size
        || (actual_sz.width - req_w).abs() > CLAMP_TOLERANCE_PT
        || (actual_sz.height - req_h).abs() > CLAMP_TOLERANCE_PT;

    Ok((
        bounds,
        WindowResizeResult {
            requested_w: target_w,
            requested_h: target_h,
            actual_w: actual_sz.width,
            actual_h: actual_sz.height,
            clamped,
        },
    ))
}

/// Resize `(pid, wid)` in place while keeping its current origin (clamped to `display_bounds`).
pub fn resize_window_in_place(
    pid: u32,
    wid: CGWindowID,
    target_w: f64,
    target_h: f64,
    display_bounds: Option<CGRect>,
) -> Result<(WindowBounds, WindowResizeResult), HostError> {
    let current = read_window_bounds(pid, wid).unwrap_or(WindowBounds {
        x: 0.0,
        y: 0.0,
        width: target_w,
        height: target_h,
    });
    move_and_resize_window(
        pid,
        wid,
        current.x,
        current.y,
        target_w,
        target_h,
        display_bounds,
    )
}

/// Clamp `(x, y)` so the window's title bar stays reachable inside `display_bounds`.
fn clamp_titlebar_position(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    display_bounds: Option<CGRect>,
) -> (f64, f64) {
    let Some(db) = display_bounds else {
        return (x, y);
    };
    // Keep title bar below the display top edge and within horizontal bounds when feasible.
    let min_x = db.origin.x;
    let max_x = (db.origin.x + db.size.width - w.min(db.size.width)).max(min_x);
    let min_y = db.origin.y;
    let max_y = (db.origin.y + db.size.height - h.min(db.size.height)).max(min_y);
    (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
}

/// Check whether `(pid, wid)` is currently minimized (`AXMinimized`).
#[must_use]
pub fn is_window_minimized(pid: u32, wid: CGWindowID) -> bool {
    find_ax_window(pid, wid)
        .ok()
        .and_then(|(_app, win)| ax_copy_attr(&win, "AXMinimized"))
        .and_then(|v| v.downcast_ref::<CFBoolean>().map(|b| b.value()))
        .unwrap_or(false)
}

/// Minimize or un-minimize `(pid, wid)` via `AXMinimized`.
pub fn set_window_minimized(pid: u32, wid: CGWindowID, minimized: bool) -> Result<(), HostError> {
    let (_app, win) = find_ax_window(pid, wid)?;
    let val = CFBoolean::new(minimized);
    // SAFETY: `win` is a live `AXUIElement`.
    let err = unsafe { win.set_attribute_value(&CFString::from_str("AXMinimized"), val.as_ref()) };
    if err == AXError::Success {
        Ok(())
    } else {
        Err(HostError::Other(format!(
            "AXMinimized={minimized} failed for w-{wid}: {err:?}"
        )))
    }
}

/// Raise a window using `AXRaise`.
pub fn raise_window(pid: u32, wid: CGWindowID) -> Result<(), HostError> {
    let (_app, win) = find_ax_window(pid, wid)?;
    // SAFETY: `win` is a live `AXUIElement`.
    let err = unsafe { win.perform_action(&CFString::from_str("AXRaise")) };
    if err == AXError::Success {
        Ok(())
    } else {
        Err(HostError::Other(format!(
            "AXRaise failed for w-{wid}: {err:?}"
        )))
    }
}

/// Activate an application by PID using `NSRunningApplication` (for `focus_window` / `pop_out`).
pub fn activate_app(pid: u32) {
    // SAFETY: `runningApplicationWithProcessIdentifier:` is safe to call from any thread.
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid as libc::pid_t);
    if let Some(app) = app {
        #[allow(deprecated)]
        let _ = app.activateWithOptions(
            objc2_app_kit::NSApplicationActivationOptions::ActivateAllWindows
                | objc2_app_kit::NSApplicationActivationOptions::ActivateIgnoringOtherApps,
        );
    }
}

/// Enumerate visible/restorable normal-layer macOS windows via `CGWindowListCopyWindowInfo`.
pub fn list_windows(app_filter: Option<&str>) -> Vec<WindowInfo> {
    let filter_lower = app_filter.map(|s| s.to_ascii_lowercase());
    let front_pid = frontmost_pid();

    let options = CGWindowListOption::OptionAll | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(options, kCGNullWindowID) else {
        return Vec::new();
    };

    let count = list.count();
    let mut out = Vec::new();

    for i in 0..count {
        // SAFETY: `i < count` in the `CFArray` returned by `CGWindowListCopyWindowInfo`.
        let dict_ptr = unsafe { list.value_at_index(i) };
        if dict_ptr.is_null() {
            continue;
        }
        // SAFETY: Each entry in `CGWindowListCopyWindowInfo` is a `CFDictionaryRef`.
        let dict = unsafe { &*(dict_ptr as *const CFDictionary) };
        let Some(info) = parse_cg_window_dict(dict, front_pid) else {
            continue;
        };
        if let Some(ref needle) = filter_lower
            && !info.app.to_ascii_lowercase().contains(needle)
            && !info.title.to_ascii_lowercase().contains(needle)
        {
            continue;
        }
        out.push(info);
    }

    out
}

/// Look up one `CGWindowID` in the current Quartz window list.
#[must_use]
pub fn lookup_cg_window(wid: CGWindowID) -> Option<WindowInfo> {
    let front_pid = frontmost_pid();
    let options = CGWindowListOption::OptionIncludingWindow;
    let list = CGWindowListCopyWindowInfo(options, wid)?;
    if list.count() == 0 {
        return None;
    }
    // SAFETY: Index 0 is valid when `count() > 0`.
    let dict_ptr = unsafe { list.value_at_index(0) };
    if dict_ptr.is_null() {
        return None;
    }
    // SAFETY: Entry is a `CFDictionaryRef`.
    let dict = unsafe { &*(dict_ptr as *const CFDictionary) };
    parse_cg_window_dict(dict, front_pid)
}

fn frontmost_pid() -> Option<u32> {
    let ws = NSWorkspace::sharedWorkspace();
    ws.frontmostApplication()
        .map(|app| app.processIdentifier() as u32)
}

fn parse_cg_window_dict(dict: &CFDictionary, front_pid: Option<u32>) -> Option<WindowInfo> {
    // Only normal application windows (layer == 0).
    let layer = dict_i64(dict, unsafe { kCGWindowLayer }).unwrap_or(-1);
    if layer != 0 {
        return None;
    }

    let wid = dict_i64(dict, unsafe { kCGWindowNumber })? as u32;
    let pid = dict_i64(dict, unsafe { kCGWindowOwnerPID })? as u32;
    if wid == 0 || pid == 0 {
        return None;
    }

    let owner_name = dict_string(dict, unsafe { kCGWindowOwnerName }).unwrap_or_default();
    let title = dict_string(dict, unsafe { kCGWindowName }).unwrap_or_default();
    let onscreen = dict_bool(dict, unsafe { kCGWindowIsOnscreen }).unwrap_or(false);
    let bounds = dict_bounds(dict);

    // Filter out tiny invisible helper surfaces (status items, tooltips, 1x1 sentinel windows).
    if let Some(b) = bounds
        && (b.width < 40.0 || b.height < 40.0)
    {
        return None;
    }

    let running = NSRunningApplication::runningApplicationWithProcessIdentifier(pid as libc::pid_t);
    let bundle_id = running
        .as_ref()
        .and_then(|a| a.bundleIdentifier())
        .map(|s| s.to_string());
    let app = running
        .as_ref()
        .and_then(|a| a.localizedName())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(owner_name);

    let (display_id, scale) = bounds.map(display_for_bounds).unwrap_or_else(|| {
        let main = CGMainDisplayID();
        (main, display_backing_scale(main))
    });

    Some(WindowInfo {
        window_id: WindowId::MacOs(wid),
        title,
        app,
        pid,
        bounds,
        focused: front_pid == Some(pid) && onscreen,
        minimized: !onscreen,
        app_id: bundle_id,
        display_id: Some(u64::from(display_id)),
        scale,
    })
}

fn dict_value<'a>(dict: &'a CFDictionary, key: &CFString) -> Option<&'a CFType> {
    // SAFETY: `dict` is a valid `CFDictionary` with `CFString` keys.
    let ptr = unsafe { dict.value((key as *const CFString).cast::<c_void>()) };
    if ptr.is_null() {
        None
    } else {
        // SAFETY: Values in `CGWindowListCopyWindowInfo` dicts are valid `CFType`s.
        Some(unsafe { &*(ptr.cast::<CFType>()) })
    }
}

fn dict_i64(dict: &CFDictionary, key: &CFString) -> Option<i64> {
    dict_value(dict, key)?.downcast_ref::<CFNumber>()?.as_i64()
}

fn dict_f64(dict: &CFDictionary, key: &CFString) -> Option<f64> {
    dict_value(dict, key)?.downcast_ref::<CFNumber>()?.as_f64()
}

fn dict_bool(dict: &CFDictionary, key: &CFString) -> Option<bool> {
    dict_value(dict, key)?
        .downcast_ref::<CFBoolean>()
        .map(|b| b.value())
}

fn dict_string(dict: &CFDictionary, key: &CFString) -> Option<String> {
    dict_value(dict, key)?
        .downcast_ref::<CFString>()
        .map(|s| s.to_string())
}

fn dict_bounds(dict: &CFDictionary) -> Option<WindowBounds> {
    let sub = dict_value(dict, unsafe { kCGWindowBounds })?.downcast_ref::<CFDictionary>()?;
    let x = dict_f64(sub, &CFString::from_str("X"))?;
    let y = dict_f64(sub, &CFString::from_str("Y"))?;
    let width = dict_f64(sub, &CFString::from_str("Width"))?;
    let height = dict_f64(sub, &CFString::from_str("Height"))?;
    Some(WindowBounds {
        x,
        y,
        width,
        height,
    })
}

/// Find the display ID and backing scale factor that contains the center of `bounds`.
#[must_use]
pub fn display_for_bounds(bounds: WindowBounds) -> (CGDirectDisplayID, f32) {
    let cx = bounds.x + bounds.width * 0.5;
    let cy = bounds.y + bounds.height * 0.5;

    let mut ids = [0u32; 32];
    let mut count = 0u32;
    // SAFETY: `ids` has capacity 32.
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err == objc2_core_graphics::CGError::Success {
        for &id in &ids[..(count as usize).min(ids.len())] {
            let db = CGDisplayBounds(id);
            if cx >= db.origin.x
                && cx < db.origin.x + db.size.width
                && cy >= db.origin.y
                && cy < db.origin.y + db.size.height
            {
                return (id, display_backing_scale(id));
            }
        }
    }

    let main = CGMainDisplayID();
    (main, display_backing_scale(main))
}

/// Query the physical-to-logical backing scale factor of `display_id` (e.g. `2.0` on Retina).
#[must_use]
pub fn display_backing_scale(display_id: CGDirectDisplayID) -> f32 {
    let Some(mode) = CGDisplayCopyDisplayMode(display_id) else {
        return 1.0;
    };
    let logical_w = CGDisplayMode::width(Some(&mode));
    let pixel_w = CGDisplayMode::pixel_width(Some(&mode));
    if logical_w == 0 || pixel_w == 0 {
        return 1.0;
    }
    let ratio = (pixel_w as f32) / (logical_w as f32);
    if ratio >= 1.5 { 2.0 } else { 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_titlebar_keeps_window_inside_display() {
        let db = CGRect::new(CGPoint::new(1920.0, 1080.0), CGSize::new(3840.0, 2160.0));
        let (x, y) = clamp_titlebar_position(1900.0, 1000.0, 800.0, 600.0, Some(db));
        assert_eq!(x, 1920.0);
        assert_eq!(y, 1080.0);

        let (x2, y2) = clamp_titlebar_position(9000.0, 9000.0, 800.0, 600.0, Some(db));
        assert_eq!(x2, 1920.0 + 3840.0 - 800.0);
        assert_eq!(y2, 1080.0 + 2160.0 - 600.0);
    }

    #[test]
    fn list_windows_does_not_panic() {
        // Safe to run even without TCC permissions; returns empty or visible windows.
        let _ = list_windows(None);
    }
}
