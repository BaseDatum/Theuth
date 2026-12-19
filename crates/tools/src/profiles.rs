//! 245: Profiles engine — tool-group loadouts, stacking, base floor, subagent
//! intersection, on-request loading, and YAML file store (`<data_dir>/profiles/<name>.yaml`).
//!
//! Built for any user install (no machine-specific names hardcoded). Every native
//! tool belongs to one canonical builtin group in [`crate::builtins::CATEGORIES`];
//! unlisted groups default to [`GroupState::Off`].

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::builtin_profiles::{
    ListedProfile, ProfileSource, builtin_profile, builtin_profiles, is_builtin_profile,
};
use crate::builtins::{self, BUILTIN_CATEGORY_PREFIX, CATEGORIES};
use crate::profile_offers::{accepted_profile_names, clear_accepted_profile_origin};
use crate::registry::MCP_SERVER_HIDE_PREFIX;

pub use crate::builtin_profiles::{
    BUILTIN_PROFILES, BUNDLED_SKILLS, BuiltinProfileDef, builtin_profile as shipped_profile,
};
pub use crate::profile_offers::{
    OFFERS_FILE, OfferRecordOutcome, ProfileOffer, accept_profile_offer, dismiss_profile_offer,
    list_profile_offers, normalize_suggested_profile, offers_path, record_profile_offer,
};

/// Subdirectory under `<data_dir>` storing profile YAML files (`<data_dir>/profiles/<name>.yaml`).
pub const PROFILES_DIR: &str = "profiles";

/// Explicit single-tool disambiguator prefix in `tools_extra:` / `never:` (e.g. `tool:shell`
/// when referring to the single tool rather than the `shell` group).
pub const SINGLE_TOOL_PREFIX: &str = "tool:";

/// Base tool floor always included in every profile (Ruling 3).
///
/// `never:` cannot remove any tool in this floor. Harness/config/setup tools are
/// intentionally excluded from the base set.
pub const BASE_TOOLS: &[&str] = &[
    // Loop-local core tools
    "python",
    "todo",
    "set_status",
    "log_describe",
    "log_query",
    "log_read",
    "log_search",
    "ledger",
    // Native read/web/skill/knowledge-read/interaction/display floor
    "search_web",
    "read_url",
    "load_skill",
    "knowledge_search",
    "knowledge_get",
    "ask_user",
    "show",
];

/// Whether `tool_name` is in the unremovable [`BASE_TOOLS`] floor.
#[must_use]
pub fn is_base_tool(tool_name: &str) -> bool {
    BASE_TOOLS.contains(&tool_name)
}

/// Availability state of a tool group in a profile or resolved loadout.
///
/// Ordered from most restrictive to most permissive (`Off < OnRequest < Included`)
/// so stacking two profiles takes `max(a, b)` and subagent intersection takes `min(a, b)`.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum GroupState {
    /// Absent from prompt and tool list, and refused at dispatch.
    #[default]
    Off = 0,
    /// Not described in prompt; one menu line is shown and `load_group(name)` loads it.
    OnRequest = 1,
    /// Fully described and callable from session start.
    Included = 2,
}

/// One profile stored under `<data_dir>/profiles/<name>.yaml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Profile {
    /// Profile identifier (matches file stem `<name>.yaml`).
    #[serde(default)]
    pub name: String,
    /// Optional human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Group id -> state (`included` | `on_request` | `off`). Unlisted groups default to `off`.
    #[serde(default)]
    pub groups: BTreeMap<String, GroupState>,
    /// Skills narrowing the skills index. Empty = none; `["*"]` = all skills.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Allowed MCP server ids (`mcp:<server>` or `*` / `mcp:*`).
    #[serde(default)]
    pub mcp: Vec<String>,
    /// Optional single tools explicitly included regardless of their group's state.
    #[serde(default)]
    pub tools: Vec<String>,
}

/// Record of an `on_request` group dynamically loaded during a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct LoadedGroupEvent {
    /// Canonical builtin group id that was loaded.
    pub group: String,
    /// Unix timestamp in milliseconds when `load_group` ran.
    pub loaded_at_ms: i64,
}

/// Outcome of calling [`SessionLoadout::load_group`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadGroupOutcome {
    /// Group transitioned from `on_request` to loaded for the rest of this session.
    Loaded(LoadedGroupEvent),
    /// Group was already included or previously loaded in this session.
    AlreadyLoaded {
        /// Canonical builtin group id.
        group: String,
    },
}

/// Reply returned by `ToolRegistry`'s `LoadGroup` message.
#[derive(Clone, Debug, PartialEq, Eq, kameo::Reply)]
pub struct LoadGroupResult {
    /// Whether the group was newly loaded or already active.
    pub outcome: LoadGroupOutcome,
    /// Updated session loadout after the call.
    pub loadout: SessionLoadout,
}

/// Subject class for Ruling 5 enforcement (only the root `theuth` desk is pinned to Everything;
/// owner chats default to Everything when unprofiled and accept chosen profiles).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionSubject {
    /// Root `theuth` desk (`parent == None && desk == Some("theuth")`). Always pinned to Everything.
    RootTheuth,
    /// Owner chat (`parent == None && desk == None && PeerScope::Owner`). Defaults to Everything
    /// when unprofiled, and accepts chosen profiles.
    OwnerChat,
    /// Any other session (non-theuth agent desk, subagent, scheduled/routine, contact, etc.).
    Scoped,
}

/// Effective loadout resolved once at session start and frozen for the session's lifetime
/// (except for explicit `on_request` loads via `load_group`, which append to `loaded_on_request`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SessionLoadout {
    /// True when the session has unrestricted access (all groups included, all skills, all MCP).
    pub is_everything: bool,
    /// Source profile names that were stacked to resolve this loadout.
    #[serde(default)]
    pub profiles: Vec<String>,
    /// Initial frozen state per canonical builtin group (every group in [`CATEGORIES`]).
    pub groups: BTreeMap<String, GroupState>,
    /// Single tools explicitly included (in addition to [`BASE_TOOLS`] and `Included` groups).
    #[serde(default)]
    pub extra_tools: BTreeSet<String>,
    /// Per-tool MCP server restriction from subagent intersection: when a tool name is present
    /// here, `extra_tools` authorizes it as an MCP tool only for servers in the mapped set
    /// (empty set means native-only, never MCP).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_tool_mcp_servers: BTreeMap<String, BTreeSet<String>>,
    /// Tools in `extra_tools` authorized only as MCP tools (never as native tools), produced
    /// during subagent intersection when the parent allows the tool only via an MCP server.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub mcp_only_extra_tools: BTreeSet<String>,
    /// Non-base single tools explicitly forbidden via `never:`.
    #[serde(default)]
    pub never_tools: BTreeSet<String>,
    /// Builtin groups explicitly forbidden via `never:`.
    #[serde(default)]
    pub never_groups: BTreeSet<String>,
    /// Whether all skills are visible in the skills index.
    #[serde(default)]
    pub all_skills: bool,
    /// Specific skills visible when `all_skills == false`.
    #[serde(default)]
    pub skills: BTreeSet<String>,
    /// Whether all MCP servers are visible (subject to `never_mcp` and existing gates).
    #[serde(default)]
    pub all_mcp: bool,
    /// Specific MCP server names (without `mcp:` prefix) allowed when `all_mcp == false`.
    #[serde(default)]
    pub mcp_servers: BTreeSet<String>,
    /// MCP server names (without `mcp:` prefix) forbidden via `never:`.
    #[serde(default)]
    pub never_mcp: BTreeSet<String>,
    /// Whether all MCP servers and MCP tools are unconditionally forbidden via `never: ["mcp:*"]`.
    #[serde(default)]
    pub never_all_mcp: bool,
    /// `on_request` groups loaded mid-session via `load_group`, in chronological order.
    #[serde(default)]
    pub loaded_on_request: Vec<LoadedGroupEvent>,
    /// Unix timestamp in milliseconds when this loadout was frozen.
    #[serde(default)]
    pub frozen_at_ms: i64,
}

