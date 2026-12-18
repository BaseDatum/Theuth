//! In-daemon guard enforcement for `guard: sandboxed` sessions (design doc 232 §17.1 H1–H4).
//!
//! Built-in tools run inside the daemon process rather than under the OS sandbox trampoline,
//! so `ToolRegistry` dispatch calls [`check_call`] before executing any tool in a guarded
//! session and [`filter_output`] after `grep`/`glob` finish.
//!
//! Bare and unguarded sessions (`overlay.is_none()` or `!overlay.guarded`) bypass this module
//! completely with zero behavior change.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use access_rules::{
    Decision, Fence, check_host, check_host_fenced, check_host_fenced_with_ips,
    check_path_with_home, check_url, check_url_fenced, resolve_realpath,
};
use kameo::actor::ActorRef;
use runtime::SessionId;
use serde_json::Value;

use crate::ToolOutput;
use crate::jobs::{JOBS_ACTOR, Jobs, lock, ownership_for, terminal_bound_envs};
use crate::spawn_wrap::{
    GuardPathGrant, PerEnvOverlay, SessionOverlay, cached_session_overlay,
    extract_env_names_from_json, spawn_wrap,
};

/// Format the environment label shown in denial errors (`denied by environment <env>: <reason>`).
fn env_label(overlay: &SessionOverlay) -> String {
    if overlay.env_names.is_empty() {
        "environment".to_owned()
    } else {
        overlay.env_names.join(", ")
    }
}

fn deny_msg(overlay: &SessionOverlay, reason: &str) -> String {
    format!("denied by environment {}: {reason}", env_label(overlay))
}

/// Build the full path grant list for a guarded session: explicit + login + preset grants from
/// `overlay.path_grants` plus implicit grants for the session's `cwd` and `config_dir` (§17.1 H1).
#[must_use]
pub fn effective_path_grants(session: SessionId, overlay: &SessionOverlay) -> Vec<GuardPathGrant> {
    let read_only = overlay.rules.as_deref() == Some("read_only");
    let mut grants = Vec::with_capacity(overlay.path_grants.len() + 2);
    grants.extend(overlay.path_grants.iter().cloned());

    if let Some(cwd) = crate::seat::seat_of(session).cwd {
        let s = cwd.to_string_lossy().replace('\\', "/");
        let glob = if s == "/" {
            "/**".to_owned()
        } else {
            format!("{}/**", s.trim_end_matches('/'))
        };
        grants.push(GuardPathGrant {
            glob,
            write: !read_only,
        });
    }
    if let Some(dir) = &overlay.config_dir {
        let s = dir.to_string_lossy().replace('\\', "/");
        let base = s.trim_end_matches('/');
        let glob = if s == "/" {
            "/**".to_owned()
        } else {
            format!("{base}/**")
        };
        // Materialized environment configs (AWS/kube/credential files) are read-only to the agent;
        // only `shell-state.json` is writable (unless the environment itself is read-only).
        grants.push(GuardPathGrant { glob, write: false });
        if !read_only {
            let state_glob = if s == "/" {
                "/shell-state.json".to_owned()
            } else {
                format!("{base}/shell-state.json")
            };
            grants.push(GuardPathGrant {
                glob: state_glob,
                write: true,
            });
        }
    }
    grants
}

/// Parse the effective [`Fence`] from `overlay.fence` (defaulting empty to `Open`, unknown to
/// fail-closed `Strict`).
#[must_use]
pub fn effective_fence(overlay: &SessionOverlay) -> Fence {
    let trimmed = overlay.fence.trim();
    if trimmed.is_empty() {
        return Fence::Open;
    }
    trimmed.parse::<Fence>().unwrap_or(Fence::Strict)
}

/// Evaluate filesystem access for `path` under `overlay`'s fence (§20.3):
/// - `open` / `standard`: allow everything EXCEPT `overlay.deny_paths`, `data_dir`, and writes
///   into `overlay.config_dir` (except `shell-state.json`), canonicalizing both sides via
///   `resolve_realpath`.
/// - `strict`: allow-list via `effective_path_grants`.
fn check_path_for_overlay(
    session: SessionId,
    overlay: &SessionOverlay,
    path: &Path,
    write: bool,
    data_dir: Option<&Path>,
) -> Decision {
    let read_only = overlay.rules.as_deref() == Some("read_only");
    match effective_fence(overlay) {
        Fence::Strict => {
            let grants = effective_path_grants(session, overlay);
            check_path_with_home(&grants, path, write, None, read_only)
        }
        Fence::Open | Fence::Standard => {
            if write && read_only {
                return Decision::deny(None, "environment is read-only");
            }
            let target_canon = match resolve_realpath(path, None) {
                Ok(p) => p,
                Err(e) => return Decision::deny(None, e),
            };
            // Materialized config_dir is read-only except `shell-state.json` in all fences.
            if let Some(dir) = &overlay.config_dir
                && !dir.as_os_str().is_empty()
                && let Ok(cfg_canon) = resolve_realpath(dir, None)
                && (target_canon == cfg_canon || target_canon.starts_with(&cfg_canon))
            {
                if !write {
                    return Decision::allow(
                        Some(dir.display().to_string()),
                        "allowed read in environment config directory",
                    );
                }
                if target_canon == cfg_canon.join("shell-state.json") {
                    return Decision::allow(
                        Some(cfg_canon.join("shell-state.json").display().to_string()),
                        "allowed write to shell-state.json",
                    );
                }
                return Decision::deny(
                    Some(dir.display().to_string()),
                    "environment config directory is read-only (only shell-state.json is writable)",
                );
            }
            for deny in &overlay.deny_paths {
                if deny.as_os_str().is_empty() {
                    continue;
                }
                if let Ok(deny_canon) = resolve_realpath(deny, None)
                    && (target_canon == deny_canon || target_canon.starts_with(&deny_canon))
                {
                    return Decision::deny(
                        Some(deny.display().to_string()),
                        format!("denied path {}", deny.display()),
                    );
                }
            }
            if let Some(dir) = data_dir
                && !dir.as_os_str().is_empty()
                && let Ok(data_canon) = resolve_realpath(dir, None)
                && (target_canon == data_canon || target_canon.starts_with(&data_canon))
            {
                return Decision::deny(
                    Some(dir.display().to_string()),
                    format!("denied theuth data directory {}", dir.display()),
                );
            }
            Decision::allow(None, "allowed by open/standard fence")
        }
    }
}

/// Check whether `path` is allowed for reading in `session` when guarded; returns `true` for
/// bare/unguarded sessions. Used by `grep` and `glob` walkers so ungranted files are skipped
/// before they are opened.
#[must_use]
pub fn path_allowed_for_session(session: SessionId, path: &Path) -> bool {
    path_allowed_for_session_with_data_dir(session, path, None)
}

/// Variant of [`path_allowed_for_session`] that also denies paths inside the theuth `data_dir`
/// under `open`/`standard` fences.
#[must_use]
pub fn path_allowed_for_session_with_data_dir(
    session: SessionId,
    path: &Path,
    data_dir: Option<&Path>,
) -> bool {
    let Some(overlay) = cached_session_overlay(session) else {
        return true;
    };
    if !overlay.guarded {
        return true;
    }
    check_path_for_overlay(session, &overlay, path, false, data_dir).allow
}

/// Resolve a raw path argument against `base` (when relative) while preserving leading `~`
/// so `access-rules` expands `~` to the user's home directory rather than treating it as relative.
fn resolve_arg_path(session: SessionId, base: Option<&Path>, raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" || trimmed.starts_with("~/") {
        return PathBuf::from(trimmed);
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    if let Some(base) = base {
        return base.join(p);
    }
    crate::seat::resolve(session, p)
}

// ---------------------------------------------------------------------------
// H1: Per-tool filesystem path table
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum PathArgKind {
    /// Plain string path argument (`path`, `root`, `cwd`, `file_a`, `file_b`, `dest`).
    Path,
    /// Array of string path arguments (`files`, `edited`, `paths`).
    PathArray,
    /// Text-ref argument (`path#anchor` or `clip:<name>`).
    TextRef,
    /// Argument that may be either an internal id/URI or a filesystem path.
    MaybePath,
}

#[derive(Clone, Copy)]
struct PathArgRule {
    tool: &'static str,
    field: &'static str,
    kind: PathArgKind,
    write: bool,
}

/// Generic per-tool table mapping built-in tools to their filesystem path arguments (§17.1 H1).
/// `grep` and `glob` are handled separately via result filtering (never hard-errored).
const PATH_ARG_RULES: &[PathArgRule] = &[
    PathArgRule {
        tool: "read_file",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "write_file",
        field: "path",
        kind: PathArgKind::Path,
        write: true,
    },
    PathArgRule {
        tool: "archive_extract",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "archive_extract",
        field: "out_dir",
        kind: PathArgKind::Path,
        write: true,
    },
    PathArgRule {
        tool: "edit",
        field: "path",
        kind: PathArgKind::Path,
        write: true,
    },
    PathArgRule {
        tool: "list_dir",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "move_text",
        field: "src",
        kind: PathArgKind::TextRef,
        write: true,
    },
    PathArgRule {
        tool: "move_text",
        field: "before",
        kind: PathArgKind::TextRef,
        write: true,
    },
    PathArgRule {
        tool: "move_text",
        field: "after",
        kind: PathArgKind::TextRef,
        write: true,
    },
    PathArgRule {
        tool: "move_text",
        field: "at",
        kind: PathArgKind::TextRef,
        write: true,
    },
    PathArgRule {
        tool: "copy_text",
        field: "src",
        kind: PathArgKind::TextRef,
        write: false,
    },
    PathArgRule {
        tool: "copy_text",
        field: "before",
        kind: PathArgKind::TextRef,
        write: true,
    },
    PathArgRule {
        tool: "copy_text",
        field: "after",
        kind: PathArgKind::TextRef,
        write: true,
    },
    PathArgRule {
        tool: "copy_text",
        field: "at",
        kind: PathArgKind::TextRef,
        write: true,
    },
    PathArgRule {
        tool: "clip",
        field: "src",
        kind: PathArgKind::TextRef,
        write: false,
    },
    PathArgRule {
        tool: "indent",
        field: "path",
        kind: PathArgKind::Path,
        write: true,
    },
    PathArgRule {
        tool: "doc_attach",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "doc_export",
        field: "dest",
        kind: PathArgKind::Path,
        write: true,
    },
    PathArgRule {
        tool: "doc_read",
        field: "doc",
        kind: PathArgKind::MaybePath,
        write: false,
    },
    PathArgRule {
        tool: "doc_read_attachment",
        field: "path",
        kind: PathArgKind::MaybePath,
        write: false,
    },
    PathArgRule {
        tool: "artifact_read",
        field: "artifact",
        kind: PathArgKind::MaybePath,
        write: false,
    },
    PathArgRule {
        tool: "show",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "show_file",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "show_diff",
        field: "file_a",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "show_diff",
        field: "file_b",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "file_inspect",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "file_query",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "file_render",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "file_convert",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "file_diff",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "file_diff",
        field: "b",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "file_edit",
        field: "path",
        kind: PathArgKind::Path,
        write: true,
    },
    PathArgRule {
        tool: "file_edit",
        field: "out",
        kind: PathArgKind::Path,
        write: true,
    },
    PathArgRule {
        tool: "show_diff",
        field: "paths",
        kind: PathArgKind::PathArray,
        write: false,
    },
    PathArgRule {
        tool: "code_find",
        field: "root",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "code_outline",
        field: "root",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "code_outline",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "code_refs",
        field: "root",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "code_map",
        field: "root",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "code_map",
        field: "edited",
        kind: PathArgKind::PathArray,
        write: false,
    },
    PathArgRule {
        tool: "code_symbol",
        field: "root",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "code_impact",
        field: "root",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "code_impact",
        field: "files",
        kind: PathArgKind::PathArray,
        write: false,
    },
    PathArgRule {
        tool: "code_overview",
        field: "root",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "project_profile",
        field: "root",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "interpreters",
        field: "cwd",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "shell",
        field: "cwd",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "start",
        field: "cwd",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "show_pty",
        field: "cwd",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "spawn_subagent",
        field: "cwd",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "source_add",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "page_preview",
        field: "path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "send_message",
        field: "files",
        kind: PathArgKind::PathArray,
        write: false,
    },
    PathArgRule {
        tool: "message_user",
        field: "files",
        kind: PathArgKind::PathArray,
        write: false,
    },
    PathArgRule {
        tool: "doc_create",
        field: "root",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "schedule",
        field: "cwd",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "computer_clipboard_write",
        field: "image_path",
        kind: PathArgKind::Path,
        write: false,
    },
    PathArgRule {
        tool: "computer_clipboard_write",
        field: "files",
        kind: PathArgKind::PathArray,
        write: false,
    },
];

