//! Unified effective tool-state resolution for sessions and new-chat drafts.
//!
//! Single source of truth shared between `ToolRegistry` dispatch/listing (`is_hidden`,
//! `is_group_hidden`, `GetEffectiveLoadout`) and the `session_effective_tools` RPC:
//!
//! Precedence (lowest to highest):
//! 1. Profile stack (`SessionLoadout` — `Included`, `OnRequest`, `Off`, plus `BASE_TOOLS` floor)
//! 2. Per-session overrides (`sessions.hidden_tools` — `tcat:<cat>`, then explicit `cat:<group>` /
//!    `on:cat:<group>` / `ask:cat:<group>` / `mcp:<server>` / `on:mcp:<server>` / `ask:mcp:<server>`)
//! 3. Harness-wide off (`tools.builtins.disabled`, MCP `Gate::Off` / `McpState::Off`) and
//!    agent `never:` rules (which always win, except `BASE_TOOLS` cannot be removed by `never:`).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::builtins::{self, BUILTIN_CATEGORY_PREFIX, CATEGORIES};
use crate::categories::{self, TOOL_CATEGORY_PREFIX};
use crate::mcp::{McpServer, McpState};
use crate::profiles::{self, GroupState, SessionLoadout};
use crate::registry::{MCP_SERVER_HIDE_PREFIX, mcp_server_key};
use crate::{Gate, ToolSource, ToolSpec};

/// Per-session override key prefix that turns a builtin group ON (`on:cat:<group>`),
/// overriding `tcat:<category>` hides and profile `Off`/`OnRequest` states.
pub const ON_GROUP_PREFIX: &str = "on:cat:";
/// Per-session override key prefix that sets a builtin group to ON REQUEST (`ask:cat:<group>`).
pub const ASK_GROUP_PREFIX: &str = "ask:cat:";
/// Per-session override key prefix that turns an MCP server ON (`on:mcp:<server>`).
pub const ON_MCP_PREFIX: &str = "on:mcp:";
/// Per-session override key prefix that sets an MCP server to ON REQUEST (`ask:mcp:<server>`).
pub const ASK_MCP_PREFIX: &str = "ask:mcp:";
/// Per-session override key prefix that turns a single tool ON (`on:tool:<name>`).
pub const ON_TOOL_PREFIX: &str = "on:tool:";

/// Per-session override key turning builtin group `id` ON.
#[must_use]
pub fn on_group_key(id: &str) -> String {
    format!("{ON_GROUP_PREFIX}{id}")
}

/// Per-session override key setting builtin group `id` to ON REQUEST.
#[must_use]
pub fn ask_group_key(id: &str) -> String {
    format!("{ASK_GROUP_PREFIX}{id}")
}

/// Per-session override key turning MCP server `server` ON.
#[must_use]
pub fn on_mcp_key(server: &str) -> String {
    format!("{ON_MCP_PREFIX}{server}")
}

/// Per-session override key setting MCP server `server` to ON REQUEST.
#[must_use]
pub fn ask_mcp_key(server: &str) -> String {
    format!("{ASK_MCP_PREFIX}{server}")
}

/// Per-session override key turning single tool `tool` ON.
#[must_use]
pub fn on_tool_key(tool: &str) -> String {
    format!("{ON_TOOL_PREFIX}{tool}")
}

/// Target kind for `set_session_tool_override`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ToolOverrideKind {
    /// A canonical builtin tool group (e.g. `"shell"`, `"files"`).
    Group,
    /// An MCP server by bare name (e.g. `"kubernetes"`).
    Mcp,
    /// A high-level tool category (e.g. `"engineering"`).
    Category,
}

/// Why a tool group or MCP server has its current effective state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ToolEffectiveReason {
    /// Set by the session's active profile stack (including `Everything`).
    Profile,
    /// Not included by the session's active profile stack.
    NotInProfile,
    /// Turned on by a per-session override for this chat.
    YouOn,
    /// Turned off by a per-session override for this chat.
    YouOff,
    /// Set to on-request ("Ask") by a per-session override for this chat.
    YouAsk,
    /// Unremovable base tool floor (always on; cannot be flipped here).
    AlwaysOn,
    /// Disabled harness-wide (Settings / `never:` list); cannot be flipped here.
    OffEverywhere,
}

/// Aggregate toggle state of a high-level category header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CategorySwitchState {
    /// Every flippable group in this category is `Included` (and at least one group is on).
    On,
    /// Every flippable group in this category is `Off`.
    Off,
    /// Mix of states across the category's groups.
    Mixed,
}

/// Inputs for previewing effective tool state on a not-yet-created draft chat (`session == None`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct DraftToolsInput {
    /// Selected profile names for the draft (`None` = Everything, `Some([])` = base floor only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub profiles: Option<Vec<String>>,
    /// Optional extra groups/tools added on top of `profiles`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tools_extra: Vec<String>,
    /// Optional groups/tools unconditionally disabled (`never:`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub never: Vec<String>,
    /// Active override keys in the draft (same format as `sessions.hidden_tools`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub overrides: Vec<String>,
    /// Default-disabled `tcat:` keys explicitly cleared in the draft.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub unhidden: Vec<String>,
}

/// One builtin tool group row inside a category section.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EffectiveGroupRow {
    /// Canonical builtin group id (e.g. `"shell"`, `"files"`).
    pub id: String,
    /// Display label (e.g. `"Shell and jobs"`).
    pub label: String,
    /// One-line description.
    pub description: String,
    /// Registered native tool names in this group, sorted.
    pub tools: Vec<String>,
    /// Number of registered native tools in this group.
    pub tool_count: u32,
    /// Final effective state after profile stack, session overrides, and harness-wide off/never.
    pub effective_state: GroupState,
    /// Baseline state from the profile stack alone (before session overrides).
    pub profile_state: GroupState,
    /// Why this row has `effective_state`.
    pub reason: ToolEffectiveReason,
    /// True when fixed by Settings / `never:` / base floor and not flippable here.
    pub locked: bool,
    /// True when a per-session override caused this row's effective state.
    pub changed: bool,
}