impl SessionLoadout {
    /// Unrestricted loadout (root `theuth` desk, owner chats, and unprofiled legacy sessions).
    #[must_use]
    pub fn everything(frozen_at_ms: i64) -> Self {
        let groups = CATEGORIES
            .iter()
            .map(|c| (c.id.to_owned(), GroupState::Included))
            .collect();
        Self {
            is_everything: true,
            profiles: Vec::new(),
            groups,
            extra_tools: BTreeSet::new(),
            extra_tool_mcp_servers: BTreeMap::new(),
            mcp_only_extra_tools: BTreeSet::new(),
            never_tools: BTreeSet::new(),
            never_groups: BTreeSet::new(),
            all_skills: true,
            skills: BTreeSet::new(),
            all_mcp: true,
            mcp_servers: BTreeSet::new(),
            never_mcp: BTreeSet::new(),
            never_all_mcp: false,
            loaded_on_request: Vec::new(),
            frozen_at_ms,
        }
    }

    /// Fail-closed loadout: base floor only (every non-base group `Off`, no skills, no MCP,
    /// no `extra_tools`), with every parseable entry from `never` applied.
    ///
    /// Used when profile resolution fails at desk startup or persisted `loadout_json` is
    /// corrupt on session reopen — never falls back to [`Self::everything`].
    #[must_use]
    pub fn fail_closed(never: &[String], frozen_at_ms: i64) -> Self {
        let groups: BTreeMap<String, GroupState> = CATEGORIES
            .iter()
            .map(|c| (c.id.to_owned(), GroupState::Off))
            .collect();
        let mut never_groups: BTreeSet<String> = BTreeSet::new();
        let mut never_tools: BTreeSet<String> = BTreeSet::new();
        let mut never_mcp: BTreeSet<String> = BTreeSet::new();
        let mut never_all_mcp = false;

        for raw in never {
            if raw.trim().is_empty() {
                continue;
            }
            let Ok(entry) = parse_target_entry(raw) else {
                continue;
            };
            match entry {
                TargetEntry::Groups(gs, migrated_tools) => {
                    for g in gs {
                        never_groups.insert(g.to_owned());
                    }
                    for t in migrated_tools {
                        if !is_base_tool(t) {
                            never_tools.insert(t.to_owned());
                        }
                    }
                }
                TargetEntry::McpServer(server) => {
                    never_mcp.insert(server);
                }
                TargetEntry::AllMcp => {
                    never_all_mcp = true;
                }
                TargetEntry::SingleTool(tool) => {
                    if !is_base_tool(&tool) {
                        never_tools.insert(tool);
                    }
                }
            }
        }

        Self {
            is_everything: false,
            profiles: Vec::new(),
            groups,
            extra_tools: BTreeSet::new(),
            extra_tool_mcp_servers: BTreeMap::new(),
            mcp_only_extra_tools: BTreeSet::new(),
            never_tools,
            never_groups,
            all_skills: false,
            skills: BTreeSet::new(),
            all_mcp: false,
            mcp_servers: BTreeSet::new(),
            never_mcp,
            never_all_mcp,
            loaded_on_request: Vec::new(),
            frozen_at_ms,
        }
    }

    /// Current effective state of canonical builtin group `group` (accounting for mid-session
    /// `loaded_on_request` transitions).
    #[must_use]
    pub fn effective_group_state(&self, group: &str) -> GroupState {
        if self.is_everything {
            return GroupState::Included;
        }
        if self.never_groups.contains(group) {
            return GroupState::Off;
        }
        if self.loaded_on_request.iter().any(|e| e.group == group) {
            return GroupState::Included;
        }
        self.groups.get(group).copied().unwrap_or(GroupState::Off)
    }

