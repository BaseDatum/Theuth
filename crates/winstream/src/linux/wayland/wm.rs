//! Wayland compositor detection and window-management adapters (design 240 §2.0, §5):
//! - **Sway** (`swayipc-async 3`): window list, resize, focus, headless `create_output` parking
//! - **Hyprland** (IPC Unix socket): `j/clients` list, `resizewindowpixel`, `focuswindow`, headless output
//! - **KDE Plasma / KWin** (`zbus` `org.kde.KWin /Scripting`): ephemeral KWin JS for resize, focus, virtual-output move
//! - **Stock GNOME / Mutter**: reports `resize: false`, `virtual_display: false` (unattended headless Mutter `RecordVirtual` handled in `portal.rs`)

use std::path::PathBuf;

use serde::Deserialize;
use swayipc_async::{Connection as SwayConnection, Node, NodeType};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use zbus::Connection as DbusConnection;
use zbus::Proxy;

use crate::host::{HostError, WindowBounds, WindowId, WindowInfo, WindowResizeResult};

/// Identified Wayland compositor family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositorKind {
    /// GNOME Shell / Mutter (stock GNOME restricts programmatic resize & listing).
    GnomeMutter,
    /// KDE Plasma / KWin (supports resize & virtual output move via `/Scripting`).
    KdeKwin,
    /// Sway (wlroots; supports `swayipc-async` list/resize/focus/`create_output`).
    Sway,
    /// Hyprland (supports IPC socket list/resize/focus/headless output).
    Hyprland,
    /// Other wlroots compositor (e.g. River, Wayfire, Labwc).
    WlrootsOther,
    /// Unrecognized Wayland compositor.
    Unknown,
}

/// Static compositor capability flags derived from [`CompositorKind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompositorCaps {
    /// Whether programmatic window resize is supported by this compositor.
    pub resize: bool,
    /// Whether a virtual/headless output can be created and a window moved onto it.
    pub virtual_display_supported: bool,
    /// Whether the compositor supports programmatic window listing.
    pub can_list_windows: bool,
}

impl CompositorKind {
    /// Detect the running Wayland compositor from standard environment variables.
    #[must_use]
    pub fn detect() -> Self {
        if std::env::var_os("SWAYSOCK").is_some_and(|v| !v.is_empty()) {
            return Self::Sway;
        }
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|v| !v.is_empty()) {
            return Self::Hyprland;
        }
        let desktop = std::env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let session = std::env::var("DESKTOP_SESSION")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let combined = format!("{desktop}:{session}");

