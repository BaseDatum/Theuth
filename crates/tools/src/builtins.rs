//! 206: the harness's builtin tools by category, for the Settings > Tools >
//! Builtins tab, the composer's per-chat switch and the harness-wide
//! `tools.builtins.disabled` set. A builtin is a registered tool whose
//! [`crate::ToolSource`] is `Native`; MCP tools never are.

use crate::{PolicyAction, Risk};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Prefix of a hide entry naming a whole builtin category (see [`category_key`]),
/// the builtin twin of [`crate::MCP_SERVER_HIDE_PREFIX`].
pub const BUILTIN_CATEGORY_PREFIX: &str = "cat:";

/// The hide entry (per session in `SetHidden`, harness-wide in
/// `tools.builtins.disabled`) that names every builtin of category `id`,
/// tools registered later included. Tool names cannot contain `:`, so it
/// matches no tool by name.
pub fn category_key(id: &str) -> String {
    format!("{BUILTIN_CATEGORY_PREFIX}{id}")
}

/// `tools.builtins` config section.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BuiltinsConfig {
    /// Harness-wide "Off always": builtin tool names and [`category_key`]s,
    /// sorted. Written back by `SetBuiltinsDisabled`. Left empty (YAML null): none.
    #[serde(deserialize_with = "null_as_empty")]
    pub disabled: Vec<String>,
}

fn null_as_empty<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Option::<Vec<String>>::deserialize(d).map(Option::unwrap_or_default)
}

/// Longest [`summary`], in chars, before the ellipsis.
const SUMMARY_CHARS: usize = 400;

/// What `ListBuiltins` sends of a tool description: its first paragraph, cut at
/// [`SUMMARY_CHARS`] chars with a trailing `…` when longer.
pub fn summary(description: &str) -> String {
    let para = description
        .trim_start()
        .lines()
        .take_while(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    match para.char_indices().nth(SUMMARY_CHARS) {
        Some((cut, _)) => format!("{}…", para[..cut].trim_end()),
        None => para.trim_end().to_owned(),
    }
}

/// One category of builtin tools as an app shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BuiltinCategory {
    /// Category id; [`category_key`] of it is the switch entry.
    pub id: String,
    /// Display name.
    pub label: String,
    /// One line on what the category does.
    pub description: String,
    /// Registered builtins of the category, sorted by name.
    pub tools: Vec<BuiltinTool>,
}

/// One registered builtin tool as an app shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct BuiltinTool {
    /// Registered name.
    pub name: String,
    /// What the model sees.
    pub description: String,
    /// Risk class.
    pub risk: Risk,
    /// Offered as a direct tool definition (`ToolSpec::direct`).
    pub direct: bool,
    /// Off always: the tool's name or its category key is in `tools.builtins.disabled`.
    pub disabled: bool,
    /// Off for `session`: the tool's name or its category key is in the hidden set of the session or an ancestor. Always false when no session is given.
    pub hidden: bool,
    /// What a call with no secret in its args does for `session` (harness-wide when none):
    /// `allow` runs without asking (approvals off, or the policy allows the risk), `ask`
    /// raises a card (approvals on, or the tool is marked always ask), `deny` refuses (the
    /// policy or a subagent cap). Absent from an engine that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<PolicyAction>,
    /// 221 D10: the `secret:<backend>/<conn>:<dir>` always-ask entries that still make this
    /// tool's calls ask when they go through that connection (`shell` with a `{{secret:bw/…}}`
    /// placeholder reads it), whatever `action` says. Sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_asks: Vec<String>,
}

/// One row of [`CATEGORIES`].
#[derive(Debug)]
pub struct CategoryDef {
    /// Id (`cat:<id>` is its key).
    pub id: &'static str,
    /// Display name.
    pub label: &'static str,
    /// One line, plain English.
    pub description: &'static str,
    /// Members by exact name (checked across all categories before any prefix).
    exact: &'static [&'static str],
    /// Members by name prefix.
    prefixes: &'static [&'static str],
}

/// Id of the fallback category: any builtin no other row claims.
pub const OTHER: &str = "other";

