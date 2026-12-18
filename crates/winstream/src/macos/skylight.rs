//! macOS SkyLight background PID-routed input, HID "Take control" input,
//! `FocusGuard` observer, occlusion probe, and W3C DOM `code` → `CGKeyCode`
//! mapping (design 240 §2.1, §5).
//!
//! Every private SkyLight / CoreGraphics symbol is loaded dynamically via
//! `dlopen`/`dlsym` (and `AnyClass::get` + `respondsToSelector:` for
//! `SLSEventAuthenticationMessage`) with zero link-time private dependencies.
//! If `SLEventPostToPid` or `CGEventSetWindowLocation` is unavailable on a
//! future macOS release, [`SkyLight::pid_input_available`] returns `false` and
//! `MacOsHost` degrades gracefully to HID mode (`capabilities.background_input = false`).

use std::collections::HashSet;
use std::ffi::{CStr, c_char, c_void};
use std::ptr::NonNull;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject};
use objc2::{AnyThread, define_class, msg_send, sel};
use objc2_app_kit::{
    NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidActivateApplicationNotification,
};
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGAssociateMouseAndMouseCursorPosition, CGEvent, CGEventField, CGEventFlags, CGEventSource,
    CGEventSourceStateID, CGEventTapLocation, CGEventType, CGKeyCode, CGMouseButton,
    CGScrollEventUnit, CGWarpMouseCursorPosition, CGWindowID,
};
use objc2_foundation::NSNotification;

use crate::host::{
    ControlMode, HostError, HostPlatform, KeyModifiers, MouseButton, WindowBounds,
    WindowInputEvent, WindowInputReply, check_input_allowed,
};

/// Maximum UTF-16 code units accepted by `CGEventKeyboardSetUnicodeString` in one call.
const MAX_UNICODE_CHUNK_UTF16: usize = 20;

/// SkyLight / CoreGraphics event integer field IDs (§2.1).
const FIELD_MOUSE_CLICK_STATE: i32 = 1;
const FIELD_KEYBOARD_AUTOREPEAT: i32 = 8;
const FIELD_TARGET_UNIX_PID: i32 = 40;
const FIELD_EVENT_WINDOW_NUMBER: i32 = 51;
const FIELD_CONNECTION_ID: i32 = 52;
const FIELD_APPKIT_ACTIVATION_FLAG: i32 = 83;
const FIELD_WINDOW_UNDER_POINTER: i32 = 91;
const FIELD_WINDOW_UNDER_POINTER_WITH_ACTIVE: i32 = 92;

/// AppKitDefined event type (`13`) and activation flags (`0xC_0000`) (§2.1).
const EVENT_TYPE_APPKIT_DEFINED: u32 = 13;
const APPKIT_ACTIVATION_FLAGS: u64 = 0x000C_0000;

type SlsMainConnectionIdFn = unsafe extern "C" fn() -> i32;
type SlEventPostToPidFn = unsafe extern "C" fn(libc::pid_t, *const c_void) -> i32;
type SlEventSetIntFieldFn = unsafe extern "C" fn(*const c_void, i32, i64);
type SlEventSetAuthMsgFn = unsafe extern "C" fn(*const c_void, *const c_void);
type CgEventSetWindowLocationFn = unsafe extern "C" fn(*const c_void, CGPoint);
type SlsFindWindowAndOwnerFn =
    unsafe extern "C" fn(i32, u32, i32, u32, *mut CGPoint, *mut CGPoint, *mut u32, *mut i32) -> i32;

/// Dynamically resolved private SkyLight / CoreGraphics function table.
pub struct SkyLight {
    _handle: usize,
    sls_main_connection_id: Option<SlsMainConnectionIdFn>,
    sl_event_post_to_pid: Option<SlEventPostToPidFn>,
    sl_event_set_int_field: Option<SlEventSetIntFieldFn>,
    sl_event_set_auth_msg: Option<SlEventSetAuthMsgFn>,
    cg_event_set_window_location: Option<CgEventSetWindowLocationFn>,
    sls_find_window_and_owner: Option<SlsFindWindowAndOwnerFn>,
}

// SAFETY: Function pointers loaded from a process-lifetime framework dylib are thread-safe.
unsafe impl Send for SkyLight {}
unsafe impl Sync for SkyLight {}

/// Target window metadata for [`SkyLight::dispatch_input`].
#[derive(Clone, Copy, Debug)]
pub struct InputTarget {
    /// Target application PID.
    pub pid: u32,
    /// Target `CGWindowID`.
    pub wid: CGWindowID,
    /// Current logical window bounds in global screen coordinates.
    pub bounds: WindowBounds,
    /// Effective input control mode (`Pid` or `Hid`).
    pub mode: ControlMode,
    /// Whether the window is currently streamed in-place (enables occlusion checks).
    pub degraded_inplace: bool,
    /// True when AppKit background activation + `(-1, -1)` decoy should precede keyboard input.
    pub needs_activation: bool,
}