/// One high-level category section containing its builtin tool groups.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EffectiveCategorySection {
    /// Stable category id (e.g. `"engineering"`).
    pub id: String,
    /// Display name (e.g. `"Engineering"`).
    pub label: String,
    /// One-line summary.
    pub description: String,
    /// Builtin group rows belonging to this category, in display order.
    pub groups: Vec<EffectiveGroupRow>,
    /// Number of groups in this section with `effective_state == Included`.
    pub on_count: u32,
    /// Total number of groups in this section.
    pub total_count: u32,
    /// Aggregate state of the section header's all-on / all-off switch.
    pub switch_state: CategorySwitchState,
}

/// One MCP server row in the MCP servers section.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EffectiveMcpRow {
    /// Bare MCP server name.
    pub name: String,
    /// True when the server is currently running (`connected && state == Running`).
    pub running: bool,
    /// Runtime state of the MCP server on the engine.
    pub server_state: McpState,
    /// Registered tool names on this server, sorted.
    pub tools: Vec<String>,
    /// Number of tools exposed by this server.
    pub tool_count: u32,
    /// Final effective state (`Included`, `OnRequest`, `Off`).
    pub effective_state: GroupState,
    /// Baseline state from the profile stack alone.
    pub profile_state: GroupState,
    /// Why this server has `effective_state`.
    pub reason: ToolEffectiveReason,
    /// True when disabled harness-wide (`gate == Off` / `never:`) and not flippable here.
    pub locked: bool,
    /// True when a per-session override caused this server's effective state.
    pub changed: bool,
}

/// Complete effective tool state for a live session or draft chat, computed by the engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SessionEffectiveTools {
    /// Session id (`None` for a new-chat draft preview).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// Stacked profile names (empty when running on unrestricted `Everything`).
    pub profiles: Vec<String>,
    /// True when the session/draft runs on unrestricted `Everything`.
    pub is_everything: bool,
    /// True when the chat already has at least one message (tool changes invalidate prompt cache).
    pub has_messages: bool,
    /// Count of rows (builtin groups + MCP servers) currently overridden from the profile baseline.
    pub changes_count: u32,
    /// High-level category sections with their builtin groups, in display order.
    pub categories: Vec<EffectiveCategorySection>,
    /// Configured MCP servers with their effective states, sorted by name.
    pub mcp_servers: Vec<EffectiveMcpRow>,
    /// Count of MCP servers with `effective_state == Included`.
    pub mcp_on_count: u32,
    /// Total count of configured MCP servers.
    pub mcp_total_count: u32,
    /// Total callable tools currently ON (native + MCP + plugin).
    pub tools_on: u32,
    /// Total tools currently ON REQUEST (in `OnRequest` groups/servers).
    pub tools_on_request: u32,
    /// Estimated request size in tokens, measured from an assembled request.
    pub token_size: u64,
    /// Model id whose bytes-per-token ratio was used for `token_size`.
    pub token_model: String,
}

/// Per-session override matched in a session's hidden/override chain for a builtin group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupOverride {
    /// Explicit `on:cat:<group>` override.
    On,
    /// Explicit `ask:cat:<group>` override.
    Ask,
    /// Explicit `cat:<group>` (or legacy alias) hide.
    OffByGroup,
    /// Covered by a high-level `tcat:<category>` hide.
    OffByCategory,
    /// No session override applies.
    None,
}

/// Per-session override matched in a session's hidden/override chain for an MCP server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpOverride {
    /// Explicit `on:mcp:<server>` override.
    On,
    /// Explicit `ask:mcp:<server>` override.
    Ask,
    /// Explicit `mcp:<server>` hide.
    OffByServer,
    /// Covered by an assigned high-level `tcat:<category>` hide.
    OffByCategory,
    /// No session override applies.
    None,
}

/// Resolved effective state and provenance for one builtin group or MCP server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedEntryState {
    /// Final effective state.
    pub effective_state: GroupState,
    /// Baseline profile state (before session overrides).
    pub profile_state: GroupState,
    /// Provenance reason tag.
    pub reason: ToolEffectiveReason,
    /// Whether locked by harness-wide settings / `never:` / base floor.
    pub locked: bool,
    /// Whether overridden by a per-session change.
    pub changed: bool,
}

/// Inspect a session's hidden/override chain (nearest first) for a builtin group `group_id`.
///
/// Explicit per-group keys (`on:cat:<g>`, `ask:cat:<g>`, `cat:<g>`) take precedence over
/// a covering `tcat:<category>` key so turning a category off and then one group back on works.
#[must_use]
pub fn group_override_in_chain(
    chain: &[&HashSet<String>],
    group_id: &str,
    cat_id: &str,
) -> GroupOverride {
    if chain.is_empty() {
        return GroupOverride::None;
    }
    let on_key = on_group_key(group_id);
    let ask_key = ask_group_key(group_id);
    for set in chain {
        if set.contains(&on_key) {
            return GroupOverride::On;
        }
        if set.contains(&ask_key) {
            return GroupOverride::Ask;
        }
        if builtins::set_hides_group(set, group_id) {
            return GroupOverride::OffByGroup;
        }
    }
    if group_id == "interaction" {
        let comms = categories::tool_category_key("comms");
        let harness = categories::tool_category_key("harness");
        if chain.iter().any(|s| s.contains(&comms)) && chain.iter().any(|s| s.contains(&harness)) {
            return GroupOverride::OffByCategory;
        }
        return GroupOverride::None;
    }
    let tcat = categories::tool_category_key(cat_id);
    if chain.iter().any(|s| s.contains(&tcat)) {
        return GroupOverride::OffByCategory;
    }
    GroupOverride::None
}

/// Inspect a session's hidden/override chain (nearest first) for an MCP server `bare_server`.
#[must_use]
pub fn mcp_override_in_chain(
    chain: &[&HashSet<String>],
    bare_server: &str,
    assigned_cat: Option<&str>,
) -> McpOverride {
    if chain.is_empty() {
        return McpOverride::None;
    }
    let on_key = on_mcp_key(bare_server);
    let ask_key = ask_mcp_key(bare_server);
    let off_key = mcp_server_key(bare_server);
    for set in chain {
        if set.contains(&on_key) {
            return McpOverride::On;
        }
        if set.contains(&ask_key) {
            return McpOverride::Ask;
        }
        if set.contains(&off_key) {
            return McpOverride::OffByServer;
        }
    }
    if let Some(cat) = assigned_cat {
        let tcat = categories::tool_category_key(cat);
        if chain.iter().any(|s| s.contains(&tcat)) {
            return McpOverride::OffByCategory;
        }
    }
    McpOverride::None
}

