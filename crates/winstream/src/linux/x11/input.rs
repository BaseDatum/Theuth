//! X11 input injection via `x11rb` `XTest` + `xkbcommon` W3C `dom_code` / keysym mapping
//! (design 240 §2.0, §5).
//!
//! Also exports the shared W3C DOM `code` → Linux evdev keycode table (`dom_code_to_evdev`) and
//! `XkbReverseMap` helper used by Wayland `reis` (`libei`) and wlroots virtual keyboard backends.

use std::collections::HashMap;

use x11rb::CURRENT_TIME;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    self, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, KEY_PRESS_EVENT, KEY_RELEASE_EVENT,
    MOTION_NOTIFY_EVENT, Window,
};
use x11rb::protocol::xtest;
use xkbcommon::xkb::{
    self, CONTEXT_NO_FLAGS, Context, KEYMAP_COMPILE_NO_FLAGS, KEYSYM_NO_FLAGS, Keycode, Keymap,
    Keysym,
};

use crate::host::{
    HostError, HostPlatform, KeyModifiers, MouseButton, WindowInputEvent, WindowInputReply,
    check_input_allowed,
};
use crate::linux::x11::ewmh::{self, Atoms};

/// Standard evdev → X11 keycode offset (`X11 = evdev + 8`).
pub const X11_KEYCODE_OFFSET: u32 = 8;

/// Linux evdev keycode constants for modifier keys.
pub const EVDEV_KEY_LEFTSHIFT: u32 = 42;
/// Linux evdev keycode for Left Control.
pub const EVDEV_KEY_LEFTCTRL: u32 = 29;
/// Linux evdev keycode for Left Alt.
pub const EVDEV_KEY_LEFTALT: u32 = 56;
/// Linux evdev keycode for Left Super / Meta.
pub const EVDEV_KEY_LEFTMETA: u32 = 125;

/// Linux input event button codes (`linux/input-event-codes.h`) for Wayland / libei.
pub const BTN_LEFT: u32 = 0x110;
/// Right mouse button evdev code.
pub const BTN_RIGHT: u32 = 0x111;
/// Middle mouse button evdev code.
pub const BTN_MIDDLE: u32 = 0x112;

/// Translate a [`MouseButton`] to a Linux evdev button code (`BTN_LEFT` / `BTN_RIGHT` / `BTN_MIDDLE`).
#[must_use]
pub const fn mouse_button_to_evdev(button: MouseButton) -> u32 {
    match button {
        MouseButton::Left => BTN_LEFT,
        MouseButton::Right => BTN_RIGHT,
        MouseButton::Middle => BTN_MIDDLE,
    }
}

/// Translate a [`MouseButton`] to an X11 button number (1 = left, 2 = middle, 3 = right).
#[must_use]
pub const fn mouse_button_to_x11(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 3,
    }
}