    /// Canonical groups currently in `OnRequest` state (not yet loaded), in display order.
    #[must_use]
    pub fn unloaded_on_request_groups(&self) -> Vec<&'static str> {
        if self.is_everything {
            return Vec::new();
        }
        CATEGORIES
            .iter()
            .filter(|c| self.effective_group_state(c.id) == GroupState::OnRequest)
            .map(|c| c.id)
            .collect()
    }

    /// Whether `load_group` should be available in this session (either there are unloaded
    /// `on_request` groups or the session started with some that were loaded).
    #[must_use]
    pub fn has_on_request_groups(&self) -> bool {
        !self.is_everything
            && (self.groups.values().any(|s| *s == GroupState::OnRequest)
                || !self.loaded_on_request.is_empty())
    }

    /// Every canonical group whose effective state is not `Included` (`Off` or unloaded
    /// `OnRequest`). Used to suppress plugin prompt blocks and tool listings.
    #[must_use]
    pub fn hidden_groups(&self) -> HashSet<String> {
        if self.is_everything {
            return HashSet::new();
        }
        CATEGORIES
            .iter()
            .filter(|c| self.effective_group_state(c.id) != GroupState::Included)
            .map(|c| c.id.to_owned())
            .collect()
    }

    /// Whether a native builtin tool `tool_name` is callable under this loadout.
    #[must_use]
    pub fn is_native_tool_callable(&self, tool_name: &str) -> bool {
        if is_base_tool(tool_name) || self.is_everything {
            return true;
        }
        if self.never_tools.contains(tool_name) {
            return false;
        }
        if self.extra_tools.contains(tool_name) && !self.mcp_only_extra_tools.contains(tool_name) {
            return true;
        }
        let group = builtins::category_of(tool_name);
        self.effective_group_state(group) == GroupState::Included
    }

    /// Refusal reason when a native builtin tool `tool_name` is blocked by this loadout.
    /// Returns `None` when callable.
    #[must_use]
    pub fn native_tool_refusal(&self, tool_name: &str) -> Option<String> {
        if self.is_native_tool_callable(tool_name) {
            return None;
        }
        if self.never_tools.contains(tool_name) {
            return Some(format!(
                "{tool_name} is disabled by this session's profile (`never` list)"
            ));
        }
        let group = builtins::category_of(tool_name);
        match self.effective_group_state(group) {
            GroupState::OnRequest => Some(format!(
                "{tool_name} belongs to on-request group `{group}`; call load_group(\"{group}\") first"
            )),
            GroupState::Off => Some(format!(
                "{tool_name} is disabled by this session's profile (group `{group}` is off)"
            )),
            GroupState::Included => None,
        }
    }

    /// Whether an MCP server (by bare server name, e.g. `"github"`) is allowed under this loadout.
    #[must_use]
    pub fn is_mcp_server_callable(&self, server: &str) -> bool {
        if self.is_everything {
            return true;
        }
        if self.never_all_mcp {
            return false;
        }
        let bare = normalize_mcp_bare(server);
        if self.never_mcp.contains(&bare) {
            return false;
        }
        self.all_mcp || self.mcp_servers.contains(&bare)
    }

    /// Whether an MCP tool (from `server`, registered as `tool_name`) is callable under this loadout.
    ///
    /// Precedence: `never` (single tool, all-MCP, server) -> `extra_tools` -> server.
    #[must_use]
    pub fn is_mcp_tool_callable(&self, server: &str, tool_name: &str) -> bool {
        if self.is_everything {
            return true;
        }
        if self.never_tools.contains(tool_name) || self.never_all_mcp {
            return false;
        }
        let bare = normalize_mcp_bare(server);
        if self.never_mcp.contains(&bare) {
            return false;
        }
        if self.extra_tools.contains(tool_name) {
            match self.extra_tool_mcp_servers.get(tool_name) {
                Some(allowed_servers) => {
                    if allowed_servers.contains(&bare) {
                        return true;
                    }
                }
                None => return true,
            }
        }
        self.is_mcp_server_callable(server)
    }

    /// Refusal reason when an MCP tool is blocked by this loadout.
    #[must_use]
    pub fn mcp_tool_refusal(&self, server: &str, tool_name: &str) -> Option<String> {
        if self.is_mcp_tool_callable(server, tool_name) {
            return None;
        }
        let bare = normalize_mcp_bare(server);
        if self.never_tools.contains(tool_name)
            || self.never_all_mcp
            || self.never_mcp.contains(&bare)
        {
            return Some(format!(
                "{tool_name} is disabled by this session's profile (`never` list)"
            ));
        }
        Some(format!(
            "{tool_name} is disabled by this session's profile (MCP server `mcp:{bare}` is off)"
        ))
    }

    /// Whether skill `skill_name` should appear in the session's skills index.
    #[must_use]
    pub fn is_skill_allowed(&self, skill_name: &str) -> bool {
        if self.is_everything || self.all_skills {
            return true;
        }
        self.skills.contains(skill_name)
    }

    /// Load an `on_request` group into this session's active loadout.
    /// Does not modify any profile file on disk.
    pub fn load_group(
        &mut self,
        raw_name: &str,
        loaded_at_ms: i64,
    ) -> Result<LoadGroupOutcome, String> {
        let name = raw_name
            .trim()
            .strip_prefix(BUILTIN_CATEGORY_PREFIX)
            .unwrap_or(raw_name.trim());
        if builtins::category(name).is_none() {
            let available = self.unloaded_on_request_groups();
            let hint = if available.is_empty() {
                "no on-request groups are available in this session".to_owned()
            } else {
                format!("available on-request groups: {}", available.join(", "))
            };
            return Err(format!("unknown tool group `{raw_name}` ({hint})"));
        }
        match self.effective_group_state(name) {
            GroupState::Included => Ok(LoadGroupOutcome::AlreadyLoaded {
                group: name.to_owned(),
            }),
            GroupState::Off => Err(format!(
                "group `{name}` is off in this session's profile and cannot be loaded"
            )),
            GroupState::OnRequest => {
                let ev = LoadedGroupEvent {
                    group: name.to_owned(),
                    loaded_at_ms,
                };
                self.loaded_on_request.push(ev.clone());
                Ok(LoadGroupOutcome::Loaded(ev))
            }
        }
    }

    /// Intersect this parent loadout with a child's requested loadout (Ruling 6):
    /// a subagent gets its parent's effective set or narrower, NEVER wider.
    #[must_use]
    pub fn intersect(&self, child: &Self, frozen_at_ms: i64) -> Self {
        if self.is_everything && child.is_everything {
            return Self::everything(frozen_at_ms);
        }
        let mut groups = BTreeMap::new();
        for cat in CATEGORIES {
            let p = self.effective_group_state(cat.id);
            let c = child.effective_group_state(cat.id);
            groups.insert(cat.id.to_owned(), p.min(c));
        }

        let mut never_groups: BTreeSet<String> = self
            .never_groups
            .union(&child.never_groups)
            .cloned()
            .collect();
        for (g, state) in &groups {
            if *state == GroupState::Off {
                // Keep `never_groups` reflecting explicit `never`s; `groups[g] == Off` already blocks.
                let _ = g;
            }
        }
        // Any group forbidden by parent or child stays forbidden.
        for g in &never_groups {
            groups.insert(g.clone(), GroupState::Off);
        }

        let mut never_tools: BTreeSet<String> = self
            .never_tools
            .union(&child.never_tools)
            .filter(|t| !is_base_tool(t))
            .cloned()
            .collect();
        never_tools.retain(|t| !is_base_tool(t));

        let p_all_skills = self.is_everything || self.all_skills;
        let c_all_skills = child.is_everything || child.all_skills;
        let (all_skills, skills) = match (p_all_skills, c_all_skills) {
            (true, true) => (true, BTreeSet::new()),
            (true, false) => (false, child.skills.clone()),
            (false, true) => (false, self.skills.clone()),
            (false, false) => (
                false,
                self.skills.intersection(&child.skills).cloned().collect(),
            ),
        };

        let never_mcp: BTreeSet<String> = self.never_mcp.union(&child.never_mcp).cloned().collect();
        let never_all_mcp = self.never_all_mcp || child.never_all_mcp;
        let p_all_mcp = !self.never_all_mcp && (self.is_everything || self.all_mcp);
        let c_all_mcp = !child.never_all_mcp && (child.is_everything || child.all_mcp);
        let (all_mcp, mut mcp_servers) = if never_all_mcp {
            (false, BTreeSet::new())
        } else {
            match (p_all_mcp, c_all_mcp) {
                (true, true) => (true, BTreeSet::new()),
                (true, false) => (false, child.mcp_servers.clone()),
                (false, true) => (false, self.mcp_servers.clone()),
                (false, false) => (
                    false,
                    self.mcp_servers
                        .intersection(&child.mcp_servers)
                        .cloned()
                        .collect(),
                ),
            }
        };
        for m in &never_mcp {
            mcp_servers.remove(m);
        }

        // Single tools: allowed only if BOTH parent and child allow that tool.
        // MCP names are judged via `is_mcp_tool_callable` / parent MCP scope, never via
        // `is_native_tool_callable` falling back to `other`.
        let mut extra_tools = BTreeSet::new();
        let mut extra_tool_mcp_servers: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut mcp_only_extra_tools = BTreeSet::new();
        for t in self.extra_tools.union(&child.extra_tools) {
            if is_base_tool(t) || never_tools.contains(t) {
                continue;
            }
            if let Some(server) = parse_mcp_prefixed_server(t) {
                let bare = normalize_mcp_bare(server);
                if self.is_mcp_tool_callable(&bare, t)
                    && child.is_mcp_tool_callable(&bare, t)
                    && !never_all_mcp
                    && !never_mcp.contains(&bare)
                    && !(all_mcp || mcp_servers.contains(&bare))
                {
                    extra_tools.insert(t.clone());
                    extra_tool_mcp_servers.insert(t.clone(), BTreeSet::from([bare]));
                    mcp_only_extra_tools.insert(t.clone());
                }
                continue;
            }
            let native_ok = self.is_native_tool_callable(t) && child.is_native_tool_callable(t);
            let mcp_scope = if never_all_mcp {
                McpToolScope::None
            } else {
                self.mcp_scope_for_tool(t)
                    .intersect(child.mcp_scope_for_tool(t), &never_mcp)
            };
            let group = builtins::category_of(t);
            let native_already_included = groups.get(group).copied() == Some(GroupState::Included);
            let need_native_extra = native_ok && !native_already_included;
            let need_mcp_extra = match &mcp_scope {
                McpToolScope::None => false,
                McpToolScope::All => !all_mcp,
                McpToolScope::Servers(s) => {
                    !all_mcp && s.iter().any(|srv| !mcp_servers.contains(srv))
                }
            };
            if need_native_extra || need_mcp_extra {
                extra_tools.insert(t.clone());
                if !native_ok {
                    mcp_only_extra_tools.insert(t.clone());
                }
                match mcp_scope {
                    McpToolScope::None => {
                        extra_tool_mcp_servers.insert(t.clone(), BTreeSet::new());
                    }
                    McpToolScope::Servers(s) => {
                        extra_tool_mcp_servers.insert(t.clone(), s);
                    }
                    McpToolScope::All => {}
                }
            }
        }

        // Preserve audit trail of never_groups cleanly.
        never_groups.retain(|g| builtins::category(g).is_some());

        Self {
            is_everything: false,
            profiles: child.profiles.clone(),
            groups,
            extra_tools,
            extra_tool_mcp_servers,
            mcp_only_extra_tools,
            never_tools,
            never_groups,
            all_skills,
            skills,
            all_mcp,
            mcp_servers,
            never_mcp,
            never_all_mcp,
            loaded_on_request: Vec::new(),
            frozen_at_ms,
        }
    }

    /// What a narrowed loadout (`self`, e.g. the result of [`Self::intersect`]) took away from
    /// `requested`, one human-readable entry each: `group browser (included → on_request)`,
    /// `mcp:prod`, `all MCP servers`, `skill:k8s`, `all skills`, `tool:x`. Empty when `self`
    /// grants everything `requested` asked for.
    #[must_use]
    pub fn dropped_from(&self, requested: &Self) -> Vec<String> {
        let name = |s: GroupState| match s {
            GroupState::Off => "off",
            GroupState::OnRequest => "on_request",
            GroupState::Included => "included",
        };
        let mut out = Vec::new();
        for cat in CATEGORIES {
            let want = requested.effective_group_state(cat.id);
            let got = self.effective_group_state(cat.id);
            if got < want {
                out.push(format!("group {} ({} → {})", cat.id, name(want), name(got)));
            }
        }
        let want_all_mcp =
            !requested.never_all_mcp && (requested.is_everything || requested.all_mcp);
        let got_all_mcp = !self.never_all_mcp && (self.is_everything || self.all_mcp);
        if want_all_mcp && !got_all_mcp {
            out.push("all MCP servers".to_owned());
        }
        for s in &requested.mcp_servers {
            if requested.is_mcp_server_callable(s) && !self.is_mcp_server_callable(s) {
                out.push(format!("mcp:{s}"));
            }
        }
        let want_all_skills = requested.is_everything || requested.all_skills;
        if want_all_skills && !(self.is_everything || self.all_skills) {
            out.push("all skills".to_owned());
        }
        for s in &requested.skills {
            if !self.is_skill_allowed(s) {
                out.push(format!("skill:{s}"));
            }
        }
        for t in &requested.extra_tools {
            if requested.mcp_only_extra_tools.contains(t)
                || requested.extra_tool_mcp_servers.contains_key(t)
            {
                continue;
            }
            if requested.is_native_tool_callable(t) && !self.is_native_tool_callable(t) {
                out.push(format!("tool:{t}"));
            }
        }
        out
    }

    /// MCP servers on which `tool_name` is callable under this loadout (before applying
    /// a combined `never_mcp` set).
    fn mcp_scope_for_tool(&self, tool_name: &str) -> McpToolScope {
        if self.is_everything {
            return McpToolScope::All;
        }
        if self.never_all_mcp || self.never_tools.contains(tool_name) {
            return McpToolScope::None;
        }
        if self.all_mcp {
            return McpToolScope::All;
        }
        if self.extra_tools.contains(tool_name) {
            match self.extra_tool_mcp_servers.get(tool_name) {
                None => return McpToolScope::All,
                Some(restricted) => {
                    let servers: BTreeSet<String> = self
                        .mcp_servers
                        .union(restricted)
                        .filter(|s| !self.never_mcp.contains(*s))
                        .cloned()
                        .collect();
                    return if servers.is_empty() {
                        McpToolScope::None
                    } else {
                        McpToolScope::Servers(servers)
                    };
                }
            }
        }
        let servers: BTreeSet<String> = self
            .mcp_servers
            .iter()
            .filter(|s| !self.never_mcp.contains(*s))
            .cloned()
            .collect();
        if servers.is_empty() {
            McpToolScope::None
        } else {
            McpToolScope::Servers(servers)
        }
    }
}