/// Whether a single native tool has an explicit per-tool override in `chain` (`on:tool:<name>`
/// or plain `<name>`).
#[must_use]
pub fn single_tool_override_in_chain(chain: &[&HashSet<String>], tool_name: &str) -> Option<bool> {
    if chain.is_empty() {
        return None;
    }
    let on_key = on_tool_key(tool_name);
    for set in chain {
        if set.contains(&on_key) {
            return Some(true);
        }
        if set.contains(tool_name) {
            return Some(false);
        }
    }
    None
}

/// Resolve the effective state and provenance reason of a builtin tool group.
#[must_use]
pub fn resolve_group_state(
    group_id: &str,
    cat_id: &str,
    group_tools: &[String],
    builtins_disabled: &HashSet<String>,
    loadout: Option<&SessionLoadout>,
    chain: &[&HashSet<String>],
) -> ResolvedEntryState {
    let all_base = !group_tools.is_empty() && group_tools.iter().all(|t| profiles::is_base_tool(t));
    let harness_off = builtins::set_hides_group(builtins_disabled, group_id)
        || (!group_tools.is_empty()
            && group_tools
                .iter()
                .all(|t| builtins::set_hides_tool(builtins_disabled, t, group_id)));
    let never_off =
        !all_base && loadout.is_some_and(|l| !l.is_everything && l.never_groups.contains(group_id));

    let profile_state = match loadout {
        None => GroupState::Included,
        Some(l) if l.is_everything => GroupState::Included,
        Some(_) if all_base => GroupState::Included,
        Some(l) => l.effective_group_state(group_id),
    };

    if harness_off || never_off {
        return ResolvedEntryState {
            effective_state: GroupState::Off,
            profile_state: if never_off {
                GroupState::Off
            } else {
                profile_state
            },
            reason: ToolEffectiveReason::OffEverywhere,
            locked: true,
            changed: false,
        };
    }

    let ov = group_override_in_chain(chain, group_id, cat_id);
    // Also detect when every registered tool in the group was individually hidden.
    let all_individually_hidden = matches!(ov, GroupOverride::None)
        && !group_tools.is_empty()
        && group_tools
            .iter()
            .all(|t| single_tool_override_in_chain(chain, t) == Some(false));

    match ov {
        GroupOverride::On => ResolvedEntryState {
            effective_state: GroupState::Included,
            profile_state,
            reason: ToolEffectiveReason::YouOn,
            locked: false,
            changed: true,
        },
        GroupOverride::Ask => ResolvedEntryState {
            effective_state: GroupState::OnRequest,
            profile_state,
            reason: ToolEffectiveReason::YouAsk,
            locked: false,
            changed: true,
        },
        GroupOverride::OffByGroup | GroupOverride::OffByCategory => {
            let changed = profile_state != GroupState::Off;
            ResolvedEntryState {
                effective_state: GroupState::Off,
                profile_state,
                reason: if changed {
                    ToolEffectiveReason::YouOff
                } else {
                    ToolEffectiveReason::NotInProfile
                },
                locked: false,
                changed,
            }
        }
        GroupOverride::None if all_individually_hidden => {
            let changed = profile_state != GroupState::Off;
            ResolvedEntryState {
                effective_state: GroupState::Off,
                profile_state,
                reason: if changed {
                    ToolEffectiveReason::YouOff
                } else {
                    ToolEffectiveReason::NotInProfile
                },
                locked: false,
                changed,
            }
        }
        GroupOverride::None => {
            if all_base {
                ResolvedEntryState {
                    effective_state: GroupState::Included,
                    profile_state: GroupState::Included,
                    reason: ToolEffectiveReason::AlwaysOn,
                    locked: true,
                    changed: false,
                }
            } else {
                match profile_state {
                    GroupState::Included | GroupState::OnRequest => ResolvedEntryState {
                        effective_state: profile_state,
                        profile_state,
                        reason: ToolEffectiveReason::Profile,
                        locked: false,
                        changed: false,
                    },
                    GroupState::Off => ResolvedEntryState {
                        effective_state: GroupState::Off,
                        profile_state: GroupState::Off,
                        reason: ToolEffectiveReason::NotInProfile,
                        locked: false,
                        changed: false,
                    },
                }
            }
        }
    }
}

/// Resolve the effective state and provenance reason of an MCP server.
#[must_use]
pub fn resolve_mcp_state(
    server_name: &str,
    gate: Option<Gate>,
    server_state: McpState,
    assigned_cat: Option<&str>,
    server_tools: &[String],
    loadout: Option<&SessionLoadout>,
    chain: &[&HashSet<String>],
) -> ResolvedEntryState {
    let harness_off = gate == Some(Gate::Off) || server_state == McpState::Off;
    let never_off = loadout.is_some_and(|l| {
        !l.is_everything && (l.never_all_mcp || l.never_mcp.contains(server_name))
    });

    let profile_state = match loadout {
        None => GroupState::Included,
        Some(l) if l.is_everything => GroupState::Included,
        Some(l) if l.is_mcp_server_callable(server_name) => GroupState::Included,
        Some(_) => GroupState::Off,
    };

    if harness_off || never_off {
        return ResolvedEntryState {
            effective_state: GroupState::Off,
            profile_state: if never_off {
                GroupState::Off
            } else {
                profile_state
            },
            reason: ToolEffectiveReason::OffEverywhere,
            locked: true,
            changed: false,
        };
    }

    let ov = mcp_override_in_chain(chain, server_name, assigned_cat);
    let all_individually_hidden = matches!(ov, McpOverride::None)
        && !server_tools.is_empty()
        && server_tools
            .iter()
            .all(|t| single_tool_override_in_chain(chain, t) == Some(false));

    match ov {
        McpOverride::On => ResolvedEntryState {
            effective_state: GroupState::Included,
            profile_state,
            reason: ToolEffectiveReason::YouOn,
            locked: false,
            changed: true,
        },
        McpOverride::Ask => ResolvedEntryState {
            effective_state: GroupState::OnRequest,
            profile_state,
            reason: ToolEffectiveReason::YouAsk,
            locked: false,
            changed: true,
        },
        McpOverride::OffByServer | McpOverride::OffByCategory => {
            let changed = profile_state != GroupState::Off;
            ResolvedEntryState {
                effective_state: GroupState::Off,
                profile_state,
                reason: if changed {
                    ToolEffectiveReason::YouOff
                } else {
                    ToolEffectiveReason::NotInProfile
                },
                locked: false,
                changed,
            }
        }
        McpOverride::None if all_individually_hidden => {
            let changed = profile_state != GroupState::Off;
            ResolvedEntryState {
                effective_state: GroupState::Off,
                profile_state,
                reason: if changed {
                    ToolEffectiveReason::YouOff
                } else {
                    ToolEffectiveReason::NotInProfile
                },
                locked: false,
                changed,
            }
        }
        McpOverride::None => match profile_state {
            GroupState::Included | GroupState::OnRequest => ResolvedEntryState {
                effective_state: profile_state,
                profile_state,
                reason: ToolEffectiveReason::Profile,
                locked: false,
                changed: false,
            },
            GroupState::Off => ResolvedEntryState {
                effective_state: GroupState::Off,
                profile_state: GroupState::Off,
                reason: ToolEffectiveReason::NotInProfile,
                locked: false,
                changed: false,
            },
        },
    }
}

