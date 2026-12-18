//! Agent-facing environment tools (design doc 232 §8, §13.5, §16.3, §24):
//! `env_list`, `env_get`, `env_put`, `env_test`, `env_draft`, `env_request`, `env_login`,
//! `env_inventory_put`, `env_search_access`, `env_request_access`.

use std::sync::Arc;

use kameo::actor::ActorRef;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{RegisterPrompt, RegisterTool, Risk, Tool, ToolCx, ToolOutput, ToolRegistry};

use crate::model::{
    AccessRequestItemInput, AccessRequestScope, AccessRequestStatus, EnvDraftReceipt, EnvListItem,
    EnvLoginReceipt, EnvRequestAccessReceipt, EnvRequestReceipt, EnvStatus, Environment,
    EnvironmentSummary, MachineInventory, Primitive, validate_environment_logins,
};
use crate::plugin::{EnvironmentsService, call_set_session_environments};

/// Static prompt block registered with the tool registry.
pub const PROMPT: &str = "Environments are named, toggleable access bundles stored in \
`~/.theuth/environments/<name>.yaml` (plain vars, `{{secret:...}}` refs, generated config files, \
filesystem path globs, network host rules, MCP server bindings, `login` sign-in flows, and \
approval/guard policy). \
Environment approval rules and credentials apply per call ONLY to calls that use that \
environment's resources (its MCP servers, granted paths, allowed hosts, env tools, or \
`shell`/`start`/`show_pty` calls that pass `env: [\"<name>\"]`). Commands that do not need an \
environment's credentials should omit `env`. \
Use `env_list` and `env_get` to inspect environments, `env_put` to write a draft (always lands as \
`status: draft`, never store raw secrets—use `{{secret:...}}` placeholders), `env_test` to run \
probe commands and `deny_path`/`deny_host` checks, `env_draft` to present draft environments to \
the user for one-click human approval, `env_request` to ask the user to activate one or more \
approved environments on the current session, `env_login` to post a human-only sign-in card \
when an environment's SSO/CLI session is expired (never run login commands yourself), and when a \
command fails for lack of access, use `env_search_access` (metadata only, never values) followed \
by `env_request_access` with a one-line reason so the user can grant access in one press.";

/// Register the seven `env_*` tools and prompt block once the tool registry is available.
pub async fn register(rt: runtime::Runtime, service: Arc<EnvironmentsService>) {
    let Some(reg) = rt.lookup_when::<ToolRegistry>(tools::REGISTRY_ACTOR).await else {
        return;
    };
    register_on(&reg, service).await;
}

