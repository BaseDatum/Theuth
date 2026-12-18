//! Cross-platform host contract, window identifiers, capability flags, input
//! events, and refused-chord policy for live native window panes (design 240 §3).

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::frame::{CodecKind, Frame, PointerTarget};
use crate::restore::SavedWindowFrame;

/// Default maximum pixel edge for local loopback window streams.
pub const DEFAULT_LOCAL_MAX_EDGE: u32 = 2560;
/// Default maximum pixel edge for remote window streams (Link / mesh).
pub const DEFAULT_REMOTE_MAX_EDGE: u32 = 1440;
/// Default target frame rate for local loopback window streams.
pub const DEFAULT_LOCAL_FPS: u32 = 60;
/// Default target frame rate for remote window streams.
pub const DEFAULT_REMOTE_FPS: u32 = 30;
/// Default backing scale factor for local loopback window streams.
pub const DEFAULT_LOCAL_SCALE: u32 = 2;
/// Default backing scale factor for remote window streams.
pub const DEFAULT_REMOTE_SCALE: u32 = 1;

/// Active video encoder backend serving a window stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum EncoderBackend {
    /// macOS VideoToolbox hardware encoder.
    Videotoolbox,
    /// Windows Media Foundation hardware MFT encoder.
    Mediafoundation,
    /// Linux GStreamer VA-API hardware encoder.
    Vaapi,
    /// Linux GStreamer NVIDIA NVENC hardware encoder.
    Nvenc,
    /// CPU H.264 encoder via `openh264`.
    Openh264,
    /// Software JPEG fallback encoder.
    Jpeg,
}

/// Target host display platform (drives OS-appropriate UI affordances and shortcuts).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub enum HostPlatform {
    /// macOS WindowServer / Quartz.
    #[serde(rename = "macos")]
    Macos,
    /// Windows 10/11 DWM / WGC.
    #[serde(rename = "windows")]
    Windows,
    /// Linux X11 (desktop, Xvfb, or Xtigervnc sandbox VM).
    #[serde(rename = "linux-x11")]
    LinuxX11,
    /// Linux Wayland compositor (GNOME, KDE, Sway, Hyprland, wlroots).
    #[serde(rename = "linux-wayland")]
    LinuxWayland,
}

/// Input delivery mode for a streamed window pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum ControlMode {
    /// Background per-window input without moving the host hardware cursor.
    #[default]
    Pid,
    /// Global HID ("Take control") input driving the host hardware cursor / seat.
    Hid,
}

/// Which process hosts the platform window driver for a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum DriverHostKind {
    /// Hosted inside the signed `theuth-desktop` app over the private UDS socket.
    Desktop,
    /// Hosted in-process inside the `t` engine daemon.
    Engine,
    /// Unsupported-platform stub host.
    Fallback,
}

/// Unified capability object carried in both [`WindowOpenReply`] and
/// [`crate::frame::GeometryPayload`] (`0x05`).
///
/// Drives all platform-specific UI affordances without per-OS special-casing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WindowCapabilities {
    /// True when per-window background input works without moving the host
    /// hardware cursor (macOS `SLEventPostToPid`, Windows `PostMessageW` on
    /// classic Win32). When false, panes default and clamp to [`ControlMode::Hid`].
    pub background_input: bool,
    /// True when the host can programmatically resize the target window.
    pub resize: bool,
    /// True when virtual display parking is available or active.
    pub virtual_display: bool,
    /// True when global HID ("Take control") input is available on this session.
    pub take_control: bool,
    /// Active encoder backend serving this stream.
    pub encoder: EncoderBackend,
    /// Target host display platform.
    pub platform: HostPlatform,
}

impl WindowCapabilities {
    /// Default [`ControlMode`] implied by these capabilities.
    ///
    /// Always [`ControlMode::Hid`] when `background_input` is `false`.
    #[must_use]
    pub const fn default_control_mode(&self) -> ControlMode {
        if self.background_input {
            ControlMode::Pid
        } else {
            ControlMode::Hid
        }
    }

    /// Clamp a requested [`ControlMode`] against what this host/window supports.
    ///
    /// When `background_input` is `false`, the effective mode stays clamped to
    /// [`ControlMode::Hid`]. When `take_control` is `false` and `background_input`
    /// is `true`, stays clamped to [`ControlMode::Pid`].
    #[must_use]
    pub const fn clamp_control_mode(&self, requested: ControlMode) -> ControlMode {
        match requested {
            ControlMode::Pid if !self.background_input => ControlMode::Hid,
            ControlMode::Hid if !self.take_control && self.background_input => ControlMode::Pid,
            mode => mode,
        }
    }
}

/// Error returned when parsing a canonical [`WindowId`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid window_id {raw:?}: {reason}")]
pub struct WindowIdError {
    /// Raw string passed to the parser.
    pub raw: String,
    /// Human-readable reason parsing failed.
    pub reason: &'static str,
}

/// Canonical cross-platform native window or desktop-display identifier (§3.1).
///
/// Grammar:
/// - macOS window: `"w-<CGWindowID>"` (decimal `u32`, e.g. `"w-42"`)
/// - Windows window: `"hwnd-<hex>"` (lowercase hex `HWND`, e.g. `"hwnd-1a04f2"`)
/// - Linux X11 window: `"x11-<xid>"` (decimal `u32`, e.g. `"x11-2400007"`)
/// - Linux Wayland window: `"wl-<id>"` (compositor/portal id, e.g. `"wl-12"`)
/// - Linux Wayland interactive portal picker sentinel: `"wl-pick"`
/// - Whole desktop display: `"display-<id>"` (`"display-main"`, 1-based `"display-1"`,
///   `"display-2"`, or Wayland monitor portal picker `"display-pick"`)
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum WindowId {
    /// macOS `CGWindowID` (`"w-<u32>"`).
    MacOs(u32),
    /// Windows `HWND` handle value (`"hwnd-<hex>"`).
    Windows(u64),
    /// Linux X11 window XID (`"x11-<u32>"`).
    X11(u32),
    /// Linux Wayland compositor or portal window ID (`"wl-<id>"`).
    Wayland(String),
    /// Linux Wayland interactive `xdg-desktop-portal` window picker sentinel (`"wl-pick"`).
    WaylandPick,
    /// Whole desktop display target (`"display-<id>"`, e.g. `"display-main"`, `"display-1"`).
    Display(String),
}

impl WindowId {
    /// Returns the numeric native window ID when this variant carries one.
    #[must_use]
    pub fn native_u64(&self) -> Option<u64> {
        match self {
            Self::MacOs(id) => Some(u64::from(*id)),
            Self::Windows(hwnd) => Some(*hwnd),
            Self::X11(xid) => Some(u64::from(*xid)),
            Self::Wayland(_) | Self::WaylandPick | Self::Display(_) => None,
        }
    }

    /// Returns `true` if this is the `"wl-pick"` Wayland portal picker sentinel.
    #[must_use]
    pub const fn is_wayland_pick(&self) -> bool {
        matches!(self, Self::WaylandPick)
    }

    /// Returns `true` if this targets a whole desktop display (`"display-<id>"`).
    #[must_use]
    pub const fn is_display(&self) -> bool {
        matches!(self, Self::Display(_))
    }