/// Translate a W3C DOM `KeyboardEvent.code` string to a Linux evdev keycode (`KEY_*`).
///
/// X11 keycodes add [`X11_KEYCODE_OFFSET`] (`+8`); Wayland `libei` and `zwp_virtual_keyboard_v1`
/// use the raw evdev keycode directly.
#[must_use]
pub fn dom_code_to_evdev(dom_code: &str) -> Option<u32> {
    let code = match dom_code {
        "Escape" => 1,
        "Digit1" => 2,
        "Digit2" => 3,
        "Digit3" => 4,
        "Digit4" => 5,
        "Digit5" => 6,
        "Digit6" => 7,
        "Digit7" => 8,
        "Digit8" => 9,
        "Digit9" => 10,
        "Digit0" => 11,
        "Minus" => 12,
        "Equal" => 13,
        "Backspace" => 14,
        "Tab" => 15,
        "KeyQ" => 16,
        "KeyW" => 17,
        "KeyE" => 18,
        "KeyR" => 19,
        "KeyT" => 20,
        "KeyY" => 21,
        "KeyU" => 22,
        "KeyI" => 23,
        "KeyO" => 24,
        "KeyP" => 25,
        "BracketLeft" => 26,
        "BracketRight" => 27,
        "Enter" => 28,
        "ControlLeft" => 29,
        "KeyA" => 30,
        "KeyS" => 31,
        "KeyD" => 32,
        "KeyF" => 33,
        "KeyG" => 34,
        "KeyH" => 35,
        "KeyJ" => 36,
        "KeyK" => 37,
        "KeyL" => 38,
        "Semicolon" => 39,
        "Quote" => 40,
        "Backquote" => 41,
        "ShiftLeft" => 42,
        "Backslash" => 43,
        "KeyZ" => 44,
        "KeyX" => 45,
        "KeyC" => 46,
        "KeyV" => 47,
        "KeyB" => 48,
        "KeyN" => 49,
        "KeyM" => 50,
        "Comma" => 51,
        "Period" => 52,
        "Slash" => 53,
        "ShiftRight" => 54,
        "NumpadMultiply" => 55,
        "AltLeft" => 56,
        "Space" => 57,
        "CapsLock" => 58,
        "F1" => 59,
        "F2" => 60,
        "F3" => 61,
        "F4" => 62,
        "F5" => 63,
        "F6" => 64,
        "F7" => 65,
        "F8" => 66,
        "F9" => 67,
        "F10" => 68,
        "NumLock" => 69,
        "ScrollLock" => 70,
        "Numpad7" => 71,
        "Numpad8" => 72,
        "Numpad9" => 73,
        "NumpadSubtract" => 74,
        "Numpad4" => 75,
        "Numpad5" => 76,
        "Numpad6" => 77,
        "NumpadAdd" => 78,
        "Numpad1" => 79,
        "Numpad2" => 80,
        "Numpad3" => 81,
        "Numpad0" => 82,
        "NumpadDecimal" => 83,
        "IntlBackslash" => 86,
        "F11" => 87,
        "F12" => 88,
        "NumpadEnter" => 96,
        "ControlRight" => 97,
        "NumpadDivide" => 98,
        "PrintScreen" => 99,
        "AltRight" => 100,
        "Home" => 102,
        "ArrowUp" => 103,
        "PageUp" => 104,
        "ArrowLeft" => 105,
        "ArrowRight" => 106,
        "End" => 107,
        "ArrowDown" => 108,
        "PageDown" => 109,
        "Insert" => 110,
        "Delete" => 111,
        "AudioVolumeMute" => 113,
        "AudioVolumeDown" => 114,
        "AudioVolumeUp" => 115,
        "NumpadEqual" => 117,
        "Pause" => 119,
        "MetaLeft" | "OSLeft" => 125,
        "MetaRight" | "OSRight" => 126,
        "ContextMenu" => 127,
        "F13" => 183,
        "F14" => 184,
        "F15" => 185,
        "F16" => 186,
        "F17" => 187,
        "F18" => 188,
        "F19" => 189,
        "F20" => 190,
        _ => return None,
    };
    Some(code)
}

/// Reverse lookup table built from an `xkbcommon` [`Keymap`] mapping keysyms → `(evdev_keycode, needs_shift)`.
#[derive(Debug, Default)]
pub struct XkbReverseMap {
    /// Keysym raw u32 → `(evdev_keycode, needs_shift)`.
    by_sym: HashMap<u32, (u32, bool)>,
}

impl XkbReverseMap {
    /// Build a reverse map from the default system/US evdev XKB keymap.
    #[must_use]
    pub fn from_default_keymap() -> Self {
        let ctx = Context::new(CONTEXT_NO_FLAGS);
        let keymap =
            Keymap::new_from_names(&ctx, "evdev", "", "us", "", None, KEYMAP_COMPILE_NO_FLAGS)
                .or_else(|| {
                    Keymap::new_from_names(&ctx, "", "", "", "", None, KEYMAP_COMPILE_NO_FLAGS)
                });
        match keymap {
            Some(km) => Self::from_keymap(&km),
            None => Self::default(),
        }
    }

