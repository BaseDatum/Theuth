//! `net_status` (lane `core`): what network monitoring can do on this machine.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::NetmonCtx;
use crate::actor::NetStatus;
use crate::cards;
use crate::enrich::EnrichStatus;
use crate::types::{HelperState, SourceReport};

/// `net_status` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetStatusArgs {
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// The `net_status` tool.
pub struct NetStatusTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetStatusTool {
    const NAME: &'static str = "net_status";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetStatusArgs;

    fn description(&self) -> String {
        format!(
            "What network monitoring can do on this machine and what is missing: each observation tier on this OS \
             (connections, per-process bandwidth, DNS, packet capture, per-packet process attribution) with \
             whether it is available, the source behind it and, when missing, the one-line fix; the capture helper \
             state (not_installed, requires_approval, enabled, running, outdated); whether the monitor is running \
             and since when history exists; geo database and threat list files with their ages; disk used under \
             netmon/. No arguments besides `engine`. Call it first when another net_* tool says something is \
             unavailable or a result looks thin.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetStatusArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || {
            let ctx = self.ctx.clone();
            let report = tokio::task::spawn_blocking(move || gather(&ctx)).await?;
            Ok(render(report))
        })
        .await
    }
}

/// One observation tier on this OS.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tier {
    /// `connections`, `process_bandwidth`, `dns`, `capture`, `process_per_packet`.
    pub tier: &'static str,
    /// Usable now.
    pub available: bool,
    /// Sources or mechanism behind it.
    pub via: String,
    /// What is not visible even when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<&'static str>,
    /// The one-line fix when it is missing or limited.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<&'static str>,
}

struct Report {
    status: NetStatus,
    tiers: Vec<Tier>,
    helper: HelperState,
    enrich: EnrichStatus,
    disk: u64,
    rows: Vec<(&'static str, u64)>,
    store: String,
}

#[cfg(target_os = "macos")]
const OS: &str = "macos";
#[cfg(target_os = "windows")]
const OS: &str = "windows";
#[cfg(target_os = "linux")]
const OS: &str = "linux";
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
const OS: &str = std::env::consts::OS;

const ENABLE_CAPTURE: &str = "Settings → Network → Enable packet capture (one admin prompt), or ask for `net_capture \
     action=install_helper`";

/// The capture helper's state from what is on disk.
// TODO(int): ask the capture lane's helper client (`hello`) to tell running/outdated/requires_approval.
fn helper_state() -> HelperState {
    let installed = if cfg!(target_os = "macos") {
        std::path::Path::new("/var/run/theuth-netcapd.sock").exists()
    } else if cfg!(target_os = "windows") {
        std::path::Path::new(r"\\.\pipe\theuth-netcapd").exists()
    } else if cfg!(target_os = "linux") {
        std::path::Path::new("/usr/local/libexec/theuth/theuth-netcapd").exists()
    } else {
        false
    };
    match (installed, cfg!(target_os = "windows")) {
        (false, _) => HelperState::NotInstalled,
        (true, true) => HelperState::Running,
        (true, false) => HelperState::Enabled,
    }
}

/// Whether this user can open a BPF device (ChmodBPF / `access_bpf`), i.e. capture without the helper.
fn bpf_access() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    match std::fs::File::open("/dev/bpf0") {
        Ok(_) => true,
        Err(e) => e.kind() != std::io::ErrorKind::PermissionDenied && e.raw_os_error() == Some(16),
    }
}

fn joined(v: &[String], none: &str) -> String {
    if v.is_empty() {
        none.to_owned()
    } else {
        v.join(", ")
    }
}