    /// Returns the display selector key after `"display-"` when this is a desktop target.
    #[must_use]
    pub fn display_key(&self) -> Option<&str> {
        match self {
            Self::Display(k) => Some(k.as_str()),
            _ => None,
        }
    }

    /// Returns the 1-based display index when this is `"display-<N>"` (`N >= 1`).
    #[must_use]
    pub fn display_index(&self) -> Option<u32> {
        self.display_key()
            .and_then(|k| k.parse::<u32>().ok())
            .filter(|&n| n >= 1)
    }

    /// Expected [`HostPlatform`] family for this identifier.
    #[must_use]
    pub const fn platform(&self) -> HostPlatform {
        match self {
            Self::MacOs(_) => HostPlatform::Macos,
            Self::Windows(_) => HostPlatform::Windows,
            Self::X11(_) => HostPlatform::LinuxX11,
            Self::Wayland(_) | Self::WaylandPick => HostPlatform::LinuxWayland,
            Self::Display(_) => {
                #[cfg(target_os = "macos")]
                {
                    HostPlatform::Macos
                }
                #[cfg(target_os = "windows")]
                {
                    HostPlatform::Windows
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                {
                    HostPlatform::LinuxX11
                }
            }
        }
    }
}

impl fmt::Display for WindowId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MacOs(id) => write!(f, "w-{id}"),
            Self::Windows(hwnd) => write!(f, "hwnd-{hwnd:x}"),
            Self::X11(xid) => write!(f, "x11-{xid}"),
            Self::Wayland(id) => write!(f, "wl-{id}"),
            Self::WaylandPick => f.write_str("wl-pick"),
            Self::Display(id) => write!(f, "display-{id}"),
        }
    }
}

impl FromStr for WindowId {
    type Err = WindowIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = |reason: &'static str| WindowIdError {
            raw: s.to_owned(),
            reason,
        };
        if s.is_empty() {
            return Err(err("empty window id"));
        }
        if s == "wl-pick" {
            return Ok(Self::WaylandPick);
        }
        if let Some(rest) = s.strip_prefix("display-") {
            if rest.is_empty() {
                return Err(err("display id missing after 'display-'"));
            }
            if !rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            {
                return Err(err("display id contains invalid characters"));
            }
            return Ok(Self::Display(rest.to_owned()));
        }
        if let Some(rest) = s.strip_prefix("w-") {
            if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                return Err(err("macOS window id must be decimal digits after 'w-'"));
            }
            let id = rest
                .parse::<u32>()
                .map_err(|_| err("macOS window id out of u32 range"))?;
            return Ok(Self::MacOs(id));
        }
        if let Some(rest) = s.strip_prefix("hwnd-") {
            if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(err("Windows window id must be hex digits after 'hwnd-'"));
            }
            let hwnd = u64::from_str_radix(rest, 16)
                .map_err(|_| err("Windows window id out of u64 range"))?;
            return Ok(Self::Windows(hwnd));
        }
        if let Some(rest) = s.strip_prefix("x11-") {
            if rest.is_empty() {
                return Err(err("X11 window id missing after 'x11-'"));
            }
            let xid = if let Some(hex_rest) =
                rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X"))
            {
                if hex_rest.is_empty() || !hex_rest.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(err("invalid hex X11 window id"));
                }
                u32::from_str_radix(hex_rest, 16)
                    .map_err(|_| err("X11 window id out of u32 range"))?
            } else {
                if !rest.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(err(
                        "X11 window id must be decimal (or 0x hex) after 'x11-'",
                    ));
                }
                rest.parse::<u32>()
                    .map_err(|_| err("X11 window id out of u32 range"))?
            };
            return Ok(Self::X11(xid));
        }
        if let Some(rest) = s.strip_prefix("wl-") {
            if rest.is_empty() {
                return Err(err("Wayland window id missing after 'wl-'"));
            }
            if !rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
            {
                return Err(err("Wayland window id contains invalid characters"));
            }
            return Ok(Self::Wayland(rest.to_owned()));
        }
        Err(err(
            "expected prefix 'w-', 'hwnd-', 'x11-', 'wl-', 'wl-pick', or 'display-'",
        ))
    }
}

impl Serialize for WindowId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for WindowId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Split an optional `"<engine>:<window_id>"` prefix (§3.1).
///
/// Only splits when the part after `:` starts with a recognized window/display-ID prefix
/// (`w-`, `hwnd-`, `x11-`, `wl-`, `display-`), so raw IDs without an engine prefix pass
/// through unchanged.
#[must_use]
pub fn split_engine_prefix(raw: &str) -> (Option<&str>, &str) {
    if let Some((engine, rest)) = raw.split_once(':')
        && !engine.is_empty()
        && (rest.starts_with("w-")
            || rest.starts_with("hwnd-")
            || rest.starts_with("x11-")
            || rest.starts_with("wl-")
            || rest.starts_with("display-"))
    {
        return (Some(engine), rest);
    }
    (None, raw)
}

/// Physical monitor descriptor returned by [`Host::list_displays`] for whole-desktop viewing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct DisplayDescriptor {
    /// Canonical desktop target ID (`"display-1"`, `"display-2"`, ...).
    pub id: String,
    /// 1-based display index (primary display first, then sorted by `(x, y)`).
    pub index: u32,
    /// Native OS display ID (`CGDirectDisplayID`, `HMONITOR` handle, RandR output XID, etc.).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub native_id: u64,
    /// Human-readable display name.
    pub name: String,
    /// Whether this is the primary display.
    pub main: bool,
    /// Logical origin X in global desktop coordinates.
    pub x: f64,
    /// Logical origin Y in global desktop coordinates.
    pub y: f64,
    /// Logical width in points/pixels.
    pub width: f64,
    /// Logical height in points/pixels.
    pub height: f64,
    /// Backing display scale factor (`1.0`, `2.0`, etc.).
    pub scale: f32,
}

/// Screen capture and input injection permission state reported by [`Host::capture_permission`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct CapturePermissionState {
    /// True when the driver process has OS permission to capture the screen.
    pub capture_granted: bool,
    /// True when the driver process has OS permission to inject input (Accessibility on macOS).
    pub input_granted: bool,
    /// Human-readable reason when capture is unavailable or missing permission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub reason: Option<String>,
}

/// Logical screen rectangle of a native window.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WindowBounds {
    /// Left coordinate in logical display points.
    pub x: f64,
    /// Top coordinate in logical display points.
    pub y: f64,
    /// Width in logical display points.
    pub width: f64,
    /// Height in logical display points.
    pub height: f64,
}

/// Distance in logical points kept between a warped pointer and the window edge.
const POINTER_EDGE_MARGIN: f64 = 1.0;

/// Global logical-point position for warping the pointer to `target` inside `bounds`.
///
/// Fractions are clamped to `0.0..=1.0` (NaN becomes `0.5`), then the point is kept at least
/// [`POINTER_EDGE_MARGIN`] inside every edge. A window too small to hold the margin on an axis
/// gets its centre on that axis.
pub fn pointer_target_point(bounds: WindowBounds, target: &PointerTarget) -> (f64, f64) {
    fn axis(origin: f64, len: f64, fraction: f64) -> f64 {
        let fraction = if fraction.is_nan() {
            0.5
        } else {
            fraction.clamp(0.0, 1.0)
        };
        if len <= 2.0 * POINTER_EDGE_MARGIN {
            return origin + len / 2.0;
        }
        (origin + fraction * len).clamp(
            origin + POINTER_EDGE_MARGIN,
            origin + len - POINTER_EDGE_MARGIN,
        )
    }
    (
        axis(bounds.x, bounds.width, target.x),
        axis(bounds.y, bounds.height, target.y),
    )
}