/// Set of MCP servers that permit a given single tool name during [`SessionLoadout::intersect`].
enum McpToolScope {
    None,
    Servers(BTreeSet<String>),
    All,
}

impl McpToolScope {
    fn intersect(self, other: Self, never_mcp: &BTreeSet<String>) -> Self {
        let mut servers = match (self, other) {
            (Self::None, _) | (_, Self::None) => return Self::None,
            (Self::All, Self::All) => return Self::All,
            (Self::All, Self::Servers(s)) | (Self::Servers(s), Self::All) => s,
            (Self::Servers(a), Self::Servers(b)) => a.intersection(&b).cloned().collect(),
        };
        for m in never_mcp {
            servers.remove(m);
        }
        if servers.is_empty() {
            Self::None
        } else {
            Self::Servers(servers)
        }
    }
}

/// If `tool_name` uses the `<server>__<remote>` MCP prefix form, return `Some(server)`.
/// No native builtin tool contains `"__"`.
fn parse_mcp_prefixed_server(tool_name: &str) -> Option<&str> {
    let (server, remote) = tool_name.split_once("__")?;
    if server.is_empty() || remote.is_empty() {
        return None;
    }
    Some(server)
}

/// Normalize an MCP server entry to bare server name (`"mcp:github"` -> `"github"`).
fn normalize_mcp_bare(entry: &str) -> String {
    let trimmed = entry.trim();
    trimmed
        .strip_prefix(MCP_SERVER_HIDE_PREFIX)
        .unwrap_or(trimmed)
        .to_owned()
}

/// Normalize an MCP server entry to canonical wire form (`"github"` -> `"mcp:github"`, `"*"` -> `"*"`).
#[must_use]
pub fn normalize_mcp_id(entry: &str) -> String {
    let trimmed = entry.trim();
    if trimmed == "*" || trimmed == "mcp:*" {
        return "*".to_owned();
    }
    let bare = normalize_mcp_bare(trimmed);
    format!("{MCP_SERVER_HIDE_PREFIX}{bare}")
}

/// Validate a profile name: non-empty, `<= 64` chars, ASCII lowercase slug `[a-z0-9][a-z0-9_-]*`.
pub fn validate_profile_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("profile name must not be empty".into());
    }
    if name.len() > 64 {
        return Err(format!("profile name `{name}` exceeds 64 characters"));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(format!(
            "profile name `{name}` must start with a lowercase letter or digit"
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
    {
        return Err(format!(
            "profile name `{name}` may contain only lowercase letters, digits, `-` and `_`"
        ));
    }
    Ok(())
}

/// Expand a group key (with or without `cat:` prefix, including legacy aliases) into
/// canonical group ids and any individually migrated tools.
fn expand_group_entry(raw: &str) -> Result<(Vec<&'static str>, Vec<&'static str>), String> {
    let id = raw
        .trim()
        .strip_prefix(BUILTIN_CATEGORY_PREFIX)
        .unwrap_or(raw.trim());
    if let Some(cat) = builtins::category(id) {
        return Ok((vec![cat.id], Vec::new()));
    }
    if let Some(alias) = builtins::category_alias(id) {
        return Ok((alias.groups.to_vec(), alias.tools.to_vec()));
    }
    Err(format!("unknown tool group `{raw}`"))
}

/// Validate and normalize a [`Profile`] before saving or resolving.
pub fn normalize_profile(mut profile: Profile) -> Result<Profile, String> {
    profile.name = profile.name.trim().to_owned();
    validate_profile_name(&profile.name)?;
    profile.description = profile
        .description
        .map(|d| d.trim().to_owned())
        .filter(|d| !d.is_empty());

    let mut normalized_groups: BTreeMap<String, GroupState> = BTreeMap::new();
    let mut extra_tools: BTreeSet<String> = profile
        .tools
        .into_iter()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .collect();

    for (raw_group, state) in profile.groups {
        let (groups, migrated_tools) = expand_group_entry(&raw_group)?;
        for g in groups {
            let entry = normalized_groups
                .entry(g.to_owned())
                .or_insert(GroupState::Off);
            *entry = (*entry).max(state);
        }
        if state == GroupState::Included {
            for t in migrated_tools {
                extra_tools.insert(t.to_owned());
            }
        }
    }
    profile.groups = normalized_groups;
    profile.tools = extra_tools.into_iter().collect();

    let skills: BTreeSet<String> = profile
        .skills
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    profile.skills = skills.into_iter().collect();

    let mcp: BTreeSet<String> = profile
        .mcp
        .into_iter()
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())
        .map(|m| normalize_mcp_id(&m))
        .collect();
    profile.mcp = mcp.into_iter().collect();

    Ok(profile)
}

/// Path to `<data_dir>/profiles`.
#[must_use]
pub fn profiles_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(PROFILES_DIR)
}

/// Path to `<data_dir>/profiles/<name>.yaml`.
#[must_use]
pub fn profile_path(data_dir: &Path, name: &str) -> PathBuf {
    profiles_dir(data_dir).join(format!("{name}.yaml"))
}

