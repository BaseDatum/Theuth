//! Agent-facing webhook tools (design doc 231 §4):
//! `event_endpoint_create`, `event_endpoint_list`, `event_log`, `event_dry_run`, `event_replay`.
//!
//! Agents can never approve endpoints or reveal secrets; those operations require an owner
//! `HumanPress` over owner RPC.

use std::sync::Arc;

use kameo::actor::ActorRef;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{RegisterPrompt, RegisterTool, Risk, Tool, ToolCx, ToolOutput, ToolRegistry};

use crate::endpoint::{HmacConfig, Scheme};
use crate::service::{CreateEndpointRequest, WebhookService};

/// Static prompt block registered with the tool registry.
pub const PROMPT: &str = "Webhook endpoints are YAML files in `~/.theuth/events/<name>.yaml` that \
receive signed HTTP webhooks at `https://events.<name>.<domain>/<id>` and dispatch matching \
`on: event` routines. Use `event_endpoint_create` to define one (creates its vault secret if \
absent and files an owner approval card — new or edited files stay inactive until the owner \
approves them in Settings › Sharing › Events), `event_endpoint_list` to inspect endpoints and \
counters, `event_log` to inspect received deliveries, `event_dry_run` to test which routines \
match an event and why not, and `event_replay` to re-run one routine against a stored event.";

/// Register the five `event_*` tools and the prompt block once the tool registry is available.
pub async fn register(rt: runtime::Runtime, service: Arc<WebhookService>) {
    let Some(reg) = rt.lookup_when::<ToolRegistry>(tools::REGISTRY_ACTOR).await else {
        return;
    };
    register_on(&reg, service).await;
}

/// Register the five `event_*` tools and prompt directly onto `reg`.
pub async fn register_on(reg: &ActorRef<ToolRegistry>, service: Arc<WebhookService>) {
    let _ = reg
        .ask(RegisterPrompt {
            plugin: "webhooks",
            text: PROMPT.to_owned(),
        })
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EventEndpointCreateTool {
            service: service.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EventEndpointListTool {
            service: service.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EventLogTool {
            service: service.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EventDryRunTool {
            service: service.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EventReplayTool { service })))
        .await;
}

fn out<T: Serialize>(text: impl Into<String>, reply: &T) -> ToolOutput {
    let mut o = ToolOutput::ok(text);
    o.structured = serde_json::to_value(reply).ok();
    o
}

/// Arguments for [`EventEndpointCreateTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EventEndpointCreateArgs {
    /// Endpoint name (`[a-z0-9][a-z0-9-]{0,31}`); stored as `<data_dir>/events/<name>.yaml`.
    pub name: String,
    /// Verification scheme: `github` | `stripe` | `slack` | `standard` | `hmac` | `bearer`.
    pub scheme: Scheme,
    /// Optional human-readable description.
    pub note: Option<String>,
    /// Optional vault secret name (`[A-Za-z0-9_.-]{1,64}`, dots not slashes). Defaults to `events.<name>`.
    pub secret: Option<String>,
    /// Generic HMAC configuration (`scheme: hmac` only).
    pub hmac: Option<HmacConfig>,
    /// Optional event type extractor (`header:<Name>` or `json:<dotted.path>`).
    pub type_from: Option<String>,
    /// Optional delivery id extractor (`header:<Name>` or `json:<dotted.path>`).
    pub id_from: Option<String>,
    /// Optional CIDR allowlist (e.g. `["192.30.252.0/22"]`).
    pub allow_ips: Option<Vec<String>>,
    /// Optional maximum body size (default `"1MiB"`, hard ceiling `"5MiB"`).
    pub max_body: Option<String>,
}

/// `event_endpoint_create`: write `<data_dir>/events/<name>.yaml`, create the vault secret if
/// absent, file the approval card, and return the endpoint URL + `"pending approval"`.
pub struct EventEndpointCreateTool {
    /// Shared webhook service.
    pub service: Arc<WebhookService>,
}

#[async_trait::async_trait]
impl Tool for EventEndpointCreateTool {
    const NAME: &'static str = "event_endpoint_create";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = EventEndpointCreateArgs;

    fn description(&self) -> String {
        "Create a new signed webhook endpoint file in `~/.theuth/events/<name>.yaml`. Generates a \
         random vault secret under `secret` (default `events.<name>`) if absent, files an owner \
         approval card, and returns the endpoint URL with status \"pending approval\" (the owner \
         must approve it in Settings › Sharing › Events before it accepts traffic)."
            .into()
    }