/// Wire summary of a discoverable native window returned by `window_list` (§3.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WindowSummary {
    /// Canonical window identifier (`"w-42"`, `"hwnd-1a04f2"`, `"x11-2400007"`, `"wl-12"`).
    pub window_id: String,
    /// Window title.
    pub title: String,
    /// Application display name.
    pub app: String,
    /// Owning process ID.
    pub pid: u32,
    /// Current logical bounds, when known.
    pub bounds: Option<WindowBounds>,
    /// Whether this window is currently focused.
    pub focused: bool,
    /// Whether this window is currently minimized / iconified.
    pub minimized: bool,
}

fn default_scale() -> f32 {
    1.0
}

/// Rich host-side window descriptor returned by [`Host::list_windows`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    /// Parsed canonical window identifier.
    pub window_id: WindowId,
    /// Window title.
    pub title: String,
    /// Application display name.
    pub app: String,
    /// Owning process ID.
    pub pid: u32,
    /// Current logical bounds, when known.
    pub bounds: Option<WindowBounds>,
    /// Whether this window is currently focused.
    pub focused: bool,
    /// Whether this window is currently minimized / iconified.
    pub minimized: bool,
    /// Optional platform app identifier (macOS bundle id, Windows class name, Linux app_id/WM_CLASS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// Optional native display ID hosting the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_id: Option<u64>,
    /// Backing scale factor of the window's current display.
    #[serde(default = "default_scale")]
    pub scale: f32,
}

impl WindowInfo {
    /// Convert into the §3.2 RPC [`WindowSummary`] wire shape.
    #[must_use]
    pub fn into_summary(self) -> WindowSummary {
        WindowSummary {
            window_id: self.window_id.to_string(),
            title: self.title,
            app: self.app,
            pid: self.pid,
            bounds: self.bounds,
            focused: self.focused,
            minimized: self.minimized,
        }
    }
}

impl From<WindowInfo> for WindowSummary {
    fn from(info: WindowInfo) -> Self {
        info.into_summary()
    }
}

/// Request payload for `window_open`, Noise Link Mode 4, and mesh `ALPN_WINDOW` (§3.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WindowOpenReq {
    /// Platform window ID or `"wl-pick"` on Wayland.
    pub window_id: String,
    /// Optional target mesh engine ID or friendly name (`None` = local engine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// Codecs ordered by client preference/capability (e.g. `["avc1", "hvc1", "jpeg"]`).
    pub codecs: Vec<CodecKind>,
    /// Opt-in when client prefers `hvc1` over default `avc1`.
    #[serde(default)]
    pub prefer_hevc: bool,
    /// Longest pixel edge cap (default 2560 local / 1440 remote).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_edge: Option<u32>,
    /// Target frame rate (default 60 local / 30 remote).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,
    /// Backing scale factor (`1` or `2`; default `2` local, `1` remote).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<u32>,
}

/// Reply payload for `window_open` and Mode 4 / `ALPN_WINDOW` handshakes (§3.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WindowOpenReply {
    /// Unique stream identifier allocated by the hub/host.
    pub stream_id: String,
    /// Loopback binary WebSocket URL for local clients; `None` (`null`) for remote clients.
    pub ws_url: Option<String>,
    /// Negotiated wire codec.
    pub codec: CodecKind,
    /// Encoded video width in physical pixels.
    pub width_px: u32,
    /// Encoded video height in physical pixels.
    pub height_px: u32,
    /// Window width in logical points.
    pub logical_w: f64,
    /// Window height in logical points.
    pub logical_h: f64,
    /// Backing display scale factor.
    pub scale: f32,
    /// Current window title.
    pub title: String,
    /// Owning application name.
    pub app: String,
    /// Whether interactive input is permitted for this viewer.
    pub interactive: bool,
    /// Active input control mode (defaults to `Hid` whenever `!capabilities.background_input`).
    pub control_mode: ControlMode,
    /// True when streaming in-place without a virtual display.
    pub degraded_inplace: bool,
    /// Unified host/window capabilities driving UI affordances.
    pub capabilities: WindowCapabilities,
    /// Which process hosts the platform driver.
    pub driver_host: DriverHostKind,
}

/// Keyboard modifier flags attached to pointer, scroll, and key events (§3.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct KeyModifiers {
    /// Shift key pressed.
    #[serde(default)]
    pub shift: bool,
    /// Control key pressed.
    #[serde(default)]
    pub ctrl: bool,
    /// Alt / Option key pressed.
    #[serde(default)]
    pub alt: bool,
    /// Meta / Command / Super / Win key pressed.
    #[serde(default)]
    pub meta: bool,
}

impl KeyModifiers {
    /// Bitwise union of two modifier masks.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self {
            shift: self.shift || other.shift,
            ctrl: self.ctrl || other.ctrl,
            alt: self.alt || other.alt,
            meta: self.meta || other.meta,
        }
    }
}

/// Modifier key family corresponding to W3C DOM modifier `code` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModifierKey {
    /// Shift (`ShiftLeft` / `ShiftRight`).
    Shift,
    /// Control (`ControlLeft` / `ControlRight`).
    Ctrl,
    /// Alt / Option (`AltLeft` / `AltRight`).
    Alt,
    /// Meta / Command / Super / Win / OS (`MetaLeft` / `MetaRight` / `OSLeft` / `OSRight`).
    Meta,
}

/// Map a W3C DOM physical `code` string to its [`ModifierKey`] family, if it is a modifier key.
#[must_use]
pub fn modifier_key_for_dom_code(dom_code: &str) -> Option<ModifierKey> {
    match dom_code {
        "ShiftLeft" | "ShiftRight" | "Shift" => Some(ModifierKey::Shift),
        "ControlLeft" | "ControlRight" | "Control" => Some(ModifierKey::Ctrl),
        "AltLeft" | "AltRight" | "Alt" => Some(ModifierKey::Alt),
        "MetaLeft" | "MetaRight" | "OSLeft" | "OSRight" | "Meta" | "SuperLeft" | "SuperRight" => {
            Some(ModifierKey::Meta)
        }
        _ => None,
    }
}

/// Per-stream tracker of held modifier keys (`Control`/`Alt`/`Shift`/`Meta`/`OS`).
///
/// Prevents refused-chord bypass via split `KeyDown` sequences whose `modifiers`
/// field omits previously pressed modifiers (e.g. `KeyDown("MetaLeft")` followed
/// by `KeyDown("KeyL")` with zeroed modifiers on Windows), and generates synthetic
/// `KeyUp` events on stream close so modifiers never remain stuck down on the host.
#[derive(Clone, Debug, Default)]
pub struct HeldModifiers {
    held_codes: std::collections::BTreeSet<String>,
}

