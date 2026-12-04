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

fn parse_sway_con_id(wl_id: &str) -> Option<i64> {
    wl_id
        .strip_prefix("sway-")
        .unwrap_or(wl_id)
        .parse::<i64>()
        .ok()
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

async fn run_kwin_ephemeral_script(js: &str) -> Result<(), HostError> {
    let conn = DbusConnection::session()
        .await
        .map_err(|e| HostError::Unavailable(format!("D-Bus session connect: {e}")))?;
    let plugin_name = format!("theuth_win_{}", hex::encode(rand::random::<[u8; 6]>()));
    let tmp_path = std::env::temp_dir().join(format!("{plugin_name}.js"));
    platform::files::write_private(&tmp_path, js.as_bytes()).map_err(HostError::Io)?;

    let scripting = Proxy::new(
        &conn,
        "org.kde.KWin",
        "/Scripting",
        "org.kde.kwin.Scripting",
    )
    .await
    .map_err(|e| HostError::Unavailable(format!("KWin /Scripting proxy: {e}")))?;

    let path_str = tmp_path.to_string_lossy().into_owned();
    let script_id: i32 = scripting
        .call("loadScript", &(path_str.as_str(), plugin_name.as_str()))
        .await
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            HostError::Other(format!("KWin loadScript: {e}"))
        })?;

    // Plasma 6 exposes `/Scripting/Script<id>`; Plasma 5 used `/<id>`.
    let script_obj = format!("/Scripting/Script{script_id}");
    if let Ok(script_proxy) = Proxy::new(
        &conn,
        "org.kde.KWin",
        script_obj.as_str(),
        "org.kde.kwin.Script",
    )
    .await
    {
        let _ = script_proxy.call::<_, _, ()>("run", &()).await;
    } else if let Ok(script_proxy) = Proxy::new(
        &conn,
        "org.kde.KWin",
        format!("/{script_id}").as_str(),
        "org.kde.kwin.Script",
    )
    .await
    {
        let _ = script_proxy.call::<_, _, ()>("run", &()).await;
    }

    let _ = scripting
        .call::<_, _, bool>("unloadScript", &(plugin_name.as_str(),))
        .await;
    let _ = std::fs::remove_file(&tmp_path);
    Ok(())
}

fn js_escape(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_owned())
}

/// Resize a KWin window matching `title_or_id` via an ephemeral KWin `/Scripting` JS snippet.
pub async fn kwin_resize_window(
    title_or_id: &str,
    width: f64,
    height: f64,
) -> Result<WindowResizeResult, HostError> {
    let w = width.round().clamp(64.0, 16_384.0) as i32;
    let h = height.round().clamp(64.0, 16_384.0) as i32;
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
      c.frameGeometry = {{ x: g.x, y: g.y, width: {w}, height: {h} }};
      break;
    }}
  }}
}})();
"#
    );
    run_kwin_ephemeral_script(&js).await?;
    Ok(WindowResizeResult {
        requested_w: width,
        requested_h: height,
        actual_w: f64::from(w),
        actual_h: f64::from(h),
        clamped: false,
    })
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