/// Output of computing effective tool state inside `ToolRegistry`, before agent-side
/// token measurement (`token_size` / `token_model`) and `has_messages` are filled in.
#[derive(Clone, Debug, kameo::Reply)]
pub struct ComputedEffectiveTools {
    /// Populated wire DTO (`token_size = 0`, `has_messages = false`; filled by the agent caller).
    pub view: SessionEffectiveTools,
    /// Effective [`SessionLoadout`] matching `view`, ready for `assemble_profile_request`.
    pub effective_loadout: SessionLoadout,
    /// Full `(ToolSpec, ToolSource)` catalog filtered to non-harness-disabled tools so
    /// `assemble_profile_request` measures the exact tool set this session gets.
    pub callable_catalog: Vec<(ToolSpec, ToolSource)>,
}

/// Compute `CategorySwitchState` from a section's group rows.
#[must_use]
pub fn category_switch_state(groups: &[EffectiveGroupRow]) -> CategorySwitchState {
    let flippable: Vec<&EffectiveGroupRow> = groups.iter().filter(|g| !g.locked).collect();
    if flippable.is_empty() {
        return if groups
            .iter()
            .any(|g| g.effective_state == GroupState::Included)
        {
            CategorySwitchState::On
        } else {
            CategorySwitchState::Off
        };
    }
    if flippable
        .iter()
        .all(|g| g.effective_state == GroupState::Included)
    {
        CategorySwitchState::On
    } else if flippable
        .iter()
        .all(|g| g.effective_state == GroupState::Off)
    {
        CategorySwitchState::Off
    } else {
        CategorySwitchState::Mixed
    }
}