impl HeldModifiers {
    /// Returns `true` when no modifier keys are currently tracked as held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.held_codes.is_empty()
    }

    /// Aggregate [`KeyModifiers`] implied by all currently held modifier keys.
    #[must_use]
    pub fn modifiers(&self) -> KeyModifiers {
        let mut mods = KeyModifiers::default();
        for code in &self.held_codes {
            match modifier_key_for_dom_code(code) {
                Some(ModifierKey::Shift) => mods.shift = true,
                Some(ModifierKey::Ctrl) => mods.ctrl = true,
                Some(ModifierKey::Alt) => mods.alt = true,
                Some(ModifierKey::Meta) => mods.meta = true,
                None => {}
            }
        }
        mods
    }

    /// Check `event` against the refused-chord policy using `event.modifiers ∪ held`
    /// and update tracked held modifier state if the event is allowed.
    ///
    /// On refusal, tracked modifier state is left unchanged.
    pub fn check_and_apply(
        &mut self,
        event: &WindowInputEvent,
        platform: HostPlatform,
    ) -> Result<(), HostError> {
        self.check_and_apply_with_extra(event, KeyModifiers::default(), platform)
    }

    /// Same as [`Self::check_and_apply`], also unioning `extra_held` (e.g. modifiers
    /// held by sibling streams or RPC calls targeting the same window) into the check.
    pub fn check_and_apply_with_extra(
        &mut self,
        event: &WindowInputEvent,
        extra_held: KeyModifiers,
        platform: HostPlatform,
    ) -> Result<(), HostError> {
        let held = self.modifiers().union(extra_held);
        match event {
            WindowInputEvent::Chord { chord } => {
                if let Some(reason) = is_refused_chord_with_modifiers(chord, held, platform) {
                    return Err(HostError::RefusedInput(reason.to_owned()));
                }
            }
            WindowInputEvent::KeyDown {
                dom_code,
                modifiers,
                ..
            } => {
                let effective = modifiers.union(held);
                if let Some(reason) = is_refused_key_event(dom_code, effective, platform) {
                    return Err(HostError::RefusedInput(reason.to_owned()));
                }
                if modifier_key_for_dom_code(dom_code).is_some() {
                    self.held_codes.insert(dom_code.clone());
                }
            }
            WindowInputEvent::KeyUp { dom_code, .. } => {
                if let Some(kind) = modifier_key_for_dom_code(dom_code) {
                    if matches!(dom_code.as_str(), "Shift" | "Control" | "Alt" | "Meta") {
                        self.held_codes
                            .retain(|c| modifier_key_for_dom_code(c) != Some(kind));
                    } else {
                        self.held_codes.remove(dom_code);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Drain all currently held modifier keys into synthetic [`WindowInputEvent::KeyUp`]
    /// release events (used on stream close / disconnect / shutdown).
    pub fn drain_release_events(&mut self) -> Vec<WindowInputEvent> {
        let codes: Vec<String> = self.held_codes.iter().cloned().collect();
        let mut events = Vec::with_capacity(codes.len());
        for code in codes {
            self.held_codes.remove(&code);
            events.push(WindowInputEvent::KeyUp {
                dom_code: code,
                modifiers: self.modifiers(),
            });
        }
        events
    }
}

/// Mouse button identifier for [`WindowInputEvent`] (§3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    /// Primary / left mouse button.
    Left,
    /// Secondary / right mouse button.
    Right,
    /// Middle / scroll-wheel mouse button.
    Middle,
}

/// Pointer, scroll, and keyboard input event routed to a streamed native window (§3.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WindowInputEvent {
    /// Move pointer to window-local logical coordinates `(x, y)`.
    Move {
        /// Window-local logical X coordinate.
        x: f64,
        /// Window-local logical Y coordinate.
        y: f64,
    },
    /// Mouse button press at window-local logical coordinates `(x, y)`.
    MouseDown {
        /// Window-local logical X coordinate.
        x: f64,
        /// Window-local logical Y coordinate.
        y: f64,
        /// Mouse button pressed.
        button: MouseButton,
        /// Click multiplicity (1 = single, 2 = double, 3 = triple).
        click_count: u32,
        /// Active keyboard modifiers.
        modifiers: KeyModifiers,
    },
    /// Mouse button release at window-local logical coordinates `(x, y)`.
    MouseUp {
        /// Window-local logical X coordinate.
        x: f64,
        /// Window-local logical Y coordinate.
        y: f64,
        /// Mouse button released.
        button: MouseButton,
        /// Click multiplicity.
        click_count: u32,
        /// Active keyboard modifiers.
        modifiers: KeyModifiers,
    },
    /// Scroll wheel / trackpad gesture at window-local logical coordinates `(x, y)`.
    Scroll {
        /// Window-local logical X coordinate.
        x: f64,
        /// Window-local logical Y coordinate.
        y: f64,
        /// Horizontal scroll delta.
        dx: f64,
        /// Vertical scroll delta.
        dy: f64,
        /// True when deltas are pixel-precision (`WheelEvent.DOM_DELTA_PIXEL`).
        pixel_delta: bool,
        /// Active keyboard modifiers.
        modifiers: KeyModifiers,
    },
    /// Physical key press identified by W3C DOM `KeyboardEvent.code`.
    KeyDown {
        /// W3C DOM physical key code (e.g. `"KeyA"`, `"Enter"`, `"ArrowUp"`).
        dom_code: String,
        /// Optional UTF-8 character text produced by the key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// Active keyboard modifiers.
        modifiers: KeyModifiers,
        /// True when this event is an OS auto-repeat.
        #[serde(default)]
        repeat: bool,
    },
    /// Physical key release identified by W3C DOM `KeyboardEvent.code`.
    KeyUp {
        /// W3C DOM physical key code.
        dom_code: String,
        /// Active keyboard modifiers.
        modifiers: KeyModifiers,
    },
    /// Commit a Unicode string (soft keyboard / IME / paste-like typing).
    TypeText {
        /// UTF-8 text to type into the window.
        text: String,
    },
    /// Synthesize a named key chord (e.g. `"cmd+c"`, `"alt+tab"`, `"ctrl+c"`).
    Chord {
        /// Chord specification string (e.g. `"cmd+v"`).
        chord: String,
    },
}

/// Result of delivering a single [`WindowInputEvent`] (§3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WindowInputReply {
    /// Whether the event was accepted and dispatched.
    pub ok: bool,
    /// Optional hint that the target window is currently occluded by `theuth` itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occluded_by_self: Option<bool>,
}

/// Result of a best-effort programmatic window resize (§3.2).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WindowResizeResult {
    /// Requested logical width.
    pub requested_w: f64,
    /// Requested logical height.
    pub requested_h: f64,
    /// Actual logical width read back from the OS after resizing.
    pub actual_w: f64,
    /// Actual logical height read back from the OS after resizing.
    pub actual_h: f64,
    /// True when the OS or app clamped the resize (or resize is unsupported).
    pub clamped: bool,
}

/// Type alias matching the §3.2 JSON-RPC reply name.
pub type WindowResizeReply = WindowResizeResult;

/// Reply from switching input control mode (`pid` ↔ `hid`) (§3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ControlModeReply {
    /// Effective control mode after clamping against [`WindowCapabilities`].
    pub mode: ControlMode,
    /// Whether the stream is currently running in-place without a virtual display.
    pub degraded_inplace: bool,
    /// Current capabilities for this window.
    pub capabilities: WindowCapabilities,
}

