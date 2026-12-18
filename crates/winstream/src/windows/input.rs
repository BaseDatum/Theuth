//! Windows 10/11 input injection (`PostMessageW` background mode for classic
//! Win32 windows + `SendInput` HID "Take control" mode with `VIRTUALDESK`
//! normalization and Set-1 scan codes), window-class classifier, and
//! `EVENT_SYSTEM_FOREGROUND` `FocusGuard` (design 240 §2.0, §2.1, §5).

use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

use tracing::debug;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE,
    MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
    MOUSEINPUT, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, ChildWindowFromPointEx,
    DispatchMessageW, EVENT_SYSTEM_FOREGROUND, GetForegroundWindow, GetMessageW, GetSystemMetrics,
    GetWindowThreadProcessId, MSG, PM_NOREMOVE, PeekMessageW, PostMessageW, PostThreadMessageW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SetForegroundWindow, TranslateMessage, WHEEL_DELTA, WINEVENT_OUTOFCONTEXT, WM_CHAR, WM_KEYDOWN,
    WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDBLCLK,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_USER,
};

use crate::host::{
    ControlMode, HostError, HostPlatform, KeyModifiers, MouseButton, WindowInputEvent,
    WindowInputReply, check_input_allowed,
};
use crate::windows::resize::{get_extended_frame_bounds, window_dpi_scale};

const MK_LBUTTON: usize = 0x0001;
const MK_RBUTTON: usize = 0x0002;
const MK_SHIFT: usize = 0x0004;
const MK_CONTROL: usize = 0x0008;
const MK_MBUTTON: usize = 0x0010;

/// Approximate pixels per single mouse-wheel detent when converting DOM pixel deltas.
const PIXELS_PER_WHEEL_DETENT: f64 = 100.0;

/// Classify whether a Windows window supports best-effort `PostMessageW` background input.
///
/// Chromium/Electron (`Chrome_WidgetWin_*`), UWP/WinUI (`ApplicationFrameWindow`,
/// `Windows.UI.Core.CoreWindow`), Firefox (`MozillaWindowClass`), Windows Terminal XAML islands,
/// and common Raw Input / DirectInput game engines ignore or misroute `PostMessageW` and must
/// report `capabilities.background_input = false` so the pane defaults to `ControlMode::Hid`
/// (`SendInput`) (§2.0, §2.1, §5).
#[must_use]
pub fn classify_background_input(class_name: &str, process_name: &str) -> bool {
    let cls = class_name.trim();
    let proc_lower = process_name.trim().to_ascii_lowercase();

    // Chromium / Electron / Edge / VS Code / Chrome / Brave / Discord / Slack
    if cls.starts_with("Chrome_WidgetWin_")
        || cls.eq_ignore_ascii_case("Chrome_RenderWidgetHostHWND")
        || cls.eq_ignore_ascii_case("Intermediate D3D Window")
    {
        return false;
    }

    // UWP / WinUI / XAML / Store apps / Windows Terminal
    if cls.eq_ignore_ascii_case("ApplicationFrameWindow")
        || cls.eq_ignore_ascii_case("Windows.UI.Core.CoreWindow")
        || cls.starts_with("WinUIDesktopWin32WindowClass")
        || cls.eq_ignore_ascii_case("CASCADIA_HOSTING_WINDOW_CLASS")
    {
        return false;
    }

    // Firefox / Gecko
    if cls.eq_ignore_ascii_case("MozillaWindowClass") || cls.starts_with("Mozilla") {
        return false;
    }

    // Raw Input / DirectInput / SDL / Unity / Unreal / GLFW / Source / Riot games
    if matches!(
        cls,
        "UnityWndClass"
            | "UnrealWindow"
            | "SDL_app"
            | "GLFW30"
            | "Valve001"
            | "RiotWindowClass"
            | "CryENGINE"
            | "Direct3DWindowClass"
    ) {
        return false;
    }

    // Secondary safeguard by process name for known Electron/Chromium/browser hosts.
    if matches!(
        proc_lower.as_str(),
        "chrome"
            | "msedge"
            | "brave"
            | "opera"
            | "vivaldi"
            | "firefox"
            | "code"
            | "code - insiders"
            | "electron"
            | "discord"
            | "slack"
            | "teams"
            | "ms-teams"
            | "spotify"
            | "windowsterminal"
    ) {
        return false;
    }

    true
}

/// Normalize physical virtual-desktop screen coordinates `(screen_x, screen_y)` onto
/// `SendInput`'s `0..=65535` `MOUSEEVENTF_VIRTUALDESK` range.
#[must_use]
pub fn normalize_virtual_desktop(
    screen_x: i32,
    screen_y: i32,
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
) -> (i32, i32) {
    let norm = |coord: i32, origin: i32, span: i32| -> i32 {
        if span <= 1 {
            return 0;
        }
        let rel = i64::from(coord) - i64::from(origin);
        let denom = i64::from(span - 1);
        let scaled = (rel * 65535 + denom / 2) / denom;
        scaled.clamp(0, 65535) as i32
    };
    (norm(screen_x, vx, vw), norm(screen_y, vy, vh))
}