    /// Build a reverse map from an explicit compiled [`Keymap`].
    #[must_use]
    pub fn from_keymap(keymap: &Keymap) -> Self {
        let mut by_sym: HashMap<u32, (u32, bool)> = HashMap::new();
        let min = keymap.min_keycode().raw();
        let max = keymap.max_keycode().raw();
        for raw_kc in min..=max {
            if raw_kc < X11_KEYCODE_OFFSET {
                continue;
            }
            let evdev = raw_kc - X11_KEYCODE_OFFSET;
            let kc = Keycode::new(raw_kc);
            // Inspect level 0 (unshifted) then level 1 (shifted) on layout 0.
            for level in 0..2u32 {
                let syms = keymap.key_get_syms_by_level(kc, 0, level);
                let needs_shift = level == 1;
                for &sym in syms {
                    by_sym.entry(sym.raw()).or_insert((evdev, needs_shift));
                }
            }
        }
        Self { by_sym }
    }

    /// Resolve a Unicode character to `(evdev_keycode, needs_shift)` via `xkb::utf32_to_keysym`.
    #[must_use]
    pub fn lookup_char(&self, ch: char) -> Option<(u32, bool)> {
        let sym = match ch {
            '\n' | '\r' => xkb::keysym_from_name("Return", KEYSYM_NO_FLAGS),
            '\t' => xkb::keysym_from_name("Tab", KEYSYM_NO_FLAGS),
            _ => xkb::utf32_to_keysym(ch as u32),
        };
        self.lookup_keysym(sym)
    }

    /// Resolve an XKB [`Keysym`] to `(evdev_keycode, needs_shift)`.
    #[must_use]
    pub fn lookup_keysym(&self, sym: Keysym) -> Option<(u32, bool)> {
        self.by_sym.get(&sym.raw()).copied()
    }

    /// Resolve a chord key token (e.g. `"c"`, `"tab"`, `"esc"`, `"f4"`, `"return"`) to `(evdev_keycode, needs_shift)`.
    #[must_use]
    pub fn lookup_chord_key(&self, token: &str) -> Option<(u32, bool)> {
        let lower = token.trim().to_ascii_lowercase();
        if let Some(ev) = match lower.as_str() {
            "esc" | "escape" => Some(1),
            "tab" => Some(15),
            "enter" | "return" => Some(28),
            "space" => Some(57),
            "bs" | "backspace" => Some(14),
            "del" | "delete" | "forwarddelete" => Some(111),
            "up" | "arrowup" => Some(103),
            "down" | "arrowdown" => Some(108),
            "left" | "arrowleft" => Some(105),
            "right" | "arrowright" => Some(106),
            "home" => Some(102),
            "end" => Some(107),
            "pageup" | "pgup" => Some(104),
            "pagedown" | "pgdn" => Some(109),
            "f1" => Some(59),
            "f2" => Some(60),
            "f3" => Some(61),
            "f4" => Some(62),
            "f5" => Some(63),
            "f6" => Some(64),
            "f7" => Some(65),
            "f8" => Some(66),
            "f9" => Some(67),
            "f10" => Some(68),
            "f11" => Some(87),
            "f12" => Some(88),
            _ => None,
        } {
            return Some((ev, false));
        }

        if lower.len() == 1
            && let Some(ch) = lower.chars().next()
            && let Some(found) = self.lookup_char(ch)
        {
            return Some(found);
        }

        let sym = xkb::keysym_from_name(token.trim(), KEYSYM_NO_FLAGS);
        self.lookup_keysym(sym)
    }
}

/// Parse a textual chord string (e.g. `"ctrl+shift+c"`, `"alt+tab"`) into `(KeyModifiers, key_token)`.
#[must_use]
pub fn parse_chord(chord: &str) -> Option<(KeyModifiers, String)> {
    let mut mods = KeyModifiers::default();
    let mut key: Option<String> = None;
    for raw in chord.split('+') {
        let part = raw.trim().to_ascii_lowercase();
        if part.is_empty() {
            continue;
        }
        match part.as_str() {
            "shift" => mods.shift = true,
            "ctrl" | "control" => mods.ctrl = true,
            "alt" | "opt" | "option" => mods.alt = true,
            "cmd" | "command" | "meta" | "super" | "win" | "windows" => mods.meta = true,
            other => key = Some(other.to_owned()),
        }
    }
    Some((mods, key?))
}