        if combined.contains("sway") {
            return Self::Sway;
        }
        if combined.contains("hyprland") {
            return Self::Hyprland;
        }
        if combined.contains("kde")
            || combined.contains("plasma")
            || std::env::var_os("KDE_FULL_SESSION").is_some()
        {
            return Self::KdeKwin;
        }
        if combined.contains("gnome") || combined.contains("ubuntu") || combined.contains("mutter")
        {
            return Self::GnomeMutter;
        }
        if combined.contains("wlroots")
            || combined.contains("river")
            || combined.contains("wayfire")
            || combined.contains("labwc")
            || combined.contains("niri")
        {
            return Self::WlrootsOther;
        }
        Self::Unknown
    }

    /// Capabilities exposed by this compositor (§2.0, §5).
    #[must_use]
    pub const fn caps(self) -> CompositorCaps {
        match self {
            Self::GnomeMutter => CompositorCaps {
                resize: false,
                virtual_display_supported: false,
                can_list_windows: false,
            },
            Self::KdeKwin => CompositorCaps {
                resize: true,
                virtual_display_supported: true,
                can_list_windows: false,
            },
            Self::Sway | Self::Hyprland => CompositorCaps {
                resize: true,
                virtual_display_supported: true,
                can_list_windows: true,
            },
            Self::WlrootsOther => CompositorCaps {
                resize: false,
                virtual_display_supported: false,
                can_list_windows: true,
            },
            Self::Unknown => CompositorCaps {
                resize: false,
                virtual_display_supported: false,
                can_list_windows: false,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Sway adapter (`swayipc-async 3`)
// ---------------------------------------------------------------------------

/// List top-level windows from Sway via `swayipc-async`.
pub async fn sway_list_windows(app_filter: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
    let mut conn = SwayConnection::new()
        .await
        .map_err(|e| HostError::Unavailable(format!("swayipc connect: {e}")))?;
    let tree = conn
        .get_tree()
        .await
        .map_err(|e| HostError::Other(format!("swayipc get_tree: {e}")))?;
    let outputs = conn.get_outputs().await.unwrap_or_default();
    let default_scale = outputs
        .iter()
        .find(|o| o.active)
        .and_then(|o| o.scale)
        .map(|s| s as f32)
        .filter(|&s| s > 0.0)
        .unwrap_or(1.0);

    let filter_lower = app_filter.map(str::to_ascii_lowercase);
    let mut out = Vec::new();
    collect_sway_nodes(&tree, default_scale, filter_lower.as_deref(), &mut out);
    Ok(out)
}

fn collect_sway_nodes(
    node: &Node,
    scale: f32,
    filter_lower: Option<&str>,
    out: &mut Vec<WindowInfo>,
) {
    let is_view = matches!(node.node_type, NodeType::Con | NodeType::FloatingCon)
        && node.nodes.is_empty()
        && node.floating_nodes.is_empty()
        && (node.pid.is_some() || node.app_id.is_some() || node.window_properties.is_some());

    if is_view {
        let title = node.name.clone().unwrap_or_default();
        let app_id = node.app_id.clone().or_else(|| {
            node.window_properties
                .as_ref()
                .and_then(|wp| wp.class.clone())
        });
        let app = app_id.clone().unwrap_or_else(|| title.clone());
        let matches = filter_lower.is_none_or(|f| {
            app.to_ascii_lowercase().contains(f) || title.to_ascii_lowercase().contains(f)
        });
        if matches {
            let pid = node.pid.and_then(|p| u32::try_from(p).ok()).unwrap_or(0);
            let bounds = WindowBounds {
                x: f64::from(node.rect.x),
                y: f64::from(node.rect.y),
                width: f64::from(node.rect.width.max(1)),
                height: f64::from(node.rect.height.max(1)),
            };
            out.push(WindowInfo {
                window_id: WindowId::Wayland(format!("sway-{}", node.id)),
                title,
                app,
                pid,
                bounds: Some(bounds),
                focused: node.focused,
                minimized: node.scratchpad_state.is_some()
                    && !matches!(
                        node.scratchpad_state,
                        Some(swayipc_async::ScratchpadState::None)
                    ),
                app_id,
                display_id: None,
                scale,
            });
        }
    }

    for child in &node.nodes {
        collect_sway_nodes(child, scale, filter_lower, out);
    }
    for child in &node.floating_nodes {
        collect_sway_nodes(child, scale, filter_lower, out);
    }
}

/// Parse a Sway container ID from a Wayland window ID suffix (`"sway-123"` or `"123"`).
#[must_use]
pub(crate) fn parse_sway_con_id(wl_id: &str) -> Option<i64> {
    wl_id
        .strip_prefix("sway-")
        .unwrap_or(wl_id)
        .parse::<i64>()
        .ok()
}

/// Query the current compositor bounds `(x, y, width, height)` of a Sway window (`con_id`).
pub async fn sway_get_window_bounds(wl_id: &str) -> Result<Option<WindowBounds>, HostError> {
    let con_id = parse_sway_con_id(wl_id)
        .ok_or_else(|| HostError::WindowNotFound(format!("invalid Sway window id: wl-{wl_id}")))?;
    let mut conn = SwayConnection::new()
        .await
        .map_err(|e| HostError::Unavailable(format!("swayipc connect: {e}")))?;
    let tree = conn
        .get_tree()
        .await
        .map_err(|e| HostError::Other(format!("swayipc get_tree: {e}")))?;
    Ok(find_sway_node(&tree, con_id).map(|n| WindowBounds {
        x: f64::from(n.rect.x),
        y: f64::from(n.rect.y),
        width: f64::from(n.rect.width.max(1)),
        height: f64::from(n.rect.height.max(1)),
    }))
}

/// Move a Sway window back to the primary non-headless output (if one exists) and restore its size.
pub async fn sway_restore_window(
    con_id: i64,
    width: f64,
    height: f64,
) -> Result<(), HostError> {
    let mut conn = SwayConnection::new()
        .await
        .map_err(|e| HostError::Unavailable(format!("swayipc connect: {e}")))?;
    if let Ok(outputs) = conn.get_outputs().await
        && let Some(primary) = outputs
            .iter()
            .find(|o| o.active && !o.name.starts_with("HEADLESS-"))
    {
        let _ = conn
            .run_command(format!("[con_id={con_id}] move to output {}", primary.name))
            .await;
    }
    let w = width.round().clamp(64.0, 16_384.0) as i32;
    let h = height.round().clamp(64.0, 16_384.0) as i32;
    let _ = conn
        .run_command(format!("[con_id={con_id}] resize set {w} px {h} px"))
        .await;
    Ok(())
}

/// Unplug any leftover `HEADLESS-*` outputs on Sway after restoring orphaned windows.
pub async fn sway_unplug_empty_headless_outputs() {
    let Ok(mut conn) = SwayConnection::new().await else {
        return;
    };
    let Ok(outputs) = conn.get_outputs().await else {
        return;
    };
    for out in outputs {
        if out.name.starts_with("HEADLESS-") {
            let _ = conn
                .run_command(format!("output {} unplug", out.name))
                .await;
        }
    }
}

/// Resize a Sway window (`con_id`) and read back its resulting geometry.
pub async fn sway_resize_window(
    wl_id: &str,
    width: f64,
    height: f64,
) -> Result<WindowResizeResult, HostError> {
    let con_id = parse_sway_con_id(wl_id)
        .ok_or_else(|| HostError::WindowNotFound(format!("invalid Sway window id: wl-{wl_id}")))?;
    let req_w = width.round().clamp(64.0, 16_384.0) as i32;
    let req_h = height.round().clamp(64.0, 16_384.0) as i32;

    let mut conn = SwayConnection::new()
        .await
        .map_err(|e| HostError::Unavailable(format!("swayipc connect: {e}")))?;
    let cmd = format!("[con_id={con_id}] floating enable, resize set {req_w} px {req_h} px");
    conn.run_command(cmd)
        .await
        .map_err(|e| HostError::Other(format!("swayipc resize command: {e}")))?;

    let tree = conn
        .get_tree()
        .await
        .map_err(|e| HostError::Other(format!("swayipc get_tree readback: {e}")))?;
    let found = find_sway_node(&tree, con_id);
    let (actual_w, actual_h) = found
        .map(|n| (f64::from(n.rect.width), f64::from(n.rect.height)))
        .unwrap_or((width, height));
    let clamped = (actual_w - width).abs() > 2.0 || (actual_h - height).abs() > 2.0;

    Ok(WindowResizeResult {
        requested_w: width,
        requested_h: height,
        actual_w,
        actual_h,
        clamped,
    })
}

fn find_sway_node(node: &Node, con_id: i64) -> Option<&Node> {
    if node.id == con_id {
        return Some(node);
    }
    for child in node.nodes.iter().chain(node.floating_nodes.iter()) {
        if let Some(found) = find_sway_node(child, con_id) {
            return Some(found);
        }
    }
    None
}

/// Focus a Sway window, optionally moving it back to the primary active output when `pop_out` is true.
pub async fn sway_focus_window(wl_id: &str, pop_out: bool) -> Result<(), HostError> {
    let con_id = parse_sway_con_id(wl_id)
        .ok_or_else(|| HostError::WindowNotFound(format!("invalid Sway window id: wl-{wl_id}")))?;
    let mut conn = SwayConnection::new()
        .await
        .map_err(|e| HostError::Unavailable(format!("swayipc connect: {e}")))?;
    if pop_out
        && let Ok(outputs) = conn.get_outputs().await
        && let Some(primary) = outputs
            .iter()
            .find(|o| o.active && !o.name.starts_with("HEADLESS-"))
    {
        let _ = conn
            .run_command(format!("[con_id={con_id}] move to output {}", primary.name))
            .await;
    }
    conn.run_command(format!("[con_id={con_id}] focus"))
        .await
        .map_err(|e| HostError::Other(format!("swayipc focus: {e}")))?;
    Ok(())
}

/// Create a Sway headless virtual output (`create_output`), returning its `HEADLESS-*` name.
pub async fn sway_create_headless_output(width: u32, height: u32) -> Result<String, HostError> {
    let mut conn = SwayConnection::new()
        .await
        .map_err(|e| HostError::Unavailable(format!("swayipc connect: {e}")))?;
    let before: Vec<String> = conn
        .get_outputs()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|o| o.name)
        .collect();
    conn.run_command("create_output")
        .await
        .map_err(|e| HostError::Other(format!("swayipc create_output: {e}")))?;
    let after = conn
        .get_outputs()
        .await
        .map_err(|e| HostError::Other(format!("swayipc get_outputs: {e}")))?;
    let new_name = after
        .into_iter()
        .map(|o| o.name)
        .find(|n| n.starts_with("HEADLESS-") && !before.contains(n))
        .ok_or_else(|| HostError::Unavailable("Sway did not create HEADLESS output".to_owned()))?;
    let _ = conn
        .run_command(format!("output {new_name} resolution {width}x{height}"))
        .await;
    Ok(new_name)
}

/// Unplug a previously created Sway headless virtual output.
pub async fn sway_destroy_headless_output(output_name: &str) {
    if let Ok(mut conn) = SwayConnection::new().await {
        let _ = conn
            .run_command(format!("output {output_name} unplug"))
            .await;
    }
}

/// Move a Sway window onto `output_name`.
pub async fn sway_move_to_output(wl_id: &str, output_name: &str) -> Result<(), HostError> {
    let con_id = parse_sway_con_id(wl_id)
        .ok_or_else(|| HostError::WindowNotFound(format!("invalid Sway window id: wl-{wl_id}")))?;
    let mut conn = SwayConnection::new()
        .await
        .map_err(|e| HostError::Unavailable(format!("swayipc connect: {e}")))?;
    conn.run_command(format!("[con_id={con_id}] move to output {output_name}"))
        .await
        .map_err(|e| HostError::Other(format!("swayipc move to output: {e}")))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Hyprland IPC socket adapter
// ---------------------------------------------------------------------------

fn hyprland_socket_path() -> Result<PathBuf, HostError> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
        .map_err(|_| HostError::Unavailable("HYPRLAND_INSTANCE_SIGNATURE not set".to_owned()))?;
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_owned());
    let modern = PathBuf::from(&runtime_dir)
        .join("hypr")
        .join(&sig)
        .join(".socket.sock");
    if modern.exists() {
        return Ok(modern);
    }
    Ok(PathBuf::from("/tmp")
        .join("hypr")
        .join(sig)
        .join(".socket.sock"))
}

async fn hyprland_request(cmd: &str) -> Result<String, HostError> {
    let path = hyprland_socket_path()?;
    let mut stream = UnixStream::connect(&path).await.map_err(|e| {
        HostError::Unavailable(format!(
            "cannot connect to Hyprland IPC {}: {e}",
            path.display()
        ))
    })?;
    stream
        .write_all(cmd.as_bytes())
        .await
        .map_err(HostError::Io)?;
    stream.shutdown().await.map_err(HostError::Io)?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.map_err(HostError::Io)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[derive(Debug, Deserialize)]
struct HyprClient {
    address: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    class: String,
    #[serde(default)]
    pid: i32,
    #[serde(default)]
    at: [i32; 2],
    #[serde(default)]
    size: [i32; 2],
    #[serde(default, rename = "focusHistoryID")]
    focus_history_id: i32,
    #[serde(default)]
    hidden: bool,
}

/// List top-level windows from Hyprland via its IPC socket (`j/clients`).
pub async fn hyprland_list_windows(app_filter: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
    let raw = hyprland_request("j/clients").await?;
    let clients: Vec<HyprClient> = serde_json::from_str(&raw)
        .map_err(|e| HostError::Protocol(format!("Hyprland j/clients JSON: {e}")))?;
    let filter_lower = app_filter.map(str::to_ascii_lowercase);

    let mut out = Vec::new();
    for c in clients {
        let app = if c.class.is_empty() {
            c.title.clone()
        } else {
            c.class.clone()
        };
        if let Some(ref f) = filter_lower
            && !app.to_ascii_lowercase().contains(f)
            && !c.title.to_ascii_lowercase().contains(f)
        {
            continue;
        }
        let addr_clean = c.address.trim_start_matches("0x");
        out.push(WindowInfo {
            window_id: WindowId::Wayland(format!("hypr-{addr_clean}")),
            title: c.title,
            app,
            pid: u32::try_from(c.pid).unwrap_or(0),
            bounds: Some(WindowBounds {
                x: f64::from(c.at[0]),
                y: f64::from(c.at[1]),
                width: f64::from(c.size[0].max(1)),
                height: f64::from(c.size[1].max(1)),
            }),
            focused: c.focus_history_id == 0,
            minimized: c.hidden,
            app_id: if c.class.is_empty() {
                None
            } else {
                Some(c.class)
            },
            display_id: None,
            scale: 1.0,
        });
    }
    Ok(out)
}

fn hypr_address_arg(wl_id: &str) -> String {
    let clean = wl_id
        .strip_prefix("hypr-")
        .unwrap_or(wl_id)
        .trim_start_matches("0x");
    format!("0x{clean}")
}

/// Resize a Hyprland window via IPC `dispatch resizewindowpixel` + readback.
pub async fn hyprland_resize_window(
    wl_id: &str,
    width: f64,
    height: f64,
) -> Result<WindowResizeResult, HostError> {
    let addr = hypr_address_arg(wl_id);
    let req_w = width.round().clamp(64.0, 16_384.0) as i32;
    let req_h = height.round().clamp(64.0, 16_384.0) as i32;
    let _ = hyprland_request(&format!("dispatch setfloating address:{addr}")).await;
    let _ = hyprland_request(&format!(
        "dispatch resizewindowpixel exact {req_w} {req_h},address:{addr}"
    ))
    .await?;

    let list = hyprland_list_windows(None).await.unwrap_or_default();
    let expected = WindowId::Wayland(wl_id.to_owned());
    let (actual_w, actual_h) = list
        .into_iter()
        .find(|w| w.window_id == expected)
        .and_then(|w| w.bounds)
        .map(|b| (b.width, b.height))
        .unwrap_or((width, height));
    let clamped = (actual_w - width).abs() > 2.0 || (actual_h - height).abs() > 2.0;

    Ok(WindowResizeResult {
        requested_w: width,
        requested_h: height,
        actual_w,
        actual_h,
        clamped,
    })
}

/// Focus a Hyprland window via IPC `dispatch focuswindow`.
pub async fn hyprland_focus_window(wl_id: &str) -> Result<(), HostError> {
    let addr = hypr_address_arg(wl_id);
    let _ = hyprland_request(&format!("dispatch focuswindow address:{addr}")).await?;
    Ok(())
}

/// Create a headless virtual output on Hyprland.
pub async fn hyprland_create_headless_output() -> Result<String, HostError> {
    let name = format!("HEADLESS-theuth-{}", hex::encode(rand::random::<[u8; 3]>()));
    let _ = hyprland_request(&format!("output create headless {name}")).await?;
    Ok(name)
}

/// Remove a headless virtual output on Hyprland.
pub async fn hyprland_destroy_headless_output(name: &str) {
    let _ = hyprland_request(&format!("output remove {name}")).await;
}

// ---------------------------------------------------------------------------
// KDE Plasma / KWin `/Scripting` adapter via `zbus 5`
// ---------------------------------------------------------------------------

/// Return `true` when `wl_id` can represent a real KWin window identifier or caption
/// (as opposed to a synthetic portal node id such as `"pw-42"`).
#[must_use]
pub fn is_real_kwin_window_id(wl_id: &str) -> bool {
    let trimmed = wl_id.trim();
    !trimmed.is_empty() && !trimmed.starts_with("pw-")
}

#[derive(Debug, Deserialize)]
struct KWinGeometryReport {
    found: bool,
    #[serde(default)]
    width: f64,
    #[serde(default)]
    height: f64,
}

struct KWinGeometryCallback {
    tx: Option<tokio::sync::oneshot::Sender<String>>,
}

#[zbus::interface(name = "io.theuth.KWinCallback")]
impl KWinGeometryCallback {
    fn report(&mut self, payload: String) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(payload);
        }
    }
}

