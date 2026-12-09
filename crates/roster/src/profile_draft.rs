//! 245: The `profile_draft` tool and `profile_draft_decide` owner decision flow.
//!
//! Agents that hold the `roster` tool group can draft a tool profile from a
//! user's request without writing any file or modifying any agent. The draft is
//! validated against the live tool groups, registered builtins, installed
//! skills, live MCP servers, and roster agents, measured through the exact same
//! assembled-`ChatRequest` pipeline as `profiles_list` (against `Everything`),
//! stored in memory on the [`Runtime`], and returned as a [`ProfileDraftCard`]
//! payload for the owner to Save, Save & Assign, Edit, or Discard via
//! `profile_draft_decide`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use agent::profiles::measure_profile_vs_everything;
use agent::{AGENT_ACTOR, Agents, GetProfileMeasureConfig};
use kameo::actor::ActorRef;
use runtime::Runtime;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::builtins::{BUILTIN_CATEGORY_PREFIX, CATEGORIES};
use tools::profiles::{
    BASE_TOOLS, GroupState, Profile, ProfileNameClash, SINGLE_TOOL_PREFIX, normalize_profile,
    profile_name_clash, profile_path, put_profile, validate_profile_name,
};
use tools::{
    ListPrompts, ListServers, ListToolCatalog, MCP_ACTOR, Mcp, REGISTRY_ACTOR, Risk, Tool, ToolCx,
    ToolOutput, ToolRegistry, ToolSource,
};

use crate::{AgentName, GetAgent, ListAgents, SetAgentProfiles};

/// Arguments of `profile_draft`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct ProfileDraftArgs {
    /// Profile slug `[a-z0-9][a-z0-9_-]*` (<= 64 chars); becomes `profiles/<name>.yaml` if saved.
    pub name: String,
    /// Optional human-readable description of what this profile is for.
    #[serde(default)]
    pub description: Option<String>,
    /// Tool group states (`<group>` -> `included` | `on_request` | `off`). Unlisted groups default to `off`.
    #[serde(default)]
    pub groups: BTreeMap<String, GroupState>,
    /// Installed skill names to include in the skills index (empty = none; `["*"]` = all skills).
    #[serde(default)]
    pub skills: Vec<String>,
    /// Live MCP server names (`mcp:<server>`, bare `<server>`, or `*` / `mcp:*`).
    #[serde(default)]
    pub mcp: Vec<String>,
    /// Optional single builtin tools explicitly included regardless of their group's state.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Optional roster agent name to assign this profile to when the owner chooses `save_and_assign`.
    #[serde(default)]
    pub assign_to: Option<String>,
}

/// Owner decision on a drafted profile (`profile_draft_decide`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ProfileDraftChoice {
    /// Save the profile to `<data_dir>/profiles/<name>.yaml` without modifying any agent.
    Save,
    /// Save the profile and add it to the target agent's existing profiles list.
    SaveAndAssign,
    /// Drop the draft without writing any profile or modifying any agent.
    Discard,
}

/// Card payload emitted by `profile_draft` and exported to the wire / TS bindings so the
/// frontend can render the interactive draft card and call `profile_draft_decide`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ProfileDraftCard {
    /// Server-side draft id passed to `profile_draft_decide`.
    pub draft_id: String,
    /// Proposed profile slug (`profiles/<name>.yaml` if saved).
    pub name: String,
    /// Optional human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Resolved state of every canonical builtin group (`included` | `on_request` | `off`).
    pub groups: BTreeMap<String, GroupState>,
    /// Skills requested by the draft (`["*"]` = all skills; empty = none).
    #[serde(default)]
    pub skills: Vec<String>,
    /// Normalized MCP server ids (`mcp:<server>` or `*`).
    #[serde(default)]
    pub mcp: Vec<String>,
    /// Extra single tools explicitly included by the draft.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Optional roster agent suggested for `save_and_assign`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assign_to: Option<String>,
    /// Whether `<data_dir>/profiles/<name>.yaml` already exists on disk (Save will replace it).
    #[serde(default)]
    pub exists: bool,
    /// Measured token count of the draft from an actually assembled `ChatRequest`
    /// (same measurement path as `profiles_list`).
    pub token_size: u64,
    /// Exact serialized bytes of the draft's assembled `ChatRequest`.
    pub measured_bytes: usize,
    /// Measured token count of the unrestricted `Everything` loadout on the same catalog/config.
    pub everything_token_size: u64,
    /// Exact serialized bytes of the `Everything` assembled `ChatRequest`.
    pub everything_measured_bytes: usize,
    /// Model id whose bytes-per-token ratio was used for `token_size` and `everything_token_size`.
    pub token_model: String,
}