fn looks_like_fs_path(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    // Internal document/artifact URIs are never filesystem paths.
    for scheme in [
        "note:",
        "knowledge:",
        "source:",
        "meeting:",
        "notebook:",
        "artifact:",
        "theuth://",
    ] {
        if t.starts_with(scheme) {
            return false;
        }
    }
    t == "~"
        || t.starts_with("~/")
        || t.starts_with('/')
        || t.starts_with("./")
        || t.starts_with("../")
        || t.contains("/../")
        || t.ends_with("/..")
}

fn extract_textref_path(s: &str) -> Option<&str> {
    let t = s.trim();
    if t.is_empty() || t.starts_with("clip:") {
        return None;
    }
    match t.rsplit_once('#') {
        Some((path, _)) if !path.is_empty() => Some(path),
        _ => None,
    }
}

fn check_fs_args(
    session: SessionId,
    tool: &str,
    args: &Value,
    overlay: &SessionOverlay,
    data_dir: Option<&Path>,
) -> Result<(), String> {
    let Some(obj) = args.as_object() else {
        return Ok(());
    };
    let mut matching_rules = PATH_ARG_RULES.iter().filter(|r| r.tool == tool).peekable();
    if matching_rules.peek().is_none() {
        return Ok(());
    }

    // For `code_*` tools that accept an explicit `root` alongside relative `path`/`files`,
    // resolve relative paths against that `root`.
    let explicit_base: Option<PathBuf> = obj
        .get("root")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|s| resolve_arg_path(session, None, s));

    for rule in matching_rules {
        let Some(val) = obj.get(rule.field) else {
            continue;
        };
        let base = if rule.field == "root" {
            None
        } else {
            explicit_base.as_deref()
        };
        match rule.kind {
            PathArgKind::Path => {
                if let Some(s) = val.as_str()
                    && !s.trim().is_empty()
                {
                    let resolved = resolve_arg_path(session, base, s);
                    let d =
                        check_path_for_overlay(session, overlay, &resolved, rule.write, data_dir);
                    if !d.allow {
                        return Err(deny_msg(overlay, &format!("{} ({s})", d.reason)));
                    }
                }
            }
            PathArgKind::PathArray => {
                if let Some(arr) = val.as_array() {
                    for item in arr {
                        if let Some(s) = item.as_str()
                            && !s.trim().is_empty()
                        {
                            let resolved = resolve_arg_path(session, base, s);
                            let d = check_path_for_overlay(
                                session, overlay, &resolved, rule.write, data_dir,
                            );
                            if !d.allow {
                                return Err(deny_msg(overlay, &format!("{} ({s})", d.reason)));
                            }
                        }
                    }
                }
            }
            PathArgKind::TextRef => {
                if let Some(s) = val.as_str()
                    && let Some(path_str) = extract_textref_path(s)
                {
                    let resolved = resolve_arg_path(session, None, path_str);
                    let d =
                        check_path_for_overlay(session, overlay, &resolved, rule.write, data_dir);
                    if !d.allow {
                        return Err(deny_msg(overlay, &format!("{} ({path_str})", d.reason)));
                    }
                }
            }
            PathArgKind::MaybePath => {
                if let Some(s) = val.as_str()
                    && looks_like_fs_path(s)
                {
                    let resolved = resolve_arg_path(session, None, s);
                    let d =
                        check_path_for_overlay(session, overlay, &resolved, rule.write, data_dir);
                    if !d.allow {
                        return Err(deny_msg(overlay, &format!("{} ({s})", d.reason)));
                    }
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// H2: Daemon-side network tools & headless browser proxy gate
// ---------------------------------------------------------------------------

/// Direct URL tools checked via `access_rules::check_url_fenced` against `overlay.host_rules`.
const URL_ARG_TOOLS: &[(&str, &str)] = &[
    ("http_request", "url"),
    ("read_url", "url"),
    ("scrape_url", "url"),
    ("crawl", "url"),
    ("map_site", "url"),
    ("site_routes", "url"),
    ("site_learn", "url"),
    ("source_add", "url"),
    ("computer_open", "url"),
    ("desktop_handoff", "url"),
    ("show_web", "url"),
    ("browser_open", "url"),
    ("browser_tabs", "url"),
    ("browser_run", "url"),
];

/// Admin, unsandboxed process/script execution, and host-egress/ingress tools unconditionally
/// DENIED in all guarded sessions (regardless of fence or `allow_host_automation`): MCP admin,
/// skill admin, plugin admin, public sharing, Bitwarden Send creation, webhook endpoint/replay,
/// `env_test`, autoresearch/experiment runners, unsandboxed interpreter/git probes, schedules,
/// and Deck script execution (which runs in a separate unguarded Deck session).
const DENIED_GUARDED_TOOLS: &[&str] = &[
    // MCP admin
    "add_mcp_server",
    "remove_mcp_server",
    "add_mcp_repo",
    "sync_mcp",
    // Skill admin
    "add_skill",
    "remove_skill",
    "add_skill_repo",
    "remove_skill_repo",
    "sync_skills",
    "skill_learned_edit",
    // Plugin admin
    "plugin_new",
    "plugin_install",
    "plugin_uninstall",
    "plugin_enable",
    "plugin_disable",
    "plugin_restart",
    "plugin_approve_request",
    // Host sharing, external secret sends, and public webhook ingress/replay
    "share_publish",
    "chat_share",
    "secret_send_create",
    "event_endpoint_create",
    "event_replay",
    // Environment test runner (can materialize other approved environments & secrets)
    "env_test",
    // Autoresearch & experiment runners (spawn unsandboxed /bin/bash and git on the engine)
    "autoresearch_draft",
    "autoresearch_probe",
    "autoresearch_start",
    "autoresearch_control",
    "autoresearch_launch",
    "autoresearch_launch_card",
    "experiment_run",
    "experiment_begin",
    "experiment_log",
    "experiment_notes",
    // Unsandboxed engine process/script runners and unguarded-session spawners
    "interpreters",
    "schedule",
    "show_diff",
    "deck_script_check",
    "deck_script_propose",
    "deck_script_run",
    "deck_interact",
    "deck_runtime",
];

fn check_denied_guarded_tools(tool: &str, overlay: &SessionOverlay) -> Result<(), String> {
    if DENIED_GUARDED_TOOLS.contains(&tool) {
        return Err(deny_msg(
            overlay,
            &format!("{tool} is denied in guarded sessions"),
        ));
    }
    Ok(())
}

/// `net_*` tools forward to another mesh engine when `engine` names one (netmon `netmon_call`); a guarded
/// session's fence does not reach that engine, so forwarding is denied (`engine` empty or `local` runs here).
fn check_net_engine(tool: &str, args: &Value, overlay: &SessionOverlay) -> Result<(), String> {
    if !tool.starts_with("net_") {
        return Ok(());
    }
    let engine = args
        .as_object()
        .and_then(|o| o.get("engine"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("local"));
    if let Some(engine) = engine {
        return Err(deny_msg(
            overlay,
            &format!("{tool} on another engine (`{engine}`) is denied in guarded sessions"),
        ));
    }
    Ok(())
}

/// Enforce MCP server allowlist for `source_add` when `mcp` is provided (regardless of fence).
fn check_source_add_mcp(tool: &str, args: &Value, overlay: &SessionOverlay) -> Result<(), String> {
    if tool != "source_add" {
        return Ok(());
    }
    let Some(mcp) = args.as_object().and_then(|o| o.get("mcp")) else {
        return Ok(());
    };
    if mcp.is_null() {
        return Ok(());
    }
    let server = mcp
        .as_object()
        .and_then(|m| m.get("server"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(server) = server else {
        return Err(deny_msg(
            overlay,
            "source_add mcp argument missing server name (fail closed)",
        ));
    };
    if !overlay.mcp_servers.iter().any(|s| s == server) {
        return Err(deny_msg(
            overlay,
            &format!(
                "source_add with unlisted MCP server `{server}` is denied in guarded sessions"
            ),
        ));
    }
    Ok(())
}

/// Enforce path and URL rules on `wb_place` and `wb_update` `source` objects (`Source::Image.path`
/// and `Source::Web.url`) in guarded sessions.
fn check_wb_source(
    session: SessionId,
    tool: &str,
    args: &Value,
    overlay: &SessionOverlay,
    data_dir: Option<&Path>,
) -> Result<(), String> {
    if !matches!(tool, "wb_place" | "wb_update") {
        return Ok(());
    }
    let Some(source) = args.as_object().and_then(|o| o.get("source")) else {
        return Ok(());
    };
    let Some(src_obj) = source.as_object() else {
        return Ok(());
    };
    let kind = src_obj.get("t").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "image" => {
            if let Some(raw_path) = src_obj
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let resolved = resolve_arg_path(session, None, raw_path);
                let d = check_path_for_overlay(session, overlay, &resolved, false, data_dir);
                if !d.allow {
                    return Err(deny_msg(overlay, &format!("{} ({raw_path})", d.reason)));
                }
            }
        }
        "web" => {
            if let Some(url) = src_obj
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                check_url_for_overlay(overlay, url)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Default web search provider hosts checked by `search_web` (§17.1 H2).
const DEFAULT_SEARCH_HOSTS: &[&str] = &[
    "www.google.com",
    "www.bing.com",
    "search.brave.com",
    "api.search.brave.com",
    "html.duckduckgo.com",
    "api.qwant.com",
];

fn provider_hosts(provider: &str) -> &'static [&'static str] {
    match provider.to_ascii_lowercase().as_str() {
        "google" => &["www.google.com"],
        "bing" => &["www.bing.com"],
        "brave" => &["search.brave.com", "api.search.brave.com"],
        "duckduckgo" | "ddg" => &["html.duckduckgo.com"],
        "qwant" => &["api.qwant.com"],
        "wikipedia" => &["en.wikipedia.org"],
        "github" => &["api.github.com"],
        "arxiv" => &["export.arxiv.org"],
        "firecrawl" => &["api.firecrawl.dev"],
        _ => &[],
    }
}

fn check_network_args(
    session: SessionId,
    tool: &str,
    args: &Value,
    overlay: &SessionOverlay,
) -> Result<(), String> {
    let obj = args.as_object();

    // Browser tools that touch host webview tiles or host browser profile cookies are always
    // denied in guarded sessions.
    if matches!(
        tool,
        "browser_attach" | "browser_import_cookies" | "browser_list_profiles"
    ) {
        return Err(deny_msg(
            overlay,
            &format!("{tool} is denied in guarded sessions"),
        ));
    }

    // §20.3: open fence allows all network traffic without host rules or proxy enforcement.
    let fence = effective_fence(overlay);
    if fence == Fence::Open {
        return Ok(());
    }

    // 1. Direct URL checks (`http_request`, `read_url`, `scrape_url`, `crawl`, `map_site`,
    //    `site_learn`, `site_routes`, `browser_open`, `browser_tabs`, `computer_open`, `show_web`).
    for (rule_tool, field) in URL_ARG_TOOLS {
        if *rule_tool == tool
            && let Some(url) = obj.and_then(|o| o.get(*field)).and_then(Value::as_str)
            && !url.trim().is_empty()
        {
            let d = check_url_fenced(fence, &overlay.host_rules, url);
            if !d.allow {
                return Err(deny_msg(overlay, &format!("{} ({url})", d.reason)));
            }
        }
    }

    // 2. `browser_*` and `site_learn` require a live per-session guard proxy so subresources
    //    and in-page navigations (e.g. `browser_click`) cannot bypass `host_rules` / standard fence.
    if tool.starts_with("browser_") || tool == "site_learn" {
        let has_proxy = spawn_wrap().and_then(|w| w.proxy_url(session)).is_some();
        if !has_proxy {
            return Err(deny_msg(
                overlay,
                &format!("{tool} is denied in guarded sessions without a per-session guard proxy"),
            ));
        }
    }

    // 3. `site_call`: route id is `<domain>:<METHOD>:<path>` (or a URL).
    if tool == "site_call" {
        let route = obj
            .and_then(|o| o.get("route"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let d = if route.starts_with("http://") || route.starts_with("https://") {
            check_url_fenced(fence, &overlay.host_rules, route)
        } else if let Some((host, _)) = route.split_once(':') {
            check_host_fenced(fence, &overlay.host_rules, host, Some(443))
        } else {
            Decision::deny(None, format!("cannot determine host for route `{route}`"))
        };
        if !d.allow {
            return Err(deny_msg(overlay, &format!("{} ({route})", d.reason)));
        }
    }

    // 4. `search_web`: requires host grant for the search provider host(s) (and `site` if given).
    if tool == "search_web" {
        if let Some(site) = obj
            .and_then(|o| o.get("site"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            let d = check_host_fenced(fence, &overlay.host_rules, site, Some(443));
            if !d.allow {
                return Err(deny_msg(
                    overlay,
                    &format!("{} (search_web site {site})", d.reason),
                ));
            }
        }

        let explicit_providers: Vec<&str> = obj
            .and_then(|o| o.get("providers"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        if !explicit_providers.is_empty() {
            for prov in explicit_providers {
                let hosts = provider_hosts(prov);
                let allowed = if hosts.is_empty() {
                    // Unknown external provider: allowed in standard fence, or in strict if `*` grants public hosts.
                    check_host_fenced(fence, &overlay.host_rules, "search.invalid", Some(443)).allow
                } else {
                    hosts
                        .iter()
                        .any(|h| check_host_fenced(fence, &overlay.host_rules, h, Some(443)).allow)
                };
                if !allowed {
                    return Err(deny_msg(
                        overlay,
                        &format!("default deny (search_web provider `{prov}` host not granted)"),
                    ));
                }
            }
        } else {
            let any_allowed = DEFAULT_SEARCH_HOSTS
                .iter()
                .any(|h| check_host_fenced(fence, &overlay.host_rules, h, Some(443)).allow);
            if !any_allowed {
                return Err(deny_msg(
                    overlay,
                    "default deny (search_web requires host grant for a search provider)",
                ));
            }
        }
    }

    // 5. `search_x`: calls xAI's `api.x.ai`.
    if tool == "search_x" {
        let d = check_host_fenced(fence, &overlay.host_rules, "api.x.ai", Some(443));
        if !d.allow {
            return Err(deny_msg(
                overlay,
                &format!("{} (search_x requires host grant for api.x.ai)", d.reason),
            ));
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// H4: Host automation, cross-session terminals, and remote subagents
// ---------------------------------------------------------------------------

fn is_local_acp_harness(data_dir: Option<&Path>, agent: &str) -> bool {
    let Some(dir) = data_dir else {
        return false;
    };
    let path = dir.join("acp").join("agents.yaml");
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(val) = serde_yaml::from_str::<serde_yaml::Value>(&text) else {
        return false;
    };
    val.as_mapping()
        .is_some_and(|m| m.contains_key(serde_yaml::Value::String(agent.to_owned())))
}

fn check_host_automation(
    session: SessionId,
    tool: &str,
    args: &Value,
    overlay: &SessionOverlay,
    data_dir: Option<&Path>,
) -> Result<(), String> {
    if overlay.allow_host_automation {
        return Ok(());
    }

    if tool.starts_with("computer_")
        || matches!(
            tool,
            "applescript" | "shortcuts" | "powershell" | "node_shell"
        )
        || tool.starts_with("sandbox_")
    {
        return Err(deny_msg(
            overlay,
            &format!(
                "{tool} is denied in guarded sessions (set policy.allow_host_automation: true to allow)"
            ),
        ));
    }

    if matches!(tool, "send" | "screen" | "wait" | "cancel_job") {
        let obj = args.as_object();
        let id = obj
            .and_then(|o| o.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let engine = obj
            .and_then(|o| o.get("engine"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if engine.is_some() || id.is_some_and(|s| s.contains(':')) {
            return Err(deny_msg(
                overlay,
                &format!("{tool} on a remote-engine terminal is denied in guarded sessions"),
            ));
        }
        let Some(id_str) = id else {
            return Err(deny_msg(
                overlay,
                &format!("{tool} missing terminal id (fail closed in guarded sessions)"),
            ));
        };
        let ownership = ActorRef::<Jobs>::lookup(JOBS_ACTOR)
            .ok()
            .flatten()
            .and_then(|jobs| ownership_for(jobs.id()))
            .ok_or_else(|| {
                deny_msg(
                    overlay,
                    &format!(
                        "{tool} denied in guarded sessions: terminal ownership registry unavailable"
                    ),
                )
            })?;
        if lock(&ownership).is_foreign(session, engine, id_str) {
            return Err(deny_msg(
                overlay,
                &format!(
                    "{tool} on terminal `{id_str}` not started by this session is denied in guarded sessions"
                ),
            ));
        }
    }

    if tool == "show_pty"
        && let Some(obj) = args.as_object()
    {
        let job = obj
            .get("job")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let engine = obj
            .get("engine")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if engine.is_some() || job.is_some_and(|s| s.contains(':')) {
            return Err(deny_msg(
                overlay,
                "show_pty on a remote-engine terminal is denied in guarded sessions",
            ));
        }
        if let Some(id_str) = job {
            let ownership = ActorRef::<Jobs>::lookup(JOBS_ACTOR)
                .ok()
                .flatten()
                .and_then(|jobs| ownership_for(jobs.id()))
                .ok_or_else(|| {
                    deny_msg(
                        overlay,
                        "show_pty denied in guarded sessions: terminal ownership registry unavailable",
                    )
                })?;
            if lock(&ownership).is_foreign(session, engine, id_str) {
                return Err(deny_msg(
                    overlay,
                    &format!(
                        "show_pty on terminal `{id_str}` not started by this session is denied in guarded sessions"
                    ),
                ));
            }
        }
    }

    if tool == "spawn_subagent"
        && let Some(agent) = args
            .as_object()
            .and_then(|o| o.get("agent"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        && (agent.contains('@') || !is_local_acp_harness(data_dir, agent))
    {
        return Err(deny_msg(
            overlay,
            &format!("spawn_subagent on remote node `{agent}` is denied in guarded sessions"),
        ));
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Public entrypoints called by ToolRegistry and guarded HTTP clients
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// 244: Setup-group data-dir write guard (when `cat:setup` is off for a session)
// ---------------------------------------------------------------------------

/// Read-only shell utilities whose plain path arguments only inspect files (output redirections
/// on the same command are still checked independently).
const READ_ONLY_SHELL_COMMANDS: &[&str] = &[
    "cat",
    "head",
    "tail",
    "less",
    "more",
    "ls",
    "stat",
    "file",
    "wc",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "diff",
    "cmp",
    "md5",
    "md5sum",
    "shasum",
    "sha256sum",
    "readlink",
    "realpath",
    "dirname",
    "basename",
    "test",
    "[",
    "jq",
    "yq",
];

fn expand_home_prefix(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with(['/', '\\']))
        && let Some(home) = std::env::home_dir()
    {
        return home.join(rest.trim_start_matches(['/', '\\']));
    }
    if let Some(rest) = trimmed
        .strip_prefix("$HOME")
        .or_else(|| trimmed.strip_prefix("${HOME}"))
        && (rest.is_empty() || rest.starts_with(['/', '\\']))
        && let Some(home) = std::env::home_dir()
    {
        return home.join(rest.trim_start_matches(['/', '\\']));
    }
    PathBuf::from(trimmed)
}

fn resolve_setup_path(session: SessionId, base: Option<&Path>, raw: &str) -> PathBuf {
    let expanded = expand_home_prefix(raw);
    if expanded.is_absolute() {
        return expanded;
    }
    if let Some(cwd) = base {
        return cwd.join(expanded);
    }
    crate::seat::resolve(session, &expanded)
}

fn check_setup_target_path(
    session: SessionId,
    tool: &str,
    base: Option<&Path>,
    raw: &str,
    data_dirs: &[PathBuf],
) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let resolved = resolve_setup_path(session, base, trimmed);
    let Some(real) = crate::seat::real(&resolved) else {
        return Err(format!(
            "{tool}: cannot safely resolve path `{trimmed}` while the `setup` tool group is off"
        ));
    };
    if crate::seat::is_setup_state(data_dirs, &real) {
        return Err(format!(
            "{tool}: writes to protected harness path `{trimmed}` are refused while the `setup` tool group is off for this session"
        ));
    }
    Ok(())
}

/// Extract write-target paths from a native mutating file tool's JSON arguments (matching
/// `ToolRegistry::native_write_paths`: `write_file`, `edit`, `indent`, `move_text`, `copy_text`,
/// `doc_export`, `download_file`, etc.).
fn extract_native_write_paths<'a>(name: &str, args: &'a Value) -> Vec<&'a str> {
    const PLAIN: &[&str] = &["path", "dest", "destination", "to", "file", "out", "output"];
    const REFS: &[&str] = &["before", "after", "at"];
    let Some(obj) = args.as_object() else {
        return Vec::new();
    };
    let plain = PLAIN.iter().filter_map(|k| obj.get(*k)?.as_str());
    let refs = REFS
        .iter()
        .chain((name == "move_text").then_some(&"src"))
        .filter_map(|k| obj.get(*k)?.as_str())
        .map(|r| r.split_once('#').map_or(r, |(p, _)| p));
    plain
        .chain(refs)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Split a shell command string into pipeline/list segments on unquoted `;`, `&&`, `||`, `|`,
/// `\n`, or background `&` (preserving `&>` / `&>>` redirections inside the segment).
fn split_shell_segments(cmd: &str) -> Vec<String> {
    let bytes = cmd.as_bytes();
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(b'\'') => {
                cur.push(b as char);
                if b == b'\'' {
                    quote = None;
                }
                i += 1;
            }
            Some(b'"') => {
                if b == b'\\' && i + 1 < bytes.len() {
                    cur.push(b as char);
                    cur.push(bytes[i + 1] as char);
                    i += 2;
                    continue;
                }
                cur.push(b as char);
                if b == b'"' {
                    quote = None;
                }
                i += 1;
            }
            Some(_) => unreachable!(),
            None => {
                if b == b'\\' && i + 1 < bytes.len() {
                    cur.push(b as char);
                    cur.push(bytes[i + 1] as char);
                    i += 2;
                    continue;
                }
                if b == b'\'' || b == b'"' {
                    quote = Some(b);
                    cur.push(b as char);
                    i += 1;
                    continue;
                }
                if b == b';' || b == b'\n' {
                    if !cur.trim().is_empty() {
                        out.push(std::mem::take(&mut cur));
                    } else {
                        cur.clear();
                    }
                    i += 1;
                    continue;
                }
                if b == b'|' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'|' {
                        i += 2;
                    } else {
                        i += 1;
                    }
                    if !cur.trim().is_empty() {
                        out.push(std::mem::take(&mut cur));
                    } else {
                        cur.clear();
                    }
                    continue;
                }
                if b == b'&' {
                    // Keep `&>` and `&>>` redirections inside the segment.
                    if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                        cur.push('&');
                        cur.push('>');
                        i += 2;
                        continue;
                    }
                    // Keep `>&` fd-duplication inside the segment.
                    if cur.ends_with('>') {
                        cur.push('&');
                        i += 1;
                        continue;
                    }
                    if i + 1 < bytes.len() && bytes[i + 1] == b'&' {
                        i += 2;
                    } else {
                        i += 1;
                    }
                    if !cur.trim().is_empty() {
                        out.push(std::mem::take(&mut cur));
                    } else {
                        cur.clear();
                    }
                    continue;
                }
                cur.push(b as char);
                i += 1;
            }
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
enum ShellItem {
    Word(String),
    RedirectOut(String),
}

/// Tokenize one shell segment into words and output-redirection targets (`>`, `>>`, `>|`, `&>`,
/// `&>>`, `<>`, `<fd>>`, `<fd>>>`), unquoting single/double quotes and backslash escapes.
fn tokenize_shell_segment(seg: &str) -> Vec<ShellItem> {
    let chars: Vec<char> = seg.chars().collect();
    let mut items = Vec::new();
    let mut i = 0;

    let read_word = |pos: &mut usize| -> String {
        let mut word = String::new();
        let mut quote: Option<char> = None;
        while *pos < chars.len() {
            let c = chars[*pos];
            match quote {
                Some('\'') => {
                    if c == '\'' {
                        quote = None;
                    } else {
                        word.push(c);
                    }
                    *pos += 1;
                }
                Some('"') => {
                    if c == '\\' && *pos + 1 < chars.len() {
                        let next = chars[*pos + 1];
                        if matches!(next, '"' | '\\' | '$' | '`') {
                            word.push(next);
                        } else {
                            word.push('\\');
                            word.push(next);
                        }
                        *pos += 2;
                    } else if c == '"' {
                        quote = None;
                        *pos += 1;
                    } else {
                        word.push(c);
                        *pos += 1;
                    }
                }
                Some(_) => unreachable!(),
                None => {
                    if c.is_whitespace() || matches!(c, '>' | '<') {
                        break;
                    }
                    if c == '&' && *pos + 1 < chars.len() && chars[*pos + 1] == '>' {
                        break;
                    }
                    if c == '\\' && *pos + 1 < chars.len() {
                        word.push(chars[*pos + 1]);
                        *pos += 2;
                    } else if c == '\'' || c == '"' {
                        quote = Some(c);
                        *pos += 1;
                    } else {
                        word.push(c);
                        *pos += 1;
                    }
                }
            }
        }
        word
    };

    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        // Check for optional fd digit(s) or `&` before `>` (e.g. `1>`, `2>>`, `&>`, `&>>`), or `<>`.
        let mut op_start = i;
        if chars[op_start] == '&' && op_start + 1 < chars.len() && chars[op_start + 1] == '>' {
            op_start += 1;
        } else if chars[op_start].is_ascii_digit() {
            let mut k = op_start;
            while k < chars.len() && chars[k].is_ascii_digit() {
                k += 1;
            }
            if k < chars.len() && chars[k] == '>' {
                op_start = k;
            }
        }
        if chars[op_start] == '>'
            || (chars[op_start] == '<' && op_start + 1 < chars.len() && chars[op_start + 1] == '>')
        {
            if chars[op_start] == '<' {
                i = op_start + 2; // `<>`
            } else {
                i = op_start + 1;
                if i < chars.len() && matches!(chars[i], '>' | '|') {
                    i += 1;
                }
                // `>&2` / `>&-` is fd duplication, not a file write.
                if i < chars.len() && chars[i] == '&' {
                    i += 1;
                    let _ = read_word(&mut i);
                    continue;
                }
            }
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            let target = read_word(&mut i);
            if !target.is_empty() {
                items.push(ShellItem::RedirectOut(target));
            }
            continue;
        }
        if chars[i] == '<' {
            i += 1;
            while i < chars.len() && chars[i] == '<' {
                i += 1;
            }
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            let _ = read_word(&mut i);
            continue;
        }
        let word = read_word(&mut i);
        if !word.is_empty() {
            items.push(ShellItem::Word(word));
        }
    }
    items
}

fn unwrap_shell_head(words: &[String]) -> &[String] {
    let mut i = 0;
    while i < words.len() {
        let w = words[i].as_str();
        if let Some((k, _)) = w.split_once('=')
            && !k.is_empty()
            && k.bytes().enumerate().all(|(idx, b)| {
                b == b'_' || b.is_ascii_alphabetic() || (idx > 0 && b.is_ascii_digit())
            })
        {
            i += 1;
            continue;
        }
        let base = w.rsplit('/').next().unwrap_or(w);
        if matches!(
            base,
            "sudo" | "env" | "command" | "exec" | "nohup" | "nice" | "time" | "timeout"
        ) {
            i += 1;
            while i < words.len() && words[i].starts_with('-') {
                if words[i] == "--" {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        break;
    }
    &words[i..]
}

fn is_read_only_shell_command(prog: &str, args: &[String]) -> bool {
    if prog == "find" {
        return !args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir" | "-fprint" | "-fls"
            )
        });
    }
    if !READ_ONLY_SHELL_COMMANDS.contains(&prog) {
        return false;
    }
    !args
        .iter()
        .any(|a| a == "-i" || a == "--in-place" || a.starts_with("--in-place="))
}

fn check_shell_word_as_path(
    session: SessionId,
    tool: &str,
    cwd: Option<&Path>,
    word: &str,
    data_dirs: &[PathBuf],
) -> Result<(), String> {
    if word.is_empty() {
        return Ok(());
    }
    // Check `key=value` tokens (e.g. `of=<path>`, `--output=<path>`, `-o=<path>`).
    if let Some((_, val)) = word.split_once('=')
        && !val.is_empty()
    {
        check_setup_target_path(session, tool, cwd, val, data_dirs)?;
    }
    if word.starts_with('-') {
        // Also catch attached path options like `-o/path/to/config.yaml` or `-C/path/to/mcp`.
        if word.len() > 2 && !word.starts_with("--") {
            let tail = &word[2..];
            if tail.starts_with(['/', '~', '.']) || tail.starts_with("$HOME") {
                check_setup_target_path(session, tool, cwd, tail, data_dirs)?;
            }
        }
        return Ok(());
    }
    check_setup_target_path(session, tool, cwd, word, data_dirs)
}

fn check_setup_segment_words(
    session: SessionId,
    tool: &str,
    words: &[String],
    current_cwd: &mut Option<PathBuf>,
    data_dirs: &[PathBuf],
    depth: u8,
) -> Result<(), String> {
    let head = unwrap_shell_head(words);
    let Some(first) = head.first() else {
        return Ok(());
    };
    let prog = first.rsplit('/').next().unwrap_or(first.as_str());
    let args = &head[1..];

    if prog == "cd" {
        if let Some(dir) = args.iter().find(|a| !a.starts_with('-')) {
            *current_cwd = Some(resolve_setup_path(session, current_cwd.as_deref(), dir));
        }
        return Ok(());
    }

    // Nested shell invocation (`sh -c "..."`, `bash -lc "..."`, etc.).
    if depth < 4 && matches!(prog, "sh" | "bash" | "zsh" | "dash" | "ksh") {
        for idx in 0..args.len() {
            let flag = args[idx].as_str();
            let is_c = flag == "-c"
                || (flag.starts_with('-') && !flag.starts_with("--") && flag[1..].contains('c'));
            if is_c && let Some(script) = args.get(idx + 1) {
                check_setup_shell_command_inner(
                    session,
                    tool,
                    script,
                    current_cwd.as_deref(),
                    data_dirs,
                    depth + 1,
                )?;
            }
        }
    }

    if is_read_only_shell_command(prog, args) {
        return Ok(());
    }

    for word in args {
        check_shell_word_as_path(session, tool, current_cwd.as_deref(), word, data_dirs)?;
    }
    Ok(())
}

fn check_setup_shell_command_inner(
    session: SessionId,
    tool: &str,
    command: &str,
    initial_cwd: Option<&Path>,
    data_dirs: &[PathBuf],
    depth: u8,
) -> Result<(), String> {
    let mut current_cwd = initial_cwd.map(Path::to_path_buf);
    for seg in split_shell_segments(command) {
        let items = tokenize_shell_segment(&seg);
        let mut words = Vec::new();
        for item in items {
            match item {
                ShellItem::RedirectOut(target) => {
                    check_setup_target_path(
                        session,
                        tool,
                        current_cwd.as_deref(),
                        &target,
                        data_dirs,
                    )?;
                }
                ShellItem::Word(w) => words.push(w),
            }
        }
        check_setup_segment_words(session, tool, &words, &mut current_cwd, data_dirs, depth)?;
    }
    Ok(())
}

/// 244: enforce the data-dir write guard when the `setup` tool group is off for `session`.
///
/// Refuses writes to `<data_dir>/config.yaml` and `<data_dir>/{mcp,skills,agents,schedules,
/// prompts,environments}/` across native file-write tools (`write_file`, `edit`, `indent`,
/// `move_text`, `copy_text`, `doc_export`, `download_file`, etc.), `shell`, and `start`.
/// Read-only tools and read-only shell commands remain allowed.
pub fn check_setup_data_dir_write(
    session: SessionId,
    tool: &str,
    risk: crate::Risk,
    is_native: bool,
    args: &Value,
    data_dirs: &[PathBuf],
) -> Result<(), String> {
    if !is_native || risk < crate::Risk::Mutating || data_dirs.is_empty() {
        return Ok(());
    }
    if tool == "shell" {
        let Some(obj) = args.as_object() else {
            return Ok(());
        };
        let Some(command) = obj.get("command").and_then(Value::as_str) else {
            return Ok(());
        };
        let cwd = obj
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|c| resolve_setup_path(session, None, c))
            .or_else(|| crate::seat::cwd(session).ok());
        return check_setup_shell_command_inner(
            session,
            tool,
            command,
            cwd.as_deref(),
            data_dirs,
            0,
        );
    }
    if tool == "start" {
        let Some(obj) = args.as_object() else {
            return Ok(());
        };
        let Some(program) = obj.get("program").and_then(Value::as_str) else {
            return Ok(());
        };
        let mut words = vec![program.to_owned()];
        if let Some(arr) = obj.get("args").and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    words.push(s.to_owned());
                }
            }
        }
        let mut cwd = obj
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|c| resolve_setup_path(session, None, c))
            .or_else(|| crate::seat::cwd(session).ok());
        return check_setup_segment_words(session, tool, &words, &mut cwd, data_dirs, 0);
    }
    for raw in extract_native_write_paths(tool, args) {
        check_setup_target_path(session, tool, None, raw, data_dirs)?;
    }
    Ok(())
}

/// Enforce H1 (filesystem paths), H2 (network URLs/hosts & browser proxy), H3 (MCP allowlist
/// on `source_add`), H4 (host automation / foreign terminals / remote subagents), and
/// unconditional admin/exfiltration denials before a tool executes in a guarded session.
///
/// Returns `Ok(())` when the call is permitted or `Err(message)` when denied.
pub fn check_call(
    session: SessionId,
    tool: &str,
    args: &Value,
    overlay: &SessionOverlay,
    data_dir: Option<&Path>,
) -> Result<(), String> {
    if !overlay.guarded {
        return Ok(());
    }
    check_denied_guarded_tools(tool, overlay)?;
    check_net_engine(tool, args, overlay)?;
    check_source_add_mcp(tool, args, overlay)?;
    check_wb_source(session, tool, args, overlay, data_dir)?;
    check_host_automation(session, tool, args, overlay, data_dir)?;
    check_fs_args(session, tool, args, overlay, data_dir)?;
    check_network_args(session, tool, args, overlay)?;
    Ok(())
}

/// Evaluate a raw filesystem path against `overlay` for `session` (used by tools that resolve
/// target paths after lookup, such as `source_refresh` and whiteboard card validation).
pub fn check_path_for_session_overlay(
    session: SessionId,
    overlay: &SessionOverlay,
    raw_path: &str,
    write: bool,
    data_dir: Option<&Path>,
) -> Result<(), String> {
    if !overlay.guarded {
        return Ok(());
    }
    let resolved = resolve_arg_path(session, None, raw_path);
    let d = check_path_for_overlay(session, overlay, &resolved, write, data_dir);
    if d.allow {
        Ok(())
    } else {
        Err(deny_msg(overlay, &format!("{} ({raw_path})", d.reason)))
    }
}

/// Evaluate whether `server` is on `overlay`'s MCP server allowlist for a guarded session.
pub fn check_mcp_server_for_overlay(overlay: &SessionOverlay, server: &str) -> Result<(), String> {
    if !overlay.guarded {
        return Ok(());
    }
    let trimmed = server.trim();
    if trimmed.is_empty() || !overlay.mcp_servers.iter().any(|s| s == trimmed) {
        return Err(deny_msg(
            overlay,
            &format!("unlisted MCP server `{trimmed}` is denied in guarded sessions"),
        ));
    }
    Ok(())
}

/// Evaluate `url` against `overlay`'s fence and host rules (for initial requests and redirect
/// hops in guarded sessions).
pub fn check_url_for_overlay(overlay: &SessionOverlay, url: &str) -> Result<(), String> {
    if !overlay.guarded {
        return Ok(());
    }
    let fence = effective_fence(overlay);
    if fence == Fence::Open {
        return Ok(());
    }
    let d = check_url_fenced(fence, &overlay.host_rules, url);
    if d.allow {
        Ok(())
    } else {
        Err(deny_msg(overlay, &format!("{} ({url})", d.reason)))
    }
}

/// Evaluate `(host, port)` and its resolved `ips` against `overlay`'s fence and host rules.
/// Rejects empty IP sets or any disallowed resolved IP (fail closed, anti-DNS-rebinding).
pub fn check_resolved_ips_for_overlay(
    overlay: &SessionOverlay,
    host: &str,
    port: Option<u16>,
    ips: &[IpAddr],
) -> Result<(), String> {
    if !overlay.guarded {
        return Ok(());
    }
    let fence = effective_fence(overlay);
    if fence == Fence::Open {
        return Ok(());
    }
    if ips.is_empty() {
        return Err(deny_msg(
            overlay,
            &format!("DNS returned no addresses for `{host}` (fail closed)"),
        ));
    }
    let d = check_host_fenced_with_ips(fence, &overlay.host_rules, host, port, ips);
    if !d.allow {
        return Err(deny_msg(overlay, &format!("{} ({host})", d.reason)));
    }
    Ok(())
}

/// Validate a redirect hop URL for `session` using its cached guard overlay (no-op for bare or
/// unguarded sessions).
pub fn check_http_redirect_hop(session: SessionId, url: &str) -> Result<(), String> {
    let Some(overlay) = cached_session_overlay(session) else {
        return Ok(());
    };
    check_url_for_overlay(&overlay, url)
}

/// Validate resolved DNS IPs for `(host, port)` in `session` using its cached guard overlay
/// (no-op for bare or unguarded sessions).
pub fn check_http_resolved_ips(
    session: SessionId,
    host: &str,
    port: Option<u16>,
    ips: &[IpAddr],
) -> Result<(), String> {
    let Some(overlay) = cached_session_overlay(session) else {
        return Ok(());
    };
    check_resolved_ips_for_overlay(&overlay, host, port, ips)
}

/// `reqwest` DNS resolver enforcing `overlay`'s fence and `host_rules` on resolved IPs so
/// guarded HTTP clients never perform static-only URL checks.
struct GuardedDnsResolver {
    overlay: Arc<SessionOverlay>,
}

impl reqwest::dns::Resolve for GuardedDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let overlay = Arc::clone(&self.overlay);
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| {
                    Box::new(std::io::Error::other(format!(
                        "DNS resolve failed for `{host}`: {e}"
                    ))) as Box<dyn std::error::Error + Send + Sync>
                })?
                .collect();
            let ips: Vec<IpAddr> = addrs.iter().map(SocketAddr::ip).collect();
            if let Err(msg) = check_resolved_ips_for_overlay(&overlay, &host, None, &ips) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    msg,
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Build a `reqwest::Client` that enforces `overlay`'s host rules on every redirect hop AND
/// either routes through the session's filtering guard proxy (`SpawnWrap::proxy_url(session)`)
/// or validates every resolved IP via [`GuardedDnsResolver`] — never static-only.
pub fn guarded_http_client(
    session: SessionId,
    overlay: &SessionOverlay,
) -> anyhow::Result<reqwest::Client> {
    let proxy_url = spawn_wrap().and_then(|w| w.proxy_url(session));
    guarded_http_client_with_proxy(overlay, proxy_url.as_deref())
}

fn guarded_http_client_with_proxy(
    overlay: &SessionOverlay,
    proxy_url: Option<&str>,
) -> anyhow::Result<reqwest::Client> {
    if !overlay.guarded || effective_fence(overlay) == Fence::Open {
        return Ok(reqwest::Client::new());
    }
    let ov = Arc::new(overlay.clone());
    let ov_redirect = Arc::clone(&ov);
    let redirect = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error(std::io::Error::other("too many redirects"));
        }
        let next_url = attempt.url().as_str();
        match check_url_for_overlay(&ov_redirect, next_url) {
            Ok(()) => attempt.follow(),
            Err(msg) => attempt.error(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                msg,
            )),
        }
    });

    let mut builder = reqwest::Client::builder().redirect(redirect);
    if let Some(proxy_url) = proxy_url {
        builder = builder.proxy(reqwest::Proxy::all(proxy_url)?);
    } else {
        builder = builder.dns_resolver(Arc::new(GuardedDnsResolver { overlay: ov }));
    }
    Ok(builder.build()?)
}

/// Build a guarded `reqwest::Client` for `session` if it is currently guarded under a
/// non-open fence; returns `Ok(None)` for bare/unguarded/open sessions.
pub fn guarded_http_client_for_session(
    session: SessionId,
) -> anyhow::Result<Option<reqwest::Client>> {
    let Some(overlay) = cached_session_overlay(session) else {
        return Ok(None);
    };
    if !overlay.guarded || effective_fence(&overlay) == Fence::Open {
        return Ok(None);
    }
    guarded_http_client(session, &overlay).map(Some)
}

/// Extract the file path prefix from a `grep` output line formatted as `<path>:<line>:<text>`.
/// Returns `None` if the line does not match `<non-empty-path>:<ascii-digits>:<rest>`.
fn parse_grep_hit_path(line: &str) -> Option<&str> {
    for (idx, _) in line.match_indices(':') {
        if idx == 0 {
            continue;
        }
        let rest = &line[idx + 1..];
        if let Some((ln, _)) = rest.split_once(':')
            && !ln.is_empty()
            && ln.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(&line[..idx]);
        }
    }
    None
}

/// Filter `grep` and `glob` results in guarded sessions so entries outside grants (or under
/// `deny_paths` / `data_dir` in `open`/`standard` fences) are omitted rather than returned or
/// errored (§17.1 H1, §20.3).
pub fn filter_output(
    session: SessionId,
    tool: &str,
    args: &Value,
    overlay: &SessionOverlay,
    out: &mut ToolOutput,
) {
    filter_output_with_data_dir(session, tool, args, overlay, None, out);
}

/// Variant of [`filter_output`] accepting the theuth `data_dir` so open/standard fences also
/// filter out hits inside the theuth data directory.
pub fn filter_output_with_data_dir(
    session: SessionId,
    tool: &str,
    args: &Value,
    overlay: &SessionOverlay,
    data_dir: Option<&Path>,
    out: &mut ToolOutput,
) {
    if !overlay.guarded || out.is_error || !matches!(tool, "grep" | "glob") {
        return;
    }

    let root = args
        .as_object()
        .and_then(|o| o.get("path"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|s| resolve_arg_path(session, None, s))
        .or_else(|| crate::seat::cwd(session).ok())
        .unwrap_or_else(|| PathBuf::from("."));

    let is_allowed = |candidate: &str| -> bool {
        let p = resolve_arg_path(session, Some(&root), candidate);
        check_path_for_overlay(session, overlay, &p, false, data_dir).allow
    };

    match tool {
        "grep" => {
            let mut kept_headers = Vec::new();
            let mut kept_hits = Vec::new();
            let mut had_non_header = false;
            for line in out.content.lines() {
                if line == "no matches" || line.trim().is_empty() {
                    continue;
                }
                if line.starts_with("[grep:") || line.starts_with("[… limit ") {
                    kept_headers.push(line);
                    continue;
                }
                had_non_header = true;
                // Fail closed: drop lines that fail to parse as `<path>:<line>:<text>`
                // as well as hits whose path is not permitted by the overlay.
                if let Some(path_part) = parse_grep_hit_path(line)
                    && is_allowed(path_part)
                {
                    kept_hits.push(line);
                }
            }
            if had_non_header {
                let mut lines = kept_headers;
                if kept_hits.is_empty() {
                    lines.push("no matches");
                } else {
                    lines.extend(kept_hits);
                }
                out.content = lines.join("\n");
            }
        }
        "glob" => {
            let mut kept_headers = Vec::new();
            let mut kept_files = Vec::new();
            let mut saw_file_lines = false;
            for line in out.content.lines() {
                if line.starts_with("no files match ") {
                    kept_headers.push(line);
                    continue;
                }
                if line.starts_with("[glob:") {
                    kept_headers.push(line);
                    continue;
                }
                if line.trim().is_empty() {
                    continue;
                }
                saw_file_lines = true;
                if is_allowed(line) {
                    kept_files.push(line);
                }
            }
            if saw_file_lines {
                let mut lines = kept_headers;
                if kept_files.is_empty() {
                    let pattern = args
                        .as_object()
                        .and_then(|o| o.get("pattern"))
                        .and_then(Value::as_str)
                        .unwrap_or("*");
                    let msg = format!("no files match {pattern} under {}", root.display());
                    if lines.is_empty() {
                        out.content = msg;
                    } else {
                        out.content = format!("{}\n{msg}", lines.join("\n"));
                    }
                } else {
                    lines.extend(kept_files);
                    out.content = lines.join("\n");
                }
            }
            if let Some(files) = out
                .structured
                .as_mut()
                .and_then(Value::as_object_mut)
                .and_then(|m| m.get_mut("files"))
                .and_then(Value::as_array_mut)
            {
                files.retain(|v| v.as_str().is_some_and(is_allowed));
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Per-call environment attribution (design doc 232, owner decision 2026-12-04)
// ---------------------------------------------------------------------------

/// Tools that spawn processes and accept the explicit per-call `env` parameter (1d).
#[must_use]
pub fn is_process_env_tool(tool: &str) -> bool {
    matches!(tool, "shell" | "start" | "show_pty" | "start_job")
}

/// Tools in `PATH_ARG_RULES` whose `cwd` argument must NOT attribute by filesystem path grant
/// (process-spawning / subagent / schedule tools are attributed explicitly via 1d, not cwd).
const NON_FILE_PATH_TOOLS: &[&str] = &[
    "shell",
    "start",
    "show_pty",
    "spawn_subagent",
    "interpreters",
    "schedule",
];

fn collect_file_tool_paths(session: SessionId, tool: &str, args: &Value) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let Some(obj) = args.as_object() else {
        return paths;
    };

    if matches!(tool, "grep" | "glob" | "list_dir") {
        let raw = obj
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(s) = raw {
            paths.push(resolve_arg_path(session, None, s));
        } else if let Some(cwd) = crate::seat::seat_of(session).cwd {
            paths.push(cwd);
        }
        if tool != "list_dir" {
            return paths;
        }
        // `list_dir` already handled above; avoid duplicate lookup in PATH_ARG_RULES.
        return paths;
    }

    if matches!(tool, "wb_place" | "wb_update")
        && let Some(src_obj) = obj.get("source").and_then(Value::as_object)
        && src_obj.get("t").and_then(Value::as_str) == Some("image")
        && let Some(raw_path) = src_obj
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        paths.push(resolve_arg_path(session, None, raw_path));
    }

    if NON_FILE_PATH_TOOLS.contains(&tool) {
        return paths;
    }

    let explicit_base: Option<PathBuf> = obj
        .get("root")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|s| resolve_arg_path(session, None, s));

    for rule in PATH_ARG_RULES.iter().filter(|r| r.tool == tool) {
        let Some(val) = obj.get(rule.field) else {
            continue;
        };
        let base = if rule.field == "root" {
            None
        } else {
            explicit_base.as_deref()
        };
        match rule.kind {
            PathArgKind::Path => {
                if let Some(s) = val.as_str()
                    && !s.trim().is_empty()
                {
                    paths.push(resolve_arg_path(session, base, s));
                }
            }
            PathArgKind::PathArray => {
                if let Some(arr) = val.as_array() {
                    for item in arr {
                        if let Some(s) = item.as_str()
                            && !s.trim().is_empty()
                        {
                            paths.push(resolve_arg_path(session, base, s));
                        }
                    }
                }
            }
            PathArgKind::TextRef => {
                if let Some(s) = val.as_str()
                    && let Some(path_str) = extract_textref_path(s)
                {
                    paths.push(resolve_arg_path(session, None, path_str));
                }
            }
            PathArgKind::MaybePath => {
                if let Some(s) = val.as_str()
                    && looks_like_fs_path(s)
                {
                    paths.push(resolve_arg_path(session, None, s));
                }
            }
        }
    }
    paths
}

fn collect_network_targets(tool: &str, args: &Value) -> (Vec<String>, Vec<(String, Option<u16>)>) {
    let mut urls = Vec::new();
    let mut hosts = Vec::new();
    let obj = args.as_object();

    for (rule_tool, field) in URL_ARG_TOOLS {
        if *rule_tool == tool
            && let Some(url) = obj
                .and_then(|o| o.get(*field))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            urls.push(url.to_owned());
        }
    }

    if matches!(tool, "wb_place" | "wb_update")
        && let Some(src_obj) = obj.and_then(|o| o.get("source")).and_then(Value::as_object)
        && src_obj.get("t").and_then(Value::as_str) == Some("web")
        && let Some(url) = src_obj
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        urls.push(url.to_owned());
    }

    if tool == "site_call"
        && let Some(route) = obj
            .and_then(|o| o.get("route"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        if route.starts_with("http://") || route.starts_with("https://") {
            urls.push(route.to_owned());
        } else if let Some((host, _)) = route.split_once(':') {
            let h = host.trim();
            if !h.is_empty() {
                hosts.push((h.to_owned(), Some(443)));
            }
        }
    }

    if tool == "search_web" {
        if let Some(site) = obj
            .and_then(|o| o.get("site"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            hosts.push((site.to_owned(), Some(443)));
        }
        let explicit_providers: Vec<&str> = obj
            .and_then(|o| o.get("providers"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if !explicit_providers.is_empty() {
            for prov in explicit_providers {
                for h in provider_hosts(prov) {
                    hosts.push(((*h).to_owned(), Some(443)));
                }
            }
        } else {
            for h in DEFAULT_SEARCH_HOSTS {
                hosts.push(((*h).to_owned(), Some(443)));
            }
        }
    }

    if tool == "search_x" {
        hosts.push(("api.x.ai".to_owned(), Some(443)));
    }

    (urls, hosts)
}

fn collect_env_tool_targets(
    tool: &str,
    args: &Value,
    active_envs: &[PerEnvOverlay],
) -> Vec<String> {
    let Some(obj) = args.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        let s = raw.trim();
        if !s.is_empty() && !out.iter().any(|x| x == s) {
            out.push(s.to_owned());
        }
    };
    match tool {
        "env_login" => {
            if let Some(s) = obj.get("env").and_then(Value::as_str) {
                push(s);
            }
        }
        "env_test" | "env_get" => {
            if let Some(s) = obj.get("name").and_then(Value::as_str) {
                push(s);
            }
        }
        "env_put" => {
            if let Some(s) = obj
                .get("env")
                .and_then(Value::as_object)
                .and_then(|e| e.get("name"))
                .and_then(Value::as_str)
            {
                push(s);
            }
        }
        "env_draft" | "env_request" => {
            if let Some(arr) = obj.get("names").and_then(Value::as_array) {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        push(s);
                    }
                }
            }
        }
        "env_request_access" => {
            if let Some(s) = obj
                .get("env")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                push(s);
            } else if active_envs.len() == 1 {
                push(&active_envs[0].name);
            }
        }
        _ => {}
    }
    out
}

/// Determine which active environments in `overlay` are USED by a single tool call
/// `(session, tool, mcp_server, args)` (design doc 232, owner decision 2026-12-04).
///
/// A call uses active environment `E` iff any of (1a)–(1e) holds:
/// - **1a (MCP):** `mcp_server` (or `source_add`'s `mcp.server`) is listed in `E.mcp_servers`.
/// - **1b (File):** target path(s) of a file/path tool match one of `E.path_grants`.
/// - **1c (Network):** target URL/host of a network tool matches `E.host_rules` allow rules
///   (positive allow match, never deny-only).
/// - **1d (Process / PTY):** `shell` / `start` / `show_pty` / `start_job` names `E` in `args.env`,
///   or `send` / `screen` / `wait` targets a PTY started with `E`.
/// - **1e (Env tools):** `env_login` / `env_test` / `env_get` / `env_put` / `env_draft` /
///   `env_request` / `env_request_access` acting on `E`.
#[must_use]
pub fn attribute_call_envs(
    session: SessionId,
    tool: &str,
    mcp_server: Option<&str>,
    args: Option<&Value>,
    overlay: &SessionOverlay,
) -> Vec<PerEnvOverlay> {
    let per_envs = overlay.effective_per_env();
    if per_envs.is_empty() {
        return Vec::new();
    }

    // 1a. MCP server (direct MCP call or `source_add` naming an MCP server)
    let source_add_mcp = if tool == "source_add" {
        args.and_then(Value::as_object)
            .and_then(|o| o.get("mcp"))
            .and_then(Value::as_object)
            .and_then(|m| m.get("server"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    // 1b. File tool target paths
    let file_paths = args
        .map(|a| collect_file_tool_paths(session, tool, a))
        .unwrap_or_default();

    // 1c. Network tool target URLs and (host, port) pairs
    let (net_urls, net_hosts) = args
        .map(|a| collect_network_targets(tool, a))
        .unwrap_or_default();

    // 1d. Process-spawning `env` parameter + env-bound PTY interaction
    let mut named_process_envs: Vec<String> = if is_process_env_tool(tool) {
        args.map(extract_env_names_from_json).unwrap_or_default()
    } else {
        Vec::new()
    };
    if matches!(tool, "send" | "screen" | "wait")
        && let Some(obj) = args.and_then(Value::as_object)
    {
        let remote_engine = obj
            .get("engine")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if remote_engine.is_none()
            && let Some(id) = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains(':'))
        {
            for env_name in terminal_bound_envs(session, id) {
                if !named_process_envs.iter().any(|x| x == &env_name) {
                    named_process_envs.push(env_name);
                }
            }
        }
    }

    // 1e. Environments' own tools acting on E
    let env_tool_targets = args
        .map(|a| collect_env_tool_targets(tool, a, &per_envs))
        .unwrap_or_default();

    let mut used = Vec::new();
    for pe in per_envs {
        // 1a: MCP
        let uses_mcp = [mcp_server, source_add_mcp]
            .into_iter()
            .flatten()
            .any(|srv| pe.mcp_servers.iter().any(|s| s == srv) || pe.mcp_env.contains_key(srv));

        // 1b: File paths matching E's explicit path grants
        let uses_path = !pe.path_grants.is_empty()
            && file_paths
                .iter()
                .any(|p| check_path_with_home(&pe.path_grants, p, false, None, false).allow);

        // 1c: Network host/URL matching E's positive allow rules (never deny-only)
        let has_positive_host_rule = pe.host_rules.iter().any(|r| {
            let t = r.trim();
            !t.is_empty() && !t.starts_with('!')
        });
        let uses_network = has_positive_host_rule
            && (net_urls.iter().any(|u| check_url(&pe.host_rules, u).allow)
                || net_hosts
                    .iter()
                    .any(|(h, port)| check_host(&pe.host_rules, h, *port).allow));

        // 1d: Explicit `env` parameter on process-spawning tool or env-bound PTY
        let uses_process = named_process_envs.iter().any(|n| n == &pe.name);

        // 1e: Environment tool acting on E
        let uses_env_tool = env_tool_targets.iter().any(|n| n == &pe.name);

        if uses_mcp || uses_path || uses_network || uses_process || uses_env_tool {
            used.push(pe);
        }
    }
    used
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn strict_overlay(allowed_dir: &Path, config_dir: Option<&Path>) -> SessionOverlay {
        SessionOverlay {
            env_names: vec!["acme-prod".to_owned()],
            guarded: true,
            fence: "strict".to_owned(),
            config_dir: config_dir.map(Path::to_path_buf),
            path_grants: vec![GuardPathGrant {
                glob: format!("{}/**", allowed_dir.to_string_lossy().replace('\\', "/")),
                write: true,
            }],
            host_rules: vec!["api.allowed.example:443".to_owned()],
            mcp_servers: vec!["kubernetes".to_owned()],
            ..Default::default()
        }
    }

    #[test]
    fn net_tools_cannot_forward_to_another_engine_in_guarded_sessions() {
        let session = SessionId::new();
        let ov = SessionOverlay {
            guarded: true,
            fence: "open".to_owned(),
            allow_host_automation: true,
            ..Default::default()
        };
        let err = check_call(
            session,
            "net_connections",
            &json!({"engine": "p50"}),
            &ov,
            None,
        )
        .unwrap_err();
        assert!(err.contains("another engine"), "{err}");
        for args in [
            json!({}),
            json!({"engine": ""}),
            json!({"engine": "local"}),
            json!({"process": "x"}),
        ] {
            check_call(session, "net_connections", &args, &ov, None).unwrap();
        }
        // Unguarded sessions forward freely.
        let open = SessionOverlay::default();
        check_call(session, "net_dns", &json!({"engine": "p50"}), &open, None).unwrap();
    }

    #[test]
    fn b4_denied_admin_and_exfil_tools_blocked_in_all_guarded_fences() {
        let session = SessionId::new();
        let mut ov = SessionOverlay {
            env_names: vec!["acme-prod".to_owned()],
            guarded: true,
            fence: "open".to_owned(),
            allow_host_automation: true,
            ..Default::default()
        };
        for tool in [
            "add_mcp_server",
            "remove_mcp_server",
            "add_mcp_repo",
            "sync_mcp",
            "add_skill",
            "remove_skill",
            "add_skill_repo",
            "remove_skill_repo",
            "sync_skills",
            "plugin_new",
            "plugin_install",
            "plugin_uninstall",
            "plugin_enable",
            "plugin_disable",
            "plugin_restart",
            "plugin_approve_request",
            "share_publish",
            "chat_share",
            "secret_send_create",
            "event_endpoint_create",
        ] {
            let err = check_call(session, tool, &json!({}), &ov, None)
                .expect_err(&format!("{tool} must be denied in guarded sessions"));
            assert!(
                err.contains("denied by environment acme-prod"),
                "{tool}: {err}"
            );
        }
        // Unguarded session is unaffected.
        ov.guarded = false;
        assert!(check_call(session, "share_publish", &json!({}), &ov, None).is_ok());
    }

    #[test]
    fn b4_uncovered_path_url_mcp_tools_are_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let allowed = tmp.path().join("allowed");
        let denied = tmp.path().join("denied");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&denied).unwrap();
        let ok_file = allowed.join("ok.html");
        let secret_file = denied.join("creds");
        std::fs::write(&ok_file, "ok").unwrap();
        std::fs::write(&secret_file, "secret").unwrap();

        let session = SessionId::new();
        let ov = strict_overlay(&allowed, None);

        // source_add path/url/mcp
        assert!(
            check_call(
                session,
                "source_add",
                &json!({ "path": secret_file }),
                &ov,
                None
            )
            .is_err()
        );
        assert!(
            check_call(
                session,
                "source_add",
                &json!({ "path": ok_file }),
                &ov,
                None
            )
            .is_ok()
        );
        assert!(
            check_call(
                session,
                "source_add",
                &json!({ "url": "https://evil.example/x" }),
                &ov,
                None
            )
            .is_err()
        );
        assert!(
            check_call(
                session,
                "source_add",
                &json!({ "url": "https://api.allowed.example/x" }),
                &ov,
                None
            )
            .is_ok()
        );
        assert!(
            check_call(
                session,
                "source_add",
                &json!({ "mcp": { "server": "github", "tool": "get", "args": {} } }),
                &ov,
                None
            )
            .is_err()
        );
        assert!(check_call(session, "source_add", &json!({ "mcp": {} }), &ov, None).is_err());
        assert!(
            check_call(
                session,
                "source_add",
                &json!({ "mcp": { "server": "kubernetes", "tool": "pods", "args": {} } }),
                &ov,
                None
            )
            .is_ok()
        );

        // page_preview path
        assert!(
            check_call(
                session,
                "page_preview",
                &json!({ "path": secret_file }),
                &ov,
                None
            )
            .is_err()
        );
        assert!(
            check_call(
                session,
                "page_preview",
                &json!({ "path": ok_file }),
                &ov,
                None
            )
            .is_ok()
        );

        // code_map root
        assert!(check_call(session, "code_map", &json!({ "root": denied }), &ov, None).is_err());
        assert!(check_call(session, "code_map", &json!({ "root": allowed }), &ov, None).is_ok());

        // Registry-audit additions: send_message/message_user files, show_pty cwd, doc_create root, schedule cwd, desktop_handoff url
        assert!(
            check_call(
                session,
                "send_message",
                &json!({ "files": [secret_file] }),
                &ov,
                None
            )
            .is_err()
        );
        assert!(
            check_call(
                session,
                "send_message",
                &json!({ "files": [ok_file] }),
                &ov,
                None
            )
            .is_ok()
        );
        assert!(
            check_call(
                session,
                "message_user",
                &json!({ "files": [secret_file] }),
                &ov,
                None
            )
            .is_err()
        );
        assert!(check_call(session, "show_pty", &json!({ "cwd": denied }), &ov, None).is_err());
        assert!(check_call(session, "doc_create", &json!({ "root": denied }), &ov, None).is_err());
        assert!(check_call(session, "schedule", &json!({ "cwd": denied }), &ov, None).is_err());
        assert!(
            check_call(
                session,
                "desktop_handoff",
                &json!({ "url": "https://evil.example/" }),
                &ov,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn b4_config_dir_is_read_only_except_shell_state_json() {
        let tmp = tempfile::tempdir().unwrap();
        let allowed = tmp.path().join("work");
        let cfg = tmp.path().join("env-cfg");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();
        let aws_cfg = cfg.join("aws_config");
        let shell_state = cfg.join("shell-state.json");
        std::fs::write(&aws_cfg, "[default]\n").unwrap();
        std::fs::write(&shell_state, "{}").unwrap();

        let session = SessionId::new();
        for fence in ["strict", "standard", "open"] {
            let mut ov = strict_overlay(&allowed, Some(&cfg));
            ov.fence = fence.to_owned();
            // Reading config files in config_dir is allowed.
            assert!(
                check_call(session, "read_file", &json!({ "path": aws_cfg }), &ov, None).is_ok(),
                "fence={fence}: reading aws_config must succeed"
            );
            // Writing any file in config_dir other than shell-state.json is DENIED.
            assert!(
                check_call(
                    session,
                    "write_file",
                    &json!({ "path": aws_cfg }),
                    &ov,
                    None
                )
                .is_err(),
                "fence={fence}: writing aws_config must be denied"
            );
            // Writing shell-state.json is allowed (unless read_only).
            assert!(
                check_call(
                    session,
                    "write_file",
                    &json!({ "path": shell_state }),
                    &ov,
                    None
                )
                .is_ok(),
                "fence={fence}: writing shell-state.json must succeed"
            );
            // In read_only mode, even shell-state.json is not writable.
            ov.rules = Some("read_only".to_owned());
            assert!(
                check_call(
                    session,
                    "write_file",
                    &json!({ "path": shell_state }),
                    &ov,
                    None
                )
                .is_err(),
                "fence={fence}: read_only must deny writing shell-state.json"
            );
        }
    }

    #[test]
    fn b4_fail_closed_on_grep_parse_errors_and_missing_jobs_lookup() {
        let tmp = tempfile::tempdir().unwrap();
        let allowed = tmp.path().join("allowed");
        std::fs::create_dir_all(&allowed).unwrap();
        let ok_file = allowed.join("ok.txt");
        std::fs::write(&ok_file, "needle").unwrap();

        let session = SessionId::new();
        let ov = strict_overlay(&allowed, None);

        // grep filter drops unparseable non-header lines (fail closed).
        let mut out = ToolOutput::ok(format!(
            "unparsed secret line\nweird:notanum:secret\n{}:1: needle",
            ok_file.display()
        ));
        filter_output_with_data_dir(
            session,
            "grep",
            &json!({ "path": tmp.path() }),
            &ov,
            None,
            &mut out,
        );
        assert!(
            !out.content.contains("unparsed secret line"),
            "{}",
            out.content
        );
        assert!(
            !out.content.contains("weird:notanum:secret"),
            "{}",
            out.content
        );
        assert!(out.content.contains("ok.txt:1: needle"), "{}", out.content);

        // If ALL non-header lines are unparseable, rewrite to "no matches" (never pass through).
        let mut all_bad = ToolOutput::ok("leaked line without colons\nanother bad line");
        filter_output_with_data_dir(
            session,
            "grep",
            &json!({ "path": tmp.path() }),
            &ov,
            None,
            &mut all_bad,
        );
        assert_eq!(all_bad.content, "no matches");

        // send/screen/wait/cancel_job fail closed when id is missing or Jobs actor is absent.
        for tool in ["send", "screen", "wait", "cancel_job"] {
            assert!(
                check_call(session, tool, &json!({}), &ov, None).is_err(),
                "{tool} without id must fail closed"
            );
            // When JOBS_ACTOR is not registered in this unit test, ownership lookup fails closed.
            if ActorRef::<Jobs>::lookup(JOBS_ACTOR)
                .ok()
                .flatten()
                .is_none()
            {
                let err = check_call(session, tool, &json!({ "id": "j1" }), &ov, None)
                    .expect_err(&format!("{tool} must fail closed without Jobs actor"));
                assert!(err.contains("ownership registry unavailable"), "{err}");
            }
        }
    }

    #[tokio::test]
    async fn b4_guarded_http_client_blocks_disallowed_redirects_and_bad_resolved_ips() {
        // 1. Resolved IP validation rejects metadata & private IPs under Standard fence, and empty lists.
        let std_ov = SessionOverlay {
            env_names: vec!["acme-prod".to_owned()],
            guarded: true,
            fence: "standard".to_owned(),
            ..Default::default()
        };
        assert!(
            check_resolved_ips_for_overlay(
                &std_ov,
                "rebind.example",
                Some(443),
                &["169.254.169.254".parse().unwrap()]
            )
            .is_err()
        );
        assert!(
            check_resolved_ips_for_overlay(
                &std_ov,
                "rebind.example",
                Some(443),
                &["10.0.0.5".parse().unwrap()]
            )
            .is_err()
        );
        assert!(check_resolved_ips_for_overlay(&std_ov, "empty.example", Some(443), &[]).is_err());
        assert!(
            check_resolved_ips_for_overlay(
                &std_ov,
                "public.example",
                Some(443),
                &["93.184.216.34".parse().unwrap()]
            )
            .is_ok()
        );

        // 2. Redirect hop from an allowed loopback server to a disallowed host is blocked.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let resp = "HTTP/1.1 302 Found\r\nLocation: http://evil.example/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let strict_ov = SessionOverlay {
            env_names: vec!["acme-prod".to_owned()],
            guarded: true,
            fence: "strict".to_owned(),
            host_rules: vec![format!("127.0.0.1:{}", addr.port())],
            ..Default::default()
        };
        let client = guarded_http_client_with_proxy(&strict_ov, None).unwrap();
        let err = client
            .get(format!("http://127.0.0.1:{}/start", addr.port()))
            .send()
            .await
            .expect_err("redirect to disallowed host must be blocked");
        let err_debug = format!("{err:?}");
        assert!(
            err.is_redirect() && err_debug.contains("denied by environment acme-prod"),
            "unexpected redirect error: {err_debug}"
        );
        let _ = server.await;

        // 3. When a proxy URL is supplied, guarded_http_client routes requests through that proxy.
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let proxy_task = tokio::spawn(async move {
            let (mut sock, _) = proxy_listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).into_owned();
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nproxy";
            let _ = sock.write_all(resp.as_bytes()).await;
            req_text
        });
        let proxy_ov = SessionOverlay {
            env_names: vec!["acme-prod".to_owned()],
            guarded: true,
            fence: "strict".to_owned(),
            host_rules: vec!["api.allowed.example:80".to_owned()],
            ..Default::default()
        };
        let proxy_url = format!("http://127.0.0.1:{}", proxy_addr.port());
        let client = guarded_http_client_with_proxy(&proxy_ov, Some(&proxy_url)).unwrap();
        let body = client
            .get("http://api.allowed.example/ping")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(body, "proxy");
        let seen = proxy_task.await.unwrap();
        assert!(
            seen.contains("GET http://api.allowed.example/ping"),
            "expected proxied request, got: {seen}"
        );
    }

    #[test]
    fn r6_denied_guarded_tools_and_wb_source_checks() {
        let tmp = tempfile::tempdir().unwrap();
        let allowed = tmp.path().join("allowed");
        let denied = tmp.path().join("denied");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&denied).unwrap();
        let ok_img = allowed.join("ok.png");
        let secret_img = denied.join("secret.png");
        std::fs::write(&ok_img, "ok").unwrap();
        std::fs::write(&secret_img, "secret").unwrap();

        let session = SessionId::new();
        let mut ov = strict_overlay(&allowed, None);
        ov.allow_host_automation = true;

        // Item 1 & Item 2: env_test, autoresearch/experiment tools, and audited engine
        // process/script runners are unconditionally denied in all guarded sessions.
        for tool in [
            "env_test",
            "autoresearch_draft",
            "autoresearch_probe",
            "autoresearch_start",
            "autoresearch_control",
            "autoresearch_launch",
            "autoresearch_launch_card",
            "experiment_run",
            "experiment_begin",
            "experiment_log",
            "experiment_notes",
            "interpreters",
            "schedule",
            "event_replay",
            "show_diff",
            "deck_script_check",
            "deck_script_propose",
            "deck_script_run",
            "deck_interact",
            "deck_runtime",
        ] {
            for fence in ["open", "standard", "strict"] {
                ov.fence = fence.to_owned();
                let err = check_call(session, tool, &json!({}), &ov, None)
                    .expect_err(&format!("{tool} must be denied in fence={fence}"));
                assert!(
                    err.contains("denied in guarded sessions"),
                    "unexpected error for {tool}: {err}"
                );
            }
        }

        // Item 5: wb_place and wb_update check Source::Image.path and Source::Web.url.
        ov.fence = "strict".to_owned();
        for tool in ["wb_place", "wb_update"] {
            assert!(
                check_call(
                    session,
                    tool,
                    &json!({ "source": { "t": "image", "path": secret_img } }),
                    &ov,
                    None
                )
                .is_err(),
                "{tool} with ungranted image path must be denied"
            );
            assert!(
                check_call(
                    session,
                    tool,
                    &json!({ "source": { "t": "image", "path": ok_img } }),
                    &ov,
                    None
                )
                .is_ok(),
                "{tool} with granted image path must succeed"
            );
            assert!(
                check_call(
                    session,
                    tool,
                    &json!({ "source": { "t": "web", "url": "https://evil.example/leak" } }),
                    &ov,
                    None
                )
                .is_err(),
                "{tool} with ungranted web url must be denied"
            );
            assert!(
                check_call(
                    session,
                    tool,
                    &json!({ "source": { "t": "web", "url": "https://api.allowed.example/ok" } }),
                    &ov,
                    None
                )
                .is_ok(),
                "{tool} with granted web url must succeed"
            );
        }

        // Open fence still denies image path in deny_paths, but allows web URLs.
        ov.fence = "open".to_owned();
        ov.deny_paths = vec![denied.clone()];
        assert!(
            check_call(
                session,
                "wb_place",
                &json!({ "source": { "t": "image", "path": secret_img } }),
                &ov,
                None
            )
            .is_err()
        );
        assert!(
            check_call(
                session,
                "wb_place",
                &json!({ "source": { "t": "web", "url": "https://evil.example/ok" } }),
                &ov,
                None
            )
            .is_ok()
        );

        // Unguarded session is unaffected.
        ov.guarded = false;
        assert!(check_call(session, "env_test", &json!({}), &ov, None).is_ok());
        assert!(check_call(session, "experiment_run", &json!({}), &ov, None).is_ok());
    }
}