impl SkyLight {
    /// Load and cache the SkyLight symbol table once per process.
    #[must_use]
    pub fn global() -> &'static Self {
        static INSTANCE: OnceLock<SkyLight> = OnceLock::new();
        INSTANCE.get_or_init(Self::load)
    }

    fn load() -> Self {
        const PATH: &CStr = c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight";
        // SAFETY: Opening a system framework with RTLD_LAZY | RTLD_LOCAL; handle stays loaded for process lifetime.
        let handle = unsafe { libc::dlopen(PATH.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };

        let sym = |name: &CStr| -> *mut c_void {
            if !handle.is_null() {
                // SAFETY: `handle` is a valid dlopen handle and `name` is NUL-terminated.
                let p = unsafe { libc::dlsym(handle, name.as_ptr().cast::<c_char>()) };
                if !p.is_null() {
                    return p;
                }
            }
            // Fall back to RTLD_DEFAULT (e.g. symbols re-exported by CoreGraphics).
            // SAFETY: `RTLD_DEFAULT` lookup with a NUL-terminated ASCII name.
            unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr().cast::<c_char>()) }
        };

        macro_rules! resolve {
            ($name:expr, $ty:ty) => {{
                let ptr = sym($name);
                if ptr.is_null() {
                    None
                } else {
                    // SAFETY: Symbol ABI matches the documented SkyLight / CoreGraphics SPI.
                    Some(unsafe { std::mem::transmute::<*mut c_void, $ty>(ptr) })
                }
            }};
        }

        let sls_main_connection_id = resolve!(c"SLSMainConnectionID", SlsMainConnectionIdFn);
        let sl_event_post_to_pid = resolve!(c"SLEventPostToPid", SlEventPostToPidFn);
        let sl_event_set_int_field = resolve!(c"SLEventSetIntegerValueField", SlEventSetIntFieldFn);
        let sl_event_set_auth_msg =
            resolve!(c"SLEventSetAuthenticationMessage", SlEventSetAuthMsgFn);
        let cg_event_set_window_location =
            resolve!(c"CGEventSetWindowLocation", CgEventSetWindowLocationFn);
        let sls_find_window_and_owner = resolve!(c"SLSFindWindowAndOwner", SlsFindWindowAndOwnerFn);

        tracing::debug!(
            loaded = !handle.is_null(),
            post_to_pid = sl_event_post_to_pid.is_some(),
            set_win_loc = cg_event_set_window_location.is_some(),
            set_auth_msg = sl_event_set_auth_msg.is_some(),
            find_window = sls_find_window_and_owner.is_some(),
            "probed macOS SkyLight private symbols"
        );

        Self {
            _handle: handle as usize,
            sls_main_connection_id,
            sl_event_post_to_pid,
            sl_event_set_int_field,
            sl_event_set_auth_msg,
            cg_event_set_window_location,
            sls_find_window_and_owner,
        }
    }

    /// True when SkyLight PID-routed background input symbols resolved cleanly.
    #[must_use]
    pub fn pid_input_available(&self) -> bool {
        self.sl_event_post_to_pid.is_some() && self.cg_event_set_window_location.is_some()
    }

    fn main_connection_id(&self) -> i32 {
        self.sls_main_connection_id
            .map(|f| {
                // SAFETY: `SLSMainConnectionID()` takes no arguments.
                unsafe { f() }
            })
            .unwrap_or(0)
    }

    fn set_int_field(&self, ev: &CGEvent, field: i32, value: i64) {
        if let Some(f) = self.sl_event_set_int_field {
            // SAFETY: `ev` is a live `CGEventRef`.
            unsafe { f((ev as *const CGEvent).cast::<c_void>(), field, value) };
        } else {
            CGEvent::set_integer_value_field(Some(ev), CGEventField(field as u32), value);
        }
    }

    fn set_window_location(&self, ev: &CGEvent, local: CGPoint) {
        if let Some(f) = self.cg_event_set_window_location {
            // SAFETY: `ev` is a live `CGEventRef`.
            unsafe { f((ev as *const CGEvent).cast::<c_void>(), local) };
        }
    }

    fn post_to_pid(&self, pid: u32, ev: &CGEvent) -> Result<(), HostError> {
        let Some(f) = self.sl_event_post_to_pid else {
            return Err(HostError::Unavailable(
                "SLEventPostToPid symbol unavailable".to_owned(),
            ));
        };
        // SAFETY: `ev` is a live `CGEventRef` and `pid` is the target process ID.
        let rc = unsafe { f(pid as libc::pid_t, (ev as *const CGEvent).cast::<c_void>()) };
        if rc == 0 {
            Ok(())
        } else {
            // Best-effort fallback to public `CGEventPostToPid` if SkyLight returned non-zero.
            CGEvent::post_to_pid(pid as libc::pid_t, Some(ev));
            Ok(())
        }
    }

    /// Best-effort attach an `SLSEventAuthenticationMessage` to a keyboard event (keys ONLY!).
    fn attach_key_auth_message(&self, ev: &CGEvent) {
        let Some(set_auth) = self.sl_event_set_auth_msg else {
            return;
        };
        let Some(cls) = AnyClass::get(c"SLSEventAuthenticationMessage") else {
            return;
        };
        // Probe safe zero-arg constructors on `SLSEventAuthenticationMessage` without crashing
        // if a macOS update renames selectors.
        // SAFETY: Every selector is checked via `respondsToSelector:` before sending.
        let msg: Option<Retained<AnyObject>> = unsafe {
            let has_default: Bool = msg_send![cls, respondsToSelector: sel!(new)];
            if has_default.as_bool() {
                let raw: *mut AnyObject = msg_send![cls, new];
                Retained::from_raw(raw)
            } else {
                None
            }
        };
        if let Some(msg) = msg {
            // SAFETY: `ev` is a live `CGEventRef` and `msg` is a retained ObjC `SLSEventAuthenticationMessage`.
            unsafe {
                set_auth(
                    (ev as *const CGEvent).cast::<c_void>(),
                    Retained::as_ptr(&msg).cast::<c_void>(),
                );
            }
        }
    }

    /// Probe which window sits at global `screen_pt` via `SLSFindWindowAndOwner`.
    /// Returns `Some(window_id)` if resolved.
    #[must_use]
    pub fn window_at_point(&self, screen_pt: CGPoint) -> Option<CGWindowID> {
        let find = self.sls_find_window_and_owner?;
        let cid = self.main_connection_id();
        if cid == 0 {
            return None;
        }
        let mut pt = screen_pt;
        let mut win_pt = CGPoint::new(0.0, 0.0);
        let mut wid: u32 = 0;
        let mut owner_cid: i32 = 0;
        // SAFETY: All out-pointers are valid stack locals.
        let rc = unsafe { find(cid, 0, 1, 0, &mut pt, &mut win_pt, &mut wid, &mut owner_cid) };
        if rc == 0 && wid != 0 { Some(wid) } else { None }
    }

    /// Check whether global `screen_pt` is currently covered by one of `theuth`'s own windows.
    #[must_use]
    pub fn is_point_occluded_by_self(&self, target_wid: CGWindowID, screen_pt: CGPoint) -> bool {
        let Some(top_wid) = self.window_at_point(screen_pt) else {
            return false;
        };
        if top_wid == target_wid {
            return false;
        }
        let Some(info) = crate::macos::ax_resize::lookup_cg_window(top_wid) else {
            return false;
        };
        let my_pid = std::process::id();
        info.pid == my_pid
            || info
                .app_id
                .as_deref()
                .is_some_and(|b| b.starts_with("io.theuth."))
    }

    /// Send the AppKit background activation event (`CGEventType(13)`, `flags=0xC_0000`,
    /// `f52=SLSMainConnectionID()`, `f83=1`, `f40=pid`, `f51=wid`) followed by the
    /// `(-1, -1)` decoy make-key mouse press so background windows accept keyboard input (§2.1).
    pub fn send_pid_appkit_activation(
        &self,
        pid: u32,
        wid: CGWindowID,
        bounds: WindowBounds,
    ) -> Result<(), HostError> {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        let Some(act) = CGEvent::new(source.as_deref()) else {
            return Err(HostError::Other("CGEventCreate failed".to_owned()));
        };
        CGEvent::set_type(Some(&act), CGEventType(EVENT_TYPE_APPKIT_DEFINED));
        CGEvent::set_flags(Some(&act), CGEventFlags(APPKIT_ACTIVATION_FLAGS));
        self.set_int_field(
            &act,
            FIELD_CONNECTION_ID,
            i64::from(self.main_connection_id()),
        );
        self.set_int_field(&act, FIELD_APPKIT_ACTIVATION_FLAG, 1);
        self.set_int_field(&act, FIELD_TARGET_UNIX_PID, i64::from(pid));
        self.set_int_field(&act, FIELD_EVENT_WINDOW_NUMBER, i64::from(wid));
        self.post_to_pid(pid, &act)?;

        // `(-1, -1)` decoy make-key press (no auth message on mouse events).
        let decoy_local = CGPoint::new(-1.0, -1.0);
        let decoy_global = CGPoint::new(bounds.x - 1.0, bounds.y - 1.0);
        for ev_type in [CGEventType::LeftMouseDown, CGEventType::LeftMouseUp] {
            if let Some(ev) = CGEvent::new_mouse_event(
                source.as_deref(),
                ev_type,
                decoy_global,
                CGMouseButton::Left,
            ) {
                self.stamp_mouse_pid_fields(&ev, pid, wid, decoy_local, Some(1));
                let _ = self.post_to_pid(pid, &ev);
            }
        }
        Ok(())
    }

    fn stamp_mouse_pid_fields(
        &self,
        ev: &CGEvent,
        pid: u32,
        wid: CGWindowID,
        local: CGPoint,
        click_state: Option<u32>,
    ) {
        self.set_window_location(ev, local);
        self.set_int_field(ev, FIELD_TARGET_UNIX_PID, i64::from(pid));
        self.set_int_field(ev, FIELD_EVENT_WINDOW_NUMBER, i64::from(wid));
        self.set_int_field(ev, FIELD_WINDOW_UNDER_POINTER, i64::from(wid));
        self.set_int_field(ev, FIELD_WINDOW_UNDER_POINTER_WITH_ACTIVE, i64::from(wid));
        if let Some(clicks) = click_state {
            self.set_int_field(ev, FIELD_MOUSE_CLICK_STATE, i64::from(clicks.max(1)));
        }
    }

    fn stamp_key_pid_fields(&self, ev: &CGEvent, pid: u32, wid: CGWindowID) {
        self.set_int_field(ev, FIELD_TARGET_UNIX_PID, i64::from(pid));
        self.set_int_field(ev, FIELD_EVENT_WINDOW_NUMBER, i64::from(wid));
        self.set_int_field(ev, FIELD_WINDOW_UNDER_POINTER, i64::from(wid));
        self.set_int_field(ev, FIELD_WINDOW_UNDER_POINTER_WITH_ACTIVE, i64::from(wid));
        // Auth message is attached for keyboard events ONLY (§2.1).
        self.attach_key_auth_message(ev);
    }

    /// Dispatch a [`WindowInputEvent`] to `target` in either PID-routed background mode
    /// or HID ("Take control") mode.
    pub fn dispatch_input(
        &self,
        target: InputTarget,
        event: &WindowInputEvent,
    ) -> Result<WindowInputReply, HostError> {
        check_input_allowed(event, HostPlatform::Macos)?;

        let effective_mode = if target.mode == ControlMode::Pid && !self.pid_input_available() {
            ControlMode::Hid
        } else {
            target.mode
        };

        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);

        match effective_mode {
            ControlMode::Pid => self.dispatch_pid(source.as_deref(), target, event),
            ControlMode::Hid => self.dispatch_hid(source.as_deref(), target, event),
        }
    }

    fn dispatch_pid(
        &self,
        source: Option<&CGEventSource>,
        target: InputTarget,
        event: &WindowInputEvent,
    ) -> Result<WindowInputReply, HostError> {
        let InputTarget {
            pid,
            wid,
            bounds,
            degraded_inplace,
            needs_activation,
            ..
        } = target;
        let mut occluded_by_self = None;

        match event {
            WindowInputEvent::Move { x, y } => {
                let local = window_location_point(*x, *y);
                let global = window_local_to_global_point(*x, *y, bounds);
                let ev = CGEvent::new_mouse_event(
                    source,
                    CGEventType::MouseMoved,
                    global,
                    CGMouseButton::Left,
                )
                .ok_or_else(|| HostError::Other("CGEventCreateMouseEvent failed".to_owned()))?;
                self.stamp_mouse_pid_fields(&ev, pid, wid, local, None);
                self.post_to_pid(pid, &ev)?;
            }
            WindowInputEvent::MouseDown {
                x,
                y,
                button,
                click_count,
                modifiers,
            } => {
                let local = window_location_point(*x, *y);
                let global = window_local_to_global_point(*x, *y, bounds);
                if degraded_inplace {
                    occluded_by_self = Some(self.is_point_occluded_by_self(wid, global));
                }
                // `MouseMoved` primer before `Down` (§2.1).
                if let Some(primer) = CGEvent::new_mouse_event(
                    source,
                    CGEventType::MouseMoved,
                    global,
                    CGMouseButton::Left,
                ) {
                    self.stamp_mouse_pid_fields(&primer, pid, wid, local, None);
                    let _ = self.post_to_pid(pid, &primer);
                }
                let (ev_type, cg_btn) = mouse_down_types(*button);
                let ev = CGEvent::new_mouse_event(source, ev_type, global, cg_btn)
                    .ok_or_else(|| HostError::Other("CGEventCreateMouseEvent failed".to_owned()))?;
                CGEvent::set_flags(Some(&ev), modifiers_to_cg_flags(*modifiers));
                self.stamp_mouse_pid_fields(&ev, pid, wid, local, Some(*click_count));
                self.post_to_pid(pid, &ev)?;
            }
            WindowInputEvent::MouseUp {
                x,
                y,
                button,
                click_count,
                modifiers,
            } => {
                let local = window_location_point(*x, *y);
                let global = window_local_to_global_point(*x, *y, bounds);
                let (ev_type, cg_btn) = mouse_up_types(*button);
                let ev = CGEvent::new_mouse_event(source, ev_type, global, cg_btn)
                    .ok_or_else(|| HostError::Other("CGEventCreateMouseEvent failed".to_owned()))?;
                CGEvent::set_flags(Some(&ev), modifiers_to_cg_flags(*modifiers));
                self.stamp_mouse_pid_fields(&ev, pid, wid, local, Some(*click_count));
                self.post_to_pid(pid, &ev)?;
            }
            WindowInputEvent::Scroll {
                x,
                y,
                dx,
                dy,
                pixel_delta,
                modifiers,
            } => {
                let local = window_location_point(*x, *y);
                let global = window_local_to_global_point(*x, *y, bounds);
                // `MouseMoved` primer before `ScrollWheel` (§2.1).
                if let Some(primer) = CGEvent::new_mouse_event(
                    source,
                    CGEventType::MouseMoved,
                    global,
                    CGMouseButton::Left,
                ) {
                    self.stamp_mouse_pid_fields(&primer, pid, wid, local, None);
                    let _ = self.post_to_pid(pid, &primer);
                }
                let ev = build_scroll_event(source, global, *dx, *dy, *pixel_delta, *modifiers)?;
                self.stamp_mouse_pid_fields(&ev, pid, wid, local, None);
                self.post_to_pid(pid, &ev)?;
            }
            WindowInputEvent::KeyDown {
                dom_code,
                text,
                modifiers,
                repeat,
            } => {
                if needs_activation {
                    let _ = self.send_pid_appkit_activation(pid, wid, bounds);
                }
                let keycode = dom_code_to_cg_keycode(dom_code).unwrap_or(0);
                let ev = CGEvent::new_keyboard_event(source, keycode, true).ok_or_else(|| {
                    HostError::Other("CGEventCreateKeyboardEvent failed".to_owned())
                })?;
                CGEvent::set_flags(Some(&ev), modifiers_to_cg_flags(*modifiers));
                if *repeat {
                    self.set_int_field(&ev, FIELD_KEYBOARD_AUTOREPEAT, 1);
                }
                // Apply Unicode text for printable keys when not holding Command/Control.
                if let Some(txt) = text.as_deref()
                    && !txt.is_empty()
                    && !modifiers.meta
                    && !modifiers.ctrl
                {
                    let units: Vec<u16> =
                        txt.encode_utf16().take(MAX_UNICODE_CHUNK_UTF16).collect();
                    if !units.is_empty() {
                        // SAFETY: `units.as_ptr()` points to `units.len()` valid UTF-16 code units.
                        unsafe {
                            CGEvent::keyboard_set_unicode_string(
                                Some(&ev),
                                units.len() as _,
                                units.as_ptr(),
                            );
                        }
                    }
                }
                self.stamp_key_pid_fields(&ev, pid, wid);
                self.post_to_pid(pid, &ev)?;
            }
            WindowInputEvent::KeyUp {
                dom_code,
                modifiers,
            } => {
                let keycode = dom_code_to_cg_keycode(dom_code).unwrap_or(0);
                let ev = CGEvent::new_keyboard_event(source, keycode, false).ok_or_else(|| {
                    HostError::Other("CGEventCreateKeyboardEvent failed".to_owned())
                })?;
                CGEvent::set_flags(Some(&ev), modifiers_to_cg_flags(*modifiers));
                self.stamp_key_pid_fields(&ev, pid, wid);
                self.post_to_pid(pid, &ev)?;
            }
            WindowInputEvent::TypeText { text } => {
                if needs_activation {
                    let _ = self.send_pid_appkit_activation(pid, wid, bounds);
                }
                let utf16: Vec<u16> = text.encode_utf16().collect();
                for chunk in utf16.chunks(MAX_UNICODE_CHUNK_UTF16) {
                    for down in [true, false] {
                        let ev = CGEvent::new_keyboard_event(source, 0, down).ok_or_else(|| {
                            HostError::Other("CGEventCreateKeyboardEvent failed".to_owned())
                        })?;
                        // SAFETY: `chunk` is a valid slice of <= 20 UTF-16 code units.
                        unsafe {
                            CGEvent::keyboard_set_unicode_string(
                                Some(&ev),
                                chunk.len() as _,
                                chunk.as_ptr(),
                            );
                        }
                        self.stamp_key_pid_fields(&ev, pid, wid);
                        self.post_to_pid(pid, &ev)?;
                    }
                }
            }
            WindowInputEvent::Chord { chord } => {
                if needs_activation {
                    let _ = self.send_pid_appkit_activation(pid, wid, bounds);
                }
                let (keycode, mods) = parse_chord_to_macos(chord)?;
                let flags = modifiers_to_cg_flags(mods);
                for down in [true, false] {
                    let ev =
                        CGEvent::new_keyboard_event(source, keycode, down).ok_or_else(|| {
                            HostError::Other("CGEventCreateKeyboardEvent failed".to_owned())
                        })?;
                    CGEvent::set_flags(Some(&ev), flags);
                    self.stamp_key_pid_fields(&ev, pid, wid);
                    self.post_to_pid(pid, &ev)?;
                }
            }
        }

        Ok(WindowInputReply {
            ok: true,
            occluded_by_self,
        })
    }

    fn dispatch_hid(
        &self,
        _source: Option<&CGEventSource>,
        target: InputTarget,
        event: &WindowInputEvent,
    ) -> Result<WindowInputReply, HostError> {
        dispatch_hid_with_poster(target, event, &SystemHidPoster, |wid, global| {
            self.is_point_occluded_by_self(wid, global)
        })
    }
}