/// Stream open parameters handed to [`Host::open_stream`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamConfig {
    /// Client codec preferences in priority order.
    pub codecs: Vec<CodecKind>,
    /// Client prefers `hvc1` over default `avc1` when supported.
    pub prefer_hevc: bool,
    /// Host policy permitting HEVC negotiation (`computer.window_hevc`).
    pub allow_hevc: bool,
    /// Longest pixel edge cap.
    pub max_edge: u32,
    /// Target capture/encode frame rate.
    pub fps: u32,
    /// Desired HiDPI backing scale (`1` or `2`).
    pub scale: u32,
}

impl StreamConfig {
    /// Build a [`StreamConfig`] from a client [`WindowOpenReq`] with local or remote defaults.
    #[must_use]
    pub fn from_req(req: &WindowOpenReq, remote: bool, allow_hevc: bool) -> Self {
        let codecs = if req.codecs.is_empty() {
            vec![CodecKind::Avc1, CodecKind::Jpeg]
        } else {
            req.codecs.clone()
        };
        Self {
            codecs,
            prefer_hevc: req.prefer_hevc,
            allow_hevc,
            max_edge: req.max_edge.unwrap_or(if remote {
                DEFAULT_REMOTE_MAX_EDGE
            } else {
                DEFAULT_LOCAL_MAX_EDGE
            }),
            fps: req.fps.unwrap_or(if remote {
                DEFAULT_REMOTE_FPS
            } else {
                DEFAULT_LOCAL_FPS
            }),
            scale: req.scale.unwrap_or(if remote {
                DEFAULT_REMOTE_SCALE
            } else {
                DEFAULT_LOCAL_SCALE
            }),
        }
    }

    /// Negotiate the wire [`CodecKind`] given what the host encoder can produce.
    #[must_use]
    pub fn negotiate_codec(&self, supports_avc1: bool, supports_hvc1: bool) -> CodecKind {
        let can_hvc1 = supports_hvc1 && self.allow_hevc && self.codecs.contains(&CodecKind::Hvc1);
        let can_avc1 = supports_avc1 && self.codecs.contains(&CodecKind::Avc1);
        if self.prefer_hevc && can_hvc1 {
            return CodecKind::Hvc1;
        }
        if can_avc1 {
            return CodecKind::Avc1;
        }
        if can_hvc1 {
            return CodecKind::Hvc1;
        }
        CodecKind::Jpeg
    }
}

/// Live quality adjustment sent to an active window stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct QualityUpdate {
    /// Optional updated maximum pixel edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_edge: Option<u32>,
    /// Optional updated target frame rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,
    /// Optional updated backing scale factor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<u32>,
    /// Optional multiplicative bitrate factor (e.g. `0.75` on backpressure drop, `1.10` on recovery).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate_factor: Option<f32>,
}

/// Serializable metadata returned when a [`Host`] opens a live stream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StreamMeta {
    /// Unique identifier for this host stream subscription.
    pub stream_id: String,
    /// Resolved concrete window ID (important when opening `"wl-pick"` on Wayland).
    pub window_id: WindowId,
    /// Negotiated video codec.
    pub codec: CodecKind,
    /// Encoded frame width in physical pixels.
    pub width_px: u32,
    /// Encoded frame height in physical pixels.
    pub height_px: u32,
    /// Window width in logical points.
    pub logical_w: f64,
    /// Window height in logical points.
    pub logical_h: f64,
    /// Backing display scale factor.
    pub scale: f32,
    /// Window title at open time.
    pub title: String,
    /// Application name at open time.
    pub app: String,
    /// Initial active control mode (clamped against `capabilities`).
    pub control_mode: ControlMode,
    /// True when streaming in-place without a virtual display.
    pub degraded_inplace: bool,
    /// Unified capabilities for this window and encoder.
    pub capabilities: WindowCapabilities,
}

impl StreamMeta {
    /// Convert host stream metadata into a wire [`WindowOpenReply`].
    #[must_use]
    pub fn into_open_reply(
        self,
        ws_url: Option<String>,
        interactive: bool,
        driver_host: DriverHostKind,
    ) -> WindowOpenReply {
        WindowOpenReply {
            stream_id: self.stream_id,
            ws_url,
            codec: self.codec,
            width_px: self.width_px,
            height_px: self.height_px,
            logical_w: self.logical_w,
            logical_h: self.logical_h,
            scale: self.scale,
            title: self.title,
            app: self.app,
            interactive,
            control_mode: self.capabilities.clamp_control_mode(self.control_mode),
            degraded_inplace: self.degraded_inplace,
            capabilities: self.capabilities,
            driver_host,
        }
    }
}

/// Active window stream returned by [`Host::open_stream`].
pub struct OpenedStream {
    /// Stream metadata (dimensions, codec, resolved window ID, capabilities).
    pub meta: StreamMeta,
    /// Encoded binary frames (`VideoConfig`, `VideoKey`, `VideoDelta`, `JpegFrame`, `Geometry`, `Closed`, `Error`).
    pub frames: mpsc::Receiver<Frame>,
}

/// Construction configuration for [`crate::LocalHost`] and platform host drivers.
#[derive(Clone, Debug)]
pub struct HostConfig {
    /// State directory holding `window-pane-restore.json` and portal token files.
    pub data_dir: PathBuf,
    /// Permit HEVC (`hvc1`) negotiation when client & host HW support it.
    pub window_hevc: bool,
    /// Windows only: allow opt-in parking on an already-installed Virtual-Display-Driver.
    pub windows_vdd_auto: bool,
    /// Linux Wayland only: optional override path for `window-portal-tokens.json`.
    pub linux_portal_tokens: Option<PathBuf>,
}

impl HostConfig {
    /// Create a default host configuration rooted at `data_dir`.
    #[must_use]
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            window_hevc: true,
            windows_vdd_auto: true,
            linux_portal_tokens: None,
        }
    }
}

/// Errors produced by [`Host`], [`crate::LocalHost`], [`crate::RemoteHost`], and [`crate::WindowBridge`].
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// Live window streaming is unsupported on this OS or session.
    #[error("unsupported platform: {0}")]
    UnsupportedPlatform(String),
    /// Requested window does not exist or is no longer open.
    #[error("window not found: {0}")]
    WindowNotFound(String),
    /// Requested stream ID is unknown or already closed.
    #[error("stream not found: {0}")]
    StreamNotFound(String),
    /// Missing OS permission, TCC grant, UIPI elevation mismatch, or policy refusal.
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    /// Dangerous keyboard chord refused by safety policy.
    #[error("refused dangerous input chord: {0}")]
    RefusedInput(String),
    /// Window identifier syntax error.
    #[error("{0}")]
    InvalidWindowId(#[from] WindowIdError),
    /// Host driver or transport is temporarily unavailable or disconnected.
    #[error("window host unavailable: {0}")]
    Unavailable(String),
    /// Wire/IPC protocol violation.
    #[error("window stream protocol error: {0}")]
    Protocol(String),
    /// Underlying I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Catch-all error message.
    #[error("{0}")]
    Other(String),
}

