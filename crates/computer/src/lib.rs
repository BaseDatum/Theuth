//! Computer plugin (design doc 27): the model sees and drives the user's
//! desktop through the `computer_*` tools — one composite screenshot of
//! every display as an image part ([`screen`], [`frame`]), enigo pointer and
//! keyboard input on one thread ([`input`]), `Risk` as the only gate
//! ([`tools`]), the accessibility tree with headless element actions over
//! agent-desktop ([`a11y`], 161) and the clipboard ([`clipboard`], 161) —
//! and the platform's native-app tools ([`native`], 153 §11).
//! The [`Computer`] actor exists so RPC has a lookup target.
//!
//! Public surface consumed by other plugins:
//! - commands on the [`COMPUTER_ACTOR`] actor ([`Computer`]): [`Permissions`],
//!   [`ScreenContext`] (96 §6)
//! - [`NATIVE_APPS_SKILL`]: the binary-owned `skills/native-apps.md`

pub mod a11y;
pub mod ax;
pub mod clipboard;
pub mod context;
pub mod frame;
pub mod input;
pub mod native;
mod png;
pub mod pointer;
pub mod screen;
pub mod show_desktop;
pub mod show_window;
pub mod tools;
pub mod window_hub;
mod worker;
/// Screens RPC server and client traits.
pub mod rpc;
pub use rpc::rpc_module;
pub use show_desktop::{DisplayArg, ShowDesktopArgs};
pub use show_window::{ComputerWindowEvent, DesktopViewingEvent, ShowWindowArgs};
pub use window_hub::{CallerKind, DesktopStatus, WindowHub};
#[cfg(not(target_os = "ios"))]
pub use window_hub::{
    WindowAlpnHandler, WindowDialerSlot, WindowMeshDialer, handle_window_alpn, window_alpn_handler,
};

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ::tools::{
    CloseAck, CloseTree, REGISTRY_ACTOR, RegisterLifecycle, RegisterPrompt, RegisterTool,
    ToolRegistry,
};
use kameo::actor::Spawn;
use kameo::message::{Context, Message};
use runtime::Runtime;
use serde::{Deserialize, Serialize};

/// Registry name of the [`Computer`] actor (27 §3.5).
pub const COMPUTER_ACTOR: &str = "computer";

/// `skills/native-apps.md` (153 §11.4): AppleScript / Shortcuts / PowerShell
/// recipes for the native-app tools, written by `theuth`'s first run.
pub const NATIVE_APPS_SKILL: &str = include_str!("../native-apps.md");

/// Policy governing remote owner access to live native window panes (design 240 §3.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RemoteWindowPolicy {
    /// Full streaming + input + resize + control mode for authenticated remote owner devices (default).
    #[default]
    Allow,
    /// Streaming allowed (`interactive: false`); remote input/resize/focus/control-mode refused.
    ViewOnly,
    /// Remote window listing, opening, Mode 4, and `ALPN_WINDOW` refused.
    Off,
}

/// Windows Virtual-Display-Driver opt-in policy (design 240 §3.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum WindowsVddMode {
    /// Use an already-installed `VirtualDrivers/Virtual-Display-Driver` if present; never installs one.
    #[default]
    Auto,
    /// Always stream in-place via WGC without activating a virtual display.
    Off,
}

/// `computer:` config section (27 §5, 240 §3.3). Every field has a default; the section
/// may be absent.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputerConfig {
    /// `false`: no actor, no tools, no prompt block, no input thread.
    pub enabled: bool,
    /// Long edge of a screenshot after logical scaling (17 §1; ~1280 for
    /// Anthropic click accuracy).
    pub max_edge: u32,
    /// `screen_context` (96 §6.8).
    pub screen_context: ScreenContextConfig,
    /// 240 §3.3: policy for remote owner devices viewing/controlling native windows.
    pub remote_windows: RemoteWindowPolicy,
    /// 240 §3.3: permit HEVC (`hvc1`) negotiation when client & host HW support it.
    pub window_hevc: bool,
    /// 240 §3.3: Windows opt-in Virtual-Display-Driver mode (`auto` | `off`).
    pub windows_vdd: WindowsVddMode,
    /// 240 §3.3: optional path override for Linux Wayland portal `restore_token` store.
    pub linux_portal_tokens: Option<PathBuf>,
}