/// Load a single user profile YAML file from `<data_dir>/profiles/<name>.yaml` without falling
/// back to built-ins.
fn load_user_profile_file(data_dir: &Path, trimmed: &str) -> Result<Option<Profile>, String> {
    let path = profile_path(data_dir, trimmed);
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read profile `{trimmed}`: {e}")),
    };
    let mut profile: Profile =
        serde_yaml::from_str(&raw).map_err(|e| format!("parse profile `{trimmed}`: {e}"))?;
    if profile.name.trim().is_empty() {
        profile.name = trimmed.to_owned();
    } else if profile.name.trim() != trimmed {
        return Err(format!(
            "profile file `{trimmed}.yaml` declares mismatched name `{}`",
            profile.name
        ));
    }
    normalize_profile(profile).map(Some)
}

/// Load a single profile by name: user YAML copy under `<data_dir>/profiles/<name>.yaml`
/// if present, otherwise the shipped built-in definition.
pub fn load_profile(data_dir: &Path, name: &str) -> Result<Profile, String> {
    let trimmed = name.trim();
    validate_profile_name(trimmed)?;
    if let Some(user_copy) = load_user_profile_file(data_dir, trimmed)? {
        return Ok(user_copy);
    }
    if let Some(shipped) = builtin_profile(trimmed) {
        return Ok(shipped);
    }
    Err(format!("unknown profile `{trimmed}`"))
}

/// List every effective profile (shipped built-ins overlaid with valid user YAML files under
/// `<data_dir>/profiles/`), sorted by name, together with built-in/source metadata.
pub fn list_profile_entries(data_dir: &Path) -> Result<Vec<ListedProfile>, String> {
    let mut by_name: BTreeMap<String, ListedProfile> = BTreeMap::new();
    for shipped in builtin_profiles() {
        let name = shipped.name.clone();
        by_name.insert(
            name,
            ListedProfile {
                profile: shipped,
                builtin: true,
                source: ProfileSource::Builtin,
            },
        );
    }

    let dir = profiles_dir(data_dir);
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => Some(e),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("read profiles directory: {e}")),
    };

    if let Some(entries) = entries {
        let mut names = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let ext = path.extension().and_then(|s| s.to_str());
            if ext != Some("yaml") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            // Skip internal metadata files such as `_offers.yaml` and hidden dotfiles.
            if stem.starts_with('.') || stem.starts_with('_') {
                continue;
            }
            names.push(stem.to_owned());
        }
        names.sort();
        names.dedup();
        let accepted = accepted_profile_names(data_dir);
        for name in names {
            match load_user_profile_file(data_dir, &name) {
                Ok(Some(p)) => {
                    let builtin = is_builtin_profile(&p.name);
                    let source = if accepted.contains(&p.name) {
                        ProfileSource::Offer
                    } else {
                        ProfileSource::User
                    };
                    by_name.insert(
                        p.name.clone(),
                        ListedProfile {
                            profile: p,
                            builtin,
                            source,
                        },
                    );
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(profile = %name, error = %e, "skipping invalid profile file");
                }
            }
        }
    }

    Ok(by_name.into_values().collect())
}

/// List all effective profiles (shipped built-ins overlaid with `<data_dir>/profiles/*.yaml`),
/// sorted by name.
pub fn list_profiles(data_dir: &Path) -> Result<Vec<Profile>, String> {
    list_profile_entries(data_dir).map(|v| v.into_iter().map(|e| e.profile).collect())
}

/// Why an offer accept or a draft save must not write `profiles/<name>.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileNameClash {
    /// `name` is a shipped built-in. A disk write would shadow it.
    Builtin,
    /// A user profile file already exists. A write would overwrite it.
    User,
}

/// Refuse a name that would shadow a shipped built-in or overwrite a user profile.
///
/// Built-in wins when both apply (a user copy of a built-in is still a built-in name).
/// Callers must check this before [`put_profile_raw`] and must not drop the pending
/// offer or draft on `Some`.
pub fn profile_name_clash(data_dir: &Path, name: &str) -> Option<ProfileNameClash> {
    if is_builtin_profile(name) {
        Some(ProfileNameClash::Builtin)
    } else if profile_path(data_dir, name).exists() {
        Some(ProfileNameClash::User)
    } else {
        None
    }
}

/// Shared normalize + atomic YAML write used by both [`put_profile`] and
/// [`accept_profile_offer`].
pub(crate) fn put_profile_raw(data_dir: &Path, profile: Profile) -> Result<Profile, String> {
    let normalized = normalize_profile(profile)?;
    let dir = profiles_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create profiles directory: {e}"))?;
    let path = profile_path(data_dir, &normalized.name);
    let yaml = serde_yaml::to_string(&normalized)
        .map_err(|e| format!("serialize profile `{}`: {e}", normalized.name))?;
    platform::files::write_atomic(&path, yaml.as_bytes())
        .map_err(|e| format!("write profile `{}`: {e}", normalized.name))?;
    Ok(normalized)
}

/// Create or update `<data_dir>/profiles/<name>.yaml` atomically.
///
/// Editing a shipped built-in id creates a user copy on disk and NEVER mutates the shipped
/// definition in [`BUILTIN_PROFILES`].
pub fn put_profile(data_dir: &Path, profile: Profile) -> Result<Profile, String> {
    let normalized = put_profile_raw(data_dir, profile)?;
    clear_accepted_profile_origin(data_dir, &normalized.name);
    Ok(normalized)
}

/// Delete `<data_dir>/profiles/<name>.yaml`.
///
/// Deleting a user copy of a built-in restores visibility of the shipped built-in.
/// Refuses to delete an unedited shipped built-in (no user copy on disk).
pub fn delete_profile(data_dir: &Path, name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    validate_profile_name(trimmed)?;
    let path = profile_path(data_dir, trimmed);
    match std::fs::remove_file(&path) {
        Ok(()) => {
            clear_accepted_profile_origin(data_dir, trimmed);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if is_builtin_profile(trimmed) {
                Err(format!(
                    "built-in profile `{trimmed}` cannot be deleted (only user copies can be deleted)"
                ))
            } else {
                Err(format!("unknown profile `{trimmed}`"))
            }
        }
        Err(e) => Err(format!("delete profile `{trimmed}`: {e}")),
    }
}

/// Classify an entry in `tools_extra:` or `never:`.
enum TargetEntry {
    Groups(Vec<&'static str>, Vec<&'static str>),
    McpServer(String),
    AllMcp,
    SingleTool(String),
}

fn parse_target_entry(raw: &str) -> Result<TargetEntry, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty entry in tools_extra/never".into());
    }
    if let Some(rest) = s.strip_prefix(BUILTIN_CATEGORY_PREFIX) {
        let (groups, tools) = expand_group_entry(rest)?;
        return Ok(TargetEntry::Groups(groups, tools));
    }
    if let Some(rest) = s.strip_prefix(MCP_SERVER_HIDE_PREFIX) {
        let bare = rest.trim();
        if bare == "*" {
            return Ok(TargetEntry::AllMcp);
        }
        if bare.is_empty() {
            return Err("empty MCP server name after `mcp:`".into());
        }
        return Ok(TargetEntry::McpServer(bare.to_owned()));
    }
    if let Some(rest) = s.strip_prefix(SINGLE_TOOL_PREFIX) {
        let tool = rest.trim();
        if tool.is_empty() {
            return Err("empty tool name after `tool:`".into());
        }
        return Ok(TargetEntry::SingleTool(tool.to_owned()));
    }
    if builtins::is_known_category_or_alias(s) {
        let (groups, tools) = expand_group_entry(s)?;
        return Ok(TargetEntry::Groups(groups, tools));
    }
    Ok(TargetEntry::SingleTool(s.to_owned()))
}