/// Map a W3C DOM `KeyboardEvent.code` string to `(set1_scancode, is_extended)`.
#[must_use]
pub fn dom_code_to_scancode(dom_code: &str) -> Option<(u16, bool)> {
    let pair = match dom_code {
        "Escape" => (0x01, false),
        "Digit1" => (0x02, false),
        "Digit2" => (0x03, false),
        "Digit3" => (0x04, false),
        "Digit4" => (0x05, false),
        "Digit5" => (0x06, false),
        "Digit6" => (0x07, false),
        "Digit7" => (0x08, false),
        "Digit8" => (0x09, false),
        "Digit9" => (0x0A, false),
        "Digit0" => (0x0B, false),
        "Minus" => (0x0C, false),
        "Equal" => (0x0D, false),
        "Backspace" => (0x0E, false),
        "Tab" => (0x0F, false),
        "KeyQ" => (0x10, false),
        "KeyW" => (0x11, false),
        "KeyE" => (0x12, false),
        "KeyR" => (0x13, false),
        "KeyT" => (0x14, false),
        "KeyY" => (0x15, false),
        "KeyU" => (0x16, false),
        "KeyI" => (0x17, false),
        "KeyO" => (0x18, false),
        "KeyP" => (0x19, false),
        "BracketLeft" => (0x1A, false),
        "BracketRight" => (0x1B, false),
        "Enter" => (0x1C, false),
        "ControlLeft" => (0x1D, false),
        "KeyA" => (0x1E, false),
        "KeyS" => (0x1F, false),
        "KeyD" => (0x20, false),
        "KeyF" => (0x21, false),
        "KeyG" => (0x22, false),
        "KeyH" => (0x23, false),
        "KeyJ" => (0x24, false),
        "KeyK" => (0x25, false),
        "KeyL" => (0x26, false),
        "Semicolon" => (0x27, false),
        "Quote" => (0x28, false),
        "Backquote" => (0x29, false),
        "ShiftLeft" => (0x2A, false),
        "Backslash" => (0x2B, false),
        "KeyZ" => (0x2C, false),
        "KeyX" => (0x2D, false),
        "KeyC" => (0x2E, false),
        "KeyV" => (0x2F, false),
        "KeyB" => (0x30, false),
        "KeyN" => (0x31, false),
        "KeyM" => (0x32, false),
        "Comma" => (0x33, false),
        "Period" => (0x34, false),
        "Slash" => (0x35, false),
        "ShiftRight" => (0x36, false),
        "NumpadMultiply" => (0x37, false),
        "AltLeft" => (0x38, false),
        "Space" => (0x39, false),
        "CapsLock" => (0x3A, false),
        "F1" => (0x3B, false),
        "F2" => (0x3C, false),
        "F3" => (0x3D, false),
        "F4" => (0x3E, false),
        "F5" => (0x3F, false),
        "F6" => (0x40, false),
        "F7" => (0x41, false),
        "F8" => (0x42, false),
        "F9" => (0x43, false),
        "F10" => (0x44, false),
        "NumLock" => (0x45, true),
        "ScrollLock" => (0x46, false),
        "Numpad7" => (0x47, false),
        "Numpad8" => (0x48, false),
        "Numpad9" => (0x49, false),
        "NumpadSubtract" => (0x4A, false),
        "Numpad4" => (0x4B, false),
        "Numpad5" => (0x4C, false),
        "Numpad6" => (0x4D, false),
        "NumpadAdd" => (0x4E, false),
        "Numpad1" => (0x4F, false),
        "Numpad2" => (0x50, false),
        "Numpad3" => (0x51, false),
        "Numpad0" => (0x52, false),
        "NumpadDecimal" => (0x53, false),
        "IntlBackslash" => (0x56, false),
        "F11" => (0x57, false),
        "F12" => (0x58, false),
        "F13" => (0x64, false),
        "F14" => (0x65, false),
        "F15" => (0x66, false),
        "F16" => (0x67, false),
        "F17" => (0x68, false),
        "F18" => (0x69, false),
        "F19" => (0x6A, false),
        "F20" => (0x6B, false),
        "F21" => (0x6C, false),
        "F22" => (0x6D, false),
        "F23" => (0x6E, false),
        "F24" => (0x76, false),
        // Extended Set-1 keys (0xE0 prefix)
        "NumpadEnter" => (0x1C, true),
        "ControlRight" => (0x1D, true),
        "NumpadDivide" => (0x35, true),
        "PrintScreen" => (0x37, true),
        "AltRight" => (0x38, true),
        "Home" => (0x47, true),
        "ArrowUp" => (0x48, true),
        "PageUp" => (0x49, true),
        "ArrowLeft" => (0x4B, true),
        "ArrowRight" => (0x4D, true),
        "End" => (0x4F, true),
        "ArrowDown" => (0x50, true),
        "PageDown" => (0x51, true),
        "Insert" => (0x52, true),
        "Delete" => (0x53, true),
        "MetaLeft" => (0x5B, true),
        "MetaRight" => (0x5C, true),
        "ContextMenu" => (0x5D, true),
        "Pause" => (0x45, false),
        _ => return None,
    };
    Some(pair)
}

/// Map a W3C DOM `KeyboardEvent.code` string to a Windows Virtual-Key (`VK_*`) code for `WM_KEYDOWN`/`WM_KEYUP`.
#[must_use]
pub fn dom_code_to_vk(dom_code: &str) -> Option<u16> {
    if let Some(letter) = dom_code.strip_prefix("Key") {
        let bytes = letter.as_bytes();
        if bytes.len() == 1 && bytes[0].is_ascii_uppercase() {
            return Some(u16::from(bytes[0]));
        }
    }
    if let Some(digit) = dom_code.strip_prefix("Digit") {
        let bytes = digit.as_bytes();
        if bytes.len() == 1 && bytes[0].is_ascii_digit() {
            return Some(u16::from(bytes[0]));
        }
    }
    let vk = match dom_code {
        "Backspace" => 0x08,
        "Tab" => 0x09,
        "Enter" | "NumpadEnter" => 0x0D,
        "ShiftLeft" | "ShiftRight" => 0x10,
        "ControlLeft" | "ControlRight" => 0x11,
        "AltLeft" | "AltRight" => 0x12,
        "Pause" => 0x13,
        "CapsLock" => 0x14,
        "Escape" => 0x1B,
        "Space" => 0x20,
        "PageUp" => 0x21,
        "PageDown" => 0x22,
        "End" => 0x23,
        "Home" => 0x24,
        "ArrowLeft" => 0x25,
        "ArrowUp" => 0x26,
        "ArrowRight" => 0x27,
        "ArrowDown" => 0x28,
        "PrintScreen" => 0x2C,
        "Insert" => 0x2D,
        "Delete" => 0x2E,
        "MetaLeft" => 0x5B,
        "MetaRight" => 0x5C,
        "ContextMenu" => 0x5D,
        "Numpad0" => 0x60,
        "Numpad1" => 0x61,
        "Numpad2" => 0x62,
        "Numpad3" => 0x63,
        "Numpad4" => 0x64,
        "Numpad5" => 0x65,
        "Numpad6" => 0x66,
        "Numpad7" => 0x67,
        "Numpad8" => 0x68,
        "Numpad9" => 0x69,
        "NumpadMultiply" => 0x6A,
        "NumpadAdd" => 0x6B,
        "NumpadSubtract" => 0x6D,
        "NumpadDecimal" => 0x6E,
        "NumpadDivide" => 0x6F,
        "F1" => 0x70,
        "F2" => 0x71,
        "F3" => 0x72,
        "F4" => 0x73,
        "F5" => 0x74,
        "F6" => 0x75,
        "F7" => 0x76,
        "F8" => 0x77,
        "F9" => 0x78,
        "F10" => 0x79,
        "F11" => 0x7A,
        "F12" => 0x7B,
        "F13" => 0x7C,
        "F14" => 0x7D,
        "F15" => 0x7E,
        "F16" => 0x7F,
        "F17" => 0x80,
        "F18" => 0x81,
        "F19" => 0x82,
        "F20" => 0x83,
        "F21" => 0x84,
        "F22" => 0x85,
        "F23" => 0x86,
        "F24" => 0x87,
        "NumLock" => 0x90,
        "ScrollLock" => 0x91,
        "Semicolon" => 0xBA,
        "Equal" => 0xBB,
        "Comma" => 0xBC,
        "Minus" => 0xBD,
        "Period" => 0xBE,
        "Slash" => 0xBF,
        "Backquote" => 0xC0,
        "BracketLeft" => 0xDB,
        "Backslash" | "IntlBackslash" => 0xDC,
        "BracketRight" => 0xDD,
        "Quote" => 0xDE,
        _ => return None,
    };
    Some(vk)
}