/// Deliver a [`WindowInputEvent`] to `xid` via `XTest` (`xtest::fake_input`) and `xkbcommon`.
pub fn dispatch_x11_input<C: Connection>(
    conn: &C,
    screen_num: usize,
    atoms: &Atoms,
    xkb_map: &XkbReverseMap,
    xid: Window,
    event: WindowInputEvent,
) -> Result<WindowInputReply, HostError> {
    check_input_allowed(&event, HostPlatform::LinuxX11)?;

    let root = ewmh::root_window(conn, screen_num);
    let bounds = ewmh::get_window_bounds(conn, screen_num, xid)?;

    let to_root_xy = |wx: f64, wy: f64| -> (i16, i16) {
        let rx = (bounds.x + wx)
            .round()
            .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
        let ry = (bounds.y + wy)
            .round()
            .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
        (rx, ry)
    };

    match event {
        WindowInputEvent::Move { x, y } => {
            let (rx, ry) = to_root_xy(x, y);
            fake_motion(conn, root, rx, ry)?;
        }
        WindowInputEvent::MouseDown {
            x,
            y,
            button,
            click_count: _,
            modifiers: _,
        } => {
            let (rx, ry) = to_root_xy(x, y);
            // Ensure target window is focused for HID mouse/keyboard interaction.
            let _ = ewmh::focus_window(conn, screen_num, atoms, xid);
            fake_motion(conn, root, rx, ry)?;
            // Do not synthesize transient modifier press/release in MouseDown/MouseUp;
            // modifiers are delivered via KeyDown/KeyUp so Shift-click / Ctrl-drag stay intact.
            fake_button(conn, root, mouse_button_to_x11(button), true)?;
        }
        WindowInputEvent::MouseUp {
            x,
            y,
            button,
            click_count: _,
            modifiers: _,
        } => {
            let (rx, ry) = to_root_xy(x, y);
            fake_motion(conn, root, rx, ry)?;
            fake_button(conn, root, mouse_button_to_x11(button), false)?;
        }
        WindowInputEvent::Scroll {
            x,
            y,
            dx,
            dy,
            pixel_delta,
            modifiers,
        } => {
            let (rx, ry) = to_root_xy(x, y);
            fake_motion(conn, root, rx, ry)?;
            let scale = if pixel_delta { 40.0 } else { 1.0 };
            let steps_y = (dy / scale).round().clamp(-12.0, 12.0) as i32;
            let steps_x = (dx / scale).round().clamp(-12.0, 12.0) as i32;
            with_modifiers(conn, root, modifiers, |c, r| {
                // X11 wheel buttons: 4 = up (dy < 0), 5 = down (dy > 0), 6 = left (dx < 0), 7 = right (dx > 0).
                if steps_y != 0 {
                    let btn = if steps_y < 0 { 4u8 } else { 5u8 };
                    for _ in 0..steps_y.unsigned_abs() {
                        fake_button(c, r, btn, true)?;
                        fake_button(c, r, btn, false)?;
                    }
                }
                if steps_x != 0 {
                    let btn = if steps_x < 0 { 6u8 } else { 7u8 };
                    for _ in 0..steps_x.unsigned_abs() {
                        fake_button(c, r, btn, true)?;
                        fake_button(c, r, btn, false)?;
                    }
                }
                Ok(())
            })?;
        }
        WindowInputEvent::KeyDown {
            dom_code,
            text,
            modifiers,
            repeat: _,
        } => {
            let _ = ewmh::focus_window(conn, screen_num, atoms, xid);
            if let Some(evdev) = dom_code_to_evdev(&dom_code) {
                let xkc = (evdev + X11_KEYCODE_OFFSET) as u8;
                fake_key(conn, root, xkc, true)?;
            } else if let Some(txt) = text {
                let _ = modifiers;
                type_text_xtest(conn, root, xkb_map, &txt)?;
            }
        }
        WindowInputEvent::KeyUp {
            dom_code,
            modifiers: _,
        } => {
            if let Some(evdev) = dom_code_to_evdev(&dom_code) {
                let xkc = (evdev + X11_KEYCODE_OFFSET) as u8;
                fake_key(conn, root, xkc, false)?;
            }
        }
        WindowInputEvent::TypeText { text } => {
            let _ = ewmh::focus_window(conn, screen_num, atoms, xid);
            type_text_xtest(conn, root, xkb_map, &text)?;
        }
        WindowInputEvent::Chord { chord } => {
            let _ = ewmh::focus_window(conn, screen_num, atoms, xid);
            if let Some((mods, key_tok)) = parse_chord(&chord)
                && let Some((evdev, needs_shift)) = xkb_map.lookup_chord_key(&key_tok)
            {
                let mut effective_mods = mods;
                if needs_shift {
                    effective_mods.shift = true;
                }
                let xkc = (evdev + X11_KEYCODE_OFFSET) as u8;
                with_modifiers(conn, root, effective_mods, |c, r| {
                    fake_key(c, r, xkc, true)?;
                    fake_key(c, r, xkc, false)
                })?;
            }
        }
    }

    conn.flush()
        .map_err(|e| HostError::Other(format!("X11 input flush: {e}")))?;
    Ok(WindowInputReply {
        ok: true,
        occluded_by_self: None,
    })
}