/// Resolved HID action ready to post to macOS `HIDEventTap`.
///
/// Pointer and scroll actions carry global Quartz screen coordinates already
/// converted via [`window_local_to_global_point`].
#[derive(Clone, Debug, PartialEq)]
pub enum HidAction {
    /// Post a `MouseMoved` HID event at `global`.
    MouseMove {
        /// Global Quartz screen point.
        global: CGPoint,
    },
    /// Post a mouse-down HID event at `global`.
    MouseDown {
        /// Global Quartz screen point.
        global: CGPoint,
        /// Mouse button pressed.
        button: MouseButton,
        /// Click multiplicity (1 = single, 2 = double, ...).
        click_count: u32,
        /// Active keyboard modifiers.
        modifiers: KeyModifiers,
    },
    /// Post a mouse-up HID event at `global`.
    MouseUp {
        /// Global Quartz screen point.
        global: CGPoint,
        /// Mouse button released.
        button: MouseButton,
        /// Click multiplicity.
        click_count: u32,
        /// Active keyboard modifiers.
        modifiers: KeyModifiers,
    },
    /// Warp hardware cursor to `global` and post a HID scroll-wheel event.
    Scroll {
        /// Global Quartz screen point.
        global: CGPoint,
        /// Horizontal scroll delta.
        dx: f64,
        /// Vertical scroll delta.
        dy: f64,
        /// True when deltas are pixel-precision.
        pixel_delta: bool,
        /// Active keyboard modifiers.
        modifiers: KeyModifiers,
    },
    /// Activate target window and post a HID key-down event.
    KeyDown {
        /// Target process ID.
        pid: u32,
        /// Target `CGWindowID`.
        wid: CGWindowID,
        /// W3C DOM physical key code.
        dom_code: String,
        /// Optional UTF-8 character text produced by the key.
        text: Option<String>,
        /// Active keyboard modifiers.
        modifiers: KeyModifiers,
        /// True when this event is an OS auto-repeat.
        repeat: bool,
    },
    /// Activate target window and post a HID key-up event.
    KeyUp {
        /// Target process ID.
        pid: u32,
        /// Target `CGWindowID`.
        wid: CGWindowID,
        /// W3C DOM physical key code.
        dom_code: String,
        /// Active keyboard modifiers.
        modifiers: KeyModifiers,
    },
    /// Activate target window and type UTF-8 text as HID unicode keyboard events.
    TypeText {
        /// Target process ID.
        pid: u32,
        /// Target `CGWindowID`.
        wid: CGWindowID,
        /// UTF-8 text to type.
        text: String,
    },
    /// Activate target window and post a HID keyboard chord.
    Chord {
        /// Target process ID.
        pid: u32,
        /// Target `CGWindowID`.
        wid: CGWindowID,
        /// Named chord specification string.
        chord: String,
    },
}