impl Default for ComputerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_edge: 1568,
            screen_context: ScreenContextConfig::default(),
            remote_windows: RemoteWindowPolicy::Allow,
            window_hevc: true,
            windows_vdd: WindowsVddMode::Auto,
            linux_portal_tokens: None,
        }
    }
}

/// `computer.screen_context:` (96 §6.8). Every field has a default.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenContextConfig {
    /// Overview long edge.
    pub max_edge: u32,
    /// A crop is downscaled only above this long edge.
    pub crop_edge: u32,
    /// At most this many crops per call, in gesture precedence.
    pub max_crops: usize,
    /// `off` never calls AX even when granted.
    pub accessibility: AxMode,
    /// Elements reported per gesture.
    pub max_elements: usize,
    /// Label/value length cap in characters.
    pub value_chars: usize,
}

impl Default for ScreenContextConfig {
    fn default() -> Self {
        Self {
            max_edge: 1568,
            crop_edge: 1024,
            max_crops: 3,
            accessibility: AxMode::Auto,
            max_elements: 6,
            value_chars: 80,
        }
    }
}

/// Whether `screen_context` reads the accessibility tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AxMode {
    /// Read it when the client asks and the process is trusted.
    Auto,
    /// Never.
    Off,
}

/// One display as shown by `/computer` and Settings › Computer.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct DisplayInfo {
    /// 1-based; what `computer_screenshot { display }` accepts.
    pub index: u32,
    /// OS display name.
    pub name: String,
    /// The primary display.
    pub main: bool,
    /// Logical width.
    pub width: u32,
    /// Logical height.
    pub height: u32,
    /// Physical pixels per logical point.
    pub scale: f32,
}

/// Reply to [`Permissions`]: the two TCC booleans (both `true` off macOS),
/// the attached displays and a note naming the pane and the responsible app.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PermissionStatus {
    /// `AXIsProcessTrusted`: input events will be delivered.
    pub accessibility: bool,
    /// `CGPreflightScreenCaptureAccess`: screenshots will show content.
    pub screen_recording: bool,
    /// Main first, then by position.
    pub displays: Vec<DisplayInfo>,
    /// Where to grant and to which app; empty off macOS.
    pub note: String,
}

/// `ask` → [`PermissionStatus`]. Non-prompting probes (27 §0.8).
#[derive(Clone, Copy, Debug)]
pub struct Permissions;

/// `screen_context` request (96 §6.3): the pointer path in logical global
/// points, the trail colour (`#rrggbb`), the press-to-release span, and
/// whether the client wants the accessibility tree read.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ScreenContextReq {
    /// The pointer path, press to release, in logical global points.
    pub samples: Vec<pointer::Sample>,
    /// Trail colour as `#rrggbb`; unparsable falls back to theuth's green.
    pub color: String,
    /// Press-to-release duration.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub since_ms: u64,
    /// Read the accessibility tree (AND-ed with config and the TCC grant).
    pub accessibility: bool,
}

/// `screen_context` reply: one `[screen …]` line per visited display and the
/// PNGs written under `<data_dir>/attachments/` (overviews, then crops).
#[derive(Clone, Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ScreenContextReply {
    /// One `[screen <i>/<n> …]` line per visited display (96 §6.6).
    pub lines: Vec<String>,
    /// Overview PNGs in visit order, then crops; each ≤ 5 MB.
    pub files: Vec<PathBuf>,
}

/// `ask` → `Result<ScreenContextReply, String>` (96 §6.4).
#[derive(Clone, Debug)]
pub struct ScreenContext(pub ScreenContextReq);

/// `ask` → `Arc<WindowHub>` (240 §3.2, §3.7): used by `ScreensApi` and `ALPN_WINDOW`.
#[derive(Clone, Copy, Debug)]
pub struct GetWindowHub;

/// Wrapper implementing [`kameo::Reply`] for [`Arc<WindowHub>`].
#[derive(Clone, kameo::Reply)]
pub struct WindowHubHandle(pub Arc<WindowHub>);

/// The [`COMPUTER_ACTOR`] actor. Tools hold [`tools::Ctx`] directly; the
/// actor answers [`Permissions`] and keeps the shared state (and with it the
/// input thread) alive for the process.
#[derive(kameo::Actor)]
pub struct Computer {
    /// Shared tool state.
    pub ctx: Arc<tools::Ctx>,
    /// `<data_dir>`: `screen_context` writes under `attachments/` and `computer/tmp`.
    pub data_dir: PathBuf,
}