/// Assemble a [`ComputedEffectiveTools`] snapshot from registry state, a baseline `loadout`,
/// override chain, and configured MCP server statuses.
#[allow(clippy::too_many_arguments)]
pub fn compute_effective_tools(
    session: Option<SessionId>,
    loadout: Option<&SessionLoadout>,
    chain: &[&HashSet<String>],
    builtins_disabled: &HashSet<String>,
    categories_cfg: &categories::ToolCategoriesConfig,
    catalog: &[(ToolSpec, ToolSource)],
    mcp_servers_info: &[McpServer],
) -> ComputedEffectiveTools {
    // Index registered native tools by builtin group id.
    let mut native_by_group: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    let mut mcp_registered_tools: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (spec, source) in catalog {
        match source {
            ToolSource::Native { .. } => {
                let g = builtins::category_of(&spec.name);
                native_by_group
                    .entry(g)
                    .or_default()
                    .push(spec.name.clone());
            }
            ToolSource::Mcp { server, .. } => {
                mcp_registered_tools
                    .entry(server.clone())
                    .or_default()
                    .push(spec.name.clone());
            }
            ToolSource::Plugin { .. } => {}
        }
    }
    for list in native_by_group.values_mut() {
        list.sort();
    }
    for list in mcp_registered_tools.values_mut() {
        list.sort();
    }

    // Resolve every non-empty builtin group and place it under its high-level category.
    let mut groups_by_cat: BTreeMap<String, Vec<EffectiveGroupRow>> = BTreeMap::new();
    let mut effective_group_states: BTreeMap<String, GroupState> = BTreeMap::new();
    let mut changes_count: u32 = 0;

    for cat_def in CATEGORIES {
        let cat_id = categories::default_category_for_group(cat_def.id);
        let tools_in_group = native_by_group.remove(cat_def.id).unwrap_or_default();
        let resolved = resolve_group_state(
            cat_def.id,
            cat_id,
            &tools_in_group,
            builtins_disabled,
            loadout,
            chain,
        );
        effective_group_states.insert(cat_def.id.to_owned(), resolved.effective_state);
        if tools_in_group.is_empty() {
            continue;
        }
        if resolved.changed {
            changes_count += 1;
        }
        let tool_count = u32::try_from(tools_in_group.len()).unwrap_or(u32::MAX);
        groups_by_cat
            .entry(cat_id.to_owned())
            .or_default()
            .push(EffectiveGroupRow {
                id: cat_def.id.to_owned(),
                label: cat_def.label.to_owned(),
                description: cat_def.description.to_owned(),
                tools: tools_in_group,
                tool_count,
                effective_state: resolved.effective_state,
                profile_state: resolved.profile_state,
                reason: resolved.reason,
                locked: resolved.locked,
                changed: resolved.changed,
            });
    }

    // Build category sections in canonical display order (plus any custom categories that have groups).
    let mut sections: Vec<EffectiveCategorySection> = Vec::new();
    for def in categories::DEFAULT_CATEGORIES {
        let Some(groups) = groups_by_cat.remove(def.id) else {
            continue;
        };
        if groups.is_empty() {
            continue;
        }
        let on_count = groups
            .iter()
            .filter(|g| g.effective_state == GroupState::Included)
            .count();
        let total_count = groups.len();
        let switch_state = category_switch_state(&groups);
        sections.push(EffectiveCategorySection {
            id: def.id.to_owned(),
            label: def.label.to_owned(),
            description: def.description.to_owned(),
            groups,
            on_count: u32::try_from(on_count).unwrap_or(u32::MAX),
            total_count: u32::try_from(total_count).unwrap_or(u32::MAX),
            switch_state,
        });
    }
    for custom in &categories_cfg.custom {
        let Some(groups) = groups_by_cat.remove(&custom.id) else {
            continue;
        };
        if groups.is_empty() {
            continue;
        }
        let on_count = groups
            .iter()
            .filter(|g| g.effective_state == GroupState::Included)
            .count();
        let total_count = groups.len();
        let switch_state = category_switch_state(&groups);
        sections.push(EffectiveCategorySection {
            id: custom.id.clone(),
            label: custom.label.clone(),
            description: custom.description.clone(),
            groups,
            on_count: u32::try_from(on_count).unwrap_or(u32::MAX),
            total_count: u32::try_from(total_count).unwrap_or(u32::MAX),
            switch_state,
        });
    }

    // Merge configured MCP servers (from Mcp actor) with any MCP servers registered in ToolRegistry
    // (covers tests where MCP_ACTOR is not started).
    let mut mcp_by_name: BTreeMap<String, (bool, McpState, Option<Gate>, Vec<String>)> =
        BTreeMap::new();
    for s in mcp_servers_info {
        let mut tool_names: Vec<String> = s
            .tools
            .iter()
            .filter_map(|t| t.registered.clone().or_else(|| Some(t.name.clone())))
            .collect();
        tool_names.sort();
        tool_names.dedup();
        let running = s.connected && s.state == McpState::Running;
        mcp_by_name.insert(s.name.clone(), (running, s.state, s.gate, tool_names));
    }
    for (server, tools_list) in mcp_registered_tools {
        mcp_by_name
            .entry(server)
            .and_modify(|(_, _, _, existing)| {
                if existing.is_empty() {
                    *existing = tools_list.clone();
                }
            })
            .or_insert((true, McpState::Running, None, tools_list));
    }

    let mut mcp_rows: Vec<EffectiveMcpRow> = Vec::with_capacity(mcp_by_name.len());
    let mut effective_mcp_states: BTreeMap<String, GroupState> = BTreeMap::new();
    for (name, (running, server_state, gate, tools_list)) in mcp_by_name {
        let assigned_cat = categories_cfg
            .mcp_assignments
            .get(&name)
            .map(String::as_str);
        let resolved = resolve_mcp_state(
            &name,
            gate,
            server_state,
            assigned_cat,
            &tools_list,
            loadout,
            chain,
        );
        effective_mcp_states.insert(name.clone(), resolved.effective_state);
        if resolved.changed {
            changes_count += 1;
        }
        let tool_count = u32::try_from(tools_list.len()).unwrap_or(u32::MAX);
        mcp_rows.push(EffectiveMcpRow {
            name,
            running,
            server_state,
            tools: tools_list,
            tool_count,
            effective_state: resolved.effective_state,
            profile_state: resolved.profile_state,
            reason: resolved.reason,
            locked: resolved.locked,
            changed: resolved.changed,
        });
    }

    let mcp_on_count = mcp_rows
        .iter()
        .filter(|r| r.effective_state == GroupState::Included)
        .count();
    let mcp_total_count = mcp_rows.len();

    // Count exact callable tools ON and tools ON REQUEST from the live catalog.
    let mut tools_on: u32 = 0;
    let mut tools_on_request: u32 = 0;
    let mut callable_catalog: Vec<(ToolSpec, ToolSource)> = Vec::with_capacity(catalog.len());
    let mut extra_callable_mcp: BTreeSet<String> = BTreeSet::new();

    for (spec, source) in catalog {
        let tool_state = effective_tool_state(
            &spec.name,
            source,
            builtins_disabled,
            categories_cfg,
            loadout,
            chain,
            &effective_group_states,
            &effective_mcp_states,
        );
        match tool_state {
            GroupState::Included => {
                tools_on += 1;
                callable_catalog.push((spec.clone(), source.clone()));
                if let ToolSource::Plugin { name, .. } = source {
                    extra_callable_mcp.insert(crate::mcp::plugin_server_key(name));
                }
            }
            GroupState::OnRequest => {
                tools_on_request += 1;
            }
            GroupState::Off => {}
        }
    }

    // Build an effective SessionLoadout that mirrors the resolved group + MCP states
    // so `assemble_profile_request` measures the exact prompt + tool schemas for this session.
    let mut effective_loadout = build_effective_loadout(
        loadout,
        &effective_group_states,
        &effective_mcp_states,
        builtins_disabled,
    );
    effective_loadout.mcp_servers.extend(extra_callable_mcp);

    let (profiles, is_everything) = match loadout {
        Some(l) => (l.profiles.clone(), l.is_everything),
        None => (Vec::new(), true),
    };

    let view = SessionEffectiveTools {
        session,
        profiles,
        is_everything,
        has_messages: false,
        changes_count,
        categories: sections,
        mcp_servers: mcp_rows,
        mcp_on_count: u32::try_from(mcp_on_count).unwrap_or(u32::MAX),
        mcp_total_count: u32::try_from(mcp_total_count).unwrap_or(u32::MAX),
        tools_on,
        tools_on_request,
        token_size: 0,
        token_model: String::new(),
    };

    ComputedEffectiveTools {
        view,
        effective_loadout,
        callable_catalog,
    }
}