/// Wire reply of `profile_draft_decide`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ProfileDraftDecideResult {
    /// Decided draft identifier.
    pub draft_id: String,
    /// Applied owner choice (`save` | `save_and_assign` | `discard`).
    pub choice: ProfileDraftChoice,
    /// Saved profile name when `choice` is `save` or `save_and_assign`; `None` on `discard`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_profile: Option<String>,
    /// Normalized profile written to disk when saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<Profile>,
    /// Roster agent assigned when `choice` is `save_and_assign`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_to: Option<String>,
    /// Target agent's updated profiles list when `choice` is `save_and_assign`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_profiles: Option<Vec<String>>,
    /// Card payload of the draft that was decided.
    pub card: ProfileDraftCard,
}

/// Pending draft held in memory until the owner decides on it.
#[derive(Clone, Debug)]
struct StoredProfileDraft {
    profile: Profile,
    assign_to: Option<String>,
    card: ProfileDraftCard,
}

/// Runtime-scoped in-memory store for pending profile drafts.
///
/// Drafts are never persisted to `<data_dir>/profiles/`; nothing is written to
/// disk until the owner approves via [`decide`].
#[derive(Clone, Default)]
pub struct ProfileDraftStore {
    inner: Arc<Mutex<HashMap<String, StoredProfileDraft>>>,
}

impl ProfileDraftStore {
    /// Access the store attached to `rt` (creating it on first use).
    pub fn for_runtime(rt: &Runtime) -> Self {
        rt.extension(Self::default)
    }

    fn insert(&self, draft_id: String, draft: StoredProfileDraft) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(draft_id, draft);
    }

    fn take(&self, draft_id: &str) -> Option<StoredProfileDraft> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.remove(draft_id)
    }

    /// Whether `draft_id` is currently pending in memory.
    #[must_use]
    pub fn contains(&self, draft_id: &str) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.contains_key(draft_id)
    }
}

/// Validate that every group key in `groups` names a live canonical tool group in [`CATEGORIES`].
/// Returns the canonicalized map or an error listing every valid group id.
fn validate_live_groups(
    groups: &BTreeMap<String, GroupState>,
) -> Result<BTreeMap<String, GroupState>, String> {
    let valid_ids: Vec<&str> = CATEGORIES.iter().map(|c| c.id).collect();
    let mut normalized = BTreeMap::new();
    for (raw, state) in groups {
        let trimmed = raw.trim();
        let id = trimmed
            .strip_prefix(BUILTIN_CATEGORY_PREFIX)
            .unwrap_or(trimmed);
        let Some(cat) = ::tools::builtins::category(id) else {
            return Err(format!(
                "unknown tool group `{raw}`; valid groups: {}",
                valid_ids.join(", ")
            ));
        };
        let slot = normalized
            .entry(cat.id.to_owned())
            .or_insert(GroupState::Off);
        *slot = (*slot).max(*state);
    }
    Ok(normalized)
}