impl Message<Permissions> for Computer {
    type Reply = PermissionStatus;

    async fn handle(&mut self, _: Permissions, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let displays = match tokio::task::spawn_blocking(screen::displays).await {
            Ok(Ok(ds)) => ds,
            Ok(Err(e)) => {
                tracing::warn!("display enumeration failed: {e:#}");
                Vec::new()
            }
            Err(e) => {
                tracing::warn!("display enumeration panicked: {e}");
                Vec::new()
            }
        };
        PermissionStatus {
            accessibility: input::accessibility_granted(),
            screen_recording: screen::screen_recording_granted(),
            displays: displays
                .into_iter()
                .map(|d| DisplayInfo {
                    index: d.index,
                    name: d.name,
                    main: d.main,
                    width: d.width,
                    height: d.height,
                    scale: d.scale,
                })
                .collect(),
            note: if cfg!(target_os = "macos") {
                "Grant in System Settings › Privacy & Security to the app that launched theuth (your terminal, or theuth.app). \
                 Screen Recording takes effect after theuth restarts."
                    .to_owned()
            } else {
                String::new()
            },
        }
    }
}

impl Message<ScreenContext> for Computer {
    type Reply = Result<ScreenContextReply, String>;

    /// Capture, stamp, read and write off the actor thread (96 §6.4).
    async fn handle(
        &mut self,
        m: ScreenContext,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let ctx = self.ctx.clone();
        let data_dir = self.data_dir.clone();
        match tokio::task::spawn_blocking(move || {
            context::compose(&m.0, &ctx.cfg.screen_context, &data_dir)
        })
        .await
        {
            Ok(r) => r,
            Err(e) => Err(format!("screen_context panicked: {e}")),
        }
    }
}

impl Message<GetWindowHub> for Computer {
    type Reply = WindowHubHandle;

    async fn handle(
        &mut self,
        _: GetWindowHub,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        WindowHubHandle(Arc::clone(&self.ctx.window_hub))
    }
}

impl Message<CloseTree> for Computer {
    type Reply = CloseAck;

    /// A closing tree (51 §4.5): forget its last-screenshot frames and retire
    /// its a11y workers (161 §3.1). Its PNGs sit under the tree's resources
    /// root, which the lifecycle removes.
    async fn handle(&mut self, m: CloseTree, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.ctx.forget(&m.subtree);
        CloseAck::ok("computer")
    }
}

/// Declare computer wire contracts before starting producers, even when disabled (240 §3.1).
pub async fn declare_wire(rt: &Runtime) -> anyhow::Result<()> {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<show_window::ComputerWindowEvent>()
        .await?;
    rt.register_wire_event::<show_window::DesktopViewingEvent>()
        .await?;
    Ok(())
}

/// The plugin (27 §3.1): reads `computer`, spawns [`Computer`] as
/// [`COMPUTER_ACTOR`], registers the tools and the prompt block once the
/// registry is up.
pub struct ComputerPlugin;