/// Dispatch a whole-desktop [`WindowInputEvent`] onto the X11 root screen offset by `origin`
/// via `XTest` (without EWMH window focus/activation).
pub fn dispatch_x11_display_input<C: Connection>(
    conn: &C,
    screen_num: usize,
    xkb_map: &XkbReverseMap,
    origin: (i32, i32),
    event: WindowInputEvent,
) -> Result<WindowInputReply, HostError> {
    check_input_allowed(&event, HostPlatform::LinuxX11)?;
    let root = conn.setup().roots[screen_num].root;
    let to_root_xy = |x: f64, y: f64| -> (i16, i16) {
        let rx = (f64::from(origin.0) + x)
            .round()
            .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
        let ry = (f64::from(origin.1) + y)
            .round()
            .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
        (rx, ry)
    };

    match event {
        WindowInputEvent::Move { x, y } => {
            let (rx, ry) = to_root_xy(x, y);
            fake_motion(conn, root, rx, ry)?;
        }
        WindowInputEvent::MouseDown {
            x,
            y,
            button,
            modifiers,
            ..
        } => {
            let (rx, ry) = to_root_xy(x, y);
            fake_motion(conn, root, rx, ry)?;
            with_modifiers(conn, root, modifiers, |c, r| {
                fake_button(c, r, mouse_button_to_x11(button), true)
            })?;
        }
        WindowInputEvent::MouseUp { x, y, button, .. } => {
            let (rx, ry) = to_root_xy(x, y);
            fake_motion(conn, root, rx, ry)?;
            fake_button(conn, root, mouse_button_to_x11(button), false)?;
        }
        WindowInputEvent::Scroll {
            x,
            y,
            dx,
            dy,
            pixel_delta,
            modifiers,
        } => {
            let (rx, ry) = to_root_xy(x, y);
            fake_motion(conn, root, rx, ry)?;
            let scale = if pixel_delta { 40.0 } else { 1.0 };
            let steps_y = (dy / scale).round().clamp(-12.0, 12.0) as i32;
            let steps_x = (dx / scale).round().clamp(-12.0, 12.0) as i32;
            with_modifiers(conn, root, modifiers, |c, r| {
                if steps_y != 0 {
                    let btn = if steps_y < 0 { 4u8 } else { 5u8 };
                    for _ in 0..steps_y.unsigned_abs() {
                        fake_button(c, r, btn, true)?;
                        fake_button(c, r, btn, false)?;
                    }
                }
                if steps_x != 0 {
                    let btn = if steps_x < 0 { 6u8 } else { 7u8 };
                    for _ in 0..steps_x.unsigned_abs() {
                        fake_button(c, r, btn, true)?;
                        fake_button(c, r, btn, false)?;
                    }
                }
                Ok(())
            })?;
        }
        WindowInputEvent::KeyDown {
            dom_code,
            text,
            modifiers: _,
            repeat: _,
        } => {
            if let Some(evdev) = dom_code_to_evdev(&dom_code) {
                let xkc = (evdev + X11_KEYCODE_OFFSET) as u8;
                fake_key(conn, root, xkc, true)?;
            } else if let Some(txt) = text {
                type_text_xtest(conn, root, xkb_map, &txt)?;
            }
        }
        WindowInputEvent::KeyUp {
            dom_code,
            modifiers: _,
        } => {
            if let Some(evdev) = dom_code_to_evdev(&dom_code) {
                let xkc = (evdev + X11_KEYCODE_OFFSET) as u8;
                fake_key(conn, root, xkc, false)?;
            }
        }
        WindowInputEvent::TypeText { text } => {
            type_text_xtest(conn, root, xkb_map, &text)?;
        }
        WindowInputEvent::Chord { chord } => {
            if let Some((mods, key_tok)) = parse_chord(&chord)
                && let Some((evdev, needs_shift)) = xkb_map.lookup_chord_key(&key_tok)
            {
                let mut effective_mods = mods;
                if needs_shift {
                    effective_mods.shift = true;
                }
                let xkc = (evdev + X11_KEYCODE_OFFSET) as u8;
                with_modifiers(conn, root, effective_mods, |c, r| {
                    fake_key(c, r, xkc, true)?;
                    fake_key(c, r, xkc, false)
                })?;
            }
        }
    }

    conn.flush()
        .map_err(|e| HostError::Other(format!("X11 display input flush: {e}")))?;
    Ok(WindowInputReply {
        ok: true,
        occluded_by_self: None,
    })
}