/// Validate single tool names against the live registered builtins (+ unremovable [`BASE_TOOLS`]).
fn validate_live_tools(
    tools_in: &[String],
    catalog: &[(::tools::ToolSpec, ToolSource)],
) -> Result<Vec<String>, String> {
    let mut valid_builtins: BTreeSet<String> = BASE_TOOLS.iter().map(|s| (*s).to_owned()).collect();
    for (spec, source) in catalog {
        if matches!(source, ToolSource::Native { .. }) {
            valid_builtins.insert(spec.name.clone());
        }
    }
    let mut out = BTreeSet::new();
    for raw in tools_in {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let name = trimmed
            .strip_prefix(SINGLE_TOOL_PREFIX)
            .unwrap_or(trimmed)
            .trim();
        if !valid_builtins.contains(name) {
            let valid_list: Vec<&str> = valid_builtins.iter().map(String::as_str).collect();
            return Err(format!(
                "unknown builtin tool `{raw}`; valid builtins: {}",
                valid_list.join(", ")
            ));
        }
        out.insert(name.to_owned());
    }
    Ok(out.into_iter().collect())
}

/// Validate skill names against the live installed skills index (allowing `"*"`).
fn validate_live_skills(skills_in: &[String], rt: &Runtime) -> Result<Vec<String>, String> {
    let skills_dir = agent::skills::dir(&rt.data_dir);
    let valid_skills: BTreeSet<String> = agent::skills::index(&skills_dir)
        .into_iter()
        .map(|s| s.name)
        .collect();
    let mut out = BTreeSet::new();
    for raw in skills_in {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "*" {
            out.insert("*".to_owned());
            continue;
        }
        if !valid_skills.contains(trimmed) {
            let valid_list = if valid_skills.is_empty() {
                "\"*\" (no local skills installed)".to_owned()
            } else {
                let names: Vec<&str> = valid_skills.iter().map(String::as_str).collect();
                format!("*, {}", names.join(", "))
            };
            return Err(format!("unknown skill `{raw}`; valid skills: {valid_list}"));
        }
        out.insert(trimmed.to_owned());
    }
    Ok(out.into_iter().collect())
}

/// Validate MCP server ids against the live MCP servers and plugin-backed MCP sources (allowing `"*"` / `"mcp:*"`).
async fn validate_live_mcp(
    mcp_in: &[String],
    catalog: &[(::tools::ToolSpec, ToolSource)],
) -> Result<Vec<String>, String> {
    let mut valid_servers: BTreeSet<String> = BTreeSet::new();
    if let Ok(Some(mcp_actor)) = ActorRef::<Mcp>::lookup(MCP_ACTOR)
        && let Ok(servers) = mcp_actor.ask(ListServers::default()).await
    {
        for s in servers {
            let name = s.name.trim();
            if !name.is_empty() {
                valid_servers.insert(name.to_owned());
            }
        }
    }
    for (_, source) in catalog {
        match source {
            ToolSource::Mcp { server, .. } => {
                if !server.trim().is_empty() {
                    valid_servers.insert(server.trim().to_owned());
                }
            }
            ToolSource::Plugin { name, .. } => {
                valid_servers.insert(::tools::mcp::plugin_server_key(name));
            }
            ToolSource::Native { .. } => {}
        }
    }

    let mut out = BTreeSet::new();
    for raw in mcp_in {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "*" || trimmed == "mcp:*" {
            out.insert("*".to_owned());
            continue;
        }
        let bare = trimmed
            .strip_prefix(::tools::MCP_SERVER_HIDE_PREFIX)
            .unwrap_or(trimmed)
            .trim();
        if !valid_servers.contains(bare) {
            let valid_list = if valid_servers.is_empty() {
                "\"*\" (no MCP servers configured)".to_owned()
            } else {
                let ids: Vec<String> = valid_servers
                    .iter()
                    .map(|s| ::tools::profiles::normalize_mcp_id(s))
                    .collect();
                format!("*, {}", ids.join(", "))
            };
            return Err(format!(
                "unknown MCP server `{raw}`; valid MCP servers: {valid_list}"
            ));
        }
        out.insert(::tools::profiles::normalize_mcp_id(bare));
    }
    Ok(out.into_iter().collect())
}