/// Parse a textual chord string (e.g. `"ctrl+c"`, `"alt+tab"`, `"alt+f4"`, `"esc"`)
/// into `(KeyModifiers, dom_code)`.
#[must_use]
pub fn parse_chord_to_dom(chord: &str) -> Option<(KeyModifiers, String)> {
    let mut mods = KeyModifiers::default();
    let mut key: Option<String> = None;

    for raw in chord.split('+') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let lower = token.to_ascii_lowercase();
        match lower.as_str() {
            "shift" => mods.shift = true,
            "ctrl" | "control" => mods.ctrl = true,
            "alt" | "opt" | "option" => mods.alt = true,
            "cmd" | "command" | "meta" | "super" | "win" | "windows" => mods.meta = true,
            _ => {
                key = Some(chord_token_to_dom_code(token));
            }
        }
    }

    key.map(|k| (mods, k))
}

fn chord_token_to_dom_code(token: &str) -> String {
    let lower = token.to_ascii_lowercase();
    if lower.len() == 1 {
        let ch = lower.as_bytes()[0];
        if ch.is_ascii_lowercase() {
            return format!("Key{}", (ch as char).to_ascii_uppercase());
        }
        if ch.is_ascii_digit() {
            return format!("Digit{}", ch as char);
        }
    }
    match lower.as_str() {
        "esc" | "escape" => "Escape".to_owned(),
        "tab" => "Tab".to_owned(),
        "enter" | "return" => "Enter".to_owned(),
        "space" | " " => "Space".to_owned(),
        "bs" | "backspace" => "Backspace".to_owned(),
        "del" | "delete" | "forwarddelete" => "Delete".to_owned(),
        "ins" | "insert" => "Insert".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "pageup" | "pgup" => "PageUp".to_owned(),
        "pagedown" | "pgdn" => "PageDown".to_owned(),
        "up" | "arrowup" => "ArrowUp".to_owned(),
        "down" | "arrowdown" => "ArrowDown".to_owned(),
        "left" | "arrowleft" => "ArrowLeft".to_owned(),
        "right" | "arrowright" => "ArrowRight".to_owned(),
        "f1" => "F1".to_owned(),
        "f2" => "F2".to_owned(),
        "f3" => "F3".to_owned(),
        "f4" => "F4".to_owned(),
        "f5" => "F5".to_owned(),
        "f6" => "F6".to_owned(),
        "f7" => "F7".to_owned(),
        "f8" => "F8".to_owned(),
        "f9" => "F9".to_owned(),
        "f10" => "F10".to_owned(),
        "f11" => "F11".to_owned(),
        "f12" => "F12".to_owned(),
        _ => token.to_owned(),
    }
}

/// Dispatch a [`WindowInputEvent`] to `hwnd` using either background `PostMessageW`
/// (`ControlMode::Pid`) or global hardware `SendInput` (`ControlMode::Hid`).
///
/// Enforces the Windows refused-chord policy (`ctrl+alt+del`, `win+l`) unconditionally.
pub fn dispatch_input(
    hwnd: HWND,
    mode: ControlMode,
    event: WindowInputEvent,
    occluded_by_self: Option<bool>,
) -> Result<WindowInputReply, HostError> {
    check_input_allowed(&event, HostPlatform::Windows)?;

    match mode {
        ControlMode::Pid => dispatch_post_message(hwnd, &event)?,
        ControlMode::Hid => dispatch_send_input(hwnd, &event)?,
    }

    Ok(WindowInputReply {
        ok: true,
        occluded_by_self,
    })
}

/// Convert window-local logical `(x, y)` to physical screen coordinates using the visible
/// DWM extended frame bounds and window DPI scale.
fn logical_to_screen_px(
    hwnd: HWND,
    logical_x: f64,
    logical_y: f64,
) -> Result<(i32, i32), HostError> {
    let ext = get_extended_frame_bounds(hwnd)?;
    let scale = f64::from(window_dpi_scale(hwnd));
    let sx = ext.left + (logical_x * scale).round() as i32;
    let sy = ext.top + (logical_y * scale).round() as i32;
    Ok((sx, sy))
}

/// Resolve the deepest visible, enabled child window under `(screen_x, screen_y)` and
/// return `(target_hwnd, client_x, client_y)`.
fn resolve_post_target(hwnd: HWND, screen_x: i32, screen_y: i32) -> (HWND, i32, i32) {
    let mut pt = POINT {
        x: screen_x,
        y: screen_y,
    };
    // SAFETY: `ScreenToClient` converts screen coordinates to `hwnd`'s client area.
    let _ = unsafe { ScreenToClient(hwnd, &mut pt) };

    // SAFETY: `ChildWindowFromPointEx` finds a child control under `pt` (e.g. Notepad's Edit).
    let child = unsafe {
        ChildWindowFromPointEx(
            hwnd,
            pt,
            CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT,
        )
    };
    if !child.is_invalid() && child != hwnd {
        let mut child_pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        // SAFETY: Convert screen point to child's client coordinates.
        let _ = unsafe { ScreenToClient(child, &mut child_pt) };
        return (child, child_pt.x, child_pt.y);
    }

    (hwnd, pt.x, pt.y)
}