impl From<anyhow::Error> for HostError {
    fn from(err: anyhow::Error) -> Self {
        Self::Other(format!("{err:#}"))
    }
}

/// Cross-platform window capture, encode, resize, and input host contract (§2.1, §5).
#[async_trait]
pub trait Host: Send + Sync {
    /// Which process hosts this driver (`Desktop`, `Engine`, or `Fallback`).
    fn driver_host(&self) -> DriverHostKind;

    /// Display platform reported by this host.
    fn platform(&self) -> HostPlatform;

    /// List visible/restorable native windows, optionally filtering by case-insensitive app substring.
    async fn list_windows(&self, app_filter: Option<&str>) -> Result<Vec<WindowInfo>, HostError>;

    /// List attached desktop displays (main first, then by `(x, y)`), 1-based `index`.
    async fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, HostError> {
        Ok(Vec::new())
    }

    /// Probe screen-capture and input-injection permissions on the driver process.
    ///
    /// When `prompt` is `true` and capture permission is missing, surfaces the OS permission
    /// prompt on the host if supported (e.g. macOS `CGRequestScreenCaptureAccess`).
    async fn capture_permission(&self, prompt: bool) -> Result<CapturePermissionState, HostError> {
        let _ = prompt;
        Ok(CapturePermissionState {
            capture_granted: true,
            input_granted: true,
            reason: None,
        })
    }

    /// Start capturing and encoding `window_id`, returning initial metadata and a live frame stream.
    async fn open_stream(
        &self,
        window_id: &WindowId,
        config: StreamConfig,
    ) -> Result<OpenedStream, HostError>;

    /// Stop an active stream by `stream_id`, restoring the window when its last stream closes.
    async fn close_stream(&self, stream_id: &str) -> Result<(), HostError>;

    /// Deliver a pointer, scroll, or keyboard event to `window_id`.
    async fn send_input(
        &self,
        window_id: &WindowId,
        event: WindowInputEvent,
    ) -> Result<WindowInputReply, HostError>;

    /// Attempt to resize `window_id` to `(width, height)` logical points and return clamped readback.
    async fn resize_window(
        &self,
        window_id: &WindowId,
        width: f64,
        height: f64,
    ) -> Result<WindowResizeResult, HostError>;

    /// Focus/raise `window_id`; if `pop_out` is true, move it back to the primary display first.
    async fn focus_window(&self, window_id: &WindowId, pop_out: bool) -> Result<(), HostError>;

    /// Warp the real pointer to `target` inside `window_id`, using the window's current bounds.
    ///
    /// Called by the hub after [`Host::focus_window`] when the client asked for a warp. Best
    /// effort: only the macOS host implements it; Windows, X11 and Wayland keep this no-op
    /// default (not implemented there yet).
    async fn warp_pointer(
        &self,
        window_id: &WindowId,
        target: PointerTarget,
    ) -> Result<(), HostError> {
        let _ = (window_id, target);
        Ok(())
    }

    /// Switch input control mode (`Pid` vs `Hid`) for `window_id`, returning the effective clamped mode.
    async fn set_control_mode(
        &self,
        window_id: &WindowId,
        mode: ControlMode,
    ) -> Result<ControlModeReply, HostError>;

    /// Force an immediate IDR keyframe on active stream(s) for `window_id`.
    async fn request_idr(&self, window_id: &WindowId) -> Result<(), HostError>;

    /// Apply live quality or bitrate adjustments to active stream(s) for `window_id`.
    async fn update_quality(
        &self,
        window_id: &WindowId,
        quality: QualityUpdate,
    ) -> Result<(), HostError> {
        let _ = (window_id, quality);
        Ok(())
    }

    /// Restore windows persisted in `window-pane-restore.json` by a crashed previous host process.
    async fn restore_orphaned(&self, entries: &[SavedWindowFrame]) -> Result<(), HostError> {
        let _ = entries;
        Ok(())
    }

    /// Gracefully stop all active streams, restore all moved windows, and tear down virtual displays.
    async fn shutdown(&self) -> Result<(), HostError>;
}

/// Check whether a textual chord (e.g. `"cmd+q"`, `"ctrl+alt+del"`, `"win+l"`) is
/// refused on `platform`. Returns a canonical label describing the refused chord.
#[must_use]
pub fn is_refused_chord(chord: &str, platform: HostPlatform) -> Option<&'static str> {
    is_refused_chord_with_modifiers(chord, KeyModifiers::default(), platform)
}

/// Check whether a textual chord combined with already-`held` modifiers is refused on `platform`.
#[must_use]
pub fn is_refused_chord_with_modifiers(
    chord: &str,
    held: KeyModifiers,
    platform: HostPlatform,
) -> Option<&'static str> {
    let mut mods = held;
    let mut key: Option<String> = None;

    for raw_part in chord.split('+') {
        let part = raw_part.trim().to_ascii_lowercase();
        if part.is_empty() {
            continue;
        }
        match part.as_str() {
            "shift" => mods.shift = true,
            "ctrl" | "control" => mods.ctrl = true,
            "alt" | "opt" | "option" => mods.alt = true,
            "cmd" | "command" | "meta" | "super" | "win" | "windows" => mods.meta = true,
            other => {
                key = Some(normalize_key_token(other));
            }
        }
    }

    let key = key.as_deref()?;
    check_normalized_chord(key, mods, platform)
}

/// Check whether a raw W3C DOM `KeyDown` event (`dom_code` + `modifiers`) matches a
/// refused dangerous chord on `platform`.
#[must_use]
pub fn is_refused_key_event(
    dom_code: &str,
    modifiers: KeyModifiers,
    platform: HostPlatform,
) -> Option<&'static str> {
    let key = normalize_dom_code(dom_code);
    check_normalized_chord(&key, modifiers, platform)
}

/// Enforce the shared refused-chord safety policy on any [`WindowInputEvent`].
pub fn check_input_allowed(
    event: &WindowInputEvent,
    platform: HostPlatform,
) -> Result<(), HostError> {
    match event {
        WindowInputEvent::Chord { chord } => {
            if let Some(reason) = is_refused_chord(chord, platform) {
                return Err(HostError::RefusedInput(reason.to_owned()));
            }
        }
        WindowInputEvent::KeyDown {
            dom_code,
            modifiers,
            ..
        } => {
            if let Some(reason) = is_refused_key_event(dom_code, *modifiers, platform) {
                return Err(HostError::RefusedInput(reason.to_owned()));
            }
        }
        _ => {}
    }
    Ok(())
}

fn normalize_key_token(token: &str) -> String {
    match token {
        "del" | "delete" | "forwarddelete" => "delete".to_owned(),
        "esc" | "escape" => "escape".to_owned(),
        "bs" | "backspace" => "backspace".to_owned(),
        other => other.to_owned(),
    }
}

fn normalize_dom_code(dom_code: &str) -> String {
    if let Some(letter) = dom_code.strip_prefix("Key")
        && letter.len() == 1
    {
        return letter.to_ascii_lowercase();
    }
    match dom_code {
        "Delete" => "delete".to_owned(),
        "Escape" => "escape".to_owned(),
        "Backspace" => "backspace".to_owned(),
        other => other.to_ascii_lowercase(),
    }
}