/// Validate `assign_to` against live roster agents (refusing `"theuth"` per Ruling 5).
async fn validate_assign_to(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(name) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if name == AgentName::DEFAULT {
        return Err(
            "assign_to `theuth`: root theuth desk always resolves to Everything; narrower profiles are refused"
                .into(),
        );
    }
    let Some(roster) = crate::actor() else {
        return Err("roster is not running".into());
    };
    let agents = roster
        .ask(ListAgents)
        .await
        .map_err(|e| format!("list roster agents: {e}"))?;
    let valid_agents: BTreeSet<String> = agents
        .into_iter()
        .filter(|s| !s.file.name.is_default())
        .map(|s| s.file.name.to_string())
        .collect();
    if !valid_agents.contains(name) {
        let valid_list = if valid_agents.is_empty() {
            "(no assignable roster agents)".to_owned()
        } else {
            valid_agents.into_iter().collect::<Vec<_>>().join(", ")
        };
        return Err(format!(
            "unknown agent `{name}` in assign_to; valid agents: {valid_list}"
        ));
    }
    Ok(Some(name.to_owned()))
}

/// `profile_draft`: propose a tool profile as an approval card without writing anything.
pub struct ProfileDraftTool {
    /// Engine runtime (provides data dir and the per-runtime draft store).
    pub rt: Runtime,
}

impl ProfileDraftTool {
    /// Build a new `profile_draft` tool bound to `rt`.
    #[must_use]
    pub fn new(rt: Runtime) -> Self {
        Self { rt }
    }
}

#[async_trait::async_trait]
impl Tool for ProfileDraftTool {
    const NAME: &'static str = "profile_draft";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = ProfileDraftArgs;

    fn description(&self) -> String {
        "Propose a tool profile for the owner's approval before anything is written. Pass \
         {name, description?, groups: {<group>: \"included\"|\"on_request\"|\"off\"}, skills: [...], \
         mcp: [...], tools: [...], assign_to?: <agent>}. Validates group names against the live tool \
         groups, tool names against registered builtins, skills against installed skills, MCP servers \
         against live MCP servers, and assign_to against roster agents; measures the exact token size \
         from an assembled request vs Everything; stores the draft in memory and posts a card payload \
         for the owner to Save, Save & Assign, Edit, or Discard. Writes no profile file and changes no \
         agent until the owner decides."
            .into()
    }