fn fake_motion<C: Connection>(conn: &C, root: Window, x: i16, y: i16) -> Result<(), HostError> {
    xtest::fake_input(conn, MOTION_NOTIFY_EVENT, 0, CURRENT_TIME, root, x, y, 0)
        .map_err(|e| HostError::Other(format!("XTest motion: {e}")))?;
    Ok(())
}

fn fake_button<C: Connection>(
    conn: &C,
    root: Window,
    button: u8,
    pressed: bool,
) -> Result<(), HostError> {
    let ev_type = if pressed {
        BUTTON_PRESS_EVENT
    } else {
        BUTTON_RELEASE_EVENT
    };
    xtest::fake_input(conn, ev_type, button, CURRENT_TIME, root, 0, 0, 0)
        .map_err(|e| HostError::Other(format!("XTest button: {e}")))?;
    Ok(())
}

fn fake_key<C: Connection>(
    conn: &C,
    root: Window,
    x11_keycode: u8,
    pressed: bool,
) -> Result<(), HostError> {
    let ev_type = if pressed {
        KEY_PRESS_EVENT
    } else {
        KEY_RELEASE_EVENT
    };
    xtest::fake_input(conn, ev_type, x11_keycode, CURRENT_TIME, root, 0, 0, 0)
        .map_err(|e| HostError::Other(format!("XTest key: {e}")))?;
    Ok(())
}

fn is_x11_keycode_held(keymap: &[u8; 32], x11_keycode: u8) -> bool {
    let byte_idx = (x11_keycode / 8) as usize;
    let bit_mask = 1u8 << (x11_keycode % 8);
    (keymap[byte_idx] & bit_mask) != 0
}