/// The tiers of this OS (251 Part B §3.6) given the registered sources.
fn tiers(st: &NetStatus, helper: HelperState) -> Vec<Tier> {
    let helper_up = matches!(helper, HelperState::Enabled | HelperState::Running);
    let pending = "no source on this build yet";
    let (conn_limits, bytes_fix, dns_limits, dns_fix, pp_fix): (_, _, _, _, &'static str) = match OS
    {
        "macos" => (
            Some(
                "only your own processes' sockets (root and other users' processes are invisible)",
            ),
            None,
            Some("names are hashed by the unified log unless private logging is enabled"),
            Some(
                "install a configuration profile enabling mDNSResponder private data logging (System Settings → \
                 Privacy & Security → Profiles), or enable packet capture to read DNS from the wire",
            ),
            "per-packet process ids come from pktap, which needs the root helper: enable packet capture",
        ),
        "windows" => (
            None,
            Some(
                "per-process bytes come from ETW Kernel-Network, which needs admin: enable packet capture to install the TheuthNetcap service",
            ),
            Some(
                "the DNS client cache needs admin; the DNS-Client Operational event log is the unelevated per-process \
                 source once it is enabled",
            ),
            Some(
                "enable the DNS-Client Operational log once from an admin prompt: `wevtutil sl \
                 Microsoft-Windows-DNS-Client/Operational /e:true` (or enable packet capture so the TheuthNetcap \
                 service streams DNS-Client ETW)",
            ),
            "per-flow process ids need the optional WinDivert add-on of the helper",
        ),
        _ => (
            Some("your own processes' sockets with pids; other users' sockets without pids"),
            Some(
                "exact per-process bytes need the helper's eBPF probes: enable packet capture (one pkexec prompt)",
            ),
            Some("resolvectl monitor needs root"),
            Some(
                "enable packet capture (one pkexec prompt) so the helper streams resolved's monitor",
            ),
            "per-packet process ids need the helper's eBPF probes: enable packet capture",
        ),
    };
    let npcap = cfg!(target_os = "windows")
        && std::path::Path::new(r"C:\Windows\System32\Npcap\wpcap.dll").exists();
    let bpf = bpf_access();
    let capture_via = if helper_up {
        "theuth-netcapd helper".to_owned()
    } else if bpf {
        "BPF access you already have (ChmodBPF / access_bpf)".to_owned()
    } else if npcap {
        "Npcap (already installed)".to_owned()
    } else {
        "the theuth-netcapd helper (not installed)".to_owned()
    };
    vec![
        Tier {
            tier: "connections",
            available: !st.socket_sources.is_empty(),
            via: joined(&st.socket_sources, pending),
            limits: conn_limits,
            fix: conn_limits.map(|_| ENABLE_CAPTURE),
        },
        Tier {
            tier: "process_bandwidth",
            available: !st.byte_sources.is_empty(),
            via: joined(&st.byte_sources, pending),
            limits: None,
            fix: bytes_fix,
        },
        Tier {
            tier: "dns",
            available: !st.dns_sources.is_empty(),
            via: joined(&st.dns_sources, pending),
            limits: dns_limits,
            fix: dns_fix,
        },
        Tier {
            tier: "capture",
            available: helper_up || bpf || npcap,
            via: capture_via,
            limits: None,
            fix: (!(helper_up || bpf || npcap)).then_some(ENABLE_CAPTURE),
        },
        Tier {
            tier: "process_per_packet",
            available: helper_up && OS != "windows",
            via: if helper_up {
                "theuth-netcapd helper".into()
            } else {
                "the helper (not installed)".into()
            },
            limits: None,
            fix: (!helper_up || OS == "windows").then_some(pp_fix),
        },
    ]
}

fn gather(ctx: &NetmonCtx) -> Report {
    let helper = helper_state();
    let mut status = match &ctx.handle {
        Some(h) => h.status(),
        None => NetStatus::of(&crate::observe::platform()),
    };
    let path = crate::store::db_path(&ctx.data_dir);
    let rows = match &ctx.handle {
        Some(h) => h
            .with_store(|s| s.counts().unwrap_or_default())
            .unwrap_or_default(),
        None if path.exists() => match crate::store::Store::open(&path) {
            Ok(s) => {
                status.history_since = crate::actor::history_since(&s);
                s.counts().unwrap_or_default()
            }
            Err(e) => {
                status.store_error = Some(format!("{e:#}"));
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    Report {
        tiers: tiers(&status, helper),
        status,
        helper,
        enrich: ctx.enrich.status(),
        disk: crate::store::disk_used(&ctx.data_dir),
        rows,
        store: path.display().to_string(),
    }
}

fn when(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| ms.to_string())
}

/// A unit enum's serde name (`dbip`, `country`).
fn label(v: impl Serialize) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn render(r: Report) -> ToolOutput {
    let b = platform::fmt::bytes;
    let st = &r.status;
    let helper = serde_json::to_value(r.helper)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let monitoring = if st.running {
        format!("running since {} ({} ticks)", when(st.started_at), st.ticks)
    } else {
        "not running in this process".to_owned()
    };
    let mut text =
        format!("Network monitoring on {OS}: monitor {monitoring}; capture helper {helper}.");
    match st.history_since {
        Some(h) => text.push_str(&format!(" History since {}.", when(h))),
        None => text.push_str(" No stored history yet."),
    }
    for t in &r.tiers {
        text.push_str(&format!(
            "\n- {}: {} via {}",
            t.tier,
            if t.available { "available" } else { "missing" },
            t.via
        ));
        if let Some(l) = t.limits {
            text.push_str(&format!("; limits: {l}"));
        }
        if let Some(f) = t.fix {
            text.push_str(&format!("; fix: {f}"));
        }
    }
    for e in &st.source_errors {
        text.push_str(&format!("\n- source error: {e}"));
    }
    if let Some(e) = &st.store_error {
        text.push_str(&format!("\n- store unavailable (memory only): {e}"));
    }
    let geo = &r.enrich.geo;
    let provider = label(geo.provider);
    if geo.databases.is_empty() {
        text.push_str(&format!("\nGeo/ASN ({provider}): no database yet"));
        text.push_str(match (geo.downloading, &geo.last_error) {
            (true, _) => " (downloading now).",
            (false, Some(_)) => " (the last download failed, see geo.last_error).",
            (false, None) => " (downloaded on first use, or `net_lists action=update list=geo`).",
        });
    } else {
        let dbs: Vec<String> = geo
            .databases
            .iter()
            .map(|d| {
                format!(
                    "{} {} ({}, built {})",
                    label(d.edition),
                    d.version,
                    b(d.size),
                    when(d.build_epoch as i64 * 1000)
                )
            })
            .collect();
        text.push_str(&format!("\nGeo/ASN ({provider}): {}.", dbs.join(", ")));
    }
    text.push_str(&format!(" {} ({}).", geo.attribution, geo.licence));
    let on: Vec<String> = r
        .enrich
        .lists
        .iter()
        .filter(|l| l.enabled)
        .map(|l| match (l.entries, l.fetched) {
            (Some(n), Some(t)) => format!("{} ({n} entries, {})", l.id, when(t)),
            (Some(n), None) => format!("{} ({n} entries)", l.id),
            _ => format!("{} (not downloaded yet)", l.id),
        })
        .collect();
    text.push_str(&format!(
        "\nThreat lists on: {}",
        if on.is_empty() {
            "none".to_owned()
        } else {
            on.join(", ")
        }
    ));
    if r.enrich.lists_updating {
        text.push_str(" (updating now)");
    }
    text.push('.');
    for l in r.enrich.lists.iter().filter(|l| l.enabled) {
        if let Some(e) = &l.error {
            text.push_str(&format!("\n- list {}: {e}", l.id));
        }
    }
    text.push_str(&format!("\nDisk used under netmon/: {}.", b(r.disk)));

    let mut parts = vec![
        cards::metric_grid(&[
            (
                "Monitor",
                if st.running {
                    "running".into()
                } else {
                    "stopped".into()
                },
            ),
            (
                "History since",
                st.history_since.map(when).unwrap_or_else(|| "—".into()),
            ),
            ("Capture helper", helper.clone()),
            ("Disk used", b(r.disk)),
        ]),
        cards::table(
            &["tier", "status", "via", "fix"],
            r.tiers.iter().map(|t| {
                vec![
                    t.tier.to_owned(),
                    if t.available {
                        "available".into()
                    } else {
                        "missing".into()
                    },
                    t.via.clone(),
                    t.fix.unwrap_or_default().to_owned(),
                ]
            }),
        ),
    ];
    let mut data: Vec<Vec<String>> = geo
        .databases
        .iter()
        .map(|d| {
            vec![
                format!("geo {}", label(d.edition)),
                d.file.clone(),
                d.version.clone(),
                b(d.size),
            ]
        })
        .collect();
    data.extend(r.enrich.lists.iter().filter(|l| l.enabled).map(|l| {
        vec![
            "list".to_owned(),
            l.id.clone(),
            l.fetched
                .map(when)
                .unwrap_or_else(|| "not downloaded".into()),
            l.entries
                .map(|n| format!("{n} entries"))
                .unwrap_or_default(),
        ]
    }));
    if !data.is_empty() {
        parts.push(cards::table(
            &["kind", "name", "version / updated", "size"],
            data,
        ));
    }
    parts.push(json!({"type": "Text", "props": {"text": format!("{} ({})", geo.attribution, geo.licence)}}));
    let card = cards::card("Network monitoring status", parts);
    let src = SourceReport {
        sources: st.sources.clone(),
        blind_spots: st.blind_spots.clone(),
    };
    super::output(
        text,
        json!({
            "os": OS,
            "monitor": st,
            "helper": r.helper,
            "tiers": r.tiers,
            "enrich": r.enrich,
            "disk_bytes": r.disk,
            "store": {"path": r.store, "rows": r.rows.iter().map(|(t, n)| json!({"table": t, "rows": n})).collect::<Vec<_>>()},
        }),
        Some(card),
        &src,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_follow_the_sources_and_name_fixes() {
        let st = NetStatus {
            socket_sources: vec!["socket_table".into()],
            byte_sources: vec![],
            dns_sources: vec!["mdns_log".into()],
            ..NetStatus::default()
        };
        let t = tiers(&st, HelperState::NotInstalled);
        let names: Vec<&str> = t.iter().map(|t| t.tier).collect();
        assert_eq!(
            names,
            [
                "connections",
                "process_bandwidth",
                "dns",
                "capture",
                "process_per_packet"
            ]
        );
        assert!(t[0].available && t[2].available && !t[1].available);
        assert_eq!(t[1].via, "no source on this build yet");
        assert!(
            t[4].fix.is_some(),
            "per-packet pids always say how to get them without a helper"
        );
        let t = tiers(&st, HelperState::Running);
        assert!(t[3].available && t[3].fix.is_none());
    }

    #[test]
    fn status_renders_and_validates() {
        let dir = tempfile::tempdir().unwrap();
        let enrich = Arc::new(crate::enrich::tests::fixture(&crate::netmon_dir(
            dir.path(),
        )));
        let ctx = NetmonCtx {
            enrich,
            ..NetmonCtx::offline(dir.path().to_path_buf())
        };
        let out = render(gather(&ctx));
        let v = out.structured.unwrap();
        assert_eq!(v["available"], true);
        assert!(v["helper"].is_string());
        assert_eq!(v["enrich"]["geo"]["databases"][0]["edition"], "country");
        assert_eq!(v["enrich"]["geo"]["licence"], "CC BY 4.0");
        assert!(v["disk_bytes"].as_u64().unwrap() > 0);
        assert!(out.content.contains("feodo (2 entries"), "{}", out.content);
        let card = v["card"].to_string();
        assert!(card.contains(cards::DBIP_ATTRIBUTION));
        surface::parse(&card).unwrap();
        assert!(
            out.content.contains("not running in this process"),
            "{}",
            out.content
        );
    }
}