    async fn call(&self, args: ProfileDraftArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let trimmed_name = args.name.trim();
        if let Err(e) = validate_profile_name(trimmed_name) {
            return Ok(ToolOutput::err(format!("profile_draft: {e}")));
        }
        let groups = match validate_live_groups(&args.groups) {
            Ok(g) => g,
            Err(e) => return Ok(ToolOutput::err(format!("profile_draft: {e}"))),
        };
        let Some(reg) = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR)
            .ok()
            .flatten()
        else {
            return Ok(ToolOutput::err(
                "profile_draft: tool registry is not running",
            ));
        };
        let catalog = match reg.ask(ListToolCatalog).await {
            Ok(c) => c,
            Err(e) => return Ok(ToolOutput::err(format!("profile_draft: catalog: {e}"))),
        };
        let plugin_prompts = match reg.ask(ListPrompts).await {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("profile_draft: prompts: {e}"))),
        };
        let tools = match validate_live_tools(&args.tools, &catalog) {
            Ok(t) => t,
            Err(e) => return Ok(ToolOutput::err(format!("profile_draft: {e}"))),
        };
        let skills = match validate_live_skills(&args.skills, &self.rt) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(format!("profile_draft: {e}"))),
        };
        let mcp = match validate_live_mcp(&args.mcp, &catalog).await {
            Ok(m) => m,
            Err(e) => return Ok(ToolOutput::err(format!("profile_draft: {e}"))),
        };
        let assign_to = match validate_assign_to(args.assign_to.as_deref()).await {
            Ok(a) => a,
            Err(e) => return Ok(ToolOutput::err(format!("profile_draft: {e}"))),
        };

        let profile = match normalize_profile(Profile {
            name: trimmed_name.to_owned(),
            description: args.description,
            groups,
            skills,
            mcp,
            tools,
        }) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::err(format!("profile_draft: {e}"))),
        };

        let Some(agents_actor) = ActorRef::<Agents>::lookup(AGENT_ACTOR).ok().flatten() else {
            return Ok(ToolOutput::err(
                "profile_draft: agent supervisor is not running",
            ));
        };
        let cfg = match agents_actor.ask(GetProfileMeasureConfig).await {
            Ok(c) => c,
            Err(e) => {
                return Ok(ToolOutput::err(format!(
                    "profile_draft: measure config: {e}"
                )));
            }
        };

        // Measure the draft vs Everything through the shared assembled-request path
        // (`measure_profile_vs_everything`, also behind `profile_measure` and `profiles_list`).
        let measured = match measure_profile_vs_everything(
            &self.rt.data_dir,
            &profile,
            &catalog,
            plugin_prompts,
            cfg.runtime_only,
            cfg.status_tool,
            cfg.has_pool,
            &cfg.model,
        ) {
            Ok(m) => m,
            Err(e) => {
                return Ok(ToolOutput::err(format!(
                    "profile_draft: measure draft: {e}"
                )));
            }
        };

        let exists = profile_path(&self.rt.data_dir, &profile.name).exists();
        let draft_id = format!("pd-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let card = ProfileDraftCard {
            draft_id: draft_id.clone(),
            name: profile.name.clone(),
            description: profile.description.clone(),
            groups: measured.summary.groups,
            skills: profile.skills.clone(),
            mcp: profile.mcp.clone(),
            tools: profile.tools.clone(),
            assign_to: assign_to.clone(),
            exists,
            token_size: measured.summary.token_size,
            measured_bytes: measured.summary.measured_bytes,
            everything_token_size: measured.everything_size,
            everything_measured_bytes: measured.everything_measured_bytes,
            token_model: measured.summary.token_model,
        };

        ProfileDraftStore::for_runtime(&self.rt).insert(
            draft_id.clone(),
            StoredProfileDraft {
                profile,
                assign_to,
                card: card.clone(),
            },
        );

        let pct = card
            .token_size
            .saturating_mul(100)
            .checked_div(card.everything_token_size)
            .unwrap_or(0);
        let assign_note = match &card.assign_to {
            Some(a) => format!(" · assign_to `{a}`"),
            None => String::new(),
        };
        let replace_note = if tools::is_builtin_profile(&profile.name) {
            " (built-in name: Save will refuse; rename via Edit)"
        } else if card.exists {
            " (exists: Save will refuse this name; rename via Edit)"
        } else {
            ""
        };
        let content = format!(
            "drafted profile `{}` ({draft_id}){replace_note}{assign_note} · measured {} tokens vs {} for Everything ({pct}%). \
             Nothing has been written; wait for the owner's decision on the card (Save, Save & Assign, Edit, or Discard).",
            card.name, card.token_size, card.everything_token_size
        );
        let structured = serde_json::to_value(&card).ok();
        Ok(ToolOutput {
            structured,
            ..ToolOutput::ok(content)
        })
    }
}