#[async_trait::async_trait]
impl runtime::Plugin for ComputerPlugin {
    fn name(&self) -> &'static str {
        "computer"
    }

    async fn declare_wire(&mut self, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        declare_wire(rt).await?;
        let cfg: ComputerConfig = rt.section("computer").unwrap_or_else(|e| {
            tracing::debug!("no [computer] config section, using defaults: {e}");
            ComputerConfig::default()
        });
        if !cfg.enabled {
            tracing::info!("computer disabled by config");
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        per_monitor_v2_dpi();
        // 161 §3.2: reclaim the namespaces the previous run of this engine left
        // behind, before any worker can exist.
        let a11y = a11y::A11y::new(&rt.data_dir);
        let a11y = tokio::task::spawn_blocking(move || {
            a11y.sweep();
            a11y
        })
        .await?;
        let origins = browser::OwnOrigins::from_config(rt);
        let window_hub = WindowHub::new(rt.clone(), &cfg, origins.clone());
        // 240 §2.3: sweep any orphaned window frames left in window-pane-restore.json.
        window_hub.startup_restore_sweep().await;
        // 240 §2.1, §3.7: expose WindowBridge for Link Noise Mode 4 without cyclic crate deps.
        rt.extension(winstream::WindowBridgeSlot::default)
            .set(window_hub.clone());

        let shutdown_rt = rt.clone();
        let shutdown_hub = Arc::clone(&window_hub);
        tokio::spawn(async move {
            shutdown_rt.shutdown.cancelled().await;
            shutdown_rt
                .extension(winstream::WindowBridgeSlot::default)
                .clear();
            shutdown_hub.shutdown().await;
        });

        let ctx = Arc::new(tools::Ctx {
            cfg,
            input: input::spawn(),
            frames: Mutex::new(HashMap::new()),
            a11y,
            clipboard: clipboard::Clipboard::default(),
            origins,
            window_hub,
        });
        let actor = Computer::spawn(Computer {
            ctx: ctx.clone(),
            data_dir: rt.data_dir.clone(),
        });
        actor.register(COMPUTER_ACTOR)?;

        let rt = rt.clone();
        tokio::spawn(async move {
            if let Some(reg) = rt.lookup_when::<ToolRegistry>(REGISTRY_ACTOR).await {
                let _ = reg
                    .ask(RegisterLifecycle {
                        owner: "computer",
                        opened: None,
                        close: actor.reply_recipient(),
                    })
                    .await;
                for tool in tools::all(ctx.clone()) {
                    let _ = reg.ask(RegisterTool(tool)).await;
                }
                let _ = reg
                    .ask(RegisterPrompt {
                        plugin: "computer",
                        text: format!("{}\n\n{}", tools::PROMPT, context::PROMPT),
                    })
                    .await;
            }
        });
        Ok(())
    }
}

/// Make the engine per-monitor-v2 DPI-aware on Windows (161 §2), before the
/// input thread, any xcap call, the UIA reader and agent-desktop's bootstrap.
/// 149 WE1 already treats the Windows pointer space as physical pixels (xcap's
/// DEVMODE geometry, `ax.rs`'s `WINDOWS_CAPTURE_RATIO = 1.0`, the companion's
/// PerMonitorV2 manifest); this makes enigo, xcap, `ax.rs` and agent-desktop
/// agree on them, and agent-desktop's own bootstrap then finds awareness set
/// and flips nothing mid-session. At 100 % scaling it changes nothing.
#[cfg(target_os = "windows")]
fn per_monitor_v2_dpi() {
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    // SAFETY: passes a predefined awareness context and touches no memory of ours.
    match unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } {
        Ok(()) => tracing::debug!("computer: process DPI awareness set to per-monitor-v2"),
        Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
            tracing::debug!(error = %e, "computer: process DPI awareness was already set");
        }
        Err(e) => tracing::warn!(error = %e, "computer: per-monitor-v2 DPI awareness not set"),
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    #[test]
    fn computer_config_defaults_and_window_fields_parse() {
        let def = ComputerConfig::default();
        assert!(def.enabled);
        assert_eq!(def.remote_windows, RemoteWindowPolicy::Allow);
        assert!(def.window_hevc);
        assert_eq!(def.windows_vdd, WindowsVddMode::Auto);
        assert_eq!(def.linux_portal_tokens, None);

        use figment::providers::{Format as _, Yaml};
        let cfg: ComputerConfig = figment::Figment::new()
            .merge(Yaml::string(
                r#"
computer:
  remote_windows: view_only
  window_hevc: false
  windows_vdd: "off"
  linux_portal_tokens: /tmp/custom-portal-tokens.json
"#,
            ))
            .extract_inner("computer")
            .unwrap();
        assert_eq!(cfg.remote_windows, RemoteWindowPolicy::ViewOnly);
        assert!(!cfg.window_hevc);
        assert_eq!(cfg.windows_vdd, WindowsVddMode::Off);
        assert_eq!(
            cfg.linux_portal_tokens,
            Some(PathBuf::from("/tmp/custom-portal-tokens.json"))
        );

        let off_cfg: ComputerConfig = figment::Figment::new()
            .merge(Yaml::string("computer:\n  remote_windows: \"off\"\n"))
            .extract_inner("computer")
            .unwrap();
        assert_eq!(off_cfg.remote_windows, RemoteWindowPolicy::Off);
    }
}