/// The categories in display order; [`OTHER`] last.
pub const CATEGORIES: &[CategoryDef] = &[
    CategoryDef {
        id: "files",
        label: "Files",
        description: "Read, search and edit files on this machine",
        exact: &[
            "read_file",
            "write_file",
            "archive_extract",
            "list_dir",
            "grep",
            "glob",
            "file_identify",
            "edit",
            "move_text",
            "copy_text",
            "indent",
            "clip",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "shell",
        label: "Shell and jobs",
        description: "Run commands and terminal programs, and manage background jobs",
        exact: &[
            "shell",
            "start",
            "send",
            "screen",
            "wait",
            "jobs",
            "cancel_job",
            "cell_runs",
            "cell_output",
            "interpreters",
            "node_shell",
            "terminal_read",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "code",
        label: "Code index",
        description: "Find symbols, references and structure in indexed code",
        exact: &[
            "code_find",
            "code_outline",
            "code_refs",
            "code_map",
            "code_symbol",
            "code_impact",
            "code_overview",
            "project_profile",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "web",
        label: "Web",
        description: "Search the web, read pages, download files and call HTTP endpoints",
        exact: &[
            "search_web",
            "read_url",
            "http_request",
            "download_file",
            "search_x",
            "scrape_url",
            "crawl",
            "map_site",
            "site_learn",
            "site_routes",
            "site_call",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "browser",
        label: "Browser",
        description: "Drive a web browser: open pages, click, type and read",
        exact: &[],
        prefixes: &["browser_"],
    },
    CategoryDef {
        id: "computer",
        label: "Computer use",
        description: "Control the desktop, its apps and system automation",
        exact: &["applescript", "shortcuts", "powershell", "desktop_handoff"],
        prefixes: &["computer_"],
    },
    CategoryDef {
        id: "sandbox",
        label: "Sandboxes",
        description: "Create and use isolated sandboxes",
        exact: &[],
        prefixes: &["sandbox_"],
    },
    CategoryDef {
        id: "knowledge",
        label: "Knowledge and search",
        description: "Search and maintain the knowledge base and past sessions",
        exact: &["search", "session_read", "peek_memory"],
        prefixes: &["knowledge_"],
    },
    CategoryDef {
        id: "documents",
        label: "Documents and notebooks",
        description: "Write documents, work in notebooks and their sources",
        exact: &["nb_search", "insight_run", "insight_promote"],
        prefixes: &["doc_", "notebook_", "source_"],
    },
    CategoryDef {
        id: "display",
        label: "Display and previews",
        description: "Show files, previews, panes, tiles, timestamps and visual renders",
        exact: &[
            "show",
            "show_web",
            "show_pty",
            "show_window",
            "show_desktop",
            "show_note",
            "show_whiteboard",
            "show_file",
            "show_diff",
            "show_view",
            "show_time",
            "web_views",
            "pane_manage",
            "pane_list",
            "page_preview",
            "render_visual",
            "typst_render",
            "artifact_read",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "apps",
        label: "Interactive apps",
        description: "Publish and update interactive OpenUI apps",
        exact: &["app"],
        prefixes: &[],
    },
    CategoryDef {
        id: "svg-image",
        label: "SVG and images",
        description: "Build, verify, animate, export SVGs and edit images",
        exact: &[
            "svg_build",
            "svg_verify",
            "svg_export",
            "svg_trace",
            "svg_animate",
            "svg_frames",
            "image_edit",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "media",
        label: "Media cards",
        description: "Control media playback and read or add media annotations",
        exact: &["media_control", "media_notes", "media_notes_add"],
        prefixes: &[],
    },
    CategoryDef {
        id: "interaction",
        label: "User interaction",
        description: "Send direct updates to the user or ask structured questions",
        exact: &["message_user", "ask_user"],
        prefixes: &[],
    },
    CategoryDef {
        id: "decks",
        label: "Decks",
        description: "Create, edit, script and show collaborative decks and widgets",
        exact: &["show_deck"],
        prefixes: &["deck_", "widget_"],
    },
    CategoryDef {
        id: "whiteboards",
        label: "Whiteboards",
        description: "Create and edit spatial whiteboard canvases",
        exact: &[],
        prefixes: &["wb_"],
    },
    CategoryDef {
        id: "3d",
        label: "3D modeling",
        description: "Evaluate, render, export 3D models and build 3D scenes",
        exact: &[
            "model_eval",
            "model_render",
            "model_export",
            "scene3d_build",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "cad",
        label: "CAD drawings",
        description: "Inspect, query, measure, render, audit, diff and annotate DWG/DXF drawings",
        exact: &[
            "cad_inspect",
            "cad_query",
            "cad_measure",
            "cad_render",
            "cad_audit",
            "cad_diff",
            "cad_annotate",
        ],
        prefixes: &["cad_"],
    },
    CategoryDef {
        id: "mail",
        label: "Email",
        description: "Read, search, draft, send, reply to, forward, file and delete the user's email",
        exact: &[
            "mail_accounts",
            "mail_mailboxes",
            "mail_list",
            "mail_search",
            "mail_read",
            "mail_attachment",
            "mail_draft",
            "mail_send",
            "mail_reply",
            "mail_forward",
            "mail_move",
            "mail_flag",
            "mail_delete",
        ],
        prefixes: &["mail_"],
    },
    CategoryDef {
        id: "formats",
        label: "Engineering file formats",
        description: "Inspect, query, render, convert, diff and edit engineering and data files (BIM, CAD, point clouds, GIS, diagrams, data, firmware, captures, schedules, P&IDs, PCBs, netlists, simulation meshes/results, PLC programs, requirements/SysML)",
        exact: &[
            "file_formats",
            "file_inspect",
            "file_query",
            "file_render",
            "file_convert",
            "file_diff",
            "file_edit",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "network",
        label: "Network monitoring",
        description: "What this machine (or another engine) is connecting to: connections by process, bandwidth, DNS queries and findings, IP/domain lookups, threat lists, live packet capture and watch rules",
        exact: &[
            "net_status",
            "net_connections",
            "net_usage",
            "net_dns",
            "net_lookup",
            "net_new",
            "net_lists",
            "net_capture",
            "net_flows",
            "net_watch",
        ],
        prefixes: &["net_"],
    },
    CategoryDef {
        id: "m365",
        label: "Microsoft 365",
        description: "Read the user's Outlook calendar, people, mail, OneDrive/SharePoint files and Teams; with write access, draft and send mail, create and answer events, post in Teams chats",
        exact: &[
            "m365_calendar_view",
            "m365_calendar_event",
            "m365_calendars",
            "m365_calendar_search",
        ],
        prefixes: &["m365_"],
    },
    CategoryDef {
        id: "subagents",
        label: "Subagents",
        description: "Spawn, stop and archive subagents and list available models",
        exact: &[
            "spawn_subagent",
            "stop_subagent",
            "archive_finished_subagents",
            "list_models",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "peers",
        label: "Peers and mesh",
        description: "Message, discover and wait on peer sessions and mesh nodes",
        exact: &[
            "send_message",
            "discover_peers",
            "peer_message",
            "wait_peer",
            "mesh_peers",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "roster",
        label: "Agent roster",
        description: "List, draft, propose and edit standing agent roles and tool profiles",
        exact: &[
            "agents_list",
            "agent_put",
            "agent_propose",
            "agent_draft",
            "profile_draft",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "tasks",
        label: "Tasks",
        description: "Create and track tasks, projects, and Spaces, and escalate to a human",
        exact: &[
            "escalate",
            "project_list",
            "project_create",
            "project_update",
            "project_delete",
            "space_list",
            "session_move",
        ],
        prefixes: &["task_", "item_", "graph_"],
    },
    CategoryDef {
        id: "schedules",
        label: "Schedules and reminders",
        description: "Schedule work, set reminders and react to sensors",
        exact: &[
            "schedule",
            "schedule_done",
            "schedule_status",
            "list_sensors",
            "routine_draft",
            "remind_me_in",
            "cancel_reminder",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "autoresearch",
        label: "Autoresearch",
        description: "Run experiments and autoresearch loops",
        exact: &[],
        prefixes: &["experiment_", "autoresearch_"],
    },
    CategoryDef {
        id: "meetings",
        label: "Meetings",
        description: "Join, record and brief on meetings",
        exact: &[],
        prefixes: &["meeting_", "brief_"],
    },
    CategoryDef {
        id: "secrets",
        label: "Secrets",
        description: "Store and use secrets from the vault",
        exact: &[],
        prefixes: &["secret_"],
    },
    CategoryDef {
        id: "decisions",
        label: "Decision model",
        description: "Ask the decision model and its user double",
        exact: &["decide", "decide_many", "decide_label"],
        prefixes: &["double_"],
    },
    CategoryDef {
        id: "dreaming",
        label: "Dreaming",
        description: "Learn from past sessions: cases, replays and preferences",
        exact: &[
            "case_put",
            "case_list",
            "skill_learned_edit",
            "replay_case",
            "preferences_set",
        ],
        prefixes: &["dreaming_"],
    },
    CategoryDef {
        id: "skills-read",
        label: "Skills (read)",
        description: "Read installed skill instructions on demand",
        exact: &["load_skill"],
        prefixes: &[],
    },
    CategoryDef {
        id: "setup",
        label: "Skills and MCP setup",
        description: "Install, sync and remove skills and MCP servers",
        exact: &[
            "add_skill",
            "remove_skill",
            "add_skill_repo",
            "remove_skill_repo",
            "sync_skills",
            "add_mcp_server",
            "remove_mcp_server",
            "add_mcp_repo",
            "sync_mcp",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "plugins",
        label: "Plugins",
        description: "Install, enable, inspect and manage external plugins",
        exact: &[],
        prefixes: &["plugin_"],
    },
    CategoryDef {
        id: "environments",
        label: "Environments",
        description: "Define, test, log into and activate scoped environments",
        exact: &[],
        prefixes: &["env_"],
    },
    CategoryDef {
        id: "webhooks",
        label: "Webhooks",
        description: "Create, inspect, dry-run and replay webhook event endpoints",
        exact: &[],
        prefixes: &["event_"],
    },
    CategoryDef {
        id: "shares",
        label: "Public shares",
        description: "Publish, list and stop public web shares and chat share links",
        exact: &["chat_share", "chat_share_list", "chat_share_revoke"],
        prefixes: &["share_"],
    },
    CategoryDef {
        id: "channels",
        label: "Channels",
        description: "Link and check messaging channels",
        exact: &[
            "signal_link",
            "signal_owner_set",
            "signal_status",
            "slack_status",
            "telegram_link",
            "telegram_status",
            "whatsapp_link",
            "whatsapp_owner_set",
            "whatsapp_status",
        ],
        prefixes: &[],
    },
    CategoryDef {
        id: "context",
        label: "Context management",
        description: "Trim and pin conversation context items",
        exact: &["trim", "pin"],
        prefixes: &[],
    },
    CategoryDef {
        id: OTHER,
        label: "Other",
        description: "Builtin tools that fit no other category",
        exact: &[],
        prefixes: &[],
    },
];

/// A retired or split builtin category id kept as an alias so existing config,
/// agent files and RPC args keep resolving to the same tool set (design 244).
#[derive(Debug)]
pub struct CategoryAlias {
    /// Legacy category id (without `cat:` prefix), e.g. `"output"`.
    pub id: &'static str,
    /// Pre-formatted `cat:<id>` hide key.
    pub key: &'static str,
    /// Named groups this legacy id expands to.
    pub groups: &'static [&'static str],
    /// Individual tools that moved out of the legacy group into another pre-existing group.
    pub tools: &'static [&'static str],
}

/// Legacy `cat:<id>` aliases (design 244).
///
/// `cat:setup` stays a live group id for the 9 mutating MCP/skill setup tools while read-only
/// `load_skill` lives in `cat:skills-read`; aliasing `cat:setup` back onto `skills-read` would
/// make it impossible to disable setup mutations (and engage the data-dir write guard) without
/// also hiding `load_skill`.
pub const CATEGORY_ALIASES: &[CategoryAlias] = &[
    CategoryAlias {
        id: OTHER,
        key: "cat:other",
        groups: &[
            "decks",
            "whiteboards",
            "3d",
            "cad",
            "m365",
            "plugins",
            "environments",
            "webhooks",
            "shares",
            OTHER,
        ],
        tools: &["download_file", "show_time", "web_views"],
    },
    CategoryAlias {
        id: "output",
        key: "cat:output",
        groups: &["display", "apps", "svg-image", "media", "interaction"],
        tools: &[],
    },
    CategoryAlias {
        id: "agents",
        key: "cat:agents",
        groups: &["subagents", "peers", "roster"],
        tools: &[],
    },
];

/// The legacy alias for `id`, if any.
pub fn category_alias(id: &str) -> Option<&'static CategoryAlias> {
    CATEGORY_ALIASES.iter().find(|a| a.id == id)
}

/// Whether `id` is a known live category id or legacy category alias.
pub fn is_known_category_or_alias(id: &str) -> bool {
    category(id).is_some() || category_alias(id).is_some()
}

/// Expand a `cat:<id>` entry: legacy aliases expand to their target `cat:<group>` keys
/// (plus any individually migrated tool names); live categories and other entries return `[entry]`.
pub fn expand_category_key(entry: &str) -> Vec<String> {
    let Some(id) = entry.strip_prefix(BUILTIN_CATEGORY_PREFIX) else {
        return vec![entry.to_owned()];
    };
    if let Some(alias) = category_alias(id) {
        let mut out: Vec<String> = alias.groups.iter().map(|g| category_key(g)).collect();
        out.extend(alias.tools.iter().map(|t| (*t).to_owned()));
        out
    } else {
        vec![entry.to_owned()]
    }
}

/// Whether hide/disable set `set` hides native tool `tool_name` (in builtin group `group`)
/// via a `cat:<group>` key or a legacy `cat:` alias in [`CATEGORY_ALIASES`] (ignoring plain
/// tool-name entries).
pub fn set_hides_tool_by_category(set: &HashSet<String>, tool_name: &str, group: &str) -> bool {
    if set.is_empty() {
        return false;
    }
    if set.contains(&category_key(group)) {
        return true;
    }
    CATEGORY_ALIASES.iter().any(|alias| {
        (alias.groups.contains(&group) || alias.tools.contains(&tool_name))
            && set.contains(alias.key)
    })
}

/// Whether hide/disable set `set` matches native tool `tool_name` in builtin group `group`
/// (by exact tool name, `cat:<group>`, or any legacy alias in [`CATEGORY_ALIASES`]).
pub fn set_hides_tool(set: &HashSet<String>, tool_name: &str, group: &str) -> bool {
    if set.is_empty() {
        return false;
    }
    set.contains(tool_name) || set_hides_tool_by_category(set, tool_name, group)
}

/// Whether hide/disable set `set` hides the entire builtin group `group`
/// (by `cat:<group>` or any legacy alias in [`CATEGORY_ALIASES`] that expands to `group`).
pub fn set_hides_group(set: &HashSet<String>, group: &str) -> bool {
    if set.is_empty() {
        return false;
    }
    if set.contains(&category_key(group)) {
        return true;
    }
    CATEGORY_ALIASES
        .iter()
        .any(|alias| alias.groups.contains(&group) && set.contains(alias.key))
}

/// The category of builtin `tool_name`: an exact member first, then the first
/// matching prefix, else [`OTHER`].
pub fn category_of(tool_name: &str) -> &'static str {
    CATEGORIES
        .iter()
        .find(|c| c.exact.contains(&tool_name))
        .or_else(|| {
            CATEGORIES
                .iter()
                .find(|c| c.prefixes.iter().any(|p| tool_name.starts_with(p)))
        })
        .map_or(OTHER, |c| c.id)
}

/// The [`category_key`] of builtin `tool_name`'s category.
pub fn category_key_of(tool_name: &str) -> String {
    category_key(category_of(tool_name))
}

/// The category with this id.
pub fn category(id: &str) -> Option<&'static CategoryDef> {
    CATEGORIES.iter().find(|c| c.id == id)
}

/// 251 §5: the fixed deny set of a chat-share guest's turn, whatever its ceiling: every tool
/// of the `secrets` and `shares` categories (exact names, prefixes as `name*`), `vault_*` and
/// `chat_share*`. Feed it to [`crate::SetTurnDeny`].
pub fn guest_turn_deny() -> Vec<String> {
    let mut out: Vec<String> = ["chat_share*", "vault_*"].map(str::to_owned).to_vec();
    for id in ["secrets", "shares"] {
        if let Some(c) = category(id) {
            out.extend(c.exact.iter().map(|t| (*t).to_owned()));
            out.extend(c.prefixes.iter().map(|p| format!("{p}*")));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn builtins_category_table_maps_every_listed_name() {
        let cases: &[(&str, &[&str])] = &[
            (
                "files",
                &[
                    "read_file",
                    "write_file",
                    "archive_extract",
                    "list_dir",
                    "grep",
                    "glob",
                    "edit",
                    "move_text",
                    "copy_text",
                    "indent",
                    "clip",
                ],
            ),
            (
                "shell",
                &[
                    "shell",
                    "start",
                    "send",
                    "screen",
                    "wait",
                    "jobs",
                    "cancel_job",
                    "cell_runs",
                    "cell_output",
                    "interpreters",
                ],
            ),
            (
                "code",
                &[
                    "code_find",
                    "code_outline",
                    "code_refs",
                    "code_map",
                    "code_symbol",
                    "code_impact",
                    "code_overview",
                    "project_profile",
                ],
            ),
            (
                "web",
                &[
                    "search_web",
                    "read_url",
                    "http_request",
                    "download_file",
                    "search_x",
                    "scrape_url",
                    "crawl",
                    "map_site",
                    "site_learn",
                    "site_routes",
                    "site_call",
                ],
            ),
            ("browser", &["browser_open", "browser_click"]),
            (
                "computer",
                &[
                    "computer_click",
                    "applescript",
                    "shortcuts",
                    "powershell",
                    "desktop_handoff",
                ],
            ),
            ("sandbox", &["sandbox_create"]),
            (
                "knowledge",
                &["knowledge_search", "search", "session_read", "peek_memory"],
            ),
            (
                "documents",
                &[
                    "doc_write",
                    "doc_export",
                    "notebook_create",
                    "source_add",
                    "nb_search",
                    "insight_run",
                    "insight_promote",
                ],
            ),
            (
                "display",
                &[
                    "show",
                    "show_web",
                    "show_pty",
                    "show_window",
                    "show_note",
                    "show_whiteboard",
                    "show_file",
                    "show_diff",
                    "show_view",
                    "show_time",
                    "web_views",
                    "pane_manage",
                    "pane_list",
                    "page_preview",
                    "render_visual",
                    "typst_render",
                    "artifact_read",
                ],
            ),
            ("apps", &["app"]),
            (
                "svg-image",
                &[
                    "svg_build",
                    "svg_verify",
                    "svg_export",
                    "svg_trace",
                    "svg_animate",
                    "svg_frames",
                    "image_edit",
                ],
            ),
            (
                "media",
                &["media_control", "media_notes", "media_notes_add"],
            ),
            ("interaction", &["message_user", "ask_user"]),
            ("decks", &["show_deck", "deck_create", "deck_list"]),
            ("whiteboards", &["wb_create", "wb_place", "wb_read"]),
            (
                "3d",
                &[
                    "model_eval",
                    "model_render",
                    "model_export",
                    "scene3d_build",
                ],
            ),
            (
                "cad",
                &[
                    "cad_inspect",
                    "cad_query",
                    "cad_measure",
                    "cad_render",
                    "cad_audit",
                    "cad_diff",
                    "cad_annotate",
                ],
            ),
            (
                "mail",
                &[
                    "mail_accounts",
                    "mail_mailboxes",
                    "mail_list",
                    "mail_search",
                    "mail_read",
                    "mail_attachment",
                    "mail_draft",
                    "mail_send",
                    "mail_reply",
                    "mail_forward",
                    "mail_move",
                    "mail_flag",
                    "mail_delete",
                ],
            ),
            (
                "formats",
                &[
                    "file_formats",
                    "file_inspect",
                    "file_query",
                    "file_render",
                    "file_convert",
                    "file_diff",
                    "file_edit",
                ],
            ),
            (
                "network",
                &[
                    "net_status",
                    "net_connections",
                    "net_usage",
                    "net_dns",
                    "net_lookup",
                    "net_new",
                    "net_lists",
                    "net_capture",
                    "net_flows",
                    "net_watch",
                ],
            ),
            (
                "m365",
                &[
                    "m365_calendar_view",
                    "m365_calendar_event",
                    "m365_calendars",
                    "m365_calendar_search",
                ],
            ),
            (
                "subagents",
                &[
                    "spawn_subagent",
                    "stop_subagent",
                    "archive_finished_subagents",
                    "list_models",
                ],
            ),
            (
                "peers",
                &[
                    "send_message",
                    "discover_peers",
                    "peer_message",
                    "wait_peer",
                    "mesh_peers",
                ],
            ),
            (
                "roster",
                &[
                    "agents_list",
                    "agent_put",
                    "agent_propose",
                    "agent_draft",
                    "profile_draft",
                ],
            ),
            (
                "tasks",
                &[
                    "task_create",
                    "task_draft",
                    "escalate",
                    "space_list",
                    "session_move",
                ],
            ),
            (
                "schedules",
                &[
                    "schedule",
                    "schedule_done",
                    "schedule_status",
                    "list_sensors",
                    "routine_draft",
                    "remind_me_in",
                    "cancel_reminder",
                ],
            ),
            (
                "autoresearch",
                &[
                    "experiment_run",
                    "autoresearch_draft",
                    "autoresearch_launch",
                    "autoresearch_launch_now",
                ],
            ),
            ("meetings", &["meeting_join", "brief_get"]),
            ("secrets", &["secret_get"]),
            (
                "decisions",
                &["decide", "decide_many", "decide_label", "double_ask"],
            ),
            (
                "dreaming",
                &[
                    "dreaming_run",
                    "case_put",
                    "case_list",
                    "skill_learned_edit",
                    "replay_case",
                    "preferences_set",
                ],
            ),
            ("skills-read", &["load_skill"]),
            (
                "setup",
                &[
                    "add_skill",
                    "remove_skill",
                    "add_skill_repo",
                    "remove_skill_repo",
                    "sync_skills",
                    "add_mcp_server",
                    "remove_mcp_server",
                    "add_mcp_repo",
                    "sync_mcp",
                ],
            ),
            ("plugins", &["plugin_list", "plugin_install"]),
            ("environments", &["env_list", "env_put", "env_request"]),
            ("webhooks", &["event_log", "event_endpoint_create"]),
            (
                "shares",
                &[
                    "share_list",
                    "share_publish",
                    "share_stop",
                    "chat_share",
                    "chat_share_list",
                    "chat_share_revoke",
                ],
            ),
            (
                "channels",
                &[
                    "signal_link",
                    "signal_owner_set",
                    "signal_status",
                    "slack_status",
                    "telegram_link",
                    "telegram_status",
                    "whatsapp_link",
                    "whatsapp_owner_set",
                    "whatsapp_status",
                ],
            ),
            ("context", &["trim", "pin"]),
        ];
        for (id, names) in cases {
            for name in *names {
                assert_eq!(category_of(name), *id, "{name}");
            }
        }
        assert_eq!(category_of("some_new_tool"), OTHER);
        assert_eq!(category_key_of("read_file"), "cat:files");
    }

    #[test]
    fn builtins_inventory_native_tools_have_unique_named_group_and_none_in_other() {
        let csv_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/design/244-tools.csv");
        let csv = std::fs::read_to_string(&csv_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", csv_path.display()));
        let mut native_count = 0usize;
        let mut in_other = Vec::new();
        let mut ambiguous = Vec::new();
        for line in csv.lines().skip(1) {
            let mut cols = line.split(',');
            let Some(name) = cols.next() else { continue };
            let Some(old_cat) = cols.next() else { continue };
            if old_cat.is_empty() || old_cat == "loop_local" {
                continue;
            }
            native_count += 1;
            let group = category_of(name);
            if group == OTHER {
                in_other.push(name.to_owned());
            }
            let exact_hits: Vec<&str> = CATEGORIES
                .iter()
                .filter(|c| c.exact.contains(&name))
                .map(|c| c.id)
                .collect();
            let prefix_hits: Vec<&str> = CATEGORIES
                .iter()
                .filter(|c| c.prefixes.iter().any(|p| name.starts_with(p)))
                .map(|c| c.id)
                .collect();
            if exact_hits.len() > 1 || (exact_hits.is_empty() && prefix_hits.len() != 1) {
                ambiguous.push((name.to_owned(), exact_hits, prefix_hits));
            }
        }
        // Plus live-meeting tools registered dynamically in meeting sessions.
        for extra in ["meeting_brief", "meeting_topic"] {
            assert_eq!(category_of(extra), "meetings", "{extra}");
        }
        assert!(
            native_count >= 350,
            "expected >= 350 native tools in 244-tools.csv, got {native_count}"
        );
        assert!(
            in_other.is_empty(),
            "native tools still in cat:other: {in_other:?}"
        );
        assert!(
            ambiguous.is_empty(),
            "ambiguous native tool groups: {ambiguous:?}"
        );
    }

    #[test]
    fn builtins_legacy_aliases_resolve_to_old_tool_sets() {
        let csv_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/design/244-tools.csv");
        let csv = std::fs::read_to_string(&csv_path).unwrap();
        let mut old_sets: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        let mut all_native = Vec::new();
        for line in csv.lines().skip(1) {
            let mut cols = line.split(',');
            let Some(name) = cols.next() else { continue };
            let Some(old_cat) = cols.next() else { continue };
            if old_cat.is_empty() || old_cat == "loop_local" {
                continue;
            }
            all_native.push(name.to_owned());
            old_sets
                .entry(old_cat.to_owned())
                .or_default()
                .push(name.to_owned());
        }
        for tools in old_sets.values_mut() {
            tools.sort();
        }
        all_native.sort();

        // cat:other -> exact same 67 tools as before.
        let other_hide: HashSet<String> = [category_key("other")].into_iter().collect();
        let resolved_other: Vec<String> = all_native
            .iter()
            .filter(|n| set_hides_tool(&other_hide, n, category_of(n)))
            .cloned()
            .collect();
        assert_eq!(resolved_other, old_sets["cat:other"], "cat:other mismatch");

        // cat:agents -> exact same 12 tools as before.
        let agents_hide: HashSet<String> = [category_key("agents")].into_iter().collect();
        let resolved_agents: Vec<String> = all_native
            .iter()
            .filter(|n| set_hides_tool(&agents_hide, n, category_of(n)))
            .cloned()
            .collect();
        assert_eq!(
            resolved_agents, old_sets["cat:agents"],
            "cat:agents mismatch"
        );

        // cat:output -> covers all 27 old cat:output tools (plus display tools show_time, web_views).
        let output_hide: HashSet<String> = [category_key("output")].into_iter().collect();
        let resolved_output: HashSet<String> = all_native
            .iter()
            .filter(|n| set_hides_tool(&output_hide, n, category_of(n)))
            .cloned()
            .collect();
        for tool in &old_sets["cat:output"] {
            assert!(
                resolved_output.contains(tool),
                "cat:output missing legacy tool {tool}"
            );
        }
        let mut expected_output: HashSet<String> = old_sets["cat:output"].iter().cloned().collect();
        expected_output.insert("show_time".to_owned());
        expected_output.insert("web_views".to_owned());
        assert_eq!(resolved_output, expected_output, "cat:output mismatch");

        // cat:setup -> hides the 9 mutating MCP/skill setup tools while leaving load_skill on.
        let setup_hide: HashSet<String> = [category_key("setup")].into_iter().collect();
        let resolved_setup: Vec<String> = all_native
            .iter()
            .filter(|n| set_hides_tool(&setup_hide, n, category_of(n)))
            .cloned()
            .collect();
        let expected_setup: Vec<String> = old_sets["cat:setup"]
            .iter()
            .filter(|n| n.as_str() != "load_skill")
            .cloned()
            .collect();
        assert_eq!(resolved_setup, expected_setup, "cat:setup mismatch");
        assert!(!set_hides_tool(
            &setup_hide,
            "load_skill",
            category_of("load_skill")
        ));

        // Alias targets are all valid live categories.
        for alias in CATEGORY_ALIASES {
            assert!(is_known_category_or_alias(alias.id));
            assert_eq!(alias.key, category_key(alias.id));
            for g in alias.groups {
                assert!(
                    category(g).is_some(),
                    "alias {} targets unknown group {g}",
                    alias.id
                );
            }
        }
    }

    #[test]
    fn builtins_category_ids_are_unique_and_other_is_last() {
        let ids: HashSet<&str> = CATEGORIES.iter().map(|c| c.id).collect();
        assert_eq!(ids.len(), CATEGORIES.len());
        assert_eq!(CATEGORIES.last().unwrap().id, OTHER);
        assert!(CATEGORIES.iter().all(|c| !c.description.is_empty()));
        assert!(category("files").is_some() && category("nope").is_none());
    }

    #[test]
    fn builtins_summary_is_first_paragraph_cut_on_a_char_boundary() {
        assert_eq!(summary("One line.\n\nMore.\n\nEven more."), "One line.");
        assert_eq!(summary("  a\nb\n   \nc"), "a\nb");
        assert_eq!(summary("short"), "short");
        let long = "é".repeat(SUMMARY_CHARS + 5);
        let s = summary(&long);
        assert_eq!(s.chars().count(), SUMMARY_CHARS + 1);
        assert!(s.ends_with('…'));
        assert_eq!(
            summary(&"x".repeat(SUMMARY_CHARS)),
            "x".repeat(SUMMARY_CHARS)
        );
    }

    /// `tools.builtins.disabled:` left empty is no switch; missing is too.
    #[test]
    fn builtins_config_null_or_missing_is_empty() {
        use figment::providers::{Format as _, Yaml};
        let read = |yaml: &str| {
            figment::Figment::new()
                .merge(Yaml::string(yaml))
                .extract_inner::<BuiltinsConfig>("tools.builtins")
                .map_err(Box::new)
        };
        assert!(
            read("tools:\n  builtins:\n    disabled:\n")
                .unwrap()
                .disabled
                .is_empty()
        );
        assert!(
            read("tools:\n  builtins:\n    other: 1\n")
                .unwrap()
                .disabled
                .is_empty()
        );
        assert_eq!(
            read("tools:\n  builtins:\n    disabled: [\"cat:web\"]\n")
                .unwrap()
                .disabled,
            ["cat:web"]
        );
        assert!(read("tools:\n  builtins:\n    disabled: 3\n").is_err());
    }
}