/// Seam for posting resolved HID actions to macOS `HIDEventTap` (mocked in unit tests).
pub trait HidEventPoster: Send + Sync {
    /// Post a single resolved [`HidAction`].
    fn post_hid(&self, action: HidAction) -> Result<(), HostError>;
}

/// Real macOS HID poster writing events to `CGEventTapLocation::HIDEventTap`.
pub struct SystemHidPoster;

impl HidEventPoster for SystemHidPoster {
    fn post_hid(&self, action: HidAction) -> Result<(), HostError> {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        let source_ref = source.as_deref();

        match action {
            HidAction::MouseMove { global } => {
                let _ = CGAssociateMouseAndMouseCursorPosition(true);
                let ev = CGEvent::new_mouse_event(
                    source_ref,
                    CGEventType::MouseMoved,
                    global,
                    CGMouseButton::Left,
                )
                .ok_or_else(|| HostError::Other("CGEventCreateMouseEvent failed".to_owned()))?;
                CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
            }
            HidAction::MouseDown {
                global,
                button,
                click_count,
                modifiers,
            } => {
                let _ = CGAssociateMouseAndMouseCursorPosition(true);
                let (ev_type, cg_btn) = mouse_down_types(button);
                let ev = CGEvent::new_mouse_event(source_ref, ev_type, global, cg_btn)
                    .ok_or_else(|| HostError::Other("CGEventCreateMouseEvent failed".to_owned()))?;
                CGEvent::set_flags(Some(&ev), modifiers_to_cg_flags(modifiers));
                CGEvent::set_integer_value_field(
                    Some(&ev),
                    CGEventField(FIELD_MOUSE_CLICK_STATE as u32),
                    i64::from(click_count.max(1)),
                );
                CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
            }
            HidAction::MouseUp {
                global,
                button,
                click_count,
                modifiers,
            } => {
                let _ = CGAssociateMouseAndMouseCursorPosition(true);
                let (ev_type, cg_btn) = mouse_up_types(button);
                let ev = CGEvent::new_mouse_event(source_ref, ev_type, global, cg_btn)
                    .ok_or_else(|| HostError::Other("CGEventCreateMouseEvent failed".to_owned()))?;
                CGEvent::set_flags(Some(&ev), modifiers_to_cg_flags(modifiers));
                CGEvent::set_integer_value_field(
                    Some(&ev),
                    CGEventField(FIELD_MOUSE_CLICK_STATE as u32),
                    i64::from(click_count.max(1)),
                );
                CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
            }
            HidAction::Scroll {
                global,
                dx,
                dy,
                pixel_delta,
                modifiers,
            } => {
                // WindowServer routes HID scroll events to whichever window is under the hardware
                // cursor (ignoring CGEventSetLocation), so warp the cursor to `global` first.
                let _ = CGWarpMouseCursorPosition(global);
                let _ = CGAssociateMouseAndMouseCursorPosition(true);
                let ev = build_scroll_event(source_ref, global, dx, dy, pixel_delta, modifiers)?;
                CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
            }
            HidAction::KeyDown {
                pid,
                wid,
                dom_code,
                text,
                modifiers,
                repeat,
            } => {
                ensure_hid_target_active(pid, wid);
                let keycode = dom_code_to_cg_keycode(&dom_code).unwrap_or(0);
                let ev =
                    CGEvent::new_keyboard_event(source_ref, keycode, true).ok_or_else(|| {
                        HostError::Other("CGEventCreateKeyboardEvent failed".to_owned())
                    })?;
                CGEvent::set_flags(Some(&ev), modifiers_to_cg_flags(modifiers));
                if repeat {
                    CGEvent::set_integer_value_field(
                        Some(&ev),
                        CGEventField(FIELD_KEYBOARD_AUTOREPEAT as u32),
                        1,
                    );
                }
                if let Some(txt) = text.as_deref()
                    && !txt.is_empty()
                    && !modifiers.meta
                    && !modifiers.ctrl
                {
                    let units: Vec<u16> =
                        txt.encode_utf16().take(MAX_UNICODE_CHUNK_UTF16).collect();
                    if !units.is_empty() {
                        // SAFETY: `units` holds valid UTF-16 code units.
                        unsafe {
                            CGEvent::keyboard_set_unicode_string(
                                Some(&ev),
                                units.len() as _,
                                units.as_ptr(),
                            );
                        }
                    }
                }
                CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
            }
            HidAction::KeyUp {
                pid,
                wid,
                dom_code,
                modifiers,
            } => {
                ensure_hid_target_active(pid, wid);
                let keycode = dom_code_to_cg_keycode(&dom_code).unwrap_or(0);
                let ev =
                    CGEvent::new_keyboard_event(source_ref, keycode, false).ok_or_else(|| {
                        HostError::Other("CGEventCreateKeyboardEvent failed".to_owned())
                    })?;
                CGEvent::set_flags(Some(&ev), modifiers_to_cg_flags(modifiers));
                CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
            }
            HidAction::TypeText { pid, wid, text } => {
                ensure_hid_target_active(pid, wid);
                let utf16: Vec<u16> = text.encode_utf16().collect();
                for chunk in utf16.chunks(MAX_UNICODE_CHUNK_UTF16) {
                    for down in [true, false] {
                        let ev =
                            CGEvent::new_keyboard_event(source_ref, 0, down).ok_or_else(|| {
                                HostError::Other("CGEventCreateKeyboardEvent failed".to_owned())
                            })?;
                        // SAFETY: `chunk` is a valid slice of <= 20 UTF-16 code units.
                        unsafe {
                            CGEvent::keyboard_set_unicode_string(
                                Some(&ev),
                                chunk.len() as _,
                                chunk.as_ptr(),
                            );
                        }
                        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
                    }
                }
            }
            HidAction::Chord { pid, wid, chord } => {
                ensure_hid_target_active(pid, wid);
                let (keycode, mods) = parse_chord_to_macos(&chord)?;
                let flags = modifiers_to_cg_flags(mods);
                for down in [true, false] {
                    let ev = CGEvent::new_keyboard_event(source_ref, keycode, down).ok_or_else(
                        || HostError::Other("CGEventCreateKeyboardEvent failed".to_owned()),
                    )?;
                    CGEvent::set_flags(Some(&ev), flags);
                    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
                }
            }
        }

        Ok(())
    }
}