    async fn call(&self, a: EventEndpointCreateArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let req = CreateEndpointRequest {
            name: a.name,
            scheme: a.scheme,
            note: a.note,
            secret: a.secret,
            hmac: a.hmac,
            type_from: a.type_from,
            id_from: a.id_from,
            allow_ips: a.allow_ips,
            max_body: a.max_body,
        };
        match self.service.create_endpoint(req).await {
            Ok(res) => {
                let text = format!(
                    "created webhook endpoint {} · {} · secret {} · {}",
                    res.name, res.url, res.secret, res.status
                );
                Ok(out(text, &res))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

/// Empty argument struct for [`EventEndpointListTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct EventEndpointListArgs {}

/// `event_endpoint_list`: list configured webhook endpoints, approval state, URLs, and counters.
pub struct EventEndpointListTool {
    /// Shared webhook service.
    pub service: Arc<WebhookService>,
}

#[async_trait::async_trait]
impl Tool for EventEndpointListTool {
    const NAME: &'static str = "event_endpoint_list";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "list";
    type Args = EventEndpointListArgs;

    fn description(&self) -> String {
        "List all webhook endpoints with their URL, scheme, approval state, enabled flag, and \
         accepted/rejected counters (never returns secret values)."
            .into()
    }

    async fn call(&self, _a: EventEndpointListArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        match self.service.list_endpoints().await {
            Ok(list) => {
                let text = if list.is_empty() {
                    "no webhook endpoints configured".to_owned()
                } else {
                    list.iter()
                        .map(|e| {
                            format!(
                                "{} ({}, {:?}, enabled={}) · {} · accepted={} bytes={}",
                                e.name,
                                e.scheme,
                                e.approval,
                                e.enabled,
                                e.url,
                                e.counters.accepted,
                                e.counters.bytes
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                Ok(out(text, &list))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

/// Arguments for [`EventLogTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct EventLogArgs {
    /// Optional endpoint name filter.
    pub endpoint: Option<String>,
    /// Maximum rows to return (default 50, max 500).
    pub limit: Option<u32>,
}

/// `event_log`: list recent received webhook deliveries.
pub struct EventLogTool {
    /// Shared webhook service.
    pub service: Arc<WebhookService>,
}

#[async_trait::async_trait]
impl Tool for EventLogTool {
    const NAME: &'static str = "event_log";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "list";
    type Args = EventLogArgs;

    fn description(&self) -> String {
        "List recent received webhook events, newest first, optionally filtered by endpoint name. \
         Shows event id, endpoint, type, delivery id, timestamp, bytes, matched routines, and status."
            .into()
    }

    async fn call(&self, a: EventLogArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        match self
            .service
            .list_events(a.endpoint.as_deref(), a.limit)
            .await
        {
            Ok(events) => {
                let text = if events.is_empty() {
                    "no webhook events recorded".to_owned()
                } else {
                    events
                        .iter()
                        .map(|ev| {
                            format!(
                                "{} · {} · type={} · status={} · {}B · matched={}",
                                ev.id,
                                ev.endpoint,
                                ev.event_type,
                                ev.status,
                                ev.bytes,
                                ev.matched.len()
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                Ok(out(text, &events))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

/// Arguments for [`EventDryRunTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EventDryRunArgs {
    /// Stored event id (`"ev_<ulid>"`).
    pub event_id: String,
    /// Optional routine name to restrict evaluation to.
    pub routine: Option<String>,
}

/// `event_dry_run`: evaluate which `on: event` routines match a stored event and why not.
pub struct EventDryRunTool {
    /// Shared webhook service.
    pub service: Arc<WebhookService>,
}

#[async_trait::async_trait]
impl Tool for EventDryRunTool {
    const NAME: &'static str = "event_dry_run";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "list";
    type Args = EventDryRunArgs;

    fn description(&self) -> String {
        "Dry-run a stored webhook event against `on: event` routines (nothing fires). Reports \
         each routine's outcome (`would_fire`, `no_match`, etc.) and the first failing condition \
         when a routine does not match."
            .into()
    }

    async fn call(&self, a: EventDryRunArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        match self.service.dry_run(&a.event_id, a.routine).await {
            Ok(matches) => {
                let text = if matches.is_empty() {
                    format!("dry run {}: no candidate routines", a.event_id)
                } else {
                    matches
                        .iter()
                        .map(|m| match &m.reason {
                            Some(r) => format!("{}: {} ({r})", m.routine, m.outcome),
                            None => format!("{}: {}", m.routine, m.outcome),
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                Ok(out(text, &matches))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

/// Arguments for [`EventReplayTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EventReplayArgs {
    /// Stored event id (`"ev_<ulid>"`).
    pub event_id: String,
    /// Routine name to replay against.
    pub routine: String,
}

/// `event_replay`: replay a stored event against one named routine.
pub struct EventReplayTool {
    /// Shared webhook service.
    pub service: Arc<WebhookService>,
}

#[async_trait::async_trait]
impl Tool for EventReplayTool {
    const NAME: &'static str = "event_replay";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "list";
    type Args = EventReplayArgs;

    fn description(&self) -> String {
        "Replay a stored webhook event against one named `on: event` routine.".into()
    }

    async fn call(&self, a: EventReplayArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        match self.service.replay(&a.event_id, a.routine).await {
            Ok(matches) => {
                let text = if matches.is_empty() {
                    format!("replay {}: no matching routine", a.event_id)
                } else {
                    matches
                        .iter()
                        .map(|m| match &m.reason {
                            Some(r) => format!("{}: {} ({r})", m.routine, m.outcome),
                            None => format!("{}: {}", m.routine, m.outcome),
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                Ok(out(text, &matches))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}