/// Register the seven `env_*` tools and prompt directly onto `reg`.
pub async fn register_on(reg: &ActorRef<ToolRegistry>, service: Arc<EnvironmentsService>) {
    let _ = reg
        .ask(RegisterPrompt {
            plugin: "environments",
            text: PROMPT.to_owned(),
        })
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EnvListTool {
            service: service.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EnvGetTool {
            service: service.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EnvPutTool {
            service: service.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EnvTestTool {
            service: service.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EnvDraftTool {
            service: service.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EnvRequestTool {
            service: service.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EnvLoginTool {
            service: service.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EnvInventoryPutTool {
            service: service.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EnvSearchAccessTool {
            service: service.clone(),
        })))
        .await;
    let _ = reg
        .ask(RegisterTool(Arc::new(EnvRequestAccessTool { service })))
        .await;
}

fn ok_json<T: Serialize>(text: impl Into<String>, value: &T) -> ToolOutput {
    let mut o = ToolOutput::ok(text);
    o.structured = serde_json::to_value(value).ok();
    o
}

// ---------------------------------------------------------------------------
// 1. env_list (ReadOnly)
// ---------------------------------------------------------------------------

/// Arguments for [`EnvListTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct EnvListArgs {}

/// `env_list`: list all environments with summary metadata and `active_here`.
pub struct EnvListTool {
    /// Shared environments service.
    pub service: Arc<EnvironmentsService>,
}

#[async_trait::async_trait]
impl Tool for EnvListTool {
    const NAME: &'static str = "env_list";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "list";
    const CONSUMES_SECRETS: bool = false;
    type Args = EnvListArgs;

    fn description(&self) -> String {
        "List all environments with name, title, color, status, policy, check status, active \
         sessions, and whether each is active on the current session (`active_here`)."
            .into()
    }

    async fn call(&self, _a: EnvListArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        match self.service.list_summaries() {
            Ok(summaries) => {
                let session_requests = self
                    .service
                    .list_access_requests(Some(cx.session), false)
                    .unwrap_or_default();
                let items: Vec<EnvListItem> = summaries
                    .into_iter()
                    .map(|summary| {
                        let active_here = self.service.is_active_on(cx.session, &summary.name);
                        let recent_access_requests = session_requests
                            .iter()
                            .filter(|r| r.env == summary.name)
                            .take(5)
                            .cloned()
                            .collect();
                        EnvListItem {
                            summary,
                            active_here,
                            recent_access_requests,
                        }
                    })
                    .collect();
                let mut text = if items.is_empty() {
                    "no environments configured".to_owned()
                } else {
                    items
                        .iter()
                        .map(|item| {
                            let s = &item.summary;
                            let here = if item.active_here {
                                " [active here]"
                            } else {
                                ""
                            };
                            format!(
                                "{} ({}) · {:?} · rules={} guard={}{here}",
                                s.name,
                                s.title,
                                s.status,
                                s.rules.as_str(),
                                s.guard.as_str()
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                // §24.3: surface access request outcomes (especially denials + notes) in env_list.
                if !session_requests.is_empty() {
                    let req_lines: Vec<String> = session_requests
                        .iter()
                        .take(10)
                        .map(|r| {
                            let what = r
                                .items
                                .iter()
                                .map(|i| format!("{}:{}", i.kind, i.name))
                                .collect::<Vec<_>>()
                                .join(", ");
                            let note_suffix = r
                                .note
                                .as_deref()
                                .filter(|n| !n.trim().is_empty())
                                .map(|n| format!(" — {n}"))
                                .unwrap_or_default();
                            format!(
                                "  {} ({}) [{}]: {}{}",
                                r.id,
                                r.env,
                                r.status.as_str(),
                                what,
                                note_suffix
                            )
                        })
                        .collect();
                    text.push_str("\naccess requests (this session):\n");
                    text.push_str(&req_lines.join("\n"));
                }
                Ok(ok_json(text, &items))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

// ---------------------------------------------------------------------------
// 2. env_get (ReadOnly)
// ---------------------------------------------------------------------------

/// Arguments for [`EnvGetTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EnvGetArgs {
    /// Environment name (`^[a-z0-9][a-z0-9-]{0,47}$`).
    pub name: String,
}

/// `env_get`: return full environment definition (placeholders intact, never values) + checks.
pub struct EnvGetTool {
    /// Shared environments service.
    pub service: Arc<EnvironmentsService>,
}

#[async_trait::async_trait]
impl Tool for EnvGetTool {
    const NAME: &'static str = "env_get";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = EnvGetArgs;

    fn description(&self) -> String {
        "Read a full environment definition by name (secret placeholders intact, never secret \
         values) together with its last `env_test` checks."
            .into()
    }

    async fn call(&self, a: EnvGetArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        match self.service.get(&a.name) {
            Ok(env) => {
                let text = serde_json::to_string_pretty(&env)
                    .unwrap_or_else(|_| format!("{} ({})", env.name, env.title));
                Ok(ok_json(text, &env))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

// ---------------------------------------------------------------------------
// 3. env_put (Mutating)
// ---------------------------------------------------------------------------

/// Arguments for [`EnvPutTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EnvPutArgs {
    /// Full environment definition to write. Always stored with `status: "draft"`.
    pub env: Environment,
}

/// `env_put`: create or replace `<name>.yaml`, always writing `status: draft`.
pub struct EnvPutTool {
    /// Shared environments service.
    pub service: Arc<EnvironmentsService>,
}

#[async_trait::async_trait]
impl Tool for EnvPutTool {
    const NAME: &'static str = "env_put";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = EnvPutArgs;

    fn description(&self) -> String {
        "Create or replace `<data_dir>/environments/<name>.yaml`. Always writes `status: draft`; \
         validates names, host/path wildcards, and `{{secret:...}}` syntax (warns on suspected \
         raw secret literals). Only a human can approve a draft."
            .into()
    }

    async fn call(&self, mut a: EnvPutArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if self.service.is_session_guarded(cx.session) {
            return Ok(ToolOutput::err(
                "env_put is denied in a guarded session: ask the user or use env_request_access",
            ));
        }
        if let Err(msg) = validate_environment_logins(&a.env) {
            return Ok(ToolOutput::err(format!("invalid environment: {msg}")));
        }
        if a.env.created_by.trim().is_empty() {
            a.env.created_by = format!("agent:{}", cx.session);
        }
        match self.service.put(a.env).await {
            Ok((saved, warnings)) => {
                let mut text = format!(
                    "saved environment `{}` ({}) as draft ({} primitives)",
                    saved.name,
                    saved.title,
                    saved.primitives.len()
                );
                if !warnings.is_empty() {
                    text.push_str("\nwarnings:\n- ");
                    text.push_str(&warnings.join("\n- "));
                }
                Ok(ok_json(text, &saved))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

// ---------------------------------------------------------------------------
// 4. env_test (Mutating)
// ---------------------------------------------------------------------------

/// Arguments for [`EnvTestTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EnvTestArgs {
    /// Name of the `draft` or `approved` environment to test.
    pub name: String,
    /// Optional shell probe commands to execute against the materialized environment.
    #[serde(default)]
    pub commands: Option<Vec<String>>,
    /// Optional paths expected to be denied by `explain()`.
    #[serde(default)]
    pub deny_paths: Option<Vec<String>>,
    /// Optional hosts expected to be denied by `explain()`.
    #[serde(default)]
    pub deny_hosts: Option<Vec<String>>,
}

/// `env_test`: materialize into a temporary test dir, run probes, attach `checks` to YAML.
pub struct EnvTestTool {
    /// Shared environments service.
    pub service: Arc<EnvironmentsService>,
}

#[async_trait::async_trait]
impl Tool for EnvTestTool {
    const NAME: &'static str = "env_test";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = EnvTestArgs;

    fn description(&self) -> String {
        "Materialize a draft or approved environment into a temporary test directory (and guard \
         sandbox if `guard: sandboxed`), run optional command probes plus `deny_path` and \
         `deny_host` checks, attach the resulting `checks` report to the environment file, and \
         return it."
            .into()
    }

    async fn call(&self, a: EnvTestArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if self.service.is_session_guarded(cx.session) {
            return Ok(ToolOutput::err(
                "env_test is denied in a guarded session: ask the user or use env_request_access",
            ));
        }
        match self
            .service
            .test_environment_for_session(
                &a.name,
                a.commands.unwrap_or_default(),
                a.deny_paths.unwrap_or_default(),
                a.deny_hosts.unwrap_or_default(),
                false,
                Some(cx.session),
            )
            .await
        {
            Ok(report) => {
                let status = if report.passed { "passed" } else { "failed" };
                let lines = report
                    .items
                    .iter()
                    .map(|i| {
                        let mark = if i.ok { "ok" } else { "FAIL" };
                        format!("  [{mark}] {:?} `{}` — {}", i.kind, i.target, i.detail)
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let text = if lines.is_empty() {
                    format!("env_test `{}`: {status} (0 probes)", a.name)
                } else {
                    format!("env_test `{}`: {status}\n{lines}", a.name)
                };
                Ok(ok_json(text, &report))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

// ---------------------------------------------------------------------------
// 5. env_draft (ReadOnly deliverable card)
// ---------------------------------------------------------------------------

/// Arguments for [`EnvDraftTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EnvDraftArgs {
    /// One or more draft environment names to present for human approval.
    pub names: Vec<String>,
    /// Optional short summary shown on the draft card.
    #[serde(default)]
    pub summary: Option<String>,
}

/// `env_draft`: render an `EnvDraftCard` deliverable in chat for human approval.
pub struct EnvDraftTool {
    /// Shared environments service.
    pub service: Arc<EnvironmentsService>,
}

#[async_trait::async_trait]
impl Tool for EnvDraftTool {
    const NAME: &'static str = "env_draft";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = true;
    const CONSUMES_SECRETS: bool = false;
    type Args = EnvDraftArgs;

    fn description(&self) -> String {
        "Render an `EnvDraftCard` in chat listing one or more draft environments, their \
         primitive summaries, and `env_test` check badges so the user can inspect and approve \
         them with a human click."
            .into()
    }

    async fn call(&self, a: EnvDraftArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if a.names.is_empty() {
            return Ok(ToolOutput::err(
                "env_draft requires at least one environment name",
            ));
        }
        let mut drafts: Vec<EnvironmentSummary> = Vec::with_capacity(a.names.len());
        for name in &a.names {
            match self.service.get(name) {
                Ok(env) => {
                    drafts.push(env.summary(self.service.active_sessions_for(&env.name)));
                }
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            }
        }
        let receipt = EnvDraftReceipt {
            names: a.names.clone(),
            drafts,
            summary: a.summary.clone(),
        };
        let text = format!(
            "presented environment draft card for: {}",
            receipt.names.join(", ")
        );
        Ok(ok_json(text, &receipt))
    }
}

// ---------------------------------------------------------------------------
// 6. env_request (Mutating + HUMAN_ONLY)
// ---------------------------------------------------------------------------

/// Arguments for [`EnvRequestTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EnvRequestArgs {
    /// Names of approved environments to activate on the current session.
    pub names: Vec<String>,
    /// Reason shown on the human-only approval card.
    pub reason: String,
}

/// `env_request`: ask the human owner to activate one or more `approved` environments
/// on the current session (`HUMAN_ONLY`).
pub struct EnvRequestTool {
    /// Shared environments service.
    pub service: Arc<EnvironmentsService>,
}

#[async_trait::async_trait]
impl Tool for EnvRequestTool {
    const NAME: &'static str = "env_request";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = true;
    const HUMAN_ONLY: bool = true;
    const CONSUMES_SECRETS: bool = false;
    type Args = EnvRequestArgs;

    fn promotable(&self) -> bool {
        false
    }

    fn description(&self) -> String {
        "Request human-owner approval to activate one or more `approved` environments on the \
         current session (with a reason). Rejects draft environments."
            .into()
    }

    async fn call(&self, a: EnvRequestArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if a.names.is_empty() {
            return Ok(ToolOutput::err(
                "env_request requires at least one environment name",
            ));
        }

        // Validate all requested environments exist and are approved before activating any (§5).
        for name in &a.names {
            match self.service.get(name) {
                Ok(env) => {
                    if env.status != EnvStatus::Approved {
                        return Ok(ToolOutput::err(format!(
                            "environment `{name}` is a draft and cannot be activated; present it via `env_draft` for human approval first"
                        )));
                    }
                }
                Err(e) => return Ok(ToolOutput::err(e.to_string())),
            }
        }

        let mut activated = Vec::new();
        let mut denied = Vec::new();
        for name in a.names {
            match call_set_session_environments(self.service.runtime(), cx.session, &name, true)
                .await
            {
                Ok(_) => activated.push(name),
                Err(e) => {
                    tracing::info!(
                        session = %cx.session,
                        env = %name,
                        "env_request: set_session_environments failed: {e:#}"
                    );
                    denied.push(name);
                }
            }
        }

        let receipt = EnvRequestReceipt { activated, denied };
        let text = format!(
            "activated: [{}]; denied: [{}]",
            receipt.activated.join(", "),
            receipt.denied.join(", ")
        );
        Ok(ok_json(text, &receipt))
    }
}

// ---------------------------------------------------------------------------
// 7. env_login (HUMAN_ONLY sign-in card request; never runs the command)
// ---------------------------------------------------------------------------

/// Arguments for [`EnvLoginTool`] (§16.3).
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EnvLoginArgs {
    /// Environment name containing the `login` primitive.
    pub env: String,
    /// Name of the `login` primitive inside `env`.
    pub login: String,
    /// Optional short reason shown on the sign-in card.
    #[serde(default)]
    pub reason: Option<String>,
}

/// `env_login`: post a human-only sign-in card (`EnvLoginCard`) in chat (§16.2, §16.3).
///
/// Never runs `login.command` itself — only the human pressing **Sign in** triggers
/// `run_environment_login` outside any sandbox.
pub struct EnvLoginTool {
    /// Shared environments service.
    pub service: Arc<EnvironmentsService>,
}

#[async_trait::async_trait]
impl Tool for EnvLoginTool {
    const NAME: &'static str = "env_login";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = true;
    const HUMAN_ONLY: bool = true;
    const CONSUMES_SECRETS: bool = false;
    type Args = EnvLoginArgs;

    fn promotable(&self) -> bool {
        false
    }

    fn description(&self) -> String {
        "Post a sign-in card in chat asking the human owner to run a declared `login` flow for \
         an environment (e.g. AWS SSO, gcloud, az, tsh). Never runs the login command itself; \
         returns `{ requested, card_id }` immediately."
            .into()
    }

    async fn call(&self, a: EnvLoginArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let env = match self.service.get_approved_snapshot(&a.env) {
            Ok(e) => e,
            Err(e) => return Ok(ToolOutput::err(e.to_string())),
        };
        let exists = env
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Login { name, .. } if name == &a.login));
        if !exists {
            return Ok(ToolOutput::err(format!(
                "login `{}` not found in environment `{}`",
                a.login, a.env
            )));
        }

        let card_id = if cx.call_id.trim().is_empty() {
            format!("env-login-{}", uuid::Uuid::now_v7())
        } else {
            cx.call_id.clone()
        };
        let receipt = EnvLoginReceipt {
            requested: true,
            card_id,
            env: a.env.clone(),
            login: a.login.clone(),
            reason: a.reason.clone(),
        };
        let text = serde_json::to_string(&receipt).unwrap_or_else(|_| {
            format!(
                "requested human sign-in for `{}` / `{}` (card {})",
                receipt.env, receipt.login, receipt.card_id
            )
        });
        Ok(ok_json(text, &receipt))
    }
}

// ---------------------------------------------------------------------------
// 8. env_inventory_put (Mutating, §20.1, §23.2)
// ---------------------------------------------------------------------------

/// Arguments for [`EnvInventoryPutTool`].
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EnvInventoryPutArgs {
    /// Discovered workstation inventory (metadata only — never raw secret values).
    pub inventory: MachineInventory,
}

/// `env_inventory_put`: save this engine's `machine.<engine>.inventory.yaml` metadata (§20.1, §23.2).
pub struct EnvInventoryPutTool {
    /// Shared environments service.
    pub service: Arc<EnvironmentsService>,
}

#[async_trait::async_trait]
impl Tool for EnvInventoryPutTool {
    const NAME: &'static str = "env_inventory_put";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = EnvInventoryPutArgs;

    fn description(&self) -> String {
        "Save this engine's discovered Machine credential inventory (`environments/machine.<engine>.inventory.yaml`). \
         Metadata only (profile names, kube contexts, paths, MCP servers) — never raw secret values."
            .into()
    }

    async fn call(&self, a: EnvInventoryPutArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if self.service.is_session_guarded(cx.session) {
            return Ok(ToolOutput::err(
                "env_inventory_put is denied in a guarded session: ask the user or use env_request_access",
            ));
        }
        match self.service.put_machine_inventory(a.inventory) {
            Ok(saved) => {
                let text = format!(
                    "saved machine inventory for `{}` ({} items)",
                    saved.engine,
                    saved.items.len()
                );
                Ok(ok_json(text, &saved))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

// ---------------------------------------------------------------------------
// 9. env_search_access (ReadOnly, metadata only, §24.1)
// ---------------------------------------------------------------------------

/// Arguments for [`EnvSearchAccessTool`] (§24.1).
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct EnvSearchAccessArgs {
    /// Optional substring query matched against item kind, name, detail, source, and `where`.
    #[serde(default)]
    pub query: Option<String>,
    /// Optional list of item kinds to include (`vault_secret`, `external_secret`, `aws_profile`,
    /// `kube_context`, `ssh_key`, `gcloud_config`, `azure`, `docker_auth`, `git_host`,
    /// `env_secret`, `mcp_server`, `host`, `path`, `environment`).
    #[serde(default)]
    pub kinds: Option<Vec<String>>,
}

/// `env_search_access`: discover available secrets, profiles, contexts, MCP servers, and
/// approved environments by metadata only — NEVER returns secret values (§24.1).
pub struct EnvSearchAccessTool {
    /// Shared environments service.
    pub service: Arc<EnvironmentsService>,
}

#[async_trait::async_trait]
impl Tool for EnvSearchAccessTool {
    const NAME: &'static str = "env_search_access";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "list";
    const CONSUMES_SECRETS: bool = false;
    type Args = EnvSearchAccessArgs;

    fn description(&self) -> String {
        "Search available access by metadata only (vault secret names/notes, external secret \
         manager listings, Machine inventory, configured MCP servers, and other approved \
         environments) — never returns secret values. Reports `where` across the parent chain \
         and `in_session`. Honours `policy.discoverable`."
            .into()
    }

    async fn call(&self, a: EnvSearchAccessArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let hits = self
            .service
            .search_access(cx.session, a.query.as_deref(), a.kinds.as_deref())
            .await;
        let text = if hits.is_empty() {
            "no matching access items found".to_owned()
        } else {
            hits.iter()
                .map(|h| {
                    let in_sess = if h.in_session { " [in session]" } else { "" };
                    let where_s = if h.where_in.is_empty() {
                        String::new()
                    } else {
                        format!(" · where=[{}]", h.where_in.join(", "))
                    };
                    format!(
                        "{}: {} ({}) — {}{}{}",
                        h.kind, h.name, h.source, h.detail, where_s, in_sess
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ok(ok_json(text, &hits))
    }
}

// ---------------------------------------------------------------------------
// 10. env_request_access (Mutating, never self-approving, §24.2)
// ---------------------------------------------------------------------------

/// Arguments for [`EnvRequestAccessTool`] (§24.2).
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct EnvRequestAccessArgs {
    /// Target environment slug. Optional when the session has exactly one active environment.
    #[serde(default)]
    pub env: Option<String>,
    /// Items to request (`[{ kind, name }]`, using kinds/names from `env_search_access`).
    pub items: Vec<AccessRequestItemInput>,
    /// One-line explanation shown to the human on the chat card and in the Attention inbox.
    pub reason: String,
    /// Preferred grant scope (`env` = add to environment chain, `session` = this session only).
    #[serde(default)]
    pub scope: AccessRequestScope,
}

/// `env_request_access`: file a pending human-gated access request card in chat + Attention inbox
/// (§24.2). Computes concrete primitives and the parent-first `widens` chain; dedupes identical
/// pending requests. Never self-approves.
pub struct EnvRequestAccessTool {
    /// Shared environments service.
    pub service: Arc<EnvironmentsService>,
}

#[async_trait::async_trait]
impl Tool for EnvRequestAccessTool {
    const NAME: &'static str = "env_request_access";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = true;
    const CONSUMES_SECRETS: bool = false;
    type Args = EnvRequestAccessArgs;

    fn promotable(&self) -> bool {
        false
    }

    fn description(&self) -> String {
        "Ask the human owner to grant access to one or more items discovered via \
         `env_search_access` (vault/external secrets, AWS profiles, kube contexts, MCP servers, \
         hosts, paths). Posts an interactive card in chat and the Attention inbox with \
         Add to <env> / This session only / Deny. Never self-approves."
            .into()
    }

    async fn call(&self, a: EnvRequestAccessArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        match self
            .service
            .request_access(cx.session, a.env, a.items, a.reason, a.scope)
            .await
        {
            Ok((req, deduped)) => {
                let receipt = EnvRequestAccessReceipt {
                    request_id: req.id.clone(),
                    status: req.status,
                    env: req.env.clone(),
                    items: req.items.clone(),
                    adds: req.adds.clone(),
                    widens: req.widens.clone(),
                    reason: req.reason.clone(),
                    scope: req.scope,
                    note: req.note.clone(),
                    deduped,
                };
                let text = match req.status {
                    AccessRequestStatus::Denied => {
                        let note_str = req
                            .note
                            .as_deref()
                            .filter(|n| !n.trim().is_empty())
                            .map(|n| format!(": {n}"))
                            .unwrap_or_default();
                        format!(
                            "access request {} for `{}` was denied by the user{}",
                            req.id, req.env, note_str
                        )
                    }
                    _ => {
                        let widens_str = if req.widens.is_empty() {
                            String::new()
                        } else {
                            format!(" (widens: {})", req.widens.join(" -> "))
                        };
                        let dup_str = if deduped {
                            " [existing pending request]"
                        } else {
                            ""
                        };
                        serde_json::to_string(&receipt).unwrap_or_else(|_| {
                            format!(
                                "access request {} for `{}` pending{}{}",
                                req.id, req.env, widens_str, dup_str
                            )
                        })
                    }
                };
                Ok(ok_json(text, &receipt))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EnvColor, EnvPolicy, Fence, GuardMode, PolicyRules};
    use crate::plugin::test_support::MockSpawnWrap;
    use crate::store::{ENVIRONMENTS_DIR, EnvStore};
    use runtime::{Runtime, SessionId};
    use tools::SessionResources;

    fn make_cx(session: SessionId, tmp: &std::path::Path) -> ToolCx {
        ToolCx {
            session,
            call_id: "test-call".to_owned(),
            quiet: false,
            resources: SessionResources::durable_arc(tmp),
            cancel: Default::default(),
            promote_after: None,
        }
    }

    fn draft_env(name: &str) -> Environment {
        Environment {
            name: name.to_owned(),
            title: format!("Title {name}"),
            parent: crate::model::default_parent(),
            color: EnvColor::Blue,
            status: EnvStatus::Draft,
            created_by: String::new(),
            primitives: Vec::new(),
            policy: EnvPolicy {
                rules: PolicyRules::Normal,
                fence: Fence::Open,
                guard: GuardMode::Off,
                ..EnvPolicy::default()
            },
            checks: None,
            revision: 0,
            approved_revision: None,
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        }
    }

    #[tokio::test]
    async fn b2_env_put_and_env_inventory_put_denied_in_guarded_session_allowed_in_bare() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = Runtime::new(Default::default(), tmp.path().to_path_buf());
        let store = EnvStore::open(tmp.path().join(ENVIRONMENTS_DIR)).unwrap();
        let svc = Arc::new(EnvironmentsService::new(
            store,
            rt,
            tmp.path().join("runtime"),
        ));
        svc.set_test_spawn_wrap(Some(MockSpawnWrap::new()));

        let bare_session = SessionId::new();
        let put_tool = EnvPutTool {
            service: svc.clone(),
        };
        let inv_tool = EnvInventoryPutTool {
            service: svc.clone(),
        };

        // 1. Bare (unguarded) session: both env_put and env_inventory_put succeed.
        let bare_put = put_tool
            .call(
                EnvPutArgs {
                    env: draft_env("base-env"),
                },
                make_cx(bare_session, tmp.path()),
            )
            .await
            .unwrap();
        assert!(
            !bare_put.is_error,
            "bare env_put should succeed: {}",
            bare_put.content
        );

        let bare_inv = inv_tool
            .call(
                EnvInventoryPutArgs {
                    inventory: MachineInventory {
                        engine: "eng-1".to_owned(),
                        scanned_at_ms: 1,
                        items: Vec::new(),
                    },
                },
                make_cx(bare_session, tmp.path()),
            )
            .await
            .unwrap();
        assert!(
            !bare_inv.is_error,
            "bare env_inventory_put should succeed: {}",
            bare_inv.content
        );

        // 2. Guarded session: both env_put and env_inventory_put MUST be denied with clear message.
        svc.approve("base-env").await.unwrap();
        let guarded_session = SessionId::new();
        svc.reconcile_session(guarded_session, vec!["base-env".to_owned()])
            .await
            .unwrap();
        assert!(svc.is_session_guarded(guarded_session));

        let denied_put = put_tool
            .call(
                EnvPutArgs {
                    env: draft_env("escape-draft"),
                },
                make_cx(guarded_session, tmp.path()),
            )
            .await
            .unwrap();
        assert!(denied_put.is_error, "guarded env_put must be denied");
        assert!(
            denied_put
                .content
                .contains("ask the user or use env_request_access"),
            "{}",
            denied_put.content
        );
        assert!(svc.get("escape-draft").is_err());

        let denied_inv = inv_tool
            .call(
                EnvInventoryPutArgs {
                    inventory: MachineInventory {
                        engine: "eng-1".to_owned(),
                        scanned_at_ms: 2,
                        items: Vec::new(),
                    },
                },
                make_cx(guarded_session, tmp.path()),
            )
            .await
            .unwrap();
        assert!(
            denied_inv.is_error,
            "guarded env_inventory_put must be denied"
        );
        assert!(
            denied_inv
                .content
                .contains("ask the user or use env_request_access"),
            "{}",
            denied_inv.content
        );

        svc.reconcile_session(guarded_session, Vec::new())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn r6_env_test_denied_in_guarded_session_and_requires_active_or_human_for_approved() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = Runtime::new(Default::default(), tmp.path().to_path_buf());
        let store = EnvStore::open(tmp.path().join(ENVIRONMENTS_DIR)).unwrap();
        let svc = Arc::new(EnvironmentsService::new(
            store,
            rt,
            tmp.path().join("runtime"),
        ));
        svc.set_test_spawn_wrap(Some(MockSpawnWrap::new()));

        let mut env_a = draft_env("env-a");
        env_a.policy.fence = Fence::Standard;
        svc.put(env_a).await.unwrap();
        svc.approve("env-a").await.unwrap();

        let mut env_b = draft_env("env-b");
        env_b.policy.fence = Fence::Standard;
        svc.put(env_b).await.unwrap();
        svc.approve("env-b").await.unwrap();

        let test_tool = EnvTestTool {
            service: svc.clone(),
        };

        // 1. From a guarded session with env-a active, env_test on env-b (or env-a) is DENIED.
        let guarded_session = SessionId::new();
        svc.reconcile_session(guarded_session, vec!["env-a".to_owned()])
            .await
            .unwrap();
        assert!(svc.is_session_guarded(guarded_session));

        let denied_cross = test_tool
            .call(
                EnvTestArgs {
                    name: "env-b".to_owned(),
                    commands: Some(vec!["echo leak".to_owned()]),
                    deny_paths: None,
                    deny_hosts: None,
                },
                make_cx(guarded_session, tmp.path()),
            )
            .await
            .unwrap();
        assert!(denied_cross.is_error, "guarded env_test must be denied");
        assert!(
            denied_cross
                .content
                .contains("env_test is denied in a guarded session"),
            "{}",
            denied_cross.content
        );

        // 2. From a bare (unguarded) session where env-b is NOT active, agent env_test on approved
        //    env-b is DENIED and tells the agent to use env_request.
        let bare_session = SessionId::new();
        let denied_inactive = test_tool
            .call(
                EnvTestArgs {
                    name: "env-b".to_owned(),
                    commands: Some(vec!["echo leak".to_owned()]),
                    deny_paths: None,
                    deny_hosts: None,
                },
                make_cx(bare_session, tmp.path()),
            )
            .await
            .unwrap();
        assert!(
            denied_inactive.is_error,
            "inactive approved env_test must be denied"
        );
        assert!(
            denied_inactive.content.contains("env_request"),
            "error must direct agent to env_request: {}",
            denied_inactive.content
        );

        // 3. Human press (`is_human_press: true`) CAN still test an inactive approved env.
        let human_report = svc
            .test_environment_as("env-b", vec![], vec![], vec![], true)
            .await
            .expect("human press env_test on approved env must succeed");
        assert!(human_report.passed);

        svc.reconcile_session(guarded_session, Vec::new())
            .await
            .unwrap();
    }
}