fn parse_kwin_geometry_report(
    payload: &str,
    requested_w: f64,
    requested_h: f64,
) -> Result<WindowResizeResult, HostError> {
    let rep: KWinGeometryReport = serde_json::from_str(payload)
        .map_err(|e| HostError::Protocol(format!("invalid KWin geometry report: {e}")))?;
    if !rep.found {
        return Err(HostError::WindowNotFound(
            "KWin script did not match target window".to_owned(),
        ));
    }
    let actual_w = rep.width.max(1.0);
    let actual_h = rep.height.max(1.0);
    let clamped = (actual_w - requested_w).abs() > 2.0 || (actual_h - requested_h).abs() > 2.0;
    Ok(WindowResizeResult {
        requested_w,
        requested_h,
        actual_w,
        actual_h,
        clamped,
    })
}

async fn run_kwin_ephemeral_script_on(conn: &DbusConnection, js: &str) -> Result<(), HostError> {
    let plugin_name = format!("theuth_win_{}", hex::encode(rand::random::<[u8; 6]>()));
    let tmp_path = std::env::temp_dir().join(format!("{plugin_name}.js"));
    platform::files::write_private(&tmp_path, js.as_bytes()).map_err(HostError::Io)?;

    let scripting = match Proxy::new(
        conn,
        "org.kde.KWin",
        "/Scripting",
        "org.kde.kwin.Scripting",
    )
    .await
    {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(HostError::Unavailable(format!("KWin /Scripting proxy: {e}")));
        }
    };

    let path_str = tmp_path.to_string_lossy().into_owned();
    let script_id: i32 = match scripting
        .call("loadScript", &(path_str.as_str(), plugin_name.as_str()))
        .await
    {
        Ok(id) => id,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(HostError::Other(format!("KWin loadScript: {e}")));
        }
    };

    // Plasma 6 exposes `/Scripting/Script<id>`; Plasma 5 exposes `/<id>`.
    // `Proxy::new` only validates the object path locally, so branch to Plasma 5 on `run()` error.
    let p6_path = format!("/Scripting/Script{script_id}");
    let p5_path = format!("/{script_id}");
    let run_res = match Proxy::new(conn, "org.kde.KWin", p6_path.as_str(), "org.kde.kwin.Script")
        .await
    {
        Ok(proxy) => match proxy.call::<_, _, ()>("run", &()).await {
            Ok(()) => Ok(()),
            Err(p6_err) => {
                match Proxy::new(
                    conn,
                    "org.kde.KWin",
                    p5_path.as_str(),
                    "org.kde.kwin.Script",
                )
                .await
                {
                    Ok(p5_proxy) => p5_proxy.call::<_, _, ()>("run", &()).await.map_err(|p5_err| {
                        HostError::Other(format!(
                            "KWin Script.run failed on Plasma 6 ({p6_err}) and Plasma 5 ({p5_err})"
                        ))
                    }),
                    Err(e) => Err(HostError::Other(format!(
                        "KWin Script.run failed on Plasma 6 ({p6_err}); Plasma 5 proxy: {e}"
                    ))),
                }
            }
        },
        Err(e) => Err(HostError::Other(format!("KWin Script proxy: {e}"))),
    };

    let _ = scripting
        .call::<_, _, bool>("unloadScript", &(plugin_name.as_str(),))
        .await;
    let _ = std::fs::remove_file(&tmp_path);
    run_res
}