/// Apply an owner's decision on a pending profile draft (`profile_draft_decide` RPC).
pub async fn decide(
    rt: &Runtime,
    draft_id: String,
    choice: ProfileDraftChoice,
    assign_to: Option<String>,
    edited: Option<Profile>,
) -> Result<ProfileDraftDecideResult, String> {
    let store = ProfileDraftStore::for_runtime(rt);
    let Some(stored) = store.take(&draft_id) else {
        return Err(format!(
            "unknown or already-decided profile draft `{draft_id}`"
        ));
    };

    if choice == ProfileDraftChoice::Discard {
        return Ok(ProfileDraftDecideResult {
            draft_id,
            choice,
            saved_profile: None,
            profile: None,
            assigned_to: None,
            agent_profiles: None,
            card: stored.card,
        });
    }

    let candidate = edited.unwrap_or_else(|| stored.profile.clone());
    let validated_groups = match validate_live_groups(&candidate.groups) {
        Ok(g) => g,
        Err(e) => {
            store.insert(draft_id, stored);
            return Err(e);
        }
    };
    let normalized = match normalize_profile(Profile {
        groups: validated_groups,
        ..candidate
    }) {
        Ok(p) => p,
        Err(e) => {
            store.insert(draft_id, stored);
            return Err(e);
        }
    };

    // Same refusal as `accept_profile_offer`: never overwrite a user profile or shadow a
    // built-in. The draft stays pending so the owner can rename via `edited`.
    if let Some(clash) = profile_name_clash(&rt.data_dir, &normalized.name) {
        let name = normalized.name.clone();
        store.insert(draft_id.clone(), stored);
        return Err(match clash {
            ProfileNameClash::Builtin => format!(
                "cannot save profile draft `{draft_id}`: `{name}` collides with a built-in profile; pass `edited` with a different name"
            ),
            ProfileNameClash::User => format!(
                "cannot save profile draft `{draft_id}`: user profile `{name}` already exists; pass `edited` with a different name"
            ),
        });
    }

    match choice {
        ProfileDraftChoice::Discard => unreachable!(),
        ProfileDraftChoice::Save => {
            let saved = match put_profile(&rt.data_dir, normalized) {
                Ok(p) => p,
                Err(e) => {
                    store.insert(draft_id, stored);
                    return Err(e);
                }
            };
            Ok(ProfileDraftDecideResult {
                draft_id,
                choice,
                saved_profile: Some(saved.name.clone()),
                profile: Some(saved),
                assigned_to: None,
                agent_profiles: None,
                card: stored.card,
            })
        }
        ProfileDraftChoice::SaveAndAssign => {
            let target = assign_to
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(stored.assign_to.as_deref())
                .map(str::to_owned);
            let Some(target) = target else {
                store.insert(draft_id, stored);
                return Err("save_and_assign requires an agent name (assign_to)".into());
            };
            if target == AgentName::DEFAULT {
                store.insert(draft_id, stored);
                return Err(
                    "root theuth desk always resolves to Everything; narrower profiles are refused"
                        .into(),
                );
            }
            let Some(roster_actor) = crate::actor() else {
                store.insert(draft_id, stored);
                return Err("roster is not running".into());
            };
            // Verify target agent exists and snapshot its existing profiles BEFORE writing.
            let current = match roster_actor.ask(GetAgent(target.clone())).await {
                Ok(f) => f,
                Err(kameo::error::SendError::HandlerError(msg)) => {
                    store.insert(draft_id, stored);
                    return Err(msg);
                }
                Err(e) => {
                    store.insert(draft_id, stored);
                    return Err(format!("roster get agent `{target}`: {e}"));
                }
            };

            let saved = match put_profile(&rt.data_dir, normalized) {
                Ok(p) => p,
                Err(e) => {
                    store.insert(draft_id, stored);
                    return Err(e);
                }
            };

            let mut next_profiles = current.profiles.unwrap_or_default();
            if !next_profiles.iter().any(|p| p == &saved.name) {
                next_profiles.push(saved.name.clone());
            }

            let updated = match roster_actor
                .ask(SetAgentProfiles {
                    name: target.clone(),
                    profiles: Some(next_profiles),
                    tools_extra: current.tools_extra,
                    never: current.never,
                })
                .await
            {
                Ok(f) => f,
                Err(kameo::error::SendError::HandlerError(msg)) => return Err(msg),
                Err(e) => return Err(format!("assign profile to `{target}`: {e}")),
            };

            Ok(ProfileDraftDecideResult {
                draft_id,
                choice,
                saved_profile: Some(saved.name.clone()),
                profile: Some(saved),
                assigned_to: Some(target),
                agent_profiles: updated.profiles,
                card: stored.card,
            })
        }
    }
}