/// Resolve a list of loaded profiles + `tools_extra` + `never` into a frozen [`SessionLoadout`].
///
/// Rules:
/// - Unlisted groups default to [`GroupState::Off`].
/// - Stacking: per group, most permissive state wins (`Included > OnRequest > Off`);
///   `skills`, `mcp`, and single `tools` union across profiles.
/// - `tools_extra:` adds extra groups (`Included`), `mcp:<server>` servers, or single tools.
/// - `never:` ALWAYS wins over stacked profiles and `tools_extra:` for non-base groups/tools/MCP.
/// - [`BASE_TOOLS`] is the unremovable floor: `never:` cannot remove base tools.
pub fn resolve_profiles(
    profiles: &[Profile],
    tools_extra: &[String],
    never: &[String],
    frozen_at_ms: i64,
) -> Result<SessionLoadout, String> {
    let mut groups: BTreeMap<String, GroupState> = CATEGORIES
        .iter()
        .map(|c| (c.id.to_owned(), GroupState::Off))
        .collect();
    let mut extra_tools: BTreeSet<String> = BTreeSet::new();
    let mut all_skills = false;
    let mut skills: BTreeSet<String> = BTreeSet::new();
    let mut all_mcp = false;
    let mut mcp_servers: BTreeSet<String> = BTreeSet::new();
    let mut profile_names: Vec<String> = Vec::with_capacity(profiles.len());

    // 1. Stack profiles: most permissive state wins per group; union skills, mcp, single tools.
    for p in profiles {
        profile_names.push(p.name.clone());
        for (raw_group, state) in &p.groups {
            let (expanded_groups, migrated_tools) = expand_group_entry(raw_group)?;
            for g in expanded_groups {
                let slot = groups.entry(g.to_owned()).or_insert(GroupState::Off);
                *slot = (*slot).max(*state);
            }
            if *state == GroupState::Included {
                for t in migrated_tools {
                    extra_tools.insert(t.to_owned());
                }
            }
        }
        for t in &p.tools {
            let t = t.trim();
            if !t.is_empty() {
                extra_tools.insert(t.to_owned());
            }
        }
        for s in &p.skills {
            let s = s.trim();
            if s == "*" {
                all_skills = true;
            } else if !s.is_empty() {
                skills.insert(s.to_owned());
            }
        }
        for m in &p.mcp {
            let m = m.trim();
            if m == "*" || m == "mcp:*" {
                all_mcp = true;
            } else if !m.is_empty() {
                mcp_servers.insert(normalize_mcp_bare(m));
            }
        }
    }

    // 2. Apply `tools_extra:` (additive groups, MCP servers, or single tools).
    for raw in tools_extra {
        if raw.trim().is_empty() {
            continue;
        }
        match parse_target_entry(raw)? {
            TargetEntry::Groups(gs, migrated_tools) => {
                for g in gs {
                    groups.insert(g.to_owned(), GroupState::Included);
                }
                for t in migrated_tools {
                    extra_tools.insert(t.to_owned());
                }
            }
            TargetEntry::McpServer(server) => {
                mcp_servers.insert(server);
            }
            TargetEntry::AllMcp => {
                all_mcp = true;
            }
            TargetEntry::SingleTool(tool) => {
                extra_tools.insert(tool);
            }
        }
    }

    // 3. Apply `never:` — ALWAYS wins over everything except the BASE_TOOLS floor.
    let mut never_groups: BTreeSet<String> = BTreeSet::new();
    let mut never_tools: BTreeSet<String> = BTreeSet::new();
    let mut never_mcp: BTreeSet<String> = BTreeSet::new();
    let mut never_all_mcp = false;

    for raw in never {
        if raw.trim().is_empty() {
            continue;
        }
        match parse_target_entry(raw)? {
            TargetEntry::Groups(gs, migrated_tools) => {
                for g in gs {
                    groups.insert(g.to_owned(), GroupState::Off);
                    never_groups.insert(g.to_owned());
                }
                for t in migrated_tools {
                    if !is_base_tool(t) {
                        never_tools.insert(t.to_owned());
                        extra_tools.remove(t);
                    }
                }
            }
            TargetEntry::McpServer(server) => {
                mcp_servers.remove(&server);
                never_mcp.insert(server);
            }
            TargetEntry::AllMcp => {
                all_mcp = false;
                mcp_servers.clear();
                never_all_mcp = true;
            }
            TargetEntry::SingleTool(tool) => {
                if !is_base_tool(&tool) {
                    never_tools.insert(tool.clone());
                    extra_tools.remove(&tool);
                }
            }
        }
    }

    // Remove any `extra_tools` whose owning native group or MCP server was placed in `never:`
    // (unless it is in `BASE_TOOLS`, which is always included).
    extra_tools.retain(|t| {
        if is_base_tool(t) || never_tools.contains(t) {
            return false;
        }
        if let Some(server) = parse_mcp_prefixed_server(t) {
            let bare = normalize_mcp_bare(server);
            return !never_all_mcp && !never_mcp.contains(&bare);
        }
        let g = builtins::category_of(t);
        !never_groups.contains(g)
    });

    if all_skills {
        skills.clear();
    }

    Ok(SessionLoadout {
        is_everything: false,
        profiles: profile_names,
        groups,
        extra_tools,
        extra_tool_mcp_servers: BTreeMap::new(),
        mcp_only_extra_tools: BTreeSet::new(),
        never_tools,
        never_groups,
        all_skills,
        skills,
        all_mcp,
        mcp_servers,
        never_mcp,
        never_all_mcp,
        loaded_on_request: Vec::new(),
        frozen_at_ms,
    })
}

/// Resolve from profile names on disk (`<data_dir>/profiles/<name>.yaml`) plus `tools_extra`
/// and `never`, enforcing Ruling 5 for [`SessionSubject::RootTheuth`].
///
/// - When `profile_names` is `None` (unprofiled agent/session or owner chat with no choice) and
///   `never` is empty and `tools_extra` is empty, returns [`SessionLoadout::everything`].
/// - When `profile_names` is `None` and `never` is non-empty on an [`SessionSubject::OwnerChat`]
///   or [`SessionSubject::Scoped`] session, starts from Everything and subtracts `never`
///   (preserving the base floor).
/// - When `subject` is [`SessionSubject::RootTheuth`], any requested narrowing (`profile_names`
///   is `Some`, or `never` / `tools_extra` non-empty) is REFUSED with a clear error.
pub fn resolve_for_subject(
    data_dir: &Path,
    subject: SessionSubject,
    profile_names: Option<&[String]>,
    tools_extra: &[String],
    never: &[String],
    frozen_at_ms: i64,
) -> Result<SessionLoadout, String> {
    let asks_narrowing = profile_names.is_some()
        || tools_extra.iter().any(|s| !s.trim().is_empty())
        || never.iter().any(|s| !s.trim().is_empty());

    match subject {
        SessionSubject::RootTheuth => {
            if asks_narrowing {
                return Err(
                    "root theuth desk always resolves to Everything; narrower profiles are refused"
                        .into(),
                );
            }
            return Ok(SessionLoadout::everything(frozen_at_ms));
        }
        SessionSubject::OwnerChat | SessionSubject::Scoped => {}
    }

    match profile_names {
        None => {
            if never.iter().all(|s| s.trim().is_empty()) {
                return Ok(SessionLoadout::everything(frozen_at_ms));
            }
            // Start from all groups Included, all skills, all MCP, then subtract `never`.
            let all_profile = Profile {
                name: "_all".to_owned(),
                description: None,
                groups: CATEGORIES
                    .iter()
                    .map(|c| (c.id.to_owned(), GroupState::Included))
                    .collect(),
                skills: vec!["*".to_owned()],
                mcp: vec!["*".to_owned()],
                tools: Vec::new(),
            };
            let mut loadout = resolve_profiles(&[all_profile], tools_extra, never, frozen_at_ms)?;
            loadout.profiles.clear();
            Ok(loadout)
        }
        Some(names) => {
            let mut loaded = Vec::with_capacity(names.len());
            for name in names {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    continue;
                }
                loaded.push(load_profile(data_dir, trimmed)?);
            }
            resolve_profiles(&loaded, tools_extra, never, frozen_at_ms)
        }
    }
}