fn with_modifiers<C: Connection, F>(
    conn: &C,
    root: Window,
    mods: KeyModifiers,
    f: F,
) -> Result<(), HostError>
where
    F: FnOnce(&C, Window) -> Result<(), HostError>,
{
    let held_keymap = xproto::query_keymap(conn)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.keys)
        .unwrap_or([0u8; 32]);

    let mod_keys: &[(bool, u8, u8)] = &[
        (
            mods.ctrl,
            (EVDEV_KEY_LEFTCTRL + X11_KEYCODE_OFFSET) as u8,
            (97 + X11_KEYCODE_OFFSET) as u8,
        ),
        (
            mods.alt,
            (EVDEV_KEY_LEFTALT + X11_KEYCODE_OFFSET) as u8,
            (100 + X11_KEYCODE_OFFSET) as u8,
        ),
        (
            mods.meta,
            (EVDEV_KEY_LEFTMETA + X11_KEYCODE_OFFSET) as u8,
            (126 + X11_KEYCODE_OFFSET) as u8,
        ),
        (
            mods.shift,
            (EVDEV_KEY_LEFTSHIFT + X11_KEYCODE_OFFSET) as u8,
            (54 + X11_KEYCODE_OFFSET) as u8,
        ),
    ];

    let mut pressed_by_us = Vec::with_capacity(4);
    for &(active, left_kc, right_kc) in mod_keys {
        if active
            && !is_x11_keycode_held(&held_keymap, left_kc)
            && !is_x11_keycode_held(&held_keymap, right_kc)
        {
            fake_key(conn, root, left_kc, true)?;
            pressed_by_us.push(left_kc);
        }
    }
    let res = f(conn, root);
    for kc in pressed_by_us.into_iter().rev() {
        let _ = fake_key(conn, root, kc, false);
    }
    res
}

fn type_text_xtest<C: Connection>(
    conn: &C,
    root: Window,
    xkb_map: &XkbReverseMap,
    text: &str,
) -> Result<(), HostError> {
    let shift_kc = (EVDEV_KEY_LEFTSHIFT + X11_KEYCODE_OFFSET) as u8;
    for ch in text.chars() {
        let Some((evdev, needs_shift)) = xkb_map.lookup_char(ch) else {
            continue;
        };
        let xkc = (evdev + X11_KEYCODE_OFFSET) as u8;
        if needs_shift {
            fake_key(conn, root, shift_kc, true)?;
        }
        fake_key(conn, root, xkc, true)?;
        fake_key(conn, root, xkc, false)?;
        if needs_shift {
            fake_key(conn, root, shift_kc, false)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dom_code_maps_core_keys_to_evdev() {
        assert_eq!(dom_code_to_evdev("Escape"), Some(1));
        assert_eq!(dom_code_to_evdev("KeyA"), Some(30));
        assert_eq!(dom_code_to_evdev("Enter"), Some(28));
        assert_eq!(dom_code_to_evdev("Space"), Some(57));
        assert_eq!(dom_code_to_evdev("ArrowUp"), Some(103));
        assert_eq!(dom_code_to_evdev("Delete"), Some(111));
        assert_eq!(dom_code_to_evdev("ControlLeft"), Some(29));
        assert_eq!(dom_code_to_evdev("MetaLeft"), Some(125));
        assert_eq!(dom_code_to_evdev("NonExistentCode"), None);
    }

    #[test]
    fn xkb_reverse_map_resolves_ascii_and_chords() {
        let map = XkbReverseMap::from_default_keymap();
        let (ev_a, shift_a) = map.lookup_char('a').expect("lowercase a");
        assert_eq!(ev_a, 30);
        assert!(!shift_a);

        let (ev_big_a, shift_big_a) = map.lookup_char('A').expect("uppercase A");
        assert_eq!(ev_big_a, 30);
        assert!(shift_big_a);

        let (ev_tab, _) = map.lookup_chord_key("tab").expect("tab chord");
        assert_eq!(ev_tab, 15);
    }

    #[test]
    fn parse_chord_splits_modifiers_and_key() {
        let (mods, key) = parse_chord("ctrl+shift+c").expect("valid chord");
        assert!(mods.ctrl);
        assert!(mods.shift);
        assert!(!mods.alt);
        assert!(!mods.meta);
        assert_eq!(key, "c");
    }

    #[test]
    fn keymap_bit_check_detects_held_modifier_keycodes() {
        let mut keys = [0u8; 32];
        let shift_kc = (EVDEV_KEY_LEFTSHIFT + X11_KEYCODE_OFFSET) as u8;
        let ctrl_kc = (EVDEV_KEY_LEFTCTRL + X11_KEYCODE_OFFSET) as u8;
        assert!(!is_x11_keycode_held(&keys, shift_kc));
        keys[(shift_kc / 8) as usize] |= 1u8 << (shift_kc % 8);
        assert!(is_x11_keycode_held(&keys, shift_kc));
        assert!(!is_x11_keycode_held(&keys, ctrl_kc));
    }
}