fn check_normalized_chord(
    key: &str,
    mods: KeyModifiers,
    platform: HostPlatform,
) -> Option<&'static str> {
    // Universal secure-attention / reboot chord.
    if mods.ctrl && mods.alt && key == "delete" {
        return Some("ctrl+alt+del");
    }

    match platform {
        HostPlatform::Macos => {
            if mods.meta && mods.shift && !mods.ctrl && !mods.alt && key == "q" {
                return Some("cmd+shift+q");
            }
            if mods.meta && !mods.ctrl && !mods.alt && !mods.shift && key == "q" {
                return Some("cmd+q");
            }
            if mods.meta && mods.alt && !mods.ctrl && !mods.shift && key == "escape" {
                return Some("cmd+opt+esc");
            }
            if mods.ctrl && mods.meta && !mods.alt && !mods.shift && key == "q" {
                return Some("ctrl+cmd+q");
            }
        }
        HostPlatform::Windows => {
            if mods.meta && !mods.ctrl && !mods.alt && !mods.shift && key == "l" {
                return Some("win+l");
            }
        }
        HostPlatform::LinuxX11 | HostPlatform::LinuxWayland => {
            if mods.ctrl && mods.alt && key == "backspace" {
                return Some("ctrl+alt+backspace");
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wb(x: f64, y: f64, width: f64, height: f64) -> WindowBounds {
        WindowBounds {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn pointer_point_centre_and_corners() {
        let b = wb(100.0, 200.0, 400.0, 300.0);
        assert_eq!(
            pointer_target_point(b, &PointerTarget { x: 0.5, y: 0.5 }),
            (300.0, 350.0)
        );
        // Corners stay 1pt strictly inside.
        assert_eq!(
            pointer_target_point(b, &PointerTarget { x: 0.0, y: 0.0 }),
            (101.0, 201.0)
        );
        assert_eq!(
            pointer_target_point(b, &PointerTarget { x: 1.0, y: 1.0 }),
            (499.0, 499.0)
        );
    }

    #[test]
    fn pointer_point_handles_negative_origin() {
        let b = wb(-1920.0, -100.0, 1000.0, 500.0);
        assert_eq!(
            pointer_target_point(b, &PointerTarget { x: 0.25, y: 0.5 }),
            (-1670.0, 150.0)
        );
    }

    #[test]
    fn pointer_point_clamps_out_of_range_and_nan() {
        let b = wb(0.0, 0.0, 100.0, 100.0);
        assert_eq!(
            pointer_target_point(b, &PointerTarget { x: -3.0, y: 9.0 }),
            (1.0, 99.0)
        );
        assert_eq!(
            pointer_target_point(
                b,
                &PointerTarget {
                    x: f64::INFINITY,
                    y: f64::NEG_INFINITY
                }
            ),
            (99.0, 1.0)
        );
        assert_eq!(
            pointer_target_point(
                b,
                &PointerTarget {
                    x: f64::NAN,
                    y: f64::NAN
                }
            ),
            (50.0, 50.0)
        );
    }

    #[test]
    fn pointer_point_tiny_window_uses_centre() {
        // 2pt wide cannot hold a 1pt margin on both sides: centre on that axis.
        let b = wb(10.0, 20.0, 2.0, 1.0);
        assert_eq!(
            pointer_target_point(b, &PointerTarget { x: 0.0, y: 1.0 }),
            (11.0, 20.5)
        );
    }

    #[test]
    fn window_id_round_trip_all_grammars() {
        let cases = [
            ("w-42", WindowId::MacOs(42), "w-42"),
            ("hwnd-1a04f2", WindowId::Windows(0x1a04f2), "hwnd-1a04f2"),
            ("hwnd-1A04F2", WindowId::Windows(0x1a04f2), "hwnd-1a04f2"),
            ("x11-2400007", WindowId::X11(2_400_007), "x11-2400007"),
            ("x11-0x240007", WindowId::X11(0x240007), "x11-2359303"),
            ("wl-12", WindowId::Wayland("12".to_owned()), "wl-12"),
            (
                "wl-kwin_abc-1.2",
                WindowId::Wayland("kwin_abc-1.2".to_owned()),
                "wl-kwin_abc-1.2",
            ),
            ("wl-pick", WindowId::WaylandPick, "wl-pick"),
            (
                "display-main",
                WindowId::Display("main".to_owned()),
                "display-main",
            ),
            ("display-1", WindowId::Display("1".to_owned()), "display-1"),
            (
                "display-pick",
                WindowId::Display("pick".to_owned()),
                "display-pick",
            ),
        ];

        for (raw, expected, canonical) in cases {
            let parsed: WindowId = raw.parse().unwrap_or_else(|e| panic!("parse {raw}: {e}"));
            assert_eq!(parsed, expected);
            assert_eq!(parsed.to_string(), canonical);

            let json = serde_json::to_string(&parsed).unwrap();
            assert_eq!(json, format!("\"{canonical}\""));
            let back: WindowId = serde_json::from_str(&json).unwrap();
            assert_eq!(back, expected);
        }
    }

    #[test]
    fn window_id_rejects_malformed() {
        for bad in [
            "",
            "42",
            "w-",
            "w-abc",
            "w--1",
            "hwnd-",
            "hwnd-xyz",
            "x11-",
            "x11-zzzz",
            "x11-0x",
            "wl-",
            "wl-bad id",
            "display-",
            "display-bad id",
            "foo-123",
        ] {
            assert!(bad.parse::<WindowId>().is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn split_engine_prefix_handles_remote_and_local() {
        assert_eq!(
            split_engine_prefix("p50:hwnd-1a04f2"),
            (Some("p50"), "hwnd-1a04f2")
        );
        assert_eq!(
            split_engine_prefix("lab:x11-2400007"),
            (Some("lab"), "x11-2400007")
        );
        assert_eq!(split_engine_prefix("mac:wl-pick"), (Some("mac"), "wl-pick"));
        assert_eq!(
            split_engine_prefix("333:display-1"),
            (Some("333"), "display-1")
        );
        assert_eq!(
            split_engine_prefix("p50:display-main"),
            (Some("p50"), "display-main")
        );
        assert_eq!(split_engine_prefix("display-1"), (None, "display-1"));
        assert_eq!(split_engine_prefix("w-42"), (None, "w-42"));
        assert_eq!(split_engine_prefix("wl-a:b"), (None, "wl-a:b"));
    }

    #[test]
    fn capabilities_default_and_clamp_to_hid() {
        let linux_caps = WindowCapabilities {
            background_input: false,
            resize: true,
            virtual_display: false,
            take_control: true,
            encoder: EncoderBackend::Openh264,
            platform: HostPlatform::LinuxX11,
        };
        assert_eq!(linux_caps.default_control_mode(), ControlMode::Hid);
        assert_eq!(
            linux_caps.clamp_control_mode(ControlMode::Pid),
            ControlMode::Hid
        );
        assert_eq!(
            linux_caps.clamp_control_mode(ControlMode::Hid),
            ControlMode::Hid
        );

        let mac_caps = WindowCapabilities {
            background_input: true,
            resize: true,
            virtual_display: true,
            take_control: true,
            encoder: EncoderBackend::Videotoolbox,
            platform: HostPlatform::Macos,
        };
        assert_eq!(mac_caps.default_control_mode(), ControlMode::Pid);
        assert_eq!(
            mac_caps.clamp_control_mode(ControlMode::Pid),
            ControlMode::Pid
        );
        assert_eq!(
            mac_caps.clamp_control_mode(ControlMode::Hid),
            ControlMode::Hid
        );

        let val = serde_json::to_value(linux_caps).unwrap();
        assert_eq!(val["platform"], "linux-x11");
        assert_eq!(val["encoder"], "openh264");
        assert_eq!(val["background_input"], false);
    }

    #[test]
    fn refused_chord_policy_per_platform() {
        // Universal
        for plat in [
            HostPlatform::Macos,
            HostPlatform::Windows,
            HostPlatform::LinuxX11,
            HostPlatform::LinuxWayland,
        ] {
            assert_eq!(is_refused_chord("ctrl+alt+del", plat), Some("ctrl+alt+del"));
            assert_eq!(
                is_refused_key_event(
                    "Delete",
                    KeyModifiers {
                        ctrl: true,
                        alt: true,
                        ..Default::default()
                    },
                    plat
                ),
                Some("ctrl+alt+del")
            );
            assert_eq!(is_refused_chord("ctrl+c", plat), None);
        }

        // macOS
        assert_eq!(
            is_refused_chord("cmd+q", HostPlatform::Macos),
            Some("cmd+q")
        );
        assert_eq!(
            is_refused_chord("cmd+shift+q", HostPlatform::Macos),
            Some("cmd+shift+q")
        );
        assert_eq!(
            is_refused_chord("cmd+opt+esc", HostPlatform::Macos),
            Some("cmd+opt+esc")
        );
        assert_eq!(is_refused_chord("cmd+c", HostPlatform::Macos), None);

        // Windows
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

        // check_input_allowed
        let bad_ev = WindowInputEvent::Chord {
            chord: "cmd+q".to_owned(),
        };
        assert!(matches!(
            check_input_allowed(&bad_ev, HostPlatform::Macos),
            Err(HostError::RefusedInput(_))
        ));
    }

    #[test]
    fn held_modifiers_blocks_split_keydown_refused_chords_and_releases_on_close() {
        let key_down = |code: &str| WindowInputEvent::KeyDown {
            dom_code: code.to_owned(),
            text: None,
            modifiers: KeyModifiers::default(),
            repeat: false,
        };
        let key_up = |code: &str| WindowInputEvent::KeyUp {
            dom_code: code.to_owned(),
            modifiers: KeyModifiers::default(),
        };

        // Windows: MetaLeft + KeyL (with zeroed event.modifiers) must be refused.
        let mut win_held = HeldModifiers::default();
        win_held
            .check_and_apply(&key_down("MetaLeft"), HostPlatform::Windows)
            .unwrap();
        let err = win_held
            .check_and_apply(&key_down("KeyL"), HostPlatform::Windows)
            .unwrap_err();
        assert!(matches!(err, HostError::RefusedInput(ref r) if r == "win+l"));

        // OSLeft alias on Windows also blocks KeyL.
        let mut os_held = HeldModifiers::default();
        os_held
            .check_and_apply(&key_down("OSLeft"), HostPlatform::Windows)
            .unwrap();
        assert!(matches!(
            os_held.check_and_apply(&key_down("KeyL"), HostPlatform::Windows),
            Err(HostError::RefusedInput(ref r)) if r == "win+l"
        ));

        // Releasing MetaLeft allows KeyL again.
        win_held
            .check_and_apply(&key_up("MetaLeft"), HostPlatform::Windows)
            .unwrap();
        assert!(win_held.is_empty());
        win_held
            .check_and_apply(&key_down("KeyL"), HostPlatform::Windows)
            .unwrap();

        // All platforms: ControlLeft + AltLeft + Delete (with zeroed modifiers) must be refused.
        for plat in [
            HostPlatform::Macos,
            HostPlatform::Windows,
            HostPlatform::LinuxX11,
            HostPlatform::LinuxWayland,
        ] {
            let mut held = HeldModifiers::default();
            held.check_and_apply(&key_down("ControlLeft"), plat)
                .unwrap();
            held.check_and_apply(&key_down("AltLeft"), plat).unwrap();
            let err = held.check_and_apply(&key_down("Delete"), plat).unwrap_err();
            assert!(
                matches!(err, HostError::RefusedInput(ref r) if r == "ctrl+alt+del"),
                "plat={plat:?} err={err:?}"
            );

            // Draining on stream close releases both held modifiers cleanly.
            let releases = held.drain_release_events();
            assert_eq!(releases.len(), 2);
            assert!(held.is_empty());
            assert!(
                releases
                    .iter()
                    .all(|e| matches!(e, WindowInputEvent::KeyUp { .. }))
            );
        }

        // Linux: ControlLeft + AltLeft + Backspace (with zeroed modifiers) must be refused.
        for plat in [HostPlatform::LinuxX11, HostPlatform::LinuxWayland] {
            let mut held = HeldModifiers::default();
            held.check_and_apply(&key_down("ControlLeft"), plat)
                .unwrap();
            held.check_and_apply(&key_down("AltLeft"), plat).unwrap();
            let err = held
                .check_and_apply(&key_down("Backspace"), plat)
                .unwrap_err();
            assert!(
                matches!(err, HostError::RefusedInput(ref r) if r == "ctrl+alt+backspace"),
                "plat={plat:?} err={err:?}"
            );
        }
    }

    #[test]
    fn input_event_json_matches_contract() {
        let ev = WindowInputEvent::MouseDown {
            x: 10.5,
            y: 20.0,
            button: MouseButton::Left,
            click_count: 2,
            modifiers: KeyModifiers {
                shift: true,
                ..Default::default()
            },
        };
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["kind"], "mouse_down");
        assert_eq!(v["button"], "left");
        assert_eq!(v["click_count"], 2);
        assert_eq!(v["modifiers"]["shift"], true);
        let round: WindowInputEvent = serde_json::from_value(v).unwrap();
        assert_eq!(round, ev);
    }

    #[test]
    fn codec_negotiation_respects_defaults_and_hevc_opt_in() {
        let req = WindowOpenReq {
            window_id: "w-1".to_owned(),
            engine: None,
            codecs: vec![CodecKind::Avc1, CodecKind::Hvc1, CodecKind::Jpeg],
            prefer_hevc: false,
            max_edge: None,
            fps: None,
            scale: None,
        };
        let cfg = StreamConfig::from_req(&req, false, true);
        assert_eq!(cfg.negotiate_codec(true, true), CodecKind::Avc1);

        let mut hevc_req = req.clone();
        hevc_req.prefer_hevc = true;
        let cfg_hevc = StreamConfig::from_req(&hevc_req, true, true);
        assert_eq!(cfg_hevc.negotiate_codec(true, true), CodecKind::Hvc1);
        assert_eq!(cfg_hevc.negotiate_codec(true, false), CodecKind::Avc1);
        assert_eq!(cfg_hevc.negotiate_codec(false, false), CodecKind::Jpeg);

        let cfg_hevc_disabled = StreamConfig::from_req(&hevc_req, true, false);
        assert_eq!(
            cfg_hevc_disabled.negotiate_codec(true, true),
            CodecKind::Avc1
        );
    }
}