/// Format the one-line-per-group prompt menu for a loadout's unloaded `on_request` groups
/// (Ruling 7). Returns an empty string when there are no unloaded `on_request` groups.
#[must_use]
pub fn on_request_menu(loadout: &SessionLoadout) -> String {
    let groups = loadout.unloaded_on_request_groups();
    if groups.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "## On-request tool groups\n\
         Call `load_group(name)` to load a group into this session when needed:\n",
    );
    for id in groups {
        let desc = builtins::category(id).map_or("", |c| c.description);
        out.push_str(&format!("- {id}: {desc}\n"));
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_two_stack_most_permissive_and_never_overrides() {
        let tmp = std::env::temp_dir().join(format!("theuth-prof-stack-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let p_a = Profile {
            name: "alpha".into(),
            description: Some("Alpha profile".into()),
            groups: BTreeMap::from([
                ("files".into(), GroupState::OnRequest),
                ("shell".into(), GroupState::Off),
                ("decks".into(), GroupState::Included),
                ("browser".into(), GroupState::Included),
            ]),
            skills: vec!["rust".into()],
            mcp: vec!["mcp:github".into()],
            tools: vec!["code_find".into()],
        };
        let p_b = Profile {
            name: "beta".into(),
            description: Some("Beta profile".into()),
            groups: BTreeMap::from([
                ("files".into(), GroupState::Included),
                ("shell".into(), GroupState::OnRequest),
                ("decks".into(), GroupState::Off),
                ("browser".into(), GroupState::Off),
            ]),
            skills: vec!["sql".into()],
            mcp: vec!["mcp:grafana".into()],
            tools: vec![],
        };
        put_profile(&tmp, p_a).unwrap();
        put_profile(&tmp, p_b).unwrap();

        // Listed profiles include the 15 shipped built-ins plus user YAML files.
        let listed = list_profiles(&tmp).unwrap();
        assert_eq!(listed.len(), BUILTIN_PROFILES.len() + 2);
        assert!(listed.iter().any(|p| p.name == "alpha"));
        assert!(listed.iter().any(|p| p.name == "beta"));

        let loadout = resolve_for_subject(
            &tmp,
            SessionSubject::Scoped,
            Some(&["alpha".into(), "beta".into()]),
            &["code_map".into()],
            &[
                "browser".into(),
                "write_file".into(),
                "search_web".into(),
                "mcp:grafana".into(),
            ],
            1_700_000_000_000,
        )
        .unwrap();

        // Stacking: most permissive state wins (Included > OnRequest > Off) regardless of order.
        assert_eq!(loadout.effective_group_state("files"), GroupState::Included);
        assert_eq!(
            loadout.effective_group_state("shell"),
            GroupState::OnRequest
        );
        assert_eq!(
            loadout.effective_group_state("decks"),
            GroupState::Included,
            "first profile's Included must beat second profile's Off"
        );
        // Unlisted groups default to Off.
        assert_eq!(loadout.effective_group_state("sandbox"), GroupState::Off);
        assert_eq!(loadout.effective_group_state("setup"), GroupState::Off);

        // `never:` ALWAYS wins over stacked profiles and tools_extra (except base floor).
        assert_eq!(loadout.effective_group_state("browser"), GroupState::Off);
        assert!(!loadout.is_native_tool_callable("browser_open"));
        assert!(!loadout.is_native_tool_callable("write_file"));
        assert!(loadout.is_native_tool_callable("read_file"));
        assert!(loadout.is_native_tool_callable("code_find"));
        assert!(loadout.is_native_tool_callable("code_map"));

        // Skills union across stacked profiles.
        assert!(loadout.is_skill_allowed("rust"));
        assert!(loadout.is_skill_allowed("sql"));
        assert!(!loadout.is_skill_allowed("unrelated"));

        // MCP union minus `never:`.
        assert!(loadout.is_mcp_server_callable("github"));
        assert!(!loadout.is_mcp_server_callable("grafana"));
        assert!(!loadout.is_mcp_server_callable("unlisted"));

        // Base floor is ALWAYS included and cannot be removed by `never:`.
        for base in BASE_TOOLS {
            assert!(
                loadout.is_native_tool_callable(base),
                "base tool `{base}` must always be included"
            );
        }
        // Knowledge WRITE / harness setup tools are NOT in base.
        assert!(!loadout.is_native_tool_callable("knowledge_put"));
        assert!(!loadout.is_native_tool_callable("knowledge_delete"));
        assert!(!loadout.is_native_tool_callable("add_skill"));
        assert!(!loadout.is_native_tool_callable("add_mcp_server"));

        delete_profile(&tmp, "alpha").unwrap();
        let after_del = list_profiles(&tmp).unwrap();
        assert_eq!(after_del.len(), BUILTIN_PROFILES.len() + 1);
        assert!(!after_del.iter().any(|p| p.name == "alpha"));
        assert!(after_del.iter().any(|p| p.name == "beta"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_never_overrides_tools_extra_for_server_and_wildcard() {
        let base_profile = Profile {
            name: "mcp-test".into(),
            description: None,
            groups: BTreeMap::new(),
            skills: vec![],
            mcp: vec!["mcp:github".into(), "mcp:linear".into()],
            tools: vec!["profile_mcp_tool".into()],
        };

        // 1. `never: ["mcp:github"]` MUST block MCP tools from `github` even when listed in
        //    `tools_extra` (bare name or `<server>__<tool>` prefixed name) or `profile.tools`.
        let server_never = resolve_profiles(
            std::slice::from_ref(&base_profile),
            &["list_issues".into(), "github__create_issue".into()],
            &["mcp:github".into()],
            1_700_000_000_000,
        )
        .unwrap();
        assert!(!server_never.is_mcp_server_callable("github"));
        assert!(
            !server_never.is_mcp_tool_callable("github", "list_issues"),
            "bare MCP tool in tools_extra must be refused under never: [mcp:github]"
        );
        assert!(
            !server_never.is_mcp_tool_callable("github", "github__create_issue"),
            "prefixed MCP tool in tools_extra must be refused under never: [mcp:github]"
        );
        assert!(
            !server_never.is_mcp_tool_callable("github", "profile_mcp_tool"),
            "MCP tool in profile.tools must be refused under never: [mcp:github]"
        );
        assert!(
            server_never
                .mcp_tool_refusal("github", "list_issues")
                .is_some_and(|r| r.contains("never")),
            "refusal should cite `never` list"
        );
        assert!(
            !server_never.extra_tools.contains("github__create_issue"),
            "prefixed MCP tool from never_mcp server should be stripped from extra_tools"
        );
        // Unrelated allowed MCP server stays callable.
        assert!(server_never.is_mcp_server_callable("linear"));
        assert!(server_never.is_mcp_tool_callable("linear", "list_issues"));

        // 2. `never: ["mcp:*"]` MUST record `never_all_mcp` and refuse every MCP tool,
        //    even when listed in `tools_extra` or `profile.tools`.
        let wildcard_never = resolve_profiles(
            &[base_profile],
            &["list_issues".into(), "linear__create_ticket".into()],
            &["mcp:*".into()],
            1_700_000_000_000,
        )
        .unwrap();
        assert!(wildcard_never.never_all_mcp);
        assert!(!wildcard_never.is_mcp_server_callable("github"));
        assert!(!wildcard_never.is_mcp_server_callable("linear"));
        assert!(
            !wildcard_never.is_mcp_tool_callable("linear", "list_issues"),
            "bare MCP tool in tools_extra must be refused under never: [mcp:*]"
        );
        assert!(
            !wildcard_never.is_mcp_tool_callable("linear", "linear__create_ticket"),
            "prefixed MCP tool in tools_extra must be refused under never: [mcp:*]"
        );
        assert!(
            !wildcard_never.is_mcp_tool_callable("linear", "profile_mcp_tool"),
            "MCP tool in profile.tools must be refused under never: [mcp:*]"
        );
        assert!(
            !wildcard_never.extra_tools.contains("linear__create_ticket"),
            "prefixed MCP tool should be stripped from extra_tools under never: [mcp:*]"
        );
    }

    #[test]
    fn subagent_intersect_refuses_mcp_extra_tools_when_parent_mcp_empty() {
        // Parent has `other: included` and `mcp: []` (no MCP access at all).
        let parent_profile = Profile {
            name: "parent".into(),
            description: None,
            groups: BTreeMap::from([("other".into(), GroupState::Included)]),
            skills: vec![],
            mcp: vec![],
            tools: vec![],
        };
        let parent = resolve_profiles(&[parent_profile], &[], &[], 1_000).unwrap();
        assert_eq!(parent.effective_group_state("other"), GroupState::Included);
        assert!(!parent.is_mcp_server_callable("github"));

        // Child has `other: off` and tries to pull in MCP tools via `tools_extra`
        // (both `<server>__<tool>` prefixed and bare MCP tool names).
        let child_profile = Profile {
            name: "child".into(),
            description: None,
            groups: BTreeMap::new(),
            skills: vec![],
            mcp: vec![],
            tools: vec![],
        };
        let child = resolve_profiles(
            &[child_profile],
            &["github__create_issue".into(), "list_issues".into()],
            &[],
            1_000,
        )
        .unwrap();

        let effective = parent.intersect(&child, 2_000);
        assert!(
            !effective.is_mcp_tool_callable("github", "github__create_issue"),
            "prefixed MCP tool in child tools_extra must be refused when parent has mcp: []"
        );
        assert!(
            !effective.is_mcp_tool_callable("github", "list_issues"),
            "bare MCP tool in child tools_extra must be refused when parent has mcp: []"
        );
        assert!(
            effective
                .mcp_tool_refusal("github", "list_issues")
                .is_some(),
            "mcp_tool_refusal must return a reason"
        );

        // When parent allows `mcp: ["github"]` (and NOT `slack`), child's single MCP tool
        // in tools_extra is allowed on `github` and refused on `slack`.
        let parent_gh = resolve_profiles(
            &[Profile {
                name: "parent-gh".into(),
                description: None,
                groups: BTreeMap::from([("other".into(), GroupState::Included)]),
                skills: vec![],
                mcp: vec!["mcp:github".into()],
                tools: vec![],
            }],
            &[],
            &[],
            1_000,
        )
        .unwrap();
        let eff_gh = parent_gh.intersect(&child, 2_000);
        assert!(eff_gh.is_mcp_tool_callable("github", "github__create_issue"));
        assert!(eff_gh.is_mcp_tool_callable("github", "list_issues"));
        assert!(!eff_gh.is_mcp_tool_callable("slack", "list_issues"));
    }

    #[test]
    fn editing_and_duplicating_builtin_preserves_shipped_definition() {
        let tmp =
            std::env::temp_dir().join(format!("theuth-prof-builtin-edit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let shipped_before = builtin_profile("coding").expect("coding built-in exists");
        assert_eq!(
            shipped_before.groups.get("browser"),
            Some(&GroupState::OnRequest)
        );
        assert_eq!(load_profile(&tmp, "coding").unwrap(), shipped_before);

        // Before any edits, `list_profile_entries` marks coding as Builtin.
        let initial_entries = list_profile_entries(&tmp).unwrap();
        let coding_entry = initial_entries
            .iter()
            .find(|e| e.profile.name == "coding")
            .unwrap();
        assert!(coding_entry.builtin);
        assert_eq!(coding_entry.source, ProfileSource::Builtin);

        // Deleting an unedited built-in is refused (no user copy exists).
        assert!(delete_profile(&tmp, "coding").is_err());

        // 1. Edit the built-in via `put_profile` on its id -> creates user copy on disk.
        let mut edited = shipped_before.clone();
        edited.description = Some("My custom coding copy".into());
        edited.groups.insert("browser".into(), GroupState::Included);
        edited.groups.insert("display".into(), GroupState::Included);
        put_profile(&tmp, edited.clone()).unwrap();

        // Effective profile reflects user copy, marked `builtin: true, source: User`.
        let loaded_edited = load_profile(&tmp, "coding").unwrap();
        assert_eq!(
            loaded_edited.description.as_deref(),
            Some("My custom coding copy")
        );
        assert_eq!(
            loaded_edited.groups.get("browser"),
            Some(&GroupState::Included)
        );
        let after_edit_entries = list_profile_entries(&tmp).unwrap();
        let coding_after_edit = after_edit_entries
            .iter()
            .find(|e| e.profile.name == "coding")
            .unwrap();
        assert!(coding_after_edit.builtin);
        assert_eq!(coding_after_edit.source, ProfileSource::User);

        // Re-reading the shipped definition MUST be byte-for-byte identical to before.
        assert_eq!(
            builtin_profile("coding").unwrap(),
            shipped_before,
            "editing a built-in must never mutate the shipped definition"
        );

        // 2. Duplicate the built-in under a new name -> user profile, shipped untouched.
        let mut dup = shipped_before.clone();
        dup.name = "coding-custom".into();
        dup.groups.insert("decks".into(), GroupState::Included);
        put_profile(&tmp, dup).unwrap();
        let after_dup_entries = list_profile_entries(&tmp).unwrap();
        let dup_entry = after_dup_entries
            .iter()
            .find(|e| e.profile.name == "coding-custom")
            .unwrap();
        assert!(!dup_entry.builtin);
        assert_eq!(dup_entry.source, ProfileSource::User);
        assert_eq!(
            builtin_profile("coding").unwrap(),
            shipped_before,
            "duplicating a built-in must never mutate the shipped definition"
        );

        // 3. Deleting the user copy restores visibility of the shipped built-in.
        delete_profile(&tmp, "coding").unwrap();
        assert_eq!(load_profile(&tmp, "coding").unwrap(), shipped_before);
        let restored_entries = list_profile_entries(&tmp).unwrap();
        let coding_restored = restored_entries
            .iter()
            .find(|e| e.profile.name == "coding")
            .unwrap();
        assert!(coding_restored.builtin);
        assert_eq!(coding_restored.source, ProfileSource::Builtin);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn yml_extension_is_neither_listed_nor_loaded() {
        let tmp = crate::test_dir("profiles-yml-ignored");
        let dir = profiles_dir(tmp.path());
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(
            dir.join("ignored-ext.yml"),
            "name: ignored-ext\ngroups:\n  files: included\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("valid-ext.yaml"),
            "name: valid-ext\ngroups:\n  files: included\n",
        )
        .unwrap();

        let listed: BTreeSet<String> = list_profiles(tmp.path())
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert!(listed.contains("valid-ext"));
        assert!(!listed.contains("ignored-ext"));
        assert!(load_profile(tmp.path(), "valid-ext").is_ok());
        assert!(load_profile(tmp.path(), "ignored-ext").is_err());
    }

    #[test]
    fn root_theuth_desk_refuses_narrowing_owner_chat_allows_profiles() {
        let tmp = crate::test_dir("profiles-subject-policy");

        // Root `theuth` desk is always pinned to Everything.
        let root_err = resolve_for_subject(
            tmp.path(),
            SessionSubject::RootTheuth,
            Some(&["coding".into()]),
            &[],
            &[],
            1_000,
        )
        .unwrap_err();
        assert!(
            root_err.contains("root theuth desk") && root_err.contains("Everything"),
            "root theuth desk narrowing must be refused, got: {root_err}"
        );
        assert!(
            resolve_for_subject(
                tmp.path(),
                SessionSubject::RootTheuth,
                None,
                &[],
                &[],
                1_000
            )
            .unwrap()
            .is_everything
        );

        // Owner chat with no choice resolves to Everything.
        assert!(
            resolve_for_subject(tmp.path(), SessionSubject::OwnerChat, None, &[], &[], 1_000)
                .unwrap()
                .is_everything
        );

        // Owner chat with an explicit profile narrows to that profile.
        let coding = resolve_for_subject(
            tmp.path(),
            SessionSubject::OwnerChat,
            Some(&["coding".into()]),
            &[],
            &[],
            1_000,
        )
        .expect("owner chat must accept chosen profiles");
        assert!(!coding.is_everything);
        assert_eq!(coding.profiles, vec!["coding".to_owned()]);
        assert_eq!(coding.effective_group_state("files"), GroupState::Included);
        assert_eq!(coding.effective_group_state("setup"), GroupState::Off);
    }
}