/// Convert window-local logical tile coordinates `(x, y)` into global Quartz screen coordinates.
#[must_use]
pub fn window_local_to_global_point(x: f64, y: f64, bounds: WindowBounds) -> CGPoint {
    CGPoint::new(bounds.x + x, bounds.y + y)
}

/// Pure translation from a [`WindowInputEvent`] + [`InputTarget`] into a resolved [`HidAction`].
#[must_use]
pub fn resolve_hid_action(target: InputTarget, event: &WindowInputEvent) -> HidAction {
    let InputTarget {
        pid, wid, bounds, ..
    } = target;
    match event {
        WindowInputEvent::Move { x, y } => HidAction::MouseMove {
            global: window_local_to_global_point(*x, *y, bounds),
        },
        WindowInputEvent::MouseDown {
            x,
            y,
            button,
            click_count,
            modifiers,
        } => HidAction::MouseDown {
            global: window_local_to_global_point(*x, *y, bounds),
            button: *button,
            click_count: *click_count,
            modifiers: *modifiers,
        },
        WindowInputEvent::MouseUp {
            x,
            y,
            button,
            click_count,
            modifiers,
        } => HidAction::MouseUp {
            global: window_local_to_global_point(*x, *y, bounds),
            button: *button,
            click_count: *click_count,
            modifiers: *modifiers,
        },
        WindowInputEvent::Scroll {
            x,
            y,
            dx,
            dy,
            pixel_delta,
            modifiers,
        } => HidAction::Scroll {
            global: window_local_to_global_point(*x, *y, bounds),
            dx: *dx,
            dy: *dy,
            pixel_delta: *pixel_delta,
            modifiers: *modifiers,
        },
        WindowInputEvent::KeyDown {
            dom_code,
            text,
            modifiers,
            repeat,
        } => HidAction::KeyDown {
            pid,
            wid,
            dom_code: dom_code.clone(),
            text: text.clone(),
            modifiers: *modifiers,
            repeat: *repeat,
        },
        WindowInputEvent::KeyUp {
            dom_code,
            modifiers,
        } => HidAction::KeyUp {
            pid,
            wid,
            dom_code: dom_code.clone(),
            modifiers: *modifiers,
        },
        WindowInputEvent::TypeText { text } => HidAction::TypeText {
            pid,
            wid,
            text: text.clone(),
        },
        WindowInputEvent::Chord { chord } => HidAction::Chord {
            pid,
            wid,
            chord: chord.clone(),
        },
    }
}