async fn run_kwin_ephemeral_script(js: &str) -> Result<(), HostError> {
    let conn = DbusConnection::session()
        .await
        .map_err(|e| HostError::Unavailable(format!("D-Bus session connect: {e}")))?;
    run_kwin_ephemeral_script_on(&conn, js).await
}

fn js_escape(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_owned())
}

/// Resize a KWin window matching `title_or_id` via an ephemeral KWin `/Scripting` JS snippet
/// and read back its resulting geometry over D-Bus callback (`callDBus`).
pub async fn kwin_resize_window(
    title_or_id: &str,
    width: f64,
    height: f64,
) -> Result<WindowResizeResult, HostError> {
    let conn = DbusConnection::session()
        .await
        .map_err(|e| HostError::Unavailable(format!("D-Bus session connect: {e}")))?;
    let service_name = conn
        .unique_name()
        .ok_or_else(|| HostError::Protocol("D-Bus connection has no unique name".to_owned()))?
        .as_str()
        .to_owned();
    let cb_path = format!(
        "/io/theuth/KWinCallback/{}",
        hex::encode(rand::random::<[u8; 6]>())
    );
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    conn.object_server()
        .at(cb_path.as_str(), KWinGeometryCallback { tx: Some(tx) })
        .await
        .map_err(|e| HostError::Other(format!("register KWin callback: {e}")))?;

    let w = width.round().clamp(64.0, 16_384.0) as i32;
    let h = height.round().clamp(64.0, 16_384.0) as i32;
    let needle = js_escape(title_or_id);
    let svc_js = js_escape(&service_name);
    let cb_js = js_escape(&cb_path);
    let js = format!(
        r#"
(function() {{
  var needle = {needle};
  var list = workspace.windowList ? workspace.windowList() : workspace.clientList();
  var found = false;
  var outW = 0;
  var outH = 0;
  for (var i = 0; i < list.length; i++) {{
    var c = list[i];
    if (!c) continue;
    var id = String(c.internalId || "");
    var cap = String(c.caption || "");
    if (id === needle || cap === needle || (needle.length > 0 && cap.indexOf(needle) !== -1)) {{
      var g = c.frameGeometry;
      c.frameGeometry = {{ x: g.x, y: g.y, width: {w}, height: {h} }};
      var after = c.frameGeometry;
      found = true;
      outW = Number(after.width || 0);
      outH = Number(after.height || 0);
      break;
    }}
  }}
  callDBus({svc_js}, {cb_js}, "io.theuth.KWinCallback", "Report", JSON.stringify({{
    found: found,
    width: outW,
    height: outH
  }}));
}})();
"#
    );

    let run_res = run_kwin_ephemeral_script_on(&conn, &js).await;
    let report = match run_res {
        Ok(()) => tokio::time::timeout(std::time::Duration::from_millis(500), rx).await,
        Err(e) => {
            let _ = conn
                .object_server()
                .remove::<KWinGeometryCallback, _>(cb_path.as_str())
                .await;
            return Err(e);
        }
    };
    let _ = conn
        .object_server()
        .remove::<KWinGeometryCallback, _>(cb_path.as_str())
        .await;

    match report {
        Ok(Ok(payload)) => parse_kwin_geometry_report(&payload, width, height),
        _ => Ok(WindowResizeResult {
            requested_w: width,
            requested_h: height,
            actual_w: f64::from(w),
            actual_h: f64::from(h),
            clamped: true,
        }),
    }
}

