//! `net_watch` (lane `watch`): watch rules for the net_watch.py routine sensor.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::NetmonCtx;
use crate::cards::{self, Tone};
use crate::types::{Severity, SourceReport, WatchKind};

/// `net_watch` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetWatchArgs {
    /// What to do.
    pub action: WatchAction,
    /// The rule to arm.
    #[serde(default)]
    pub rule: Option<crate::types::WatchRule>,
    /// Rule name (disarm, events of one rule).
    #[serde(default)]
    pub name: Option<String>,
    /// Draft a routine for the armed rule (default true).
    #[serde(default)]
    pub draft_routine: Option<bool>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// `net_watch.action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatchAction {
    /// Add or replace a rule.
    Arm,
    /// Show every rule.
    #[default]
    List,
    /// Remove a rule.
    Disarm,
    /// Recent events.
    Events,
}

/// The `net_watch` tool.
pub struct NetWatchTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetWatchTool {
    const NAME: &'static str = "net_watch";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetWatchArgs;

    fn description(&self) -> String {
        format!(
            "Watch the network for you: `arm` a rule (new destination, new process online, threshold, list hit, DNS \
             finding, favourite, country, ASN), `list` rules, `disarm` one by name, or read recent `events`. \
             Arming drafts a routine (`when: net_watch.py rule=<name>`) unless `draft_routine` is false; \
             alerts reach the user only through that routine's delivery.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetWatchArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || {
            let report = SourceReport {
                sources: vec!["watch_rules".into()],
                blind_spots: Vec::new(),
            };
            match a.action {
                WatchAction::Arm => {
                    let Some(rule) = a.rule.clone() else {
                        return Ok(ToolOutput::err("net_watch arm: `rule` is required"));
                    };
                    let file = match self.ctx.watch.arm(rule.clone()) {
                        Ok(f) => f,
                        Err(e) => return Ok(ToolOutput::err(format!("net_watch arm: {e:#}"))),
                    };
                    let min_sev = severity_str(rule.min_severity);
                    let routine_draft: Option<Value> = if a.draft_routine.unwrap_or(true) {
                        Some(json!({
                            "name": format!("net-watch-{}", rule.name),
                            "when": format!("net_watch.py rule={} min_severity={}", rule.name, min_sev),
                            "every": "15s",
                            "fire": "on_change",
                            "prompt": format!(
                                "Network watch rule `{}` fired. Inspect the evidence with net_connections, net_dns, and net_lookup, summarise what happened, and tell me if it matters.",
                                rule.name
                            ),
                        }))
                    } else {
                        None
                    };

                    let mut parts = vec![
                        cards::alert(
                            Tone::Success,
                            &format!("Armed watch rule `{}`", rule.name),
                            &format!(
                                "Kind: {}, min severity: {}, learning window: {}d.",
                                kind_str(rule.kind),
                                min_sev,
                                rule.learning_days
                            ),
                        ),
                        cards::metric_grid(&[
                            ("Rule", rule.name.clone()),
                            ("Kind", kind_str(rule.kind).into()),
                            ("Min severity", min_sev.into()),
                            ("Armed rules", file.rules.len().to_string()),
                        ]),
                    ];
                    if let Some(d) = &routine_draft {
                        parts.push(cards::alert(
                            Tone::Info,
                            "Routine draft ready",
                            &format!(
                                "Routine `{}` (`when: {}`, every 15s) delivers alerts when this rule fires.",
                                d["name"].as_str().unwrap_or_default(),
                                d["when"].as_str().unwrap_or_default(),
                            ),
                        ));
                    }
                    let card = cards::card("Network watch rule armed", parts);
                    let text = match &routine_draft {
                        Some(d) => format!(
                            "Armed watch rule `{}` ({}, min_severity={}). {} rule(s) armed in {}. Drafted routine `{}` (`when: {}`).",
                            rule.name,
                            kind_str(rule.kind),
                            min_sev,
                            file.rules.len(),
                            self.ctx.watch.path().display(),
                            d["name"].as_str().unwrap_or_default(),
                            d["when"].as_str().unwrap_or_default(),
                        ),
                        None => format!(
                            "Armed watch rule `{}` ({}, min_severity={}). {} rule(s) armed in {}.",
                            rule.name,
                            kind_str(rule.kind),
                            min_sev,
                            file.rules.len(),
                            self.ctx.watch.path().display(),
                        ),
                    };
                    Ok(super::output(
                        text,
                        json!({
                            "action": "arm",
                            "rule": rule,
                            "rules_count": file.rules.len(),
                            "watch_file": self.ctx.watch.path().display().to_string(),
                            "routine_draft": routine_draft,
                        }),
                        Some(card),
                        &report,
                    ))
                }
                WatchAction::List => {
                    let file = self.ctx.watch.load()?;
                    let rows = file.rules.iter().map(|r| {
                        vec![
                            r.name.clone(),
                            kind_str(r.kind).into(),
                            severity_str(r.min_severity).into(),
                            r.learning_days.to_string(),
                            r.muted_until
                                .map(format_ts_ms)
                                .unwrap_or_else(|| "no".into()),
                        ]
                    });
                    let card = cards::card(
                        "Network watch rules",
                        vec![
                            cards::metric_grid(&[
                                ("Armed rules", file.rules.len().to_string()),
                                ("Stored events", file.events.len().to_string()),
                            ]),
                            cards::table(
                                &["name", "kind", "min_severity", "learning_days", "muted"],
                                rows,
                            ),
                        ],
                    );
                    let text = if file.rules.is_empty() {
                        format!(
                            "No watch rules armed ({} stored event(s)).",
                            file.events.len()
                        )
                    } else {
                        let names: Vec<String> = file
                            .rules
                            .iter()
                            .map(|r| format!("{} ({})", r.name, kind_str(r.kind)))
                            .collect();
                        format!(
                            "{} watch rule(s) armed: {}; {} stored event(s).",
                            file.rules.len(),
                            names.join(", "),
                            file.events.len()
                        )
                    };
                    Ok(super::output(
                        text,
                        json!({
                            "action": "list",
                            "rules": file.rules,
                            "events_count": file.events.len(),
                        }),
                        Some(card),
                        &report,
                    ))
                }
                WatchAction::Disarm => {
                    let Some(name) = a.name.clone() else {
                        return Ok(ToolOutput::err("net_watch disarm: `name` is required"));
                    };
                    let (removed, file) = self.ctx.watch.disarm(&name)?;
                    let msg = if removed {
                        format!(
                            "Disarmed watch rule `{name}`. {} rule(s) remain armed.",
                            file.rules.len()
                        )
                    } else {
                        format!(
                            "Watch rule `{name}` was not armed. {} rule(s) armed.",
                            file.rules.len()
                        )
                    };
                    let card = cards::card(
                        "Network watch rule disarmed",
                        vec![cards::alert(
                            if removed { Tone::Success } else { Tone::Info },
                            if removed {
                                "Rule disarmed"
                            } else {
                                "Rule not found"
                            },
                            &msg,
                        )],
                    );
                    Ok(super::output(
                        msg,
                        json!({
                            "action": "disarm",
                            "name": name,
                            "removed": removed,
                            "rules_count": file.rules.len(),
                        }),
                        Some(card),
                        &report,
                    ))
                }
                WatchAction::Events => {
                    let events = self.ctx.watch.events(a.name.as_deref(), 200)?;
                    let items: Vec<(String, String, Option<String>)> = events
                        .iter()
                        .map(|e| {
                            let mut detail = vec![
                                format!("rule={}", e.rule),
                                format!("severity={}", severity_str(e.severity)),
                            ];
                            if let Some(p) = &e.process {
                                detail.push(format!("process={p}"));
                            }
                            if let Some(h) = &e.host {
                                detail.push(format!("host={h}"));
                            }
                            if let Some(c) = &e.country {
                                detail.push(format!("country={c}"));
                            }
                            (
                                format_ts_ms(e.ts),
                                e.title.clone(),
                                Some(detail.join(" · ")),
                            )
                        })
                        .collect();
                    let mut parts = vec![cards::metric_grid(&[
                        ("Events", events.len().to_string()),
                        (
                            "Filter",
                            a.name.clone().unwrap_or_else(|| "*".into()),
                        ),
                    ])];
                    if items.is_empty() {
                        parts.push(cards::alert(
                            Tone::Info,
                            "No watch events",
                            "No matching watch events recorded yet.",
                        ));
                    } else {
                        parts.push(cards::timeline("Watch events", &items));
                    }
                    let card = cards::card("Network watch events", parts);
                    let text = if events.is_empty() {
                        match &a.name {
                            Some(n) => format!("No watch events recorded for rule `{n}`."),
                            None => "No watch events recorded.".into(),
                        }
                    } else {
                        let summary: Vec<String> = events
                            .iter()
                            .take(10)
                            .map(|e| {
                                format!(
                                    "[{}] {} ({}): {}",
                                    severity_str(e.severity),
                                    e.rule,
                                    kind_str(e.kind),
                                    e.title
                                )
                            })
                            .collect();
                        format!("{} watch event(s):\n{}", events.len(), summary.join("\n"))
                    };
                    Ok(super::output(
                        text,
                        json!({
                            "action": "events",
                            "rule": a.name,
                            "events": events,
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

fn severity_str(s: Severity) -> &'static str {
    match s {
        Severity::Info => "info",
        Severity::Low => "low",
        Severity::Medium => "medium",
        Severity::High => "high",
    }
}

fn kind_str(k: WatchKind) -> &'static str {
    match k {
        WatchKind::NewDestination => "new_destination",
        WatchKind::NewProcessOnline => "new_process_online",
        WatchKind::Threshold => "threshold",
        WatchKind::ListHit => "list_hit",
        WatchKind::DnsFinding => "dns_finding",
        WatchKind::Favourite => "favourite",
        WatchKind::Country => "country",
        WatchKind::Asn => "asn",
    }
}

fn format_ts_ms(ts: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ts)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%SZ").to_string())
        .unwrap_or_else(|| ts.to_string())
}