/// Resolve and post a HID input event through `poster` (used by both production and unit tests).
pub fn dispatch_hid_with_poster(
    target: InputTarget,
    event: &WindowInputEvent,
    poster: &dyn HidEventPoster,
    occlusion_probe: impl FnOnce(CGWindowID, CGPoint) -> bool,
) -> Result<WindowInputReply, HostError> {
    check_input_allowed(event, HostPlatform::Macos)?;
    let action = resolve_hid_action(target, event);
    let occluded_by_self = match action {
        HidAction::MouseDown { global, .. } if target.degraded_inplace => {
            Some(occlusion_probe(target.wid, global))
        }
        _ => None,
    };
    poster.post_hid(action)?;
    Ok(WindowInputReply {
        ok: true,
        occluded_by_self,
    })
}

/// Window-local top-left DOM coordinates `(x, y)` as the point stamped with `CGEventSetWindowLocation`.
///
/// That SPI takes the Quartz window-local point (origin top-left, same as the DOM and as the global
/// point minus the window origin), NOT AppKit's bottom-left `locationInWindow`: AppKit flips it
/// itself. Flipping here too posts every click on the vertical mirror (`H - y`) of the intended row.
#[must_use]
pub(crate) fn window_location_point(x: f64, y: f64) -> CGPoint {
    CGPoint::new(x, y)
}

/// Ensure the target app/window is frontmost before posting HID keyboard events, since
/// WindowServer always delivers HID keystrokes to the frontmost application.
fn ensure_hid_target_active(pid: u32, wid: CGWindowID) {
    if pid == 0 {
        return;
    }
    let front_pid = NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map(|app| app.processIdentifier() as u32);
    if front_pid != Some(pid) {
        crate::macos::ax_resize::activate_app(pid);
        let _ = crate::macos::ax_resize::raise_window(pid, wid);
    }
}

fn mouse_down_types(button: MouseButton) -> (CGEventType, CGMouseButton) {
    match button {
        MouseButton::Left => (CGEventType::LeftMouseDown, CGMouseButton::Left),
        MouseButton::Right => (CGEventType::RightMouseDown, CGMouseButton::Right),
        MouseButton::Middle => (CGEventType::OtherMouseDown, CGMouseButton::Center),
    }
}

fn mouse_up_types(button: MouseButton) -> (CGEventType, CGMouseButton) {
    match button {
        MouseButton::Left => (CGEventType::LeftMouseUp, CGMouseButton::Left),
        MouseButton::Right => (CGEventType::RightMouseUp, CGMouseButton::Right),
        MouseButton::Middle => (CGEventType::OtherMouseUp, CGMouseButton::Center),
    }
}

fn build_scroll_event(
    source: Option<&CGEventSource>,
    global: CGPoint,
    dx: f64,
    dy: f64,
    pixel_delta: bool,
    modifiers: KeyModifiers,
) -> Result<CFRetained<CGEvent>, HostError> {
    let units = if pixel_delta {
        CGScrollEventUnit::Pixel
    } else {
        CGScrollEventUnit::Line
    };
    // DOM WheelEvent has positive dy = scroll down, while macOS CGEvent scroll wheel
    // uses negative wheel1 = scroll down and negative wheel2 = scroll right.
    let wheel1 = (-dy)
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let wheel2 = (-dx)
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let ev = CGEvent::new_scroll_wheel_event2(source, units, 2, wheel1, wheel2, 0)
        .ok_or_else(|| HostError::Other("CGEventCreateScrollWheelEvent2 failed".to_owned()))?;
    CGEvent::set_location(Some(&ev), global);
    CGEvent::set_flags(Some(&ev), modifiers_to_cg_flags(modifiers));
    Ok(ev)
}

/// Convert [`KeyModifiers`] to macOS `CGEventFlags`.
#[must_use]
pub fn modifiers_to_cg_flags(mods: KeyModifiers) -> CGEventFlags {
    let mut bits = 0u64;
    if mods.shift {
        bits |= CGEventFlags::MaskShift.0;
    }
    if mods.ctrl {
        bits |= CGEventFlags::MaskControl.0;
    }
    if mods.alt {
        bits |= CGEventFlags::MaskAlternate.0;
    }
    if mods.meta {
        bits |= CGEventFlags::MaskCommand.0;
    }
    CGEventFlags(bits)
}

/// Map a W3C DOM `KeyboardEvent.code` string to a macOS US ANSI `CGKeyCode` (`u16`).
#[must_use]
pub fn dom_code_to_cg_keycode(code: &str) -> Option<CGKeyCode> {
    let kc: u16 = match code {
        // Letters (US ANSI kVK_ANSI_*)
        "KeyA" => 0x00,
        "KeyS" => 0x01,
        "KeyD" => 0x02,
        "KeyF" => 0x03,
        "KeyH" => 0x04,
        "KeyG" => 0x05,
        "KeyZ" => 0x06,
        "KeyX" => 0x07,
        "KeyC" => 0x08,
        "KeyV" => 0x09,
        "KeyB" => 0x0B,
        "KeyQ" => 0x0C,
        "KeyW" => 0x0D,
        "KeyE" => 0x0E,
        "KeyR" => 0x0F,
        "KeyY" => 0x10,
        "KeyT" => 0x11,
        "KeyO" => 0x1F,
        "KeyU" => 0x20,
        "KeyI" => 0x22,
        "KeyP" => 0x23,
        "KeyL" => 0x25,
        "KeyJ" => 0x26,
        "KeyK" => 0x28,
        "KeyN" => 0x2D,
        "KeyM" => 0x2E,

        // Top-row digits
        "Digit1" => 0x12,
        "Digit2" => 0x13,
        "Digit3" => 0x14,
        "Digit4" => 0x15,
        "Digit6" => 0x16,
        "Digit5" => 0x17,
        "Digit9" => 0x19,
        "Digit7" => 0x1A,
        "Digit8" => 0x1C,
        "Digit0" => 0x1D,

        // Punctuation
        "Equal" => 0x18,
        "Minus" => 0x1B,
        "BracketRight" => 0x1E,
        "BracketLeft" => 0x21,
        "Quote" => 0x27,
        "Semicolon" => 0x29,
        "Backslash" | "IntlBackslash" => 0x2A,
        "Comma" => 0x2B,
        "Slash" => 0x2C,
        "Period" => 0x2F,
        "Backquote" => 0x32,

        // Control / navigation / editing
        "Enter" => 0x24,
        "Tab" => 0x30,
        "Space" => 0x31,
        "Backspace" => 0x33,
        "Escape" => 0x35,
        "Delete" => 0x75, // kVK_ForwardDelete
        "Home" => 0x73,
        "End" => 0x77,
        "PageUp" => 0x74,
        "PageDown" => 0x79,
        "ArrowLeft" => 0x7B,
        "ArrowRight" => 0x7C,
        "ArrowDown" => 0x7D,
        "ArrowUp" => 0x7E,
        "Help" | "Insert" => 0x72,

        // Modifiers
        "MetaLeft" | "OSLeft" => 0x37,
        "MetaRight" | "OSRight" => 0x36,
        "ShiftLeft" => 0x38,
        "CapsLock" => 0x39,
        "AltLeft" => 0x3A,
        "ControlLeft" => 0x3B,
        "ShiftRight" => 0x3C,
        "AltRight" => 0x3D,
        "ControlRight" => 0x3E,
        "Fn" => 0x3F,

        // Function keys
        "F1" => 0x7A,
        "F2" => 0x78,
        "F3" => 0x63,
        "F4" => 0x76,
        "F5" => 0x60,
        "F6" => 0x61,
        "F7" => 0x62,
        "F8" => 0x64,
        "F9" => 0x65,
        "F10" => 0x6D,
        "F11" => 0x67,
        "F12" => 0x6F,
        "F13" => 0x69,
        "F14" => 0x6B,
        "F15" => 0x71,
        "F16" => 0x6A,
        "F17" => 0x40,
        "F18" => 0x4F,
        "F19" => 0x50,
        "F20" => 0x5A,

        // Numpad
        "NumpadDecimal" => 0x41,
        "NumpadMultiply" => 0x43,
        "NumpadAdd" => 0x45,
        "NumLock" => 0x47,
        "NumpadDivide" => 0x4B,
        "NumpadEnter" => 0x4C,
        "NumpadSubtract" => 0x4E,
        "NumpadEqual" => 0x51,
        "Numpad0" => 0x52,
        "Numpad1" => 0x53,
        "Numpad2" => 0x54,
        "Numpad3" => 0x55,
        "Numpad4" => 0x56,
        "Numpad5" => 0x57,
        "Numpad6" => 0x58,
        "Numpad7" => 0x59,
        "Numpad8" => 0x5B,
        "Numpad9" => 0x5C,

        _ => return None,
    };
    Some(kc)
}