/// Compute the effective state of one registered tool in `catalog`, matching `ToolRegistry::is_hidden`.
#[allow(clippy::too_many_arguments)]
fn effective_tool_state(
    tool_name: &str,
    source: &ToolSource,
    builtins_disabled: &HashSet<String>,
    categories_cfg: &categories::ToolCategoriesConfig,
    loadout: Option<&SessionLoadout>,
    chain: &[&HashSet<String>],
    effective_group_states: &BTreeMap<String, GroupState>,
    effective_mcp_states: &BTreeMap<String, GroupState>,
) -> GroupState {
    match source {
        ToolSource::Native { .. } => {
            let group = builtins::category_of(tool_name);
            if builtins::set_hides_tool(builtins_disabled, tool_name, group) {
                return GroupState::Off;
            }
            if !profiles::is_base_tool(tool_name)
                && loadout.is_some_and(|l| {
                    !l.is_everything
                        && (l.never_tools.contains(tool_name) || l.never_groups.contains(group))
                })
            {
                return GroupState::Off;
            }
            if let Some(on) = single_tool_override_in_chain(chain, tool_name) {
                return if on {
                    GroupState::Included
                } else {
                    GroupState::Off
                };
            }
            // Tool-level category override in `tool_assignments` (rare) if `tcat:` hides it without a group override.
            let cat_id = categories_cfg
                .tool_assignments
                .get(tool_name)
                .map(String::as_str)
                .unwrap_or_else(|| categories::default_category_for_builtin(tool_name));
            let ov = group_override_in_chain(chain, group, cat_id);
            match ov {
                GroupOverride::On => return GroupState::Included,
                GroupOverride::Ask => return GroupState::OnRequest,
                GroupOverride::OffByGroup | GroupOverride::OffByCategory => return GroupState::Off,
                GroupOverride::None => {}
            }
            if profiles::is_base_tool(tool_name) {
                return GroupState::Included;
            }
            if loadout.is_some_and(|l| {
                !l.is_everything
                    && l.extra_tools.contains(tool_name)
                    && !l.mcp_only_extra_tools.contains(tool_name)
            }) {
                return GroupState::Included;
            }
            effective_group_states
                .get(group)
                .copied()
                .unwrap_or(GroupState::Off)
        }
        ToolSource::Mcp { server, .. } => {
            if loadout.is_some_and(|l| {
                !l.is_everything
                    && (l.never_tools.contains(tool_name)
                        || l.never_all_mcp
                        || l.never_mcp.contains(server))
            }) {
                return GroupState::Off;
            }
            if let Some(on) = single_tool_override_in_chain(chain, tool_name) {
                return if on {
                    GroupState::Included
                } else {
                    GroupState::Off
                };
            }
            effective_mcp_states
                .get(server)
                .copied()
                .unwrap_or(GroupState::Off)
        }
        ToolSource::Plugin { name, .. } => {
            let key = crate::mcp::plugin_server_key(name);
            if loadout.is_some_and(|l| {
                !l.is_everything
                    && (l.never_tools.contains(tool_name)
                        || l.never_all_mcp
                        || l.never_mcp.contains(&key))
            }) {
                return GroupState::Off;
            }
            if let Some(on) = single_tool_override_in_chain(chain, tool_name) {
                return if on {
                    GroupState::Included
                } else {
                    GroupState::Off
                };
            }
            match mcp_override_in_chain(chain, &key, None) {
                McpOverride::On => GroupState::Included,
                McpOverride::Ask => GroupState::OnRequest,
                McpOverride::OffByServer | McpOverride::OffByCategory => GroupState::Off,
                McpOverride::None => match loadout {
                    None => GroupState::Included,
                    Some(l) if l.is_mcp_tool_callable(&key, tool_name) => GroupState::Included,
                    Some(_) => GroupState::Off,
                },
            }
        }
    }
}

/// Build an effective [`SessionLoadout`] from the resolved group and MCP server states
/// (used for `on_request_menu` and `assemble_profile_request` token measurement).
#[must_use]
pub fn build_effective_loadout(
    base: Option<&SessionLoadout>,
    effective_groups: &BTreeMap<String, GroupState>,
    effective_mcp: &BTreeMap<String, GroupState>,
    builtins_disabled: &HashSet<String>,
) -> SessionLoadout {
    let mut out = base
        .cloned()
        .unwrap_or_else(|| SessionLoadout::everything(0));
    out.is_everything = false;
    out.loaded_on_request.clear();
    out.groups = effective_groups.clone();

    let mut mcp_servers: BTreeSet<String> = BTreeSet::new();
    for (name, state) in effective_mcp {
        if *state == GroupState::Included {
            mcp_servers.insert(name.clone());
        }
    }
    out.all_mcp = false;
    out.mcp_servers = mcp_servers;

    // Reflect harness-wide disabled single tools into `never_tools` for accurate measurement.
    for entry in builtins_disabled {
        if !entry.starts_with(BUILTIN_CATEGORY_PREFIX)
            && !entry.starts_with(TOOL_CATEGORY_PREFIX)
            && !entry.starts_with(MCP_SERVER_HIDE_PREFIX)
        {
            out.never_tools.insert(entry.clone());
        }
    }
    out
}

