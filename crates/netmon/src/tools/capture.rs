//! `net_capture` (lane `live`): live packet capture through `theuth-netcapd` or existing BPF/`CAP_NET_RAW`
//! access, and asking the desktop app to install or remove the helper.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use super::NetmonCtx;

/// `net_capture` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetCaptureArgs {
    /// What to do.
    pub action: CaptureAction,
    /// Interface to capture on (default `auto`: the default-route interface).
    #[serde(default)]
    pub iface: Option<String>,
    /// BPF capture filter, e.g. `tcp port 443 or udp port 53`.
    #[serde(default)]
    pub filter: Option<String>,
    /// Stop after this long (`30s`, `5m`); default until stopped or `max_bytes`.
    #[serde(default)]
    pub duration: Option<String>,
    /// Stop after this many captured bytes.
    #[serde(default)]
    pub max_bytes: Option<u64>,
    /// Ring buffer: keep only the newest `files` files of `size` bytes each.
    #[serde(default)]
    pub ring: Option<Ring>,
    /// Bytes kept per packet (default 262144).
    #[serde(default)]
    pub snaplen: Option<u32>,
    /// Attribute packets to processes where the backend can (default true).
    #[serde(default)]
    pub want_pid: Option<bool>,
    /// Name for the capture and its saved pcapng artifact.
    #[serde(default)]
    pub name: Option<String>,
    /// Capture to stop or show (from `start` or `list`); default the only running one.
    #[serde(default)]
    pub capture_id: Option<u32>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// `net_capture.action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaptureAction {
    /// Start a capture.
    Start,
    /// Stop a capture; returns the pcapng artifact and counts.
    Stop,
    /// Running captures with packet, byte and drop counts.
    #[default]
    Status,
    /// Interfaces that can be captured on.
    List,
    /// Ask the desktop app to install the capture helper (one admin prompt; owner only).
    InstallHelper,
    /// Ask the desktop app to remove the capture helper (owner only).
    UninstallHelper,
}

impl CaptureAction {
    /// Installing or removing the privileged helper.
    pub fn is_helper_change(self) -> bool {
        matches!(self, Self::InstallHelper | Self::UninstallHelper)
    }
}

/// `net_capture.ring`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
pub struct Ring {
    /// Number of files.
    pub files: u32,
    /// Bytes per file.
    pub size: u64,
}

/// The `net_capture` tool.
pub struct NetCaptureTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetCaptureTool {
    const NAME: &'static str = "net_capture";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetCaptureArgs;
    const RISK_PER_CALL: bool = true;
    const HUMAN_ONLY_PER_CALL: bool = true;

    /// Installing or removing the privileged helper is destructive (251 A2 §3.6).
    fn risk_for(&self, _session: runtime::SessionId, a: &NetCaptureArgs) -> Risk {
        if a.action.is_helper_change() {
            Risk::Destructive
        } else {
            Self::RISK
        }
    }

    /// Only the owner, in person, approves a helper install or removal.
    fn human_only_for(&self, a: &NetCaptureArgs) -> bool {
        a.action.is_helper_change()
    }

    fn description(&self) -> String {
        format!(
            "Capture packets live: `start` (interface `auto`, BPF `filter`, `duration`, `max_bytes`, `ring`, \
             `snaplen`, `want_pid` for per-process attribution) returns a capture_id, the backend and how packets \
             are attributed to processes; `stop` returns the pcapng artifact (opens in file_* tools and net_flows) \
             with packet and drop counts; `status` and `list` (interfaces) read. Capture needs the theuth-netcapd \
             helper or existing capture access; `install_helper` / `uninstall_helper` ask the desktop app to run \
             the one-time admin step (owner approval).{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetCaptureArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || {
            Ok(super::not_implemented(Self::NAME))
        })
        .await
    }
}