/// Parse a chord string like `"cmd+c"`, `"esc"`, `"ctrl+shift+z"` into `(CGKeyCode, KeyModifiers)`.
pub fn parse_chord_to_macos(chord: &str) -> Result<(CGKeyCode, KeyModifiers), HostError> {
    let mut mods = KeyModifiers::default();
    let mut key_token: Option<String> = None;

    for raw in chord.split('+') {
        let part = raw.trim().to_ascii_lowercase();
        if part.is_empty() {
            continue;
        }
        match part.as_str() {
            "shift" => mods.shift = true,
            "ctrl" | "control" => mods.ctrl = true,
            "alt" | "opt" | "option" => mods.alt = true,
            "cmd" | "command" | "meta" | "super" | "win" => mods.meta = true,
            other => key_token = Some(other.to_owned()),
        }
    }

    let token = key_token
        .as_deref()
        .ok_or_else(|| HostError::Other(format!("chord {chord:?} has no key")))?;

    let dom_code: String = if token.len() == 1 {
        let ch = token.as_bytes()[0];
        if ch.is_ascii_alphabetic() {
            format!("Key{}", (ch as char).to_ascii_uppercase())
        } else if ch.is_ascii_digit() {
            format!("Digit{}", ch as char)
        } else {
            match ch as char {
                '-' => "Minus".to_owned(),
                '=' => "Equal".to_owned(),
                '[' => "BracketLeft".to_owned(),
                ']' => "BracketRight".to_owned(),
                '\\' => "Backslash".to_owned(),
                ';' => "Semicolon".to_owned(),
                '\'' => "Quote".to_owned(),
                '`' => "Backquote".to_owned(),
                ',' => "Comma".to_owned(),
                '.' => "Period".to_owned(),
                '/' => "Slash".to_owned(),
                _ => token.to_owned(),
            }
        }
    } else {
        match token {
            "esc" | "escape" => "Escape".to_owned(),
            "enter" | "return" => "Enter".to_owned(),
            "tab" => "Tab".to_owned(),
            "space" | "spacebar" => "Space".to_owned(),
            "bs" | "backspace" => "Backspace".to_owned(),
            "del" | "delete" | "forwarddelete" => "Delete".to_owned(),
            "up" | "arrowup" => "ArrowUp".to_owned(),
            "down" | "arrowdown" => "ArrowDown".to_owned(),
            "left" | "arrowleft" => "ArrowLeft".to_owned(),
            "right" | "arrowright" => "ArrowRight".to_owned(),
            "home" => "Home".to_owned(),
            "end" => "End".to_owned(),
            "pageup" | "pgup" => "PageUp".to_owned(),
            "pagedown" | "pgdn" => "PageDown".to_owned(),
            other if other.starts_with('f') && other[1..].bytes().all(|b| b.is_ascii_digit()) => {
                other.to_ascii_uppercase()
            }
            other => other.to_owned(),
        }
    };

    let kc = dom_code_to_cg_keycode(&dom_code).ok_or_else(|| {
        HostError::Other(format!("unrecognized key {token:?} in chord {chord:?}"))
    })?;
    Ok((kc, mods))
}

// ---------------------------------------------------------------------------
// FocusGuard — NSWorkspaceDidActivateApplicationNotification observer (§2.1)
// ---------------------------------------------------------------------------

struct FocusGuardState {
    watched_pids: HashSet<u32>,
    last_input_at: Option<Instant>,
    last_reactivated_at: Option<Instant>,
}

static FOCUS_GUARD_STATE: OnceLock<Mutex<FocusGuardState>> = OnceLock::new();

fn focus_guard_state() -> &'static Mutex<FocusGuardState> {
    FOCUS_GUARD_STATE.get_or_init(|| {
        Mutex::new(FocusGuardState {
            watched_pids: HashSet::new(),
            last_input_at: None,
            last_reactivated_at: None,
        })
    })
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "TheuthWinstreamFocusGuardObserver"]
    #[ivars = ()]
    struct FocusGuardObserver;

    impl FocusGuardObserver {
        #[unsafe(method(onAppActivated:))]
        fn on_app_activated(&self, notif: &NSNotification) {
            handle_app_activated(notif);
        }
    }
);

impl FocusGuardObserver {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        // SAFETY: `NSObject`'s `init` takes no arguments and initializes the allocated object.
        unsafe { msg_send![super(this), init] }
    }
}