/// Whether `entry` is a per-session positive/ask override key (`on:cat:`, `ask:cat:`, `on:mcp:`,
/// `ask:mcp:`, `on:tool:`).
#[must_use]
pub fn is_override_key(entry: &str) -> bool {
    entry.starts_with(ON_GROUP_PREFIX)
        || entry.starts_with(ASK_GROUP_PREFIX)
        || entry.starts_with(ON_MCP_PREFIX)
        || entry.starts_with(ASK_MCP_PREFIX)
        || entry.starts_with(ON_TOOL_PREFIX)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use futures::future::BoxFuture;
    use runtime::Runtime;

    use super::*;
    use crate::builtin_profiles::builtin_profile;
    use crate::profiles::resolve_profiles;
    use crate::{
        ComputeEffectiveTools, DynTool, ErasedTool, GetEffectiveLoadout, ListTools, RegisterTool,
        ResetSessionToolOverrides, Risk, SetBuiltinsDisabled, SetLoadout, SetSessionToolOverride,
        ToolCx, ToolOutput,
    };

    struct StubTool {
        name: &'static str,
        source: ToolSource,
    }

    impl ErasedTool for StubTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.name.to_owned(),
                description: format!("Stub {}", self.name),
                schema: serde_json::json!({ "type": "object", "properties": {} }),
                risk: Risk::ReadOnly,
                direct: true,
                returns: "str".to_owned(),
            }
        }
        fn source(&self) -> ToolSource {
            self.source.clone()
        }
        fn origin(&self) -> String {
            "test".to_owned()
        }
        fn consumes_secrets(&self) -> bool {
            false
        }
        fn promotable(&self) -> bool {
            false
        }
        fn call(
            &self,
            _: serde_json::Value,
            _: ToolCx,
        ) -> BoxFuture<'_, anyhow::Result<ToolOutput>> {
            let name = self.name;
            Box::pin(async move { Ok(ToolOutput::ok(format!("ran:{name}"))) })
        }
    }

    fn native(name: &'static str) -> DynTool {
        Arc::new(StubTool {
            name,
            source: ToolSource::Native {
                version: "test".to_owned(),
            },
        })
    }

    fn mcp(server: &str, name: &'static str) -> DynTool {
        Arc::new(StubTool {
            name,
            source: ToolSource::Mcp {
                server: server.to_owned(),
                entry: crate::McpEntry::Http {
                    url: format!("http://{server}"),
                },
            },
        })
    }

    fn find_group<'a>(view: &'a SessionEffectiveTools, group_id: &str) -> &'a EffectiveGroupRow {
        view.categories
            .iter()
            .flat_map(|c| c.groups.iter())
            .find(|g| g.id == group_id)
            .unwrap_or_else(|| panic!("group `{group_id}` not found"))
    }

    fn find_cat<'a>(view: &'a SessionEffectiveTools, cat_id: &str) -> &'a EffectiveCategorySection {
        view.categories
            .iter()
            .find(|c| c.id == cat_id)
            .unwrap_or_else(|| panic!("category `{cat_id}` not found"))
    }

    #[tokio::test]
    async fn category_off_then_one_group_on_and_reset_matches_list_tools() {
        let dir = std::env::temp_dir().join(format!("theuth-eff-tools-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.clone());
        let reg = crate::registry::start(&rt).await.unwrap();
        for t in [
            native("code_find"),
            native("sandbox_list"),
            native("plugin_list"),
            native("add_skill"),
            native("load_skill"),
            mcp("kubernetes", "k8s_pods"),
            mcp("argocd", "argocd_apps"),
        ] {
            reg.ask(RegisterTool(t)).await.unwrap();
        }

        let session = SessionId::new();
        // Install `coding` profile: files/shell/code = Included, sandbox/browser = OnRequest,
        // setup/plugins = Off, mcp = none.
        let coding = resolve_profiles(&[builtin_profile("coding").unwrap()], &[], &[], 0).unwrap();
        reg.ask(SetLoadout {
            session,
            loadout: Some(coding.clone()),
        })
        .await
        .unwrap();

        // Disable `plugins` harness-wide (`cat:plugins`).
        reg.ask(SetBuiltinsDisabled {
            names: vec!["cat:plugins".into()],
            disabled: true,
        })
        .await
        .unwrap();

        // Turn Engineering category OFF, then turn `shell` back ON.
        reg.ask(SetSessionToolOverride {
            session,
            target_kind: ToolOverrideKind::Category,
            target_id: "engineering".into(),
            state: GroupState::Off,
            fallback_loadout: None,
            fallback_overrides: None,
            bound_to_parent: false,
        })
        .await
        .unwrap();
        reg.ask(SetSessionToolOverride {
            session,
            target_kind: ToolOverrideKind::Group,
            target_id: "shell".into(),
            state: GroupState::Included,
            fallback_loadout: None,
            fallback_overrides: None,
            bound_to_parent: false,
        })
        .await
        .unwrap();
        // Attempt to turn harness-disabled `plugins` ON — must stay locked OffEverywhere!
        reg.ask(SetSessionToolOverride {
            session,
            target_kind: ToolOverrideKind::Group,
            target_id: "plugins".into(),
            state: GroupState::Included,
            fallback_loadout: None,
            fallback_overrides: None,
            bound_to_parent: false,
        })
        .await
        .unwrap();
        // Turn `kubernetes` MCP server ON even though not in profile.
        reg.ask(SetSessionToolOverride {
            session,
            target_kind: ToolOverrideKind::Mcp,
            target_id: "kubernetes".into(),
            state: GroupState::Included,
            fallback_loadout: None,
            fallback_overrides: None,
            bound_to_parent: false,
        })
        .await
        .unwrap();

        let computed = reg
            .ask(ComputeEffectiveTools {
                session: Some(session),
                loadout: None,
                fallback_overrides: None,
                draft_unhidden: Vec::new(),
                apply_default_disabled: false,
                mcp_servers: Vec::new(),
            })
            .await
            .unwrap();
        let view = &computed.view;

        // Engineering: 1 of 3 on (`shell` on with `you_on`; `files` and `code` off with `you_off`).
        let eng = find_cat(view, "engineering");
        assert_eq!(eng.on_count, 1);
        assert_eq!(eng.total_count, 3);
        assert_eq!(eng.switch_state, CategorySwitchState::Mixed);

        let shell_row = find_group(view, "shell");
        assert_eq!(shell_row.effective_state, GroupState::Included);
        assert_eq!(shell_row.reason, ToolEffectiveReason::YouOn);
        assert!(shell_row.changed);

        let files_row = find_group(view, "files");
        assert_eq!(files_row.effective_state, GroupState::Off);
        assert_eq!(files_row.reason, ToolEffectiveReason::YouOff);
        assert!(files_row.changed);

        let code_row = find_group(view, "code");
        assert_eq!(code_row.effective_state, GroupState::Off);
        assert_eq!(code_row.reason, ToolEffectiveReason::YouOff);
        assert!(code_row.changed);

        // Profile Ask stays Ask (`sandbox`).
        let sandbox_row = find_group(view, "sandbox");
        assert_eq!(sandbox_row.effective_state, GroupState::OnRequest);
        assert_eq!(sandbox_row.reason, ToolEffectiveReason::Profile);
        assert!(!sandbox_row.changed);

        // Harness-wide off wins (`plugins`).
        let plugins_row = find_group(view, "plugins");
        assert_eq!(plugins_row.effective_state, GroupState::Off);
        assert_eq!(plugins_row.reason, ToolEffectiveReason::OffEverywhere);
        assert!(plugins_row.locked);
        assert!(!plugins_row.changed);

        // Base floor (`skills-read`) is AlwaysOn and locked.
        let skills_row = find_group(view, "skills-read");
        assert_eq!(skills_row.effective_state, GroupState::Included);
        assert_eq!(skills_row.reason, ToolEffectiveReason::AlwaysOn);
        assert!(skills_row.locked);

        // MCP: `kubernetes` is On (you_on), `argocd` is Off (not_in_profile).
        let k8s = view
            .mcp_servers
            .iter()
            .find(|s| s.name == "kubernetes")
            .unwrap();
        assert_eq!(k8s.effective_state, GroupState::Included);
        assert_eq!(k8s.reason, ToolEffectiveReason::YouOn);
        assert!(k8s.changed);
        let argo = view
            .mcp_servers
            .iter()
            .find(|s| s.name == "argocd")
            .unwrap();
        assert_eq!(argo.effective_state, GroupState::Off);
        assert_eq!(argo.reason, ToolEffectiveReason::NotInProfile);
        assert!(!argo.changed);

        // Exact parity with `ListTools(Some(session))`!
        let live_names: BTreeSet<String> = reg
            .ask(ListTools(Some(session)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        let rpc_names: BTreeSet<String> = computed
            .callable_catalog
            .iter()
            .map(|(s, _)| s.name.clone())
            .collect();
        assert_eq!(live_names, rpc_names);
        assert_eq!(view.tools_on as usize, live_names.len());
        assert!(live_names.contains("shell"));
        assert!(live_names.contains("k8s_pods"));
        assert!(live_names.contains("load_skill"));
        assert!(!live_names.contains("read_file"));
        assert!(!live_names.contains("code_find"));
        assert!(!live_names.contains("sandbox_list"));
        assert!(!live_names.contains("plugin_list"));
        assert!(!live_names.contains("argocd_apps"));

        // `GetEffectiveLoadout` keeps `sandbox` on-request.
        let eff_loadout = reg
            .ask(GetEffectiveLoadout(session))
            .await
            .unwrap()
            .unwrap();
        assert!(
            eff_loadout
                .unloaded_on_request_groups()
                .contains(&"sandbox")
        );

        // Reset to profile clears all session changes and restores ListTools to profile baseline.
        reg.ask(ResetSessionToolOverrides { session })
            .await
            .unwrap();
        let after_reset = reg
            .ask(ComputeEffectiveTools {
                session: Some(session),
                loadout: None,
                fallback_overrides: None,
                draft_unhidden: Vec::new(),
                apply_default_disabled: false,
                mcp_servers: Vec::new(),
            })
            .await
            .unwrap();
        assert_eq!(after_reset.view.changes_count, 0);
        assert_eq!(find_cat(&after_reset.view, "engineering").on_count, 3);
        assert_eq!(
            find_group(&after_reset.view, "shell").reason,
            ToolEffectiveReason::Profile
        );
        assert_eq!(
            find_group(&after_reset.view, "files").effective_state,
            GroupState::Included
        );
        assert_eq!(
            find_group(&after_reset.view, "plugins").reason,
            ToolEffectiveReason::OffEverywhere
        );
        let reset_live: BTreeSet<String> = reg
            .ask(ListTools(Some(session)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(reset_live.contains("read_file"));
        assert!(reset_live.contains("shell"));
        assert!(reset_live.contains("code_find"));
        assert!(!reset_live.contains("k8s_pods"));
        assert!(!reset_live.contains("plugin_list"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A subagent's per-session switch never turns on more than its parent has right now
    /// unless an owner override unbinds it (`bound_to_parent: false`); turning things off is
    /// always allowed. A ceiling root ([`crate::SetCapRoot`]) stops the parent's cap.
    #[tokio::test]
    async fn a_bound_subagents_switch_stays_within_its_parent_and_a_cap_root_stops_the_walk() {
        use crate::{EffectiveCap, SetCap, SetCapRoot, SetParent};
        let reg = crate::registry::tests::registry(
            vec![native("sandbox_list"), mcp("kubernetes", "k8s_pods")],
            None,
        );
        let (parent, child) = (SessionId::new(), SessionId::new());
        // `coding`: sandbox and browser on request, no MCP.
        let coding = resolve_profiles(&[builtin_profile("coding").unwrap()], &[], &[], 0).unwrap();
        assert_eq!(
            coding.effective_group_state("sandbox"),
            GroupState::OnRequest
        );
        for s in [parent, child] {
            reg.ask(SetLoadout {
                session: s,
                loadout: Some(coding.clone()),
            })
            .await
            .unwrap();
        }
        reg.ask(SetParent {
            session: child,
            parent,
        })
        .await
        .unwrap();
        let set = |kind, id: &str, state, bound_to_parent| SetSessionToolOverride {
            session: child,
            target_kind: kind,
            target_id: id.into(),
            state,
            fallback_loadout: None,
            fallback_overrides: None,
            bound_to_parent,
        };

        let e = reg
            .ask(set(
                ToolOverrideKind::Group,
                "sandbox",
                GroupState::Included,
                true,
            ))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("group `sandbox` is on request for this subagent's parent"),
            "{e}"
        );
        let e = reg
            .ask(set(
                ToolOverrideKind::Mcp,
                "kubernetes",
                GroupState::Included,
                true,
            ))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("MCP server `kubernetes` is off"), "{e}");
        // Within the parent, or narrower: fine.
        reg.ask(set(
            ToolOverrideKind::Group,
            "sandbox",
            GroupState::OnRequest,
            true,
        ))
        .await
        .unwrap();
        reg.ask(set(ToolOverrideKind::Group, "files", GroupState::Off, true))
            .await
            .unwrap();
        // Once the parent itself has it on, the child may too.
        reg.ask(SetSessionToolOverride {
            session: parent,
            ..set(
                ToolOverrideKind::Mcp,
                "kubernetes",
                GroupState::Included,
                false,
            )
        })
        .await
        .unwrap();
        reg.ask(set(
            ToolOverrideKind::Mcp,
            "kubernetes",
            GroupState::Included,
            true,
        ))
        .await
        .unwrap();
        // An owner override unbinds it.
        reg.ask(set(
            ToolOverrideKind::Group,
            "sandbox",
            GroupState::Included,
            false,
        ))
        .await
        .unwrap();

        reg.ask(SetCap {
            session: parent,
            cap: Some(Risk::ReadOnly),
        })
        .await
        .unwrap();
        assert_eq!(
            reg.ask(EffectiveCap(child)).await.unwrap(),
            Some(Risk::ReadOnly)
        );
        reg.ask(SetCapRoot {
            session: child,
            root: true,
        })
        .await
        .unwrap();
        assert_eq!(reg.ask(EffectiveCap(child)).await.unwrap(), None);
        reg.ask(SetCap {
            session: child,
            cap: Some(Risk::Mutating),
        })
        .await
        .unwrap();
        assert_eq!(
            reg.ask(EffectiveCap(child)).await.unwrap(),
            Some(Risk::Mutating)
        );
    }
}