fn pack_point_lparam(x: i32, y: i32) -> LPARAM {
    let lo = (x as i16 as u16) as usize;
    let hi = ((y as i16 as u16) as usize) << 16;
    LPARAM((hi | lo) as isize)
}

fn modifiers_to_mk_wparam(mods: KeyModifiers, button: Option<MouseButton>) -> WPARAM {
    let mut flags: usize = 0;
    if mods.shift {
        flags |= MK_SHIFT;
    }
    if mods.ctrl {
        flags |= MK_CONTROL;
    }
    match button {
        Some(MouseButton::Left) => flags |= MK_LBUTTON,
        Some(MouseButton::Right) => flags |= MK_RBUTTON,
        Some(MouseButton::Middle) => flags |= MK_MBUTTON,
        None => {}
    }
    WPARAM(flags)
}

fn key_lparam(scancode: u16, extended: bool, key_up: bool, repeat: bool) -> LPARAM {
    let mut bits: u32 = 1; // repeat count = 1
    bits |= u32::from(scancode & 0xFF) << 16;
    if extended {
        bits |= 1 << 24;
    }
    if key_up || repeat {
        bits |= 1 << 30; // previous key state
    }
    if key_up {
        bits |= 1 << 31; // transition state
    }
    LPARAM(bits as isize)
}

fn wheel_delta_from_input(delta: f64, pixel_delta: bool, invert: bool) -> i16 {
    let detents = if pixel_delta {
        delta / PIXELS_PER_WHEEL_DETENT
    } else {
        delta
    };
    let signed = if invert { -detents } else { detents };
    let units = (signed * f64::from(WHEEL_DELTA)).round();
    if units == 0.0 && delta.abs() > 0.0 {
        let sign = if signed >= 0.0 { 1 } else { -1 };
        (sign * (WHEEL_DELTA as i32 / 4)) as i16
    } else {
        units.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
    }
}

fn post_msg(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Result<(), HostError> {
    // SAFETY: `PostMessageW` posts asynchronously to the target window's message queue.
    unsafe { PostMessageW(Some(hwnd), msg, wparam, lparam) }
        .map_err(|e| HostError::Other(format!("PostMessageW(0x{msg:x}) failed: {e}")))
}

fn dispatch_post_message(hwnd: HWND, event: &WindowInputEvent) -> Result<(), HostError> {
    match event {
        WindowInputEvent::Move { x, y } => {
            let (sx, sy) = logical_to_screen_px(hwnd, *x, *y)?;
            let (target, cx, cy) = resolve_post_target(hwnd, sx, sy);
            post_msg(target, WM_MOUSEMOVE, WPARAM(0), pack_point_lparam(cx, cy))?;
        }
        WindowInputEvent::MouseDown {
            x,
            y,
            button,
            click_count,
            modifiers,
        } => {
            let (sx, sy) = logical_to_screen_px(hwnd, *x, *y)?;
            let (target, cx, cy) = resolve_post_target(hwnd, sx, sy);
            let lp = pack_point_lparam(cx, cy);
            let wp = modifiers_to_mk_wparam(*modifiers, Some(*button));
            let _ = post_msg(target, WM_MOUSEMOVE, WPARAM(0), lp);
            let msg = match (button, *click_count >= 2) {
                (MouseButton::Left, false) => WM_LBUTTONDOWN,
                (MouseButton::Left, true) => WM_LBUTTONDBLCLK,
                (MouseButton::Right, false) => WM_RBUTTONDOWN,
                (MouseButton::Right, true) => WM_RBUTTONDBLCLK,
                (MouseButton::Middle, false) => WM_MBUTTONDOWN,
                (MouseButton::Middle, true) => WM_MBUTTONDBLCLK,
            };
            post_msg(target, msg, wp, lp)?;
        }
        WindowInputEvent::MouseUp {
            x,
            y,
            button,
            modifiers,
            ..
        } => {
            let (sx, sy) = logical_to_screen_px(hwnd, *x, *y)?;
            let (target, cx, cy) = resolve_post_target(hwnd, sx, sy);
            let lp = pack_point_lparam(cx, cy);
            let wp = modifiers_to_mk_wparam(*modifiers, None);
            let msg = match button {
                MouseButton::Left => WM_LBUTTONUP,
                MouseButton::Right => WM_RBUTTONUP,
                MouseButton::Middle => WM_MBUTTONUP,
            };
            post_msg(target, msg, wp, lp)?;
        }
        WindowInputEvent::Scroll {
            x,
            y,
            dx,
            dy,
            pixel_delta,
            modifiers,
        } => {
            let (sx, sy) = logical_to_screen_px(hwnd, *x, *y)?;
            let (target, _, _) = resolve_post_target(hwnd, sx, sy);
            // WM_MOUSEWHEEL / WM_MOUSEHWHEEL carry SCREEN coordinates in LPARAM.
            let lp = pack_point_lparam(sx, sy);
            let mk = modifiers_to_mk_wparam(*modifiers, None).0 & 0xFFFF;
            if dy.abs() > 0.0 {
                let delta = wheel_delta_from_input(*dy, *pixel_delta, true);
                let wp = WPARAM((((delta as u16) as usize) << 16) | mk);
                post_msg(target, WM_MOUSEWHEEL, wp, lp)?;
            }
            if dx.abs() > 0.0 {
                let delta = wheel_delta_from_input(*dx, *pixel_delta, false);
                let wp = WPARAM((((delta as u16) as usize) << 16) | mk);
                post_msg(target, WM_MOUSEHWHEEL, wp, lp)?;
            }
        }
        WindowInputEvent::KeyDown {
            dom_code,
            text,
            modifiers,
            repeat,
        } => {
            let vk = dom_code_to_vk(dom_code).unwrap_or(0);
            let (sc, ext) = dom_code_to_scancode(dom_code).unwrap_or((0, false));
            if vk != 0 {
                post_msg(
                    hwnd,
                    WM_KEYDOWN,
                    WPARAM(usize::from(vk)),
                    key_lparam(sc, ext, false, *repeat),
                )?;
            }
            // Emit WM_CHAR for printable single-character keys when Ctrl/Alt/Meta are not held.
            if !modifiers.ctrl
                && !modifiers.alt
                && !modifiers.meta
                && let Some(t) = text
            {
                for unit in t.encode_utf16() {
                    if unit >= 0x20 {
                        post_msg(
                            hwnd,
                            WM_CHAR,
                            WPARAM(usize::from(unit)),
                            key_lparam(sc, ext, false, *repeat),
                        )?;
                    }
                }
            }
        }
        WindowInputEvent::KeyUp { dom_code, .. } => {
            let vk = dom_code_to_vk(dom_code).unwrap_or(0);
            let (sc, ext) = dom_code_to_scancode(dom_code).unwrap_or((0, false));
            if vk != 0 {
                post_msg(
                    hwnd,
                    WM_KEYUP,
                    WPARAM(usize::from(vk)),
                    key_lparam(sc, ext, true, false),
                )?;
            }
        }
        WindowInputEvent::TypeText { text } => {
            for unit in text.encode_utf16() {
                post_msg(hwnd, WM_CHAR, WPARAM(usize::from(unit)), LPARAM(1))?;
            }
        }
        WindowInputEvent::Chord { chord } => {
            let Some((mods, dom_code)) = parse_chord_to_dom(chord) else {
                return Err(HostError::Other(format!("unrecognized chord: {chord}")));
            };
            let mod_keys = modifier_dom_codes(mods);
            for m in &mod_keys {
                if let (Some(vk), Some((sc, ext))) = (dom_code_to_vk(m), dom_code_to_scancode(m)) {
                    let _ = post_msg(
                        hwnd,
                        WM_KEYDOWN,
                        WPARAM(usize::from(vk)),
                        key_lparam(sc, ext, false, false),
                    );
                }
            }
            if let (Some(vk), Some((sc, ext))) =
                (dom_code_to_vk(&dom_code), dom_code_to_scancode(&dom_code))
            {
                post_msg(
                    hwnd,
                    WM_KEYDOWN,
                    WPARAM(usize::from(vk)),
                    key_lparam(sc, ext, false, false),
                )?;
                post_msg(
                    hwnd,
                    WM_KEYUP,
                    WPARAM(usize::from(vk)),
                    key_lparam(sc, ext, true, false),
                )?;
            }
            for m in mod_keys.iter().rev() {
                if let (Some(vk), Some((sc, ext))) = (dom_code_to_vk(m), dom_code_to_scancode(m)) {
                    let _ = post_msg(
                        hwnd,
                        WM_KEYUP,
                        WPARAM(usize::from(vk)),
                        key_lparam(sc, ext, true, false),
                    );
                }
            }
        }
    }
    Ok(())
}

fn modifier_dom_codes(mods: KeyModifiers) -> Vec<&'static str> {
    let mut keys = Vec::new();
    if mods.ctrl {
        keys.push("ControlLeft");
    }
    if mods.alt {
        keys.push("AltLeft");
    }
    if mods.shift {
        keys.push("ShiftLeft");
    }
    if mods.meta {
        keys.push("MetaLeft");
    }
    keys
}