fn handle_app_activated(notif: &NSNotification) {
    let Some(user_info) = notif.userInfo() else {
        return;
    };
    // SAFETY: `NSWorkspaceApplicationKey` is a static `NSString` constant in AppKit.
    let key = unsafe { NSWorkspaceApplicationKey };
    let Some(app_obj) = user_info.objectForKey(key) else {
        return;
    };
    let Ok(app) = app_obj.downcast::<NSRunningApplication>() else {
        return;
    };
    let activated_pid = app.processIdentifier() as u32;
    let my_pid = std::process::id();
    if activated_pid == my_pid {
        return;
    }

    let should_reclaim = {
        let mut st = focus_guard_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let watched = st.watched_pids.contains(&activated_pid);
        let recent_input = st
            .last_input_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(600));
        let cooled_down = st
            .last_reactivated_at
            .is_none_or(|t| t.elapsed() > Duration::from_millis(250));
        if watched && recent_input && cooled_down {
            st.last_reactivated_at = Some(Instant::now());
            true
        } else {
            false
        }
    };

    if should_reclaim {
        tracing::debug!(
            activated_pid,
            "FocusGuard: reclaiming focus after background input triggered self-activation"
        );
        let me = NSRunningApplication::currentApplication();
        #[allow(deprecated)]
        let _ = me.activateWithOptions(
            objc2_app_kit::NSApplicationActivationOptions::ActivateIgnoringOtherApps,
        );
    }
}

/// Process-wide observer keeping `theuth` frontmost if a PID-driven target window
/// tries to self-activate during same-Mac background input (§2.1).
pub struct FocusGuard {
    observer: Option<usize>,
}

// SAFETY: The observer is registered once and removed via NSNotificationCenter on Drop.
unsafe impl Send for FocusGuard {}
unsafe impl Sync for FocusGuard {}

impl FocusGuard {
    /// Install the `NSWorkspaceDidActivateApplicationNotification` observer.
    #[must_use]
    pub fn install() -> Self {
        let obs = FocusGuardObserver::new();
        let ws = NSWorkspace::sharedWorkspace();
        let center = ws.notificationCenter();
        // SAFETY: `NSWorkspaceDidActivateApplicationNotification` is a valid AppKit constant
        // and `onAppActivated:` matches our `define_class!` method.
        unsafe {
            center.addObserver_selector_name_object(
                &obs,
                sel!(onAppActivated:),
                Some(NSWorkspaceDidActivateApplicationNotification),
                None,
            );
        }
        let raw = Retained::into_raw(obs) as usize;
        Self {
            observer: Some(raw),
        }
    }

    /// Begin watching `pid` while it is streamed in background PID mode.
    pub fn watch_pid(&self, pid: u32) {
        let mut st = focus_guard_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        st.watched_pids.insert(pid);
    }

    /// Stop watching `pid` when its stream closes or switches to HID/pop-out.
    pub fn unwatch_pid(&self, pid: u32) {
        let mut st = focus_guard_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        st.watched_pids.remove(&pid);
    }

    /// Mark that background PID input was just delivered so `FocusGuard` knows
    /// any immediate activation of a watched PID was caused by our synthetic input
    /// (not by the human clicking that app in the Dock).
    pub fn note_background_input(&self) {
        let mut st = focus_guard_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        st.last_input_at = Some(Instant::now());
    }
}

impl Drop for FocusGuard {
    fn drop(&mut self) {
        if let Some(raw) = self.observer.take()
            && let Some(nn) = NonNull::new(raw as *mut FocusGuardObserver)
        {
            // SAFETY: Matches `Retained::into_raw` in `install()`.
            let obs = unsafe { Retained::from_raw(nn.as_ptr()) };
            if let Some(obs) = obs {
                let ws = NSWorkspace::sharedWorkspace();
                let center = ws.notificationCenter();
                // SAFETY: Removing the observer we registered in `install()`.
                unsafe { center.removeObserver(&obs) };
            }
        }
        let mut st = focus_guard_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        st.watched_pids.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dom_code_mapping_covers_core_keys() {
        assert_eq!(dom_code_to_cg_keycode("KeyA"), Some(0x00));
        assert_eq!(dom_code_to_cg_keycode("KeyZ"), Some(0x06));
        assert_eq!(dom_code_to_cg_keycode("Digit0"), Some(0x1D));
        assert_eq!(dom_code_to_cg_keycode("Enter"), Some(0x24));
        assert_eq!(dom_code_to_cg_keycode("Escape"), Some(0x35));
        assert_eq!(dom_code_to_cg_keycode("Tab"), Some(0x30));
        assert_eq!(dom_code_to_cg_keycode("Space"), Some(0x31));
        assert_eq!(dom_code_to_cg_keycode("Backspace"), Some(0x33));
        assert_eq!(dom_code_to_cg_keycode("Delete"), Some(0x75));
        assert_eq!(dom_code_to_cg_keycode("ArrowUp"), Some(0x7E));
        assert_eq!(dom_code_to_cg_keycode("ArrowDown"), Some(0x7D));
        assert_eq!(dom_code_to_cg_keycode("ArrowLeft"), Some(0x7B));
        assert_eq!(dom_code_to_cg_keycode("ArrowRight"), Some(0x7C));
        assert_eq!(dom_code_to_cg_keycode("F1"), Some(0x7A));
        assert_eq!(dom_code_to_cg_keycode("F12"), Some(0x6F));
        assert_eq!(dom_code_to_cg_keycode("UnknownKey"), None);
    }

    #[test]
    fn chord_parser_handles_macos_send_keys_and_refusals() {
        let (kc, mods) = parse_chord_to_macos("cmd+c").unwrap();
        assert_eq!(kc, 0x08);
        assert!(mods.meta && !mods.ctrl && !mods.shift && !mods.alt);

        let (kc_tab, mods_tab) = parse_chord_to_macos("cmd+tab").unwrap();
        assert_eq!(kc_tab, 0x30);
        assert!(mods_tab.meta);

        let (kc_esc, mods_esc) = parse_chord_to_macos("esc").unwrap();
        assert_eq!(kc_esc, 0x35);
        assert!(!mods_esc.meta && !mods_esc.ctrl);

        // Dangerous chords must be refused before dispatch.
        for bad in ["cmd+q", "cmd+shift+q", "cmd+opt+esc", "ctrl+alt+del"] {
            let ev = WindowInputEvent::Chord {
                chord: bad.to_owned(),
            };
            assert!(
                matches!(
                    check_input_allowed(&ev, HostPlatform::Macos),
                    Err(HostError::RefusedInput(_))
                ),
                "expected refusal for {bad}"
            );
        }
    }

    #[test]
    fn skylight_probe_is_graceful() {
        // Must never panic regardless of macOS version / sandbox.
        let sl = SkyLight::global();
        let _ = sl.pid_input_available();
    }

    #[test]
    fn pid_window_location_is_the_click_point_not_its_vertical_mirror() {
        // Trackpad cursor at y fraction 0.2 and 0.85 of a 600 pt window (and a mirror-symmetric 0.5):
        // the window location stamped on a PID-routed event is the Quartz window-local point, i.e.
        // the global click point minus the window origin. `H - y` lands the click on the mirror row.
        let bounds = WindowBounds {
            x: 1920.0,
            y: 1080.0,
            width: 800.0,
            height: 600.0,
        };
        for (x, y) in [(125.0, 120.0), (125.0, 510.0), (125.0, 300.0)] {
            let global = window_local_to_global_point(x, y, bounds);
            let local = window_location_point(x, y);
            assert_eq!(local.x, global.x - bounds.x, "x at y={y}");
            assert_eq!(local.y, global.y - bounds.y, "y at y={y}");
        }
    }
}
