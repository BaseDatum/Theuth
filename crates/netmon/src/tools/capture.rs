//! `net_capture` (lane `live`): live packet capture through `theuth-netcapd` or existing BPF/`CAP_NET_RAW`
//! access, and asking the desktop app to install or remove the helper.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::NetmonCtx;
use crate::capture::{
    CaptureStartReq, DEFAULT_RING_FILE_BYTES, DEFAULT_RING_FILES, DEFAULT_SNAPLEN,
};
use crate::cards::{self, Tone};
use crate::types::{HelperState, PidAttribution, SourceReport};

const ENABLE_HINT: &str = "Settings → Network → Enable packet capture (one admin prompt), or ask for `net_capture action=install_helper`";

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

fn helper_label(state: HelperState) -> &'static str {
    match state {
        HelperState::NotInstalled => "not_installed",
        HelperState::RequiresApproval => "requires_approval",
        HelperState::Enabled => "enabled",
        HelperState::Running => "running",
        HelperState::Outdated => "outdated",
    }
}

fn pid_label(mode: PidAttribution) -> &'static str {
    match mode {
        PidAttribution::PerPacket => "per_packet",
        PidAttribution::PerFlow => "per_flow",
        PidAttribution::SocketJoin => "socket_join",
        PidAttribution::None => "none",
    }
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

    async fn call(&self, a: NetCaptureArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || {
            let ctx = self.ctx.clone();
            match a.action {
                CaptureAction::Start => {
                    let duration_ms = match a.duration.as_deref() {
                        Some(d) => Some(super::window_ms(d)? as u64),
                        None => None,
                    };
                    let ring_files = a
                        .ring
                        .map(|r| r.files.max(1))
                        .unwrap_or(DEFAULT_RING_FILES);
                    let ring_file_bytes = a
                        .ring
                        .map(|r| r.size.max(1))
                        .unwrap_or(DEFAULT_RING_FILE_BYTES);
                    let req = CaptureStartReq {
                        iface: a.iface,
                        bpf: a.filter,
                        duration_ms,
                        max_bytes: a.max_bytes,
                        ring_files,
                        ring_file_bytes,
                        snaplen: a.snaplen.unwrap_or(DEFAULT_SNAPLEN),
                        want_pid: a.want_pid.unwrap_or(true),
                        name: a.name,
                        session_id: cx.session.to_string(),
                        artifacts_root: cx.resources.dir("artifacts"),
                    };
                    let outcome = tokio::task::spawn_blocking(move || {
                        let res = ctx.capture.start(req);
                        let helper = if res.is_err() {
                            Some(ctx.capture.probe_helper())
                        } else {
                            None
                        };
                        (res, helper)
                    })
                    .await?;
                    match outcome {
                        (Ok(info), _) => {
                            let mut blind_spots = Vec::new();
                            match info.pid_attribution {
                                PidAttribution::SocketJoin => blind_spots.push(
                                    "per-packet process IDs need theuth-netcapd; falling back to socket-table join"
                                        .to_owned(),
                                ),
                                PidAttribution::None => blind_spots.push(
                                    "process attribution is unavailable on this capture backend"
                                        .to_owned(),
                                ),
                                PidAttribution::PerPacket | PidAttribution::PerFlow => {}
                            }
                            let report = SourceReport {
                                sources: vec![format!("capture:{}", info.backend)],
                                blind_spots,
                            };
                            let card = cards::card(
                                "Packet capture started",
                                vec![cards::metric_grid(&[
                                    ("Capture ID", info.capture_id.to_string()),
                                    ("Backend", info.backend.clone()),
                                    ("Interface", info.iface.clone()),
                                    (
                                        "PID attribution",
                                        pid_label(info.pid_attribution).to_owned(),
                                    ),
                                    ("Snaplen", info.snaplen.to_string()),
                                ])],
                            );
                            let content = format!(
                                "Started capture {} on {} via {} (pid_attribution={}, snaplen={}).",
                                info.capture_id,
                                info.iface,
                                info.backend,
                                pid_label(info.pid_attribution),
                                info.snaplen
                            );
                            Ok(super::output(
                                content,
                                json!({
                                    "action": "start",
                                    "capture_id": info.capture_id,
                                    "backend": info.backend,
                                    "iface": info.iface,
                                    "pid_attribution": info.pid_attribution,
                                    "snaplen": info.snaplen,
                                    "started_at": info.started_at,
                                }),
                                Some(card),
                                &report,
                            ))
                        }
                        (Err(err), helper) => {
                            if err == "packet capture is not available on this machine" {
                                let helper_state = helper.unwrap_or(HelperState::NotInstalled);
                                Ok(super::unavailable(
                                    "packet capture is not available on this machine",
                                    Some(ENABLE_HINT),
                                    json!({"action": "start", "helper": helper_state}),
                                ))
                            } else {
                                Ok(super::unavailable(
                                    &err,
                                    None,
                                    json!({"action": "start"}),
                                ))
                            }
                        }
                    }
                }
                CaptureAction::Stop => {
                    let capture_id = a.capture_id;
                    let res =
                        tokio::task::spawn_blocking(move || ctx.capture.stop(capture_id)).await?;
                    match res {
                        Ok(info) => {
                            let report = SourceReport {
                                sources: vec![format!("capture:{}", info.backend)],
                                blind_spots: Vec::new(),
                            };
                            let mut metrics = vec![
                                ("Capture ID", info.capture_id.to_string()),
                                ("Interface", info.iface.clone()),
                                ("Packets", info.packets.to_string()),
                                ("Bytes", platform::fmt::bytes(info.bytes)),
                                ("Drops", info.drops.to_string()),
                                ("Duration", format!("{} ms", info.duration_ms)),
                            ];
                            if let Some(id) = &info.artifact_id {
                                metrics.push(("Artifact", id.clone()));
                            }
                            let card = cards::card(
                                "Packet capture stopped",
                                vec![cards::metric_grid(&metrics)],
                            );
                            let mut content = format!(
                                "Stopped capture {} on {} ({} packets, {}, {} drops, {} ms).",
                                info.capture_id,
                                info.iface,
                                info.packets,
                                platform::fmt::bytes(info.bytes),
                                info.drops,
                                info.duration_ms
                            );
                            if let (Some(id), Some(path)) = (&info.artifact_id, &info.artifact_path)
                            {
                                content.push_str(&format!(
                                    " Saved pcapng artifact {id} at {path} ({}).",
                                    platform::fmt::bytes(info.artifact_bytes)
                                ));
                            }
                            Ok(super::output(
                                content,
                                json!({
                                    "action": "stop",
                                    "capture_id": info.capture_id,
                                    "backend": info.backend,
                                    "iface": info.iface,
                                    "packets": info.packets,
                                    "bytes": info.bytes,
                                    "drops": info.drops,
                                    "duration_ms": info.duration_ms,
                                    "artifact_id": info.artifact_id,
                                    "artifact_path": info.artifact_path,
                                    "artifact_bytes": info.artifact_bytes,
                                }),
                                Some(card),
                                &report,
                            ))
                        }
                        Err(err) => {
                            let reason = if err.contains("multiple captures") {
                                err.as_str()
                            } else {
                                "no running capture matches capture_id"
                            };
                            Ok(super::unavailable(
                                reason,
                                Some("call `net_capture action=status` to see active captures"),
                                json!({"action": "stop"}),
                            ))
                        }
                    }
                }
                CaptureAction::Status => {
                    let (helper, existing, captures) = tokio::task::spawn_blocking(move || {
                        (
                            ctx.capture.probe_helper(),
                            ctx.capture.existing_access_available(),
                            ctx.capture.status(),
                        )
                    })
                    .await?;
                    let mut blind_spots = Vec::new();
                    if helper == HelperState::NotInstalled && existing.is_none() {
                        blind_spots.push(
                            "neither theuth-netcapd nor existing capture access is available"
                                .to_owned(),
                        );
                    }
                    let report = SourceReport {
                        sources: vec!["helper_probe".to_owned()],
                        blind_spots,
                    };
                    let mut parts = vec![cards::metric_grid(&[
                        ("Helper", helper_label(helper).to_owned()),
                        (
                            "Existing access",
                            existing.unwrap_or("none").to_owned(),
                        ),
                        ("Active captures", captures.len().to_string()),
                    ])];
                    if !captures.is_empty() {
                        parts.push(cards::table(
                            &["ID", "Interface", "Backend", "Packets", "Bytes", "Drops"],
                            captures.iter().map(|c| {
                                vec![
                                    c.capture_id.to_string(),
                                    c.iface.clone(),
                                    c.backend.clone(),
                                    c.packets.to_string(),
                                    platform::fmt::bytes(c.bytes),
                                    c.drops.to_string(),
                                ]
                            }),
                        ));
                    }
                    let card = cards::card("Packet capture status", parts);
                    let content = format!(
                        "Capture helper: {}; existing access: {}; active captures: {}.",
                        helper_label(helper),
                        existing.unwrap_or("none"),
                        captures.len()
                    );
                    Ok(super::output(
                        content,
                        json!({
                            "action": "status",
                            "helper": helper,
                            "existing_access": existing,
                            "captures": captures,
                        }),
                        Some(card),
                        &report,
                    ))
                }
                CaptureAction::List => {
                    let outcome = tokio::task::spawn_blocking(move || {
                        let res = ctx.capture.list_ifaces();
                        let helper = if res.is_err() {
                            Some(ctx.capture.probe_helper())
                        } else {
                            None
                        };
                        (res, helper)
                    })
                    .await?;
                    match outcome {
                        (Ok((backend, interfaces)), _) => {
                            let report = SourceReport {
                                sources: vec![format!("capture:{backend}")],
                                blind_spots: Vec::new(),
                            };
                            let card = cards::card(
                                "Capture interfaces",
                                vec![cards::table(
                                    &["Interface", "Status", "Addresses", "Description"],
                                    interfaces.iter().map(|i| {
                                        vec![
                                            i.name.clone(),
                                            if i.up { "up" } else { "down" }.to_owned(),
                                            i.addrs.join(", "),
                                            i.description.clone().unwrap_or_default(),
                                        ]
                                    }),
                                )],
                            );
                            let content = format!(
                                "Found {} capture interfaces via {backend}.",
                                interfaces.len()
                            );
                            Ok(super::output(
                                content,
                                json!({
                                    "action": "list",
                                    "backend": backend,
                                    "interfaces": interfaces,
                                }),
                                Some(card),
                                &report,
                            ))
                        }
                        (Err(_), helper) => {
                            let helper_state = helper.unwrap_or(HelperState::NotInstalled);
                            Ok(super::unavailable(
                                "cannot list capture interfaces without capture access",
                                Some(ENABLE_HINT),
                                json!({"action": "list", "helper": helper_state}),
                            ))
                        }
                    }
                }
                CaptureAction::InstallHelper => {
                    let (wish_path, helper) = tokio::task::spawn_blocking(move || {
                        let path = ctx.capture.write_helper_wish("enabled")?;
                        let helper = ctx.capture.probe_helper();
                        Ok::<_, anyhow::Error>((path, helper))
                    })
                    .await??;
                    let path_str = wish_path.display().to_string();
                    let report = SourceReport {
                        sources: vec!["helper_probe".to_owned()],
                        blind_spots: Vec::new(),
                    };
                    let card = cards::card(
                        "Enable packet capture",
                        vec![cards::alert(
                            Tone::Info,
                            "Enable packet capture",
                            "Open Settings → Network → This machine and click Enable packet capture (one admin prompt). On macOS, approve theuth in System Settings → Login Items.",
                        )],
                    );
                    let content = format!(
                        "Recorded helper enable request at {path_str}. Open Settings → Network → This machine (/settings/machine) and click Enable packet capture."
                    );
                    Ok(super::output(
                        content,
                        json!({
                            "action": "install_helper",
                            "helper": helper,
                            "action_required": "open_settings_network",
                            "settings_route": "/settings/machine",
                            "wish_path": path_str,
                        }),
                        Some(card),
                        &report,
                    ))
                }
                CaptureAction::UninstallHelper => {
                    let (wish_path, helper) = tokio::task::spawn_blocking(move || {
                        let path = ctx.capture.write_helper_wish("disabled")?;
                        let helper = ctx.capture.probe_helper();
                        Ok::<_, anyhow::Error>((path, helper))
                    })
                    .await??;
                    let path_str = wish_path.display().to_string();
                    let report = SourceReport {
                        sources: vec!["helper_probe".to_owned()],
                        blind_spots: Vec::new(),
                    };
                    let card = cards::card(
                        "Remove capture helper",
                        vec![cards::alert(
                            Tone::Warning,
                            "Remove capture helper",
                            "Open Settings → Network → This machine and click Remove helper.",
                        )],
                    );
                    let content = format!(
                        "Recorded helper removal request at {path_str}. Open Settings → Network → This machine (/settings/machine) and click Remove helper."
                    );
                    Ok(super::output(
                        content,
                        json!({
                            "action": "uninstall_helper",
                            "helper": helper,
                            "action_required": "open_settings_network",
                            "settings_route": "/settings/machine",
                            "wish_path": path_str,
                        }),
                        Some(card),
                        &report,
                    ))
                }
            }
        })
        .await
    }
}