fn screen_to_virtual_desk(screen_x: i32, screen_y: i32) -> (i32, i32) {
    // SAFETY: `GetSystemMetrics` is thread-safe and read-only.
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    normalize_virtual_desktop(screen_x, screen_y, vx, vy, vw, vh)
}

fn make_mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn make_scancode_input(scancode: u16, extended: bool, key_up: bool) -> INPUT {
    let mut flags: KEYBD_EVENT_FLAGS = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: scancode,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn make_unicode_input(code_unit: u16, key_up: bool) -> INPUT {
    let mut flags: KEYBD_EVENT_FLAGS = KEYEVENTF_UNICODE;
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: code_unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_inputs(inputs: &[INPUT]) -> Result<(), HostError> {
    if inputs.is_empty() {
        return Ok(());
    }
    // SAFETY: `inputs` is a valid contiguous slice of Win32 `INPUT` structs.
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if sent == 0 {
        return Err(HostError::PermissionDenied(
            "SendInput injected 0 events (blocked by UIPI or Secure Desktop)".to_owned(),
        ));
    }
    Ok(())
}

fn ensure_foreground_best_effort(hwnd: HWND) {
    // SAFETY: `GetForegroundWindow` and `SetForegroundWindow` are safe Win32 window calls.
    unsafe {
        if GetForegroundWindow() != hwnd {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

fn dispatch_send_input(hwnd: HWND, event: &WindowInputEvent) -> Result<(), HostError> {
    match event {
        WindowInputEvent::Move { x, y } => {
            let (sx, sy) = logical_to_screen_px(hwnd, *x, *y)?;
            let (nx, ny) = screen_to_virtual_desk(sx, sy);
            let inp = make_mouse_input(
                nx,
                ny,
                0,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            );
            send_inputs(&[inp])?;
        }
        WindowInputEvent::MouseDown { x, y, button, .. } => {
            let (sx, sy) = logical_to_screen_px(hwnd, *x, *y)?;
            let (nx, ny) = screen_to_virtual_desk(sx, sy);
            let btn_flag = match button {
                MouseButton::Left => MOUSEEVENTF_LEFTDOWN,
                MouseButton::Right => MOUSEEVENTF_RIGHTDOWN,
                MouseButton::Middle => MOUSEEVENTF_MIDDLEDOWN,
            };
            let inputs = [
                make_mouse_input(
                    nx,
                    ny,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                ),
                make_mouse_input(nx, ny, 0, btn_flag),
            ];
            send_inputs(&inputs)?;
        }
        WindowInputEvent::MouseUp { x, y, button, .. } => {
            let (sx, sy) = logical_to_screen_px(hwnd, *x, *y)?;
            let (nx, ny) = screen_to_virtual_desk(sx, sy);
            let btn_flag = match button {
                MouseButton::Left => MOUSEEVENTF_LEFTUP,
                MouseButton::Right => MOUSEEVENTF_RIGHTUP,
                MouseButton::Middle => MOUSEEVENTF_MIDDLEUP,
            };
            let inputs = [
                make_mouse_input(
                    nx,
                    ny,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                ),
                make_mouse_input(nx, ny, 0, btn_flag),
            ];
            send_inputs(&inputs)?;
        }
        WindowInputEvent::Scroll {
            x,
            y,
            dx,
            dy,
            pixel_delta,
            ..
        } => {
            let (sx, sy) = logical_to_screen_px(hwnd, *x, *y)?;
            let (nx, ny) = screen_to_virtual_desk(sx, sy);
            let mut inputs = Vec::with_capacity(3);
            inputs.push(make_mouse_input(
                nx,
                ny,
                0,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            ));
            if dy.abs() > 0.0 {
                let delta = wheel_delta_from_input(*dy, *pixel_delta, true);
                inputs.push(make_mouse_input(
                    0,
                    0,
                    i32::from(delta) as u32,
                    MOUSEEVENTF_WHEEL,
                ));
            }
            if dx.abs() > 0.0 {
                let delta = wheel_delta_from_input(*dx, *pixel_delta, false);
                inputs.push(make_mouse_input(
                    0,
                    0,
                    i32::from(delta) as u32,
                    MOUSEEVENTF_HWHEEL,
                ));
            }
            send_inputs(&inputs)?;
        }
        WindowInputEvent::KeyDown { dom_code, .. } => {
            ensure_foreground_best_effort(hwnd);
            let Some((sc, ext)) = dom_code_to_scancode(dom_code) else {
                debug!(
                    dom_code,
                    "ignoring unmapped W3C dom_code in SendInput KeyDown"
                );
                return Ok(());
            };
            send_inputs(&[make_scancode_input(sc, ext, false)])?;
        }
        WindowInputEvent::KeyUp { dom_code, .. } => {
            let Some((sc, ext)) = dom_code_to_scancode(dom_code) else {
                debug!(
                    dom_code,
                    "ignoring unmapped W3C dom_code in SendInput KeyUp"
                );
                return Ok(());
            };
            send_inputs(&[make_scancode_input(sc, ext, true)])?;
        }
        WindowInputEvent::TypeText { text } => {
            ensure_foreground_best_effort(hwnd);
            let mut inputs = Vec::with_capacity(text.len() * 2);
            for unit in text.encode_utf16() {
                inputs.push(make_unicode_input(unit, false));
                inputs.push(make_unicode_input(unit, true));
            }
            send_inputs(&inputs)?;
        }
        WindowInputEvent::Chord { chord } => {
            ensure_foreground_best_effort(hwnd);
            let Some((mods, dom_code)) = parse_chord_to_dom(chord) else {
                return Err(HostError::Other(format!("unrecognized chord: {chord}")));
            };
            let Some((sc, ext)) = dom_code_to_scancode(&dom_code) else {
                return Err(HostError::Other(format!(
                    "unmapped key {dom_code:?} in chord {chord:?}"
                )));
            };
            let mod_keys = modifier_dom_codes(mods);
            let mut inputs = Vec::with_capacity(mod_keys.len() * 2 + 2);
            for m in &mod_keys {
                if let Some((msc, mext)) = dom_code_to_scancode(m) {
                    inputs.push(make_scancode_input(msc, mext, false));
                }
            }
            inputs.push(make_scancode_input(sc, ext, false));
            inputs.push(make_scancode_input(sc, ext, true));
            for m in mod_keys.iter().rev() {
                if let Some((msc, mext)) = dom_code_to_scancode(m) {
                    inputs.push(make_scancode_input(msc, mext, true));
                }
            }
            send_inputs(&inputs)?;
        }
    }
    Ok(())
}

/// Inject a whole-desktop HID event onto a monitor starting at physical pixel origin
/// `(origin_x_px, origin_y_px)` with `dpi_scale` (mapping logical monitor points to physical pixels).
pub fn dispatch_display_input(
    origin_x_px: i32,
    origin_y_px: i32,
    dpi_scale: f32,
    event: WindowInputEvent,
) -> Result<WindowInputReply, HostError> {
    check_input_allowed(&event, HostPlatform::Windows)?;
    let scale = f64::from(dpi_scale.max(0.25));
    let to_screen_px = |x: f64, y: f64| -> (i32, i32) {
        (
            origin_x_px + (x * scale).round() as i32,
            origin_y_px + (y * scale).round() as i32,
        )
    };
    match &event {
        WindowInputEvent::Move { x, y } => {
            let (sx, sy) = to_screen_px(*x, *y);
            let (nx, ny) = screen_to_virtual_desk(sx, sy);
            send_inputs(&[make_mouse_input(
                nx,
                ny,
                0,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            )])?;
        }
        WindowInputEvent::MouseDown { x, y, button, .. } => {
            let (sx, sy) = to_screen_px(*x, *y);
            let (nx, ny) = screen_to_virtual_desk(sx, sy);
            let btn_flag = match button {
                MouseButton::Left => MOUSEEVENTF_LEFTDOWN,
                MouseButton::Right => MOUSEEVENTF_RIGHTDOWN,
                MouseButton::Middle => MOUSEEVENTF_MIDDLEDOWN,
            };
            send_inputs(&[
                make_mouse_input(
                    nx,
                    ny,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                ),
                make_mouse_input(nx, ny, 0, btn_flag),
            ])?;
        }
        WindowInputEvent::MouseUp { x, y, button, .. } => {
            let (sx, sy) = to_screen_px(*x, *y);
            let (nx, ny) = screen_to_virtual_desk(sx, sy);
            let btn_flag = match button {
                MouseButton::Left => MOUSEEVENTF_LEFTUP,
                MouseButton::Right => MOUSEEVENTF_RIGHTUP,
                MouseButton::Middle => MOUSEEVENTF_MIDDLEUP,
            };
            send_inputs(&[
                make_mouse_input(
                    nx,
                    ny,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                ),
                make_mouse_input(nx, ny, 0, btn_flag),
            ])?;
        }
        WindowInputEvent::Scroll {
            x,
            y,
            dx,
            dy,
            pixel_delta,
            ..
        } => {
            let (sx, sy) = to_screen_px(*x, *y);
            let (nx, ny) = screen_to_virtual_desk(sx, sy);
            let mut inputs = Vec::with_capacity(3);
            inputs.push(make_mouse_input(
                nx,
                ny,
                0,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            ));
            if dy.abs() > 0.0 {
                let delta = wheel_delta_from_input(*dy, *pixel_delta, true);
                inputs.push(make_mouse_input(
                    0,
                    0,
                    i32::from(delta) as u32,
                    MOUSEEVENTF_WHEEL,
                ));
            }
            if dx.abs() > 0.0 {
                let delta = wheel_delta_from_input(*dx, *pixel_delta, false);
                inputs.push(make_mouse_input(
                    0,
                    0,
                    i32::from(delta) as u32,
                    MOUSEEVENTF_HWHEEL,
                ));
            }
            send_inputs(&inputs)?;
        }
        WindowInputEvent::KeyDown { dom_code, .. } => {
            if let Some((sc, ext)) = dom_code_to_scancode(dom_code) {
                send_inputs(&[make_scancode_input(sc, ext, false)])?;
            }
        }
        WindowInputEvent::KeyUp { dom_code, .. } => {
            if let Some((sc, ext)) = dom_code_to_scancode(dom_code) {
                send_inputs(&[make_scancode_input(sc, ext, true)])?;
            }
        }
        WindowInputEvent::TypeText { text } => {
            let mut inputs = Vec::with_capacity(text.len() * 2);
            for unit in text.encode_utf16() {
                inputs.push(make_unicode_input(unit, false));
                inputs.push(make_unicode_input(unit, true));
            }
            send_inputs(&inputs)?;
        }
        WindowInputEvent::Chord { chord } => {
            let Some((mods, dom_code)) = parse_chord_to_dom(chord) else {
                return Err(HostError::Other(format!("unrecognized chord: {chord}")));
            };
            let Some((sc, ext)) = dom_code_to_scancode(&dom_code) else {
                return Err(HostError::Other(format!(
                    "unmapped key {dom_code:?} in chord {chord:?}"
                )));
            };
            let mod_keys = modifier_dom_codes(mods);
            let mut inputs = Vec::with_capacity(mod_keys.len() * 2 + 2);
            for m in &mod_keys {
                if let Some((msc, mext)) = dom_code_to_scancode(m) {
                    inputs.push(make_scancode_input(msc, mext, false));
                }
            }
            inputs.push(make_scancode_input(sc, ext, false));
            inputs.push(make_scancode_input(sc, ext, true));
            for m in mod_keys.iter().rev() {
                if let Some((msc, mext)) = dom_code_to_scancode(m) {
                    inputs.push(make_scancode_input(msc, mext, true));
                }
            }
            send_inputs(&inputs)?;
        }
    }
    Ok(WindowInputReply {
        ok: true,
        occluded_by_self: None,
    })
}

// ---------------------------------------------------------------------------
// FocusGuard (`SetWinEventHook(EVENT_SYSTEM_FOREGROUND)`)
// ---------------------------------------------------------------------------

type ForegroundCallback = Arc<dyn Fn(HWND) + Send + Sync>;

static FOREGROUND_HWND: AtomicUsize = AtomicUsize::new(0);
static FOCUS_GUARD_CALLBACK: OnceLock<Mutex<Option<ForegroundCallback>>> = OnceLock::new();

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _event_time: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND {
        FOREGROUND_HWND.store(hwnd.0 as usize, Ordering::Relaxed);
        if let Some(slot) = FOCUS_GUARD_CALLBACK.get()
            && let Ok(guard) = slot.lock()
            && let Some(cb) = guard.as_ref()
        {
            cb(hwnd);
        }
    }
}

/// WinEvent flags for [`FocusGuard`].
///
/// Intentionally omits `WINEVENT_SKIPOWNPROCESS` so foreground transitions onto `theuth`'s own
/// windows update `FOREGROUND_HWND` and `is_occluded_by_self` stays accurate (hosts #14).
pub(crate) const FOCUS_GUARD_WIN_EVENT_FLAGS: u32 = WINEVENT_OUTOFCONTEXT;

/// Lightweight `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` observer running on a dedicated
/// Win32 message-loop thread while in-place streams are active (§2.1, §5).
pub struct FocusGuard {
    thread_id: Arc<AtomicU32>,
    stop_flag: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl FocusGuard {
    /// Start observing foreground window transitions.
    ///
    /// Waits until the worker thread has created its Win32 message queue and installed the
    /// WinEvent hook before returning so an immediate [`Drop`] can never race `PostThreadMessageW`
    /// and deadlock `join()` (hosts #4, security #4).
    pub fn start(on_foreground: Option<Arc<dyn Fn(HWND) + Send + Sync>>) -> Self {
        let slot = FOCUS_GUARD_CALLBACK.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = slot.lock() {
            *guard = on_foreground;
        }

        // Seed current foreground window immediately.
        // SAFETY: `GetForegroundWindow` is safe on any thread.
        let initial = unsafe { GetForegroundWindow() };
        FOREGROUND_HWND.store(initial.0 as usize, Ordering::Relaxed);

        let thread_id = Arc::new(AtomicU32::new(0));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let tid_clone = Arc::clone(&thread_id);
        let stop_clone = Arc::clone(&stop_flag);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<u32>(1);

        let join = thread::Builder::new()
            .name("winstream-focus-guard".to_owned())
            .spawn(move || {
                // SAFETY: Reading current Win32 thread ID.
                let tid = unsafe { GetCurrentThreadId() };

                // Force creation of this thread's Win32 message queue BEFORE signaling readiness
                // so `PostThreadMessageW(tid, WM_QUIT, ...)` from `Drop` can never fail with
                // `ERROR_INVALID_THREAD_ID`.
                let mut msg = MSG::default();
                // SAFETY: `PeekMessageW(..., PM_NOREMOVE)` creates the thread message queue.
                unsafe {
                    let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
                }

                // SAFETY: Installing out-of-context foreground WinEvent hook on this message thread.
                let hook = unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_FOREGROUND,
                        EVENT_SYSTEM_FOREGROUND,
                        None,
                        Some(win_event_proc),
                        0,
                        0,
                        FOCUS_GUARD_WIN_EVENT_FLAGS,
                    )
                };
                if hook.is_invalid() {
                    let _ = ready_tx.send(0);
                    return;
                }

                tid_clone.store(tid, Ordering::Release);
                let _ = ready_tx.send(tid);

                while !stop_clone.load(Ordering::Acquire) {
                    // SAFETY: Standard Win32 message pump for out-of-context WinEvent hook delivery.
                    let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                    if ret.0 <= 0 {
                        break;
                    }
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }

                // SAFETY: Unhooking the WinEvent hook on the same thread that installed it.
                unsafe {
                    let _ = UnhookWinEvent(hook);
                }
            })
            .ok();

        if join.is_some() {
            // Wait until the worker has created its message queue and stored `tid` (or exited).
            let _ = ready_rx.recv();
        }

        Self {
            thread_id,
            stop_flag,
            join,
        }
    }

    /// Return the last observed foreground `HWND`.
    #[must_use]
    pub fn foreground_hwnd(&self) -> HWND {
        let raw = FOREGROUND_HWND.load(Ordering::Relaxed);
        if raw == 0 {
            // SAFETY: Fallback direct query if hook hasn't fired yet.
            unsafe { GetForegroundWindow() }
        } else {
            HWND(raw as *mut core::ffi::c_void)
        }
    }

    /// Return `true` when the current foreground window belongs to `theuth`'s own process,
    /// indicating that an in-place target window may currently be occluded by `theuth`.
    #[must_use]
    pub fn is_occluded_by_self(&self, target_hwnd: HWND) -> bool {
        let fg = self.foreground_hwnd();
        if fg.is_invalid() || fg == target_hwnd {
            return false;
        }
        let mut fg_pid: u32 = 0;
        // SAFETY: `GetWindowThreadProcessId` writes PID into valid out-pointer.
        unsafe {
            GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        }
        fg_pid == std::process::id()
    }
}

impl Drop for FocusGuard {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            // SAFETY: Posting `WM_QUIT` wakes `GetMessageW` cleanly.
            let _ = unsafe { PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
        if let Some(slot) = FOCUS_GUARD_CALLBACK.get()
            && let Ok(mut guard) = slot.lock()
        {
            *guard = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{is_refused_chord, is_refused_key_event};

    #[test]
    fn class_classifier_marks_chromium_uwp_firefox_games_as_hid_only() {
        assert!(!classify_background_input("Chrome_WidgetWin_1", "chrome"));
        assert!(!classify_background_input("Chrome_WidgetWin_0", "msedge"));
        assert!(!classify_background_input(
            "ApplicationFrameWindow",
            "ApplicationFrameHost"
        ));
        assert!(!classify_background_input(
            "Windows.UI.Core.CoreWindow",
            "CalculatorApp"
        ));
        assert!(!classify_background_input("MozillaWindowClass", "firefox"));
        assert!(!classify_background_input("UnityWndClass", "MyGame"));
        assert!(!classify_background_input(
            "CASCADIA_HOSTING_WINDOW_CLASS",
            "WindowsTerminal"
        ));

        // Classic Win32 windows support PostMessageW background input.
        assert!(classify_background_input("Notepad", "notepad"));
        assert!(classify_background_input("Edit", "notepad"));
        assert!(classify_background_input("CabinetWClass", "explorer"));
        assert!(classify_background_input("#32770", "app"));
    }

    #[test]
    fn dom_code_scancode_table_covers_letters_nav_and_modifiers() {
        assert_eq!(dom_code_to_scancode("Escape"), Some((0x01, false)));
        assert_eq!(dom_code_to_scancode("KeyA"), Some((0x1E, false)));
        assert_eq!(dom_code_to_scancode("Enter"), Some((0x1C, false)));
        assert_eq!(dom_code_to_scancode("NumpadEnter"), Some((0x1C, true)));
        assert_eq!(dom_code_to_scancode("ArrowUp"), Some((0x48, true)));
        assert_eq!(dom_code_to_scancode("Delete"), Some((0x53, true)));
        assert_eq!(dom_code_to_scancode("ControlLeft"), Some((0x1D, false)));
        assert_eq!(dom_code_to_scancode("ControlRight"), Some((0x1D, true)));
        assert_eq!(dom_code_to_scancode("MetaLeft"), Some((0x5B, true)));
        assert_eq!(dom_code_to_scancode("F4"), Some((0x3E, false)));
        assert_eq!(dom_code_to_scancode("UnknownKey"), None);

        assert_eq!(dom_code_to_vk("KeyA"), Some(b'A' as u16));
        assert_eq!(dom_code_to_vk("Digit7"), Some(b'7' as u16));
        assert_eq!(dom_code_to_vk("F4"), Some(0x73));
        assert_eq!(dom_code_to_vk("Tab"), Some(0x09));
    }

    #[test]
    fn virtual_desktop_normalization_handles_negative_multi_monitor_origins() {
        // Two 1920x1080 monitors where secondary is to the left (-1920..1920, width 3840).
        assert_eq!(
            normalize_virtual_desktop(-1920, 0, -1920, 0, 3840, 1080),
            (0, 0)
        );
        assert_eq!(
            normalize_virtual_desktop(1919, 1079, -1920, 0, 3840, 1080),
            (65535, 65535)
        );
        let (mid_x, mid_y) = normalize_virtual_desktop(0, 540, -1920, 0, 3840, 1080);
        assert!((mid_x - 32776).abs() <= 16);
        assert!((mid_y - 32798).abs() <= 32);
    }

    #[test]
    fn windows_refused_chords_and_chord_parser() {
        assert_eq!(
            is_refused_chord("ctrl+alt+del", HostPlatform::Windows),
            Some("ctrl+alt+del")
        );
        assert_eq!(
            is_refused_chord("win+l", HostPlatform::Windows),
            Some("win+l")
        );
        assert_eq!(
            is_refused_key_event(
                "KeyL",
                KeyModifiers {
                    meta: true,
                    ..Default::default()
                },
                HostPlatform::Windows
            ),
            Some("win+l")
        );
        assert_eq!(is_refused_chord("alt+tab", HostPlatform::Windows), None);
        assert_eq!(is_refused_chord("alt+f4", HostPlatform::Windows), None);

        let (mods, code) = parse_chord_to_dom("alt+f4").unwrap();
        assert!(mods.alt && !mods.ctrl && !mods.shift && !mods.meta);
        assert_eq!(code, "F4");

        let (mods2, code2) = parse_chord_to_dom("ctrl+shift+c").unwrap();
        assert!(mods2.ctrl && mods2.shift);
        assert_eq!(code2, "KeyC");
    }

    #[test]
    fn focus_guard_win_event_flags_do_not_skip_own_process() {
        use windows::Win32::UI::WindowsAndMessaging::WINEVENT_SKIPOWNPROCESS;
        // WINEVENT_OUTOFCONTEXT is 0 by definition; only check SKIPOWNPROCESS is absent.
        assert_eq!(FOCUS_GUARD_WIN_EVENT_FLAGS, WINEVENT_OUTOFCONTEXT);
        assert_eq!(FOCUS_GUARD_WIN_EVENT_FLAGS & WINEVENT_SKIPOWNPROCESS, 0);
    }

    #[test]
    fn focus_guard_immediate_drop_does_not_deadlock() {
        // Regression test for hosts #4 / security #4: rapidly starting and immediately dropping
        // `FocusGuard` must never race `PostThreadMessageW(WM_QUIT)` before the message queue exists.
        for _ in 0..8 {
            let guard = FocusGuard::start(None);
            drop(guard);
        }
    }
}