/// Focus a KWin window matching `title_or_id` via KWin `/Scripting`.
pub async fn kwin_focus_window(title_or_id: &str) -> Result<(), HostError> {
    let needle = js_escape(title_or_id);
    let js = format!(
        r#"
(function() {{
  var needle = {needle};
  var list = workspace.windowList ? workspace.windowList() : workspace.clientList();
  for (var i = 0; i < list.length; i++) {{
    var c = list[i];
    if (!c) continue;
    var id = String(c.internalId || "");
    var cap = String(c.caption || "");
    if (id === needle || cap === needle || (needle.length > 0 && cap.indexOf(needle) !== -1)) {{
      c.minimized = false;
      if ("activeWindow" in workspace) {{
        workspace.activeWindow = c;
      }} else {{
        workspace.activeClient = c;
      }}
      break;
    }}
  }}
}})();
"#
    );
    run_kwin_ephemeral_script(&js).await
}

/// Move a KWin window onto coordinates `(x, y)` (e.g. a portal `VIRTUAL` output).
pub async fn kwin_move_window(title_or_id: &str, x: i32, y: i32) -> Result<(), HostError> {
    let needle = js_escape(title_or_id);
    let js = format!(
        r#"
(function() {{
  var needle = {needle};
  var list = workspace.windowList ? workspace.windowList() : workspace.clientList();
  for (var i = 0; i < list.length; i++) {{
    var c = list[i];
    if (!c) continue;
    var id = String(c.internalId || "");
    var cap = String(c.caption || "");
    if (id === needle || cap === needle || (needle.length > 0 && cap.indexOf(needle) !== -1)) {{
      var g = c.frameGeometry;
      c.frameGeometry = {{ x: {x}, y: {y}, width: g.width, height: g.height }};
      break;
    }}
  }}
}})();
"#
    );
    run_kwin_ephemeral_script(&js).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kwin_window_id_rejects_synthetic_portal_node_ids() {
        assert!(!is_real_kwin_window_id(""));
        assert!(!is_real_kwin_window_id("pw-42"));
        assert!(!is_real_kwin_window_id("pw-1"));
        assert!(is_real_kwin_window_id("{1234-5678}"));
        assert!(is_real_kwin_window_id("Firefox"));
    }

    #[test]
    fn kwin_geometry_report_reads_actual_size_and_clamped_flag() {
        let exact = parse_kwin_geometry_report(
            r#"{"found":true,"width":1024,"height":768}"#,
            1024.0,
            768.0,
        )
        .expect("exact report");
        assert!(!exact.clamped);
        assert_eq!(exact.actual_w, 1024.0);
        assert_eq!(exact.actual_h, 768.0);

        let clamped = parse_kwin_geometry_report(
            r#"{"found":true,"width":800,"height":600}"#,
            1024.0,
            768.0,
        )
        .expect("clamped report");
        assert!(clamped.clamped);
        assert_eq!(clamped.actual_w, 800.0);
        assert_eq!(clamped.actual_h, 600.0);

        let missing = parse_kwin_geometry_report(
            r#"{"found":false,"width":0,"height":0}"#,
            1024.0,
            768.0,
        );
        assert!(matches!(missing, Err(HostError::WindowNotFound(_))));
    }

    #[test]
    fn parse_sway_con_id_handles_prefixed_and_raw_ids() {
        assert_eq!(parse_sway_con_id("sway-42"), Some(42));
        assert_eq!(parse_sway_con_id("99"), Some(99));
        assert_eq!(parse_sway_con_id("pw-12"), None);
    }
}
