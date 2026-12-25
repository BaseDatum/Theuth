//! `ToolRegistry` actor, registered as [`crate::REGISTRY_ACTOR`].
//! Owns every [`DynTool`]; every invocation passes through the one approval
//! contract here before the tool runs: `Risk → PolicyAction` from
//! `tools.policy`, with `Ask` rewritten to `Allow` by the approvals switches
//! and nothing else (12 §5) — or, on the app entry alone, answered `Allow`
//! by the user's own activation of that action (46 §6.1).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(not(target_os = "ios"))]
use brush_core::Shell;
use kameo::actor::{ActorRef, Recipient, ReplyRecipient, Spawn, WeakActorRef};
use kameo::message::{Context, Message};
use kameo::reply::DelegatedReply;
use runtime::{Runtime, SessionId};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::activity::{self, Activity, ActivitySink, Kind, OperationId};
use crate::approval::{AlwaysAskWhy, Approval, Decision, RequestApproval, RequestHumanOnly};
use crate::ask::{AskUser, AskUserTool};
use crate::builtins::{self, BUILTIN_CATEGORY_PREFIX, BuiltinCategory, BuiltinTool, CATEGORIES};
use crate::categories::{
    self, CustomCategoryDef, TOOL_CATEGORY_PREFIX, ToolCategoriesConfig, ToolCategoryInfo,
};
use crate::communication::{self, Admitted, CommunicationAccess};
use crate::jobs::{CloseSessions, InstallActivity, JOBS_ACTOR, Jobs, lock};
use crate::journal::{InstallJournal, Journal, NoopJournal, QuestionRow};
use crate::resources::{CloseAck, CloseTree, SessionResources, TreeOpened};
use crate::{
    APPROVAL_ACTOR, ASK_ACTOR, DynTool, Policy, PolicyAction, PreviewCx, REGISTRY_ACTOR, Risk,
    ToolCall, ToolCx, ToolOutput, ToolSource, ToolSpec, ToolsConfig, edit, fs, glob, jobs,
    reminder, schema,
};
#[cfg(not(target_os = "ios"))]
use crate::{pty, shell};

/// [`CloseTreeAll`]'s wait on one participant before its ack is `timeout`.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum TTL for an environment command-prefix allow pattern (1 hour, 232 §23.2).
pub const MAX_ENV_ALLOW_PATTERN_TTL_SECS: u64 = 3600;

/// Per-session, per-environment command prefix allow pattern (232 §17.4 L6, §23.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EnvAllowPattern {
    /// Stable pattern id.
    pub id: String,
    /// Active environment slug this pattern applies to.
    pub env: String,
    /// Exact argv prefix (e.g. `"kubectl get pods"`).
    pub prefix: String,
    /// Unix epoch milliseconds when this allow pattern expires.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub expires_at_ms: i64,
}

static SESSION_ENV_PAUSED: std::sync::RwLock<Option<HashMap<SessionId, String>>> =
    std::sync::RwLock::new(None);
static SESSION_ENV_ALLOW_PATTERNS: std::sync::RwLock<
    Option<HashMap<SessionId, Vec<EnvAllowPattern>>>,
> = std::sync::RwLock::new(None);

/// 232 §21.3: mark `session` as paused because active environment `env_name` was archived
/// or deleted (`None` unpauses). While paused, `ToolRegistry` refuses EVERY tool call with
/// `environment <name> is archived — re-activate it or pick another`.
pub fn set_session_env_paused(session: SessionId, env_name: Option<String>) {
    let mut guard = SESSION_ENV_PAUSED
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match env_name {
        Some(name) => {
            guard.get_or_insert_with(HashMap::new).insert(session, name);
        }
        None => {
            if let Some(map) = guard.as_mut() {
                map.remove(&session);
            }
        }
    }
}

/// 232 §21.3: return the archived/deleted active environment pausing `session`, if any.
#[must_use]
pub fn session_env_paused(session: SessionId) -> Option<String> {
    SESSION_ENV_PAUSED
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|m| m.get(&session).cloned())
}

/// 232 §17.4 L6 / §23.2: add a per-session, per-environment command-prefix allow pattern
/// (TTL capped at [`MAX_ENV_ALLOW_PATTERN_TTL_SECS`]).
pub fn add_env_allow_pattern(
    session: SessionId,
    env: String,
    prefix: String,
    ttl_secs: u64,
) -> Result<EnvAllowPattern, String> {
    let env = env.trim().to_owned();
    let prefix = prefix.trim().to_owned();
    if env.is_empty() {
        return Err("environment name must not be empty".to_owned());
    }
    if tokenize_argv(&prefix).is_none_or(|t| t.is_empty()) {
        return Err(
            "allow pattern prefix must be a non-empty command prefix without shell chaining"
                .to_owned(),
        );
    }
    let clamped_ttl = ttl_secs.clamp(1, MAX_ENV_ALLOW_PATTERN_TTL_SECS);
    let now_ms = chrono::Utc::now().timestamp_millis();
    let expires_at_ms =
        now_ms.saturating_add(i64::try_from(clamped_ttl * 1000).unwrap_or(i64::MAX));
    let pat = EnvAllowPattern {
        id: format!("ap-{}", uuid::Uuid::now_v7().simple()),
        env,
        prefix,
        expires_at_ms,
    };
    let mut guard = SESSION_ENV_ALLOW_PATTERNS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let list = guard
        .get_or_insert_with(HashMap::new)
        .entry(session)
        .or_default();
    list.retain(|p| p.expires_at_ms > now_ms);
    list.push(pat.clone());
    Ok(pat)
}

/// 232 §23.2: list currently active (non-expired) allow patterns for `session`.
#[must_use]
pub fn list_env_allow_patterns(session: SessionId) -> Vec<EnvAllowPattern> {
    let now_ms = chrono::Utc::now().timestamp_millis();
    SESSION_ENV_ALLOW_PATTERNS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|m| m.get(&session))
        .map(|list| {
            list.iter()
                .filter(|p| p.expires_at_ms > now_ms)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// 232 §23.2: revoke one allow pattern by `id` for `session`. Returns `true` if removed.
pub fn revoke_env_allow_pattern(session: SessionId, id: &str) -> bool {
    let mut guard = SESSION_ENV_ALLOW_PATTERNS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(map) = guard.as_mut() else {
        return false;
    };
    let Some(list) = map.get_mut(&session) else {
        return false;
    };
    let before = list.len();
    list.retain(|p| p.id != id);
    let removed = list.len() != before;
    if list.is_empty() {
        map.remove(&session);
    }
    removed
}

/// Replace/restore persisted allow patterns for `session` (dropping expired ones).
pub fn restore_env_allow_patterns(session: SessionId, patterns: Vec<EnvAllowPattern>) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let live: Vec<EnvAllowPattern> = patterns
        .into_iter()
        .filter(|p| p.expires_at_ms > now_ms)
        .collect();
    let mut guard = SESSION_ENV_ALLOW_PATTERNS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if live.is_empty() {
        if let Some(map) = guard.as_mut() {
            map.remove(&session);
        }
    } else {
        guard.get_or_insert_with(HashMap::new).insert(session, live);
    }
}

/// Remove all allow patterns for `session` (e.g. on teardown).
pub fn clear_env_allow_patterns(session: SessionId) {
    if let Some(map) = SESSION_ENV_ALLOW_PATTERNS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_mut()
    {
        map.remove(&session);
    }
}

/// 232 §17.4 L6: standalone commands that are ALWAYS destructive and may never be waived by an
/// allow-pattern (in addition to `mkfs.*` prefixes and `mv` onto an existing destination).
pub const DESTRUCTIVE_STANDALONE_VERBS: &[&str] =
    &["sudo", "rm", "rmdir", "dd", "mkfs", "shred", "truncate"];

/// 232 §17.4 L6: `<tool> <subcommand>` pairs that are ALWAYS destructive and may never be waived
/// by an allow-pattern.
pub const DESTRUCTIVE_SUBCOMMAND_VERBS: &[(&str, &[&str])] = &[
    ("kubectl", &["delete", "drain", "cordon"]),
    ("helm", &["uninstall", "delete"]),
    ("terraform", &["destroy"]),
    ("tofu", &["destroy"]),
    ("pulumi", &["destroy"]),
    ("docker", &["rm", "rmi"]),
];

/// 232 §17.4 L6: AWS CLI operation prefixes that are ALWAYS destructive.
pub const DESTRUCTIVE_AWS_OP_PREFIXES: &[&str] =
    &["delete-", "terminate-", "remove-", "deregister-"];

/// 232 §17.4 L6: AWS CLI exact operation names that are ALWAYS destructive.
pub const DESTRUCTIVE_AWS_EXACT_OPS: &[&str] = &["put-bucket-policy"];

/// 232 §17.4 L6: SQL keywords considered destructive inside `psql -c` / `mysql -e`.
pub const DESTRUCTIVE_SQL_KEYWORDS: &[&str] = &["DROP", "TRUNCATE"];

/// True when `session`'s live allow-pattern for `env` matches `command` (exact argv prefix,
/// no shell chaining/redirection metacharacters) AND the matched command does not contain any
/// destructive verb from the L6 deny list.
#[must_use]
pub fn env_allow_pattern_matches(session: SessionId, env: &str, command: &str) -> bool {
    let cwd = crate::seat::seat_of(session).cwd;
    env_allow_pattern_matches_in_cwd(session, env, command, cwd.as_deref())
}

fn env_allow_pattern_matches_in_cwd(
    session: SessionId,
    env: &str,
    command: &str,
    cwd: Option<&std::path::Path>,
) -> bool {
    let Some(cmd_tokens) = tokenize_argv(command) else {
        return false;
    };
    if cmd_tokens.is_empty() {
        return false;
    }
    if command_tokens_are_destructive(&cmd_tokens, cwd) {
        return false;
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    let guard = SESSION_ENV_ALLOW_PATTERNS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(list) = guard.as_ref().and_then(|m| m.get(&session)) else {
        return false;
    };
    list.iter().any(|p| {
        p.env == env
            && p.expires_at_ms > now_ms
            && tokenize_argv(&p.prefix).is_some_and(|pref| {
                !pref.is_empty()
                    && cmd_tokens.len() >= pref.len()
                    && cmd_tokens[..pref.len()] == pref[..]
            })
    })
}

fn cmd_basename(tok: &str) -> &str {
    tok.rsplit('/').next().unwrap_or(tok)
}

fn is_env_assignment(tok: &str) -> bool {
    let Some((key, _)) = tok.split_once('=') else {
        return false;
    };
    !key.is_empty()
        && key
            .bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
}

/// Strip leading `VAR=val` assignments and transparent command wrappers (`env`, `command`,
/// `exec`, `nohup`, `nice`, `time`, `timeout`, `stdbuf`, `ionice`, `xargs`) so destructive
/// verbs cannot hide behind a wrapper.
fn unwrap_command_head(tokens: &[String]) -> &[String] {
    let mut i = 0;
    while i < tokens.len() {
        if is_env_assignment(&tokens[i]) {
            i += 1;
            continue;
        }
        let base = cmd_basename(&tokens[i]);
        match base {
            "env" => {
                i += 1;
                while i < tokens.len() {
                    let t = tokens[i].as_str();
                    if t == "--" {
                        i += 1;
                        break;
                    }
                    if matches!(
                        t,
                        "-u" | "--unset" | "-C" | "--chdir" | "-S" | "--split-string"
                    ) {
                        i += 2;
                    } else if t.starts_with('-') || is_env_assignment(t) {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "command" | "exec" | "nohup" | "time" => {
                i += 1;
                while i < tokens.len() && tokens[i].starts_with('-') {
                    if tokens[i] == "--" {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            "nice" | "ionice" => {
                i += 1;
                while i < tokens.len() && tokens[i].starts_with('-') {
                    let t = tokens[i].as_str();
                    if t == "--" {
                        i += 1;
                        break;
                    }
                    if matches!(t, "-n" | "--adjustment" | "-c" | "--class") {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            "timeout" => {
                i += 1;
                while i < tokens.len() && tokens[i].starts_with('-') {
                    let t = tokens[i].as_str();
                    if t == "--" {
                        i += 1;
                        break;
                    }
                    if matches!(t, "-k" | "--kill-after" | "-s" | "--signal") {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                // Skip duration positional argument.
                if i < tokens.len() {
                    i += 1;
                }
            }
            "xargs" => {
                i += 1;
                while i < tokens.len() && tokens[i].starts_with('-') {
                    let t = tokens[i].as_str();
                    if t == "--" {
                        i += 1;
                        break;
                    }
                    if matches!(
                        t,
                        "-I" | "-J" | "-L" | "-n" | "-P" | "-s" | "-d" | "-E" | "-a"
                    ) {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            _ => break,
        }
    }
    &tokens[i.min(tokens.len())..]
}

/// Find the first non-flag subcommand token and the remaining arguments after it, skipping
/// leading flags (and the following value token for flags in `value_flags`).
fn first_subcommand<'a>(
    args: &'a [String],
    value_flags: &[&str],
) -> Option<(&'a str, &'a [String])> {
    let mut i = 0;
    while i < args.len() {
        let t = args[i].as_str();
        if t == "--" {
            return args.get(i + 1).map(|s| (s.as_str(), &args[i + 2..]));
        }
        if t.starts_with('-') {
            if value_flags.contains(&t) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        return Some((t, &args[i + 1..]));
    }
    None
}

/// True when `mv` would overwrite an existing file/directory entry (or has an ambiguous
/// destination such as an unexpanded `$VAR` or glob).
fn mv_overwrites_existing(args: &[String], cwd: Option<&std::path::Path>) -> bool {
    let mut no_clobber = false;
    let mut target_dir: Option<&str> = None;
    let mut operands: Vec<&str> = Vec::new();
    let mut stop_opts = false;
    let mut i = 0;
    while i < args.len() {
        let t = args[i].as_str();
        if !stop_opts && t == "--" {
            stop_opts = true;
            i += 1;
            continue;
        }
        if !stop_opts && t.starts_with('-') && t.len() > 1 {
            if t == "--no-clobber" {
                no_clobber = true;
            } else if t == "--force" {
                no_clobber = false;
            } else if t == "-t" || t == "--target-directory" {
                if let Some(dir) = args.get(i + 1) {
                    target_dir = Some(dir.as_str());
                }
                i += 2;
                continue;
            } else if let Some(dir) = t.strip_prefix("--target-directory=") {
                target_dir = Some(dir);
            } else if t == "-S" || t == "--suffix" {
                i += 2;
                continue;
            } else if !t.starts_with("--") {
                for ch in t[1..].chars() {
                    if ch == 'n' {
                        no_clobber = true;
                    } else if ch == 'f' {
                        no_clobber = false;
                    }
                }
            }
            i += 1;
            continue;
        }
        operands.push(t);
        i += 1;
    }

    if no_clobber {
        return false;
    }

    let (sources, dest): (&[&str], &str) = if let Some(dir) = target_dir {
        if operands.is_empty() {
            return true;
        }
        (&operands[..], dir)
    } else if operands.len() >= 2 {
        (
            &operands[..operands.len() - 1],
            operands[operands.len() - 1],
        )
    } else {
        return true;
    };

    if dest.contains('$') || dest.contains('*') || dest.contains('?') {
        return true;
    }

    let dest_path = if dest == "~" || dest.starts_with("~/") {
        access_rules::normalize_path_with_home(dest, None)
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(dest))
    } else if std::path::Path::new(dest).is_absolute() {
        PathBuf::from(dest)
    } else if let Some(base) = cwd {
        base.join(dest)
    } else {
        std::env::current_dir()
            .map(|d| d.join(dest))
            .unwrap_or_else(|_| PathBuf::from(dest))
    };

    if dest_path.is_dir() {
        for src in sources {
            if src.contains('$') || src.contains('*') || src.contains('?') {
                return true;
            }
            if let Some(name) = std::path::Path::new(src).file_name()
                && std::fs::symlink_metadata(dest_path.join(name)).is_ok()
            {
                return true;
            }
        }
        false
    } else {
        std::fs::symlink_metadata(&dest_path).is_ok()
    }
}

fn contains_sql_keyword(sql: &str, keywords: &[&str]) -> bool {
    sql.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|word| !word.is_empty() && keywords.iter().any(|kw| word.eq_ignore_ascii_case(kw)))
}

fn has_short_flag_char(arg: &str, needle: char) -> bool {
    arg.starts_with('-') && !arg.starts_with("--") && arg.len() >= 2 && arg[1..].contains(needle)
}

/// 232 §17.4 L6: return `true` if the tokenized command contains a destructive verb/operation
/// that can never be waived by an allow-pattern.
#[must_use]
pub fn command_tokens_are_destructive(tokens: &[String], cwd: Option<&std::path::Path>) -> bool {
    if tokens.is_empty() {
        return false;
    }
    // Any `sudo` anywhere in argv is never waived.
    if tokens.iter().any(|t| cmd_basename(t) == "sudo") {
        return true;
    }

    let head = unwrap_command_head(tokens);
    let Some(first) = head.first() else {
        return false;
    };
    let prog = cmd_basename(first);
    let args = &head[1..];

    if DESTRUCTIVE_STANDALONE_VERBS.contains(&prog) || prog.starts_with("mkfs.") {
        return true;
    }

    match prog {
        "mv" => mv_overwrites_existing(args, cwd),
        "kubectl" => {
            const KUBECTL_VALUE_FLAGS: &[&str] = &[
                "-n",
                "--namespace",
                "--context",
                "--kubeconfig",
                "--cluster",
                "--user",
                "-s",
                "--server",
                "--as",
                "--as-group",
                "--as-uid",
                "--request-timeout",
                "-v",
                "--v",
                "--cache-dir",
                "--certificate-authority",
                "--client-certificate",
                "--client-key",
                "--token",
                "--tls-server-name",
            ];
            let Some((sub, rest)) = first_subcommand(args, KUBECTL_VALUE_FLAGS) else {
                return false;
            };
            if DESTRUCTIVE_SUBCOMMAND_VERBS
                .iter()
                .any(|(tool, subs)| *tool == "kubectl" && subs.contains(&sub))
            {
                return true;
            }
            if sub == "scale" {
                return rest.iter().enumerate().any(|(i, a)| {
                    a == "--replicas=0"
                        || (a == "--replicas" && rest.get(i + 1).is_some_and(|v| v == "0"))
                });
            }
            if sub == "apply" {
                return rest
                    .iter()
                    .any(|a| a == "--prune" || a.eq_ignore_ascii_case("--prune=true"));
            }
            false
        }
        "helm" => {
            const HELM_VALUE_FLAGS: &[&str] = &[
                "-n",
                "--namespace",
                "--kube-context",
                "--kubeconfig",
                "--kube-apiserver",
                "--kube-token",
                "--registry-config",
                "--repository-cache",
                "--repository-config",
            ];
            let Some((sub, _)) = first_subcommand(args, HELM_VALUE_FLAGS) else {
                return false;
            };
            DESTRUCTIVE_SUBCOMMAND_VERBS
                .iter()
                .any(|(tool, subs)| *tool == "helm" && subs.contains(&sub))
        }
        "terraform" | "tofu" => {
            const TF_VALUE_FLAGS: &[&str] = &["-chdir"];
            let Some((sub, rest)) = first_subcommand(args, TF_VALUE_FLAGS) else {
                return false;
            };
            if DESTRUCTIVE_SUBCOMMAND_VERBS
                .iter()
                .any(|(tool, subs)| *tool == prog && subs.contains(&sub))
            {
                return true;
            }
            sub == "apply" && rest.iter().any(|a| a == "-destroy" || a == "--destroy")
        }
        "pulumi" => {
            const PULUMI_VALUE_FLAGS: &[&str] = &[
                "-C",
                "--cwd",
                "-s",
                "--stack",
                "--config-file",
                "-c",
                "--color",
            ];
            let Some((sub, _)) = first_subcommand(args, PULUMI_VALUE_FLAGS) else {
                return false;
            };
            DESTRUCTIVE_SUBCOMMAND_VERBS
                .iter()
                .any(|(tool, subs)| *tool == "pulumi" && subs.contains(&sub))
        }
        "aws" => {
            const AWS_VALUE_FLAGS: &[&str] = &[
                "--profile",
                "--region",
                "--output",
                "--endpoint-url",
                "--ca-bundle",
                "--cli-read-timeout",
                "--cli-connect-timeout",
                "--color",
            ];
            let Some((_service, after_service)) = first_subcommand(args, AWS_VALUE_FLAGS) else {
                return false;
            };
            let Some((op, _)) = first_subcommand(after_service, AWS_VALUE_FLAGS) else {
                return false;
            };
            DESTRUCTIVE_AWS_OP_PREFIXES
                .iter()
                .any(|pref| op.starts_with(pref))
                || DESTRUCTIVE_AWS_EXACT_OPS.contains(&op)
        }
        "gcloud" | "az" => {
            const CLOUD_VALUE_FLAGS: &[&str] = &[
                "--project",
                "--account",
                "--configuration",
                "--format",
                "--filter",
                "--zone",
                "--region",
                "--impersonate-service-account",
                "-g",
                "--resource-group",
                "--subscription",
                "-n",
                "--name",
                "-o",
                "--output",
                "--query",
            ];
            let mut i = 0;
            while i < args.len() {
                let t = args[i].as_str();
                if t == "--" {
                    break;
                }
                if t.starts_with('-') {
                    if CLOUD_VALUE_FLAGS.contains(&t) {
                        i += 2;
                    } else {
                        i += 1;
                    }
                    continue;
                }
                if t == "delete" {
                    return true;
                }
                i += 1;
            }
            false
        }
        "docker" => {
            const DOCKER_VALUE_FLAGS: &[&str] = &[
                "-H",
                "--host",
                "-c",
                "--context",
                "--config",
                "-l",
                "--log-level",
                "--tlscacert",
                "--tlscert",
                "--tlskey",
            ];
            let Some((sub, rest)) = first_subcommand(args, DOCKER_VALUE_FLAGS) else {
                return false;
            };
            if DESTRUCTIVE_SUBCOMMAND_VERBS
                .iter()
                .any(|(tool, subs)| *tool == "docker" && subs.contains(&sub))
            {
                return true;
            }
            sub == "system" && first_subcommand(rest, &[]).is_some_and(|(s, _)| s == "prune")
        }
        "git" => {
            const GIT_VALUE_FLAGS: &[&str] = &[
                "-C",
                "-c",
                "--git-dir",
                "--work-tree",
                "--namespace",
                "--super-prefix",
                "--config-env",
            ];
            let Some((sub, rest)) = first_subcommand(args, GIT_VALUE_FLAGS) else {
                return false;
            };
            let before_sep: &[String] = rest
                .iter()
                .position(|a| a == "--")
                .map_or(rest, |idx| &rest[..idx]);
            match sub {
                "push" => before_sep.iter().any(|a| {
                    a == "--force"
                        || a == "--force-with-lease"
                        || a.starts_with("--force=")
                        || a.starts_with("--force-with-lease=")
                        || has_short_flag_char(a, 'f')
                }),
                "reset" => before_sep.iter().any(|a| a == "--hard"),
                "clean" => before_sep
                    .iter()
                    .any(|a| a == "--force" || has_short_flag_char(a, 'f')),
                _ => false,
            }
        }
        "psql" => {
            let mut i = 0;
            while i < args.len() {
                let t = args[i].as_str();
                if t == "-c" || t == "--command" {
                    if let Some(sql) = args.get(i + 1)
                        && contains_sql_keyword(sql, DESTRUCTIVE_SQL_KEYWORDS)
                    {
                        return true;
                    }
                    i += 2;
                    continue;
                }
                if let Some(sql) = t
                    .strip_prefix("--command=")
                    .or_else(|| (t.starts_with("-c") && t.len() > 2).then(|| &t[2..]))
                    && contains_sql_keyword(sql, DESTRUCTIVE_SQL_KEYWORDS)
                {
                    return true;
                }
                i += 1;
            }
            false
        }
        "mysql" => {
            let mut i = 0;
            while i < args.len() {
                let t = args[i].as_str();
                if t == "-e" || t == "--execute" {
                    if let Some(sql) = args.get(i + 1)
                        && contains_sql_keyword(sql, DESTRUCTIVE_SQL_KEYWORDS)
                    {
                        return true;
                    }
                    i += 2;
                    continue;
                }
                if let Some(sql) = t
                    .strip_prefix("--execute=")
                    .or_else(|| (t.starts_with("-e") && t.len() > 2).then(|| &t[2..]))
                    && contains_sql_keyword(sql, DESTRUCTIVE_SQL_KEYWORDS)
                {
                    return true;
                }
                i += 1;
            }
            false
        }
        _ => false,
    }
}

/// Split a simple shell command into argv tokens, returning `None` if it contains any unquoted
/// shell chaining, subshell, pipeline, redirection, or newline metacharacters (`;`, `|`, `&`,
/// `` ` ``, `$(`, `>`, `<`, `\n`) so an allow-prefix can never bypass a chained command.
fn tokenize_argv(input: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        if in_double {
            match c {
                '"' => in_double = false,
                '\\' => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                '`' => return None,
                '$' if chars.peek() == Some(&'(') => return None,
                _ => cur.push(c),
            }
            continue;
        }
        match c {
            '\'' => in_single = true,
            '"' => in_double = true,
            '\\' => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            ';' | '|' | '&' | '`' | '>' | '<' | '\n' | '\r' => return None,
            '$' if chars.peek() == Some(&'(') => return None,
            ch if ch.is_ascii_whitespace() => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if in_single || in_double {
        return None;
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    Some(tokens)
}

fn is_shell_allow_tool(name: &str) -> bool {
    matches!(name, "shell" | "start" | "start_job")
}

fn extract_shell_command_arg<'a>(
    name: &str,
    args: Option<&'a serde_json::Value>,
) -> Option<&'a str> {
    if !is_shell_allow_tool(name) {
        return None;
    }
    let obj = args?.as_object()?;
    obj.get("command")
        .or_else(|| obj.get("cmd"))
        .and_then(|v| v.as_str())
}

fn extract_shell_cwd_arg(args: Option<&serde_json::Value>) -> Option<PathBuf> {
    let raw = args?.as_object()?.get("cwd")?.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    Some(PathBuf::from(raw))
}

/// The registry actor. Look up with `ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR)`.
/// `policy` is the only permission input; a tool's `ToolSpec.risk` is the
/// only key into it (12 §5).
#[derive(kameo::Actor)]
pub struct ToolRegistry {
    tools: HashMap<String, DynTool>,
    /// Compiled argument schema per registered tool, built on the first
    /// [`AppInvoke`] for that tool and dropped with the registration (46 §7:
    /// polling apps must not pay a compile per call). Keyed like `tools`, so
    /// it can never hold more than the tools that exist.
    validators: HashMap<String, schema::Compiled>,
    /// Plugin system-prompt blocks by plugin name (07 §4 part 7): sorted, so
    /// the rendered prompt is stable across restarts.
    prompts: BTreeMap<&'static str, String>,
    /// Fence checkers by language from [`RegisterFenceChecker`].
    fence_checkers: HashMap<String, Arc<dyn FenceChecker>>,
    policy: Policy,
    /// `tools.approvals`: false turns every `Ask` into `Allow`.
    approvals: bool,
    /// `tools.approval_ux`: live explained & grouped approvals UX settings (design doc 239).
    approval_ux: crate::ApprovalUxSettings,
    /// 183 §4.5 (W-4): sessions' approval pins (`sessions.approvals`): `true`
    /// keeps `Ask` an `Ask` even with `tools.approvals: false`, `false` turns
    /// it into `Allow`; no entry inherits `tools.approvals`. Subagents
    /// inherit the nearest ancestor's pin through `parents`.
    pin: HashMap<SessionId, bool>,
    /// Tool names a session (and its subagents) does not see: absent from
    /// [`ListTools`], `unknown tool` on [`Invoke`]. An [`mcp_server_key`]
    /// entry hides every tool of that MCP server, including tools it registers
    /// later. The persistent switch is `off` in `mcp/config.yaml`.
    hidden: HashMap<SessionId, HashSet<String>>,
    /// 245: frozen per-session profile loadouts installed at session start via [`SetLoadout`]
    /// (and updated in-place only by explicit [`LoadGroup`] calls for `on_request` groups).
    loadouts: HashMap<SessionId, crate::profiles::SessionLoadout>,
    /// Bumped whenever a [`SetHidden`], [`RestoreHidden`], [`SetLoadout`], or [`LoadGroup`]
    /// changes visibility; a running turn compares it before each model call ([`HiddenEpoch`]).
    hidden_epoch: u64,
    /// 206: the harness-wide builtin switch (`tools.builtins.disabled`): builtin
    /// names and [`builtins::category_key`]s hidden for every session. Seeded at
    /// [`start`], changed by [`SetBuiltinsDisabled`]; never touches MCP tools.
    builtins_disabled: HashSet<String>,
    /// High-level tool categories and their builtin/MCP assignments.
    categories: ToolCategoriesConfig,
    /// 219 §3.1: the harness-wide always-ask set (`tools.always_ask`): tool names and
    /// [`mcp_server_key`]s whose calls always raise a human card. Seeded at [`start`],
    /// changed by [`SetAlwaysAsk`] with no session.
    always_ask: HashSet<String>,
    /// 219 §3.2: each chat's own always-ask set (`sessions.always_ask`); subagents
    /// inherit their ancestors' through `parents`.
    always_ask_session: HashMap<SessionId, HashSet<String>>,
    /// 219 §3.2: sessions whose stored `sessions.always_ask` could not be read at restore
    /// ([`AlwaysAskUnreadable`]). Their entries are unknown, so every `Mutating`-or-above call
    /// in them and their subagents is always ask until a [`RestoreAlwaysAsk`] reads the row.
    /// Only that failure path sets this; no entry a client can write means "everything".
    always_ask_unreadable: HashSet<SessionId>,
    /// Per-session remembered secret-read canonical IDs (`vault:<name>`, `aws/<conn>/<name>`,
    /// `bw/<conn>/<item-id>`), set via [`AllowSecretsForSession`]. In-memory only; cleared on
    /// session forget or restart. Only waives the secret-read escalation and `Direction::Read`
    /// external always-ask entries — never `Mutating`/`Destructive` tool policy, `human_only`,
    /// or Write/Delete/Send gates.
    session_secret_allow: HashMap<SessionId, HashSet<String>>,
    /// child → parent, from [`SetParent`]; a session inherits its ancestors' pin and hidden set.
    parents: HashMap<SessionId, SessionId>,
    /// Risk ceiling per session from [`SetCap`]: a tool above it is neither
    /// listed for nor runnable by the session or its subagents, except
    /// [`CAP_EXEMPT`]. In memory only, like `hidden`.
    cap: HashMap<SessionId, Risk>,
    /// Sessions where the [`Self::cap`] walk up `parents` stops ([`SetCapRoot`]): a subagent
    /// the owner let exceed its parent keeps only its own ceiling. In memory only, like `cap`.
    cap_roots: HashSet<SessionId>,
    /// 183 §14.6 (W-39): a contact's turn in an exported chat, from [`SetTurnCap`]; read
    /// beside `cap` (the stricter wins, down the tree), never written into it.
    turn_cap: HashMap<SessionId, Risk>,
    /// 183 §7.6 (Z3-R2): contact sessions are default-deny. A session (a contact's inbox) or
    /// a contact's turn (in an exported chat) with an allowlist here sees only the tools
    /// named in it; every other tool is hidden, for it and its subagents. In memory only,
    /// re-installed at every actor start of a contact session.
    allow_only: HashMap<SessionId, HashSet<String>>,
    /// The turn-scoped allowlist of a contact's turn, from [`SetAllowOnly`] with `turn`.
    turn_allow_only: HashMap<SessionId, HashSet<String>>,
    /// 251: tools a chat-share guest's turn may not run whatever its ceiling, from
    /// [`SetTurnDeny`]; an entry ending in `*` is a prefix. Cleared with the turn cap.
    turn_deny: HashMap<SessionId, Vec<String>>,
    /// 251 §5: tools a session and its subagents never run, from [`SetDeny`] (a subagent
    /// spawned in a chat-share guest's turn gets the turn's deny set); same rules as
    /// `turn_deny`.
    deny: HashMap<SessionId, Vec<String>>,
    /// 16 §5 (2026-11-11): sessions a plugin runs a tool call under without the local-network
    /// grant it holds itself (a notebook source's ingest job), from [`SetNoLan`].
    no_lan: HashSet<SessionId>,
    /// 210 §7.2: sessions a chat channel bound to a thread whose user is not the owner, from
    /// [`SetNonOwnerThread`]. A human-only tool is refused in them and their subagents. In
    /// memory only; the channels re-send it for their bound threads at start.
    non_owner_thread: HashSet<SessionId>,
    /// `<data_dir>/config.yaml`, for the persistent switch.
    config_path: PathBuf,
    /// Per-root file capability from [`InstallResources`] (51 §4.5); a
    /// session without one resolves through `parents`, then to `durable`.
    resources: HashMap<SessionId, Arc<SessionResources>>,
    /// [`SessionResources::durable`] of the data dir: what every session gets
    /// unless a private root was installed.
    durable: Arc<SessionResources>,
    /// Looked up at first `Ask`, never at start (no start-order coupling).
    approval: Option<ActorRef<Approval>>,
    /// The jobs actor, wired directly by [`start`] (and unit tests); when
    /// `None`, falls back to `ActorRef::<Jobs>::lookup(JOBS_ACTOR)`.
    jobs: Option<ActorRef<Jobs>>,
    /// The activity supervisor (47 §4), from [`RegisterActivity`]. `None`
    /// until `Agents` registers: invocations run untracked and nothing is
    /// certified. `Some` and dead: invocations fail closed.
    activity: Option<ActivitySink>,
    /// Invocations admitted while `activity` was `None`, held until their
    /// task ends. [`RegisterActivity`] adopts them, so a sink installed
    /// mid-flight starts with a blocker per running call instead of an empty
    /// ledger it would wrongly certify. Entries are inserted in the mailbox,
    /// so a registration queued behind an [`Invoke`] always sees it.
    untracked: Arc<Mutex<HashMap<OperationId, Activity>>>,
    /// Availability source for the communication tools (50 §2.2), from
    /// [`InstallCommunicationAccess`]. `None`: those tools are disabled
    /// fail-closed for every session. Not a permission input: `policy`
    /// still runs for every call this lets through.
    communication: Option<Arc<dyn CommunicationAccess>>,
    /// The MCP allowlist source (67 §6.3), from [`InstallMcpAccess`]. `None`:
    /// every MCP tool is offered to every session.
    mcp_access: Option<Arc<dyn McpAccess>>,
    /// The [`crate::mcp::Mcp`] actor attached to this registry (weak, so a
    /// dropped test actor never stays pinned). Notified off-mailbox via
    /// [`crate::mcp::ReRegister`] whenever a non-MCP tool blocks or displaces
    /// an MCP tool.
    mcp: Option<WeakActorRef<crate::mcp::Mcp>>,
    /// The caller's execution bound (50 §8), from [`InstallExecutionGate`];
    /// `None`: waits are not reported to anyone.
    gate: Option<Arc<dyn ExecutionGate>>,
    /// 109 §3.3 step 6: the journal seam, from [`InstallJournal`]; a
    /// [`NoopJournal`] until the agent installs its store. [`invoke`] marks
    /// every call `started` / `finished` through it.
    journal: Arc<dyn Journal>,
    /// Lifecycle owners from [`RegisterLifecycle`] (51 §4.4), by name; a
    /// second registration under a name replaces the first.
    participants: Vec<Participant>,
    /// Owner names [`ExpectParticipants`] said must register before
    /// [`ParticipantsReady`] says so.
    expected: Vec<&'static str>,
    /// The `shell` tool's per-session shells, dropped for a closed subtree.
    #[cfg(not(target_os = "ios"))]
    shells: Arc<Mutex<HashMap<SessionId, Shell>>>,
    /// How long [`CloseTreeAll`] waits on one participant.
    close_timeout: Duration,
    /// `tools.pty_idle_secs`, shared with the `start` tool (61 §1.6); the
    /// persistent knob is [`SetPtyIdle`].
    pty_idle: Arc<AtomicU64>,
    /// 145 §0.4: per-session promotion delay from [`SetPromoteAfter`]; a
    /// session absent here never promotes. Read by [`Invoke`] only.
    promote_after: HashMap<SessionId, Duration>,
    /// 145 §0.5: the [`ToolCx::cancel`] of every inline call still running,
    /// by `(session, call_id)`; [`CancelCalls`] fires them. A promoted call
    /// leaves the map (its token is the job's from then on).
    inflight: Arc<Mutex<HashMap<(SessionId, String), CancellationToken>>>,
}

/// One [`RegisterLifecycle`] entry: owner name, its `TreeOpened` recipient, its `CloseTree` reply recipient.
type Participant = (
    &'static str,
    Option<Recipient<TreeOpened>>,
    ReplyRecipient<CloseTree, CloseAck>,
);

/// `ask` → `Vec<ToolSpec>` for every registered tool, sorted by name; with a
/// session, minus what [`SetHidden`] hid for it or an ancestor.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListTools(pub Option<SessionId>);

/// `ask` → `()`. Hide (or show again) tools for one session; the owner writes
/// the session's set to `sessions.hidden_tools` (the journal) before it replies.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetHidden {
    /// Session to switch (its subagents follow).
    pub session: SessionId,
    /// Registered tool names, [`mcp_server_key`]s for whole MCP servers, or
    /// [`builtins::category_key`]s for whole builtin categories (206).
    pub tools: Vec<String>,
    /// `true` hides.
    pub hidden: bool,
}

/// Prefix of a [`SetHidden`] entry naming a whole MCP server (see [`mcp_server_key`]).
pub const MCP_SERVER_HIDE_PREFIX: &str = "mcp:";

/// The [`SetHidden`] entry that hides every tool of MCP server `server` for a
/// session and its subagents — tools the server registers later (reconnect,
/// restart) included. MCP tool names cannot contain `:`, so it matches no tool.
pub fn mcp_server_key(server: &str) -> String {
    format!("{MCP_SERVER_HIDE_PREFIX}{server}")
}

/// `ask` → `u64`: the registry's hide generation. It changes whenever a
/// session's hide set does, so a running turn re-lists its tools (prompt index,
/// runtime function set, direct tools) before its next model call.
#[derive(Clone, Copy, Debug)]
pub struct HiddenEpoch;

/// `tell`: bump [`HiddenEpoch`] after a session's active environments change so
/// running turns re-list tools (unhiding / re-hiding env-bound MCP servers).
#[derive(Clone, Copy, Debug)]
pub struct BumpHiddenEpoch;

/// `ask` → `HashSet<String>`: what [`SetHidden`] hid for the session or an ancestor.
#[derive(Clone, Copy, Debug)]
pub struct HiddenTools(pub SessionId);

/// `ask` → `()`: replace a session's own hidden set with the list loaded from
/// its `sessions.hidden_tools` row (actor spawn: boot, resume, take) without
/// writing it back. Engine-internal. Names of tools not registered (removed
/// since) stay inert: hiding is by name, so they match nothing.
#[derive(Clone, Debug)]
pub struct RestoreHidden {
    /// The session.
    pub session: SessionId,
    /// The row's names; empty clears any set held in memory.
    pub tools: Vec<String>,
}

/// `ask` → `Vec<BuiltinCategory>` (206): every registered builtin (`Native`
/// source) by category, in [`CATEGORIES`] order, tools sorted by name; a
/// category with no registered tool is left out. With a session, `hidden`
/// reports its (and its ancestors') hide set.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListBuiltins(pub Option<SessionId>);

/// `ask` → `Result<(), BuiltinsSwitchError>` (206): add (`disabled`) or remove
/// names in the harness-wide builtin switch. The new set is written to
/// `tools.builtins.disabled` first and only then applied, so an error leaves
/// memory and file as they were. A call that changes nothing writes nothing and
/// leaves [`HiddenEpoch`] alone.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetBuiltinsDisabled {
    /// Builtin tool names and [`builtins::category_key`]s. Adding: each must be a
    /// registered builtin or a known category key. Removing: also any name in the
    /// set (a stale entry of a tool no longer registered).
    pub names: Vec<String>,
    /// `true` switches them off for every session.
    pub disabled: bool,
}

/// Why [`SetBuiltinsDisabled`] changed nothing (206).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuiltinsSwitchError {
    /// Names that are neither a registered builtin nor a known category key
    /// (nor, when removing, in the set).
    Unknown(Vec<String>),
    /// `config.yaml` could not be written: the path and the reason.
    NotWritten(String),
}

impl std::fmt::Display for BuiltinsSwitchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown(names) => write!(
                f,
                "not a builtin tool or category key: {}",
                names.join(", ")
            ),
            Self::NotWritten(why) => write!(
                f,
                "the config file could not be written, nothing changed: {why}"
            ),
        }
    }
}

/// `ask` → every high-level tool category, defaults first in display order and
/// custom categories sorted by label. With a session, `hidden` includes ancestors.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListToolCategories(pub Option<SessionId>);

/// `ask` → the `tcat:<id>` hides a brand-new root interactive session starts with.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultHiddenCategories;

/// `ask` → create or replace a custom category, persisted before it is applied.
#[derive(Clone, Debug)]
pub struct UpsertToolCategory {
    /// Existing custom id to update, a new explicit id, or `None` to slugify `label`.
    pub id: Option<String>,
    /// Display name; leading and trailing whitespace is trimmed.
    pub label: String,
    /// One-line summary; `None` stores an empty description.
    pub description: Option<String>,
}

/// `ask` → delete a custom category and every assignment/default referring to it.
#[derive(Clone, Debug)]
pub struct DeleteToolCategory {
    /// Custom category id to delete.
    pub id: String,
}

/// `ask` → assign an MCP server to a category, or clear its assignment with `None`.
#[derive(Clone, Debug)]
pub struct SetMcpCategory {
    /// MCP server name.
    pub server: String,
    /// Existing default or custom category id, or `None` to clear.
    pub category: Option<String>,
}

/// `ask` → override a native tool's default category, or clear the override.
#[derive(Clone, Debug)]
pub struct SetToolCategory {
    /// Registered native tool name (or a stale name when clearing).
    pub tool: String,
    /// Existing default or custom category id, or `None` to clear.
    pub category: Option<String>,
}

/// `ask` → set the categories hidden in brand-new root interactive sessions.
#[derive(Clone, Debug)]
pub struct SetDefaultToolCategories {
    /// Existing category ids; sorted and deduplicated before persistence.
    pub disabled: Vec<String>,
}

/// 219 §2.1: tools that run inside the agent loop and never pass the registry, so an
/// always-ask entry for them could never fire: `python`, `todo`, `set_status`, `advise`,
/// `consult` and the endless tools. [`SetAlwaysAsk`] refuses to add them.
pub const LOOP_LOCAL_TOOLS: &[&str] = &[
    "python",
    "todo",
    "set_status",
    "advise",
    "consult",
    "zoom",
    "recall",
    "date",
    "ledger",
];

/// 219 §2.4: the tools that (re)register MCP servers. Re-adding a server under another name
/// would escape its `mcp:<server>` and `<server>__<tool>` entries, so while any always-ask
/// entry applies to a session these calls are always ask there too.
pub const MCP_ADMIN_TOOLS: &[&str] = &["add_mcp_server", "remove_mcp_server", "add_mcp_repo"];

/// `ask` → `Result<AlwaysAskState, AlwaysAskError>` (219 §4): add (`on`) or remove one
/// always-ask entry, harness-wide (`session: None`, persisted to `tools.always_ask` before
/// it is applied) or for one chat and its subagents (written through the journal). An
/// entry is a registered tool name or an [`mcp_server_key`]. Setting the current state
/// changes nothing and writes nothing. No human check here: that is the RPC layer's (§2.4).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetAlwaysAsk {
    /// The chat, or `None` for the harness-wide set.
    pub session: Option<SessionId>,
    /// Tool name or [`mcp_server_key`].
    pub tool: String,
    /// `true` adds the entry.
    pub on: bool,
}

/// `ask` → `()`: replace a session's own always-ask set with the list loaded from its
/// `sessions.always_ask` row (actor spawn) without writing it back. Empty clears it.
#[derive(Clone, Debug)]
pub struct RestoreAlwaysAsk {
    /// The session.
    pub session: SessionId,
    /// The row's names.
    pub names: Vec<String>,
}

/// `ask` → `()`: the session's `sessions.always_ask` row could not be read or parsed at
/// restore (219 §3.2). Fail closed: every `Mutating`-or-above call in the session and its
/// subagents is always ask until a [`RestoreAlwaysAsk`] for it succeeds.
#[derive(Clone, Copy, Debug)]
pub struct AlwaysAskUnreadable {
    /// The session whose row failed.
    pub session: SessionId,
}

/// `ask` → [`AlwaysAskState`]: the harness-wide set and, with a session, its own and
/// its ancestors' entries.
#[derive(Clone, Copy, Debug, Default)]
pub struct GetAlwaysAsk {
    /// The chat asked about; `None` reports the harness-wide set only.
    pub session: Option<SessionId>,
}

/// 219 §4: the always-ask entries that apply, by where they come from.
#[derive(
    Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AlwaysAskState {
    /// `tools.always_ask`, sorted.
    pub global: Vec<String>,
    /// This chat's own entries, sorted; empty for a global query.
    pub session: Vec<String>,
    /// Entries from ancestor chats not in `session`, sorted.
    pub inherited: Vec<String>,
}

/// Why [`SetAlwaysAsk`] changed nothing (219 §4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AlwaysAskError {
    /// A loop-local tool ([`LOOP_LOCAL_TOOLS`]) cannot be marked.
    LoopLocal(String),
    /// The entry could not be stored: `config.yaml not written: <err>` (harness-wide) or
    /// `sessions.always_ask not written: <err>` (a chat), shown after `always_ask: `.
    NotWritten(String),
    /// The tool name is empty.
    Empty,
}

impl std::fmt::Display for AlwaysAskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LoopLocal(name) => write!(
                f,
                "always_ask: {name} runs inside the agent loop and is never gated; mark the runtime functions it calls instead"
            ),
            Self::NotWritten(why) => write!(f, "always_ask: {why}"),
            Self::Empty => f.write_str("always_ask: tool name is empty"),
        }
    }
}

impl std::error::Error for AlwaysAskError {}

/// `ask` → [`ToolOutput`] (206): [`Invoke`] for a call the harness makes itself (a
/// notebook read, an overview's `show`, a Settings test), not a model. It skips only
/// the builtin switch ([`ToolRegistry::builtin_switched`]); hides by name or MCP
/// server, allowlists, caps, policy and approvals apply as for [`Invoke`]. Never for
/// a call made on a model's behalf.
#[derive(Debug)]
pub struct HarnessInvoke(pub ToolCall);

/// `ask` → [`ToolOutput`]. Never fails: unknown tool, denied approval, bad
/// args, tool panic and timeout all come back as `ToolOutput { is_error: true }`.
#[derive(Debug)]
pub struct Invoke(pub ToolCall);

/// Design 246: invoke an MCP tool on behalf of an embedded MCP App view.
/// Enforces same-server binding, `app_callable` visibility (while allowing `!model_visible`),
/// secret/env_file placeholder rejection, max-1 pending approval card per `(session, view_call_id)`,
/// and the full [`ToolRegistry::invoke`] risk/policy/approval/environment pipeline.
#[derive(Clone, Debug)]
pub struct InvokeMcpApp {
    /// Owning session.
    pub session: SessionId,
    /// Unique call id for this app-initiated invocation (`mcp-app:<uuid>`).
    pub call_id: String,
    /// Originating tool call id whose MCP App view initiated this request (rate-limit key).
    pub view_call_id: String,
    /// MCP server bound strictly from `mcp_app_views(session, view_call_id)`.
    pub server: String,
    /// Registered tool name in [`ToolRegistry`].
    pub name: String,
    /// Tool arguments supplied by the view.
    pub args: serde_json::Value,
}

/// Design 246: verify `server` is admitted for `session` under `Risk::ReadOnly`
/// before proxying an MCP App `resources/read` request.
#[derive(Clone, Debug)]
pub struct CheckMcpServerAdmitted {
    /// Owning session.
    pub session: SessionId,
    /// MCP server bound strictly from `mcp_app_views`.
    pub server: String,
}

/// `ask` → [`ToolOutput`] (216 §10.3): [`Invoke`] for a call an external plugin brokers
/// (`call`), never the model's. Visibility, policy and the tool's own risk apply as for
/// [`Invoke`]; when the policy asks, the card is a [`RequestHumanOnly`] (the double and channel
/// users cannot answer it) whose args gain `requested_by: "<requester> wants to run <tool>"`.
/// Timeout is the ordinary one and denies. Never fails.
#[derive(Debug)]
pub struct InvokeHumanOnly {
    /// The call, in the plugin's headless session.
    pub call: ToolCall,
    /// Who asks, as the card names it (`plugin turns`).
    pub requester: String,
}

/// `ask` → [`AppInvoked`]. The app bridge's entry (46 §6): the same tool
/// map, visibility, policy, activity admission, secret expansion and body as
/// [`Invoke`], plus what only a published app has: a bound identity to hold
/// the tool to, an argument re-check against the current schema, and
/// consent evidence. Never fails. Not for model calls: those go through
/// [`Invoke`] and keep asking.
#[derive(Debug)]
pub struct AppInvoke {
    /// `call.id` is the app request id (stable across transport retries).
    pub call: ToolCall,
    /// The press that caused this call, or `None` for an automatic query
    /// (load, refresh, state change).
    pub activation: Option<UserActivation>,
    /// [`ToolInspection::identity`] recorded when the app was published; any
    /// other current identity is [`AppInvoked::Unavailable`], never a rebind.
    pub expected_identity: String,
}

/// Evidence that a human activated one action of one committed app record,
/// constructed by the app bridge after validating the binding. It answers
/// `Ask` for exactly the call whose id equals `request_id`: it is not
/// inherited by later refreshes, other `@Run` targets or the model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserActivation {
    /// Artifact record (`call_id`) of the app version that was on screen.
    pub record_call_id: String,
    /// The action execution the renderer created on real activation.
    pub action_id: String,
    /// The one invocation this covers; must equal [`ToolCall::id`].
    pub request_id: String,
}

/// Outcome of [`AppInvoke`].
#[derive(Clone, Debug, kameo::Reply)]
pub enum AppInvoked {
    /// Dispatched; ran to an output (which may itself be an error).
    Completed(ToolOutput),
    /// Effective policy is `Ask` and nothing activated it: nothing ran, no
    /// prompt was shown. The app renders a Load/Refresh affordance whose
    /// press is the approval (46 §6.1).
    NeedsApproval,
    /// Never dispatched: unknown or hidden tool, identity changed since
    /// publication, arguments fail the current schema, activation does not
    /// cover this call, or policy is `Deny` (final, pressed or not).
    Unavailable(String),
}

/// Why [`ToolRegistry::admit_app`] refused a call: [`AppInvoked`] minus
/// `Completed`, so the `Err` arm stays a `String` wide.
enum Refused {
    NeedsApproval,
    Unavailable(String),
}

impl From<Refused> for AppInvoked {
    fn from(r: Refused) -> Self {
        match r {
            Refused::NeedsApproval => Self::NeedsApproval,
            Refused::Unavailable(why) => Self::Unavailable(why),
        }
    }
}

/// `ask` → `Result<ToolInspection, String>`: one visible tool's spec,
/// origin, identity and what the policy would do for `session` right now.
/// `args`, when known, raises `action` for secret placeholders like the
/// gate does; `None` reports the policy of the tool alone (publish time).
/// `Err` = unknown or hidden.
#[derive(Clone, Debug)]
pub struct InspectTool {
    /// Session whose visibility and approval switches apply.
    pub session: SessionId,
    /// Registered tool name.
    pub name: String,
    /// Arguments about to be sent, if known.
    pub args: Option<serde_json::Value>,
}

/// `ask` → `Vec<ToolInspection>`, sorted by name: [`ListTools`] with origin
/// and identity, for the publish-time snapshot a parser check binds to.
/// `action` is the tool's own policy (no args).
#[derive(Clone, Copy, Debug, Default)]
pub struct DescribeTools(pub Option<SessionId>);

/// What an app binds to and shows for one tool.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ToolInspection {
    /// The spec as the model sees it.
    pub spec: ToolSpec,
    /// Native, or the MCP server entry without credentials. Display only.
    pub source: ToolSource,
    /// The binding: sha256 hex over the name, schema and the tool's private
    /// origin fingerprint ([`crate::ErasedTool::origin`]). Opaque: store and
    /// compare it, never recompute it. Risk/policy are not part of it.
    pub identity: String,
    /// Effective action for the asking session (`Ask` = an automatic app
    /// call comes back [`AppInvoked::NeedsApproval`]).
    pub action: PolicyAction,
}

/// `ask` → `()`. Replaces an existing tool with the same name, except an MCP
/// tool never overwrites a non-MCP tool (it is relocated to `<server>__<name>`)
/// and a non-MCP tool that displaces an MCP tool relocates it to `<server>__<name>`.
pub struct RegisterTool(pub DynTool);

/// `ask` → `()`. Removes a tool by name; unknown name is a no-op.
pub struct UnregisterTool(pub String);

/// `ask` → `()`: attach the [`crate::mcp::Mcp`] actor owning this registry's MCP
/// tools so [`RegisterTool`] can ask it to re-run registration after a collision.
pub(crate) struct AttachMcp(pub WeakActorRef<crate::mcp::Mcp>);

/// `ask` → `HashSet<String>`: every currently registered non-MCP tool name
/// (`Native` and `Plugin`), queried live by MCP registration so MCP never
/// shadows a tool registered by any plugin regardless of startup order.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct NonMcpToolNames;

/// `ask` → `()`: remove every currently registered `ToolSource::Mcp` tool whose
/// name is not in `.0`. Non-MCP (`Native` and `Plugin`) tools are never touched.
pub(crate) struct PruneMcpTools(pub HashSet<String>);

/// `ask` → `()`: remove every currently registered `ToolSource::Mcp` tool owned
/// by server `.0`. Non-MCP tools and other servers' tools are never touched.
pub(crate) struct UnregisterMcpServer(pub String);

/// `ask` → `Option<ToolSource>`: who registered `name`, `None` when nothing is. 216 §8: a plugin
/// tool never replaces a native, MCP or other plugin's tool, and unregisters only its own names.
pub struct ToolSourceOf(pub String);

/// `ask` → `Result<(), String>` (kameo lifts `Err` to
/// `SendError::HandlerError`). Install the activity supervisor's recipients
/// (47 §4.1). From now on every [`Invoke`] is admitted before it runs and
/// settled when its real work stops. Every invocation already running
/// untracked is reported to the sink as `Settle::Unknown` before the reply.
/// `Ok` additionally means the `Jobs` actor installed the same sink
/// ([`InstallActivity`]): nothing this crate runs is invisible to the
/// supervisor. `Err` (no jobs actor, or it did not install): invocations are
/// covered, jobs are not; the supervisor must not certify. Registering again
/// replaces the sink for new work.
pub struct RegisterActivity(pub ActivitySink);

/// `ask` → `Option<ActivitySink>`: the registered supervisor, for work
/// admitted outside any invocation (RPC job start, 47 §4.2 rule 3). Inside
/// an invocation use [`activity::current`] instead.
#[derive(Clone, Copy, Debug, Default)]
pub struct ActivityRecipient;

/// `ask` → `()`. Install the agent-owned [`CommunicationAccess`] the
/// registry consults for `discover_peers`, `send_message` and
/// `spawn_subagent` ([`communication::GATED`]): absent from
/// [`ListTools`]`(Some(session))` and refused by [`Invoke`] with a
/// [`communication::DISABLED`] error unless it says the session is enabled,
/// both when the call arrives and again after any approval resolves. Until
/// installed those names are disabled for everyone. Installing again
/// replaces the source for new calls; calls already admitted keep the token
/// they were admitted under.
pub struct InstallCommunicationAccess(pub Arc<dyn CommunicationAccess>);

/// Per-session MCP allowlist (67 §6.3): the roster plugin installs it; the
/// registry asks it, for the session that lists or calls, whether an MCP
/// tool of `server` named `tool` (the server's own name) is offered. A tool
/// it refuses is hidden exactly like a [`SetHidden`] one. Sessions the
/// source does not know are unaffected (`true`).
#[async_trait::async_trait]
pub trait McpAccess: Send + Sync {
    /// May `session` see `server`'s `tool`?
    fn allows(&self, session: SessionId, server: &str, tool: &str) -> bool;

    /// Persist access for the agent whose approved `add_mcp_server` just connected
    /// `server`. Unrestricted sessions need no grant. Must update the read model
    /// before returning; other visibility and risk gates still apply.
    async fn grant(&self, session: SessionId, server: &str) -> Result<(), String>;
}

/// `ask` → `()`: install the [`McpAccess`] source; installing again replaces it.
pub struct InstallMcpAccess(pub Arc<dyn McpAccess>);

impl Message<InstallMcpAccess> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: InstallMcpAccess, _: &mut Context<Self, Self::Reply>) {
        self.mcp_access = Some(m.0);
    }
}

/// Clone the source so granting can await the roster outside this mailbox.
pub(crate) struct GetMcpAccess;

impl Message<GetMcpAccess> for ToolRegistry {
    type Reply = Option<Arc<dyn McpAccess>>;

    async fn handle(&mut self, _: GetMcpAccess, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.mcp_access.clone()
    }
}

/// The caller's execution bound (50 §8), consulted by [`Invoke`]: once when
/// an invocation starts executing and around the points where it stops to
/// wait on a human — the approval ask, and the body of a tool that *is*
/// such a wait (`ask_user`). Not a permission input: it never decides
/// whether the tool runs, only whether the caller counts it as running.
pub trait ExecutionGate: Send + Sync {
    /// An invocation of `session` starts: `tool` and its raw arguments let
    /// the caller recognise a call that waits from the start (a blocking
    /// peer send). `None` when the caller bounds nothing for this session;
    /// `Some` is held until the body stopped, however it stopped.
    fn begin(&self, session: SessionId, tool: &str, args: &serde_json::Value) -> Option<Running>;

    /// An invocation of `session` is about to wait. `None` when the caller
    /// bounds nothing for this session (an ordinary human turn); `Some` is
    /// the suspension to [`Suspension::resume`] before anything executes
    /// again. Dropping it unresumed means the invocation ended in the wait
    /// (denied, timed out, cancelled): the caller retracts the wait and
    /// acquires nothing.
    fn suspend(&self, session: SessionId) -> Option<Suspension>;
}

/// A running invocation as the caller counts it; dropping it is the end.
pub type Running = Box<dyn Send>;

/// One suspended wait of an invocation; see [`ExecutionGate`].
pub struct Suspension(Box<dyn Suspended>);

/// The caller's side of a [`Suspension`].
pub trait Suspended: Send {
    /// The wait resolved and the invocation is about to execute again:
    /// complete once it may. `false` when the caller's turn is over and the
    /// invocation should not run.
    fn resume(self: Box<Self>) -> Pin<Box<dyn Future<Output = bool> + Send>>;
}

impl Suspension {
    /// Wrap a caller's [`Suspended`].
    pub fn new(inner: impl Suspended + 'static) -> Self {
        Self(Box::new(inner))
    }

    /// See [`Suspended::resume`].
    pub async fn resume(self) -> bool {
        self.0.resume().await
    }
}

/// `ask` → `()`. Install the caller's [`ExecutionGate`]; installing again
/// replaces it for new invocations.
pub struct InstallExecutionGate(pub Arc<dyn ExecutionGate>);

/// `ask` → [`ExternalVerdict`]: the same gate as [`Invoke`] for a tool call
/// theuth does not run itself — an external harness's
/// `session/request_permission` (design doc 06 §3.4, §8.8). Timeout and a
/// missing approval actor are `Deny`.
#[derive(Clone, Debug)]
pub struct ExternalApproval {
    /// Session the call belongs to (approval pin inheritance).
    pub session: SessionId,
    /// Tool title, shown in the modal.
    pub tool: String,
    /// Raw arguments, shown in the modal.
    pub args: serde_json::Value,
    /// Risk class the caller derived (`acp::risk(kind)`).
    pub risk: Risk,
}

/// The answer to an [`ExternalApproval`]. `dismissed` (207): the user left the
/// call to the agent from Attention — not run, but not a refusal either; the
/// caller must not report it as one. `decision` is then `Deny`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, kameo::Reply)]
pub struct ExternalVerdict {
    /// Run it or not.
    pub decision: Decision,
    /// Not run because it was left to the agent, not refused.
    pub dismissed: bool,
}

impl ExternalVerdict {
    /// A plain allow / deny (gate, policy, timeout, unreachable approver).
    pub const fn plain(decision: Decision) -> Self {
        Self {
            decision,
            dismissed: false,
        }
    }
}

/// `ask` → `()`. A plugin's system-prompt paragraph: what its tools are for and
/// when to reach for them. Pure function of config (no clock, session, roster):
/// anything dynamic busts the system cache. Replaces the block for `plugin`.
pub struct RegisterPrompt {
    /// The plugin's `Plugin::name`.
    pub plugin: &'static str,
    /// Plain sentences; the harness owns headings and order.
    pub text: String,
}

/// `ask` → `()`. Removes a plugin's prompt block; unknown plugin is a no-op.
pub struct UnregisterPrompt(pub &'static str);

/// `ask` → every registered `(plugin, block)`, sorted by plugin name.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListPrompts;

/// One located error from a [`FenceChecker`]: `path` is the checker's
/// locator (`root`, `$stage`, `line:4`, …) or `""` when it has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FenceError {
    /// Where: the checker's locator, or `""` for the whole block.
    pub path: String,
    /// What, in the parser's words; shown to the model verbatim.
    pub message: String,
}

/// Validates the body of one reply fence (30 §5): a plugin registers one per
/// language it can parse (`mermaid`, `openui`). `Err` = the checker is
/// unavailable (helper missing, crashed, timed out); the loop treats such a
/// fence as valid rather than blaming the model.
#[async_trait::async_trait]
pub trait FenceChecker: Send + Sync {
    /// Located errors for `body`; empty means it renders.
    async fn check(&self, body: &str) -> Result<Vec<FenceError>, String>;
}

/// `ask` → `()`. Installs the checker for one fence language; replaces a
/// previous one for the same language.
pub struct RegisterFenceChecker {
    /// Fence info string (`mermaid`, `openui`).
    pub lang: String,
    /// The checker.
    pub checker: Arc<dyn FenceChecker>,
}

/// `ask` → `None` when no checker is registered for `lang`, else the
/// checker's result.
pub struct CheckFence {
    /// Fence info string.
    pub lang: String,
    /// Fence body without the fence lines.
    pub body: String,
}

/// `ask` → [`ApprovalsState`]. Turn approval prompts on or off: for one
/// session (pinned on its row, 183 §4.5) or, with `session: None`, for
/// everyone, persisted to `tools.approvals` in `<data_dir>/config.yaml`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SetApprovals {
    /// Session to switch; `None` switches the global default.
    pub session: Option<SessionId>,
    /// `true` prompts as the policy says; `false` never prompts.
    pub enabled: bool,
    /// 183 §4.5 (W-4): drop the session's pin (`sessions.approvals` back to
    /// NULL, inherit `tools.approvals`); `enabled` is then ignored.
    #[serde(default)]
    pub clear: bool,
}

/// `ask` → `()`: apply a session's pin loaded from its `sessions.approvals`
/// row (actor spawn: boot, resume, take) without writing it back. Engine-internal.
#[derive(Clone, Copy, Debug)]
pub struct RestoreApprovals {
    /// The session.
    pub session: SessionId,
    /// The row's pin; `None` clears any pin held in memory.
    pub pin: Option<bool>,
}

/// `ask` → [`ApprovalsState`]: the switches as they stand, for the global
/// default (`session: None`) or one session, without changing anything.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct GetApprovals {
    /// Session to read; `None` reads the global default alone.
    pub session: Option<SessionId>,
}

/// `ask` → `()`: persist `tools.pty_idle_secs` (61 §1.6) and use it for
/// every later `start` without `idle_secs`; `0` = never.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SetPtyIdle {
    /// Quiet-screen seconds before `<job_idle>`.
    pub seconds: u64,
}

/// `ask` → `u64`: the live `tools.pty_idle_secs`.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct GetPtyIdle;

/// `ask` → [`crate::ApprovalUxSettings`]: the live `tools.approval_ux` settings (design doc 239).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct GetApprovalUxSettings;

/// `ask` → `Result<crate::ApprovalUxSettings, String>`: validate, persist `tools.approval_ux`
/// to `config.yaml`, and apply live (design doc 239).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetApprovalUxSettings {
    /// New settings to validate and persist.
    pub settings: crate::ApprovalUxSettings,
}

/// `tell`: record that `session` is a subagent of `parent`, so it inherits
/// the parent's approval switch (and its [`crate::seat`]).
#[derive(Clone, Copy, Debug)]
pub struct SetParent {
    /// Child session.
    pub session: SessionId,
    /// Its parent.
    pub parent: SessionId,
}

impl Message<SetParent> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: SetParent, _: &mut Context<Self, Self::Reply>) {
        self.parents.insert(m.session, m.parent);
        crate::seat::inherit(m.session, m.parent);
    }
}

/// `ask` → `()`: record the stored parent of an ancestor whose actor is not spawned here
/// (219 §3.2), so a resumed subagent's inheritance walk reaches past it before that ancestor
/// spawns. Only the link: no [`crate::seat`] is inherited (the ancestor's own spawn seats it
/// from its row), and a link already known is kept.
#[derive(Clone, Copy, Debug)]
pub struct LinkAncestor {
    /// The ancestor session.
    pub session: SessionId,
    /// Its stored parent.
    pub parent: SessionId,
}

impl Message<LinkAncestor> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: LinkAncestor, _: &mut Context<Self, Self::Reply>) {
        self.parents.entry(m.session).or_insert(m.parent);
    }
}

/// `tell`: cap `session` (and its subagents) at `cap` — tools above it are
/// not offered and a call to one is `denied: subagent is capped`. `None`
/// clears the session's own entry; an ancestor's still applies.
#[derive(Clone, Copy, Debug)]
pub struct SetCap {
    /// Session to cap.
    pub session: SessionId,
    /// The ceiling; `None` removes it.
    pub cap: Option<Risk>,
}

impl Message<SetCap> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: SetCap, _: &mut Context<Self, Self::Reply>) {
        match m.cap {
            Some(cap) => self.cap.insert(m.session, cap),
            None => self.cap.remove(&m.session),
        };
    }
}

/// `ask`: make `session` a ceiling root (`root: true`) — [`EffectiveCap`] and the cap check
/// stop at it, so only its own [`SetCap`] (and its own turn cap) bound it and its
/// subagents, not its ancestors'. Set only for a subagent the owner allowed to exceed its
/// parent; `root: false` puts it back under its ancestors.
#[derive(Clone, Copy, Debug)]
pub struct SetCapRoot {
    /// The subagent.
    pub session: SessionId,
    /// Whether the ancestor walk stops at it.
    pub root: bool,
}

impl Message<SetCapRoot> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: SetCapRoot, _: &mut Context<Self, Self::Reply>) {
        if m.root {
            self.cap_roots.insert(m.session);
        } else {
            self.cap_roots.remove(&m.session);
        }
    }
}

/// `ask` → `bool`: whether `session` is a ceiling root ([`SetCapRoot`]).
#[derive(Clone, Copy, Debug)]
pub struct IsCapRoot(pub SessionId);

impl Message<IsCapRoot> for ToolRegistry {
    type Reply = bool;

    async fn handle(&mut self, m: IsCapRoot, _: &mut Context<Self, Self::Reply>) -> bool {
        self.cap_roots.contains(&m.0)
    }
}

/// `tell` (183 §14.6, W-39): a turn-scoped ceiling beside [`SetCap`] for a contact's turn in
/// an exported chat; the stricter of the two wins in `capped`, and the session's own
/// [`SetCap`] entry is never overwritten or cleared. `None` ends it (`TurnFinished`, cancel).
#[derive(Clone, Copy, Debug)]
pub struct SetTurnCap {
    /// The exported chat.
    pub session: SessionId,
    /// The contact's cap; `None` removes the turn cap.
    pub cap: Option<Risk>,
}

impl Message<SetTurnCap> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: SetTurnCap, _: &mut Context<Self, Self::Reply>) {
        match m.cap {
            Some(cap) => self.turn_cap.insert(m.session, cap),
            None => self.turn_cap.remove(&m.session),
        };
    }
}

/// `tell` (251 §5): a turn-scoped deny set beside [`SetTurnCap`] for a chat-share guest's turn:
/// the named tools (an entry ending in `*` is a prefix) are hidden and refused for the session
/// itself while the turn runs. `None` ends it (turn end, cancel).
#[derive(Clone, Debug)]
pub struct SetTurnDeny {
    /// The shared chat.
    pub session: SessionId,
    /// The deny set; `None` removes it.
    pub tools: Option<Vec<String>>,
}

impl Message<SetTurnDeny> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: SetTurnDeny, _: &mut Context<Self, Self::Reply>) {
        match m.tools {
            Some(t) => self.turn_deny.insert(m.session, t),
            None => self.turn_deny.remove(&m.session),
        };
    }
}

/// `ask` → `()` (251 §5): the named tools (an entry ending in `*` is a prefix) are hidden and
/// refused for `session` and every subagent below it, for good; `None` removes the session's
/// own entry. A subagent spawned in a chat-share guest's turn gets the turn's deny set this
/// way ([`EffectiveDeny`]), so it never outlives the turn with the owner's tools.
#[derive(Clone, Debug)]
pub struct SetDeny {
    /// The session.
    pub session: SessionId,
    /// The deny set; `None` removes it.
    pub tools: Option<Vec<String>>,
}

impl Message<SetDeny> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: SetDeny, _: &mut Context<Self, Self::Reply>) {
        match m.tools {
            Some(t) => self.deny.insert(m.session, t),
            None => self.deny.remove(&m.session),
        };
    }
}

/// `tell` (145 §0.4): inline calls of `session` whose body has not returned
/// after `after` are promoted to background jobs ([`crate::Adopt`]); `None`
/// never promotes. The agent sets it from `TalkLive.promote_after_ms` and
/// clears it when the talk ends. Not inherited by subagents.
#[derive(Clone, Copy, Debug)]
pub struct SetPromoteAfter {
    /// The talk's session.
    pub session: SessionId,
    /// Promotion delay; `None` clears it.
    pub after: Option<Duration>,
}

impl Message<SetPromoteAfter> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: SetPromoteAfter, _: &mut Context<Self, Self::Reply>) {
        match m.after {
            Some(after) => self.promote_after.insert(m.session, after),
            None => self.promote_after.remove(&m.session),
        };
    }
}

/// `tell` (145 §0.5): the turn running `session`'s inline calls was
/// cancelled — fire the [`ToolCx::cancel`] of every call still in flight,
/// before the caller writes its synthetic results. Promoted jobs are not
/// touched (their token is `cancel_job`'s).
#[derive(Clone, Copy, Debug)]
pub struct CancelCalls {
    /// The cancelled turn's session.
    pub session: SessionId,
}

impl Message<CancelCalls> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: CancelCalls, _: &mut Context<Self, Self::Reply>) {
        for ((s, _), token) in lock(&self.inflight).iter() {
            if *s == m.session {
                token.cancel();
            }
        }
    }
}

/// An MCP tool's name on its server: the registered name, less `<server>__` after a clash.
fn mcp_remote<'a>(name: &'a str, server: &str) -> &'a str {
    name.strip_prefix(server)
        .and_then(|rest| rest.strip_prefix("__"))
        .unwrap_or(name)
}

/// Tools a capped subagent keeps whatever its ceiling: reporting to its
/// parent is what a subagent is for, and `send_message` / `stop_subagent` are
/// `Mutating` for the approval policy (a peer's inbox or child lifecycle
/// changes), not because they touch anything the cap protects. A `read_only`
/// capped parent must still be able to stop its own children. The policy still
/// runs for these.
const CAP_EXEMPT: &[&str] = &[
    "send_message",
    "stop_subagent",
    "archive_finished_subagents",
];

/// `tell` (183 §7.6, Z3-R2): contact sessions are default-deny — no tool exists for `session`
/// (and its subagents) but the reply; everything else is hidden. `turn` scopes it to
/// the running contact turn of an exported chat (cleared at turn end), otherwise it is the
/// session's own (a contact's inbox). `None` clears that entry. 191 (D5): only the empty
/// list is installed; a non-empty `tools` is installed as the empty list and logged.
#[derive(Clone, Debug)]
pub struct SetAllowOnly {
    /// The inbox, or the exported chat whose contact turn runs.
    pub session: SessionId,
    /// The allowlist; `None` removes it.
    pub tools: Option<Vec<String>>,
    /// Turn-scoped (an exported chat's contact turn) rather than the session's own.
    pub turn: bool,
}

impl Message<SetAllowOnly> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: SetAllowOnly, _: &mut Context<Self, Self::Reply>) {
        let map = if m.turn {
            &mut self.turn_allow_only
        } else {
            &mut self.allow_only
        };
        match m.tools {
            // 191 (D5): every caller passes the empty list; a contact's session has no tool but
            // the reply. A non-empty one is installed as the empty list (never skipped: a
            // session with no entry drops out of `contact_scoped`; never installed as given).
            Some(t) => {
                if !t.is_empty() {
                    tracing::warn!(session = %m.session, tools = ?t, "a contact allowlist must be empty; installed empty");
                }
                map.insert(m.session, HashSet::new())
            }
            None => map.remove(&m.session),
        };
    }
}

/// `tell`: `session`'s owners write under `resources` from now on (51 §4.5).
/// The supervisor installs one per private root before its first turn;
/// subagents inherit through [`SetParent`].
#[derive(Clone, Debug)]
pub struct InstallResources {
    /// The root whose tool writes are being redirected.
    pub session: SessionId,
    /// Where `session` and its subagents write from now on.
    pub resources: Arc<SessionResources>,
}

impl Message<InstallResources> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: InstallResources, _: &mut Context<Self, Self::Reply>) {
        self.resources.insert(m.session, m.resources);
    }
}

/// `tell`: forget the root's [`InstallResources`] on close; later calls for
/// the id fall back to durable (and should not happen).
#[derive(Clone, Copy, Debug)]
pub struct RemoveResources(pub SessionId);

impl Message<RemoveResources> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: RemoveResources, _: &mut Context<Self, Self::Reply>) {
        self.resources.remove(&m.0);
    }
}

/// `ask` → `()`. An owner joins the lifecycle barrier (51 §4.4): `opened`,
/// when given, is told every [`OpenTree`]; `close` is asked every
/// [`CloseTreeAll`]. Registering the same `owner` again replaces the first.
pub struct RegisterLifecycle {
    /// The owner's name, as [`ExpectParticipants`] lists it and acks carry it.
    pub owner: &'static str,
    /// Told each [`TreeOpened`]; `None` for an owner with nothing to prepare.
    pub opened: Option<Recipient<TreeOpened>>,
    /// Asked each [`CloseTree`].
    pub close: ReplyRecipient<CloseTree, CloseAck>,
}

/// `ask` → `()`. The names of the enabled owners that must have registered
/// before [`ParticipantsReady`] says so; sent once by composition. `"jobs"`
/// is internal and never listed.
#[derive(Clone, Debug)]
pub struct ExpectParticipants(pub Vec<&'static str>);

/// `ask` → `Result<(), String>`: `Ok` once every [`ExpectParticipants`] name
/// registered; `Err` names the missing ones, comma-joined.
#[derive(Clone, Copy, Debug, Default)]
pub struct ParticipantsReady;

/// `ask` → `()`. Installs `resources` for every listed session and tells
/// every participant's `opened` recipient (off the mailbox, fire-and-forget).
#[derive(Clone, Debug)]
pub struct OpenTree(pub TreeOpened);

/// `ask` → `Vec<CloseAck>`: every participant's answer to the [`CloseTree`]
/// (a participant past the per-owner timeout or unreachable answers
/// `ok: false`), plus Jobs' own once it cancelled and reaped the subtree's
/// jobs and removed their logs. The subtree's shells and this actor's
/// `resources`/parent/hidden/pin/cap entries go with it.
#[derive(Clone, Debug)]
pub struct CloseTreeAll(pub CloseTree);

/// `tell` from the [`CloseTreeAll`] task: the subtree's entries go.
struct Forget(Vec<SessionId>);

impl Message<RegisterLifecycle> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: RegisterLifecycle, _: &mut Context<Self, Self::Reply>) {
        self.participants.retain(|(o, ..)| *o != m.owner);
        self.participants.push((m.owner, m.opened, m.close));
        tracing::info!(owner = m.owner, "registered lifecycle participant");
    }
}

impl Message<ExpectParticipants> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: ExpectParticipants, _: &mut Context<Self, Self::Reply>) {
        self.expected = m.0;
    }
}

impl Message<ParticipantsReady> for ToolRegistry {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        _: ParticipantsReady,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let missing: Vec<&str> = self
            .expected
            .iter()
            .copied()
            .filter(|e| !self.participants.iter().any(|(o, ..)| o == e))
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(missing.join(", "))
        }
    }
}

impl Message<OpenTree> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: OpenTree, _: &mut Context<Self, Self::Reply>) {
        for s in &m.0.sessions {
            self.resources.insert(*s, Arc::clone(&m.0.resources));
        }
        let opened: Vec<_> = self
            .participants
            .iter()
            .filter_map(|(_, o, _)| o.clone())
            .collect();
        tokio::spawn(async move {
            for o in opened {
                let _ = o.tell(m.0.clone()).await;
            }
        });
    }
}

impl Message<CloseTreeAll> for ToolRegistry {
    type Reply = DelegatedReply<Vec<CloseAck>>;

    async fn handle(
        &mut self,
        m: CloseTreeAll,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let tree = m.0;
        let parts: Vec<_> = self
            .participants
            .iter()
            .map(|(o, _, c)| (*o, c.clone()))
            .collect();
        let jobs = self.jobs_actor();
        let timeout = self.close_timeout;
        #[cfg(not(target_os = "ios"))]
        let shells = Arc::clone(&self.shells);
        let me = ctx.actor_ref().clone();
        tokio::spawn(async move {
            let owners = parts.into_iter().map(|(owner, close)| {
                let tree = tree.clone();
                async move {
                    match tokio::time::timeout(timeout, close.ask(tree)).await {
                        Ok(Ok(ack)) => ack,
                        Ok(Err(e)) => CloseAck::failed(owner, e.to_string()),
                        Err(_) => CloseAck::failed(owner, "timeout"),
                    }
                }
            });
            let jobs = async {
                let Some(jobs) = jobs else {
                    return CloseAck::failed("jobs", "jobs actor not running");
                };
                jobs.ask(CloseSessions {
                    sessions: tree.subtree.clone(),
                    cancel: tree.cancel.clone(),
                })
                .await
                .unwrap_or_else(|e| CloseAck::failed("jobs", e.to_string()))
            };
            let (mut acks, jobs) = futures::join!(futures::future::join_all(owners), jobs);
            acks.push(jobs);
            #[cfg(not(target_os = "ios"))]
            {
                let mut shells = lock(&shells);
                for s in &tree.subtree {
                    shells.remove(s);
                }
            }
            let _ = me.tell(Forget(tree.subtree)).await;
            tx.send(acks);
        });
        reply
    }
}

impl Message<Forget> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: Forget, _: &mut Context<Self, Self::Reply>) {
        for s in &m.0 {
            self.resources.remove(s);
            self.parents.remove(s);
            self.hidden.remove(s);
            self.loadouts.remove(s);
            self.always_ask_session.remove(s);
            self.always_ask_unreadable.remove(s);
            self.session_secret_allow.remove(s);
            self.pin.remove(s);
            self.cap.remove(s);
            self.cap_roots.remove(s);
            self.turn_cap.remove(s);
            self.allow_only.remove(s);
            self.turn_allow_only.remove(s);
            self.turn_deny.remove(s);
            self.deny.remove(s);
            self.no_lan.remove(s);
            self.non_owner_thread.remove(s);
            crate::seat::forget(*s);
            crate::textref::forget_clips(*s);
        }
    }
}

/// Whether prompts are on, globally and for the session asked about.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ApprovalsState {
    /// `tools.approvals`.
    pub global: bool,
    /// Whether the session prompts: its (or the nearest ancestor's) pin, else
    /// `tools.approvals`; meaningful only for a session query.
    pub session: bool,
    /// 183 §4.5 (W-4): the session's own pin (`sessions.approvals`): `Some(true)`
    /// = `'on'`, `Some(false)` = `'off'`, `None` = inherit (or a global query).
    /// Absent when `None`, as the TS `pin?` says (a `null` read as "off").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub pin: Option<bool>,
}

impl Message<SetApprovals> for ToolRegistry {
    type Reply = ApprovalsState;

    async fn handle(
        &mut self,
        m: SetApprovals,
        _: &mut Context<Self, Self::Reply>,
    ) -> ApprovalsState {
        match m.session {
            // 183 §4.5 (W-4): the session's own pin, written through to its row
            // before the reply, so a reader that re-applies the row sees it.
            Some(id) => {
                let pin = (!m.clear).then_some(m.enabled);
                self.set_pin(id, pin);
                self.journal.approvals(id, pin).await;
            }
            None => {
                self.approvals = m.enabled;
                let value = if m.enabled { "true" } else { "false" };
                if let Err(e) =
                    runtime::write_config_value(&self.config_path, "tools", "approvals", value)
                {
                    tracing::warn!("config.yaml: {e}");
                }
            }
        }
        let state = self.approvals_state(m.session);
        // 183 §12.2: every client of this engine (and, relayed, every viewer of the session on
        // another engine) shows the switch it gates by; the approval actor holds the runtime.
        if let Ok(Some(approval)) = ActorRef::<crate::Approval>::lookup(crate::APPROVAL_ACTOR) {
            let _ = approval
                .tell(crate::ApprovalsChanged {
                    session: m.session,
                    state,
                })
                .try_send();
        }
        state
    }
}

impl Message<RestoreApprovals> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: RestoreApprovals, _: &mut Context<Self, Self::Reply>) {
        self.set_pin(m.session, m.pin);
    }
}

impl Message<GetApprovals> for ToolRegistry {
    type Reply = ApprovalsState;

    async fn handle(
        &mut self,
        m: GetApprovals,
        _: &mut Context<Self, Self::Reply>,
    ) -> ApprovalsState {
        self.approvals_state(m.session)
    }
}

impl Message<SetPtyIdle> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: SetPtyIdle, _: &mut Context<Self, Self::Reply>) {
        self.pty_idle.store(m.seconds, Ordering::SeqCst);
        #[cfg(not(target_os = "ios"))]
        if let Some(jobs) = self.jobs_actor() {
            let idle = if m.seconds == 0 {
                Duration::ZERO
            } else {
                Duration::from_secs(m.seconds.max(10))
            };
            let _ = jobs.tell(crate::jobs::SetOwnerIdle(idle)).await;
        }
        if let Err(e) = runtime::write_config_value(
            &self.config_path,
            "tools",
            "pty_idle_secs",
            &m.seconds.to_string(),
        ) {
            tracing::warn!("config.yaml: {e}");
        }
    }
}

impl Message<GetPtyIdle> for ToolRegistry {
    type Reply = u64;

    async fn handle(&mut self, _: GetPtyIdle, _: &mut Context<Self, Self::Reply>) -> u64 {
        self.pty_idle.load(Ordering::SeqCst)
    }
}

impl Message<GetApprovalUxSettings> for ToolRegistry {
    type Reply = crate::ApprovalUxSettings;

    async fn handle(
        &mut self,
        _: GetApprovalUxSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> crate::ApprovalUxSettings {
        self.approval_ux.clone()
    }
}

impl Message<SetApprovalUxSettings> for ToolRegistry {
    type Reply = Result<crate::ApprovalUxSettings, String>;

    async fn handle(
        &mut self,
        m: SetApprovalUxSettings,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<crate::ApprovalUxSettings, String> {
        m.settings.validate()?;
        if !self.config_path.as_os_str().is_empty() {
            let pairs: [(&str, String); 7] = [
                ("group_similar", m.settings.group_similar.to_string()),
                ("min_group_size", m.settings.min_group_size.to_string()),
                (
                    "collect_window_ms",
                    m.settings.collect_window_ms.to_string(),
                ),
                ("collapse_after", m.settings.collapse_after.to_string()),
                ("explain_mode", m.settings.explain_mode.as_str().to_owned()),
                ("explain_flagged", m.settings.explain_flagged.to_string()),
                ("skip_obvious", m.settings.skip_obvious.to_string()),
            ];
            for (k, v) in pairs {
                runtime::write_nested_config_value(
                    &self.config_path,
                    "tools",
                    "approval_ux",
                    k,
                    &v,
                )
                .map_err(|e| format!("{} could not be written: {e}", self.config_path.display()))?;
            }
        }
        self.approval_ux = m.settings.clone();
        Ok(m.settings)
    }
}

impl ToolRegistry {
    /// Set (`Some`) or drop (`None`, inherit) the session's own pin.
    fn set_pin(&mut self, id: SessionId, pin: Option<bool>) {
        match pin {
            Some(on) => self.pin.insert(id, on),
            None => self.pin.remove(&id),
        };
    }

    /// The global switch and, for a session, its effective value (pin, else global).
    fn approvals_state(&self, session: Option<SessionId>) -> ApprovalsState {
        ApprovalsState {
            global: self.approvals,
            session: session.map_or(self.approvals, |id| {
                self.pinned(id).unwrap_or(self.approvals)
            }),
            pin: session.and_then(|id| self.pin.get(&id).copied()),
        }
    }

    /// The nearest pin of the session or an ancestor (183 §4.5).
    fn pinned(&self, mut id: SessionId) -> Option<bool> {
        // ponytail: linear walk per invoke; depth is capped by `max_depth`.
        loop {
            if let Some(&on) = self.pin.get(&id) {
                return Some(on);
            }
            id = *self.parents.get(&id)?;
        }
    }

    /// `name` is hidden for the session or an ancestor (by name, or its MCP server by
    /// [`mcp_server_key`]), is an MCP tool the session's agent may not see (67 §6.3), is
    /// outside a contact session's allowlist (183 Z3-R2), is blocked by a profile loadout or
    /// per-session override, or is a builtin switched off by a builtin switch (206).
    ///
    /// Precedence: harness-wide / `never:` / allowlist / env guard ALWAYS win; then per-session
    /// overrides (`on:tool:`, `<tool>`, `on:cat:`/`ask:cat:`/`cat:`, `on:mcp:`/`ask:mcp:`/`mcp:`,
    /// `tcat:`); then the frozen profile loadout baseline.
    fn is_hidden(&self, id: SessionId, name: &str) -> bool {
        if !self.allowlist_admits(id, name) {
            return true;
        }
        if let Some(hidden) = self.env_mcp_visibility(id, name) {
            return hidden;
        }
        if self.mcp_hidden(id, name) {
            return true;
        }
        let Some(tool) = self.tools.get(name) else {
            return self.hidden_apart_from_switch(id, name);
        };
        let loadout = self.effective_loadout(id);
        let chain = self.hidden_chain(id);
        match tool.source() {
            ToolSource::Native { .. } => {
                let group = builtins::category_of(name);
                // 1. Harness-wide off (`tools.builtins.disabled`) ALWAYS wins.
                if !self.builtins_disabled.is_empty()
                    && builtins::set_hides_tool(&self.builtins_disabled, name, group)
                {
                    return true;
                }
                // 2. Profile `never:` ALWAYS wins (except BASE_TOOLS floor).
                if !crate::profiles::is_base_tool(name)
                    && loadout.is_some_and(|l| {
                        !l.is_everything
                            && (l.never_tools.contains(name) || l.never_groups.contains(group))
                    })
                {
                    return true;
                }
                // 3. Per-session single-tool override.
                if let Some(on) =
                    crate::effective_tools::single_tool_override_in_chain(&chain, name)
                {
                    return !on;
                }
                // 4. Per-session group override (`on:cat:`, `ask:cat:`, `cat:` / alias),
                //    which takes precedence over a covering `tcat:<category>` hide.
                let on_key = crate::effective_tools::on_group_key(group);
                let ask_key = crate::effective_tools::ask_group_key(group);
                for set in &chain {
                    if set.contains(&on_key) {
                        return false;
                    }
                    if set.contains(&ask_key)
                        || builtins::set_hides_tool_by_category(set, name, group)
                    {
                        return true;
                    }
                }
                // 5. High-level category hide `tcat:<effective_category>`.
                if let Some(cat_id) = self.effective_category_of(name) {
                    let tcat = categories::tool_category_key(&cat_id);
                    if chain.iter().any(|set| set.contains(&tcat)) {
                        return true;
                    }
                }
                // 6. Profile loadout baseline.
                loadout.is_some_and(|l| !l.is_everything && l.native_tool_refusal(name).is_some())
            }
            ToolSource::Mcp { server, .. } => {
                // 1. Profile `never:` ALWAYS wins.
                if loadout.is_some_and(|l| {
                    !l.is_everything
                        && (l.never_tools.contains(name)
                            || l.never_all_mcp
                            || l.never_mcp.contains(&server))
                }) {
                    return true;
                }
                // 2. Per-session single-tool override.
                if let Some(on) =
                    crate::effective_tools::single_tool_override_in_chain(&chain, name)
                {
                    return !on;
                }
                // 3. Per-session MCP server / category override.
                let assigned_cat = self
                    .categories
                    .mcp_assignments
                    .get(&server)
                    .map(String::as_str);
                match crate::effective_tools::mcp_override_in_chain(&chain, &server, assigned_cat) {
                    crate::effective_tools::McpOverride::On => return false,
                    crate::effective_tools::McpOverride::Ask
                    | crate::effective_tools::McpOverride::OffByServer
                    | crate::effective_tools::McpOverride::OffByCategory => return true,
                    crate::effective_tools::McpOverride::None => {}
                }
                // 4. Profile loadout baseline.
                loadout.is_some_and(|l| {
                    !l.is_everything && l.mcp_tool_refusal(&server, name).is_some()
                })
            }
            ToolSource::Plugin { name: plugin, .. } => {
                let key = crate::mcp::plugin_server_key(&plugin);
                if loadout.is_some_and(|l| {
                    !l.is_everything
                        && (l.never_tools.contains(name)
                            || l.never_all_mcp
                            || l.never_mcp.contains(&key))
                }) {
                    return true;
                }
                if let Some(on) =
                    crate::effective_tools::single_tool_override_in_chain(&chain, name)
                {
                    return !on;
                }
                match crate::effective_tools::mcp_override_in_chain(&chain, &key, None) {
                    crate::effective_tools::McpOverride::On => return false,
                    crate::effective_tools::McpOverride::Ask
                    | crate::effective_tools::McpOverride::OffByServer
                    | crate::effective_tools::McpOverride::OffByCategory => return true,
                    crate::effective_tools::McpOverride::None => {}
                }
                loadout
                    .is_some_and(|l| !l.is_everything && l.mcp_tool_refusal(&key, name).is_some())
            }
        }
    }

    /// Refusal reason when a tool is hidden specifically due to a session `ask:` override.
    fn session_ask_refusal(&self, session: SessionId, name: &str) -> Option<String> {
        let tool = self.tools.get(name)?;
        let chain = self.hidden_chain(session);
        match tool.source() {
            ToolSource::Native { .. } => {
                let group = builtins::category_of(name);
                let cat_id = categories::default_category_for_group(group);
                if matches!(
                    crate::effective_tools::group_override_in_chain(&chain, group, cat_id),
                    crate::effective_tools::GroupOverride::Ask
                ) {
                    return Some(format!(
                        "{name} belongs to on-request group `{group}`; call load_group(\"{group}\") first"
                    ));
                }
                None
            }
            ToolSource::Mcp { server, .. } => {
                let assigned = self
                    .categories
                    .mcp_assignments
                    .get(&server)
                    .map(String::as_str);
                if matches!(
                    crate::effective_tools::mcp_override_in_chain(&chain, &server, assigned),
                    crate::effective_tools::McpOverride::Ask
                ) {
                    return Some(format!(
                        "{name} belongs to on-request MCP server `mcp:{server}`"
                    ));
                }
                None
            }
            ToolSource::Plugin { name: plugin, .. } => {
                let key = crate::mcp::plugin_server_key(&plugin);
                if matches!(
                    crate::effective_tools::mcp_override_in_chain(&chain, &key, None),
                    crate::effective_tools::McpOverride::Ask
                ) {
                    return Some(format!("{name} belongs to on-request plugin `mcp:{key}`"));
                }
                None
            }
        }
    }

    /// 245: effective frozen loadout for `id`, walking `parents` if the child has none of its own.
    fn effective_loadout(&self, mut id: SessionId) -> Option<&crate::profiles::SessionLoadout> {
        loop {
            if let Some(loadout) = self.loadouts.get(&id) {
                return Some(loadout);
            }
            id = *self.parents.get(&id)?;
        }
    }

    /// 245: if `session`'s profile loadout forbids `name` (either `Off` or unloaded `OnRequest`),
    /// returns the user-facing refusal reason; `None` when allowed.
    fn loadout_blocks_tool(&self, session: SessionId, name: &str) -> Option<String> {
        let loadout = self.effective_loadout(session)?;
        if loadout.is_everything {
            return None;
        }
        let tool = self.tools.get(name)?;
        match tool.source() {
            ToolSource::Native { .. } => loadout.native_tool_refusal(name),
            ToolSource::Mcp { server, .. } => loadout.mcp_tool_refusal(&server, name),
            ToolSource::Plugin { name: plugin, .. } => {
                loadout.mcp_tool_refusal(&crate::mcp::plugin_server_key(&plugin), name)
            }
        }
    }

    /// [`Self::is_hidden`] without the builtin switch: what a [`HarnessInvoke`] honours.
    fn hidden_apart_from_switch(&self, mut id: SessionId, name: &str) -> bool {
        if !self.allowlist_admits(id, name) {
            return true;
        }
        // 232 §6 & §17.1 H3: in a guarded session, ONLY MCP servers explicitly listed
        // by active environments are visible (global MCP instances are hidden). In unguarded
        // sessions, listed MCP servers are unhidden as before.
        if let Some(hidden) = self.env_mcp_visibility(id, name) {
            return hidden;
        }
        if self.mcp_hidden(id, name) {
            return true;
        }
        // The server key, resolved on the first set that names any server.
        let mut server: Option<Option<String>> = None;
        // MCP category key, resolved only when a hide set names a tool category.
        let mut category: Option<Option<String>> = None;
        loop {
            if let Some(h) = self.hidden.get(&id) {
                if h.contains(name) {
                    return true;
                }
                if h.iter().any(|k| k.starts_with(MCP_SERVER_HIDE_PREFIX)) {
                    let key = server.get_or_insert_with(|| {
                        self.tools.get(name).and_then(|t| match t.source() {
                            ToolSource::Mcp { server, .. } => Some(mcp_server_key(&server)),
                            ToolSource::Native { .. } => None,
                            // 216 §8: a plugin's tools sit under the reserved server key
                            // `plugin.<name>` (the MCP loader refuses servers named `plugin.*`).
                            ToolSource::Plugin { name, .. } => {
                                Some(mcp_server_key(&crate::mcp::plugin_server_key(&name)))
                            }
                        })
                    });
                    if key.as_ref().is_some_and(|k| h.contains(k)) {
                        return true;
                    }
                }
                if h.iter().any(|k| k.starts_with(TOOL_CATEGORY_PREFIX)) {
                    let key = category.get_or_insert_with(|| {
                        self.tools.get(name).and_then(|t| match t.source() {
                            ToolSource::Mcp { .. } => self
                                .effective_category_of(name)
                                .map(|id| categories::tool_category_key(&id)),
                            // 216: plugin tools carry no tool category in v1.
                            ToolSource::Native { .. } | ToolSource::Plugin { .. } => None,
                        })
                    });
                    if key.as_ref().is_some_and(|k| h.contains(k)) {
                        return true;
                    }
                }
            }
            match self.parents.get(&id) {
                Some(p) => id = *p,
                None => return false,
            }
        }
    }

    /// 206: `name` is a registered builtin (its source is `Native`).
    fn is_native(&self, name: &str) -> bool {
        self.tools
            .get(name)
            .is_some_and(|t| matches!(t.source(), ToolSource::Native { .. }))
    }

    /// The effective high-level category: native tools default by builtin group and
    /// may be overridden; MCP tools inherit their server's explicit assignment.
    fn effective_category_of(&self, name: &str) -> Option<String> {
        match self.tools.get(name)?.source() {
            ToolSource::Native { .. } => Some(
                self.categories
                    .tool_assignments
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| categories::default_category_for_builtin(name).to_owned()),
            ),
            ToolSource::Mcp { server, .. } => self.categories.mcp_assignments.get(&server).cloned(),
            // 216: plugin tools carry no tool category in v1.
            ToolSource::Plugin { .. } => None,
        }
    }

    /// 206: builtin `name` is off by a builtin switch: its name or category key (or legacy
    /// alias) is in the harness-wide set, or its category key (or legacy alias) is in the hidden
    /// set of `id` or an ancestor (unless explicitly turned back on by `on:cat:<g>` or `on:tool:`).
    /// MCP tools: never.
    fn builtin_switched(&self, mut id: SessionId, name: &str) -> bool {
        let mut group: Option<Option<&'static str>> = None;
        let mut group = || {
            *group.get_or_insert_with(|| self.is_native(name).then(|| builtins::category_of(name)))
        };
        let mut tool_category: Option<Option<String>> = None;
        let mut tool_category = || {
            tool_category
                .get_or_insert_with(|| {
                    self.tools.get(name).and_then(|tool| match tool.source() {
                        ToolSource::Native { .. } => self
                            .effective_category_of(name)
                            .map(|id| categories::tool_category_key(&id)),
                        ToolSource::Mcp { .. } | ToolSource::Plugin { .. } => None,
                    })
                })
                .clone()
        };
        if !self.builtins_disabled.is_empty()
            && let Some(g) = group()
            && builtins::set_hides_tool(&self.builtins_disabled, name, g)
        {
            return true;
        }
        let on_tool = crate::effective_tools::on_tool_key(name);
        let on_group = group().map(crate::effective_tools::on_group_key);
        let ask_group = group().map(crate::effective_tools::ask_group_key);
        loop {
            if let Some(h) = self.hidden.get(&id) {
                if h.contains(&on_tool) {
                    return false;
                }
                if on_group.as_ref().is_some_and(|k| h.contains(k)) {
                    return false;
                }
                if ask_group.as_ref().is_some_and(|k| h.contains(k)) {
                    return true;
                }
                if h.iter().any(|k| k.starts_with(BUILTIN_CATEGORY_PREFIX))
                    && let Some(g) = group()
                    && builtins::set_hides_tool_by_category(h, name, g)
                {
                    return true;
                }
                // Kept in this switch, not `hidden_apart_from_switch`: harness-owned
                // invocations deliberately bypass category hides for native tools.
                if h.iter().any(|k| k.starts_with(TOOL_CATEGORY_PREFIX))
                    && tool_category().is_some_and(|k| h.contains(&k))
                {
                    return true;
                }
            }
            match self.parents.get(&id) {
                Some(p) => id = *p,
                None => return false,
            }
        }
    }

    /// 244: whether builtin group `group_id` is hidden for `session` (harness-wide
    /// `builtins_disabled`, agent `never_groups`, per-session overrides `on:cat:`/`ask:cat:`/
    /// `cat:`/`tcat:`, or profile loadout where the group is `off` or unloaded `on_request`).
    pub(crate) fn is_group_hidden(&self, session: Option<SessionId>, group_id: &str) -> bool {
        if builtins::set_hides_group(&self.builtins_disabled, group_id) {
            return true;
        }
        let Some(sid) = session else {
            return false;
        };
        let loadout = self.effective_loadout(sid);
        if loadout.is_some_and(|l| !l.is_everything && l.never_groups.contains(group_id)) {
            return true;
        }
        let chain = self.hidden_chain(sid);
        let cat_id = categories::default_category_for_group(group_id);
        match crate::effective_tools::group_override_in_chain(&chain, group_id, cat_id) {
            crate::effective_tools::GroupOverride::On => return false,
            crate::effective_tools::GroupOverride::Ask
            | crate::effective_tools::GroupOverride::OffByGroup
            | crate::effective_tools::GroupOverride::OffByCategory => return true,
            crate::effective_tools::GroupOverride::None => {}
        }
        if let Some(loadout) = loadout
            && !loadout.is_everything
            && loadout.effective_group_state(group_id) != crate::profiles::GroupState::Included
        {
            return true;
        }
        false
    }

    /// 206: the hidden sets of `id` and its ancestors, nearest first.
    fn hidden_chain(&self, mut id: SessionId) -> Vec<&HashSet<String>> {
        let mut sets = Vec::new();
        loop {
            sets.extend(self.hidden.get(&id));
            match self.parents.get(&id) {
                Some(p) => id = *p,
                None => return sets,
            }
        }
    }

    /// The refusal when setting `target` to `state` on subagent `session` would give it more
    /// than its parent has right now (the parent's frozen loadout under its own and its
    /// ancestors' per-session overrides); `None` when it stays within, or `session` has no
    /// parent here. A category exceeds when any non-base group in it would.
    fn exceeds_parent(
        &self,
        session: SessionId,
        kind: crate::effective_tools::ToolOverrideKind,
        target: &str,
        state: crate::profiles::GroupState,
        native_by_group: &HashMap<&'static str, Vec<String>>,
    ) -> Option<String> {
        use crate::effective_tools::{McpOverride, ToolOverrideKind, mcp_override_in_chain};
        use crate::profiles::GroupState;
        let parent = *self.parents.get(&session)?;
        let loadout = self.effective_loadout(parent);
        let chain = self.hidden_chain(parent);
        let group_state = |g: &str| {
            let tools = native_by_group.get(g).cloned().unwrap_or_default();
            crate::effective_tools::resolve_group_state(
                g,
                categories::default_category_for_group(g),
                &tools,
                &self.builtins_disabled,
                loadout,
                &chain,
            )
            .effective_state
        };
        let refusal = |what: String, has: GroupState| {
            let has = match has {
                GroupState::Off => "off",
                GroupState::OnRequest => "on request",
                GroupState::Included => "on",
            };
            Some(format!(
                "{what} is {has} for this subagent's parent; a subagent never gets more than its \
                 parent unless the owner allows it (on the parent session, on its agent, or in \
                 Settings › Agent › Profiles)"
            ))
        };
        match kind {
            ToolOverrideKind::Group => {
                let g = target
                    .strip_prefix(BUILTIN_CATEGORY_PREFIX)
                    .unwrap_or(target);
                builtins::category(g)?;
                let has = group_state(g);
                (state > has)
                    .then(|| refusal(format!("group `{g}`"), has))
                    .flatten()
            }
            ToolOverrideKind::Category => {
                let cat = target.strip_prefix(TOOL_CATEGORY_PREFIX).unwrap_or(target);
                CATEGORIES
                    .iter()
                    .filter(|c| categories::default_category_for_group(c.id) == cat)
                    .find_map(|c| {
                        let has = group_state(c.id);
                        (state > has)
                            .then(|| refusal(format!("group `{}` (in `{cat}`)", c.id), has))
                            .flatten()
                    })
            }
            ToolOverrideKind::Mcp => {
                let bare = target
                    .strip_prefix(MCP_SERVER_HIDE_PREFIX)
                    .unwrap_or(target);
                let assigned = self
                    .categories
                    .mcp_assignments
                    .get(bare)
                    .map(String::as_str);
                let has = match mcp_override_in_chain(&chain, bare, assigned) {
                    McpOverride::On => GroupState::Included,
                    McpOverride::Ask => GroupState::OnRequest,
                    McpOverride::OffByServer | McpOverride::OffByCategory => GroupState::Off,
                    McpOverride::None => match loadout {
                        Some(l) if !l.is_mcp_server_callable(bare) => GroupState::Off,
                        _ => GroupState::Included,
                    },
                };
                (state > has)
                    .then(|| refusal(format!("MCP server `{bare}`"), has))
                    .flatten()
            }
        }
    }

    fn category_exists(&self, id: &str) -> bool {
        categories::default_category(id).is_some()
            || self.categories.custom.iter().any(|c| c.id == id)
    }

    /// Native tools and assigned MCP servers grouped by effective category. The
    /// maps are ordered, and native tool vectors are sorted when a DTO is built.
    fn category_members(&self) -> (BTreeMap<String, Vec<String>>, BTreeMap<String, Vec<String>>) {
        let mut native: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (name, tool) in &self.tools {
            if !matches!(tool.source(), ToolSource::Native { .. }) {
                continue;
            }
            if let Some(category) = self.effective_category_of(name) {
                native.entry(category).or_default().push(name.clone());
            }
        }
        let mut mcp: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (server, category) in &self.categories.mcp_assignments {
            mcp.entry(category.clone())
                .or_default()
                .push(server.clone());
        }
        (native, mcp)
    }

    fn category_info(
        &self,
        definition: (&str, &str, &str),
        custom: bool,
        hidden_chain: &[&HashSet<String>],
        native_members: &mut BTreeMap<String, Vec<String>>,
        mcp_members: &mut BTreeMap<String, Vec<String>>,
    ) -> ToolCategoryInfo {
        let (id, label, description) = definition;
        let mut builtin_tools = native_members.remove(id).unwrap_or_default();
        builtin_tools.sort();
        let key = categories::tool_category_key(id);
        ToolCategoryInfo {
            id: id.to_owned(),
            label: label.to_owned(),
            description: description.to_owned(),
            custom,
            default_enabled: !self.categories.default_disabled.iter().any(|d| d == id),
            hidden: hidden_chain.iter().any(|set| set.contains(&key)),
            builtin_count: builtin_tools.len() as u32,
            builtin_tools,
            mcp_servers: mcp_members.remove(id).unwrap_or_default(),
        }
    }

    /// Serialize as JSON flow syntax (also YAML) and persist before memory changes.
    fn persist_categories<T: Serialize + ?Sized>(
        &self,
        field: &str,
        value: &T,
    ) -> Result<(), String> {
        let value = serde_json::to_string(value)
            .map_err(|e| format!("could not serialize tools.categories.{field}: {e}"))?;
        runtime::write_nested_config_value(&self.config_path, "tools", "categories", field, &value)
            .map_err(|e| format!("{} could not be written: {e}", self.config_path.display()))
    }

    /// 219 §2.2: the entries that name `name` (or its MCP server's [`mcp_server_key`]) in the
    /// harness-wide always-ask set or the set of `session` or an ancestor (the walk of
    /// [`Self::hidden_chain`]). While any entry applies, the [`MCP_ADMIN_TOOLS`] are always
    /// ask too (§2.4), so re-registering a server cannot shed its marks.
    fn always_ask_match(&self, session: Option<SessionId>, name: &str) -> Option<AlwaysAskWhy> {
        let sets = self.always_ask_sets(session);
        if sets.iter().all(|s| s.is_empty()) {
            return None;
        }
        let server = self.tools.get(name).and_then(|t| match t.source() {
            ToolSource::Mcp { server, .. } => Some(mcp_server_key(&server)),
            // 216: a plugin's tools sit under its `plugin.<name>` server key.
            ToolSource::Plugin { name, .. } => {
                Some(mcp_server_key(&crate::mcp::plugin_server_key(&name)))
            }
            ToolSource::Native { .. } => None,
        });
        entries_why(&sets, std::iter::once(name.to_owned()).chain(server)).or_else(|| {
            MCP_ADMIN_TOOLS
                .contains(&name)
                .then_some(AlwaysAskWhy::McpAdmin)
        })
    }

    /// The harness-wide always-ask set, then `session`'s and each ancestor's.
    fn always_ask_sets(&self, session: Option<SessionId>) -> Vec<&HashSet<String>> {
        let mut sets: Vec<&HashSet<String>> = vec![&self.always_ask];
        let mut cur = session;
        while let Some(id) = cur {
            sets.extend(self.always_ask_session.get(&id));
            cur = self.parents.get(&id).copied();
        }
        sets
    }

    /// Walk `parents` to the root session of `id`'s tree.
    fn root_session_of(&self, mut id: SessionId) -> SessionId {
        let mut steps = 0;
        while let Some(&p) = self.parents.get(&id) {
            if p == id || steps >= 64 {
                break;
            }
            id = p;
            steps += 1;
        }
        id
    }

    /// Secret reads for a call (sync, no I/O): local/external placeholders when `tool` consumes
    /// secrets, plus bare refs for `secret_*` tools.
    fn secret_reads_for(
        &self,
        tool: &DynTool,
        name: &str,
        args: &serde_json::Value,
    ) -> Vec<crate::secrets::SecretReadRef> {
        let consumes = tool.consumes_secrets();
        if !consumes && !name.starts_with("secret_") {
            return Vec::new();
        }
        crate::secrets::secret_reads(name, args, consumes)
    }

    /// True iff `secret_reads` is non-empty and EVERY `r.id` is present in
    /// `session_secret_allow` for `session` or any ancestor via `parents`.
    fn secrets_remembered(
        &self,
        session: Option<SessionId>,
        secret_reads: &[crate::secrets::SecretReadRef],
    ) -> bool {
        if secret_reads.is_empty() || self.session_secret_allow.is_empty() {
            return false;
        }
        let Some(start) = session else {
            return false;
        };
        let mut sets: Vec<&HashSet<String>> = Vec::new();
        let mut cur = Some(start);
        let mut steps = 0;
        while let Some(id) = cur {
            if let Some(s) = self.session_secret_allow.get(&id) {
                sets.push(s);
            }
            cur = self.parents.get(&id).copied().filter(|&p| p != id);
            steps += 1;
            if steps >= 64 {
                break;
            }
        }
        if sets.is_empty() {
            return false;
        }
        secret_reads
            .iter()
            .all(|r| sets.iter().any(|s| s.contains(&r.id)))
    }

    /// 221 D10: the `secret:<backend>/<conn>:<dir>` entries (harness-wide, session or ancestor
    /// set) of the external connections the call touches. Only a tool that consumes its
    /// placeholders reads through them; the `secret_*` tools name connections in their own
    /// args, which the hook reads by tool name. Folded in by [`Self::forced`].
    fn external_always(
        &self,
        session: Option<SessionId>,
        tool: &DynTool,
        name: &str,
        args: &serde_json::Value,
        secret_reads: &[crate::secrets::SecretReadRef],
    ) -> Option<AlwaysAskWhy> {
        if !tool.consumes_secrets() && !name.starts_with("secret_") {
            return None;
        }
        let access = crate::secrets::external_access(name, args);
        if access.is_empty() {
            return None;
        }
        let remembered = self.secrets_remembered(session, secret_reads);
        entries_why(
            &self.always_ask_sets(session),
            access
                .iter()
                .filter(|a| {
                    !(remembered
                        && a.dir == crate::secrets::Direction::Read
                        && secret_reads
                            .iter()
                            .any(|r| secret_read_matches_external(r, a)))
                })
                .map(crate::secrets::ExternalAccess::always_ask_key),
        )
    }

    /// What the call's args alone make always ask, for [`Self::always`] at the gate sites: a
    /// write to a protected config file ([`Self::protected_write`]), else the marked external
    /// connections it touches ([`Self::external_always`]).
    fn forced(
        &self,
        session: SessionId,
        tool: &DynTool,
        name: &str,
        risk: Risk,
        args: &serde_json::Value,
        secret_reads: &[crate::secrets::SecretReadRef],
    ) -> Option<AlwaysAskWhy> {
        if self.protected_write(session, name, risk, args) {
            return Some(AlwaysAskWhy::ConfigWrite);
        }
        self.external_always(Some(session), tool, name, args, secret_reads)
    }

    /// [`GetAlwaysAsk`]'s answer.
    fn always_ask_state(&self, session: Option<SessionId>) -> AlwaysAskState {
        let Some(id) = session else {
            return AlwaysAskState {
                global: sorted(&self.always_ask),
                ..AlwaysAskState::default()
            };
        };
        let own = self.always_ask_session.get(&id);
        let mut inherited = HashSet::new();
        let mut cur = self.parents.get(&id).copied();
        while let Some(p) = cur {
            if let Some(set) = self.always_ask_session.get(&p) {
                inherited.extend(
                    set.iter()
                        .filter(|n| !own.is_some_and(|o| o.contains(*n)))
                        .cloned(),
                );
            }
            cur = self.parents.get(&p).copied();
        }
        AlwaysAskState {
            global: sorted(&self.always_ask),
            session: own.map(sorted).unwrap_or_default(),
            inherited: sorted(&inherited),
        }
    }

    /// 219 §2.4: a built-in tool call that writes `<data_dir>/config.yaml` or
    /// `<data_dir>/mcp/config.yaml` is always ask. The written paths are read from the
    /// argument names the file tools use (`path`; `before`/`after`/`at` refs, cut at `#`;
    /// `move_text`'s `src`, which it deletes from), resolved like the tools do (relative to
    /// the seated cwd; `~` too, though the tools do not expand it) and compared after
    /// canonicalising what exists. Only `Native` tools at `Mutating` or above count: MCP
    /// servers' paths are their own business, and a read-only tool writes nothing.
    ///
    /// The native tools that write a caller-chosen path (audited for 219 m5) and the names
    /// that carry it: `write_file`, `edit`, `indent` (`path`); `move_text` (`before`/`after`/
    /// `at`, `src`); `copy_text` (`before`/`after`/`at`); `doc_export` (`dest`). Every other
    /// native writer takes only a name inside a fixed directory. A new path-writing tool must
    /// use one of these names or extend the lists.
    /// Collect raw target paths from a native mutating tool's arguments.
    fn native_write_paths<'a>(
        &self,
        name: &str,
        risk: Risk,
        args: &'a serde_json::Value,
    ) -> Option<Vec<&'a str>> {
        const PLAIN: &[&str] = &["path", "dest", "destination", "to", "file", "out", "output"];
        const REFS: &[&str] = &["before", "after", "at"];
        if risk < Risk::Mutating || !self.is_native(name) {
            return None;
        }
        let obj = args.as_object()?;
        let plain = PLAIN.iter().filter_map(|k| obj.get(*k)?.as_str());
        let refs = REFS
            .iter()
            .chain((name == "move_text").then_some(&"src"))
            .filter_map(|k| obj.get(*k)?.as_str())
            .map(|r| r.split_once('#').map_or(r, |(p, _)| p));
        Some(
            plain
                .chain(refs)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect(),
        )
    }

    fn resolve_write_arg(session: SessionId, raw: &str) -> PathBuf {
        let expanded = match raw.strip_prefix("~") {
            Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
                match std::env::home_dir() {
                    Some(home) => home.join(rest.trim_start_matches(['/', '\\'])),
                    None => PathBuf::from(raw),
                }
            }
            _ => PathBuf::from(raw),
        };
        crate::seat::resolve(session, &expanded)
    }

    fn data_dirs_for_guard(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(d) = self
            .config_path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
        {
            if let Some(r) = crate::seat::real(d) {
                dirs.push(r);
            } else {
                dirs.push(d.to_path_buf());
            }
        }
        if let Some(d) = crate::seat::engine_data_dir() {
            let cand = crate::seat::real(&d).unwrap_or(d);
            if !dirs.contains(&cand) {
                dirs.push(cand);
            }
        }
        dirs
    }

    /// 229 B2: hard-refuse any native mutating tool writing under `<data_dir>/decks`
    /// (which holds `decks.sqlite` and `.monty` heap dumps), and fail closed when a
    /// path cannot be safely resolved.
    /// 244: when the `setup` tool group is off for `session`, also hard-refuse writes
    /// under `<data_dir>/{config.yaml,mcp/,skills/,agents/,schedules/,prompts/,environments/}`
    /// via file-write tools, `shell`, and `start`.
    fn internal_state_write(
        &self,
        session: SessionId,
        name: &str,
        risk: Risk,
        args: &serde_json::Value,
    ) -> Option<String> {
        if self.is_group_hidden(Some(session), "setup") {
            let dirs = self.data_dirs_for_guard();
            if let Err(why) = crate::guard_gate::check_setup_data_dir_write(
                session,
                name,
                risk,
                self.is_native(name),
                args,
                &dirs,
            ) {
                return Some(why);
            }
        }
        let paths = self.native_write_paths(name, risk, args)?;
        if paths.is_empty() {
            return None;
        }
        let dirs = self.data_dirs_for_guard();
        if dirs.is_empty() {
            return None;
        }
        for raw in paths {
            let path = Self::resolve_write_arg(session, raw);
            let Some(real) = crate::seat::real(&path) else {
                return Some(format!(
                    "{name}: cannot safely resolve path `{raw}` against protected engine state"
                ));
            };
            if crate::seat::is_deck_state(&dirs, &real) {
                return Some(format!("{name}: {raw}: {}", crate::seat::DECK_STATE));
            }
        }
        None
    }

    fn protected_write(
        &self,
        session: SessionId,
        name: &str,
        risk: Risk,
        args: &serde_json::Value,
    ) -> bool {
        let Some(paths) = self.native_write_paths(name, risk, args) else {
            return false;
        };
        if paths.is_empty() {
            return false;
        }
        let Some(data_dir) = self
            .config_path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
        else {
            return false;
        };
        let protected = [
            self.config_path.clone(),
            data_dir.join("mcp").join("config.yaml"),
        ];
        let protected_real: Vec<Option<PathBuf>> =
            protected.iter().map(|p| crate::seat::real(p)).collect();
        let data_dirs = self.data_dirs_for_guard();
        let hits = |raw: &str| {
            let path = Self::resolve_write_arg(session, raw);
            let Some(real) = crate::seat::real(&path) else {
                // Fail closed when a path cannot be resolved cleanly (e.g. root escape).
                return true;
            };
            if crate::seat::is_deck_state(&data_dirs, &real) {
                return true;
            }
            protected.iter().zip(&protected_real).any(|(p, pr)| {
                let same = |a: &std::path::Path, b: &std::path::Path| {
                    a == b
                        || (cfg!(any(target_os = "macos", windows))
                            && a.as_os_str()
                                .to_string_lossy()
                                .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy()))
                };
                same(&path, p)
                    || match pr {
                        Some(b) => same(&real, b),
                        None => same(&real, p),
                    }
            })
        };
        paths.into_iter().any(hits)
    }

    /// 206: a name [`SetBuiltinsDisabled`] accepts: a registered builtin or the key of
    /// a known category (or legacy category alias, design 244).
    fn is_builtin_name(&self, name: &str) -> bool {
        match name.strip_prefix(BUILTIN_CATEGORY_PREFIX) {
            Some(id) => builtins::is_known_category_or_alias(id),
            None => self.is_native(name),
        }
    }

    /// 183 Z3-R2: every allowlist on the session or an ancestor lists `name`, and so does a
    /// contact turn's allowlist on the session itself (Z3-R3: not on the chat's existing
    /// subagents, which keep the owner's tools). None applies: admitted. 191 (D5): every
    /// allowlist is empty (see [`SetAllowOnly`]), so under one nothing is admitted.
    fn allowlist_admits(&self, id: SessionId, name: &str) -> bool {
        let admits = |allowed: &HashSet<String>| allowed.contains(name);
        if self.turn_allow_only.get(&id).is_some_and(|a| !admits(a)) {
            return false;
        }
        let denied = |rule: &String| match rule.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => rule == name,
        };
        if self
            .turn_deny
            .get(&id)
            .is_some_and(|d| d.iter().any(denied))
        {
            return false;
        }
        let mut cur = id;
        loop {
            if self.allow_only.get(&cur).is_some_and(|a| !admits(a)) {
                return false;
            }
            if self.deny.get(&cur).is_some_and(|d| d.iter().any(denied)) {
                return false;
            }
            match self.parents.get(&cur) {
                Some(p) => cur = *p,
                None => return true,
            }
        }
    }

    /// 183 Z3-R2: the session is a contact session: it, or an ancestor, is an inbox, or a
    /// contact's turn runs in the session itself.
    fn contact_scoped(&self, id: SessionId) -> bool {
        if self.turn_allow_only.contains_key(&id) {
            return true;
        }
        let mut cur = id;
        loop {
            if self.allow_only.contains_key(&cur) {
                return true;
            }
            match self.parents.get(&cur) {
                Some(p) => cur = *p,
                None => return false,
            }
        }
    }

    /// 16 §5 (2026-11-11): a call of `id` may reach the local network unless `id` is in a
    /// restricted (capped) contact state ([`Self::contact_scoped`]: the public web only) or a
    /// plugin ran it without the grant ([`SetNoLan`]). A full-share contact turn or full inbox
    /// runs with the agent's own tools and ceiling (190), so the LAN follows the setting there
    /// like in the owner's own turns (Sky, 2026-11-11 20:28).
    fn lan_allowed(&self, id: SessionId) -> bool {
        !self.contact_scoped(id) && !self.no_lan.contains(&id)
    }

    /// 232 §6 & §17.1 H3: environment-driven MCP visibility override for `name` on `id`.
    /// - `Some(false)`: explicitly visible (unhidden by an active environment).
    /// - `Some(true)`: hidden because `id` is guarded and active environments do not list this MCP server.
    /// - `None`: no environment override (not an MCP tool, or unguarded session without this server listed).
    fn env_mcp_visibility(&self, id: SessionId, name: &str) -> Option<bool> {
        let tool = self.tools.get(name)?;
        let ToolSource::Mcp { server, .. } = tool.source() else {
            return None;
        };
        if crate::spawn_wrap::session_is_guarded(id) {
            return Some(!crate::spawn_wrap::session_unhides_mcp_server(id, &server));
        }
        crate::spawn_wrap::session_unhides_mcp_server(id, &server).then_some(false)
    }

    /// 67 §6.3: an MCP tool outside the allowlist of the agent `id` works for.
    /// The source resolves descendants itself (it learns of every child), so
    /// one question per session suffices. The registered name is the server's
    /// tool name, or `<server>__<name>` after a clash (`mcp.rs`).
    fn mcp_hidden(&self, id: SessionId, name: &str) -> bool {
        let Some(access) = &self.mcp_access else {
            return false;
        };
        let Some(tool) = self.tools.get(name) else {
            return false;
        };
        let ToolSource::Mcp { server, .. } = tool.source() else {
            return false;
        };
        let remote = mcp_remote(name, &server);
        !access.allows(id, &server, remote)
    }

    /// The tightest cap on `id`: its own or an ancestor's [`SetCap`], and a contact turn's
    /// [`SetTurnCap`] on `id` itself (183 Z3-R3: not on the chat's running subagents, which
    /// the owner started and which keep the owner's tools).
    fn cap_for(&self, id: SessionId) -> Option<Risk> {
        let mut cap = self.turn_cap.get(&id).copied();
        let mut cur = id;
        loop {
            if let Some(c) = self.cap.get(&cur) {
                cap = Some(cap.map_or(*c, |k| k.min(*c)));
            }
            if self.cap_roots.contains(&cur) {
                return cap;
            }
            match self.parents.get(&cur) {
                Some(p) => cur = *p,
                None => return cap,
            }
        }
    }

    /// The cap that puts `name` at `risk` out of the session's reach, if any:
    /// `risk` above [`Self::cap_for`] and the tool not in [`CAP_EXEMPT`] — which never
    /// applies in a contact session (183 Z3-R2: a contact's cap has no relay exemption).
    fn capped(&self, id: SessionId, name: &str, risk: Risk) -> Option<Risk> {
        self.cap_for(id)
            .filter(|cap| risk > *cap && (!CAP_EXEMPT.contains(&name) || self.contact_scoped(id)))
    }

    /// The session's [`InstallResources`], else the nearest ancestor's, else durable.
    fn resources_for(&self, mut id: SessionId) -> Arc<SessionResources> {
        loop {
            if let Some(r) = self.resources.get(&id) {
                return r.clone();
            }
            match self.parents.get(&id) {
                Some(p) => id = *p,
                None => return self.durable.clone(),
            }
        }
    }

    /// Communication admission for `name` (50 §2.2): `Ok(None)` for a tool
    /// the seam does not govern, `Ok(Some(_))` for a gated tool the installed
    /// source enables for `session`, `Err` otherwise (including "nothing
    /// installed"). Consulted, never computed, here: enablement, ancestry
    /// and scope are `agent`'s.
    fn admit(
        &self,
        session: SessionId,
        name: &str,
    ) -> Result<Option<Admitted>, communication::Disabled> {
        if !communication::gated(name) {
            return Ok(None);
        }
        Admitted::check(self.communication.as_ref(), session).map(Some)
    }

    /// `name` is visible to `session` as far as communication goes: ungated,
    /// or gated and currently enabled.
    fn communicable(&self, session: SessionId, name: &str) -> bool {
        self.admit(session, name).is_ok()
    }

    /// The tool under `name` as `session` sees it: `None` if unregistered or
    /// hidden for the session or an ancestor. `harness` (a [`HarnessInvoke`]):
    /// the builtin switch does not apply.
    fn visible(&self, session: SessionId, name: &str, harness: bool) -> Option<DynTool> {
        let hidden = || {
            if harness {
                self.hidden_apart_from_switch(session, name)
            } else {
                self.is_hidden(session, name)
            }
        };
        self.tools
            .get(name)
            .filter(|t| t.model_visible() && !hidden())
            .cloned()
    }

    /// The one permission decision (12 §5), before anyone is asked: `Deny`
    /// for a tool above the session's cap ([`SetCap`]), else `tools.policy`
    /// for the risk (for a tool whose card is the approval,
    /// [`crate::ErasedTool::approved_by_card`], the policy of `ReadOnly`: 209 §9),
    /// at least `Ask` when the args carry a secret placeholder
    /// (37 §0.4), then `Ask` → `Allow` unless prompts are on for the session:
    /// its nearest pin ([`SetApprovals`], 183 §4.5), else `tools.approvals`.
    /// `Deny` is never rewritten. A [`crate::Tool::HUMAN_ONLY`] tool (210 §7.2) is `Deny` in a
    /// contact turn or a session bound to a non-owner chat thread, else at least `Ask`, and
    /// neither the session pin nor `tools.approvals: false` rewrites that `Ask`. 219 §2.2: so
    /// is an always-ask call ([`Self::always`]; `forced` is [`Self::forced`] of the call's
    /// args). Nothing else asks with approvals off: a session with no pin inherits
    /// `tools.approvals`.
    #[allow(clippy::too_many_arguments)]
    fn effective(
        &self,
        session: Option<SessionId>,
        name: &str,
        risk: Risk,
        mentions: bool,
        secret_reads: &[crate::secrets::SecretReadRef],
        forced: Option<&AlwaysAskWhy>,
        args: Option<&serde_json::Value>,
    ) -> PolicyAction {
        if session.is_some_and(|s| session_env_paused(s).is_some()) {
            return PolicyAction::Deny;
        }
        if session.is_some_and(|s| self.capped(s, name, risk).is_some()) {
            return PolicyAction::Deny;
        }
        if session.is_some_and(|s| self.env_read_only(s, name, risk, args).is_some()) {
            return PolicyAction::Deny;
        }
        let tool = self.tools.get(name);
        let human_only = self.human_only(session, name, args);
        let always = self
            .always_with_args(session, name, risk, forced, args)
            .is_some();
        if (human_only || always) && session.is_some_and(|s| self.owner_absent(s)) {
            return PolicyAction::Deny;
        }
        let by_card = tool.is_some_and(|t| t.approved_by_card());
        let remembered = self.secrets_remembered(session, secret_reads);
        // `secret_show` is a secret read elevated to `Mutating` via `CREDENTIALED` so caps and
        // unreadable-always-ask apply; once the owner remembers its exact secret(s) for the
        // session, waive only that `secret_show` read policy (never caps, `always_ask`,
        // `human_only`, or any other Mutating/Destructive/credentialed tool).
        let secret_show_waived = name == "secret_show" && remembered;
        let mut action = self.policy.action(if by_card || secret_show_waived {
            Risk::ReadOnly
        } else {
            risk
        });
        let secret_read_ask = (mentions || !secret_reads.is_empty()) && !remembered;
        if secret_read_ask {
            action = action.max(PolicyAction::Ask);
        }
        if human_only || always {
            return action.max(PolicyAction::Ask);
        }
        // 232 §17.4 L6: an active per-session/per-env allow pattern waives the Ask prompt
        // for matching non-destructive shell/start commands (never Destructive, human_only,
        // always_ask, or secret reads).
        if action == PolicyAction::Ask
            && !secret_read_ask
            && self.env_allow_waived(session, name, risk, args)
        {
            return PolicyAction::Allow;
        }
        if action == PolicyAction::Ask
            && !session
                .and_then(|s| self.pinned(s))
                .unwrap_or(self.approvals)
        {
            action = PolicyAction::Allow;
        }
        action
    }

    /// 219 §2.2: why the call is always ask, if it is: the args force it (`forced`, from
    /// [`Self::forced`]), the tool is marked ([`Self::always_ask_match`]), or it is `Mutating`
    /// or above in a session whose (or whose ancestor's) stored entries could not be read
    /// ([`AlwaysAskUnreadable`]).
    #[cfg(test)]
    fn always(
        &self,
        session: Option<SessionId>,
        name: &str,
        risk: Risk,
        forced: Option<&AlwaysAskWhy>,
    ) -> Option<AlwaysAskWhy> {
        self.always_with_args(session, name, risk, forced, None)
    }

    fn always_with_args(
        &self,
        session: Option<SessionId>,
        name: &str,
        risk: Risk,
        forced: Option<&AlwaysAskWhy>,
        args: Option<&serde_json::Value>,
    ) -> Option<AlwaysAskWhy> {
        forced
            .cloned()
            .or_else(|| self.always_ask_match(session, name))
            .or_else(|| self.env_always(session, name, risk, args))
            .or_else(|| {
                (risk >= Risk::Mutating && session.is_some_and(|s| self.always_ask_unknown(s)))
                    .then_some(AlwaysAskWhy::Unreadable)
            })
    }

    /// 232 (owner decision 2026-12-04): active environments USED by this specific tool call.
    fn call_used_envs(
        &self,
        session: SessionId,
        name: &str,
        args: Option<&serde_json::Value>,
    ) -> Vec<crate::spawn_wrap::PerEnvOverlay> {
        let Some(overlay) = crate::spawn_wrap::cached_session_overlay(session) else {
            return Vec::new();
        };
        let mcp_server = self.tools.get(name).and_then(|t| match t.source() {
            ToolSource::Mcp { server, .. } => Some(server),
            _ => None,
        });
        crate::guard_gate::attribute_call_envs(session, name, mcp_server.as_deref(), args, &overlay)
    }

    /// 232 §6 (owner decision 2026-12-04): any active environment USED by this call with
    /// `policy.rules == read_only` denies `Mutating` and `Destructive` calls.
    fn env_read_only(
        &self,
        session: SessionId,
        name: &str,
        risk: Risk,
        args: Option<&serde_json::Value>,
    ) -> Option<String> {
        if risk < Risk::Mutating {
            return None;
        }
        self.call_used_envs(session, name, args)
            .into_iter()
            .find(|e| e.rules == "read_only")
            .map(|e| e.name)
    }

    /// 232 §17.4 L6 / §23.2 (owner decision 2026-12-04): true if a `shell`/`start`/`start_job`
    /// command uses at least one `ask_all`/`ask_writes` environment AND every used environment
    /// requiring an ask is waived by a live allow pattern for `(session, env)` (provided the
    /// command has no destructive verb from the L6 deny list).
    fn env_allow_waived(
        &self,
        session: Option<SessionId>,
        name: &str,
        risk: Risk,
        args: Option<&serde_json::Value>,
    ) -> bool {
        if !is_shell_allow_tool(name) && risk >= Risk::Destructive {
            return false;
        }
        let Some(session) = session else {
            return false;
        };
        let Some(cmd) = extract_shell_command_arg(name, args) else {
            return false;
        };
        let used = self.call_used_envs(session, name, args);
        let asking: Vec<&crate::spawn_wrap::PerEnvOverlay> = used
            .iter()
            .filter(|e| match e.rules.as_str() {
                "ask_all" => !LOOP_LOCAL_TOOLS.contains(&name),
                "ask_writes" => risk >= Risk::Mutating,
                _ => false,
            })
            .collect();
        if asking.is_empty() {
            return false;
        }
        let cwd = extract_shell_cwd_arg(args).or_else(|| crate::seat::seat_of(session).cwd);
        asking
            .iter()
            .all(|e| env_allow_pattern_matches_in_cwd(session, &e.name, cmd, cwd.as_deref()))
    }

    /// 232 §6 & §17.4 L6 (owner decision 2026-12-04): among the active environments USED by this
    /// call, the strictest `ask_all` (non-loop-local tools) or `ask_writes` (`risk >= Mutating`)
    /// forces human approval via 219's choke point, unless waived by matching non-destructive L6
    /// allow patterns for every asking env. Carries all used env names in `envs`.
    fn env_always(
        &self,
        session: Option<SessionId>,
        name: &str,
        risk: Risk,
        args: Option<&serde_json::Value>,
    ) -> Option<AlwaysAskWhy> {
        let session = session?;
        if LOOP_LOCAL_TOOLS.contains(&name) {
            return None;
        }
        let used = self.call_used_envs(session, name, args);
        if used.is_empty() {
            return None;
        }
        let cmd = extract_shell_command_arg(name, args);
        let cwd = cmd.and_then(|_| {
            extract_shell_cwd_arg(args).or_else(|| crate::seat::seat_of(session).cwd)
        });
        let can_waive = is_shell_allow_tool(name) || risk < Risk::Destructive;

        let mut strictest_rank: u8 = 0;
        let mut strictest_name: Option<String> = None;
        for env in &used {
            let rank = match env.rules.as_str() {
                "ask_all" => 2,
                "ask_writes" if risk >= Risk::Mutating => 1,
                _ => 0,
            };
            if rank == 0 {
                continue;
            }
            if can_waive
                && let Some(c) = cmd
                && env_allow_pattern_matches_in_cwd(session, &env.name, c, cwd.as_deref())
            {
                continue;
            }
            if rank > strictest_rank {
                strictest_rank = rank;
                strictest_name = Some(env.name.clone());
            }
        }
        let primary = strictest_name?;
        let envs: Vec<String> = used.into_iter().map(|e| e.name).collect();
        Some(AlwaysAskWhy::Environment {
            name: primary,
            envs,
        })
    }

    /// `id` or an ancestor is in [`Self::always_ask_unreadable`].
    fn always_ask_unknown(&self, mut id: SessionId) -> bool {
        if self.always_ask_unreadable.is_empty() {
            return false;
        }
        loop {
            if self.always_ask_unreadable.contains(&id) {
                return true;
            }
            match self.parents.get(&id) {
                Some(p) => id = *p,
                None => return false,
            }
        }
    }

    /// 210 §7.2: the owner is not the one in this session: a contact turn or inbox
    /// ([`Self::contact_scoped`]), or a session (or an ancestor) bound to a non-owner chat
    /// thread ([`SetNonOwnerThread`]).
    fn owner_absent(&self, id: SessionId) -> bool {
        if self.contact_scoped(id) {
            return true;
        }
        let mut cur = id;
        loop {
            if self.non_owner_thread.contains(&cur) {
                return true;
            }
            match self.parents.get(&cur) {
                Some(p) => cur = *p,
                None => return false,
            }
        }
    }

    /// Whether `name` is a registered [`crate::Tool::HUMAN_ONLY`] tool, for this call's `args`
    /// and `session` when there is one ([`crate::ErasedTool::human_only_for_session`]).
    fn human_only(
        &self,
        session: Option<SessionId>,
        name: &str,
        args: Option<&serde_json::Value>,
    ) -> bool {
        self.tools.get(name).is_some_and(|t| match args {
            Some(a) => t.human_only_for_session(session, a),
            None => t.human_only(),
        })
    }

    /// Why a `Deny` from [`Self::effective`] happened, for the model: the cap
    /// names its ceiling so the subagent knows the refusal is not the policy's.
    fn denied(
        &self,
        session: SessionId,
        name: &str,
        risk: Risk,
        forced: Option<&AlwaysAskWhy>,
        args: &serde_json::Value,
    ) -> String {
        if let Some(reason_or_env) = session_env_paused(session) {
            if reason_or_env.starts_with("session paused:")
                || reason_or_env.starts_with("environment ")
                || reason_or_env.contains(" — ")
            {
                return reason_or_env;
            }
            return format!(
                "environment {reason_or_env} is archived — re-activate it or pick another"
            );
        }
        match self.capped(session, name, risk) {
            Some(cap) => format!("denied: subagent is capped at {cap}"),
            None if self.env_read_only(session, name, risk, Some(args)).is_some() => {
                let env_name = self
                    .env_read_only(session, name, risk, Some(args))
                    .unwrap_or_default();
                format!("environment {env_name} is read-only")
            }
            None if self.human_only(Some(session), name, Some(args))
                && self.owner_absent(session) =>
            {
                "denied: only the owner can approve this, and this conversation is not the owner's (a contact's turn or a non-owner chat thread)".to_owned()
            }
            None if self.always_with_args(Some(session), name, risk, forced, Some(args)).is_some()
                && self.owner_absent(session) =>
            {
                format!(
                    "always ask: {name} needs the owner's approval and the owner is not in this conversation"
                )
            }
            None => "denied by policy".to_owned(),
        }
    }

    /// [`Self::effective`] for a call theuth runs or vouches for, shared by
    /// [`Invoke`] and [`ExternalApproval`]: `Ok(None)` run now,
    /// `Ok(Some(approval))` ask the human first, `Err(why)` refuse.
    #[allow(clippy::too_many_arguments)]
    fn gate(
        &mut self,
        session: SessionId,
        name: &str,
        risk: Risk,
        mentions: bool,
        secret_reads: &[crate::secrets::SecretReadRef],
        forced: Option<&AlwaysAskWhy>,
        args: &serde_json::Value,
    ) -> Result<Option<ActorRef<Approval>>, String> {
        match self.effective(
            Some(session),
            name,
            risk,
            mentions,
            secret_reads,
            forced,
            Some(args),
        ) {
            PolicyAction::Allow => Ok(None),
            PolicyAction::Deny => Err(self.denied(session, name, risk, forced, args)),
            PolicyAction::Ask => self.approval_actor().map(Some),
        }
    }

    /// The approval actor, looked up at first need.
    fn approval_actor(&mut self) -> Result<ActorRef<Approval>, String> {
        if self.approval.is_none() {
            self.approval = ActorRef::<Approval>::lookup(APPROVAL_ACTOR).ok().flatten();
        }
        self.approval
            .clone()
            .ok_or_else(|| "approval required but no approval actor is running".to_owned())
    }

    /// The jobs actor: direct handle when wired, else looked up under [`JOBS_ACTOR`].
    fn jobs_actor(&self) -> Option<ActorRef<Jobs>> {
        self.jobs
            .clone()
            .or_else(|| ActorRef::<Jobs>::lookup(JOBS_ACTOR).ok().flatten())
    }

    /// Spec, origin, identity and effective action of one tool; `risk` is
    /// the call's risk when args were given ([`call_risk`]), else the spec's;
    /// `forced` is [`Self::forced`] of those args.
    #[allow(clippy::too_many_arguments)]
    fn inspect(
        &self,
        tool: &DynTool,
        session: Option<SessionId>,
        mentions: bool,
        secret_reads: &[crate::secrets::SecretReadRef],
        risk: Option<Risk>,
        forced: Option<&AlwaysAskWhy>,
        args: Option<&serde_json::Value>,
    ) -> ToolInspection {
        let mut spec = tool.spec();
        if let Some(risk) = risk {
            spec.risk = risk;
        }
        ToolInspection {
            action: self.effective(
                session,
                &spec.name,
                spec.risk,
                mentions,
                secret_reads,
                forced,
                args,
            ),
            identity: identity(tool, &spec),
            source: tool.source(),
            spec,
        }
    }

    /// Everything an app call must pass before it is dispatched like any
    /// other (46 §6.3): visibility, communication availability (50 §0.5),
    /// the bound identity, the current schema, that the activation is for
    /// *this* call, then policy. `Err` is the reply for a call that never ran.
    /// The last element is the approval card when the press is not the approval
    /// (219 §2.2: an always-ask call raises a real card).
    #[allow(clippy::type_complexity)]
    fn admit_app(
        &mut self,
        call: &ToolCall,
        activation: Option<&UserActivation>,
        expected_identity: &str,
    ) -> Result<(DynTool, ToolSpec, Option<Admitted>, Option<Card>), Refused> {
        use Refused::Unavailable;
        let name = &call.name;
        let tool = self
            .visible(call.session, name, false)
            .ok_or_else(|| Unavailable(format!("unknown tool: {name}")))?;
        // Availability before permission: a gated tool that is off does not
        // exist for this session, so no activation is ever asked for.
        let admitted = self
            .admit(call.session, name)
            .map_err(|why| Unavailable(format!("{name}: {}: {why}", communication::DISABLED)))?;
        let mut spec = tool.spec();
        if identity(&tool, &spec) != expected_identity {
            return Err(Unavailable(format!(
                "{name}: tool identity changed since the app was published; republish to rebind"
            )));
        }
        let compiled = self
            .validators
            .entry(name.clone())
            .or_insert_with(|| schema::compile(&spec.schema));
        if let Err(e) = schema::check(compiled, &call.args) {
            return Err(Unavailable(format!("{name}: invalid arguments: {e}")));
        }
        if let Some(a) = activation
            && a.request_id != call.id
        {
            return Err(Unavailable(format!(
                "{name}: activation {} covers request {}, not {}",
                a.action_id, a.request_id, call.id
            )));
        }
        let mentions = mentions(&tool, &call.args);
        let secret_reads = self.secret_reads_for(&tool, name, &call.args);
        // The identity above binds the declared spec; the gate sees the call's risk.
        spec.risk = call_risk(&tool, call.session, spec.risk, &call.args);
        if let Some(why) = self.internal_state_write(call.session, name, spec.risk, &call.args) {
            return Err(Unavailable(why));
        }
        let forced = self.forced(
            call.session,
            &tool,
            name,
            spec.risk,
            &call.args,
            &secret_reads,
        );
        let always = self.always_with_args(
            Some(call.session),
            name,
            spec.risk,
            forced.as_ref(),
            Some(&call.args),
        );
        let mut card = None;
        match self.effective(
            Some(call.session),
            name,
            spec.risk,
            mentions,
            &secret_reads,
            forced.as_ref(),
            Some(&call.args),
        ) {
            PolicyAction::Allow => {}
            PolicyAction::Deny => {
                let why = self.denied(call.session, name, spec.risk, forced.as_ref(), &call.args);
                return Err(Unavailable(format!("{name}: {why}")));
            }
            PolicyAction::Ask => match activation {
                // 210 §7.2: an app press is not the owner's approval of a human-only call.
                _ if tool.human_only_for_session(Some(call.session), &call.args) => {
                    return Err(Unavailable(format!(
                        "{name}: only the owner can approve this tool, in theuth itself; an app cannot run it"
                    )));
                }
                None => return Err(Refused::NeedsApproval),
                // 219 §2.2: nor is it the approval of an always-ask call: the press raises a card.
                Some(_) if always.is_some() => {
                    let root_session = Some(self.root_session_of(call.session));
                    card = Some(Card {
                        approval: self
                            .approval_actor()
                            .map_err(|why| Unavailable(format!("{name}: {why}")))?,
                        always_ask: always,
                        secret_reads,
                        root_session,
                    });
                }
                Some(a) => tracing::info!(
                    tool = %name, risk = ?spec.risk, secrets = mentions,
                    record = %a.record_call_id, action = %a.action_id, request = %a.request_id,
                    "app call approved by the user's activation"
                ),
            },
        }
        Ok((tool, spec, admitted, card))
    }

    /// Admission, approval (if `card`), secret expansion and the tool
    /// body, off the mailbox; `done` receives the output when the body has
    /// actually stopped. Shared by [`Invoke`] and [`AppInvoke`]: the app
    /// entry arrives here with `card == None`, its `Ask` already answered by
    /// the activation in [`Self::admit_app`], except for an always-ask call
    /// (219 §2.2). `admitted`
    /// is the communication admission from [`Self::admit`], re-checked in
    /// [`invoke`] once approval resolved (50 §8). `promote_after` is the
    /// session's promotion delay (145 §0.4) — [`Invoke`] only; an app call
    /// is never promoted.
    #[allow(clippy::too_many_arguments)]
    fn dispatch(
        &mut self,
        tool: DynTool,
        spec: ToolSpec,
        call: ToolCall,
        card: Option<Card>,
        admitted: Option<Admitted>,
        promote_after: Option<Duration>,
        done: impl FnOnce(ToolOutput) + Send + 'static,
    ) {
        // Everything that awaits leaves the mailbox: admission (so `Agents`
        // can still ask this actor while deciding), approval, the tool body.
        // The `Activity` lives in this task until the output is handed back:
        // a caller dropping the ask or synthesizing a cancelled response does
        // not retire the entry; only this task finishing does (47 §4.2 rule 2).
        let sink = self.activity.clone();
        let jobs = self.jobs.clone();
        let gate = self.gate.clone();
        let journal = self.journal.clone();
        let resources = self.resources_for(call.session);
        let inflight = self.inflight.clone();
        let data_dir = self.config_path.parent().map(std::path::Path::to_path_buf);
        let setup_guard_dirs = if self.is_group_hidden(Some(call.session), "setup") {
            self.data_dirs_for_guard()
        } else {
            Vec::new()
        };
        // 16 §5 (2026-11-11): only an owner's call may reach the local network.
        let lan = self.lan_allowed(call.session);
        let kind = Kind::Invoke {
            tool: call.name.clone(),
            call_id: call.id.clone(),
            quiet: call.quiet,
        };
        // No supervisor yet: admit untracked *here*, inside the mailbox, so a
        // `RegisterActivity` behind this message adopts the call.
        let held = sink.is_none().then(|| {
            let activity = Activity::untracked(call.session, kind.clone());
            lock(&self.untracked).insert(activity.id(), activity.clone());
            Held {
                map: self.untracked.clone(),
                activity,
            }
        });
        tokio::spawn(async move {
            let activity = match &held {
                Some(h) => h.activity.clone(),
                None => match activity::admit(sink.as_ref(), call.session, kind).await {
                    Ok(a) => a,
                    Err(why) => {
                        done(ToolOutput::err(format!("{}: {why}", call.name)));
                        return;
                    }
                },
            };
            // Counted as running from here until the body stopped (50 §8);
            // the caller's bound sees the end before the output does.
            let running = gate
                .as_ref()
                .and_then(|g| g.begin(call.session, &call.name, &call.args));
            let out = activity
                .clone()
                .scope(invoke(
                    tool,
                    spec,
                    call,
                    card,
                    admitted,
                    activity,
                    gate,
                    resources,
                    journal,
                    jobs,
                    promote_after,
                    inflight,
                    lan,
                    data_dir,
                    setup_guard_dirs,
                ))
                .await;
            drop(running);
            done(out);
            // The map entry goes when this task ends; the last clone settles.
            drop(held);
        });
    }
}

/// An approval card to raise before a call runs (219 §2.3: `always_ask` marks it so, and why).
struct Card {
    approval: ActorRef<Approval>,
    always_ask: Option<AlwaysAskWhy>,
    secret_reads: Vec<crate::secrets::SecretReadRef>,
    root_session: Option<SessionId>,
}

/// `ask` → `usize`: remember `secret_ids` for `root_session` (and its subagents via `parents`)
/// for the lifetime of the session in memory. Only waives the secret-read escalation and
/// `Direction::Read` external always-ask entries. Returns the number of unique non-empty IDs.
#[derive(Clone, Debug)]
pub struct AllowSecretsForSession {
    /// Root session of the tree.
    pub root_session: SessionId,
    /// Canonical secret IDs (`vault:<name>`, `aws/<conn>/<name>`, `bw/<conn>/<item-id>`).
    pub secret_ids: Vec<String>,
}

impl Message<AllowSecretsForSession> for ToolRegistry {
    type Reply = usize;

    async fn handle(
        &mut self,
        m: AllowSecretsForSession,
        _: &mut Context<Self, Self::Reply>,
    ) -> usize {
        let mut unique: HashSet<String> = HashSet::new();
        for id in m.secret_ids {
            let trimmed = id.trim();
            if !trimmed.is_empty() {
                unique.insert(trimmed.to_owned());
            }
        }
        let count = unique.len();
        if count > 0 {
            self.session_secret_allow
                .entry(m.root_session)
                .or_default()
                .extend(unique);
        }
        count
    }
}

impl Message<AppInvoke> for ToolRegistry {
    type Reply = DelegatedReply<AppInvoked>;

    async fn handle(&mut self, m: AppInvoke, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        match self.admit_app(&m.call, m.activation.as_ref(), &m.expected_identity) {
            Err(r) => tx.send(r.into()),
            Ok((tool, spec, admitted, card)) => {
                self.dispatch(tool, spec, m.call, card, admitted, None, move |out| {
                    tx.send(AppInvoked::Completed(out));
                });
            }
        }
        reply
    }
}

impl Message<InspectTool> for ToolRegistry {
    type Reply = Result<ToolInspection, String>;

    async fn handle(&mut self, m: InspectTool, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let tool = self
            .visible(m.session, &m.name, false)
            .ok_or_else(|| format!("unknown tool: {}", m.name))?;
        let mentions = m.args.as_ref().is_some_and(|a| mentions(&tool, a));
        let secret_reads = m
            .args
            .as_ref()
            .map(|a| self.secret_reads_for(&tool, &m.name, a))
            .unwrap_or_default();
        let risk = m
            .args
            .as_ref()
            .map(|a| call_risk(&tool, m.session, tool.spec().risk, a));
        let forced = m.args.as_ref().and_then(|a| {
            self.forced(
                m.session,
                &tool,
                &m.name,
                risk.unwrap_or(Risk::ReadOnly),
                a,
                &secret_reads,
            )
        });
        Ok(self.inspect(
            &tool,
            Some(m.session),
            mentions,
            &secret_reads,
            risk,
            forced.as_ref(),
            m.args.as_ref(),
        ))
    }
}

impl Message<DescribeTools> for ToolRegistry {
    type Reply = Vec<ToolInspection>;

    async fn handle(
        &mut self,
        DescribeTools(session): DescribeTools,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut out: Vec<ToolInspection> = self
            .tools
            .iter()
            .filter(|(name, _)| !session.is_some_and(|s| self.is_hidden(s, name)))
            .map(|(_, t)| self.inspect(t, session, false, &[], None, None, None))
            .filter(|i| session.is_none_or(|s| self.capped(s, &i.spec.name, i.spec.risk).is_none()))
            .collect();
        out.sort_by(|a, b| a.spec.name.cmp(&b.spec.name));
        out
    }
}

impl Message<ExternalApproval> for ToolRegistry {
    type Reply = DelegatedReply<ExternalVerdict>;

    async fn handle(
        &mut self,
        m: ExternalApproval,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let consumes = self
            .tools
            .get(&m.tool)
            .is_some_and(|t| t.consumes_secrets());
        let secret_reads = if consumes || m.tool.starts_with("secret_") {
            crate::secrets::secret_reads(&m.tool, &m.args, consumes)
        } else {
            Vec::new()
        };
        let root_session = Some(self.root_session_of(m.session));
        let approval = match self.gate(
            m.session,
            &m.tool,
            m.risk,
            false,
            &secret_reads,
            None,
            &m.args,
        ) {
            Ok(None) => {
                tx.send(ExternalVerdict::plain(Decision::Allow));
                return reply;
            }
            Ok(Some(a)) => a,
            Err(why) => {
                tracing::info!(tool = %m.tool, "external approval: {why}");
                tx.send(ExternalVerdict::plain(Decision::Deny));
                return reply;
            }
        };
        let human_only = self.human_only(Some(m.session), &m.tool, Some(&m.args));
        let always_ask =
            self.always_with_args(Some(m.session), &m.tool, m.risk, None, Some(&m.args));
        tokio::spawn(async move {
            let req = RequestApproval {
                session: m.session,
                tool: m.tool,
                args: m.args,
                risk: m.risk,
                call_id: None,
                always_ask,
                secret_reads,
                root_session,
            };
            let asked = if human_only {
                approval.ask(RequestHumanOnly(req)).await.ok()
            } else {
                approval.ask(req).await.ok()
            };
            // Timeout already resolves as `Deny`; an unreachable actor is one too.
            // 207: a dismissal is carried, not flattened into a deny.
            tx.send(asked.map_or(ExternalVerdict::plain(Decision::Deny), |r| {
                ExternalVerdict {
                    decision: r.decision,
                    dismissed: r.dismissed,
                }
            }));
        });
        reply
    }
}

impl Message<ListTools> for ToolRegistry {
    type Reply = Vec<ToolSpec>;

    async fn handle(
        &mut self,
        ListTools(session): ListTools,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = self
            .tools
            .iter()
            .filter(|(name, t)| {
                t.model_visible()
                    && session
                        .is_none_or(|s| !self.is_hidden(s, name) && self.communicable(s, name))
            })
            .map(|(_, t)| t.spec_for_session(session))
            .filter(|spec| session.is_none_or(|s| self.capped(s, &spec.name, spec.risk).is_none()))
            .collect();
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        specs
    }
}

impl Message<SetHidden> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: SetHidden, _: &mut Context<Self, Self::Reply>) {
        let set = self.hidden.entry(m.session).or_default();
        if m.hidden {
            set.extend(m.tools);
        } else {
            set.retain(|t| !m.tools.contains(t));
        }
        let mut names: Vec<String> = set.iter().cloned().collect();
        names.sort();
        if names.is_empty() {
            self.hidden.remove(&m.session);
        }
        self.hidden_epoch += 1;
        self.journal.hidden(m.session, names).await;
    }
}

impl Message<HiddenEpoch> for ToolRegistry {
    type Reply = u64;

    async fn handle(&mut self, _: HiddenEpoch, _: &mut Context<Self, Self::Reply>) -> u64 {
        self.hidden_epoch
    }
}

impl Message<BumpHiddenEpoch> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, _: BumpHiddenEpoch, _: &mut Context<Self, Self::Reply>) {
        self.hidden_epoch += 1;
    }
}

impl Message<RestoreHidden> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: RestoreHidden, _: &mut Context<Self, Self::Reply>) {
        if m.tools.is_empty() {
            self.hidden.remove(&m.session);
        } else {
            self.hidden.insert(m.session, m.tools.into_iter().collect());
        }
        self.hidden_epoch += 1;
    }
}

impl Message<ListBuiltins> for ToolRegistry {
    type Reply = Vec<BuiltinCategory>;

    async fn handle(
        &mut self,
        ListBuiltins(session): ListBuiltins,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<BuiltinCategory> {
        let chain = session.map(|s| self.hidden_chain(s)).unwrap_or_default();
        let mut by_category: HashMap<&'static str, Vec<BuiltinTool>> = HashMap::new();
        // 221 D10: the marked connections; a placeholder only reads, a `secret_*` tool may do any.
        let mut secret_keys: Vec<String> = self
            .always_ask_sets(session)
            .into_iter()
            .flatten()
            .filter(|k| k.starts_with("secret:"))
            .cloned()
            .collect();
        secret_keys.sort();
        secret_keys.dedup();
        for (name, tool) in &self.tools {
            if !matches!(tool.source(), ToolSource::Native { .. }) {
                continue;
            }
            let category = builtins::category_of(name);
            let tool_category = if chain.is_empty() {
                None
            } else {
                self.effective_category_of(name)
                    .map(|id| categories::tool_category_key(&id))
            };
            let names = |set: &HashSet<String>| builtins::set_hides_tool(set, name, category);
            let spec = tool.spec();
            by_category.entry(category).or_default().push(BuiltinTool {
                name: name.clone(),
                description: builtins::summary(&spec.description),
                risk: spec.risk,
                direct: spec.direct,
                disabled: names(&self.builtins_disabled),
                hidden: chain.iter().any(|set| {
                    names(set) || tool_category.as_ref().is_some_and(|key| set.contains(key))
                }),
                action: Some(self.effective(session, name, spec.risk, false, &[], None, None)),
                secret_asks: if name.starts_with("secret_") {
                    secret_keys.clone()
                } else if tool.consumes_secrets() {
                    secret_keys
                        .iter()
                        .filter(|k| k.ends_with(":read"))
                        .cloned()
                        .collect()
                } else {
                    Vec::new()
                },
            });
        }
        CATEGORIES
            .iter()
            .filter_map(|c| {
                let mut tools = by_category.remove(c.id)?;
                tools.sort_by(|a, b| a.name.cmp(&b.name));
                Some(BuiltinCategory {
                    id: c.id.to_owned(),
                    label: c.label.to_owned(),
                    description: c.description.to_owned(),
                    tools,
                })
            })
            .collect()
    }
}

impl Message<SetBuiltinsDisabled> for ToolRegistry {
    type Reply = Result<(), BuiltinsSwitchError>;

    async fn handle(
        &mut self,
        m: SetBuiltinsDisabled,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), BuiltinsSwitchError> {
        // Removing also takes a stale entry (its tool no longer registered); adding stays strict.
        let unknown: Vec<String> = m
            .names
            .iter()
            .filter(|n| {
                !self.is_builtin_name(n) && (m.disabled || !self.builtins_disabled.contains(*n))
            })
            .cloned()
            .collect();
        if !unknown.is_empty() {
            return Err(BuiltinsSwitchError::Unknown(unknown));
        }
        let mut next = self.builtins_disabled.clone();
        if m.disabled {
            next.extend(m.names);
        } else {
            next.retain(|n| !m.names.contains(n));
        }
        if next == self.builtins_disabled {
            return Ok(());
        }
        let mut sorted: Vec<&String> = next.iter().collect();
        sorted.sort();
        // JSON is YAML flow syntax, and quoting keeps `cat:<id>` a plain string.
        let value = serde_json::to_string(&sorted).unwrap_or_else(|_| "[]".to_owned());
        // Persist first: a switch that cannot be saved is not applied, so it never
        // silently reverts at the next start.
        runtime::write_nested_config_value(
            &self.config_path,
            "tools",
            "builtins",
            "disabled",
            &value,
        )
        .map_err(|e| {
            BuiltinsSwitchError::NotWritten(format!("{}: {e}", self.config_path.display()))
        })?;
        self.builtins_disabled = next;
        // Running turns re-list before their next model call; python re-lists per cell.
        self.hidden_epoch += 1;
        Ok(())
    }
}

impl Message<ListToolCategories> for ToolRegistry {
    type Reply = Vec<ToolCategoryInfo>;

    async fn handle(
        &mut self,
        ListToolCategories(session): ListToolCategories,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<ToolCategoryInfo> {
        let chain = session.map(|s| self.hidden_chain(s)).unwrap_or_default();
        let (mut native, mut mcp) = self.category_members();
        let mut infos =
            Vec::with_capacity(categories::DEFAULT_CATEGORIES.len() + self.categories.custom.len());
        for c in categories::DEFAULT_CATEGORIES {
            infos.push(self.category_info(
                (c.id, c.label, c.description),
                false,
                &chain,
                &mut native,
                &mut mcp,
            ));
        }
        let mut custom: Vec<_> = self.categories.custom.iter().collect();
        custom.sort_by(|a, b| a.label.cmp(&b.label).then_with(|| a.id.cmp(&b.id)));
        for c in custom {
            infos.push(self.category_info(
                (&c.id, &c.label, &c.description),
                true,
                &chain,
                &mut native,
                &mut mcp,
            ));
        }
        infos
    }
}

impl Message<DefaultHiddenCategories> for ToolRegistry {
    type Reply = Vec<String>;

    async fn handle(
        &mut self,
        _: DefaultHiddenCategories,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<String> {
        self.categories
            .default_disabled
            .iter()
            .map(|id| categories::tool_category_key(id))
            .collect()
    }
}

impl Message<UpsertToolCategory> for ToolRegistry {
    type Reply = Result<ToolCategoryInfo, String>;

    async fn handle(
        &mut self,
        m: UpsertToolCategory,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<ToolCategoryInfo, String> {
        let label = m.label.trim().to_owned();
        if label.is_empty() {
            return Err("category label cannot be empty".to_owned());
        }
        let description = m.description.unwrap_or_default();
        let mut next = self.categories.custom.clone();
        let definition = match m.id {
            Some(id) => {
                if categories::default_category(&id).is_some() {
                    return Err(format!("default category `{id}` cannot be changed"));
                }
                let definition = CustomCategoryDef {
                    id,
                    label,
                    description,
                };
                if let Some(current) = next.iter_mut().find(|c| c.id == definition.id) {
                    *current = definition.clone();
                } else {
                    categories::validate_category_id(&definition.id)?;
                    next.push(definition.clone());
                }
                definition
            }
            None => {
                let base = categories::slugify_category_label(&label);
                categories::validate_category_id(&base)?;
                let mut id = base.clone();
                let mut suffix = 2_u64;
                while self.category_exists(&id) {
                    let ending = format!("-{suffix}");
                    let stem_len = 48_usize.saturating_sub(ending.len()).min(base.len());
                    id = format!("{}{ending}", &base[..stem_len]);
                    categories::validate_category_id(&id)?;
                    suffix += 1;
                }
                let definition = CustomCategoryDef {
                    id,
                    label,
                    description,
                };
                next.push(definition.clone());
                definition
            }
        };

        self.persist_categories("custom", &next)?;
        self.categories.custom = next;
        let (mut native, mut mcp) = self.category_members();
        Ok(self.category_info(
            (&definition.id, &definition.label, &definition.description),
            true,
            &[],
            &mut native,
            &mut mcp,
        ))
    }
}

impl Message<DeleteToolCategory> for ToolRegistry {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: DeleteToolCategory,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        if categories::default_category(&m.id).is_some() {
            return Err(format!("default category `{}` cannot be deleted", m.id));
        }
        if !self.categories.custom.iter().any(|c| c.id == m.id) {
            return Err(format!("unknown custom category `{}`", m.id));
        }

        let mut next = self.categories.clone();
        next.custom.retain(|c| c.id != m.id);
        next.mcp_assignments.retain(|_, category| category != &m.id);
        next.tool_assignments
            .retain(|_, category| category != &m.id);
        next.default_disabled.retain(|id| id != &m.id);

        self.persist_categories("custom", &next.custom)?;
        if next.mcp_assignments != self.categories.mcp_assignments {
            self.persist_categories("mcp_assignments", &next.mcp_assignments)?;
        }
        if next.tool_assignments != self.categories.tool_assignments {
            self.persist_categories("tool_assignments", &next.tool_assignments)?;
        }
        if next.default_disabled != self.categories.default_disabled {
            self.persist_categories("default_disabled", &next.default_disabled)?;
        }
        self.categories = next;
        self.hidden_epoch += 1;
        Ok(())
    }
}

impl Message<SetMcpCategory> for ToolRegistry {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetMcpCategory,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        if let Some(category) = &m.category
            && !self.category_exists(category)
        {
            return Err(format!("unknown tool category `{category}`"));
        }
        let mut next = self.categories.mcp_assignments.clone();
        match &m.category {
            Some(category) => {
                next.insert(m.server, category.clone());
            }
            None => {
                next.remove(&m.server);
            }
        }
        if next == self.categories.mcp_assignments {
            return Ok(());
        }
        self.persist_categories("mcp_assignments", &next)?;
        self.categories.mcp_assignments = next;
        self.hidden_epoch += 1;
        Ok(())
    }
}

impl Message<SetToolCategory> for ToolRegistry {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetToolCategory,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        if m.category.is_some() && !self.is_native(&m.tool) {
            return Err(format!("`{}` is not a registered native tool", m.tool));
        }
        if let Some(category) = &m.category
            && !self.category_exists(category)
        {
            return Err(format!("unknown tool category `{category}`"));
        }
        let mut next = self.categories.tool_assignments.clone();
        match m.category.as_deref() {
            Some(category) if category != categories::default_category_for_builtin(&m.tool) => {
                next.insert(m.tool, category.to_owned());
            }
            _ => {
                next.remove(&m.tool);
            }
        }
        if next == self.categories.tool_assignments {
            return Ok(());
        }
        self.persist_categories("tool_assignments", &next)?;
        self.categories.tool_assignments = next;
        self.hidden_epoch += 1;
        Ok(())
    }
}

impl Message<SetDefaultToolCategories> for ToolRegistry {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        mut m: SetDefaultToolCategories,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        for id in &m.disabled {
            if !self.category_exists(id) {
                return Err(format!("unknown tool category `{id}`"));
            }
        }
        m.disabled.sort();
        m.disabled.dedup();
        if m.disabled == self.categories.default_disabled {
            return Ok(());
        }
        self.persist_categories("default_disabled", &m.disabled)?;
        self.categories.default_disabled = m.disabled;
        Ok(())
    }
}

impl Message<SetAlwaysAsk> for ToolRegistry {
    type Reply = Result<AlwaysAskState, AlwaysAskError>;

    async fn handle(
        &mut self,
        m: SetAlwaysAsk,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<AlwaysAskState, AlwaysAskError> {
        let tool = m.tool.trim();
        if tool.is_empty() {
            return Err(AlwaysAskError::Empty);
        }
        // Removing a loop-local entry (hand-edited into config.yaml) stays possible.
        if m.on && LOOP_LOCAL_TOOLS.contains(&tool) {
            return Err(AlwaysAskError::LoopLocal(tool.to_owned()));
        }
        match m.session {
            None => {
                if self.always_ask.contains(tool) == m.on {
                    return Ok(self.always_ask_state(None));
                }
                let mut next = self.always_ask.clone();
                if m.on {
                    next.insert(tool.to_owned());
                } else {
                    next.remove(tool);
                }
                let value =
                    serde_json::to_string(&sorted(&next)).unwrap_or_else(|_| "[]".to_owned());
                // Persist first (the `SetBuiltinsDisabled` pattern): an entry that cannot be
                // saved is not applied, so it never silently changes at the next start.
                runtime::write_config_value(&self.config_path, "tools", "always_ask", &value)
                    .map_err(|e| {
                        AlwaysAskError::NotWritten(format!(
                            "config.yaml not written: {}: {e}",
                            self.config_path.display()
                        ))
                    })?;
                self.always_ask = next;
            }
            Some(id) => {
                // The stored list is unknown: writing ours over it would drop its entries at
                // the next spawn, so nothing is written until a restore reads it.
                if self.always_ask_unreadable.contains(&id) {
                    return Err(AlwaysAskError::NotWritten(
                        "sessions.always_ask not written: the stored list could not be read (see the log)".to_owned(),
                    ));
                }
                let mut next = self
                    .always_ask_session
                    .get(&id)
                    .cloned()
                    .unwrap_or_default();
                let changed = if m.on {
                    next.insert(tool.to_owned())
                } else {
                    next.remove(tool)
                };
                if !changed {
                    return Ok(self.always_ask_state(m.session));
                }
                // Write first, apply second (as the harness-wide path): an entry the store
                // did not keep is not applied, so it never silently changes at the next spawn.
                self.journal
                    .always_ask(id, sorted(&next))
                    .await
                    .map_err(|e| {
                        AlwaysAskError::NotWritten(format!("sessions.always_ask not written: {e}"))
                    })?;
                if next.is_empty() {
                    self.always_ask_session.remove(&id);
                } else {
                    self.always_ask_session.insert(id, next);
                }
            }
        }
        Ok(self.always_ask_state(m.session))
    }
}

impl Message<RestoreAlwaysAsk> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: RestoreAlwaysAsk, _: &mut Context<Self, Self::Reply>) {
        self.always_ask_unreadable.remove(&m.session);
        if m.names.is_empty() {
            self.always_ask_session.remove(&m.session);
        } else {
            self.always_ask_session
                .insert(m.session, m.names.into_iter().collect());
        }
    }
}

impl Message<AlwaysAskUnreadable> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: AlwaysAskUnreadable, _: &mut Context<Self, Self::Reply>) {
        self.always_ask_unreadable.insert(m.session);
    }
}

impl Message<GetAlwaysAsk> for ToolRegistry {
    type Reply = AlwaysAskState;

    async fn handle(
        &mut self,
        m: GetAlwaysAsk,
        _: &mut Context<Self, Self::Reply>,
    ) -> AlwaysAskState {
        self.always_ask_state(m.session)
    }
}

/// A set's entries, sorted.
fn sorted(set: &HashSet<String>) -> Vec<String> {
    let mut v: Vec<String> = set.iter().cloned().collect();
    v.sort();
    v
}

/// The `keys` any of `sets` contains, sorted and deduplicated, as an [`AlwaysAskWhy::Entries`];
/// `None` when none matched.
fn entries_why(
    sets: &[&HashSet<String>],
    keys: impl IntoIterator<Item = String>,
) -> Option<AlwaysAskWhy> {
    let mut entries: Vec<String> = keys
        .into_iter()
        .filter(|k| sets.iter().any(|s| s.contains(k)))
        .collect();
    entries.sort();
    entries.dedup();
    (!entries.is_empty()).then_some(AlwaysAskWhy::Entries { entries })
}

impl Message<InstallCommunicationAccess> for ToolRegistry {
    type Reply = ();

    async fn handle(
        &mut self,
        InstallCommunicationAccess(access): InstallCommunicationAccess,
        _: &mut Context<Self, Self::Reply>,
    ) {
        tracing::info!("installed communication access");
        self.communication = Some(access);
    }
}

impl Message<InstallExecutionGate> for ToolRegistry {
    type Reply = ();

    async fn handle(
        &mut self,
        InstallExecutionGate(gate): InstallExecutionGate,
        _: &mut Context<Self, Self::Reply>,
    ) {
        tracing::info!("installed execution gate");
        self.gate = Some(gate);
    }
}

/// `ask` → `Option<Risk>` (183 Z3-R2): the tightest ceiling on `session` right now — its own
/// or an ancestor's [`SetCap`], or a contact turn's [`SetTurnCap`]. A child spawned now gets
/// it as its own cap, so it never outlives the turn uncapped.
#[derive(Clone, Copy, Debug)]
pub struct EffectiveCap(pub SessionId);

impl Message<EffectiveCap> for ToolRegistry {
    type Reply = Option<Risk>;

    async fn handle(
        &mut self,
        m: EffectiveCap,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<Risk> {
        self.cap_for(m.0)
    }
}

/// `ask` → `Vec<String>` (251 §5): every deny entry on `session` right now — a chat-share
/// guest's turn's [`SetTurnDeny`] and its own or an ancestor's [`SetDeny`]; empty when none.
/// A child spawned now gets it as its own [`SetDeny`], so it never outlives the turn with the
/// tools the guest may not reach.
#[derive(Clone, Copy, Debug)]
pub struct EffectiveDeny(pub SessionId);

impl Message<EffectiveDeny> for ToolRegistry {
    type Reply = Vec<String>;

    async fn handle(
        &mut self,
        m: EffectiveDeny,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<String> {
        let mut out: Vec<String> = self.turn_deny.get(&m.0).cloned().unwrap_or_default();
        let mut cur = m.0;
        loop {
            for t in self.deny.get(&cur).into_iter().flatten() {
                if !out.contains(t) {
                    out.push(t.clone());
                }
            }
            match self.parents.get(&cur) {
                Some(p) => cur = *p,
                None => return out,
            }
        }
    }
}

/// `ask` → `bool` (183 Z3-R3): `session` is a contact session (an inbox or under one, or a
/// contact's turn runs in it): its prompt carries nothing about the owner's machine.
#[derive(Clone, Copy, Debug)]
pub struct ContactScoped(pub SessionId);

impl Message<ContactScoped> for ToolRegistry {
    type Reply = bool;

    async fn handle(&mut self, m: ContactScoped, _: &mut Context<Self, Self::Reply>) -> bool {
        self.contact_scoped(m.0)
    }
}

/// `ask` (16 §5, 2026-11-11): tool calls of `session` run without the local network (`on`), or
/// with it again. For a plugin that calls a tool on behalf of a caller whose grant it carries
/// (a notebook source's ingest job, `document::ingest`).
#[derive(Clone, Copy, Debug)]
pub struct SetNoLan {
    /// The session.
    pub session: SessionId,
    /// Set or lift.
    pub on: bool,
}

impl Message<SetNoLan> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: SetNoLan, _: &mut Context<Self, Self::Reply>) {
        if m.on {
            self.no_lan.insert(m.session);
        } else {
            self.no_lan.remove(&m.session);
        }
    }
}

/// `tell` (210 §7.2): `session` is bound to a chat thread whose user is not the owner (`on`),
/// or no longer is. Sent by the Slack and Telegram channels on every bind and for every bound
/// thread at start; a human-only tool is refused in such a session and its subagents.
#[derive(Clone, Copy, Debug)]
pub struct SetNonOwnerThread {
    /// The bound session.
    pub session: SessionId,
    /// Set or lift.
    pub on: bool,
}

impl Message<SetNonOwnerThread> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: SetNonOwnerThread, _: &mut Context<Self, Self::Reply>) {
        if m.on {
            self.non_owner_thread.insert(m.session);
        } else {
            self.non_owner_thread.remove(&m.session);
        }
    }
}

/// [`SetNonOwnerThread`] to the registered registry, without waiting; a no-op when none runs.
/// Synchronous so a channel can call it under its own lock.
pub fn mark_non_owner_thread(session: SessionId, on: bool) {
    if let Ok(Some(registry)) = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR) {
        let _ = registry.tell(SetNonOwnerThread { session, on }).try_send();
    }
}

/// `ask` → `bool`: whether the owner is absent from `session` (a contact-scoped turn/inbox
/// or a session/ancestor marked with [`SetNonOwnerThread`]).
#[derive(Clone, Copy, Debug)]
pub struct IsOwnerAbsent(pub SessionId);

impl Message<IsOwnerAbsent> for ToolRegistry {
    type Reply = bool;

    async fn handle(&mut self, m: IsOwnerAbsent, _: &mut Context<Self, Self::Reply>) -> bool {
        self.owner_absent(m.0)
    }
}

/// `ask` → `Vec<String>` (183 Z3-R2): the names of `.1` a contact session's allowlist admits,
/// so the loop's own tools (`python`, `todo`, …) obey it like the registry's. No allowlist on
/// the session admits them all.
#[derive(Clone, Debug)]
pub struct Allowlisted(pub SessionId, pub Vec<String>);

impl Message<Allowlisted> for ToolRegistry {
    type Reply = Vec<String>;

    async fn handle(
        &mut self,
        Allowlisted(id, names): Allowlisted,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<String> {
        names
            .into_iter()
            .filter(|n| self.allowlist_admits(id, n))
            .collect()
    }
}

/// `ask` → `HashSet<String>` (design 244): every builtin group id in [`CATEGORIES`] that is
/// currently off for `session` (harness-wide `tools.builtins.disabled`, session/ancestor
/// `cat:<id>` or legacy alias, or session/ancestor `tcat:<id>` covering that group, or
/// session/ancestor profile loadout where the group is `off` or unloaded `on_request`).
#[derive(Clone, Copy, Debug)]
pub struct HiddenGroups(pub Option<SessionId>);

/// `tell` (design 245): install or clear the frozen [`crate::profiles::SessionLoadout`] for a
/// session. Called once at session start (or when restoring a persisted session's frozen loadout).
#[derive(Clone, Debug)]
pub struct SetLoadout {
    /// Session receiving the frozen loadout.
    pub session: SessionId,
    /// Frozen loadout to install, or `None` to clear.
    pub loadout: Option<crate::profiles::SessionLoadout>,
}

impl Message<SetLoadout> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: SetLoadout, _: &mut Context<Self, Self::Reply>) {
        match m.loadout {
            Some(l) => {
                self.loadouts.insert(m.session, l);
            }
            None => {
                self.loadouts.remove(&m.session);
            }
        }
        self.hidden_epoch += 1;
    }
}

/// `ask` → `Option<SessionLoadout>` (design 245): return the session's effective frozen loadout
/// (walking `parents` if no explicit loadout is attached to the child).
#[derive(Clone, Copy, Debug)]
pub struct GetLoadout(pub SessionId);

impl Message<GetLoadout> for ToolRegistry {
    type Reply = Option<crate::profiles::SessionLoadout>;

    async fn handle(
        &mut self,
        GetLoadout(session): GetLoadout,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.effective_loadout(session).cloned()
    }
}

/// `ask` → `Result<LoadGroupResult, String>` (design 245): load an
/// `on_request` group into `session`'s active loadout and return the outcome plus updated loadout.
#[derive(Clone, Debug)]
pub struct LoadGroup {
    /// Session loading the group.
    pub session: SessionId,
    /// Group name (e.g. `"browser"` or `"cat:browser"`).
    pub group: String,
    /// Unix timestamp in milliseconds of the load event.
    pub loaded_at_ms: i64,
}

impl Message<LoadGroup> for ToolRegistry {
    type Reply = Result<crate::profiles::LoadGroupResult, String>;

    async fn handle(&mut self, m: LoadGroup, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let trimmed = m.group.trim();
        let norm = trimmed
            .strip_prefix(BUILTIN_CATEGORY_PREFIX)
            .unwrap_or(trimmed);
        // If a per-session `ask:cat:<group>` override made this group on-request, promote it to
        // on via the session override set (keeping the frozen loadout intact).
        let ask_key = crate::effective_tools::ask_group_key(norm);
        if builtins::category(norm).is_some()
            && self
                .hidden
                .get(&m.session)
                .is_some_and(|set| set.contains(&ask_key))
        {
            let cat_id = categories::default_category_for_group(norm);
            let cat_hidden = {
                let chain = self.hidden_chain(m.session);
                let tcat = categories::tool_category_key(cat_id);
                chain.iter().any(|s| s.contains(&tcat))
            };
            let base_included = self.effective_loadout(m.session).is_none_or(|l| {
                l.is_everything
                    || l.effective_group_state(norm) == crate::profiles::GroupState::Included
            });
            let set = self.hidden.entry(m.session).or_default();
            set.remove(&ask_key);
            if cat_hidden || !base_included {
                set.insert(crate::effective_tools::on_group_key(norm));
            }
            let mut names: Vec<String> = set.iter().cloned().collect();
            names.sort();
            if names.is_empty() {
                self.hidden.remove(&m.session);
            }
            self.hidden_epoch += 1;
            self.journal.hidden(m.session, names).await;
            let loadout = self
                .effective_loadout(m.session)
                .cloned()
                .unwrap_or_else(|| crate::profiles::SessionLoadout::everything(m.loaded_at_ms));
            return Ok(crate::profiles::LoadGroupResult {
                outcome: crate::profiles::LoadGroupOutcome::Loaded(
                    crate::profiles::LoadedGroupEvent {
                        group: norm.to_owned(),
                        loaded_at_ms: m.loaded_at_ms,
                    },
                ),
                loadout,
            });
        }
        let mut loadout = self
            .effective_loadout(m.session)
            .cloned()
            .unwrap_or_else(|| crate::profiles::SessionLoadout::everything(m.loaded_at_ms));
        let outcome = loadout.load_group(&m.group, m.loaded_at_ms)?;
        if matches!(outcome, crate::profiles::LoadGroupOutcome::Loaded(_)) {
            self.loadouts.insert(m.session, loadout.clone());
            self.hidden_epoch += 1;
        }
        Ok(crate::profiles::LoadGroupResult { outcome, loadout })
    }
}

/// `ask` → `Option<SessionLoadout>`: effective loadout for `session` with per-session
/// overrides (`on:cat:`, `ask:cat:`, `cat:`, `tcat:`) and `builtins_disabled` folded in,
/// used by the turn loop to build `## On-request tool groups` and decide whether to offer
/// `load_group`. Returns `None` when the session is effectively unrestricted with no
/// on-request groups.
#[derive(Clone, Copy, Debug)]
pub struct GetEffectiveLoadout(pub SessionId);

impl Message<GetEffectiveLoadout> for ToolRegistry {
    type Reply = Option<crate::profiles::SessionLoadout>;

    async fn handle(
        &mut self,
        GetEffectiveLoadout(session): GetEffectiveLoadout,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let base = self.effective_loadout(session);
        let chain = self.hidden_chain(session);
        if base.is_none() && chain.is_empty() && self.builtins_disabled.is_empty() {
            return None;
        }
        // Build native tools by group for accurate `always_on`/`harness_off` checks.
        let mut by_group: HashMap<&'static str, Vec<String>> = HashMap::new();
        for (name, tool) in &self.tools {
            if matches!(tool.source(), ToolSource::Native { .. }) {
                by_group
                    .entry(builtins::category_of(name))
                    .or_default()
                    .push(name.clone());
            }
        }
        let mut eff_groups: BTreeMap<String, crate::profiles::GroupState> = BTreeMap::new();
        let mut any_non_included = false;
        for cat_def in CATEGORIES {
            let cat_id = categories::default_category_for_group(cat_def.id);
            let tools_in_group = by_group.remove(cat_def.id).unwrap_or_default();
            let resolved = crate::effective_tools::resolve_group_state(
                cat_def.id,
                cat_id,
                &tools_in_group,
                &self.builtins_disabled,
                base,
                &chain,
            );
            if resolved.effective_state != crate::profiles::GroupState::Included {
                any_non_included = true;
            }
            eff_groups.insert(cat_def.id.to_owned(), resolved.effective_state);
        }
        if base.is_none() && !any_non_included {
            return None;
        }
        let mut out = base
            .cloned()
            .unwrap_or_else(|| crate::profiles::SessionLoadout::everything(0));
        out.groups = eff_groups;
        if any_non_included {
            out.is_everything = false;
        }
        // Preserve already-loaded history while letting `groups` reflect overrides directly.
        out.loaded_on_request.retain(|ev| {
            out.groups
                .get(&ev.group)
                .copied()
                .is_some_and(|s| s == crate::profiles::GroupState::Included)
        });
        Some(out)
    }
}

/// `ask` → `ComputedEffectiveTools`: resolve every category, builtin group, and MCP server
/// using the registry's exact precedence (profile stack → session overrides → harness-wide
/// off / `never:`) for a live `session` or a draft preview (`session == None`).
#[derive(Clone, Debug)]
pub struct ComputeEffectiveTools {
    /// Target live session, or `None` for a new-chat draft preview.
    pub session: Option<SessionId>,
    /// Baseline profile loadout (`None` = use live session's loadout from registry, else Everything).
    pub loadout: Option<crate::profiles::SessionLoadout>,
    /// Fallback/draft override keys when `session` is `None` or a cold session not yet in `self.hidden`.
    pub fallback_overrides: Option<Vec<String>>,
    /// Draft `unhidden` keys (default-disabled `tcat:` keys explicitly cleared in draft).
    pub draft_unhidden: Vec<String>,
    /// Whether to seed `tools.categories.default_disabled` into a draft (`session == None` with no narrowing profile).
    pub apply_default_disabled: bool,
    /// Configured MCP servers from the `Mcp` actor (empty if `MCP_ACTOR` is absent).
    pub mcp_servers: Vec<crate::mcp::McpServer>,
}

impl Message<ComputeEffectiveTools> for ToolRegistry {
    type Reply = crate::effective_tools::ComputedEffectiveTools;

    async fn handle(
        &mut self,
        m: ComputeEffectiveTools,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let catalog: Vec<(ToolSpec, ToolSource)> = self
            .tools
            .values()
            .filter(|t| t.model_visible())
            .map(|t| (t.spec(), t.source()))
            .collect();

        if let Some(sid) = m.session {
            let loadout_ref = m.loadout.as_ref().or_else(|| self.effective_loadout(sid));
            let live_chain = self.hidden_chain(sid);
            if !live_chain.is_empty() || m.fallback_overrides.is_none() {
                return crate::effective_tools::compute_effective_tools(
                    Some(sid),
                    loadout_ref,
                    &live_chain,
                    &self.builtins_disabled,
                    &self.categories,
                    &catalog,
                    &m.mcp_servers,
                );
            }
            let fallback: HashSet<String> = m
                .fallback_overrides
                .unwrap_or_default()
                .into_iter()
                .collect();
            let chain: Vec<&HashSet<String>> = if fallback.is_empty() {
                Vec::new()
            } else {
                vec![&fallback]
            };
            return crate::effective_tools::compute_effective_tools(
                Some(sid),
                loadout_ref,
                &chain,
                &self.builtins_disabled,
                &self.categories,
                &catalog,
                &m.mcp_servers,
            );
        }

        // Draft preview (`session == None`).
        let mut draft_set: HashSet<String> = HashSet::new();
        if m.apply_default_disabled {
            let unhidden: HashSet<&str> = m.draft_unhidden.iter().map(String::as_str).collect();
            for cat_id in &self.categories.default_disabled {
                let key = categories::tool_category_key(cat_id);
                if !unhidden.contains(key.as_str()) {
                    draft_set.insert(key);
                }
            }
        }
        if let Some(overrides) = m.fallback_overrides {
            draft_set.extend(overrides);
        }
        let chain: Vec<&HashSet<String>> = if draft_set.is_empty() {
            Vec::new()
        } else {
            vec![&draft_set]
        };
        crate::effective_tools::compute_effective_tools(
            None,
            m.loadout.as_ref(),
            &chain,
            &self.builtins_disabled,
            &self.categories,
            &catalog,
            &m.mcp_servers,
        )
    }
}

/// `ask` → `Result<(), String>`: apply one atomic per-session override for a builtin group,
/// MCP server, or high-level category.
#[derive(Clone, Debug)]
pub struct SetSessionToolOverride {
    /// Target session.
    pub session: SessionId,
    /// Kind of target (`group`, `mcp`, or `category`).
    pub target_kind: crate::effective_tools::ToolOverrideKind,
    /// Group id, bare MCP server name, or high-level category id.
    pub target_id: String,
    /// Desired effective state (`included`, `on_request`, or `off`).
    pub state: crate::profiles::GroupState,
    /// Optional fallback loadout for a cold session not yet installed on `ToolRegistry`.
    pub fallback_loadout: Option<crate::profiles::SessionLoadout>,
    /// Optional persisted `hidden_tools` for a cold session not yet in `self.hidden`.
    pub fallback_overrides: Option<Vec<String>>,
    /// The session is a subagent no owner override lets exceed its parent: turning a group,
    /// MCP server or category on (or on request) beyond what the parent has right now is
    /// refused. Ignored for a session with no parent.
    pub bound_to_parent: bool,
}

impl Message<SetSessionToolOverride> for ToolRegistry {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: SetSessionToolOverride,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        // Hydrate cold session overrides if registry does not hold them yet.
        if !self.hidden.contains_key(&m.session)
            && let Some(persisted) = m.fallback_overrides
            && !persisted.is_empty()
        {
            self.hidden
                .insert(m.session, persisted.into_iter().collect());
        }
        let loadout = self
            .effective_loadout(m.session)
            .cloned()
            .or(m.fallback_loadout);

        // Precompute registered native tools by builtin group.
        let mut native_by_group: HashMap<&'static str, Vec<String>> = HashMap::new();
        let mut mcp_tools_by_server: HashMap<String, Vec<String>> = HashMap::new();
        for (name, tool) in &self.tools {
            match tool.source() {
                ToolSource::Native { .. } => {
                    native_by_group
                        .entry(builtins::category_of(name))
                        .or_default()
                        .push(name.clone());
                }
                ToolSource::Mcp { server, .. } => {
                    mcp_tools_by_server
                        .entry(server)
                        .or_default()
                        .push(name.clone());
                }
                ToolSource::Plugin { .. } => {}
            }
        }

        let clean_id = m.target_id.trim();
        if m.bound_to_parent
            && m.state != crate::profiles::GroupState::Off
            && let Some(reason) = self.exceeds_parent(
                m.session,
                m.target_kind,
                clean_id,
                m.state,
                &native_by_group,
            )
        {
            return Err(reason);
        }
        match m.target_kind {
            crate::effective_tools::ToolOverrideKind::Group => {
                let group_id = clean_id
                    .strip_prefix(BUILTIN_CATEGORY_PREFIX)
                    .unwrap_or(clean_id);
                if builtins::category(group_id).is_none() {
                    return Err(format!("unknown builtin tool group `{clean_id}`"));
                }
                let group_tools = native_by_group.get(group_id).cloned().unwrap_or_default();
                let all_base = !group_tools.is_empty()
                    && group_tools.iter().all(|t| crate::profiles::is_base_tool(t));
                let harness_off = builtins::set_hides_group(&self.builtins_disabled, group_id)
                    || (!group_tools.is_empty()
                        && group_tools.iter().all(|t| {
                            builtins::set_hides_tool(&self.builtins_disabled, t, group_id)
                        }));
                let never_off = !all_base
                    && loadout
                        .as_ref()
                        .is_some_and(|l| !l.is_everything && l.never_groups.contains(group_id));
                if harness_off
                    || never_off
                    || (all_base && m.state != crate::profiles::GroupState::Included)
                {
                    // Locked row cannot be flipped here.
                    return Ok(());
                }
                let cat_id = categories::default_category_for_group(group_id);
                let tcat = categories::tool_category_key(cat_id);
                let cat_hidden = self
                    .hidden_chain(m.session)
                    .iter()
                    .any(|s| s.contains(&tcat));
                let profile_state = match loadout.as_ref() {
                    None => crate::profiles::GroupState::Included,
                    Some(l) if l.is_everything => crate::profiles::GroupState::Included,
                    Some(_) if all_base => crate::profiles::GroupState::Included,
                    Some(l) => l.effective_group_state(group_id),
                };

                let set = self.hidden.entry(m.session).or_default();
                // Expand any legacy alias covering `group_id` so toggling this group does not
                // disturb sibling groups.
                let matching_aliases: Vec<&'static builtins::CategoryAlias> =
                    builtins::CATEGORY_ALIASES
                        .iter()
                        .filter(|a| a.groups.contains(&group_id) && set.contains(a.key))
                        .collect();
                for alias in matching_aliases {
                    set.remove(alias.key);
                    for &g in alias.groups {
                        if g != group_id {
                            set.insert(builtins::category_key(g));
                        }
                    }
                }
                set.remove(&builtins::category_key(group_id));
                set.remove(&crate::effective_tools::on_group_key(group_id));
                set.remove(&crate::effective_tools::ask_group_key(group_id));
                for tool_name in &group_tools {
                    set.remove(tool_name);
                    set.remove(&crate::effective_tools::on_tool_key(tool_name));
                }

                match m.state {
                    crate::profiles::GroupState::Included => {
                        if cat_hidden || profile_state != crate::profiles::GroupState::Included {
                            set.insert(crate::effective_tools::on_group_key(group_id));
                        }
                    }
                    crate::profiles::GroupState::OnRequest => {
                        if cat_hidden || profile_state != crate::profiles::GroupState::OnRequest {
                            set.insert(crate::effective_tools::ask_group_key(group_id));
                        }
                    }
                    crate::profiles::GroupState::Off => {
                        if !cat_hidden && profile_state != crate::profiles::GroupState::Off {
                            set.insert(builtins::category_key(group_id));
                        }
                    }
                }
            }
            crate::effective_tools::ToolOverrideKind::Mcp => {
                let bare = clean_id
                    .strip_prefix(MCP_SERVER_HIDE_PREFIX)
                    .unwrap_or(clean_id);
                if bare.is_empty() {
                    return Err("MCP server name cannot be empty".to_owned());
                }
                let never_off = loadout.as_ref().is_some_and(|l| {
                    !l.is_everything && (l.never_all_mcp || l.never_mcp.contains(bare))
                });
                if never_off {
                    return Ok(());
                }
                let assigned_cat = self.categories.mcp_assignments.get(bare).cloned();
                let cat_hidden = assigned_cat.as_deref().is_some_and(|c| {
                    let tcat = categories::tool_category_key(c);
                    self.hidden_chain(m.session)
                        .iter()
                        .any(|s| s.contains(&tcat))
                });
                let profile_state = match loadout.as_ref() {
                    None => crate::profiles::GroupState::Included,
                    Some(l) if l.is_everything => crate::profiles::GroupState::Included,
                    Some(l) if l.is_mcp_server_callable(bare) => {
                        crate::profiles::GroupState::Included
                    }
                    Some(_) => crate::profiles::GroupState::Off,
                };
                let server_tools = mcp_tools_by_server.get(bare).cloned().unwrap_or_default();
                let set = self.hidden.entry(m.session).or_default();
                set.remove(&mcp_server_key(bare));
                set.remove(&crate::effective_tools::on_mcp_key(bare));
                set.remove(&crate::effective_tools::ask_mcp_key(bare));
                for tool_name in &server_tools {
                    set.remove(tool_name);
                    set.remove(&crate::effective_tools::on_tool_key(tool_name));
                }
                match m.state {
                    crate::profiles::GroupState::Included => {
                        if cat_hidden || profile_state != crate::profiles::GroupState::Included {
                            set.insert(crate::effective_tools::on_mcp_key(bare));
                        }
                    }
                    crate::profiles::GroupState::OnRequest => {
                        if cat_hidden || profile_state != crate::profiles::GroupState::OnRequest {
                            set.insert(crate::effective_tools::ask_mcp_key(bare));
                        }
                    }
                    crate::profiles::GroupState::Off => {
                        if !cat_hidden && profile_state != crate::profiles::GroupState::Off {
                            set.insert(mcp_server_key(bare));
                        }
                    }
                }
            }
            crate::effective_tools::ToolOverrideKind::Category => {
                let cat_id = clean_id
                    .strip_prefix(TOOL_CATEGORY_PREFIX)
                    .unwrap_or(clean_id);
                if !self.category_exists(cat_id) {
                    return Err(format!("unknown tool category `{clean_id}`"));
                }
                let groups_in_cat: Vec<&'static str> = CATEGORIES
                    .iter()
                    .filter(|c| categories::default_category_for_group(c.id) == cat_id)
                    .map(|c| c.id)
                    .collect();
                let has_always_on = groups_in_cat.iter().any(|&g| {
                    let ts = native_by_group.get(g);
                    ts.is_some_and(|list| {
                        !list.is_empty()
                            && list.iter().all(|t| crate::profiles::is_base_tool(t))
                            && !builtins::set_hides_group(&self.builtins_disabled, g)
                    })
                });
                let tcat = categories::tool_category_key(cat_id);
                let set = self.hidden.entry(m.session).or_default();
                // Clear any per-group overrides inside this category first.
                for &g in &groups_in_cat {
                    set.remove(&builtins::category_key(g));
                    set.remove(&crate::effective_tools::on_group_key(g));
                    set.remove(&crate::effective_tools::ask_group_key(g));
                    if let Some(ts) = native_by_group.get(g) {
                        for t in ts {
                            set.remove(t);
                            set.remove(&crate::effective_tools::on_tool_key(t));
                        }
                    }
                }
                match m.state {
                    crate::profiles::GroupState::Off => {
                        if has_always_on {
                            set.remove(&tcat);
                            for &g in &groups_in_cat {
                                let ts = native_by_group.get(g).cloned().unwrap_or_default();
                                let all_base = !ts.is_empty()
                                    && ts.iter().all(|t| crate::profiles::is_base_tool(t));
                                let harness_off =
                                    builtins::set_hides_group(&self.builtins_disabled, g);
                                let never_off = !all_base
                                    && loadout.as_ref().is_some_and(|l| {
                                        !l.is_everything && l.never_groups.contains(g)
                                    });
                                if all_base || harness_off || never_off {
                                    continue;
                                }
                                let p_state = match loadout.as_ref() {
                                    None => crate::profiles::GroupState::Included,
                                    Some(l) if l.is_everything => {
                                        crate::profiles::GroupState::Included
                                    }
                                    Some(l) => l.effective_group_state(g),
                                };
                                if p_state != crate::profiles::GroupState::Off {
                                    set.insert(builtins::category_key(g));
                                }
                            }
                        } else {
                            set.insert(tcat);
                        }
                    }
                    crate::profiles::GroupState::Included => {
                        set.remove(&tcat);
                        for &g in &groups_in_cat {
                            let ts = native_by_group.get(g).cloned().unwrap_or_default();
                            if ts.is_empty() {
                                continue;
                            }
                            let all_base = ts.iter().all(|t| crate::profiles::is_base_tool(t));
                            let harness_off = builtins::set_hides_group(&self.builtins_disabled, g);
                            let never_off = !all_base
                                && loadout.as_ref().is_some_and(|l| {
                                    !l.is_everything && l.never_groups.contains(g)
                                });
                            if all_base || harness_off || never_off {
                                continue;
                            }
                            let p_state = match loadout.as_ref() {
                                None => crate::profiles::GroupState::Included,
                                Some(l) if l.is_everything => crate::profiles::GroupState::Included,
                                Some(l) => l.effective_group_state(g),
                            };
                            if p_state != crate::profiles::GroupState::Included {
                                set.insert(crate::effective_tools::on_group_key(g));
                            }
                        }
                    }
                    crate::profiles::GroupState::OnRequest => {
                        set.remove(&tcat);
                        for &g in &groups_in_cat {
                            let ts = native_by_group.get(g).cloned().unwrap_or_default();
                            if ts.is_empty() {
                                continue;
                            }
                            let all_base = ts.iter().all(|t| crate::profiles::is_base_tool(t));
                            let harness_off = builtins::set_hides_group(&self.builtins_disabled, g);
                            let never_off = !all_base
                                && loadout.as_ref().is_some_and(|l| {
                                    !l.is_everything && l.never_groups.contains(g)
                                });
                            if all_base || harness_off || never_off {
                                continue;
                            }
                            let p_state = match loadout.as_ref() {
                                None => crate::profiles::GroupState::Included,
                                Some(l) if l.is_everything => crate::profiles::GroupState::Included,
                                Some(l) => l.effective_group_state(g),
                            };
                            if p_state != crate::profiles::GroupState::OnRequest {
                                set.insert(crate::effective_tools::ask_group_key(g));
                            }
                        }
                    }
                }
            }
        }

        let mut names: Vec<String> = self
            .hidden
            .get(&m.session)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        names.sort();
        if names.is_empty() {
            self.hidden.remove(&m.session);
        }
        self.hidden_epoch += 1;
        self.journal.hidden(m.session, names).await;
        Ok(())
    }
}

/// `ask` → `()`: clear all per-session tool overrides on `session` (Reset to profile).
#[derive(Clone, Copy, Debug)]
pub struct ResetSessionToolOverrides {
    /// Target session.
    pub session: SessionId,
}

impl Message<ResetSessionToolOverrides> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: ResetSessionToolOverrides, _: &mut Context<Self, Self::Reply>) {
        self.hidden.remove(&m.session);
        self.hidden_epoch += 1;
        self.journal.hidden(m.session, Vec::new()).await;
    }
}

/// `ask` → `Vec<(ToolSpec, ToolSource)>` (design 245): every registered tool's spec and source
/// sorted by name, unfiltered by session, for real-request profile token measurement (`profiles_list`).
#[derive(Clone, Copy, Debug)]
pub struct ListToolCatalog;

impl Message<ListToolCatalog> for ToolRegistry {
    type Reply = Vec<(ToolSpec, ToolSource)>;

    async fn handle(
        &mut self,
        _: ListToolCatalog,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let mut out: Vec<(ToolSpec, ToolSource)> = self
            .tools
            .values()
            .map(|t| (t.spec(), t.source()))
            .collect();
        out.sort_by(|a, b| a.0.name.cmp(&b.0.name));
        out
    }
}

impl Message<HiddenGroups> for ToolRegistry {
    type Reply = HashSet<String>;

    async fn handle(
        &mut self,
        HiddenGroups(session): HiddenGroups,
        _: &mut Context<Self, Self::Reply>,
    ) -> HashSet<String> {
        CATEGORIES
            .iter()
            .filter(|c| self.is_group_hidden(session, c.id))
            .map(|c| c.id.to_owned())
            .collect()
    }
}

impl Message<HiddenTools> for ToolRegistry {
    type Reply = HashSet<String>;

    async fn handle(
        &mut self,
        HiddenTools(mut id): HiddenTools,
        _: &mut Context<Self, Self::Reply>,
    ) -> HashSet<String> {
        let mut out = HashSet::new();
        loop {
            if let Some(h) = self.hidden.get(&id) {
                out.extend(h.iter().cloned());
            }
            match self.parents.get(&id) {
                Some(p) => id = *p,
                None => return out,
            }
        }
    }
}

/// Wrapper exposing a displaced or colliding MCP tool under `<server>__<remote>`
/// while delegating execution and metadata to the underlying tool until
/// [`crate::mcp::Mcp`] re-registers it directly under the prefixed name.
struct PrefixedMcpTool {
    inner: DynTool,
    name: String,
}

impl crate::ErasedTool for PrefixedMcpTool {
    fn spec(&self) -> ToolSpec {
        let mut spec = self.inner.spec();
        spec.name = self.name.clone();
        spec
    }

    fn spec_for_session(&self, session: Option<SessionId>) -> ToolSpec {
        let mut spec = self.inner.spec_for_session(session);
        spec.name = self.name.clone();
        spec
    }

    fn source(&self) -> ToolSource {
        self.inner.source()
    }

    fn origin(&self) -> String {
        self.inner.origin()
    }

    fn consumes_secrets(&self) -> bool {
        self.inner.consumes_secrets()
    }

    fn promotable(&self) -> bool {
        self.inner.promotable()
    }

    fn credentialed(&self, session: SessionId, args: &serde_json::Value) -> bool {
        self.inner.credentialed(session, args)
    }

    fn risk_for(&self, session: SessionId, base: Risk, args: &serde_json::Value) -> Risk {
        self.inner.risk_for(session, base, args)
    }

    fn approved_by_card(&self) -> bool {
        self.inner.approved_by_card()
    }

    fn human_only(&self) -> bool {
        self.inner.human_only()
    }

    fn human_only_for(&self, args: &serde_json::Value) -> bool {
        self.inner.human_only_for(args)
    }

    fn human_only_for_session(&self, session: Option<SessionId>, args: &serde_json::Value) -> bool {
        self.inner.human_only_for_session(session, args)
    }

    fn approval_preview(
        &self,
        args: &serde_json::Value,
        cx: PreviewCx,
    ) -> futures::future::BoxFuture<
        '_,
        anyhow::Result<Option<serde_json::Map<String, serde_json::Value>>>,
    > {
        self.inner.approval_preview(args, cx)
    }

    fn call(
        &self,
        args: serde_json::Value,
        cx: ToolCx,
    ) -> futures::future::BoxFuture<'_, anyhow::Result<ToolOutput>> {
        self.inner.call(args, cx)
    }
}

impl ToolRegistry {
    /// Relocate an MCP tool from `server` under `<server>__<bare>` when `bare`
    /// is owned by a non-MCP tool. Skips if `bare` is already prefixed for
    /// `server` or if the prefixed slot is itself owned by a non-MCP tool.
    fn park_mcp_prefixed(&mut self, server: &str, bare: &str, tool: DynTool) {
        let prefix = format!("{server}__");
        if bare.starts_with(&prefix) {
            return;
        }
        let prefixed = format!("{prefix}{bare}");
        if self
            .tools
            .get(&prefixed)
            .is_some_and(|existing| !existing.source().is_mcp())
        {
            tracing::warn!(
                tool = %prefixed,
                server = %server,
                "prefixed MCP tool name also held by non-MCP tool; skipped"
            );
            return;
        }
        tracing::info!(
            tool = %prefixed,
            server = %server,
            "relocated MCP tool under prefixed name"
        );
        self.validators.remove(&prefixed);
        self.tools.insert(
            prefixed.clone(),
            Arc::new(PrefixedMcpTool {
                inner: tool,
                name: prefixed,
            }),
        );
    }

    /// Notify the attached [`crate::mcp::Mcp`] actor to re-run registration
    /// without ever awaiting `Mcp` inside this mailbox (preventing deadlock).
    fn notify_mcp_reregister(&self) {
        let Some(mcp) = self.mcp.as_ref().and_then(WeakActorRef::upgrade) else {
            return;
        };
        if mcp.tell(crate::mcp::ReRegister).try_send().is_err() {
            tokio::spawn(async move {
                let _ = mcp.tell(crate::mcp::ReRegister).await;
            });
        }
    }
}

impl Message<RegisterTool> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: RegisterTool, _: &mut Context<Self, Self::Reply>) {
        let name = m.0.spec().name;
        if let ToolSource::Mcp { server, .. } = m.0.source() {
            if self
                .tools
                .get(&name)
                .is_some_and(|existing| !existing.source().is_mcp())
            {
                tracing::warn!(
                    tool = %name,
                    server = %server,
                    "refusing to overwrite non-MCP tool with MCP tool"
                );
                self.park_mcp_prefixed(&server, &name, m.0);
                self.notify_mcp_reregister();
                return;
            }
            tracing::info!(tool = %name, "registered tool");
            self.validators.remove(&name);
            self.tools.insert(name, m.0);
            return;
        }

        tracing::info!(tool = %name, "registered tool");
        self.validators.remove(&name);
        let displaced = self.tools.insert(name.clone(), m.0);
        if let Some(displaced) = displaced
            && let ToolSource::Mcp { server, .. } = displaced.source()
        {
            tracing::info!(
                tool = %name,
                server = %server,
                "non-MCP tool displaced MCP tool; relocating MCP tool to prefixed name"
            );
            self.park_mcp_prefixed(&server, &name, displaced);
            self.notify_mcp_reregister();
        }
    }
}

impl Message<UnregisterTool> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: UnregisterTool, _: &mut Context<Self, Self::Reply>) {
        if self.tools.remove(&m.0).is_some() {
            self.validators.remove(&m.0);
            tracing::info!(tool = %m.0, "unregistered tool");
        }
    }
}

impl Message<AttachMcp> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: AttachMcp, _: &mut Context<Self, Self::Reply>) {
        self.mcp = Some(m.0);
    }
}

impl Message<NonMcpToolNames> for ToolRegistry {
    type Reply = HashSet<String>;

    async fn handle(
        &mut self,
        _: NonMcpToolNames,
        _: &mut Context<Self, Self::Reply>,
    ) -> HashSet<String> {
        self.tools
            .iter()
            .filter(|(_, t)| !t.source().is_mcp())
            .map(|(name, _)| name.clone())
            .collect()
    }
}

impl Message<PruneMcpTools> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: PruneMcpTools, _: &mut Context<Self, Self::Reply>) {
        let stale: Vec<String> = self
            .tools
            .iter()
            .filter(|(name, tool)| tool.source().is_mcp() && !m.0.contains(*name))
            .map(|(name, _)| name.clone())
            .collect();
        for name in stale {
            self.tools.remove(&name);
            self.validators.remove(&name);
            tracing::info!(tool = %name, "unregistered mcp tool");
        }
    }
}

impl Message<UnregisterMcpServer> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: UnregisterMcpServer, _: &mut Context<Self, Self::Reply>) {
        let stale: Vec<String> = self
            .tools
            .iter()
            .filter(|(_, tool)| {
                matches!(tool.source(), ToolSource::Mcp { server, .. } if server == m.0)
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in stale {
            self.tools.remove(&name);
            self.validators.remove(&name);
            tracing::info!(tool = %name, server = %m.0, "unregistered mcp tool");
        }
    }
}

impl Message<ToolSourceOf> for ToolRegistry {
    type Reply = Option<ToolSource>;

    async fn handle(
        &mut self,
        m: ToolSourceOf,
        _: &mut Context<Self, Self::Reply>,
    ) -> Option<ToolSource> {
        self.tools.get(&m.0).map(|t| t.source())
    }
}

impl Message<RegisterActivity> for ToolRegistry {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: RegisterActivity,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        {
            let running = lock(&self.untracked);
            for a in running.values() {
                a.adopt(&m.0);
            }
            tracing::info!(adopted = running.len(), "registered activity supervisor");
        }
        self.activity = Some(m.0.clone());
        // Jobs never asks back into this actor, so awaiting it here cannot deadlock.
        let Some(jobs) = self.jobs_actor() else {
            return Err("jobs actor not running: job coverage uncertified".into());
        };
        jobs.ask(InstallActivity(m.0))
            .await
            .map(drop)
            .map_err(|e| format!("jobs actor did not install the activity sink: {e}"))
    }
}

impl Message<InstallJournal> for ToolRegistry {
    type Reply = ();

    /// 109 §3.3 step 6: keep the journal for [`invoke`] and hand the same
    /// handle to the jobs, approval and ask actors (none of them asks back
    /// into this actor, so awaiting them cannot deadlock). An actor that is
    /// not running simply keeps its `NoopJournal`.
    async fn handle(&mut self, m: InstallJournal, _: &mut Context<Self, Self::Reply>) {
        self.journal = m.0.clone();
        *lock(&JOURNAL) = m.0.clone();
        if let Some(jobs) = self.jobs_actor() {
            let _ = jobs.ask(InstallJournal(m.0.clone())).await;
        }
        if let Ok(Some(approval)) = ActorRef::<Approval>::lookup(APPROVAL_ACTOR) {
            let _ = approval.ask(InstallJournal(m.0.clone())).await;
        }
        if let Ok(Some(ask)) = ActorRef::<AskUser>::lookup(ASK_ACTOR) {
            let _ = ask.ask(InstallJournal(m.0)).await;
        }
        tracing::info!("109: journal installed");
    }
}

/// 109 §6.1: the installed journal, for the human-wait tools other crates
/// register (`desktop_handoff`, `secret_request*`, `send_message`), which
/// receive no [`InstallJournal`] of their own. [`NoopJournal`] before the
/// install.
static JOURNAL: std::sync::LazyLock<Mutex<Arc<dyn Journal>>> =
    std::sync::LazyLock::new(|| Mutex::new(Arc::new(crate::NoopJournal)));

/// The journal [`InstallJournal`] installed last ([`NoopJournal`] until then).
pub fn journal() -> Arc<dyn Journal> {
    lock(&JOURNAL).clone()
}

/// 109 §6.2 (`Republish`): the pending `questions` row of a human-wait call
/// the resume path is about to re-invoke, by `(session, call_id)`. The tool
/// body takes it with [`take_republish`] and re-arms that question — same id,
/// remaining deadline — instead of raising a new one.
static REPUBLISH: std::sync::LazyLock<Mutex<HashMap<(SessionId, String), QuestionRow>>> =
    std::sync::LazyLock::new(Default::default);

/// Hand the row of `(row.session, row.tool_call_id)` to its next invocation.
pub fn republish(row: QuestionRow) {
    if let Some(call) = row.tool_call_id.clone() {
        lock(&REPUBLISH).insert((row.session, call), row);
    }
}

/// The row [`republish`] left for this call, if any; taken once.
pub fn take_republish(session: SessionId, call_id: &str) -> Option<QuestionRow> {
    lock(&REPUBLISH).remove(&(session, call_id.to_owned()))
}

impl Message<ActivityRecipient> for ToolRegistry {
    type Reply = Option<ActivitySink>;

    async fn handle(
        &mut self,
        _: ActivityRecipient,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.activity.clone()
    }
}

impl Message<RegisterPrompt> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: RegisterPrompt, _: &mut Context<Self, Self::Reply>) {
        tracing::info!(
            plugin = m.plugin,
            chars = m.text.len(),
            "registered prompt block"
        );
        self.prompts.insert(m.plugin, m.text);
    }
}

impl Message<RegisterFenceChecker> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: RegisterFenceChecker, _: &mut Context<Self, Self::Reply>) {
        tracing::info!(lang = %m.lang, "registered fence checker");
        self.fence_checkers.insert(m.lang, m.checker);
    }
}

/// Runs off the actor: a checker may spend seconds in a helper process and
/// the registry must keep serving tool calls meanwhile.
impl Message<CheckFence> for ToolRegistry {
    type Reply = DelegatedReply<Option<Result<Vec<FenceError>, String>>>;

    async fn handle(&mut self, m: CheckFence, ctx: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let Some(checker) = self.fence_checkers.get(&m.lang).cloned() else {
            tx.send(None);
            return reply;
        };
        tokio::spawn(async move {
            tx.send(Some(checker.check(&m.body).await));
        });
        reply
    }
}

impl Message<UnregisterPrompt> for ToolRegistry {
    type Reply = ();

    async fn handle(&mut self, m: UnregisterPrompt, _: &mut Context<Self, Self::Reply>) {
        if self.prompts.remove(m.0).is_some() {
            tracing::info!(plugin = m.0, "unregistered prompt block");
        }
    }
}

impl Message<ListPrompts> for ToolRegistry {
    type Reply = Vec<(&'static str, String)>;

    async fn handle(
        &mut self,
        _: ListPrompts,
        _: &mut Context<Self, Self::Reply>,
    ) -> Vec<(&'static str, String)> {
        self.prompts.iter().map(|(p, b)| (*p, b.clone())).collect()
    }
}

impl Message<Invoke> for ToolRegistry {
    type Reply = DelegatedReply<ToolOutput>;

    async fn handle(
        &mut self,
        Invoke(call): Invoke,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.invoke(call, false, None, ctx)
    }
}

impl Message<HarnessInvoke> for ToolRegistry {
    type Reply = DelegatedReply<ToolOutput>;

    async fn handle(
        &mut self,
        HarnessInvoke(call): HarnessInvoke,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.invoke(call, true, None, ctx)
    }
}

impl Message<InvokeHumanOnly> for ToolRegistry {
    type Reply = DelegatedReply<ToolOutput>;

    async fn handle(
        &mut self,
        InvokeHumanOnly { call, requester }: InvokeHumanOnly,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.invoke(call, false, Some(requester), ctx)
    }
}

impl Message<InvokeMcpApp> for ToolRegistry {
    type Reply = DelegatedReply<ToolOutput>;

    async fn handle(
        &mut self,
        m: InvokeMcpApp,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };

        // Design 246 §4: untrusted MCP App views may never pass secret or env_file placeholders.
        if crate::mcp::apps::contains_secret_placeholder(&m.args) {
            tx.send(ToolOutput::err(
                "denied: MCP App arguments may not contain secret or env_file placeholders",
            ));
            return reply;
        }

        // Verify tool exists, belongs strictly to `m.server`, is app-callable, and is not hidden
        // or blocked by loadout / allowlist / env guards for this session.
        let Some(tool) = self.tools.get(&m.name).cloned() else {
            tx.send(ToolOutput::err(format!("unknown tool: {}", m.name)));
            return reply;
        };
        let same_server = matches!(
            tool.source(),
            ToolSource::Mcp { ref server, .. } if server == &m.server
        );
        if !same_server {
            tx.send(ToolOutput::err(format!(
                "denied: tool `{}` does not belong to MCP server `{}`",
                m.name, m.server
            )));
            return reply;
        }
        if !tool.app_callable() {
            tx.send(ToolOutput::err(format!(
                "denied: tool `{}` is not callable by MCP App",
                m.name
            )));
            return reply;
        }
        if self.is_hidden(m.session, &m.name) {
            let text = self
                .loadout_blocks_tool(m.session, &m.name)
                .unwrap_or_else(|| format!("unknown tool: {}", m.name));
            tx.send(ToolOutput::err(text));
            return reply;
        }

        let mut call = ToolCall {
            session: m.session,
            id: m.call_id,
            name: m.name,
            args: m.args,
            quiet: true,
        };
        if self.contact_scoped(call.session) {
            bound_for_contact(&call.name, &mut call.args);
        }
        let mut spec = tool.spec();
        let admitted = match self.admit(call.session, &call.name) {
            Ok(a) => a,
            Err(why) => {
                tx.send(communication::refused(&call.name, why));
                return reply;
            }
        };
        let mentions = mentions(&tool, &call.args);
        let secret_reads = self.secret_reads_for(&tool, &call.name, &call.args);
        if mentions || !secret_reads.is_empty() {
            tx.send(ToolOutput::err(
                "denied: MCP App arguments may not reference vault secrets",
            ));
            return reply;
        }
        spec.risk = call_risk(&tool, call.session, spec.risk, &call.args);
        if let Some(why) =
            self.internal_state_write(call.session, &call.name, spec.risk, &call.args)
        {
            tx.send(ToolOutput::err(why));
            return reply;
        }
        let forced = self.forced(
            call.session,
            &tool,
            &call.name,
            spec.risk,
            &call.args,
            &secret_reads,
        );
        let root_session = Some(self.root_session_of(call.session));
        let card = match self.gate(
            call.session,
            &call.name,
            spec.risk,
            mentions,
            &secret_reads,
            forced.as_ref(),
            &call.args,
        ) {
            Ok(a) => a.map(|approval| Card {
                approval,
                always_ask: self.always_with_args(
                    Some(call.session),
                    &call.name,
                    spec.risk,
                    forced.as_ref(),
                    Some(&call.args),
                ),
                secret_reads,
                root_session,
            }),
            Err(why) => {
                tx.send(ToolOutput::err(format!("{}: {why}", call.name)));
                return reply;
            }
        };

        // Design 246 §4: at most 1 pending approval card at a time per `(session, view_call_id)`.
        let approval_permit = if card.is_some() {
            match crate::mcp::apps::McpAppRateLimiter::global()
                .try_acquire_approval(call.session, &m.view_call_id)
            {
                Ok(p) => Some(p),
                Err(why) => {
                    tx.send(ToolOutput::err(why));
                    return reply;
                }
            }
        } else {
            None
        };

        let brokered: DynTool = Arc::new(Brokered {
            inner: tool,
            requester: format!("MCP App · {}", m.server),
        });
        let promote_after = self.promote_after.get(&call.session).copied();
        self.dispatch(
            brokered,
            spec,
            call,
            card,
            admitted,
            promote_after,
            move |out| {
                drop(approval_permit);
                tx.send(out);
            },
        );
        reply
    }
}

impl Message<CheckMcpServerAdmitted> for ToolRegistry {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: CheckMcpServerAdmitted,
        _: &mut Context<Self, Self::Reply>,
    ) -> Result<(), String> {
        if let Some(why) = session_env_paused(m.session) {
            return Err(format!("denied: {why}"));
        }
        if crate::spawn_wrap::session_is_guarded(m.session)
            && !crate::spawn_wrap::session_unhides_mcp_server(m.session, &m.server)
        {
            return Err(format!(
                "denied: MCP server `{}` is not granted by active environments",
                m.server
            ));
        }
        if self.policy.action(Risk::ReadOnly) == PolicyAction::Deny {
            return Err("denied by policy".to_owned());
        }
        let server_tools: Vec<String> = self
            .tools
            .iter()
            .filter(|(_, t)| matches!(t.source(), ToolSource::Mcp { ref server, .. } if server == &m.server))
            .map(|(name, _)| name.clone())
            .collect();
        if !server_tools.is_empty()
            && server_tools
                .iter()
                .all(|name| self.is_hidden(m.session, name))
        {
            return Err(format!(
                "denied: MCP server `{}` is hidden or blocked for this session",
                m.server
            ));
        }
        Ok(())
    }
}

impl ToolRegistry {
    /// [`Invoke`] and, with `harness`, [`HarnessInvoke`] (206: the builtin switch skipped);
    /// with `requester`, [`InvokeHumanOnly`] (the policy is the tool's, its card human-only).
    fn invoke(
        &mut self,
        mut call: ToolCall,
        harness: bool,
        requester: Option<String>,
        ctx: &mut Context<Self, DelegatedReply<ToolOutput>>,
    ) -> DelegatedReply<ToolOutput> {
        let (reply, tx) = ctx.reply_sender();
        let Some(tx) = tx else { return reply };
        let Some(tool) = self.visible(call.session, &call.name, harness) else {
            // 245: a tool blocked by a session `ask:` override or profile loadout is refused at
            // dispatch with an explicit reason (off vs on-request). 206: a builtin the user
            // switched off says so.
            let text = if !harness
                && let Some(reason) = self.session_ask_refusal(call.session, &call.name)
            {
                reason
            } else if !harness
                && let Some(reason) = self.loadout_blocks_tool(call.session, &call.name)
            {
                reason
            } else if harness
                || self.mcp_hidden(call.session, &call.name)
                || !self.allowlist_admits(call.session, &call.name)
                || !self.builtin_switched(call.session, &call.name)
            {
                format!("unknown tool: {}", call.name)
            } else {
                format!("{} is turned off (Settings > Tools > Builtins)", call.name)
            };
            tx.send(ToolOutput::err(text));
            return reply;
        };
        if self.contact_scoped(call.session) {
            bound_for_contact(&call.name, &mut call.args);
        }
        let mut spec = tool.spec();
        // Availability before permission (50 §0.5): a gated tool that is off
        // does not exist for this session, so no approval card is ever shown.
        let admitted = match self.admit(call.session, &call.name) {
            Ok(a) => a,
            Err(why) => {
                tx.send(communication::refused(&call.name, why));
                return reply;
            }
        };
        let mentions = mentions(&tool, &call.args);
        let secret_reads = self.secret_reads_for(&tool, &call.name, &call.args);
        // 209 D14: the approval card and the gate both see the call's risk.
        spec.risk = call_risk(&tool, call.session, spec.risk, &call.args);
        if let Some(why) =
            self.internal_state_write(call.session, &call.name, spec.risk, &call.args)
        {
            tx.send(ToolOutput::err(why));
            return reply;
        }
        // 232 (owner decision 2026-12-04): validate any explicit `env` names on process-spawning
        // tools before raising an approval card so unknown/inactive env names fail immediately
        // with a clear error listing the session's active environments.
        if crate::guard_gate::is_process_env_tool(&call.name) {
            let requested = crate::spawn_wrap::extract_env_names_from_json(&call.args);
            if !requested.is_empty() {
                let cached = crate::spawn_wrap::cached_session_overlay(call.session);
                if (cached.is_some() || crate::spawn_wrap::env_overlay().is_none())
                    && let Err(msg) =
                        crate::spawn_wrap::validate_requested_envs(cached.as_ref(), &requested)
                {
                    tx.send(ToolOutput::err(format!("{}: {msg}", call.name)));
                    return reply;
                }
            }
        }
        let forced = self.forced(
            call.session,
            &tool,
            &call.name,
            spec.risk,
            &call.args,
            &secret_reads,
        );
        let root_session = Some(self.root_session_of(call.session));
        let card = match self.gate(
            call.session,
            &call.name,
            spec.risk,
            mentions,
            &secret_reads,
            forced.as_ref(),
            &call.args,
        ) {
            Ok(a) => a.map(|approval| Card {
                approval,
                always_ask: self.always_with_args(
                    Some(call.session),
                    &call.name,
                    spec.risk,
                    forced.as_ref(),
                    Some(&call.args),
                ),
                secret_reads,
                root_session,
            }),
            Err(why) => {
                tx.send(ToolOutput::err(format!("{}: {why}", call.name)));
                return reply;
            }
        };
        let tool: DynTool = match requester {
            Some(requester) => Arc::new(Brokered {
                inner: tool,
                requester,
            }),
            None => tool,
        };
        let promote_after = self.promote_after.get(&call.session).copied();
        self.dispatch(
            tool,
            spec,
            call,
            card,
            admitted,
            promote_after,
            move |out| tx.send(out),
        );
        reply
    }
}

/// [`InvokeHumanOnly`]'s view of a tool, applied after the gate: the same tool, but its approval
/// card is human-only and names the requester.
struct Brokered {
    inner: DynTool,
    requester: String,
}

impl crate::ErasedTool for Brokered {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }
    fn spec_for_session(&self, session: Option<SessionId>) -> ToolSpec {
        self.inner.spec_for_session(session)
    }
    fn source(&self) -> ToolSource {
        self.inner.source()
    }
    fn origin(&self) -> String {
        self.inner.origin()
    }
    fn consumes_secrets(&self) -> bool {
        self.inner.consumes_secrets()
    }
    fn promotable(&self) -> bool {
        self.inner.promotable()
    }
    fn credentialed(&self, session: SessionId, args: &serde_json::Value) -> bool {
        self.inner.credentialed(session, args)
    }
    fn risk_for(&self, session: SessionId, base: Risk, args: &serde_json::Value) -> Risk {
        self.inner.risk_for(session, base, args)
    }
    fn approved_by_card(&self) -> bool {
        self.inner.approved_by_card()
    }
    fn human_only(&self) -> bool {
        true
    }
    fn approval_preview(
        &self,
        args: &serde_json::Value,
        cx: PreviewCx,
    ) -> futures::future::BoxFuture<
        '_,
        anyhow::Result<Option<serde_json::Map<String, serde_json::Value>>>,
    > {
        let inner = self.inner.approval_preview(args, cx);
        let line = format!("{} wants to run {}", self.requester, self.inner.spec().name);
        Box::pin(async move {
            let mut extra = inner.await?.unwrap_or_default();
            extra.insert("requested_by".into(), line.into());
            Ok(Some(extra))
        })
    }
    fn call(
        &self,
        args: serde_json::Value,
        cx: ToolCx,
    ) -> futures::future::BoxFuture<'_, anyhow::Result<ToolOutput>> {
        self.inner.call(args, cx)
    }
}

/// 183 Z4-R1: per-call bounds on the web tools in a contact session, so one contact message
/// cannot spend the owner's crawl or search quota: `(tool, argument, max)`. Set where absent
/// too (the owner's defaults may be larger); a value that is not a whole number takes the max.
const CONTACT_WEB_BOUNDS: &[(&str, &str, u64)] = &[
    ("crawl", "limit", 20),
    ("crawl", "max_depth", 2),
    ("map_site", "limit", 200),
    ("search_web", "limit", 8),
    ("search_web", "read", 5),
];

fn bound_for_contact(name: &str, args: &mut serde_json::Value) {
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    for (_, key, max) in CONTACT_WEB_BOUNDS.iter().filter(|(t, ..)| *t == name) {
        let v = obj
            .get(*key)
            .and_then(serde_json::Value::as_u64)
            .map_or(*max, |v| v.min(*max));
        obj.insert((*key).into(), v.into());
    }
}

/// True iff `r` is an external secret read for the exact `(a.backend, a.conn)` pair.
fn secret_read_matches_external(
    r: &crate::secrets::SecretReadRef,
    a: &crate::secrets::ExternalAccess,
) -> bool {
    use crate::secrets::SecretSourceKind;
    if r.conn.as_deref() != Some(a.conn.as_str()) {
        return false;
    }
    let backend_ok = match r.source {
        SecretSourceKind::Vault => false,
        SecretSourceKind::Bw => a.backend == "bw",
        SecretSourceKind::Aws => a.backend == "aws",
        SecretSourceKind::External => a.backend != "bw" && a.backend != "aws",
    };
    backend_ok
        && r.id
            .strip_prefix(a.backend)
            .and_then(|rest| rest.strip_prefix('/'))
            .and_then(|rest| rest.strip_prefix(a.conn.as_str()))
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The gate's secret input: a placeholder in `args` counts only for a tool
/// that consumes it ([`crate::ErasedTool::consumes_secrets`]); for one that
/// stores its arguments as data the placeholder is the data.
fn mentions(tool: &DynTool, args: &serde_json::Value) -> bool {
    tool.consumes_secrets() && crate::secrets::mentions(args)
}

/// The risk one call is gated at (209 D14, §9): a tool's per-call risk
/// ([`crate::ErasedTool::risk_for`]) may escalate above its static risk, and
/// a credentialed call ([`crate::ErasedTool::credentialed`]) is at least
/// `Mutating`, so the cap check and the policy both see it.
fn call_risk(tool: &DynTool, session: SessionId, risk: Risk, args: &serde_json::Value) -> Risk {
    let risk = tool.risk_for(session, risk, args);
    if risk < Risk::Mutating && tool.credentialed(session, args) {
        Risk::Mutating
    } else {
        risk
    }
}

/// The binding an app holds a tool to: sha256 hex over the canonical JSON
/// of `{name, schema, origin}` ([`crate::ErasedTool::origin`]). Private so
/// nothing outside this actor can recompute it from display data. Object
/// keys are sorted at every depth before hashing (arrays keep their order,
/// `required`/`enum` are positional): the unified feature graph turns on
/// `serde_json/preserve_order`, so an MCP server re-sending the same schema
/// with keys in a different order must still hash equal.
fn identity(tool: &DynTool, spec: &ToolSpec) -> String {
    let mut canon = serde_json::json!({
        "name": spec.name,
        "schema": spec.schema,
        "origin": tool.origin(),
    });
    canon.sort_all_objects();
    platform::sha256::hex(canon.to_string().as_bytes())
}

/// One pre-registration invocation's slot in `ToolRegistry::untracked`;
/// released when the invocation task ends, however it ends.
struct Held {
    map: Arc<Mutex<HashMap<OperationId, Activity>>>,
    activity: Activity,
}

impl Drop for Held {
    fn drop(&mut self) {
        lock(&self.map).remove(&self.activity.id());
    }
}

/// Approval, secret expansion and the tool body, all under `activity`'s scope
/// so nested work can read [`activity::current`]. Returns only once the tool
/// body has actually stopped (returned, failed or panicked). `admitted` is
/// the communication admission for a gated tool: re-checked once approval
/// has resolved, before anything is expanded or dispatched (50 §8). `gate`
/// is the caller's execution bound: an approval wait, and the body of a tool
/// that is itself a human wait (`ask_user`), run suspended, and nothing of
/// the body runs before the suspension resumed. `promote_after` (145 §0.4):
/// a promotable body still running after it is handed to `Jobs` as a
/// promoted job and the call returns a `{job}` stub. `inflight` holds the
/// call's token while the body runs inline ([`CancelCalls`]).
// Every argument is a distinct per-call input; a bundling struct would only be built at the one call site.
#[allow(clippy::too_many_arguments)]
async fn invoke(
    tool: DynTool,
    spec: ToolSpec,
    mut call: ToolCall,
    card: Option<Card>,
    admitted: Option<Admitted>,
    activity: Activity,
    gate: Option<Arc<dyn ExecutionGate>>,
    resources: Arc<SessionResources>,
    journal: Arc<dyn Journal>,
    jobs: Option<ActorRef<Jobs>>,
    promote_after: Option<Duration>,
    inflight: Arc<Mutex<HashMap<(SessionId, String), CancellationToken>>>,
    lan: bool,
    data_dir: Option<PathBuf>,
    setup_guard_dirs: Vec<PathBuf>,
) -> ToolOutput {
    let session = call.session;
    let call_id = call.id.clone();
    // 232 §17.1 H1/H2/H4: enforce in-daemon filesystem, network, browser-proxy, and
    // host-automation gates for guarded sessions before approval cards or execution.
    let fetched_overlay = match crate::spawn_wrap::fetch_session_overlay(session).await {
        Ok(ov) => ov,
        Err(e) => {
            return ToolOutput::err(format!("{}: environment overlay error: {e:#}", spec.name));
        }
    };
    if crate::guard_gate::is_process_env_tool(&spec.name) {
        let requested = crate::spawn_wrap::extract_env_names_from_json(&call.args);
        if !requested.is_empty()
            && let Err(msg) =
                crate::spawn_wrap::validate_requested_envs(fetched_overlay.as_ref(), &requested)
        {
            return ToolOutput::err(format!("{}: {msg}", spec.name));
        }
    }
    let guard_overlay = fetched_overlay.filter(|o| o.guarded);
    if let Some(ov) = &guard_overlay
        && let Err(why) =
            crate::guard_gate::check_call(session, &spec.name, &call.args, ov, data_dir.as_deref())
    {
        return ToolOutput::err(why);
    }
    let filter_args = if guard_overlay.is_some() && matches!(spec.name.as_str(), "grep" | "glob") {
        Some(call.args.clone())
    } else {
        None
    };
    let suspend = || gate.as_ref().and_then(|g| g.suspend(session));
    let mut approved = None;
    let mut approved_call_meta = None;
    if let Some(Card {
        approval,
        always_ask,
        secret_reads,
        root_session,
    }) = card
    {
        // 210 §7.3: the tool's own card details (`share_publish`: the exact URL) join the args
        // the card shows; `call` keeps the model's args. A refusal here raises no card.
        let mut args = call.args.clone();
        let preview = PreviewCx {
            session,
            call_id: call_id.clone(),
        };
        match tool.approval_preview(&call.args, preview).await {
            Ok(Some(extra)) => {
                if let Some(o) = args.as_object_mut() {
                    o.extend(extra);
                }
            }
            Ok(None) => {}
            Err(e) => return ToolOutput::err(format!("{}: {e:#}", spec.name)),
        }
        let req = RequestApproval {
            session: call.session,
            tool: spec.name.clone(),
            args,
            risk: spec.risk,
            call_id: Some(call_id.clone()),
            always_ask,
            secret_reads,
            root_session,
        };
        let suspended = suspend();
        let human_only = tool.human_only_for_session(Some(session), &call.args);
        let answer = if human_only {
            approval
                .ask(RequestHumanOnly(req))
                .await
                .map_err(|e| e.to_string())
        } else {
            approval.ask(req).await.map_err(|e| e.to_string())
        };
        match answer {
            Ok(r) if r.decision == Decision::Allow => {
                approved = Some(crate::approval::Approved {
                    id: r.id,
                    surface: if human_only { "owner" } else { "human" },
                });
                approved_call_meta = Some(crate::approval::ApprovedCall {
                    session,
                    tool: spec.name.clone(),
                    args: call.args.clone(),
                });
            }
            // Denied / timed out / unavailable: the suspension drops
            // unresumed and nothing runs.
            // 207: left to the agent (Attention dismiss): not run.
            Ok(r) if r.dismissed => {
                return ToolOutput::err(format!(
                    "{}: not run — the user left this call to you without approving it. Do not retry it as is; find a way that needs no approval, or say in your reply why it is needed.",
                    spec.name
                ));
            }
            Ok(r) if r.timed_out => {
                return ToolOutput::err(format!("{}: approval timed out", spec.name));
            }
            Ok(r) => match r.reason.as_deref().filter(|s| !s.is_empty()) {
                Some(reason) => {
                    return ToolOutput::err(format!("{}: denied by user ({reason})", spec.name));
                }
                None => return ToolOutput::err(format!("{}: denied by user", spec.name)),
            },
            Err(e) => return ToolOutput::err(format!("{}: approval unavailable: {e}", spec.name)),
        }
        if let Some(s) = suspended
            && !s.resume().await
        {
            return ToolOutput::err(format!("{}: cancelled before it ran", spec.name));
        }
    }
    // The approval may have taken minutes; the route it was asked for may be
    // gone. A revoked generation stays revoked even if the switch is on again.
    if admitted.as_ref().is_some_and(|a| !a.live()) {
        return communication::refused(&spec.name, communication::Disabled::Revoked);
    }
    // Placeholders become values after the gate (the approval card showed the
    // placeholder) and before the tool; an unknown name fails the whole call.
    // A tool that stores its arguments as an artifact keeps them literal.
    // 221 §3.3: external references are fetched first (a network call, after the
    // approval); `fetched` is dropped, zeroized, before the tool's output exists.
    if tool.consumes_secrets() {
        let cx = crate::secrets::ResolveCx {
            session,
            call_id: call_id.clone(),
            allow_interactive_unlock: true,
        };
        let fetched = match crate::secrets::resolve_external(&call.args, cx).await {
            Ok(f) => f,
            Err(e) => return ToolOutput::err(e),
        };
        if let Err(e) = crate::secrets::expand_with(&mut call.args, &fetched) {
            return ToolOutput::err(e);
        }
        // Re-check guard rules after secret expansion so placeholders cannot smuggle a
        // denied path or URL past the pre-approval check.
        if !setup_guard_dirs.is_empty()
            && let Err(why) = crate::guard_gate::check_setup_data_dir_write(
                session,
                &spec.name,
                spec.risk,
                matches!(tool.source(), ToolSource::Native { .. }),
                &call.args,
                &setup_guard_dirs,
            )
        {
            return ToolOutput::err(why);
        }
        if let Some(ov) = &guard_overlay
            && let Err(why) = crate::guard_gate::check_call(
                session,
                &spec.name,
                &call.args,
                ov,
                data_dir.as_deref(),
            )
        {
            return ToolOutput::err(why);
        }
    }
    let cancel = CancellationToken::new();
    let promote_after = promote_after.filter(|_| tool.promotable());
    let cx = ToolCx {
        session: call.session,
        call_id: call.id,
        quiet: call.quiet,
        resources,
        cancel: cancel.clone(),
        promote_after,
    };
    // A tool whose whole body is a human wait executes nothing bounded; the
    // suspension ends with the body (the next call in the batch, or the
    // model, resumes under the caller's own accounting).
    let waiting = (spec.name == <AskUserTool as crate::Tool>::NAME)
        .then(suspend)
        .flatten();
    // 109 §3.3 step 6: the gate resolved and nothing can refuse the call any
    // more; from here its effect is unknown to a restart, so the journal says
    // `started` before the body runs.
    journal.call_started(session, &call_id).await;
    // Own task so a panicking tool is an error output, not a dead registry.
    // Task-locals do not cross `spawn`: re-enter the scopes on the spawned
    // future, so the body sees `current()` (a panic there marks the operation
    // unknown), a gated tool reads *this* admission at dispatch rather than
    // a fresh generation minted by an off→on since the check above (50 §8),
    // and the web tools read the session's `egress::lan()`.
    let effective_lan = lan
        && !guard_overlay
            .as_ref()
            .is_some_and(|ov| crate::guard_gate::effective_fence(ov) != access_rules::Fence::Open);
    let body = activity.scope(communication::scope(
        admitted,
        crate::egress::scope(
            effective_lan,
            crate::approval::approved_call_scope(approved, approved_call_meta, async move {
                // 254 P1: a tool may spawn (shell, start, git, ssh, an MCP server …): it runs in the user's
                // login environment, so a call in the first moments of an engine the desktop started without
                // the login shell waits for the background capture. Open at once otherwise.
                platform::env::login_env_ready().await;
                tool.call(call.args, cx).await
            }),
        ),
    ));
    let key = (session, call_id.clone());
    lock(&inflight).insert(key.clone(), cancel.clone());
    let mut handle = tokio::spawn(body);
    let name = spec.name;
    let finished = |r: Result<anyhow::Result<ToolOutput>, tokio::task::JoinError>| match r {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => ToolOutput::err(format!("{name}: {e:#}")),
        Err(e) => ToolOutput::err(format!("{name}: tool panicked: {e}")),
    };
    // Promotion (145 §0.4): a promotable body still running after the delay,
    // with a `Jobs` actor to adopt it. Its token leaves `inflight` first — a
    // turn cancel after this is not the job's business.
    let mut out = match promote_after {
        Some(after) => match tokio::time::timeout(after, &mut handle).await {
            Ok(r) => finished(r),
            Err(_) => match jobs.or_else(|| ActorRef::<Jobs>::lookup(JOBS_ACTOR).ok().flatten()) {
                Some(jobs) => {
                    lock(&inflight).remove(&key);
                    promote(
                        &jobs,
                        session,
                        call_id.clone(),
                        &name,
                        cancel,
                        handle,
                        after,
                    )
                    .await
                }
                None => finished(handle.await),
            },
        },
        None => finished(handle.await),
    };
    lock(&inflight).remove(&key);
    if let Some(w) = waiting {
        // Nothing runs after this in the invocation; resuming only puts the
        // batch's accounting back (a cancelled turn makes it a no-op).
        w.resume().await;
    }
    // 232 §17.1 H1 & §20.3: filter grep/glob results outside grants (or under deny_paths/data_dir).
    if let (Some(ov), Some(orig_args)) = (&guard_overlay, &filter_args) {
        crate::guard_gate::filter_output_with_data_dir(
            session,
            &name,
            orig_args,
            ov,
            data_dir.as_deref(),
            &mut out,
        );
    }
    // Every arm: an error string may echo the expanded args.
    crate::secrets::redact_output_for_session(session, &mut out);
    // 109 §3.3 step 7: the result row is per call, committed as it returns.
    journal.call_finished(session, &call_id, &out).await;
    out
}

/// 145 §0.4: hand a body that outlived `promote_after` to `Jobs` and answer
/// the call with the `{job}` stub. The job owns the body from here: dropping
/// its future (a `cancel_job`) aborts the task. An adoption the jobs actor
/// refused is an error output — the body was dropped with the message.
#[allow(clippy::too_many_arguments)]
async fn promote(
    jobs: &ActorRef<Jobs>,
    session: SessionId,
    call_id: String,
    tool: &str,
    cancel: CancellationToken,
    handle: tokio::task::JoinHandle<anyhow::Result<ToolOutput>>,
    after: Duration,
) -> ToolOutput {
    let after = u64::try_from(after.as_millis()).unwrap_or(u64::MAX);
    let work = Box::pin(async move {
        let _abort = AbortOnDrop(handle.abort_handle());
        handle
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("tool panicked: {e}")))
    });
    match jobs
        .ask(jobs::Adopt {
            session,
            call_id,
            tool: tool.to_owned(),
            cancel,
            work,
        })
        .await
    {
        Ok(id) => {
            let v = serde_json::json!({
                "job": id,
                "tool": tool,
                "promoted_after_ms": after,
                "note": "the result arrives later as <job_result>; do not wait or poll",
            });
            ToolOutput {
                content: v.to_string(),
                is_error: false,
                structured: Some(v),
                files: Vec::new(),
            }
        }
        Err(e) => ToolOutput::err(format!("{tool}: promotion failed: {e}")),
    }
}

/// Aborts the body's task when the adopted future is dropped unfinished.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The `tools` section, defaults when absent.
pub(crate) fn config(rt: &Runtime) -> anyhow::Result<ToolsConfig> {
    if rt.config.contains("tools") {
        rt.section("tools")
    } else {
        Ok(ToolsConfig::default())
    }
}

/// Drop a registered name whose actor is no longer alive: an actor whose
/// runtime went away is aborted without its `on_stop` unregistration, and
/// the stale entry would otherwise refuse every later `start` in the process
/// (test binaries run one runtime per test). A live actor is never displaced.
fn evict_dead<A: kameo::Actor>(name: &'static str) {
    if ActorRef::<A>::lookup(name)
        .ok()
        .flatten()
        .is_some_and(|a| !a.is_alive())
    {
        kameo::registry::ACTOR_REGISTRY
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(name);
    }
}

/// Spawn registry, approval and jobs actors and register builtins. Returns the
/// registry so the caller can attach further tool sources (MCP).
pub async fn start(rt: &Runtime) -> anyhow::Result<ActorRef<ToolRegistry>> {
    let cfg = config(rt)?;
    evict_dead::<Approval>(APPROVAL_ACTOR);
    evict_dead::<AskUser>(ASK_ACTOR);
    evict_dead::<Jobs>(JOBS_ACTOR);
    evict_dead::<ToolRegistry>(REGISTRY_ACTOR);

    let approval = Approval::spawn_with_mailbox(
        Approval::new(rt.clone(), Duration::from_secs(cfg.approval_timeout_secs)),
        runtime::subscriber_mailbox(),
    );
    approval.register(APPROVAL_ACTOR)?;
    let ask = AskUser::spawn_with_mailbox(
        AskUser::new(rt.clone(), Duration::from_secs(cfg.ask_timeout_secs)),
        runtime::subscriber_mailbox(),
    );
    ask.register(ASK_ACTOR)?;
    let jobs = jobs::start(
        rt,
        Duration::from_secs(cfg.job_grace_secs),
        Duration::from_secs(cfg.job_timeout_secs),
    )?;

    let pty_idle = Arc::new(AtomicU64::new(cfg.pty_idle_secs));
    let mut builtins: Vec<DynTool> = Vec::with_capacity(20);
    #[cfg(not(target_os = "ios"))]
    let shells = {
        let shell = shell::ShellTool::new(jobs.clone(), cfg.login_path);
        let shells = shell.shells();
        builtins.extend([
            Arc::new(shell) as DynTool,
            Arc::new(pty::StartTool::new(
                jobs.clone(),
                Arc::clone(&shells),
                Duration::from_secs(cfg.pty_ready_timeout_secs),
                Arc::clone(&pty_idle),
                cfg.pty_shell.clone(),
            )),
            Arc::new(pty::SendTool(jobs.clone())),
            Arc::new(pty::ScreenTool(jobs.clone())),
            Arc::new(pty::WaitTool(jobs.clone())),
        ]);
        shells
    };
    builtins.extend([
        Arc::new(jobs::JobsTool(jobs.clone())) as DynTool,
        Arc::new(jobs::CancelJobTool(jobs.clone())),
        Arc::new(reminder::RemindMeInTool {
            jobs: jobs.clone(),
            max_secs: cfg.reminder_max_secs,
        }),
        Arc::new(reminder::CancelReminderTool(jobs.clone())),
        Arc::new(fs::ReadFile),
        Arc::new(fs::WriteFile),
        Arc::new(crate::archive_read::ArchiveExtract),
        Arc::new(fs::ListDir),
        Arc::new(fs::Grep),
        Arc::new(glob::Glob),
        Arc::new(crate::identify::FileIdentify),
        Arc::new(edit::Edit),
        Arc::new(crate::text::MoveText),
        Arc::new(crate::text::CopyText),
        Arc::new(crate::text::Indent),
        Arc::new(crate::text::ClipTool),
        Arc::new(AskUserTool(ask)),
    ]);
    let registry = ToolRegistry::spawn_with_mailbox(
        ToolRegistry {
            tools: builtins.into_iter().map(|t| (t.spec().name, t)).collect(),
            validators: HashMap::new(),
            prompts: BTreeMap::new(),
            fence_checkers: HashMap::new(),
            policy: cfg.policy,
            approvals: cfg.approvals,
            approval_ux: cfg.approval_ux,
            pin: HashMap::new(),
            hidden: HashMap::new(),
            loadouts: HashMap::new(),
            hidden_epoch: 0,
            builtins_disabled: cfg.builtins.disabled.into_iter().collect(),
            categories: cfg.categories,
            // Trimmed as `SetAlwaysAsk` stores them, so a hand-edited `" shell"` still matches.
            always_ask: cfg
                .always_ask
                .iter()
                .map(|n| n.trim())
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .collect(),
            always_ask_session: HashMap::new(),
            always_ask_unreadable: HashSet::new(),
            session_secret_allow: HashMap::new(),
            parents: HashMap::new(),
            cap: HashMap::new(),
            cap_roots: HashSet::new(),
            turn_cap: HashMap::new(),
            allow_only: HashMap::new(),
            turn_allow_only: HashMap::new(),
            turn_deny: HashMap::new(),
            deny: HashMap::new(),
            no_lan: HashSet::new(),
            non_owner_thread: HashSet::new(),
            config_path: rt.data_dir.join("config.yaml"),
            resources: HashMap::new(),
            durable: SessionResources::durable_arc(&rt.data_dir),
            approval: None,
            jobs: Some(jobs),
            activity: None,
            untracked: Arc::default(),
            communication: None,
            mcp_access: None,
            mcp: None,
            gate: None,
            journal: Arc::new(NoopJournal),
            participants: Vec::new(),
            expected: Vec::new(),
            #[cfg(not(target_os = "ios"))]
            shells,
            close_timeout: CLOSE_TIMEOUT,
            pty_idle,
            promote_after: HashMap::new(),
            inflight: Arc::default(),
        },
        runtime::subscriber_mailbox(),
    );
    registry.register(REGISTRY_ACTOR)?;
    Ok(registry)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{Tool, ToolCall};

    struct Echo;

    #[async_trait::async_trait]
    impl Tool for Echo {
        const NAME: &'static str = "echo";
        const RISK: Risk = Risk::ReadOnly;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok("hi"))
        }
    }

    pub(crate) fn registry_with(
        tools: Vec<DynTool>,
        activity: Option<ActivitySink>,
        policy: Policy,
        approval: Option<ActorRef<Approval>>,
    ) -> ActorRef<ToolRegistry> {
        ToolRegistry::spawn(ToolRegistry {
            policy,
            approval,
            ..build(tools, activity)
        })
    }

    fn build(tools: Vec<DynTool>, activity: Option<ActivitySink>) -> ToolRegistry {
        ToolRegistry {
            tools: tools.into_iter().map(|t| (t.spec().name, t)).collect(),
            validators: HashMap::new(),
            prompts: BTreeMap::new(),
            fence_checkers: HashMap::new(),
            policy: Policy::default(),
            approvals: true,
            approval_ux: crate::ApprovalUxSettings::default(),
            pin: HashMap::new(),
            hidden: HashMap::new(),
            loadouts: HashMap::new(),
            hidden_epoch: 0,
            builtins_disabled: HashSet::new(),
            categories: ToolCategoriesConfig::default(),
            always_ask: HashSet::new(),
            always_ask_session: HashMap::new(),
            always_ask_unreadable: HashSet::new(),
            session_secret_allow: HashMap::new(),
            parents: HashMap::new(),
            cap: HashMap::new(),
            cap_roots: HashSet::new(),
            turn_cap: HashMap::new(),
            allow_only: HashMap::new(),
            turn_allow_only: HashMap::new(),
            turn_deny: HashMap::new(),
            deny: HashMap::new(),
            no_lan: HashSet::new(),
            non_owner_thread: HashSet::new(),
            config_path: PathBuf::new(),
            resources: HashMap::new(),
            durable: SessionResources::durable_arc(std::path::Path::new("/tmp")),
            approval: None,
            jobs: None,
            activity,
            untracked: Arc::default(),
            communication: None,
            mcp_access: None,
            mcp: None,
            gate: None,
            journal: Arc::new(NoopJournal),
            participants: Vec::new(),
            expected: Vec::new(),
            #[cfg(not(target_os = "ios"))]
            shells: Arc::default(),
            close_timeout: Duration::from_millis(100),
            pty_idle: Arc::default(),
            promote_after: HashMap::new(),
            inflight: Arc::default(),
        }
    }

    pub(crate) fn registry(
        tools: Vec<DynTool>,
        activity: Option<ActivitySink>,
    ) -> ActorRef<ToolRegistry> {
        ToolRegistry::spawn(build(tools, activity))
    }

    fn call(name: &str, s: SessionId) -> ToolCall {
        ToolCall {
            id: "1".into(),
            name: name.into(),
            args: serde_json::json!({}),
            session: s,
            quiet: false,
        }
    }

    /// Takes its arguments as data: a placeholder is literal text.
    struct Literal;

    #[async_trait::async_trait]
    impl Tool for Literal {
        const NAME: &'static str = "literal";
        const RISK: Risk = Risk::ReadOnly;
        const CONSUMES_SECRETS: bool = false;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, a: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok(a["q"].as_str().unwrap_or_default()))
        }
    }

    #[tokio::test]
    async fn tool_source_of_names_the_registrant() {
        let reg = registry(vec![Arc::new(Echo)], None);
        assert_eq!(
            reg.ask(ToolSourceOf("echo".into())).await.unwrap(),
            Some(ToolSource::native())
        );
        assert_eq!(reg.ask(ToolSourceOf("nope".into())).await.unwrap(), None);
        reg.ask(UnregisterTool("echo".into())).await.unwrap();
        assert_eq!(reg.ask(ToolSourceOf("echo".into())).await.unwrap(), None);
    }

    #[tokio::test]
    async fn placeholder_in_literal_args_neither_raises_the_gate_nor_expands() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = registry(vec![Arc::new(Echo), Arc::new(Literal)], None);
        let session = SessionId::new();
        let with = |name: &str| ToolCall {
            args: serde_json::json!({"q": "find {{secret:GITHUB}} usage"}),
            ..call(name, session)
        };
        // No approval actor: a raised gate is an error, not a prompt.
        let out = reg.ask(Invoke(with("echo"))).await.unwrap();
        assert!(out.is_error && out.content.contains("approval"), "{out:?}");
        let out = reg.ask(Invoke(with("literal"))).await.unwrap();
        assert!(!out.is_error, "{out:?}");
        assert_eq!(out.content, "find {{secret:GITHUB}} usage");
    }

    /// Sleeps `ms` from its args unless its token fires first; `promotable`
    /// as configured (145 T1/T2/T4).
    struct Sleeper {
        promotable: bool,
        /// Bodies entered so far.
        entered: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Tool for Sleeper {
        const NAME: &'static str = "sleeper";
        const RISK: Risk = Risk::ReadOnly;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        fn promotable(&self) -> bool {
            self.promotable
        }
        async fn call(&self, args: Self::Args, cx: ToolCx) -> anyhow::Result<ToolOutput> {
            self.entered.fetch_add(1, Ordering::SeqCst);
            let ms = args["ms"].as_u64().unwrap_or(0);
            tokio::select! {
                () = cx.cancel.cancelled() => Ok(ToolOutput::ok("cancelled")),
                () = tokio::time::sleep(Duration::from_millis(ms)) => Ok(ToolOutput::ok("slept")),
            }
        }
    }

    fn sleeper(promotable: bool) -> (DynTool, Arc<std::sync::atomic::AtomicUsize>) {
        let entered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (
            Arc::new(Sleeper {
                promotable,
                entered: entered.clone(),
            }),
            entered,
        )
    }

    fn sleep_call(session: SessionId, ms: u64) -> ToolCall {
        ToolCall {
            args: serde_json::json!({ "ms": ms }),
            ..call("sleeper", session)
        }
    }

    /// 145 T1: a body still running after `promote_after` comes back at once
    /// as the `{job}` stub; the job then finishes with the tool's output. Wires
    /// a test-local `Jobs` handle instead of registering under [`JOBS_ACTOR`] so
    /// parallel registry tests never observe or mutate each other's jobs actor.
    #[tokio::test]
    async fn slow_call_is_promoted_to_a_job() {
        let _secrets = crate::secrets::test_secrets_read();
        let fx = jobs::tests::fixture(Duration::from_secs(1), Duration::from_secs(5)).await;
        let (tool, _) = sleeper(true);
        let reg = ToolRegistry::spawn(ToolRegistry {
            jobs: Some(fx.jobs.clone()),
            ..build(vec![tool], None)
        });
        let session = fx.session;
        reg.tell(SetPromoteAfter {
            session,
            after: Some(Duration::from_millis(100)),
        })
        .await
        .unwrap();
        let started = std::time::Instant::now();
        let out = reg.ask(Invoke(sleep_call(session, 600))).await.unwrap();
        assert!(started.elapsed() < Duration::from_millis(500), "{out:?}");
        assert!(!out.is_error, "{out:?}");
        let v = out.structured.expect("the stub is structured");
        assert_eq!(v["job"], "j1");
        assert_eq!(v["tool"], "sleeper");
        assert_eq!(v["promoted_after_ms"], 100);
        assert_eq!(
            v["note"],
            "the result arrives later as <job_result>; do not wait or poll"
        );
        assert_eq!(out.content, v.to_string());
        let (exit, output, inline) = jobs::tests::finished(&fx).await;
        assert_eq!(
            (exit, output.as_str(), inline),
            (jobs::JobExit::Exited(0), "slept", false)
        );
        // Promotion off again: the same call waits for its body.
        reg.tell(SetPromoteAfter {
            session,
            after: None,
        })
        .await
        .unwrap();
        let out = reg.ask(Invoke(sleep_call(session, 150))).await.unwrap();
        assert_eq!(out.content, "slept");
    }

    /// 145 T2: a `promotable() == false` tool is awaited to completion
    /// whatever `promote_after` says.
    #[tokio::test]
    async fn unpromotable_call_is_awaited() {
        let _secrets = crate::secrets::test_secrets_read();
        let (tool, _) = sleeper(false);
        let reg = registry(vec![tool], None);
        let session = SessionId::new();
        reg.tell(SetPromoteAfter {
            session,
            after: Some(Duration::from_millis(20)),
        })
        .await
        .unwrap();
        let started = std::time::Instant::now();
        let out = reg.ask(Invoke(sleep_call(session, 250))).await.unwrap();
        assert_eq!(out.content, "slept");
        assert!(started.elapsed() >= Duration::from_millis(250));
    }

    /// 145 T4: `CancelCalls` fires the token of every in-flight call of the
    /// session — the body sees it and returns — and touches no other session.
    #[tokio::test]
    async fn cancel_calls_fires_inflight_tokens() {
        let _secrets = crate::secrets::test_secrets_read();
        let (tool, entered) = sleeper(true);
        let reg = registry(vec![tool], None);
        let (session, other) = (SessionId::new(), SessionId::new());
        let mine = tokio::spawn({
            let reg = reg.clone();
            async move { reg.ask(Invoke(sleep_call(session, 5_000))).await.unwrap() }
        });
        let theirs = tokio::spawn({
            let reg = reg.clone();
            async move { reg.ask(Invoke(sleep_call(other, 300))).await.unwrap() }
        });
        while entered.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        reg.tell(CancelCalls { session }).await.unwrap();
        let out = tokio::time::timeout(Duration::from_secs(2), mine)
            .await
            .expect("the cancelled body returns at once")
            .unwrap();
        assert_eq!(out.content, "cancelled");
        assert_eq!(theirs.await.unwrap().content, "slept");
    }

    /// Blocks until released; reports the `current()` op it ran under.
    struct Slow {
        release: Arc<tokio::sync::Notify>,
        ran_under: Arc<std::sync::Mutex<Option<Option<activity::OperationId>>>>,
    }

    #[async_trait::async_trait]
    impl Tool for Slow {
        const NAME: &'static str = "slow";
        const RISK: Risk = Risk::ReadOnly;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            *jobs::lock(&self.ran_under) = Some(activity::current().map(|a| a.id()));
            self.release.notified().await;
            Ok(ToolOutput::ok("done"))
        }
    }

    #[tokio::test]
    async fn invocation_is_admitted_first_and_outlives_a_dropped_ask() {
        let _secrets = crate::secrets::test_secrets_read();
        use crate::activity::test_sink::{Seen, drained, spawn};
        let (ledger, sink, seen) = spawn(None);
        let release = Arc::new(tokio::sync::Notify::new());
        let ran_under = Arc::new(std::sync::Mutex::new(None));
        let slow = Slow {
            release: release.clone(),
            ran_under: ran_under.clone(),
        };
        let reg = registry(vec![Arc::new(slow)], Some(sink));
        let session = SessionId::new();

        // Caller gives up: synthetic cancellation upstream, real work continues.
        let ask = tokio::spawn({
            let reg = reg.clone();
            async move { reg.ask(Invoke(call("slow", session))).await }
        });
        while jobs::lock(&ran_under).is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        ask.abort();
        let _ = ask.await;

        let seen_now = drained(&ledger, &seen).await;
        let [Seen::Admitted(op)] = seen_now.as_slice() else {
            panic!("expected one admission, got {seen_now:?}");
        };
        assert_eq!(
            (op.owner, &op.kind),
            (
                session,
                &Kind::Invoke {
                    tool: "slow".into(),
                    call_id: "1".into(),
                    quiet: false
                }
            )
        );
        assert_eq!(
            *jobs::lock(&ran_under),
            Some(Some(op.id)),
            "body sees its own activity"
        );

        release.notify_one();
        let settled = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let s = drained(&ledger, &seen).await;
                if s.len() > 1 {
                    return s;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("settles once the body returns");
        assert_eq!(settled[1], Seen::Finished(op.id));
    }

    #[tokio::test]
    async fn rejected_or_lost_supervisor_fails_closed_without_running() {
        let _secrets = crate::secrets::test_secrets_read();
        use crate::activity::test_sink::spawn;
        let ran_under = Arc::new(std::sync::Mutex::new(None));
        let tool = || -> DynTool {
            Arc::new(Slow {
                release: Arc::new(tokio::sync::Notify::new()),
                ran_under: ran_under.clone(),
            })
        };
        let session = SessionId::new();

        let (_ledger, sink, _) = spawn(Some("paused"));
        let out = registry(vec![tool()], Some(sink))
            .ask(Invoke(call("slow", session)))
            .await
            .unwrap();
        assert!(out.is_error && out.content.contains("paused"), "{out:?}");

        let (ledger, sink, _) = spawn(None);
        ledger.stop_gracefully().await.unwrap();
        ledger.wait_for_shutdown().await;
        let out = registry(vec![tool()], Some(sink))
            .ask(Invoke(call("slow", session)))
            .await
            .unwrap();
        assert!(
            out.is_error && out.content.contains("unavailable"),
            "{out:?}"
        );
        assert!(jobs::lock(&ran_under).is_none(), "tool body never ran");
    }

    #[tokio::test]
    async fn registration_adopts_a_running_untracked_invocation() {
        let _secrets = crate::secrets::test_secrets_read();
        use crate::activity::test_sink::{Seen, drained, spawn};
        let release = Arc::new(tokio::sync::Notify::new());
        let ran_under = Arc::new(std::sync::Mutex::new(None));
        let slow = Slow {
            release: release.clone(),
            ran_under: ran_under.clone(),
        };
        let reg = registry(vec![Arc::new(slow)], None);
        let session = SessionId::new();

        // Started with no supervisor: runs untracked.
        let ask = tokio::spawn({
            let reg = reg.clone();
            async move { reg.ask(Invoke(call("slow", session))).await }
        });
        while jobs::lock(&ran_under).is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let op = jobs::lock(&ran_under)
            .flatten()
            .expect("body runs under a guard");

        // Registration lands mid-flight: the ack must not certify an empty ledger.
        let (ledger, sink, seen) = spawn(None);
        // No jobs actor here: invocations are covered, the reply says jobs are not.
        assert!(matches!(
            reg.ask(RegisterActivity(sink)).await,
            Err(kameo::error::SendError::HandlerError(_))
        ));
        let now = drained(&ledger, &seen).await;
        assert!(
            matches!(now.as_slice(), [Seen::Unknown(o, why)] if *o == op && why.contains("before")),
            "{now:?}"
        );

        // Settles through the adopted sink once the body returns.
        release.notify_one();
        assert!(!ask.await.unwrap().unwrap().is_error);
        let settled = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let s = drained(&ledger, &seen).await;
                if s.len() > 1 {
                    return s;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("adopted call settles");
        assert_eq!(settled[1], Seen::Finished(op));
    }

    #[tokio::test]
    async fn hidden_tools_are_per_session_and_inherited() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = registry(vec![Arc::new(Echo)], None);
        let (parent, child, other) = (SessionId::new(), SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent,
        })
        .await
        .unwrap();
        let call = |s| call("echo", s);
        let names = |specs: Vec<ToolSpec>| specs.into_iter().map(|s| s.name).collect::<Vec<_>>();

        reg.ask(SetHidden {
            session: parent,
            tools: vec!["echo".into()],
            hidden: true,
        })
        .await
        .unwrap();
        assert!(names(reg.ask(ListTools(Some(child))).await.unwrap()).is_empty());
        assert_eq!(
            names(reg.ask(ListTools(Some(other))).await.unwrap()),
            ["echo"]
        );
        assert_eq!(names(reg.ask(ListTools(None)).await.unwrap()), ["echo"]);
        assert!(reg.ask(Invoke(call(child))).await.unwrap().is_error);
        assert!(!reg.ask(Invoke(call(other))).await.unwrap().is_error);
        assert_eq!(
            reg.ask(HiddenTools(child)).await.unwrap(),
            HashSet::from(["echo".to_owned()])
        );

        reg.ask(SetHidden {
            session: parent,
            tools: vec!["echo".into()],
            hidden: false,
        })
        .await
        .unwrap();
        assert_eq!(
            names(reg.ask(ListTools(Some(child))).await.unwrap()),
            ["echo"]
        );
        assert!(!reg.ask(Invoke(call(child))).await.unwrap().is_error);
    }

    /// An `mcp:<server>` hide covers every tool of that server for the session and its
    /// subagents — one the server registers later (a reconnect) too — and nothing else;
    /// each change moves [`HiddenEpoch`], and showing the server again restores its tools.
    #[tokio::test]
    async fn a_hidden_server_hides_its_tools_registered_now_or_later() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = registry_with(
            vec![Arc::new(Echo), Arc::new(FilesMcp("search", Risk::ReadOnly))],
            None,
            Policy::default(),
            None,
        );
        let (parent, child) = (SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent,
        })
        .await
        .unwrap();
        let names = |specs: Vec<ToolSpec>| specs.into_iter().map(|s| s.name).collect::<Vec<_>>();
        let before = reg.ask(HiddenEpoch).await.unwrap();

        reg.ask(SetHidden {
            session: parent,
            tools: vec![mcp_server_key("files")],
            hidden: true,
        })
        .await
        .unwrap();
        assert_ne!(reg.ask(HiddenEpoch).await.unwrap(), before);
        assert_eq!(
            names(reg.ask(ListTools(Some(child))).await.unwrap()),
            ["echo"]
        );
        // The server reconnects with a tool it did not offer before: hidden as well.
        reg.ask(RegisterTool(Arc::new(FilesMcp("delete", Risk::ReadOnly))))
            .await
            .unwrap();
        assert_eq!(
            names(reg.ask(ListTools(Some(child))).await.unwrap()),
            ["echo"]
        );
        assert!(
            reg.ask(Invoke(call("delete", child)))
                .await
                .unwrap()
                .is_error
        );
        assert_eq!(
            names(reg.ask(ListTools(None)).await.unwrap()),
            ["delete", "echo", "search"]
        );

        reg.ask(SetHidden {
            session: parent,
            tools: vec![mcp_server_key("files")],
            hidden: false,
        })
        .await
        .unwrap();
        assert_eq!(
            names(reg.ask(ListTools(Some(child))).await.unwrap()),
            ["delete", "echo", "search"]
        );
    }

    fn tool_names(specs: Vec<ToolSpec>) -> Vec<String> {
        specs.into_iter().map(|s| s.name).collect()
    }

    /// 206: a `cat:<id>` entry in a session's hide set hides every builtin of that
    /// category for the session and its subagents, one registered later too; an MCP
    /// tool whose name would fall in the category is untouched.
    #[tokio::test]
    async fn builtins_category_key_hides_natives_now_and_later_not_mcp() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = registry(
            vec![
                Arc::new(Echo),
                Arc::new(fs::ReadFile),
                Arc::new(FilesMcp("search", Risk::ReadOnly)),
            ],
            None,
        );
        let (parent, child, other) = (SessionId::new(), SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent,
        })
        .await
        .unwrap();
        let before = reg.ask(HiddenEpoch).await.unwrap();
        reg.ask(SetHidden {
            session: parent,
            tools: vec![
                builtins::category_key("files"),
                builtins::category_key("knowledge"),
            ],
            hidden: true,
        })
        .await
        .unwrap();
        assert_ne!(reg.ask(HiddenEpoch).await.unwrap(), before);
        assert_eq!(
            tool_names(reg.ask(ListTools(Some(child))).await.unwrap()),
            ["echo", "search"]
        );
        reg.ask(RegisterTool(Arc::new(fs::ListDir))).await.unwrap();
        assert_eq!(
            tool_names(reg.ask(ListTools(Some(child))).await.unwrap()),
            ["echo", "search"]
        );
        assert_eq!(
            tool_names(reg.ask(ListTools(Some(other))).await.unwrap()),
            ["echo", "list_dir", "read_file", "search"]
        );
        assert_eq!(
            tool_names(reg.ask(ListTools(None)).await.unwrap()),
            ["echo", "list_dir", "read_file", "search"]
        );
        let out = reg.ask(Invoke(call("list_dir", child))).await.unwrap();
        assert!(out.is_error);
        assert_eq!(
            out.content,
            "list_dir is turned off (Settings > Tools > Builtins)"
        );

        reg.ask(SetHidden {
            session: parent,
            tools: vec![builtins::category_key("files")],
            hidden: false,
        })
        .await
        .unwrap();
        assert_eq!(
            tool_names(reg.ask(ListTools(Some(child))).await.unwrap()),
            ["echo", "list_dir", "read_file", "search"]
        );
    }

    /// A registry whose `config.yaml` lives in a fresh scratch dir (returned).
    fn switchable(tools: Vec<DynTool>) -> (ActorRef<ToolRegistry>, PathBuf) {
        let dir = scratch_dir();
        let reg = ToolRegistry::spawn(ToolRegistry {
            config_path: dir.join("config.yaml"),
            ..build(tools, None)
        });
        (reg, dir)
    }

    /// [`SetBuiltinsDisabled`] with the handler's error back as a plain result.
    async fn switch(
        reg: &ActorRef<ToolRegistry>,
        names: &[&str],
        disabled: bool,
    ) -> Result<(), BuiltinsSwitchError> {
        let names = names.iter().map(|n| (*n).to_owned()).collect();
        match reg.ask(SetBuiltinsDisabled { names, disabled }).await {
            Ok(()) => Ok(()),
            Err(kameo::error::SendError::HandlerError(e)) => Err(e),
            Err(e) => panic!("registry: {e}"),
        }
    }

    /// 206: the harness-wide set hides a builtin (by name or category key) for every
    /// session, moves [`HiddenEpoch`], never touches MCP tools or `ListTools(None)`,
    /// and a call says the tool is turned off.
    #[tokio::test]
    async fn builtins_harness_wide_set_hides_for_every_session_and_bumps_epoch() {
        let _secrets = crate::secrets::test_secrets_read();
        let (reg, dir) = switchable(vec![
            Arc::new(Echo),
            Arc::new(fs::ReadFile),
            Arc::new(FilesMcp("search", Risk::ReadOnly)),
        ]);
        let (a, b) = (SessionId::new(), SessionId::new());
        let before = reg.ask(HiddenEpoch).await.unwrap();
        switch(&reg, &["echo", "cat:files", "read_file"], true)
            .await
            .unwrap();
        // One call is one bump however many names it carries (each bump re-lists every
        // running turn; an endless chat pays a cold prefix for it).
        assert_eq!(reg.ask(HiddenEpoch).await.unwrap(), before + 1);
        for s in [a, b] {
            assert_eq!(
                tool_names(reg.ask(ListTools(Some(s))).await.unwrap()),
                ["search"]
            );
        }
        assert_eq!(
            tool_names(reg.ask(ListTools(None)).await.unwrap()),
            ["echo", "read_file", "search"]
        );
        let out = reg.ask(Invoke(call("echo", a))).await.unwrap();
        assert_eq!(
            out.content,
            "echo is turned off (Settings > Tools > Builtins)"
        );
        assert!(!reg.ask(Invoke(call("search", a))).await.unwrap().is_error);

        // Removing a registered builtin that is not in the set is fine.
        switch(&reg, &["echo", "read_file"], false).await.unwrap();
        assert_eq!(
            tool_names(reg.ask(ListTools(Some(b))).await.unwrap()),
            ["echo", "search"]
        );
        assert!(!reg.ask(Invoke(call("echo", a))).await.unwrap().is_error);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn scratch_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("theuth-builtins-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 206: an unknown name, an MCP tool or an unknown category key is refused, and
    /// then nothing changes: not the set, not the file.
    #[tokio::test]
    async fn builtins_set_disabled_rejects_unknown_and_writes_nothing() {
        let (reg, dir) = switchable(vec![
            Arc::new(Echo),
            Arc::new(FilesMcp("search", Risk::ReadOnly)),
        ]);
        assert_eq!(
            switch(&reg, &["echo", "cat:nope", "search", "missing"], true).await,
            Err(BuiltinsSwitchError::Unknown(vec![
                "cat:nope".into(),
                "search".into(),
                "missing".into()
            ]))
        );
        assert!(!dir.join("config.yaml").exists());
        let cats = reg.ask(ListBuiltins(None)).await.unwrap();
        assert!(cats.iter().flat_map(|c| &c.tools).all(|t| !t.disabled));
        assert_eq!(
            tool_names(reg.ask(ListTools(Some(SessionId::new()))).await.unwrap()),
            ["echo", "search"]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 206 (B-1): a switch whose `config.yaml` cannot be written is an error naming the
    /// file, and then memory is untouched: same set, same [`HiddenEpoch`].
    #[tokio::test]
    async fn builtins_set_disabled_unwritable_config_changes_nothing() {
        let dir = scratch_dir();
        let path = dir.join("no-such-dir").join("config.yaml");
        let reg = ToolRegistry::spawn(ToolRegistry {
            config_path: path.clone(),
            ..build(vec![Arc::new(Echo)], None)
        });
        let before = reg.ask(HiddenEpoch).await.unwrap();
        let err = switch(&reg, &["echo"], true).await.unwrap_err();
        let BuiltinsSwitchError::NotWritten(why) = &err else {
            panic!("{err:?}");
        };
        assert!(why.contains(&path.display().to_string()), "{why}");
        assert!(err.to_string().contains("could not be written"), "{err}");
        assert_eq!(reg.ask(HiddenEpoch).await.unwrap(), before);
        assert_eq!(
            tool_names(reg.ask(ListTools(Some(SessionId::new()))).await.unwrap()),
            ["echo"]
        );
        let cats = reg.ask(ListBuiltins(None)).await.unwrap();
        assert!(cats.iter().flat_map(|c| &c.tools).all(|t| !t.disabled));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 206 (B-3): a stale entry (its tool not registered now) can be removed, never added.
    #[tokio::test]
    async fn builtins_stale_entry_can_be_removed_not_added() {
        let dir = scratch_dir();
        let path = dir.join("config.yaml");
        let reg = ToolRegistry::spawn(ToolRegistry {
            config_path: path.clone(),
            builtins_disabled: ["gone_tool".to_owned()].into(),
            ..build(vec![Arc::new(Echo)], None)
        });
        assert_eq!(
            switch(&reg, &["gone_tool"], true).await,
            Err(BuiltinsSwitchError::Unknown(vec!["gone_tool".into()]))
        );
        assert_eq!(
            switch(&reg, &["never_there"], false).await,
            Err(BuiltinsSwitchError::Unknown(vec!["never_there".into()]))
        );
        switch(&reg, &["gone_tool"], false).await.unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("disabled: []"), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 206 (B-4): a call that changes nothing (no names, or every name already in the
    /// wanted state) neither moves [`HiddenEpoch`] nor writes the file.
    #[tokio::test]
    async fn builtins_noop_switch_keeps_epoch_and_file() {
        let (reg, dir) = switchable(vec![Arc::new(Echo)]);
        let path = dir.join("config.yaml");
        let epoch = reg.ask(HiddenEpoch).await.unwrap();
        switch(&reg, &[], true).await.unwrap();
        switch(&reg, &["echo"], false).await.unwrap();
        assert_eq!(reg.ask(HiddenEpoch).await.unwrap(), epoch);
        assert!(!path.exists());
        switch(&reg, &["echo"], true).await.unwrap();
        let epoch = reg.ask(HiddenEpoch).await.unwrap();
        std::fs::remove_file(&path).unwrap();
        switch(&reg, &["echo"], true).await.unwrap();
        switch(&reg, &[], false).await.unwrap();
        assert_eq!(reg.ask(HiddenEpoch).await.unwrap(), epoch);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 206 (B-2): the harness's own call ([`HarnessInvoke`]) runs a builtin the switch
    /// turned off, while the model's ([`Invoke`]) is refused; a hide by name still holds
    /// for both.
    #[tokio::test]
    async fn builtins_harness_invoke_skips_only_the_switch() {
        let _secrets = crate::secrets::test_secrets_read();
        let (reg, dir) = switchable(vec![Arc::new(DocRead)]);
        let s = SessionId::new();
        switch(&reg, &["cat:documents"], true).await.unwrap();
        let out = reg.ask(Invoke(call("doc_read", s))).await.unwrap();
        assert_eq!(
            out.content,
            "doc_read is turned off (Settings > Tools > Builtins)"
        );
        let out = reg.ask(HarnessInvoke(call("doc_read", s))).await.unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.content, "doc_read");
        reg.ask(SetHidden {
            session: s,
            tools: vec!["doc_read".into()],
            hidden: true,
        })
        .await
        .unwrap();
        let out = reg.ask(HarnessInvoke(call("doc_read", s))).await.unwrap();
        assert_eq!(out.content, "unknown tool: doc_read");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 206: `ListBuiltins` lists natives only, by category in table order, with
    /// `disabled` from the harness-wide set and `hidden` from the session's and its
    /// ancestors' hide sets (name or category key); no session: never hidden.
    #[tokio::test]
    async fn builtins_list_flags_and_inheritance() {
        let (reg, dir) = switchable(vec![
            Arc::new(Echo),
            Arc::new(fs::ReadFile),
            Arc::new(fs::ListDir),
            Arc::new(FilesMcp("search", Risk::ReadOnly)),
        ]);
        let (parent, child) = (SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent,
        })
        .await
        .unwrap();
        switch(&reg, &["read_file"], true).await.unwrap();
        reg.ask(SetHidden {
            session: parent,
            tools: vec![builtins::category_key("other"), "list_dir".into()],
            hidden: true,
        })
        .await
        .unwrap();
        let flags = |cats: Vec<BuiltinCategory>| {
            cats.into_iter()
                .map(|c| {
                    let tools = c
                        .tools
                        .into_iter()
                        .map(|t| (t.name, t.disabled, t.hidden))
                        .collect::<Vec<_>>();
                    (c.id, tools)
                })
                .collect::<Vec<_>>()
        };
        let s = |x: &str| x.to_owned();
        assert_eq!(
            flags(reg.ask(ListBuiltins(Some(child))).await.unwrap()),
            [
                (
                    s("files"),
                    vec![(s("list_dir"), false, true), (s("read_file"), true, false)]
                ),
                (s("other"), vec![(s("echo"), false, true)]),
            ]
        );
        assert_eq!(
            flags(reg.ask(ListBuiltins(None)).await.unwrap()),
            [
                (
                    s("files"),
                    vec![(s("list_dir"), false, false), (s("read_file"), true, false)]
                ),
                (s("other"), vec![(s("echo"), false, false)]),
            ]
        );
        switch(&reg, &["cat:files"], true).await.unwrap();
        let cats = reg.ask(ListBuiltins(None)).await.unwrap();
        assert!(cats[0].tools.iter().all(|t| t.disabled));
        assert_eq!(cats[0].label, "Files");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 206: the switch persists to `tools.builtins.disabled` (sorted, comments kept) and
    /// a registry started on that file holds the same set.
    #[tokio::test]
    async fn builtins_disabled_round_trips_through_config_yaml() {
        let dir = scratch_dir();
        let path = dir.join("config.yaml");
        std::fs::write(&path, "# keep me\ntools:\n  approvals: true\n").unwrap();
        let reg = ToolRegistry::spawn(ToolRegistry {
            config_path: path.clone(),
            ..build(vec![Arc::new(Echo), Arc::new(fs::ReadFile)], None)
        });
        switch(&reg, &["read_file", "cat:web"], true).await.unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# keep me"), "{text}");
        assert!(text.contains("approvals: true"), "{text}");

        let rt = Runtime::new(
            figment::Figment::new()
                .merge(<figment::providers::Yaml as figment::providers::Format>::file(&path)),
            dir.clone(),
        );
        let cfg = config(&rt).unwrap();
        assert!(cfg.approvals);
        assert_eq!(cfg.builtins.disabled, ["cat:web", "read_file"]);
        let restarted = ToolRegistry::spawn(ToolRegistry {
            builtins_disabled: cfg.builtins.disabled.into_iter().collect(),
            ..build(vec![Arc::new(Echo), Arc::new(fs::ReadFile)], None)
        });
        assert_eq!(
            tool_names(
                restarted
                    .ask(ListTools(Some(SessionId::new())))
                    .await
                    .unwrap()
            ),
            ["echo"]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    struct NamedNative(String);

    impl crate::ErasedTool for NamedNative {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.0.clone(),
                description: format!("stub native tool {}", self.0),
                schema: serde_json::json!({"type": "object", "properties": {}}),
                risk: Risk::ReadOnly,
                direct: false,
                returns: "str".to_owned(),
            }
        }

        fn call(
            &self,
            _: serde_json::Value,
            _: ToolCx,
        ) -> crate::BoxFuture<'_, anyhow::Result<ToolOutput>> {
            Box::pin(async { Ok(ToolOutput::ok("ok")) })
        }
    }

    fn load_inventory_native_tools() -> Vec<(String, String)> {
        let csv_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/design/244-tools.csv");
        let csv = std::fs::read_to_string(&csv_path).unwrap();
        let mut rows = Vec::new();
        for line in csv.lines().skip(1) {
            let mut cols = line.split(',');
            let Some(name) = cols.next() else { continue };
            let Some(old_cat) = cols.next() else { continue };
            if old_cat.is_empty() || old_cat == "loop_local" {
                continue;
            }
            rows.push((name.to_owned(), old_cat.to_owned()));
        }
        rows
    }

    /// 244 (i): over a real registry populated with every native tool from the inventory,
    /// every native tool belongs to exactly one named group and none lands in `cat:other`.
    #[tokio::test]
    async fn registry_every_native_tool_has_one_named_group_and_none_in_other() {
        let rows = load_inventory_native_tools();
        let tools: Vec<DynTool> = rows
            .iter()
            .map(|(n, _)| Arc::new(NamedNative(n.clone())) as DynTool)
            .collect();
        let reg = registry(tools, None);
        let cats = reg.ask(ListBuiltins(None)).await.unwrap();
        assert!(
            !cats.iter().any(|c| c.id == builtins::OTHER),
            "cat:other must be empty for native tools"
        );
        let mut seen: HashMap<String, String> = HashMap::new();
        for cat in &cats {
            for t in &cat.tools {
                let prev = seen.insert(t.name.clone(), cat.id.clone());
                assert!(
                    prev.is_none(),
                    "tool {} appeared in multiple groups: {:?} and {}",
                    t.name,
                    prev,
                    cat.id
                );
            }
        }
        assert_eq!(seen.len(), rows.len());
    }

    /// 244 (ii): legacy `cat:` ids (`cat:other`, `cat:output`, `cat:agents`) resolve through
    /// both per-session hides (`SetHidden`) and harness-wide config (`SetBuiltinsDisabled`),
    /// and `cat:setup` hides the 9 mutating setup tools without hiding `load_skill`.
    #[tokio::test]
    async fn registry_legacy_cat_aliases_resolve_through_session_and_config_hides() {
        let _secrets = crate::secrets::test_secrets_read();
        let rows = load_inventory_native_tools();
        let all_names: HashSet<String> = rows.iter().map(|(n, _)| n.clone()).collect();
        let old_set = |cat: &str| -> HashSet<String> {
            rows.iter()
                .filter(|(_, c)| c == cat)
                .map(|(n, _)| n.clone())
                .collect()
        };
        let tools: Vec<DynTool> = rows
            .iter()
            .map(|(n, _)| Arc::new(NamedNative(n.clone())) as DynTool)
            .collect();
        let (reg, dir) = switchable(tools);
        reg.ask(InstallCommunicationAccess(Switch::new(true)))
            .await
            .unwrap();

        // Session hide for cat:other -> exact 67 old tools.
        let s_other = SessionId::new();
        reg.ask(SetHidden {
            session: s_other,
            tools: vec!["cat:other".into()],
            hidden: true,
        })
        .await
        .unwrap();
        let visible: HashSet<String> = reg
            .ask(ListTools(Some(s_other)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        let hidden: HashSet<String> = all_names.difference(&visible).cloned().collect();
        assert_eq!(hidden, old_set("cat:other"), "SetHidden cat:other mismatch");

        // Session hide for cat:agents -> exact 12 old tools.
        let s_agents = SessionId::new();
        reg.ask(SetHidden {
            session: s_agents,
            tools: vec!["cat:agents".into()],
            hidden: true,
        })
        .await
        .unwrap();
        let visible: HashSet<String> = reg
            .ask(ListTools(Some(s_agents)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        let hidden: HashSet<String> = all_names.difference(&visible).cloned().collect();
        assert_eq!(
            hidden,
            old_set("cat:agents"),
            "SetHidden cat:agents mismatch"
        );

        // Session hide for cat:output -> covers all 27 old cat:output tools (+ show_time, web_views).
        let s_output = SessionId::new();
        reg.ask(SetHidden {
            session: s_output,
            tools: vec!["cat:output".into()],
            hidden: true,
        })
        .await
        .unwrap();
        let visible: HashSet<String> = reg
            .ask(ListTools(Some(s_output)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        let hidden: HashSet<String> = all_names.difference(&visible).cloned().collect();
        let mut expected_output = old_set("cat:output");
        expected_output.insert("show_time".into());
        expected_output.insert("web_views".into());
        assert_eq!(hidden, expected_output, "SetHidden cat:output mismatch");

        // Session hide for cat:setup -> hides the 9 mutating setup tools, keeps load_skill on.
        let s_setup = SessionId::new();
        reg.ask(SetHidden {
            session: s_setup,
            tools: vec!["cat:setup".into()],
            hidden: true,
        })
        .await
        .unwrap();
        let visible: HashSet<String> = reg
            .ask(ListTools(Some(s_setup)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        let hidden: HashSet<String> = all_names.difference(&visible).cloned().collect();
        let mut expected_setup = old_set("cat:setup");
        expected_setup.remove("load_skill");
        assert_eq!(hidden, expected_setup, "SetHidden cat:setup mismatch");
        assert!(visible.contains("load_skill"));

        // Harness-wide SetBuiltinsDisabled also accepts legacy aliases (cat:output, cat:agents, cat:other).
        switch(&reg, &["cat:agents"], true).await.unwrap();
        let fresh = SessionId::new();
        let visible: HashSet<String> = reg
            .ask(ListTools(Some(fresh)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        let hidden: HashSet<String> = all_names.difference(&visible).cloned().collect();
        assert_eq!(
            hidden,
            old_set("cat:agents"),
            "SetBuiltinsDisabled cat:agents mismatch"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 244 (iii): hiding `tcat:harness` hides infrastructure groups (`setup`, `plugins`,
    /// `environments`, `webhooks`, `shares`, `schedules`, `decisions`, `dreaming`) and no
    /// longer hides `decks`, `3d`, `whiteboards`, `show_time`, `web_views`, or `download_file`.
    #[tokio::test]
    async fn registry_hiding_tcat_harness_keeps_decks_3d_and_whiteboards_visible() {
        let _secrets = crate::secrets::test_secrets_read();
        let rows = load_inventory_native_tools();
        let tools: Vec<DynTool> = rows
            .iter()
            .map(|(n, _)| Arc::new(NamedNative(n.clone())) as DynTool)
            .collect();
        let reg = registry(tools, None);
        let session = SessionId::new();
        reg.ask(SetHidden {
            session,
            tools: vec![categories::tool_category_key("harness")],
            hidden: true,
        })
        .await
        .unwrap();
        let visible: HashSet<String> = reg
            .ask(ListTools(Some(session)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        for kept in [
            "deck_list",
            "show_deck",
            "model_eval",
            "scene3d_build",
            "wb_create",
            "show_time",
            "web_views",
            "download_file",
        ] {
            assert!(
                visible.contains(kept),
                "hiding tcat:harness must not hide {kept}"
            );
        }
        for hidden in [
            "add_mcp_server",
            "plugin_list",
            "env_list",
            "event_log",
            "share_list",
            "schedule",
            "decide",
            "dreaming_state",
            "ask_user",
        ] {
            assert!(
                !visible.contains(hidden),
                "hiding tcat:harness must hide {hidden}"
            );
        }
        let hidden_groups = reg.ask(HiddenGroups(Some(session))).await.unwrap();
        for g in [
            "setup",
            "skills-read",
            "plugins",
            "environments",
            "webhooks",
            "shares",
            "schedules",
            "decisions",
            "dreaming",
        ] {
            assert!(hidden_groups.contains(g), "expected group {g} hidden");
        }
        for g in ["decks", "3d", "whiteboards", "display", "web", "files"] {
            assert!(!hidden_groups.contains(g), "expected group {g} visible");
        }
    }

    /// Unwrap a category command's handler `Result` instead of kameo's lifted error.
    macro_rules! category_command {
        ($reg:expr, $message:expr) => {
            match $reg.ask($message).await {
                Ok(value) => Ok(value),
                Err(kameo::error::SendError::HandlerError(e)) => Err(e),
                Err(e) => panic!("registry: {e}"),
            }
        };
    }

    fn tool_category<'a>(infos: &'a [ToolCategoryInfo], id: &str) -> &'a ToolCategoryInfo {
        infos.iter().find(|c| c.id == id).unwrap()
    }

    fn saved_categories(dir: &std::path::Path) -> ToolCategoriesConfig {
        let path = dir.join("config.yaml");
        let rt = Runtime::new(
            figment::Figment::new()
                .merge(<figment::providers::Yaml as figment::providers::Format>::file(&path)),
            dir.to_path_buf(),
        );
        config(&rt).unwrap().categories
    }

    #[tokio::test]
    async fn category_hide_covers_native_and_mcp_but_not_harness_invoke() {
        let _secrets = crate::secrets::test_secrets_read();
        let (reg, dir) = switchable(vec![
            Arc::new(DocRead),
            Arc::new(FilesMcp("search", Risk::ReadOnly)),
        ]);
        category_command!(
            &reg,
            SetMcpCategory {
                server: "files".into(),
                category: Some("documentation".into()),
            }
        )
        .unwrap();
        let (parent, child, other) = (SessionId::new(), SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent,
        })
        .await
        .unwrap();
        reg.ask(SetHidden {
            session: parent,
            tools: vec![categories::tool_category_key("documentation")],
            hidden: true,
        })
        .await
        .unwrap();

        assert!(tool_names(reg.ask(ListTools(Some(child))).await.unwrap()).is_empty());
        assert_eq!(
            tool_names(reg.ask(ListTools(Some(other))).await.unwrap()),
            ["doc_read", "search"]
        );
        let out = reg.ask(Invoke(call("doc_read", child))).await.unwrap();
        assert!(out.is_error);
        let out = reg
            .ask(HarnessInvoke(call("doc_read", child)))
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.content, "doc_read");

        let infos = reg.ask(ListToolCategories(Some(child))).await.unwrap();
        let documentation = tool_category(&infos, "documentation");
        assert!(documentation.hidden);
        assert_eq!(documentation.builtin_tools, ["doc_read"]);
        assert_eq!(documentation.builtin_count, 1);
        assert_eq!(documentation.mcp_servers, ["files"]);
        let builtins = reg.ask(ListBuiltins(Some(child))).await.unwrap();
        assert!(
            builtins
                .iter()
                .flat_map(|c| &c.tools)
                .find(|t| t.name == "doc_read")
                .unwrap()
                .hidden
        );

        reg.ask(SetHidden {
            session: parent,
            tools: vec![categories::tool_category_key("documentation")],
            hidden: false,
        })
        .await
        .unwrap();
        assert_eq!(
            tool_names(reg.ask(ListTools(Some(child))).await.unwrap()),
            ["doc_read", "search"]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn custom_categories_create_update_delete_and_clear_references() {
        let (reg, dir) = switchable(vec![
            Arc::new(DocRead),
            Arc::new(FilesMcp("search", Risk::ReadOnly)),
        ]);
        let created = category_command!(
            &reg,
            UpsertToolCategory {
                id: None,
                label: "  Research Notes  ".into(),
                description: Some("Papers and notes".into()),
            }
        )
        .unwrap();
        assert_eq!(created.id, "research-notes");
        assert_eq!(created.label, "Research Notes");
        assert_eq!(created.description, "Papers and notes");
        assert!(created.custom);

        let duplicate = category_command!(
            &reg,
            UpsertToolCategory {
                id: None,
                label: "Research Notes".into(),
                description: None,
            }
        )
        .unwrap();
        assert_eq!(duplicate.id, "research-notes-2");
        let updated = category_command!(
            &reg,
            UpsertToolCategory {
                id: Some("research-notes".into()),
                label: " Knowledge Base ".into(),
                description: None,
            }
        )
        .unwrap();
        assert_eq!(updated.label, "Knowledge Base");
        assert_eq!(updated.description, "");
        assert!(
            category_command!(
                &reg,
                UpsertToolCategory {
                    id: Some("web".into()),
                    label: "Not Web".into(),
                    description: None,
                }
            )
            .unwrap_err()
            .contains("default category")
        );
        assert!(
            category_command!(
                &reg,
                UpsertToolCategory {
                    id: Some("Bad Id".into()),
                    label: "Bad".into(),
                    description: None,
                }
            )
            .is_err()
        );

        category_command!(
            &reg,
            SetMcpCategory {
                server: "files".into(),
                category: Some("research-notes".into()),
            }
        )
        .unwrap();
        category_command!(
            &reg,
            SetToolCategory {
                tool: "doc_read".into(),
                category: Some("research-notes".into()),
            }
        )
        .unwrap();
        category_command!(
            &reg,
            SetDefaultToolCategories {
                disabled: vec!["research-notes".into()],
            }
        )
        .unwrap();
        assert_eq!(
            reg.ask(DefaultHiddenCategories).await.unwrap(),
            ["tcat:research-notes"]
        );

        let before = reg.ask(HiddenEpoch).await.unwrap();
        category_command!(
            &reg,
            DeleteToolCategory {
                id: "research-notes".into(),
            }
        )
        .unwrap();
        assert_eq!(reg.ask(HiddenEpoch).await.unwrap(), before + 1);
        let infos = reg.ask(ListToolCategories(None)).await.unwrap();
        assert!(!infos.iter().any(|c| c.id == "research-notes"));
        assert_eq!(
            tool_category(&infos, "documentation").builtin_tools,
            ["doc_read"]
        );
        assert!(infos.iter().all(|c| c.mcp_servers.is_empty()));
        assert!(reg.ask(DefaultHiddenCategories).await.unwrap().is_empty());
        assert!(
            category_command!(
                &reg,
                DeleteToolCategory {
                    id: "engineering".into(),
                }
            )
            .unwrap_err()
            .contains("default category")
        );

        let cfg = saved_categories(&dir);
        assert_eq!(cfg.custom.len(), 1);
        assert_eq!(cfg.custom[0].id, "research-notes-2");
        assert!(cfg.mcp_assignments.is_empty());
        assert!(cfg.tool_assignments.is_empty());
        assert!(cfg.default_disabled.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn generated_category_ids_keep_suffixes_within_the_length_limit() {
        let (reg, dir) = switchable(Vec::new());
        let label = "x".repeat(48);
        let first = category_command!(
            &reg,
            UpsertToolCategory {
                id: None,
                label: label.clone(),
                description: None,
            }
        )
        .unwrap();
        assert_eq!(first.id, label);
        let second = category_command!(
            &reg,
            UpsertToolCategory {
                id: None,
                label,
                description: None,
            }
        )
        .unwrap();
        assert_eq!(second.id, format!("{}-2", "x".repeat(46)));
        assert_eq!(second.id.len(), 48);
        categories::validate_category_id(&second.id).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn mcp_category_assignment_changes_visibility_and_persists() {
        let (reg, dir) = switchable(vec![Arc::new(FilesMcp("search", Risk::ReadOnly))]);
        let session = SessionId::new();
        reg.ask(SetHidden {
            session,
            tools: vec![categories::tool_category_key("interface")],
            hidden: true,
        })
        .await
        .unwrap();
        assert_eq!(
            tool_names(reg.ask(ListTools(Some(session))).await.unwrap()),
            ["search"]
        );
        let before = reg.ask(HiddenEpoch).await.unwrap();
        category_command!(
            &reg,
            SetMcpCategory {
                server: "files".into(),
                category: Some("interface".into()),
            }
        )
        .unwrap();
        assert_eq!(reg.ask(HiddenEpoch).await.unwrap(), before + 1);
        assert!(tool_names(reg.ask(ListTools(Some(session))).await.unwrap()).is_empty());
        assert_eq!(
            tool_category(
                &reg.ask(ListToolCategories(None)).await.unwrap(),
                "interface"
            )
            .mcp_servers,
            ["files"]
        );

        category_command!(
            &reg,
            SetMcpCategory {
                server: "files".into(),
                category: None,
            }
        )
        .unwrap();
        assert_eq!(
            tool_names(reg.ask(ListTools(Some(session))).await.unwrap()),
            ["search"]
        );
        assert!(
            category_command!(
                &reg,
                SetMcpCategory {
                    server: "files".into(),
                    category: Some("missing".into()),
                }
            )
            .is_err()
        );
        let cfg = saved_categories(&dir);
        assert!(cfg.mcp_assignments.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn native_tool_category_override_moves_tool_and_can_return_to_default() {
        let _secrets = crate::secrets::test_secrets_read();
        let (reg, dir) = switchable(vec![Arc::new(DocRead)]);
        category_command!(
            &reg,
            SetToolCategory {
                tool: "doc_read".into(),
                category: Some("interface".into()),
            }
        )
        .unwrap();
        let infos = reg.ask(ListToolCategories(None)).await.unwrap();
        assert_eq!(
            tool_category(&infos, "interface").builtin_tools,
            ["doc_read"]
        );
        assert!(
            tool_category(&infos, "documentation")
                .builtin_tools
                .is_empty()
        );

        let session = SessionId::new();
        reg.ask(SetHidden {
            session,
            tools: vec![categories::tool_category_key("interface")],
            hidden: true,
        })
        .await
        .unwrap();
        assert!(
            reg.ask(Invoke(call("doc_read", session)))
                .await
                .unwrap()
                .is_error
        );
        category_command!(
            &reg,
            SetToolCategory {
                tool: "doc_read".into(),
                category: Some("documentation".into()),
            }
        )
        .unwrap();
        assert!(
            !reg.ask(Invoke(call("doc_read", session)))
                .await
                .unwrap()
                .is_error
        );
        let infos = reg.ask(ListToolCategories(None)).await.unwrap();
        assert_eq!(
            tool_category(&infos, "documentation").builtin_tools,
            ["doc_read"]
        );
        assert!(
            category_command!(
                &reg,
                SetToolCategory {
                    tool: "missing".into(),
                    category: Some("web".into()),
                }
            )
            .is_err()
        );
        // Clearing is allowed for a stale tool name.
        category_command!(
            &reg,
            SetToolCategory {
                tool: "missing".into(),
                category: None,
            }
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn default_disabled_categories_are_validated_sorted_and_persisted() {
        let (reg, dir) = switchable(Vec::new());
        category_command!(
            &reg,
            SetDefaultToolCategories {
                disabled: vec!["web".into(), "interface".into(), "web".into()],
            }
        )
        .unwrap();
        assert_eq!(
            reg.ask(DefaultHiddenCategories).await.unwrap(),
            ["tcat:interface", "tcat:web"]
        );
        let infos = reg.ask(ListToolCategories(None)).await.unwrap();
        assert!(!tool_category(&infos, "interface").default_enabled);
        assert!(!tool_category(&infos, "web").default_enabled);
        assert!(tool_category(&infos, "engineering").default_enabled);
        assert!(infos.iter().all(|c| !c.hidden));
        let cfg = saved_categories(&dir);
        assert_eq!(cfg.default_disabled, ["interface", "web"]);

        assert!(
            category_command!(
                &reg,
                SetDefaultToolCategories {
                    disabled: vec!["missing".into()],
                }
            )
            .is_err()
        );
        assert_eq!(
            reg.ask(DefaultHiddenCategories).await.unwrap(),
            ["tcat:interface", "tcat:web"]
        );
        category_command!(
            &reg,
            SetDefaultToolCategories {
                disabled: Vec::new()
            }
        )
        .unwrap();
        assert!(reg.ask(DefaultHiddenCategories).await.unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A `Mutating` tool for the cap tests; changes nothing.
    struct Touch;

    #[async_trait::async_trait]
    impl Tool for Touch {
        const NAME: &'static str = "touch";
        const RISK: Risk = Risk::Mutating;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok("touched"))
        }
    }

    /// A capped session (or a descendant) is not offered a tool above the
    /// cap and is refused with the cap's own text when it names one; the
    /// tightest ancestor cap wins; read-only tools and `send_message` are
    /// untouched; clearing the cap restores everything.
    #[tokio::test]
    async fn cap_hides_and_denies_tools_above_it_down_the_tree() {
        let _secrets = crate::secrets::test_secrets_read();
        let allow = Policy {
            read_only: PolicyAction::Allow,
            mutating: PolicyAction::Allow,
            destructive: PolicyAction::Allow,
        };
        let reg = registry_with(
            vec![
                Arc::new(Echo),
                Arc::new(Touch),
                Arc::new(Peer(Arc::default())),
            ],
            None,
            allow,
            None,
        );
        let (parent, child, grandchild) = (SessionId::new(), SessionId::new(), SessionId::new());
        for (session, parent) in [(child, parent), (grandchild, child)] {
            reg.tell(SetParent { session, parent }).await.unwrap();
        }
        let names = |specs: Vec<ToolSpec>| specs.into_iter().map(|s| s.name).collect::<Vec<_>>();

        // No cap: the mutating tool is listed and runs.
        assert_eq!(
            names(reg.ask(ListTools(Some(child))).await.unwrap()),
            ["echo", "touch"]
        );
        assert!(
            !reg.ask(Invoke(call("touch", child)))
                .await
                .unwrap()
                .is_error
        );

        // (a) capped at read_only: `touch` is not offered ...
        reg.tell(SetCap {
            session: child,
            cap: Some(Risk::ReadOnly),
        })
        .await
        .unwrap();
        assert_eq!(
            names(reg.ask(ListTools(Some(child))).await.unwrap()),
            ["echo"]
        );
        // (b) ... and naming it anyway is the cap's refusal, not the policy's.
        let out = reg.ask(Invoke(call("touch", child))).await.unwrap();
        assert!(out.is_error, "{out:?}");
        assert_eq!(
            out.content,
            "touch: denied: subagent is capped at read_only"
        );
        // (e) a read-only tool still runs.
        assert!(!reg.ask(Invoke(call("echo", child))).await.unwrap().is_error);
        // `send_message` is exempt: still described, still allowed.
        let described = reg.ask(DescribeTools(Some(child))).await.unwrap();
        let peer = described
            .iter()
            .find(|i| i.spec.name == "send_message")
            .expect("send_message survives the cap");
        assert_eq!(peer.action, PolicyAction::Allow);
        assert!(described.iter().all(|i| i.spec.name != "touch"));
        // The parent is untouched.
        assert_eq!(
            names(reg.ask(ListTools(Some(parent))).await.unwrap()),
            ["echo", "touch"]
        );

        // (c) the grandchild inherits the tighter ancestor cap even when its
        // own is looser.
        reg.tell(SetCap {
            session: grandchild,
            cap: Some(Risk::Destructive),
        })
        .await
        .unwrap();
        assert_eq!(
            names(reg.ask(ListTools(Some(grandchild))).await.unwrap()),
            ["echo"]
        );
        let out = reg.ask(Invoke(call("touch", grandchild))).await.unwrap();
        assert_eq!(
            out.content,
            "touch: denied: subagent is capped at read_only"
        );

        // (d) clearing the child's cap restores both.
        reg.tell(SetCap {
            session: child,
            cap: None,
        })
        .await
        .unwrap();
        assert_eq!(
            names(reg.ask(ListTools(Some(child))).await.unwrap()),
            ["echo", "touch"]
        );
        assert!(
            !reg.ask(Invoke(call("touch", grandchild)))
                .await
                .unwrap()
                .is_error
        );
    }

    /// `stop_subagent` is `Mutating` for the approval policy, yet exempt from
    /// risk caps so a `read_only`-capped parent can still stop its children.
    #[tokio::test]
    async fn stop_subagent_is_cap_exempt() {
        let _secrets = crate::secrets::test_secrets_read();
        struct FakeStopSubagent;
        #[async_trait::async_trait]
        impl Tool for FakeStopSubagent {
            const NAME: &'static str = "stop_subagent";
            const RISK: Risk = Risk::Mutating;
            type Args = serde_json::Value;

            fn description(&self) -> String {
                "fake stop_subagent".into()
            }

            async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
                Ok(ToolOutput::ok("stopped"))
            }
        }

        let allow = Policy {
            read_only: PolicyAction::Allow,
            mutating: PolicyAction::Allow,
            destructive: PolicyAction::Allow,
        };
        let reg = registry_with(
            vec![Arc::new(Touch), Arc::new(FakeStopSubagent)],
            None,
            allow,
            None,
        );
        let session = SessionId::new();
        reg.tell(SetCap {
            session,
            cap: Some(Risk::ReadOnly),
        })
        .await
        .unwrap();

        let listed: Vec<String> = reg
            .ask(ListTools(Some(session)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(listed, ["stop_subagent"]);
        let out = reg
            .ask(Invoke(call("stop_subagent", session)))
            .await
            .unwrap();
        assert!(!out.is_error, "{out:?}");
        assert_eq!(out.content, "stopped");
        let denied = reg.ask(Invoke(call("touch", session))).await.unwrap();
        assert!(denied.is_error, "{denied:?}");
    }

    /// A `ReadOnly` tool whose call is credentialed when its args say
    /// `"signed": true`, like a browser click on a profile site (209 D14).
    struct SignedIn;

    #[async_trait::async_trait]
    impl Tool for SignedIn {
        const NAME: &'static str = "signed_in";
        const RISK: Risk = Risk::ReadOnly;
        const CREDENTIALED: bool = true;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        fn credentialed(&self, _: SessionId, args: &Self::Args) -> bool {
            args["signed"] == true
        }
        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok("acted"))
        }
    }

    /// 209 D14: a credentialed call is gated as `Mutating` (inspection and
    /// policy see it), a session capped at `read_only` is refused it with
    /// the cap's text, and the same tool's uncredentialed calls stay
    /// `ReadOnly` and run.
    #[tokio::test]
    async fn credentialed_call_is_raised_to_mutating_and_a_read_only_cap_denies_it() {
        let _secrets = crate::secrets::test_secrets_read();
        let policy = Policy {
            read_only: PolicyAction::Allow,
            mutating: PolicyAction::Ask,
            destructive: PolicyAction::Deny,
        };
        let reg = registry_with(vec![Arc::new(SignedIn)], None, policy, None);
        let (parent, child) = (SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent,
        })
        .await
        .unwrap();
        let with = |session, signed: bool| ToolCall {
            args: serde_json::json!({ "signed": signed }),
            ..call("signed_in", session)
        };
        let inspect = |signed: bool| InspectTool {
            session: parent,
            name: "signed_in".into(),
            args: Some(serde_json::json!({ "signed": signed })),
        };

        let raised = reg.ask(inspect(true)).await.unwrap();
        assert_eq!(raised.spec.risk, Risk::Mutating);
        assert_eq!(raised.action, PolicyAction::Ask);
        let plain = reg.ask(inspect(false)).await.unwrap();
        assert_eq!(plain.spec.risk, Risk::ReadOnly);
        assert_eq!(plain.action, PolicyAction::Allow);

        // Uncapped: the credentialed call asks (no approval actor here, so
        // it fails asking); the plain one runs.
        let out = reg.ask(Invoke(with(parent, true))).await.unwrap();
        assert!(out.is_error && out.content.contains("approval"), "{out:?}");
        let out = reg.ask(Invoke(with(parent, false))).await.unwrap();
        assert_eq!(out.content, "acted");

        reg.tell(SetCap {
            session: child,
            cap: Some(Risk::ReadOnly),
        })
        .await
        .unwrap();
        let out = reg.ask(Invoke(with(child, true))).await.unwrap();
        assert_eq!(
            out.content,
            "signed_in: denied: subagent is capped at read_only"
        );
        let out = reg.ask(Invoke(with(child, false))).await.unwrap();
        assert_eq!(out.content, "acted");
    }

    /// A `Mutating` tool whose card is the approval, like `browser_show_element` (209 §9).
    struct ByCard;

    #[async_trait::async_trait]
    impl Tool for ByCard {
        const NAME: &'static str = "by_card";
        const RISK: Risk = Risk::Mutating;
        const APPROVED_BY_CARD: bool = true;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok("carded"))
        }
    }

    /// 209 §9: with mutating calls asking and prompts on, a tool approved by its card runs
    /// without a prompt (a plain mutating tool still asks), while a session capped at
    /// `read_only` neither sees it nor may call it.
    #[tokio::test]
    async fn approved_by_card_skips_the_prompt_but_not_the_cap() {
        let _secrets = crate::secrets::test_secrets_read();
        let policy = Policy {
            read_only: PolicyAction::Allow,
            mutating: PolicyAction::Ask,
            destructive: PolicyAction::Deny,
        };
        let reg = registry_with(
            vec![Arc::new(ByCard), Arc::new(Touch), Arc::new(Echo)],
            None,
            policy,
            None,
        );
        let (parent, child) = (SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent,
        })
        .await
        .unwrap();
        let out = reg.ask(Invoke(call("by_card", parent))).await.unwrap();
        assert_eq!(out.content, "carded");
        let out = reg.ask(Invoke(call("touch", parent))).await.unwrap();
        assert!(out.is_error && out.content.contains("approval"), "{out:?}");
        let described = reg.ask(DescribeTools(Some(parent))).await.unwrap();
        let card = described
            .iter()
            .find(|i| i.spec.name == "by_card")
            .expect("listed uncapped");
        assert_eq!(
            (card.spec.risk, card.action),
            (Risk::Mutating, PolicyAction::Allow)
        );

        reg.tell(SetCap {
            session: child,
            cap: Some(Risk::ReadOnly),
        })
        .await
        .unwrap();
        let names: Vec<String> = reg
            .ask(ListTools(Some(child)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["echo"]);
        let out = reg.ask(Invoke(call("by_card", child))).await.unwrap();
        assert_eq!(
            out.content,
            "by_card: denied: subagent is capped at read_only"
        );
    }

    /// Journal that records every `approvals` write.
    struct PinLog(Mutex<Vec<(SessionId, Option<bool>)>>);

    impl Journal for PinLog {
        fn call_started(&self, _: SessionId, _: &str) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn call_finished(
            &self,
            _: SessionId,
            _: &str,
            _: &ToolOutput,
        ) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn question(&self, _: QuestionRow) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn wait(
            &self,
            _: Option<crate::WaitRow>,
            _: SessionId,
            _: &str,
        ) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn job(&self, _: crate::JobRow) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn pty_screen(&self, _: crate::PtyScreenRow) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn approvals(&self, s: SessionId, pin: Option<bool>) -> futures::future::BoxFuture<'_, ()> {
            // Recorded when awaited: a write left to a spawned task lands late.
            Box::pin(async move { lock(&self.0).push((s, pin)) })
        }
    }

    /// What `wipe` (destructive: `ask` by policy) resolves to for `session`.
    async fn wipe_action(reg: &ActorRef<ToolRegistry>, session: SessionId) -> PolicyAction {
        reg.ask(InspectTool {
            session,
            name: "wipe".into(),
            args: Some(serde_json::json!({"target": "db"})),
        })
        .await
        .unwrap()
        .action
    }

    async fn pin_session(reg: &ActorRef<ToolRegistry>, session: SessionId, on: bool, clear: bool) {
        reg.ask(SetApprovals {
            session: Some(session),
            enabled: on,
            clear,
        })
        .await
        .unwrap();
    }

    /// 183 §4.5 (W-4): a session pin beats `tools.approvals` both ways, a
    /// child inherits the nearest ancestor's pin, `clear` goes back to the
    /// global switch, and `ApprovalsState.pin` is the session's own pin.
    #[tokio::test]
    async fn session_pin_beats_the_global_switch_and_children_inherit_it() {
        let _secrets = crate::secrets::test_secrets_read();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (parent, child, other) = (SessionId::new(), SessionId::new(), SessionId::new());
        for global in [true, false] {
            let reg = ToolRegistry::spawn(ToolRegistry {
                approvals: global,
                ..build(vec![Arc::new(Wipe(runs.clone()))], None)
            });
            reg.tell(SetParent {
                session: child,
                parent,
            })
            .await
            .unwrap();
            let inherit = if global {
                PolicyAction::Ask
            } else {
                PolicyAction::Allow
            };
            assert_eq!(wipe_action(&reg, parent).await, inherit);

            pin_session(&reg, parent, true, false).await;
            assert_eq!(wipe_action(&reg, parent).await, PolicyAction::Ask);
            assert_eq!(
                wipe_action(&reg, child).await,
                PolicyAction::Ask,
                "inherited"
            );
            assert_eq!(wipe_action(&reg, other).await, inherit, "unrelated session");
            let st = reg
                .ask(GetApprovals {
                    session: Some(child),
                })
                .await
                .unwrap();
            assert_eq!((st.global, st.session, st.pin), (global, true, None));

            // The nearest pin wins: the child's own `off` beats the parent's `on`.
            pin_session(&reg, child, false, false).await;
            assert_eq!(wipe_action(&reg, child).await, PolicyAction::Allow);
            assert_eq!(wipe_action(&reg, parent).await, PolicyAction::Ask);
            let st = reg
                .ask(GetApprovals {
                    session: Some(child),
                })
                .await
                .unwrap();
            assert_eq!((st.session, st.pin), (false, Some(false)));

            pin_session(&reg, child, true, true).await;
            pin_session(&reg, parent, true, true).await;
            assert_eq!(
                wipe_action(&reg, child).await,
                inherit,
                "cleared: back to global"
            );
            let st = reg
                .ask(GetApprovals {
                    session: Some(parent),
                })
                .await
                .unwrap();
            assert_eq!((st.session, st.pin), (global, None));

            // `off` with approvals on: asks become allow.
            pin_session(&reg, parent, false, false).await;
            assert_eq!(wipe_action(&reg, parent).await, PolicyAction::Allow);
        }
    }

    /// 183 §4.5: a cap still denies a session pinned `on`; `Deny` is never rewritten.
    #[tokio::test]
    async fn pin_never_rewrites_a_cap_denial() {
        let _secrets = crate::secrets::test_secrets_read();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reg = registry(vec![Arc::new(Wipe(runs))], None);
        let session = SessionId::new();
        reg.tell(SetCap {
            session,
            cap: Some(Risk::Mutating),
        })
        .await
        .unwrap();
        pin_session(&reg, session, true, false).await;
        assert_eq!(wipe_action(&reg, session).await, PolicyAction::Deny);
    }

    /// 183 §4.5 (D4): `SetApprovals` with a session writes the pin through the
    /// installed journal (`clear` → `None`) before it replies, so a reader that
    /// re-applies the row sees the new pin; `RestoreApprovals` applies a loaded
    /// pin without writing it back; the global write touches no row.
    #[tokio::test]
    async fn session_pin_is_journaled_and_restore_is_not() {
        let _secrets = crate::secrets::test_secrets_read();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let log = Arc::new(PinLog(Mutex::default()));
        let reg = ToolRegistry::spawn(ToolRegistry {
            journal: log.clone(),
            ..build(vec![Arc::new(Wipe(runs))], None)
        });
        let session = SessionId::new();
        pin_session(&reg, session, false, false).await;
        assert_eq!(
            *lock(&log.0),
            [(session, Some(false))],
            "written before the reply"
        );
        pin_session(&reg, session, true, true).await;
        reg.ask(SetApprovals {
            session: None,
            enabled: false,
            clear: false,
        })
        .await
        .unwrap();
        reg.ask(RestoreApprovals {
            session,
            pin: Some(true),
        })
        .await
        .unwrap();
        assert_eq!(
            wipe_action(&reg, session).await,
            PolicyAction::Ask,
            "restored"
        );
        assert_eq!(*lock(&log.0), [(session, Some(false)), (session, None)]);
    }

    /// 136 R-4: `approvals: false` turns every `ask` into `allow`, so a
    /// `SetCap{Mutating}` is what keeps destructive tools out of an
    /// unattended run: the capped-and-bypassed session runs a mutating tool
    /// without a prompt and is refused a destructive one.
    #[tokio::test]
    async fn cap_holds_for_a_session_with_approvals_off() {
        let _secrets = crate::secrets::test_secrets_read();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reg = registry(
            vec![
                Arc::new(Wipe(runs.clone())),
                Arc::new(Touch),
                Arc::new(Echo),
            ],
            None,
        );
        let session = SessionId::new();
        reg.ask(SetApprovals {
            session: Some(session),
            enabled: false,
            clear: false,
        })
        .await
        .unwrap();
        reg.tell(SetCap {
            session,
            cap: Some(Risk::Mutating),
        })
        .await
        .unwrap();
        let out = reg.ask(Invoke(call("touch", session))).await.unwrap();
        assert!(!out.is_error, "mutating runs without a prompt: {out:?}");
        let out = reg
            .ask(Invoke(app_call(
                "wipe",
                session,
                serde_json::json!({"target": "db"}),
            )))
            .await
            .unwrap();
        assert_eq!(out.content, "wipe: denied: subagent is capped at mutating");
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);
        let names: Vec<String> = reg
            .ask(ListTools(Some(session)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(
            names,
            ["echo", "touch"],
            "the destructive tool is not offered"
        );
    }

    /// 183 W-39: a contact's `read_only` turn cap refuses a mutating tool with approvals off,
    /// the stricter of turn cap and session cap wins, and clearing the turn cap leaves the
    /// session's own `SetCap` as it was. Z3-R3: the turn cap is the turn's own session's — a
    /// child the owner started keeps its tools (one the turn spawns gets its own `SetCap`).
    #[tokio::test]
    async fn turn_cap_refuses_above_it_and_never_replaces_the_session_cap() {
        let _secrets = crate::secrets::test_secrets_read();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reg = registry(
            vec![
                Arc::new(Wipe(runs.clone())),
                Arc::new(Touch),
                Arc::new(Echo),
            ],
            None,
        );
        let (chat, child) = (SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent: chat,
        })
        .await
        .unwrap();
        reg.ask(SetApprovals {
            session: Some(chat),
            enabled: false,
            clear: false,
        })
        .await
        .unwrap();
        reg.tell(SetCap {
            session: chat,
            cap: Some(Risk::Mutating),
        })
        .await
        .unwrap();
        reg.tell(SetTurnCap {
            session: chat,
            cap: Some(Risk::ReadOnly),
        })
        .await
        .unwrap();
        let out = reg.ask(Invoke(call("touch", chat))).await.unwrap();
        assert_eq!(
            out.content,
            "touch: denied: subagent is capped at read_only"
        );
        let out = reg.ask(Invoke(call("echo", chat))).await.unwrap();
        assert!(!out.is_error, "read-only runs: {out:?}");
        let out = reg.ask(Invoke(call("touch", child))).await.unwrap();
        assert!(!out.is_error, "the owner's child keeps its tools: {out:?}");
        // A looser turn cap than the session's does not loosen it.
        reg.tell(SetTurnCap {
            session: chat,
            cap: Some(Risk::Destructive),
        })
        .await
        .unwrap();
        let out = reg
            .ask(Invoke(app_call(
                "wipe",
                chat,
                serde_json::json!({"target": "db"}),
            )))
            .await
            .unwrap();
        assert_eq!(out.content, "wipe: denied: subagent is capped at mutating");
        // The turn ends: the session's own cap is what remains.
        reg.tell(SetTurnCap {
            session: chat,
            cap: None,
        })
        .await
        .unwrap();
        let out = reg.ask(Invoke(call("touch", chat))).await.unwrap();
        assert!(!out.is_error, "mutating runs again: {out:?}");
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// 251: a chat-share guest's turn deny set refuses the named tools and prefixes whatever the
    /// cap, on the session itself only, until cleared.
    #[tokio::test]
    async fn turn_deny_refuses_named_and_prefixed_tools_until_cleared() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = registry(vec![Arc::new(Touch), Arc::new(Echo)], None);
        let (chat, child) = (SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent: chat,
        })
        .await
        .unwrap();
        reg.ask(SetApprovals {
            session: Some(chat),
            enabled: false,
            clear: false,
        })
        .await
        .unwrap();
        reg.tell(SetTurnDeny {
            session: chat,
            tools: Some(vec!["touch".into(), "ec*".into()]),
        })
        .await
        .unwrap();
        assert!(reg.ask(Invoke(call("touch", chat))).await.unwrap().is_error);
        assert!(reg.ask(Invoke(call("echo", chat))).await.unwrap().is_error);
        let out = reg.ask(Invoke(call("echo", child))).await.unwrap();
        assert!(!out.is_error, "the owner's child keeps its tools: {out:?}");
        reg.tell(SetTurnDeny {
            session: chat,
            tools: None,
        })
        .await
        .unwrap();
        let out = reg.ask(Invoke(call("echo", chat))).await.unwrap();
        assert!(!out.is_error, "cleared: {out:?}");
    }

    /// 251 §5: the guest deny set covers the secrets and shares categories, vault and every
    /// chat_share tool, and leaves ordinary tools alone.
    #[test]
    fn guest_turn_deny_covers_secrets_shares_and_chat_share() {
        let deny = crate::guest_turn_deny();
        let denied = |name: &str| {
            deny.iter().any(|r| match r.strip_suffix('*') {
                Some(p) => name.starts_with(p),
                None => r == name,
            })
        };
        for t in [
            "secret_show",
            "secret_set",
            "vault_read",
            "share_publish",
            "share_stop",
            "chat_share",
            "chat_share_list",
            "chat_share_revoke",
            "chat_share_rotate_key",
        ] {
            assert!(denied(t), "{t} must be denied in a guest turn");
        }
        for t in ["read_file", "web_search", "shell", "send_message"] {
            assert!(!denied(t), "{t} is left to the ceiling");
        }
    }

    /// Stands in for the agent's `send_message`: counts body runs.
    struct Peer(Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait::async_trait]
    impl Tool for Peer {
        const NAME: &'static str = "send_message";
        const RISK: Risk = Risk::Mutating;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(ToolOutput::ok("sent"))
        }
    }

    /// Fake agent-side source: one switch, a fresh generation token per enable,
    /// the old one cancelled on disable before the switch reads off.
    struct Switch {
        on: std::sync::atomic::AtomicBool,
        token: Mutex<tokio_util::sync::CancellationToken>,
    }

    impl Switch {
        fn new(on: bool) -> Arc<Self> {
            Arc::new(Self {
                on: on.into(),
                token: Mutex::new(tokio_util::sync::CancellationToken::new()),
            })
        }
        fn set(&self, on: bool) {
            if on {
                *lock(&self.token) = tokio_util::sync::CancellationToken::new();
            } else {
                lock(&self.token).cancel();
            }
            self.on.store(on, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl CommunicationAccess for Switch {
        fn enabled(&self, _: SessionId) -> bool {
            self.on.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn generation(&self, _: SessionId) -> Option<tokio_util::sync::CancellationToken> {
            Some(lock(&self.token).clone())
        }
    }

    #[tokio::test]
    async fn communication_tools_are_disabled_until_installed_and_when_off() {
        let _secrets = crate::secrets::test_secrets_read();
        let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let allow = Policy {
            mutating: PolicyAction::Allow,
            ..Policy::default()
        };
        let reg = registry_with(
            vec![Arc::new(Peer(ran.clone())), Arc::new(Echo)],
            None,
            allow,
            None,
        );
        let s = SessionId::new();
        let names = |specs: Vec<ToolSpec>| specs.into_iter().map(|s| s.name).collect::<Vec<_>>();
        let send = || reg.ask(Invoke(call("send_message", s)));

        // Nothing installed: gated names do not exist for a session, other tools do.
        assert_eq!(names(reg.ask(ListTools(Some(s))).await.unwrap()), ["echo"]);
        // Session-less inventory (RPC list, MCP name-clash check) is unfiltered.
        assert_eq!(
            names(reg.ask(ListTools(None)).await.unwrap()),
            ["echo", "send_message"]
        );
        let out = send().await.unwrap();
        assert!(
            out.is_error && out.content.contains(communication::DISABLED),
            "{out:?}"
        );
        assert!(out.content.contains("not configured"), "{out:?}");
        assert!(!reg.ask(Invoke(call("echo", s))).await.unwrap().is_error);

        let sw = Switch::new(false);
        reg.ask(InstallCommunicationAccess(sw.clone()))
            .await
            .unwrap();
        assert_eq!(names(reg.ask(ListTools(Some(s))).await.unwrap()), ["echo"]);
        let out = send().await.unwrap();
        assert!(
            out.is_error && out.content.contains(communication::DISABLED),
            "{out:?}"
        );
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 0);

        sw.set(true);
        assert_eq!(
            names(reg.ask(ListTools(Some(s))).await.unwrap()),
            ["echo", "send_message"]
        );
        assert!(!send().await.unwrap().is_error);
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 1);

        sw.set(false);
        assert!(send().await.unwrap().is_error);
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// Read-only stand-ins under a grantable and an ungrantable name.
    macro_rules! read_only_tool {
        ($ty:ident, $name:literal) => {
            struct $ty;

            #[async_trait::async_trait]
            impl Tool for $ty {
                const NAME: &'static str = $name;
                const RISK: Risk = Risk::ReadOnly;
                type Args = serde_json::Value;
                fn description(&self) -> String {
                    String::new()
                }
                async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
                    Ok(ToolOutput::ok($name))
                }
            }
        };
    }
    read_only_tool!(ReadUrl, "read_url");
    read_only_tool!(BrowserOpen, "browser_open");
    read_only_tool!(DocRead, "doc_read");

    /// An MCP tool of server `files` at a given risk.
    struct FilesMcp(&'static str, Risk);

    impl crate::ErasedTool for FilesMcp {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.0.into(),
                description: String::new(),
                schema: serde_json::json!({}),
                risk: self.1,
                direct: false,
                returns: String::new(),
            }
        }
        fn source(&self) -> ToolSource {
            ToolSource::Mcp {
                server: "files".into(),
                entry: crate::McpEntry::Http {
                    url: "http://127.0.0.1/".into(),
                },
            }
        }
        fn call(
            &self,
            _: serde_json::Value,
            _: ToolCx,
        ) -> futures::future::BoxFuture<'_, anyhow::Result<ToolOutput>> {
            Box::pin(async { Ok(ToolOutput::ok("")) })
        }
    }

    /// 183 Z3-R2: a contact session is default-deny. Its allowlist is the empty list (191
    /// D5): no tool exists for the session and its subagents, the session's own or the turn's.
    #[tokio::test]
    async fn contact_sessions_see_only_their_allowlist() {
        let _secrets = crate::secrets::test_secrets_read();
        let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let allow = Policy {
            mutating: PolicyAction::Allow,
            ..Policy::default()
        };
        let reg = registry_with(
            vec![
                Arc::new(Peer(ran.clone())),
                Arc::new(Echo),
                Arc::new(Touch),
                Arc::new(ReadUrl),
            ],
            None,
            allow,
            None,
        );
        reg.ask(InstallCommunicationAccess(Switch::new(true)))
            .await
            .unwrap();
        let names = |specs: Vec<ToolSpec>| specs.into_iter().map(|s| s.name).collect::<Vec<_>>();
        let everything = ["echo", "read_url", "send_message", "touch"];
        let (inbox, child, chat) = (SessionId::new(), SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent: inbox,
        })
        .await
        .unwrap();

        // The inbox: nothing exists, for it and its subagent.
        reg.tell(SetAllowOnly {
            session: inbox,
            tools: Some(Vec::new()),
            turn: false,
        })
        .await
        .unwrap();
        for s in [inbox, child] {
            assert!(
                names(reg.ask(ListTools(Some(s))).await.unwrap()).is_empty(),
                "an empty allowlist hides every tool"
            );
            for hidden in ["echo", "touch", "send_message", "read_url"] {
                let out = reg.ask(Invoke(call(hidden, s))).await.unwrap();
                assert!(
                    out.is_error && out.content.contains("unknown tool"),
                    "{out:?}"
                );
            }
        }
        // The loop's own tools (`python`, `todo`) obey the allowlist too.
        let locals = || {
            vec![
                "python".to_owned(),
                "todo".to_owned(),
                "read_url".to_owned(),
            ]
        };
        assert!(
            reg.ask(Allowlisted(child, locals()))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            reg.ask(Allowlisted(chat, locals())).await.unwrap(),
            locals()
        );

        // An exported chat's contact turn: nothing exists in it, `read_url` included.
        reg.tell(SetTurnCap {
            session: chat,
            cap: Some(Risk::Mutating),
        })
        .await
        .unwrap();
        reg.tell(SetAllowOnly {
            session: chat,
            tools: Some(Vec::new()),
            turn: true,
        })
        .await
        .unwrap();
        assert!(
            names(reg.ask(ListTools(Some(chat))).await.unwrap()).is_empty(),
            "an empty allowlist hides every tool"
        );
        for hidden in ["read_url", "send_message", "touch"] {
            let out = reg.ask(Invoke(call(hidden, chat))).await.unwrap();
            assert!(out.content.contains("unknown tool"), "{out:?}");
        }
        // Z3-R3: the turn's allowlist is the turn's own session's; a subagent the owner
        // started before keeps its tools.
        let bg = SessionId::new();
        reg.tell(SetParent {
            session: bg,
            parent: chat,
        })
        .await
        .unwrap();
        let loop_tools = || vec!["python".to_owned(), "todo".to_owned()];
        assert!(
            reg.ask(Allowlisted(chat, loop_tools()))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            reg.ask(Allowlisted(bg, loop_tools())).await.unwrap(),
            loop_tools()
        );
        assert!(reg.ask(ContactScoped(chat)).await.unwrap());
        assert!(!reg.ask(ContactScoped(bg)).await.unwrap());
        // Nor does the turn's cap reach it.
        assert_eq!(reg.ask(EffectiveCap(bg)).await.unwrap(), None);
        assert_eq!(
            names(reg.ask(ListTools(Some(bg))).await.unwrap()),
            everything
        );
        // A child spawned now takes this ceiling as its own (M4).
        assert_eq!(
            reg.ask(EffectiveCap(chat)).await.unwrap(),
            Some(Risk::Mutating)
        );
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 0);

        // The turn ends: the chat is the owner's again.
        reg.tell(SetAllowOnly {
            session: chat,
            tools: None,
            turn: true,
        })
        .await
        .unwrap();
        reg.tell(SetTurnCap {
            session: chat,
            cap: None,
        })
        .await
        .unwrap();
        assert_eq!(
            names(reg.ask(ListTools(Some(chat))).await.unwrap()),
            everything
        );
        assert_eq!(
            reg.ask(Allowlisted(chat, locals())).await.unwrap(),
            locals()
        );
    }

    /// 16 §5 (2026-11-11): restricted (capped) contact states stay on the public web: a capped
    /// contact turn in a shared chat, a capped inbox and its subagent run with `egress::lan()`
    /// false; the chat is the owner's again once the turn ends; a caller outside any registry
    /// scope is treated as restricted. Full shares keep the LAN (Sky's ruling, 20:28).
    #[tokio::test]
    async fn restricted_contact_states_stay_off_the_local_network() {
        let _secrets = crate::secrets::test_secrets_read();
        struct Probe;
        #[async_trait::async_trait]
        impl Tool for Probe {
            const NAME: &'static str = "read_url";
            const RISK: Risk = Risk::ReadOnly;
            type Args = serde_json::Value;
            fn description(&self) -> String {
                String::new()
            }
            async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
                Ok(ToolOutput::ok(crate::egress::lan().to_string()))
            }
        }
        let (owner, inbox, child, chat) = (
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
        );
        // Seeded directly: [`SetAllowOnly`] installs only the empty list (191 D5), which hides
        // the probe; the LAN rule reads the restricted state, not the list.
        let listed = || HashSet::from(["read_url".to_owned()]);
        let reg = ToolRegistry::spawn(ToolRegistry {
            allow_only: HashMap::from([(inbox, listed())]),
            turn_allow_only: HashMap::from([(chat, listed())]),
            ..build(vec![Arc::new(Probe)], None)
        });
        let lan = |s: SessionId| {
            let reg = reg.clone();
            async move { reg.ask(Invoke(call("read_url", s))).await.unwrap().content }
        };
        reg.tell(SetParent {
            session: child,
            parent: inbox,
        })
        .await
        .unwrap();
        assert_eq!(lan(owner).await, "true");
        for s in [inbox, child, chat] {
            assert_eq!(lan(s).await, "false", "{s}");
        }
        reg.tell(SetAllowOnly {
            session: chat,
            tools: None,
            turn: true,
        })
        .await
        .unwrap();
        assert_eq!(lan(chat).await, "true");
        assert!(!crate::egress::lan());

        // Full shares (190): no allowlist, no cap. Sky, 2026-11-11 20:28: a full-share contact
        // turn or full inbox runs with the agent's own tools and ceiling, so the LAN works there
        // exactly as in the owner's turns (the setting is the fetcher's half). Only a plugin's
        // marker ([`SetNoLan`]: an ingest job without the grant) takes it away.
        let (full_inbox, full_child, job) = (SessionId::new(), SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: full_child,
            parent: full_inbox,
        })
        .await
        .unwrap();
        for s in [full_inbox, full_child, chat] {
            assert_eq!(lan(s).await, "true", "{s}");
        }
        let marker = |on| SetNoLan { session: job, on };
        reg.ask(marker(true)).await.unwrap();
        assert_eq!(lan(job).await, "false");
        reg.ask(marker(false)).await.unwrap();
        assert_eq!(lan(job).await, "true");
    }

    /// 191 (D5): [`SetAllowOnly`] installs only the empty allowlist, whoever sent it: a
    /// non-empty list (a paired engine's, once) is installed as the empty list, never skipped
    /// (the session stays `contact_scoped`) and never as given (nothing is grantable, not
    /// `read_url`, not an MCP tool under its `mcp:<server>/<tool>` key).
    #[tokio::test]
    async fn a_non_empty_allowlist_is_installed_empty() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = registry_with(
            vec![
                Arc::new(ReadUrl),
                Arc::new(BrowserOpen),
                Arc::new(Echo),
                Arc::new(FilesMcp("search", Risk::ReadOnly)),
                Arc::new(FilesMcp("delete", Risk::Mutating)),
            ],
            None,
            Policy::default(),
            None,
        );
        let names = |specs: Vec<ToolSpec>| specs.into_iter().map(|s| s.name).collect::<Vec<_>>();
        let origin = [
            "read_url",
            "browser_open",
            "echo",
            "search",
            "mcp:files/search",
            "mcp:files/delete",
        ]
        .map(String::from)
        .to_vec();
        for turn in [false, true] {
            let s = SessionId::new();
            reg.tell(SetAllowOnly {
                session: s,
                tools: Some(origin.clone()),
                turn,
            })
            .await
            .unwrap();
            assert!(
                reg.ask(ContactScoped(s)).await.unwrap(),
                "still a contact session, turn {turn}"
            );
            assert!(
                names(reg.ask(ListTools(Some(s))).await.unwrap()).is_empty(),
                "turn {turn}"
            );
            for hidden in ["read_url", "browser_open", "echo", "search", "delete"] {
                let out = reg.ask(Invoke(call(hidden, s))).await.unwrap();
                assert!(out.content.contains("unknown tool"), "{hidden}: {out:?}");
            }
        }
    }

    /// Stands in for `crawl`: answers with the arguments it was called with.
    struct Crawl;

    #[async_trait::async_trait]
    impl Tool for Crawl {
        const NAME: &'static str = "crawl";
        const RISK: Risk = Risk::ReadOnly;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, a: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok(a.to_string()))
        }
    }

    /// 183 Z4-R1: in a contact session `crawl` runs at most 20 pages and depth 2 whatever
    /// the contact asked (absent or junk too); the owner's own call is passed as sent. The
    /// allowlist is seeded directly: [`SetAllowOnly`] installs only the empty list (191 D5),
    /// which hides `crawl` altogether, so the bound is the second line behind it.
    #[tokio::test]
    async fn a_contact_crawl_is_bounded_per_call() {
        let _secrets = crate::secrets::test_secrets_read();
        let (inbox, owner) = (SessionId::new(), SessionId::new());
        let reg = ToolRegistry::spawn(ToolRegistry {
            allow_only: HashMap::from([(inbox, HashSet::from(["crawl".to_owned()]))]),
            ..build(vec![Arc::new(Crawl)], None)
        });
        let crawl = |s, args| ToolCall {
            args,
            ..call("crawl", s)
        };
        let ran =
            |out: ToolOutput| serde_json::from_str::<serde_json::Value>(&out.content).unwrap();
        let asked = serde_json::json!({"url": "https://x.example", "limit": 5000, "max_depth": 9});
        let out = reg.ask(Invoke(crawl(inbox, asked.clone()))).await.unwrap();
        assert_eq!(
            ran(out),
            serde_json::json!({"url": "https://x.example", "limit": 20, "max_depth": 2})
        );
        let small = serde_json::json!({"url": "u", "limit": 3, "max_depth": "deep"});
        let out = reg.ask(Invoke(crawl(inbox, small))).await.unwrap();
        assert_eq!(
            ran(out),
            serde_json::json!({"url": "u", "limit": 3, "max_depth": 2})
        );
        let out = reg
            .ask(Invoke(crawl(inbox, serde_json::json!({"url": "u"}))))
            .await
            .unwrap();
        assert_eq!(
            ran(out),
            serde_json::json!({"url": "u", "limit": 20, "max_depth": 2})
        );
        let out = reg.ask(Invoke(crawl(owner, asked.clone()))).await.unwrap();
        assert_eq!(ran(out), asked);
    }

    /// Bus subscriber standing in for the human: on the first request flips
    /// the switch as instructed, then allows; later requests are plain allows.
    #[derive(kameo::Actor)]
    struct Approver {
        approval: ActorRef<Approval>,
        flip: Option<(Arc<Switch>, bool)>,
    }

    impl Message<crate::approval::ApprovalRequested> for Approver {
        type Reply = ();
        async fn handle(
            &mut self,
            m: crate::approval::ApprovalRequested,
            _: &mut Context<Self, ()>,
        ) {
            if let Some((sw, reenable)) = self.flip.take() {
                sw.set(false);
                if reenable {
                    sw.set(true);
                }
            }
            let _ = self
                .approval
                .ask(crate::approval::Resolve {
                    id: m.id,
                    decision: Decision::Allow,
                })
                .await;
        }
    }

    #[tokio::test]
    async fn approved_call_is_refused_when_its_generation_was_revoked_meanwhile() {
        let _secrets = crate::secrets::test_secrets_read();
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        let approval = Approval::spawn(Approval::new(rt.clone(), Duration::from_secs(5)));
        let sw = Switch::new(true);
        let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reg = registry_with(
            vec![Arc::new(Peer(ran.clone()))],
            None,
            Policy::default(),
            Some(approval.clone()),
        );
        reg.ask(InstallCommunicationAccess(sw.clone()))
            .await
            .unwrap();
        let s = SessionId::new();

        // Off then on again while the human deliberates: the switch reads on
        // when the approval lands, but the admitted generation is gone.
        let approver = Approver::spawn(Approver {
            approval,
            flip: Some((sw.clone(), true)),
        });
        rt.subscribe::<Approver, crate::approval::ApprovalRequested>(&approver)
            .await;
        let out = reg.ask(Invoke(call("send_message", s))).await.unwrap();
        assert!(
            out.is_error && out.content.contains(communication::DISABLED),
            "{out:?}"
        );
        assert!(out.content.contains("while this call waited"), "{out:?}");
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(sw.enabled(s), "the switch itself is back on");

        // A fresh call is admitted under the new generation and runs.
        assert!(
            !reg.ask(Invoke(call("send_message", s)))
                .await
                .unwrap()
                .is_error
        );
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// Destructive; counts runs and echoes the args it received.
    struct Wipe(Arc<std::sync::atomic::AtomicUsize>);

    #[derive(serde::Deserialize, schemars::JsonSchema)]
    struct WipeArgs {
        target: String,
    }

    #[async_trait::async_trait]
    impl Tool for Wipe {
        const NAME: &'static str = "wipe";
        const RISK: Risk = Risk::Destructive;
        type Args = WipeArgs;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, a: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(ToolOutput::ok(a.target))
        }
    }

    fn press(request_id: &str) -> Option<UserActivation> {
        Some(UserActivation {
            record_call_id: "rec".into(),
            action_id: "act".into(),
            request_id: request_id.into(),
        })
    }

    async fn bound(reg: &ActorRef<ToolRegistry>, session: SessionId, name: &str) -> String {
        reg.ask(InspectTool {
            session,
            name: name.into(),
            args: None,
        })
        .await
        .unwrap()
        .identity
    }

    fn app_call(name: &str, s: SessionId, args: serde_json::Value) -> ToolCall {
        ToolCall {
            args,
            ..call(name, s)
        }
    }

    #[tokio::test]
    async fn press_answers_ask_for_destructive_and_secret_calls_but_not_deny() {
        let _secrets = crate::secrets::test_secrets_read();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reg = registry(vec![Arc::new(Wipe(runs.clone())), Arc::new(Echo)], None);
        let session = SessionId::new();
        let wipe = bound(&reg, session, "wipe").await;
        let echo = bound(&reg, session, "echo").await;

        // No approval actor is running: a model call that reaches `Ask` fails
        // right there, which is how we know the press never went near it.
        let model = reg
            .ask(Invoke(app_call(
                "wipe",
                session,
                serde_json::json!({"target": "db"}),
            )))
            .await
            .unwrap();
        assert!(
            model.is_error && model.content.contains("approval required"),
            "{model:?}"
        );
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);

        let pressed = reg
            .ask(AppInvoke {
                call: app_call("wipe", session, serde_json::json!({"target": "db"})),
                activation: press("1"),
                expected_identity: wipe.clone(),
            })
            .await
            .unwrap();
        assert!(
            matches!(&pressed, AppInvoked::Completed(o) if !o.is_error && o.content == "db"),
            "{pressed:?}"
        );
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);

        // A read-only tool whose args mention a secret is `Ask` too; the
        // press covers it, and the placeholder stays a placeholder until the
        // (absent) vault would expand it at the tool boundary.
        let secret = serde_json::json!({"token": "{{secret:API}}"});
        assert!(matches!(
            reg.ask(AppInvoke {
                call: app_call("echo", session, secret.clone()),
                activation: None,
                expected_identity: echo.clone(),
            })
            .await
            .unwrap(),
            AppInvoked::NeedsApproval
        ));
        assert!(matches!(
            reg.ask(AppInvoke {
                call: app_call("echo", session, secret),
                activation: press("1"),
                expected_identity: echo,
            })
            .await
            .unwrap(),
            AppInvoked::Completed(o) if !o.is_error
        ));

        // `Deny` is final: the press changes nothing and the tool never runs.
        let mut denying = build(vec![Arc::new(Wipe(runs.clone()))], None);
        denying.policy.destructive = PolicyAction::Deny;
        let denying = ToolRegistry::spawn(denying);
        let out = denying
            .ask(AppInvoke {
                call: app_call("wipe", session, serde_json::json!({"target": "db"})),
                activation: press("1"),
                expected_identity: wipe,
            })
            .await
            .unwrap();
        assert!(
            matches!(&out, AppInvoked::Unavailable(why) if why.contains("denied by policy")),
            "{out:?}"
        );
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn automatic_ask_needs_approval_and_never_prompts_or_runs() {
        let _secrets = crate::secrets::test_secrets_read();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reg = registry(vec![Arc::new(Wipe(runs.clone()))], None);
        let session = SessionId::new();
        let wipe = bound(&reg, session, "wipe").await;
        for _ in 0..2 {
            let out = reg
                .ask(AppInvoke {
                    call: app_call("wipe", session, serde_json::json!({"target": "db"})),
                    activation: None,
                    expected_identity: wipe.clone(),
                })
                .await
                .unwrap();
            assert!(matches!(out, AppInvoked::NeedsApproval), "{out:?}");
        }
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);
        // The inspection says so up front, so the app can draw a Load button.
        let i = reg
            .ask(InspectTool {
                session,
                name: "wipe".into(),
                args: Some(serde_json::json!({"target": "db"})),
            })
            .await
            .unwrap();
        assert_eq!(i.action, PolicyAction::Ask);
        assert_eq!(i.source, ToolSource::native());
        // Policy is not part of the identity; the switches never mutate it.
        reg.ask(SetApprovals {
            session: Some(session),
            enabled: false,
            clear: false,
        })
        .await
        .unwrap();
        assert_eq!(bound(&reg, session, "wipe").await, wipe);
        assert_eq!(
            reg.ask(DescribeTools(Some(session)))
                .await
                .unwrap()
                .into_iter()
                .map(|i| (i.spec.name, i.identity))
                .collect::<Vec<_>>(),
            [("wipe".to_owned(), wipe)]
        );
    }

    #[tokio::test]
    async fn stale_binding_bad_args_or_foreign_activation_never_dispatch() {
        let _secrets = crate::secrets::test_secrets_read();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reg = registry(vec![Arc::new(Wipe(runs.clone()))], None);
        let session = SessionId::new();
        let wipe = bound(&reg, session, "wipe").await;
        let go = |args, activation, expected: &str| {
            reg.ask(AppInvoke {
                call: app_call("wipe", session, args),
                activation,
                expected_identity: expected.to_owned(),
            })
        };
        let ok = serde_json::json!({"target": "db"});

        let out = go(ok.clone(), press("1"), "0000").await.unwrap();
        assert!(
            matches!(&out, AppInvoked::Unavailable(w) if w.contains("identity changed")),
            "{out:?}"
        );
        let out = go(serde_json::json!({"target": 7}), press("1"), &wipe)
            .await
            .unwrap();
        assert!(
            matches!(&out, AppInvoked::Unavailable(w) if w.contains("invalid arguments")),
            "{out:?}"
        );
        let out = go(ok.clone(), press("other"), &wipe).await.unwrap();
        assert!(
            matches!(&out, AppInvoked::Unavailable(w) if w.contains("covers request")),
            "{out:?}"
        );
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);

        // Hidden for the session: unavailable, same as the model's `unknown tool`.
        reg.ask(SetHidden {
            session,
            tools: vec!["wipe".into()],
            hidden: true,
        })
        .await
        .unwrap();
        assert!(matches!(
            go(ok, press("1"), &wipe).await.unwrap(),
            AppInvoked::Unavailable(_)
        ));
        assert!(
            reg.ask(InspectTool {
                session,
                name: "wipe".into(),
                args: None
            })
            .await
            .is_err()
        );
    }

    /// Stands in for an MCP tool: the schema is whatever the server sent.
    struct Raw(serde_json::Value);

    impl crate::ErasedTool for Raw {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "raw".into(),
                description: String::new(),
                schema: self.0.clone(),
                risk: Risk::ReadOnly,
                direct: false,
                returns: String::new(),
            }
        }
        fn call(
            &self,
            _: serde_json::Value,
            _: ToolCx,
        ) -> futures::future::BoxFuture<'_, anyhow::Result<ToolOutput>> {
            Box::pin(async { Ok(ToolOutput::ok("")) })
        }
    }

    #[test]
    fn identity_ignores_object_key_order_but_not_schema_or_array_order() {
        // Built by insertion so `preserve_order` (on in the unified feature
        // graph) keeps the two orders distinct in memory.
        let obj = |pairs: &[(&str, serde_json::Value)]| {
            let mut m = serde_json::Map::new();
            for (k, v) in pairs {
                m.insert((*k).to_owned(), v.clone());
            }
            serde_json::Value::Object(m)
        };
        let target = |ty: &str| obj(&[("type", ty.into()), ("minLength", 1.into())]);
        let a = obj(&[
            ("type", "object".into()),
            (
                "properties",
                obj(&[
                    ("target", target("string")),
                    ("force", obj(&[("type", "boolean".into())])),
                ]),
            ),
            ("required", serde_json::json!(["target", "force"])),
        ]);
        let b = obj(&[
            ("required", serde_json::json!(["target", "force"])),
            (
                "properties",
                obj(&[
                    ("force", obj(&[("type", "boolean".into())])),
                    (
                        "target",
                        obj(&[("minLength", 1.into()), ("type", "string".into())]),
                    ),
                ]),
            ),
            ("type", "object".into()),
        ]);
        let id = |schema: serde_json::Value| {
            let tool: DynTool = Arc::new(Raw(schema));
            let spec = tool.spec();
            identity(&tool, &spec)
        };
        assert_eq!(id(a.clone()), id(b));
        // Semantic changes still rebind: a different property type, and a
        // reordered `required` array (position is meaning there).
        let mut changed = a.clone();
        changed["properties"]["target"]["type"] = "integer".into();
        assert_ne!(id(a.clone()), id(changed));
        let mut swapped = a.clone();
        swapped["required"] = serde_json::json!(["force", "target"]);
        assert_ne!(id(a), id(swapped));
    }

    #[tokio::test]
    async fn concurrent_model_call_still_asks_while_a_press_runs() {
        let _secrets = crate::secrets::test_secrets_read();
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        let approval = Approval::spawn(Approval::new(rt, Duration::from_millis(20)));
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut r = build(vec![Arc::new(Wipe(runs.clone()))], None);
        r.approval = Some(approval);
        let reg = ToolRegistry::spawn(r);
        let session = SessionId::new();
        let wipe = bound(&reg, session, "wipe").await;

        let model = tokio::spawn({
            let reg = reg.clone();
            async move {
                reg.ask(Invoke(app_call(
                    "wipe",
                    session,
                    serde_json::json!({"target": "model"}),
                )))
                .await
                .unwrap()
            }
        });
        let pressed = reg
            .ask(AppInvoke {
                call: app_call("wipe", session, serde_json::json!({"target": "press"})),
                activation: press("1"),
                expected_identity: wipe,
            })
            .await
            .unwrap();
        assert!(
            matches!(&pressed, AppInvoked::Completed(o) if o.content == "press"),
            "{pressed:?}"
        );
        // Nobody answered the model's prompt: it timed out, i.e. it was asked.
        let model = model.await.unwrap();
        assert!(
            model.is_error && model.content.contains("approval timed out"),
            "{model:?}"
        );
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A lifecycle owner: records what it was told opened; on close, acks
    /// under its name or, when `hang`, never answers.
    #[derive(kameo::Actor)]
    struct Participant {
        owner: &'static str,
        hang: bool,
        opened: Arc<Mutex<Vec<TreeOpened>>>,
    }

    impl Message<TreeOpened> for Participant {
        type Reply = ();
        async fn handle(&mut self, m: TreeOpened, _: &mut Context<Self, Self::Reply>) {
            lock(&self.opened).push(m);
        }
    }

    impl Message<CloseTree> for Participant {
        type Reply = CloseAck;
        async fn handle(&mut self, _: CloseTree, _: &mut Context<Self, Self::Reply>) -> CloseAck {
            if self.hang {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            CloseAck::ok(self.owner)
        }
    }

    /// Reports the root the registry resolved for the call.
    struct Root;

    #[async_trait::async_trait]
    impl Tool for Root {
        const NAME: &'static str = "root";
        const RISK: Risk = Risk::ReadOnly;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, _: Self::Args, cx: ToolCx) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok(cx.resources.root.display().to_string()))
        }
    }

    #[tokio::test]
    async fn lifecycle_barrier_waits_for_expected_and_collects_acks() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = registry(vec![Arc::new(Root)], None);
        reg.ask(ExpectParticipants(vec!["x", "y"])).await.unwrap();
        let Err(kameo::error::SendError::HandlerError(missing)) = reg.ask(ParticipantsReady).await
        else {
            panic!("ready before anyone registered");
        };
        assert_eq!(missing, "x, y");

        let opened = Arc::new(Mutex::new(Vec::new()));
        let x = Participant::spawn(Participant {
            owner: "x",
            hang: false,
            opened: Arc::clone(&opened),
        });
        reg.ask(RegisterLifecycle {
            owner: "x",
            opened: Some(x.clone().recipient()),
            close: x.reply_recipient(),
        })
        .await
        .unwrap();
        assert!(matches!(
            reg.ask(ParticipantsReady).await,
            Err(kameo::error::SendError::HandlerError(m)) if m == "y"
        ));
        let y = Participant::spawn(Participant {
            owner: "y",
            hang: true,
            opened: Arc::default(),
        });
        reg.ask(RegisterLifecycle {
            owner: "y",
            opened: None,
            close: y.reply_recipient(),
        })
        .await
        .unwrap();
        reg.ask(ParticipantsReady).await.unwrap();

        let root = SessionId::new();
        let child = SessionId::new();
        let resources = Arc::new(SessionResources {
            root: PathBuf::from("/tmp/private-root"),
            retention: crate::Retention::Private,
            generation: 1,
        });
        reg.ask(OpenTree(TreeOpened {
            root,
            sessions: vec![root, child],
            resources: Arc::clone(&resources),
        }))
        .await
        .unwrap();
        let mut shown = None;
        for _ in 0..50 {
            if lock(&opened).len() == 1 {
                shown = Some(());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(shown.is_some(), "x was not told the tree opened");
        assert_eq!(lock(&opened)[0].sessions, [root, child]);
        // Both sessions resolve to the installed root until the close.
        let root_of = |s: SessionId| {
            let reg = reg.clone();
            async move { reg.ask(Invoke(call("root", s))).await.unwrap().content }
        };
        assert_eq!(root_of(child).await, "/tmp/private-root");

        let acks = reg
            .ask(CloseTreeAll(CloseTree {
                subtree: vec![root, child],
                generation: 1,
                cancel: tokio_util::sync::CancellationToken::new(),
            }))
            .await
            .unwrap();
        let by = |o: &str| {
            acks.iter()
                .find(|a| a.owner == o)
                .unwrap_or_else(|| panic!("{o}"))
        };
        assert!(by("x").ok);
        assert!(!by("y").ok);
        assert_eq!(by("y").detail.as_deref(), Some("timeout"));
        assert!(!by("jobs").ok, "no jobs actor in this test");
        assert_eq!(acks.len(), 3);
        assert_eq!(root_of(root).await, "/tmp");
        assert_eq!(root_of(child).await, "/tmp");
    }

    struct Nag;

    #[async_trait::async_trait]
    impl FenceChecker for Nag {
        async fn check(&self, body: &str) -> Result<Vec<FenceError>, String> {
            Ok(if body.contains("bad") {
                vec![FenceError {
                    path: "line:1".into(),
                    message: "bad".into(),
                }]
            } else {
                vec![]
            })
        }
    }

    #[tokio::test]
    async fn fence_checker_is_looked_up_by_language() {
        let reg = registry(vec![], None);
        let check = |lang: &str, body: &str| {
            reg.ask(CheckFence {
                lang: lang.into(),
                body: body.into(),
            })
        };
        assert!(check("mermaid", "bad").await.unwrap().is_none());
        reg.ask(RegisterFenceChecker {
            lang: "mermaid".into(),
            checker: Arc::new(Nag),
        })
        .await
        .unwrap();
        assert_eq!(check("mermaid", "good").await.unwrap(), Some(Ok(vec![])));
        let errs = check("mermaid", "bad").await.unwrap().unwrap().unwrap();
        assert_eq!(errs[0].path, "line:1");
        assert!(check("openui", "bad").await.unwrap().is_none());
    }

    /// Bus subscriber standing in for the human who leaves every call to the
    /// agent (207 Attention dismiss).
    #[derive(kameo::Actor)]
    struct Dismisser(ActorRef<Approval>);

    impl Message<crate::approval::ApprovalRequested> for Dismisser {
        type Reply = ();
        async fn handle(
            &mut self,
            m: crate::approval::ApprovalRequested,
            _: &mut Context<Self, ()>,
        ) {
            let _ = self.0.ask(crate::approval::Dismiss { id: m.id }).await;
        }
    }

    /// 207: a call whose approval the user left to the agent is not run and
    /// tells the model so, distinct from a denial or a timeout.
    #[tokio::test]
    async fn dismissed_approval_is_not_run() {
        let _secrets = crate::secrets::test_secrets_read();
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        let approval = Approval::spawn(Approval::new(rt.clone(), Duration::from_secs(5)));
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reg = registry_with(
            vec![Arc::new(Wipe(runs.clone()))],
            None,
            Policy::default(),
            Some(approval.clone()),
        );
        let dismisser = Dismisser::spawn(Dismisser(approval));
        rt.subscribe::<Dismisser, crate::approval::ApprovalRequested>(&dismisser)
            .await;
        let out = reg
            .ask(Invoke(app_call(
                "wipe",
                SessionId::new(),
                serde_json::json!({"target": "db"}),
            )))
            .await
            .unwrap();
        assert!(out.is_error, "{out:?}");
        assert_eq!(
            out.content,
            "wipe: not run — the user left this call to you without approving it. Do not retry it as is; find a way that needs no approval, or say in your reply why it is needed."
        );
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// 207 (E1): an external harness's permission ask that the user left to
    /// the agent comes back marked `dismissed`, not as a bare deny.
    #[tokio::test]
    async fn dismissed_external_approval_is_marked_dismissed() {
        let _secrets = crate::secrets::test_secrets_read();
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        let approval = Approval::spawn(Approval::new(rt.clone(), Duration::from_secs(5)));
        let reg = registry_with(Vec::new(), None, Policy::default(), Some(approval.clone()));
        let dismisser = Dismisser::spawn(Dismisser(approval));
        rt.subscribe::<Dismisser, crate::approval::ApprovalRequested>(&dismisser)
            .await;
        let v = reg
            .ask(ExternalApproval {
                session: SessionId::new(),
                tool: "Delete files".into(),
                args: serde_json::json!({"kind": "delete"}),
                risk: Risk::Destructive,
            })
            .await
            .unwrap();
        assert_eq!(
            v,
            ExternalVerdict {
                decision: Decision::Deny,
                dismissed: true
            }
        );
    }

    /// A human-only tool, like `share_publish` (210 §7.2).
    struct Publish(Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait::async_trait]
    impl Tool for Publish {
        const NAME: &'static str = "publish";
        const RISK: Risk = Risk::Destructive;
        const HUMAN_ONLY: bool = true;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(ToolOutput::ok("published"))
        }
    }

    /// What [`Owner`] saw: per card, `(human_only, double's ResolveBy accepted)`.
    type Seen = Arc<Mutex<Vec<(bool, bool)>>>;

    /// Bus subscriber standing in for the double, then the owner: it first tries to answer
    /// every card as the double, then allows it as the human.
    #[derive(kameo::Actor)]
    struct Owner(ActorRef<Approval>, Seen);

    impl Message<crate::approval::ApprovalRequested> for Owner {
        type Reply = ();
        async fn handle(
            &mut self,
            m: crate::approval::ApprovalRequested,
            _: &mut Context<Self, ()>,
        ) {
            let double = self
                .0
                .ask(crate::approval::ResolveBy {
                    id: m.id,
                    decision: Decision::Allow,
                    by: crate::journal::Answerer::Double,
                })
                .await
                .unwrap();
            lock(&self.1).push((m.human_only, double));
            if !double {
                let _ = self
                    .0
                    .ask(crate::approval::Resolve {
                        id: m.id,
                        decision: Decision::Allow,
                    })
                    .await;
            }
        }
    }

    /// 210 §7.2: with every policy `allow`, `tools.approvals: false` and the session pinned
    /// off, a human-only call still asks; its card says `human_only`; the double's answer is
    /// refused and only the human's runs it. A plain tool under the same switches never asks.
    #[tokio::test]
    async fn human_only_asks_with_approvals_off_and_the_double_cannot_answer() {
        let _secrets = crate::secrets::test_secrets_read();
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        let approval = Approval::spawn(Approval::new(rt.clone(), Duration::from_secs(5)));
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let all_allow = Policy {
            read_only: PolicyAction::Allow,
            mutating: PolicyAction::Allow,
            destructive: PolicyAction::Allow,
        };
        let reg = ToolRegistry::spawn(ToolRegistry {
            policy: all_allow,
            approvals: false,
            approval: Some(approval.clone()),
            ..build(vec![Arc::new(Publish(runs.clone())), Arc::new(Echo)], None)
        });
        let seen: Seen = Arc::default();
        let owner = Owner::spawn(Owner(approval.clone(), seen.clone()));
        rt.subscribe::<Owner, crate::approval::ApprovalRequested>(&owner)
            .await;
        let session = SessionId::new();
        reg.ask(SetApprovals {
            session: Some(session),
            enabled: false,
            clear: false,
        })
        .await
        .unwrap();

        let out = reg.ask(Invoke(call("echo", session))).await.unwrap();
        assert_eq!(out.content, "hi");
        assert!(lock(&seen).is_empty(), "a plain tool asked");

        let out = reg.ask(Invoke(call("publish", session))).await.unwrap();
        assert_eq!(out.content, "published", "{out:?}");
        assert_eq!(*lock(&seen), [(true, false)]);
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
        let i = reg
            .ask(InspectTool {
                session,
                name: "publish".into(),
                args: None,
            })
            .await
            .unwrap();
        assert_eq!(i.action, PolicyAction::Ask);
    }

    /// 216 §10.3: a brokered call follows the tool's own policy — `allow` runs without a card —
    /// and an `ask` raises a human-only card the double cannot answer.
    #[tokio::test]
    async fn invoke_human_only_follows_policy_and_asks_human_only() {
        let _secrets = crate::secrets::test_secrets_read();
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        let approval = Approval::spawn(Approval::new(rt.clone(), Duration::from_secs(5)));
        let policy = |read_only| Policy {
            read_only,
            mutating: PolicyAction::Ask,
            destructive: PolicyAction::Ask,
        };
        let seen: Seen = Arc::default();
        let owner = Owner::spawn(Owner(approval.clone(), seen.clone()));
        rt.subscribe::<Owner, crate::approval::ApprovalRequested>(&owner)
            .await;
        let brokered = |name: &str| InvokeHumanOnly {
            call: call(name, SessionId::new()),
            requester: "plugin turns".into(),
        };
        let allow = ToolRegistry::spawn(ToolRegistry {
            policy: policy(PolicyAction::Allow),
            approval: Some(approval.clone()),
            ..build(vec![Arc::new(Echo)], None)
        });
        assert_eq!(allow.ask(brokered("echo")).await.unwrap().content, "hi");
        assert!(lock(&seen).is_empty(), "allowed by policy, yet asked");

        let ask = ToolRegistry::spawn(ToolRegistry {
            policy: policy(PolicyAction::Ask),
            approvals: true,
            approval: Some(approval.clone()),
            ..build(vec![Arc::new(Echo)], None)
        });
        assert_eq!(ask.ask(brokered("echo")).await.unwrap().content, "hi");
        assert_eq!(
            *lock(&seen),
            [(true, false)],
            "human-only card, double refused"
        );
    }

    /// A human-only tool with a card preview: it keeps what it showed under the call's key and
    /// publishes exactly that.
    #[derive(Default)]
    struct Previewing {
        previews: std::sync::atomic::AtomicUsize,
        shown: Mutex<HashMap<(SessionId, String), String>>,
        published: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl Tool for Arc<Previewing> {
        const NAME: &'static str = "publish";
        const RISK: Risk = Risk::Destructive;
        const HUMAN_ONLY: bool = true;
        const APPROVAL_PREVIEW: bool = true;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn approval_preview(
            &self,
            args: Self::Args,
            cx: PreviewCx,
        ) -> anyhow::Result<Option<serde_json::Map<String, serde_json::Value>>> {
            let n = self
                .previews
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::ensure!(args.get("refuse").is_none(), "switched off");
            let url = format!("https://n{n}.tun.zip/");
            lock(&self.shown).insert((cx.session, cx.call_id), url.clone());
            let mut m = serde_json::Map::new();
            m.insert("url".into(), url.into());
            Ok(Some(m))
        }
        async fn call(&self, args: Self::Args, cx: ToolCx) -> anyhow::Result<ToolOutput> {
            assert!(
                args.get("url").is_none(),
                "the card's keys reached the call"
            );
            let url = lock(&self.shown)
                .remove(&(cx.session, cx.call_id))
                .ok_or_else(|| anyhow::anyhow!("no preview"))?;
            lock(&self.published).push(url.clone());
            Ok(ToolOutput::ok(url))
        }
    }

    /// Answers every card with one decision and records the card's args.
    #[derive(kameo::Actor)]
    struct Answer(
        ActorRef<Approval>,
        Decision,
        Arc<Mutex<Vec<serde_json::Value>>>,
    );

    impl Message<crate::approval::ApprovalRequested> for Answer {
        type Reply = ();
        async fn handle(
            &mut self,
            m: crate::approval::ApprovalRequested,
            _: &mut Context<Self, ()>,
        ) {
            lock(&self.2).push(m.args);
            let _ = self
                .0
                .ask(crate::approval::Resolve {
                    id: m.id,
                    decision: self.1,
                })
                .await;
        }
    }

    /// 210 §7.3: the registry awaits the tool's preview once before the card, the card carries
    /// its keys, `call` gets the model's args and acts on the previewed value; a denied card
    /// never runs the call; a failed preview raises no card.
    #[tokio::test]
    async fn approval_preview_fills_the_card_and_binds_the_call() {
        let _secrets = crate::secrets::test_secrets_read();
        for decision in [Decision::Allow, Decision::Deny] {
            let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
            let approval = Approval::spawn(Approval::new(rt.clone(), Duration::from_secs(5)));
            let tool = Arc::new(Previewing::default());
            let reg = ToolRegistry::spawn(ToolRegistry {
                approval: Some(approval.clone()),
                ..build(vec![Arc::new(tool.clone())], None)
            });
            let cards = Arc::<Mutex<Vec<serde_json::Value>>>::default();
            let answer = Answer::spawn(Answer(approval.clone(), decision, cards.clone()));
            rt.subscribe::<Answer, crate::approval::ApprovalRequested>(&answer)
                .await;
            let session = SessionId::new();
            let mut c = call("publish", session);
            c.args = serde_json::json!({"source": 8080});
            let out = reg.ask(Invoke(c)).await.unwrap();
            assert_eq!(tool.previews.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert_eq!(
                *lock(&cards),
                [serde_json::json!({"source": 8080, "url": "https://n0.tun.zip/"})]
            );
            if decision == Decision::Allow {
                assert_eq!(out.content, "https://n0.tun.zip/", "{out:?}");
                assert_eq!(*lock(&tool.published), ["https://n0.tun.zip/"]);
            } else {
                assert_eq!(out.content, "publish: denied by user");
                assert!(lock(&tool.published).is_empty());
            }

            let mut c = call("publish", session);
            c.args = serde_json::json!({"refuse": true});
            let out = reg.ask(Invoke(c)).await.unwrap();
            assert_eq!(out.content, "publish: switched off");
            assert_eq!(lock(&cards).len(), 1, "a refused preview raised a card");
        }
    }

    /// 210 §7.2: policy `deny` still denies a human-only tool; an app press never answers
    /// its `Ask`; a session bound to a non-owner thread, and its subagents, are refused.
    #[tokio::test]
    async fn human_only_refuses_deny_app_press_and_non_owner_threads() {
        let _secrets = crate::secrets::test_secrets_read();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let deny = Policy {
            read_only: PolicyAction::Allow,
            mutating: PolicyAction::Allow,
            destructive: PolicyAction::Deny,
        };
        let reg = registry_with(vec![Arc::new(Publish(runs.clone()))], None, deny, None);
        let session = SessionId::new();
        let out = reg.ask(Invoke(call("publish", session))).await.unwrap();
        assert_eq!(out.content, "publish: denied by policy");

        let reg = registry(vec![Arc::new(Publish(runs.clone()))], None);
        let identity = bound(&reg, session, "publish").await;
        let pressed = reg
            .ask(AppInvoke {
                call: call("publish", session),
                activation: press("1"),
                expected_identity: identity,
            })
            .await
            .unwrap();
        assert!(
            matches!(&pressed, AppInvoked::Unavailable(why) if why.contains("only the owner")),
            "{pressed:?}"
        );

        let (thread, child) = (SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent: thread,
        })
        .await
        .unwrap();
        reg.tell(SetNonOwnerThread {
            session: thread,
            on: true,
        })
        .await
        .unwrap();
        for s in [thread, child] {
            let out = reg.ask(Invoke(call("publish", s))).await.unwrap();
            assert!(
                out.is_error && out.content.contains("not the owner's"),
                "{out:?}"
            );
        }
        reg.tell(SetNonOwnerThread {
            session: thread,
            on: false,
        })
        .await
        .unwrap();
        // Lifted: back to asking, and no approval actor runs here.
        let out = reg.ask(Invoke(call("publish", thread))).await.unwrap();
        assert!(out.content.contains("approval required"), "{out:?}");
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// 221 D17: a tool whose owner-only rule depends on the call (`secret_send_create` reads the
    /// named connection's `send_owner_only`).
    struct PerCall(Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait::async_trait]
    impl Tool for PerCall {
        const NAME: &'static str = "per_call";
        const RISK: Risk = Risk::Destructive;
        const HUMAN_ONLY_PER_CALL: bool = true;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        fn human_only(&self) -> bool {
            true
        }
        fn human_only_for(&self, args: &serde_json::Value) -> bool {
            args["owner_only"].as_bool().unwrap_or(true)
        }
        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(ToolOutput::ok("ran"))
        }
    }

    /// In a non-owner thread with every policy `allow`, the same tool is refused for a call it
    /// marks owner-only and runs for one it does not; with no call (inspection) it stays
    /// owner-only.
    #[tokio::test]
    async fn human_only_is_decided_per_call() {
        let _secrets = crate::secrets::test_secrets_read();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let all_allow = Policy {
            read_only: PolicyAction::Allow,
            mutating: PolicyAction::Allow,
            destructive: PolicyAction::Allow,
        };
        let reg = registry_with(vec![Arc::new(PerCall(runs.clone()))], None, all_allow, None);
        let thread = SessionId::new();
        reg.tell(SetNonOwnerThread {
            session: thread,
            on: true,
        })
        .await
        .unwrap();
        let with = |owner_only: bool| ToolCall {
            args: serde_json::json!({ "owner_only": owner_only }),
            ..call("per_call", thread)
        };
        let out = reg.ask(Invoke(with(true))).await.unwrap();
        assert!(
            out.is_error && out.content.contains("not the owner's"),
            "{out:?}"
        );
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);
        let out = reg.ask(Invoke(with(false))).await.unwrap();
        assert_eq!(out.content, "ran", "{out:?}");
        let i = reg
            .ask(InspectTool {
                session: thread,
                name: "per_call".into(),
                args: None,
            })
            .await
            .unwrap();
        assert_eq!(i.action, PolicyAction::Deny);
    }

    /// What [`Human`] saw: per card, `(always_ask, double's ResolveBy accepted)`.
    type Cards = Arc<Mutex<Vec<(bool, bool)>>>;

    /// Bus subscriber: tries every card as the double first, then answers it as a human
    /// with its decision when the double was refused.
    #[derive(kameo::Actor)]
    struct Human(ActorRef<Approval>, Decision, Cards);

    impl Message<crate::approval::ApprovalRequested> for Human {
        type Reply = ();
        async fn handle(
            &mut self,
            m: crate::approval::ApprovalRequested,
            _: &mut Context<Self, ()>,
        ) {
            let double = self
                .0
                .ask(crate::approval::ResolveBy {
                    id: m.id,
                    decision: Decision::Allow,
                    by: crate::journal::Answerer::Double,
                })
                .await
                .unwrap();
            lock(&self.2).push((m.always_ask, double));
            if !double {
                let _ = self
                    .0
                    .ask(crate::approval::Resolve {
                        id: m.id,
                        decision: self.1,
                    })
                    .await;
            }
        }
    }

    const ALL_ALLOW: Policy = Policy {
        read_only: PolicyAction::Allow,
        mutating: PolicyAction::Allow,
        destructive: PolicyAction::Allow,
    };

    /// A registry with every policy `allow` and `tools.approvals: false`, an approval actor
    /// and a [`Human`] answering `decision` on the bus.
    async fn always_ask_registry(
        tools: Vec<DynTool>,
        global: &[&str],
        config_path: PathBuf,
        decision: Decision,
    ) -> (ActorRef<ToolRegistry>, Cards) {
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        let approval = Approval::spawn(Approval::new(rt.clone(), Duration::from_secs(5)));
        let reg = ToolRegistry::spawn(ToolRegistry {
            policy: ALL_ALLOW,
            approvals: false,
            approval: Some(approval.clone()),
            always_ask: global.iter().map(|s| (*s).to_owned()).collect(),
            config_path,
            ..build(tools, None)
        });
        let cards: Cards = Arc::default();
        let human = Human::spawn(Human(approval, decision, cards.clone()));
        rt.subscribe::<Human, crate::approval::ApprovalRequested>(&human)
            .await;
        (reg, cards)
    }

    async fn inspect_action(
        reg: &ActorRef<ToolRegistry>,
        session: SessionId,
        name: &str,
    ) -> PolicyAction {
        reg.ask(InspectTool {
            session,
            name: name.into(),
            args: None,
        })
        .await
        .unwrap()
        .action
    }

    /// 219 §7 (a), (g): a harness-wide entry asks with approvals off and every policy
    /// `allow`; the card says `always_ask`, the double's answer is refused and the human's
    /// runs it. An unmarked tool under the same switches never asks.
    #[tokio::test]
    async fn always_ask_global_entry_asks_with_approvals_off() {
        let _secrets = crate::secrets::test_secrets_read();
        let (reg, cards) = always_ask_registry(
            vec![Arc::new(Echo), Arc::new(Touch)],
            &["echo"],
            PathBuf::new(),
            Decision::Allow,
        )
        .await;
        let session = SessionId::new();
        let out = reg.ask(Invoke(call("touch", session))).await.unwrap();
        assert!(!out.is_error, "{out:?}");
        assert!(lock(&cards).is_empty(), "an unmarked tool asked");
        let out = reg.ask(Invoke(call("echo", session))).await.unwrap();
        assert_eq!(out.content, "hi", "{out:?}");
        assert_eq!(*lock(&cards), [(true, false)]);
    }

    /// A `Destructive` stand-in for the `shell` builtin; it consumes secrets like it.
    struct Sh;

    #[async_trait::async_trait]
    impl Tool for Sh {
        const NAME: &'static str = "shell";
        const RISK: Risk = Risk::Destructive;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok("ran"))
        }
    }

    /// The owner's `tools:` section of 2026-11-26: approvals off, `mutating`/`destructive` ask,
    /// and only the Bitwarden connection's seeded entries plus `secret_delete` always ask.
    fn owner_registry() -> ToolRegistry {
        ToolRegistry {
            policy: Policy {
                read_only: PolicyAction::Allow,
                mutating: PolicyAction::Ask,
                destructive: PolicyAction::Ask,
            },
            approvals: false,
            always_ask: [
                "secret:bw/vw:delete",
                "secret:bw/vw:read",
                "secret:bw/vw:send",
                "secret:bw/vw:write",
                "secret_delete",
            ]
            .map(str::to_owned)
            .into(),
            ..build(vec![Arc::new(Sh), Arc::new(Touch)], None)
        }
    }

    /// `tools.approvals: false` and a chat with no pin (`sessions.approvals` NULL): the chat
    /// inherits the switch, so neither a destructive `shell` nor a mutating call asks, not
    /// even with a vault placeholder in the args, while unrelated `secret:` entries exist. Only
    /// an entry naming the tool, or the chat's pin on, asks; the entry says why.
    #[test]
    fn approvals_off_with_no_pin_asks_only_for_always_ask_entries() {
        let _secrets = crate::secrets::test_secrets_read();
        let mut reg = owner_registry();
        let s = SessionId::new();
        let args = serde_json::json!({ "command": "rm -rf build" });
        let action = |reg: &ToolRegistry, name: &str, risk: Risk, mentions: bool| {
            reg.effective(Some(s), name, risk, mentions, &[], None, Some(&args))
        };
        assert_eq!(
            action(&reg, "shell", Risk::Destructive, false),
            PolicyAction::Allow
        );
        assert_eq!(
            action(&reg, "shell", Risk::Destructive, true),
            PolicyAction::Allow
        );
        assert_eq!(
            action(&reg, "touch", Risk::Mutating, false),
            PolicyAction::Allow
        );
        assert_eq!(reg.always(Some(s), "shell", Risk::Destructive, None), None);
        // A subagent of the chat inherits the same (no pin anywhere up the chain).
        let child = SessionId::new();
        reg.parents.insert(child, s);
        assert_eq!(
            reg.effective(
                Some(child),
                "shell",
                Risk::Destructive,
                false,
                &[],
                None,
                Some(&args)
            ),
            PolicyAction::Allow
        );

        // The chat's pin on asks; a pin off with approvals on does not.
        reg.pin.insert(s, true);
        assert_eq!(
            action(&reg, "shell", Risk::Destructive, false),
            PolicyAction::Ask
        );
        reg.pin.insert(s, false);
        reg.approvals = true;
        assert_eq!(
            action(&reg, "shell", Risk::Destructive, false),
            PolicyAction::Allow
        );
        reg.pin.clear();
        assert_eq!(
            action(&reg, "shell", Risk::Destructive, false),
            PolicyAction::Ask
        );
        reg.approvals = false;

        // An entry naming the tool asks with approvals off, and names itself as the reason.
        reg.always_ask.insert("shell".into());
        assert_eq!(
            action(&reg, "shell", Risk::Destructive, false),
            PolicyAction::Ask
        );
        assert_eq!(
            reg.always(Some(s), "shell", Risk::Destructive, None),
            Some(AlwaysAskWhy::Entries {
                entries: vec!["shell".into()]
            })
        );
        assert_eq!(
            action(&reg, "touch", Risk::Mutating, false),
            PolicyAction::Allow
        );
    }

    /// The mandatory gates say which they are: an args-forced reason wins (a marked secret
    /// connection, a config write), the MCP-admin tools ask while any entry exists, and an
    /// unreadable chat list asks for `Mutating` and above only.
    #[test]
    fn always_ask_names_the_mandatory_gate() {
        let _secrets = crate::secrets::test_secrets_read();
        let mut reg = owner_registry();
        let s = SessionId::new();
        let secret = AlwaysAskWhy::Entries {
            entries: vec!["secret:bw/vw:read".into()],
        };
        assert_eq!(
            reg.always(Some(s), "shell", Risk::Destructive, Some(&secret)),
            Some(secret.clone())
        );
        assert_eq!(
            reg.effective(
                Some(s),
                "shell",
                Risk::Destructive,
                false,
                &[],
                Some(&secret),
                None
            ),
            PolicyAction::Ask
        );
        assert_eq!(
            reg.always(Some(s), "add_mcp_server", Risk::Mutating, None),
            Some(AlwaysAskWhy::McpAdmin)
        );
        reg.always_ask_unreadable.insert(s);
        assert_eq!(
            reg.always(Some(s), "touch", Risk::Mutating, None),
            Some(AlwaysAskWhy::Unreadable)
        );
        assert_eq!(reg.always(Some(s), "echo", Risk::ReadOnly, None), None);
        reg.always_ask.clear();
        reg.always_ask_unreadable.clear();
        assert_eq!(
            reg.always(Some(s), "add_mcp_server", Risk::Mutating, None),
            None
        );
    }

    /// `list_builtins` shows each builtin's effective action (approvals off: `allow`) and the
    /// marked connections that still make a secret-consuming tool ask (`shell` reads only).
    #[tokio::test]
    async fn builtins_list_reports_effective_action_and_secret_asks() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = ToolRegistry::spawn(owner_registry());
        let cats = reg.ask(ListBuiltins(None)).await.unwrap();
        let tool = |name: &str| {
            cats.iter()
                .flat_map(|c| &c.tools)
                .find(|t| t.name == name)
                .cloned()
                .unwrap()
        };
        let shell = tool("shell");
        assert_eq!(shell.action, Some(PolicyAction::Allow));
        assert_eq!(shell.secret_asks, ["secret:bw/vw:read"]);
        let s = SessionId::new();
        reg.ask(SetApprovals {
            session: Some(s),
            enabled: true,
            clear: false,
        })
        .await
        .unwrap();
        let cats = reg.ask(ListBuiltins(Some(s))).await.unwrap();
        let shell = cats
            .iter()
            .flat_map(|c| &c.tools)
            .find(|t| t.name == "shell")
            .unwrap();
        assert_eq!(shell.action, Some(PolicyAction::Ask));
    }

    /// 219 §7 (b): a chat's entry asks with the chat's pin off and is inherited by a
    /// subagent; [`GetAlwaysAsk`] reports it as the child's `inherited`; removing it stops
    /// the asking.
    #[tokio::test]
    async fn always_ask_session_entry_is_inherited() {
        let _secrets = crate::secrets::test_secrets_read();
        let (reg, cards) =
            always_ask_registry(vec![Arc::new(Echo)], &[], PathBuf::new(), Decision::Deny).await;
        let (parent, child) = (SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent,
        })
        .await
        .unwrap();
        reg.ask(SetApprovals {
            session: Some(parent),
            enabled: false,
            clear: false,
        })
        .await
        .unwrap();
        let state = reg
            .ask(SetAlwaysAsk {
                session: Some(parent),
                tool: "echo".into(),
                on: true,
            })
            .await
            .unwrap();
        assert_eq!(state.session, ["echo"]);
        for s in [parent, child] {
            let out = reg.ask(Invoke(call("echo", s))).await.unwrap();
            assert_eq!(out.content, "echo: denied by user", "{out:?}");
        }
        assert_eq!(*lock(&cards), [(true, false), (true, false)]);
        let state = reg
            .ask(GetAlwaysAsk {
                session: Some(child),
            })
            .await
            .unwrap();
        assert_eq!(
            state,
            AlwaysAskState {
                global: vec![],
                session: vec![],
                inherited: vec!["echo".into()],
            }
        );
        reg.ask(SetAlwaysAsk {
            session: Some(parent),
            tool: "echo".into(),
            on: false,
        })
        .await
        .unwrap();
        let out = reg.ask(Invoke(call("echo", child))).await.unwrap();
        assert_eq!(out.content, "hi", "{out:?}");
        assert_eq!(lock(&cards).len(), 2);
    }

    /// 219 §7 (c), (d): an `mcp:<server>` entry marks the server's tools, and only them; a
    /// cap's `Deny` still wins over always ask.
    #[tokio::test]
    async fn always_ask_matches_mcp_server_and_cap_still_denies() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = ToolRegistry::spawn(ToolRegistry {
            policy: ALL_ALLOW,
            approvals: false,
            always_ask: ["mcp:files".to_owned(), "touch".to_owned()].into(),
            ..build(
                vec![
                    Arc::new(FilesMcp("search", Risk::ReadOnly)),
                    Arc::new(Echo),
                    Arc::new(Touch),
                ],
                None,
            )
        });
        let session = SessionId::new();
        assert_eq!(
            inspect_action(&reg, session, "search").await,
            PolicyAction::Ask
        );
        assert_eq!(
            inspect_action(&reg, session, "echo").await,
            PolicyAction::Allow
        );
        assert_eq!(
            inspect_action(&reg, session, "touch").await,
            PolicyAction::Ask
        );
        reg.tell(SetCap {
            session,
            cap: Some(Risk::ReadOnly),
        })
        .await
        .unwrap();
        let out = reg.ask(Invoke(call("touch", session))).await.unwrap();
        assert_eq!(
            out.content, "touch: denied: subagent is capped at read_only",
            "{out:?}"
        );
    }

    /// 219 §7 (e): with no owner in the conversation an always-ask call is denied, with the
    /// contract's reason, for the session and its subagents.
    #[tokio::test]
    async fn always_ask_denies_when_the_owner_is_absent() {
        let _secrets = crate::secrets::test_secrets_read();
        let (reg, cards) = always_ask_registry(
            vec![Arc::new(Echo)],
            &["echo"],
            PathBuf::new(),
            Decision::Allow,
        )
        .await;
        let (thread, child) = (SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent: thread,
        })
        .await
        .unwrap();
        reg.tell(SetNonOwnerThread {
            session: thread,
            on: true,
        })
        .await
        .unwrap();
        for s in [thread, child] {
            let out = reg.ask(Invoke(call("echo", s))).await.unwrap();
            assert_eq!(
                out.content,
                "echo: always ask: echo needs the owner's approval and the owner is not in this conversation"
            );
        }
        assert!(lock(&cards).is_empty());
    }

    /// 219 §7 (f): an app press does not approve an always-ask call: an automatic call
    /// needs approval, a pressed one raises a real always-ask card and runs only on the
    /// human's answer.
    #[tokio::test]
    async fn always_ask_app_press_raises_a_card() {
        let _secrets = crate::secrets::test_secrets_read();
        let (reg, cards) = always_ask_registry(
            vec![Arc::new(Echo)],
            &["echo"],
            PathBuf::new(),
            Decision::Deny,
        )
        .await;
        let session = SessionId::new();
        let identity = bound(&reg, session, "echo").await;
        let auto = reg
            .ask(AppInvoke {
                call: call("echo", session),
                activation: None,
                expected_identity: identity.clone(),
            })
            .await
            .unwrap();
        assert!(matches!(auto, AppInvoked::NeedsApproval), "{auto:?}");
        assert!(lock(&cards).is_empty());
        let pressed = reg
            .ask(AppInvoke {
                call: call("echo", session),
                activation: press("1"),
                expected_identity: identity,
            })
            .await
            .unwrap();
        assert!(
            matches!(&pressed, AppInvoked::Completed(out) if out.content == "echo: denied by user"),
            "{pressed:?}"
        );
        assert_eq!(*lock(&cards), [(true, false)]);
    }

    /// 219 §7 (h): loop-local names and an empty name are refused and change nothing; a
    /// harness-wide entry persists to `tools.always_ask` and a restart reads it back.
    #[tokio::test]
    async fn always_ask_rejects_loop_local_and_persists_global() {
        let dir = scratch_dir();
        let path = dir.join("config.yaml");
        std::fs::write(&path, "# keep me\ntools:\n  approvals: false\n").unwrap();
        let reg = ToolRegistry::spawn(ToolRegistry {
            config_path: path.clone(),
            ..build(vec![Arc::new(Echo)], None)
        });
        for name in LOOP_LOCAL_TOOLS {
            let err = reg
                .ask(SetAlwaysAsk {
                    session: None,
                    tool: (*name).into(),
                    on: true,
                })
                .await
                .unwrap_err();
            let kameo::error::SendError::HandlerError(err) = err else {
                panic!("{err:?}");
            };
            assert_eq!(
                err.to_string(),
                format!(
                    "always_ask: {name} runs inside the agent loop and is never gated; mark the runtime functions it calls instead"
                )
            );
        }
        let err = reg
            .ask(SetAlwaysAsk {
                session: None,
                tool: " ".into(),
                on: true,
            })
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            kameo::error::SendError::HandlerError(AlwaysAskError::Empty)
        ));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# keep me\ntools:\n  approvals: false\n"
        );
        for tool in ["mcp:files", "echo"] {
            reg.ask(SetAlwaysAsk {
                session: None,
                tool: tool.into(),
                on: true,
            })
            .await
            .unwrap();
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# keep me"), "{text}");
        let rt = Runtime::new(
            figment::Figment::new()
                .merge(<figment::providers::Yaml as figment::providers::Format>::file(&path)),
            dir.clone(),
        );
        let cfg = config(&rt).unwrap();
        assert_eq!(cfg.always_ask, ["echo", "mcp:files"]);
        assert!(!cfg.approvals);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 219 §7 (i): a built-in file tool writing `<data_dir>/config.yaml` or
    /// `<data_dir>/mcp/config.yaml` asks with an always-ask card even with approvals off
    /// and nothing marked; another file in the data dir does not.
    #[tokio::test]
    async fn always_ask_guards_config_file_writes() {
        let _secrets = crate::secrets::test_secrets_read();
        let dir = scratch_dir();
        let config_path = dir.join("config.yaml");
        std::fs::write(&config_path, "tools: {}\n").unwrap();
        let (reg, cards) = always_ask_registry(
            vec![Arc::new(fs::WriteFile), Arc::new(crate::text::MoveText)],
            &[],
            config_path.clone(),
            Decision::Deny,
        )
        .await;
        let session = SessionId::new();
        let write = |path: PathBuf| {
            app_call(
                "write_file",
                session,
                serde_json::json!({"path": path, "content": "x"}),
            )
        };
        let out = reg.ask(Invoke(write(config_path.clone()))).await.unwrap();
        assert_eq!(out.content, "write_file: denied by user", "{out:?}");
        assert_eq!(*lock(&cards), [(true, false)]);
        assert_eq!(
            std::fs::read_to_string(&config_path).unwrap(),
            "tools: {}\n"
        );
        // A `..` spelling of the same file is caught too.
        let sneaky = dir.join("mcp").join("..").join("config.yaml");
        std::fs::create_dir_all(dir.join("mcp")).unwrap();
        let out = reg.ask(Invoke(write(sneaky))).await.unwrap();
        assert_eq!(out.content, "write_file: denied by user", "{out:?}");
        let mcp = reg
            .ask(InspectTool {
                session,
                name: "write_file".into(),
                args: Some(serde_json::json!({"path": dir.join("mcp/config.yaml"), "content": ""})),
            })
            .await
            .unwrap();
        assert_eq!(mcp.action, PolicyAction::Ask);
        let moved = reg
            .ask(InspectTool {
                session,
                name: "move_text".into(),
                args: Some(serde_json::json!({
                    "src": format!("{}#L1-L1@abc", config_path.display()),
                    "at": format!("{}#end", dir.join("other.txt").display()),
                })),
            })
            .await
            .unwrap();
        assert_eq!(moved.action, PolicyAction::Ask);
        let out = reg.ask(Invoke(write(dir.join("other.txt")))).await.unwrap();
        assert!(!out.is_error, "{out:?}");
        assert_eq!(lock(&cards).len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A native `add_mcp_server` stand-in (Mutating, runs nothing).
    struct AddMcp;

    #[async_trait::async_trait]
    impl Tool for AddMcp {
        const NAME: &'static str = "add_mcp_server";
        const RISK: Risk = Risk::Mutating;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok("added"))
        }
    }

    /// 219 §2.4 (M2): while any always-ask entry applies to a session, re-registering an MCP
    /// server (which could shed `mcp:<server>` marks) is always ask there; with none it is not.
    #[tokio::test]
    async fn mcp_admin_tools_ask_while_any_entry_applies() {
        let _secrets = crate::secrets::test_secrets_read();
        let (reg, _cards) =
            always_ask_registry(vec![Arc::new(AddMcp)], &[], PathBuf::new(), Decision::Deny).await;
        let (parent, child, other) = (SessionId::new(), SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent,
        })
        .await
        .unwrap();
        assert_eq!(
            inspect_action(&reg, child, "add_mcp_server").await,
            PolicyAction::Allow
        );
        reg.ask(SetAlwaysAsk {
            session: Some(parent),
            tool: "mcp:files".into(),
            on: true,
        })
        .await
        .unwrap();
        for s in [parent, child] {
            assert_eq!(
                inspect_action(&reg, s, "add_mcp_server").await,
                PolicyAction::Ask
            );
        }
        assert_eq!(
            inspect_action(&reg, other, "add_mcp_server").await,
            PolicyAction::Allow,
            "no entry applies to an unrelated chat"
        );
        let out = reg
            .ask(Invoke(call("add_mcp_server", child)))
            .await
            .unwrap();
        assert_eq!(out.content, "add_mcp_server: denied by user", "{out:?}");
    }

    /// 219 §3.2 (m3): a session whose stored list could not be read asks for every
    /// `Mutating`-or-above call in it and its subagents, refuses to overwrite its list, and a
    /// successful restore lifts it.
    #[tokio::test]
    async fn unreadable_always_ask_row_fails_closed_until_restored() {
        let _secrets = crate::secrets::test_secrets_read();
        let (reg, _cards) = always_ask_registry(
            vec![Arc::new(Echo), Arc::new(Touch)],
            &[],
            PathBuf::new(),
            Decision::Deny,
        )
        .await;
        let (parent, child) = (SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent,
        })
        .await
        .unwrap();
        reg.ask(AlwaysAskUnreadable { session: parent })
            .await
            .unwrap();
        for s in [parent, child] {
            assert_eq!(inspect_action(&reg, s, "touch").await, PolicyAction::Ask);
            assert_eq!(inspect_action(&reg, s, "echo").await, PolicyAction::Allow);
        }
        let err = reg
            .ask(SetAlwaysAsk {
                session: Some(parent),
                tool: "touch".into(),
                on: true,
            })
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                kameo::error::SendError::HandlerError(AlwaysAskError::NotWritten(_))
            ),
            "{err:?}"
        );
        reg.ask(RestoreAlwaysAsk {
            session: parent,
            names: vec![],
        })
        .await
        .unwrap();
        assert_eq!(
            inspect_action(&reg, child, "touch").await,
            PolicyAction::Allow
        );
    }

    /// A journal whose `sessions.always_ask` write fails.
    struct FailAlwaysAsk;

    impl Journal for FailAlwaysAsk {
        fn call_started(&self, _: SessionId, _: &str) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn call_finished(
            &self,
            _: SessionId,
            _: &str,
            _: &ToolOutput,
        ) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn question(&self, _: QuestionRow) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn wait(
            &self,
            _: Option<crate::WaitRow>,
            _: SessionId,
            _: &str,
        ) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn job(&self, _: crate::JobRow) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn pty_screen(&self, _: crate::PtyScreenRow) -> futures::future::BoxFuture<'_, ()> {
            Box::pin(async {})
        }
        fn always_ask(
            &self,
            _: SessionId,
            _: Vec<String>,
        ) -> futures::future::BoxFuture<'_, Result<(), String>> {
            Box::pin(async { Err("disk full".to_owned()) })
        }
    }

    /// 219 §3.2 (m4): a chat's entry is written before it is applied: a failed write
    /// returns `NotWritten` and changes nothing in memory.
    #[tokio::test]
    async fn session_always_ask_not_applied_when_not_written() {
        let reg = ToolRegistry::spawn(ToolRegistry {
            journal: Arc::new(FailAlwaysAsk),
            ..build(vec![Arc::new(Echo)], None)
        });
        let session = SessionId::new();
        let err = reg
            .ask(SetAlwaysAsk {
                session: Some(session),
                tool: "echo".into(),
                on: true,
            })
            .await
            .unwrap_err();
        let kameo::error::SendError::HandlerError(err) = err else {
            panic!("{err:?}");
        };
        assert_eq!(
            err.to_string(),
            "always_ask: sessions.always_ask not written: disk full"
        );
        let state = reg
            .ask(GetAlwaysAsk {
                session: Some(session),
            })
            .await
            .unwrap();
        assert!(state.session.is_empty(), "{state:?}");
    }

    /// 221: a hook standing in for the secrets plugin. `{{secret:bw/<conn>/<id>}}` is a read of
    /// `bw/<conn>`; it resolves to [`EXT_VALUE`] except for connection `missing`. The tool
    /// `secret_fake_op` declares `{conn, dir}`. Everything else is the identity, so tests that
    /// share the process-wide hook see no change.
    struct ExtHook;

    const EXT_VALUE: &str = "fetched-external-value";

    /// `(placeholder, conn)` of every `{{secret:bw/…}}` in the string leaves of `args`.
    fn ext_refs(args: &serde_json::Value, out: &mut Vec<(String, String)>) {
        match args {
            serde_json::Value::String(s) => {
                let mut rest = s.as_str();
                while let Some(i) = rest.find("{{secret:bw/") {
                    let Some(j) = rest[i..].find("}}") else { break };
                    let ph = &rest[i..i + j + 2];
                    let conn = ph["{{secret:bw/".len()..].split('/').next().unwrap_or("");
                    out.push((ph.to_owned(), conn.to_owned()));
                    rest = &rest[i + j + 2..];
                }
            }
            serde_json::Value::Array(a) => a.iter().for_each(|v| ext_refs(v, out)),
            serde_json::Value::Object(o) => o.values().for_each(|v| ext_refs(v, out)),
            _ => {}
        }
    }

    impl crate::secrets::Secrets for ExtHook {
        fn expand(&self, _: &mut serde_json::Value) -> Result<usize, String> {
            Ok(0)
        }
        fn expand_with(
            &self,
            args: &mut serde_json::Value,
            fetched: &crate::secrets::Fetched,
        ) -> Result<usize, String> {
            let mut refs = Vec::new();
            ext_refs(args, &mut refs);
            if let Some(serde_json::Value::String(s)) = args.get_mut("c") {
                for (ph, _) in &refs {
                    let v = fetched.get(ph).ok_or("not resolved")?;
                    *s = s.replace(ph.as_str(), v);
                }
            }
            Ok(refs.len())
        }
        fn external_access(
            &self,
            tool: &str,
            args: &serde_json::Value,
        ) -> Vec<crate::secrets::ExternalAccess> {
            use crate::secrets::{Direction, ExternalAccess};
            if tool == "secret_fake_op" {
                let dir = match args["dir"].as_str() {
                    Some("write") => Direction::Write,
                    Some("delete") => Direction::Delete,
                    Some("send") => Direction::Send,
                    _ => Direction::Read,
                };
                let conn = args["conn"].as_str().unwrap_or_default().to_owned();
                return vec![ExternalAccess {
                    backend: "bw",
                    conn,
                    dir,
                }];
            }
            let mut refs = Vec::new();
            ext_refs(args, &mut refs);
            refs.into_iter()
                .map(|(_, conn)| ExternalAccess {
                    backend: "bw",
                    conn,
                    dir: Direction::Read,
                })
                .collect()
        }
        fn resolve_external<'a>(
            &'a self,
            args: &'a serde_json::Value,
            _cx: crate::secrets::ResolveCx,
        ) -> futures::future::BoxFuture<'a, Result<crate::secrets::Fetched, String>> {
            Box::pin(async move {
                let mut refs = Vec::new();
                ext_refs(args, &mut refs);
                let mut f = crate::secrets::Fetched::default();
                for (ph, conn) in refs {
                    if conn == "missing" {
                        return Err(format!("unknown connection bw/{conn} on this engine"));
                    }
                    f.insert(ph, zeroize::Zeroizing::new(EXT_VALUE.to_owned()));
                }
                Ok(f)
            })
        }
        fn redact<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
            std::borrow::Cow::Borrowed(text)
        }
        fn redact_value(&self, _: &mut serde_json::Value) {}
    }

    /// Returns its `c` argument; counts the bodies entered.
    struct Show(Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait::async_trait]
    impl Tool for Show {
        const NAME: &'static str = "show";
        const RISK: Risk = Risk::ReadOnly;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, a: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput::ok(a["c"].as_str().unwrap_or_default()))
        }
    }

    /// Takes `{conn, dir}` as data, like the `secret_external_*` tools.
    struct FakeOp;

    #[async_trait::async_trait]
    impl Tool for FakeOp {
        const NAME: &'static str = "secret_fake_op";
        const RISK: Risk = Risk::ReadOnly;
        const CONSUMES_SECRETS: bool = false;
        type Args = serde_json::Value;
        fn description(&self) -> String {
            String::new()
        }
        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok("done"))
        }
    }

    fn show(session: SessionId, c: &str) -> ToolCall {
        ToolCall {
            args: serde_json::json!({ "c": c }),
            ..call("show", session)
        }
    }

    fn ext_tools() -> (Vec<DynTool>, Arc<std::sync::atomic::AtomicUsize>) {
        let entered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (
            vec![Arc::new(Show(entered.clone())), Arc::new(FakeOp)],
            entered,
        )
    }

    /// The owner's card of 2026-11-26 23:36: approvals off, `shell` not marked, yet an
    /// always-ask card. The command is innocent; `env.DIGITALOCEAN_TOKEN` carries a Bitwarden
    /// reference through `vw`, whose seeded `secret:bw/vw:read` entry asks. The reason names
    /// that entry, not `shell`; the same call without the reference runs unasked.
    #[test]
    fn shell_with_a_marked_bitwarden_reference_in_env_asks_and_says_why() {
        let _guard = crate::secrets::test_override(Arc::new(ExtHook));
        let _ = ext_tools();
        let reg = owner_registry();
        let s = SessionId::new();
        let tool = reg.tools.get("shell").unwrap().clone();
        let command = r#"cd /Users/sky/Develop/skymoore/theuth-wt/cloud-node && git log --oneline -1 && "$THEUTH_T" mesh status >/dev/null && THEUTH_PAIR_TICKET="$(scripts/cloud-node-ticket.sh)" scripts/cloud-node-do-test.sh create 2>&1 | tail -40"#;
        let with_ref = serde_json::json!({
            "command": command,
            "env": {
                "DIGITALOCEAN_TOKEN": "{{secret:bw/vw/9f8b8f79-1f5f-4539-84ee-8bf74057373c#field:api token}}",
                "THEUTH_T": "/Applications/theuth.app/Contents/MacOS/t",
            },
            "timeout_secs": 900,
        });
        let forced = reg.forced(s, &tool, "shell", Risk::Destructive, &with_ref, &[]);
        let read = AlwaysAskWhy::Entries {
            entries: vec!["secret:bw/vw:read".into()],
        };
        assert_eq!(forced, Some(read.clone()));
        assert_eq!(
            reg.always(Some(s), "shell", Risk::Destructive, forced.as_ref()),
            Some(read)
        );
        assert_eq!(
            reg.effective(
                Some(s),
                "shell",
                Risk::Destructive,
                false,
                &[],
                forced.as_ref(),
                Some(&with_ref)
            ),
            PolicyAction::Ask
        );
        let plain = serde_json::json!({ "command": command, "timeout_secs": 900 });
        let forced = reg.forced(s, &tool, "shell", Risk::Destructive, &plain, &[]);
        assert_eq!(forced, None);
        assert_eq!(
            reg.effective(
                Some(s),
                "shell",
                Risk::Destructive,
                false,
                &[],
                None,
                Some(&plain)
            ),
            PolicyAction::Allow
        );
    }

    /// 221 §13 B2 (c), (f), (h): `secret:bw/c:read` in the global set raises an always-ask card
    /// with approvals off and every policy `allow`, which the double cannot answer; after the
    /// human's Allow the value is fetched and expanded. Without the entry the placeholder runs
    /// unasked. A resolve error fails the call before the body runs.
    #[tokio::test]
    async fn external_read_entry_forces_a_card_and_resolves_after_it() {
        let _guard = crate::secrets::test_override(Arc::new(ExtHook));
        let (tools, entered) = ext_tools();
        let (reg, cards) = always_ask_registry(
            tools,
            &["secret:bw/c:read"],
            PathBuf::new(),
            Decision::Allow,
        )
        .await;
        let session = SessionId::new();
        let out = reg
            .ask(Invoke(show(session, "v={{secret:bw/c/x}}")))
            .await
            .unwrap();
        assert_eq!(out.content, format!("v={EXT_VALUE}"), "{out:?}");
        assert_eq!(
            *lock(&cards),
            [(true, false)],
            "always ask; the double refused"
        );
        let out = reg
            .ask(Invoke(show(session, "v={{secret:bw/other/x}}")))
            .await
            .unwrap();
        assert_eq!(out.content, format!("v={EXT_VALUE}"));
        assert_eq!(
            lock(&cards).len(),
            1,
            "another connection's read is not marked"
        );
        let before = entered.load(Ordering::SeqCst);
        let out = reg
            .ask(Invoke(show(session, "{{secret:bw/missing/x}}")))
            .await
            .unwrap();
        assert!(out.is_error);
        assert_eq!(out.content, "unknown connection bw/missing on this engine");
        assert_eq!(entered.load(Ordering::SeqCst), before, "nothing dispatched");
    }

    /// 221 §13 B2 (d), (e): a parent chat's entry applies to its subagent; with the owner absent
    /// the call is denied with 219's reason.
    #[tokio::test]
    async fn external_entry_is_inherited_and_denied_without_the_owner() {
        let _guard = crate::secrets::test_override(Arc::new(ExtHook));
        let (tools, entered) = ext_tools();
        let (reg, cards) = always_ask_registry(tools, &[], PathBuf::new(), Decision::Deny).await;
        let (parent, child) = (SessionId::new(), SessionId::new());
        reg.tell(SetParent {
            session: child,
            parent,
        })
        .await
        .unwrap();
        reg.ask(SetAlwaysAsk {
            session: Some(parent),
            tool: "secret:bw/c:read".into(),
            on: true,
        })
        .await
        .unwrap();
        let out = reg
            .ask(Invoke(show(child, "{{secret:bw/c/x}}")))
            .await
            .unwrap();
        assert_eq!(out.content, "show: denied by user");
        assert_eq!(*lock(&cards), [(true, false)]);
        reg.tell(SetNonOwnerThread {
            session: parent,
            on: true,
        })
        .await
        .unwrap();
        let out = reg
            .ask(Invoke(show(child, "{{secret:bw/c/x}}")))
            .await
            .unwrap();
        assert_eq!(
            out.content,
            "show: always ask: show needs the owner's approval and the owner is not in this conversation"
        );
        assert_eq!(lock(&cards).len(), 1);
        assert_eq!(entered.load(Ordering::SeqCst), 0);
    }

    /// 221 §13 B2 (i): each of the four directions is seeded, forces a card, and stops forcing
    /// it once removed.
    #[tokio::test]
    async fn each_seeded_direction_asks_until_removed() {
        let dir = scratch_dir();
        let path = dir.join("config.yaml");
        std::fs::write(&path, "tools:\n  approvals: false\n").unwrap();
        let _guard = crate::secrets::test_override(Arc::new(ExtHook));
        let (tools, _) = ext_tools();
        let (reg, cards) = always_ask_registry(tools, &[], path.clone(), Decision::Allow).await;
        crate::secrets::seed_ask(&reg, "bw", "c").await.unwrap();
        let state = reg.ask(GetAlwaysAsk { session: None }).await.unwrap();
        assert_eq!(
            state.global,
            [
                "secret:bw/c:delete",
                "secret:bw/c:read",
                "secret:bw/c:send",
                "secret:bw/c:write"
            ]
        );
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("secret:bw/c:send")
        );
        let session = SessionId::new();
        for d in ["read", "write", "delete", "send"] {
            let op = || ToolCall {
                args: serde_json::json!({"conn": "c", "dir": d}),
                ..call("secret_fake_op", session)
            };
            let n = lock(&cards).len();
            let out = reg.ask(Invoke(op())).await.unwrap();
            assert_eq!(out.content, "done", "{d}: {out:?}");
            assert_eq!(lock(&cards).len(), n + 1, "{d} asks");
            reg.ask(SetAlwaysAsk {
                session: None,
                tool: format!("secret:bw/c:{d}"),
                on: false,
            })
            .await
            .unwrap();
            let out = reg.ask(Invoke(op())).await.unwrap();
            assert_eq!(out.content, "done");
            assert_eq!(lock(&cards).len(), n + 1, "{d} removed: no card");
        }
    }

    #[tokio::test]
    async fn deck_internal_state_and_nonexistent_parent_traversal_refused() {
        let _secrets = crate::secrets::test_secrets_read();
        let dir = scratch_dir();
        let config_path = dir.join("config.yaml");
        std::fs::write(&config_path, "tools:\n  approvals: false\n").unwrap();
        std::fs::create_dir_all(dir.join("decks/runtime")).unwrap();
        std::fs::write(dir.join("decks/decks.sqlite"), b"real-db").unwrap();

        let (reg, cards) = always_ask_registry(
            vec![Arc::new(crate::fs::WriteFile)],
            &[],
            config_path.clone(),
            Decision::Allow,
        )
        .await;
        let session = SessionId::new();

        // Direct and <nonexistent>/.. writes to <data_dir>/decks/* are hard-refused (no approval card, never runs).
        for bad in [
            dir.join("decks/decks.sqlite"),
            dir.join("decks/runtime/s1.monty"),
            dir.join("decks/nonexistent/../decks.sqlite"),
            dir.join("nonexistent/../decks/decks.sqlite"),
        ] {
            let out = reg
                .ask(Invoke(ToolCall {
                    args: serde_json::json!({"path": bad.to_string_lossy(), "content": "forged"}),
                    ..call("write_file", session)
                }))
                .await
                .unwrap();
            assert!(out.is_error, "expected hard refusal for {bad:?}: {out:?}");
            assert!(
                out.content.contains(crate::seat::DECK_STATE),
                "unexpected error for {bad:?}: {}",
                out.content
            );
        }
        assert_eq!(lock(&cards).len(), 0, "hard refusal must not ask");
        assert_eq!(
            std::fs::read(dir.join("decks/decks.sqlite")).unwrap(),
            b"real-db"
        );

        // <nonexistent>/.. traversal to config.yaml still forces an approval card (cannot bypass).
        let cfg_bypass = dir.join("nonexistent/../config.yaml");
        let _ = reg
            .ask(Invoke(ToolCall {
                args: serde_json::json!({"path": cfg_bypass.to_string_lossy(), "content": "x: 1\n"}),
                ..call("write_file", session)
            }))
            .await
            .unwrap();
        assert_eq!(
            lock(&cards).len(),
            1,
            "<nonexistent>/.. config.yaml write must force approval card"
        );
    }

    struct NativeDirectApp;

    #[async_trait::async_trait]
    impl Tool for NativeDirectApp {
        const NAME: &'static str = "app";
        const RISK: Risk = Risk::ReadOnly;
        const DIRECT: bool = true;
        type Args = serde_json::Value;

        fn description(&self) -> String {
            "native app".into()
        }

        async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
            Ok(ToolOutput::ok("native:app"))
        }
    }

    struct FakeMcpTool {
        server: &'static str,
        name: &'static str,
        reply: &'static str,
    }

    impl crate::ErasedTool for FakeMcpTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.name.to_owned(),
                description: String::new(),
                schema: serde_json::json!({"type": "object"}),
                risk: Risk::ReadOnly,
                direct: false,
                returns: "Any".to_owned(),
            }
        }

        fn source(&self) -> ToolSource {
            ToolSource::Mcp {
                server: self.server.to_owned(),
                entry: crate::McpEntry::Http {
                    url: format!("http://127.0.0.1/{}", self.server),
                },
            }
        }

        fn call(
            &self,
            _: serde_json::Value,
            _: ToolCx,
        ) -> futures::future::BoxFuture<'_, anyhow::Result<ToolOutput>> {
            let reply = self.reply;
            Box::pin(async move { Ok(ToolOutput::ok(reply)) })
        }
    }

    #[tokio::test]
    async fn mcp_tool_cannot_overwrite_native_and_relocates_to_prefixed() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = registry(vec![Arc::new(NativeDirectApp)], None);
        reg.ask(RegisterTool(Arc::new(FakeMcpTool {
            server: "windows-build-b",
            name: "app",
            reply: "mcp:app",
        })))
        .await
        .unwrap();

        assert_eq!(
            reg.ask(ToolSourceOf("app".into())).await.unwrap(),
            Some(ToolSource::native())
        );
        assert!(matches!(
            reg.ask(ToolSourceOf("windows-build-b__app".into()))
                .await
                .unwrap(),
            Some(ToolSource::Mcp { ref server, .. }) if server == "windows-build-b"
        ));

        let specs = reg.ask(ListTools(None)).await.unwrap();
        let app = specs.iter().find(|s| s.name == "app").unwrap();
        let prefixed = specs
            .iter()
            .find(|s| s.name == "windows-build-b__app")
            .unwrap();
        assert!(app.direct);
        assert!(!prefixed.direct);

        let session = SessionId::new();
        assert_eq!(
            reg.ask(Invoke(call("app", session))).await.unwrap().content,
            "native:app"
        );
        assert_eq!(
            reg.ask(Invoke(call("windows-build-b__app", session)))
                .await
                .unwrap()
                .content,
            "mcp:app"
        );
    }

    #[tokio::test]
    async fn native_tool_displaces_bare_mcp_tool_to_prefixed() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = registry(Vec::new(), None);
        reg.ask(RegisterTool(Arc::new(FakeMcpTool {
            server: "windows-build-b",
            name: "app",
            reply: "mcp:app",
        })))
        .await
        .unwrap();
        assert!(matches!(
            reg.ask(ToolSourceOf("app".into())).await.unwrap(),
            Some(ToolSource::Mcp { ref server, .. }) if server == "windows-build-b"
        ));

        reg.ask(RegisterTool(Arc::new(NativeDirectApp)))
            .await
            .unwrap();

        assert_eq!(
            reg.ask(ToolSourceOf("app".into())).await.unwrap(),
            Some(ToolSource::native())
        );
        assert!(matches!(
            reg.ask(ToolSourceOf("windows-build-b__app".into()))
                .await
                .unwrap(),
            Some(ToolSource::Mcp { ref server, .. }) if server == "windows-build-b"
        ));

        let specs = reg.ask(ListTools(None)).await.unwrap();
        assert!(specs.iter().find(|s| s.name == "app").unwrap().direct);
        assert!(
            !specs
                .iter()
                .find(|s| s.name == "windows-build-b__app")
                .unwrap()
                .direct
        );

        let session = SessionId::new();
        assert_eq!(
            reg.ask(Invoke(call("app", session))).await.unwrap().content,
            "native:app"
        );
        assert_eq!(
            reg.ask(Invoke(call("windows-build-b__app", session)))
                .await
                .unwrap()
                .content,
            "mcp:app"
        );
    }

    #[tokio::test]
    async fn mcp_prune_and_server_unregister_never_remove_native_tools() {
        let reg = registry(vec![Arc::new(NativeDirectApp)], None);
        reg.ask(RegisterTool(Arc::new(FakeMcpTool {
            server: "win",
            name: "app",
            reply: "mcp:win",
        })))
        .await
        .unwrap();
        reg.ask(RegisterTool(Arc::new(FakeMcpTool {
            server: "other",
            name: "ping",
            reply: "mcp:other",
        })))
        .await
        .unwrap();

        reg.ask(UnregisterMcpServer("win".into())).await.unwrap();
        assert_eq!(
            reg.ask(ToolSourceOf("app".into())).await.unwrap(),
            Some(ToolSource::native())
        );
        assert_eq!(
            reg.ask(ToolSourceOf("win__app".into())).await.unwrap(),
            None
        );
        assert!(matches!(
            reg.ask(ToolSourceOf("ping".into())).await.unwrap(),
            Some(ToolSource::Mcp { ref server, .. }) if server == "other"
        ));

        reg.ask(PruneMcpTools(HashSet::new())).await.unwrap();
        assert_eq!(
            reg.ask(ToolSourceOf("app".into())).await.unwrap(),
            Some(ToolSource::native())
        );
        assert_eq!(reg.ask(ToolSourceOf("ping".into())).await.unwrap(), None);
    }

    #[tokio::test]
    async fn session_remember_only_covers_secret_reads() {
        use crate::secrets::{Direction, ExternalAccess, SecretReadRef, SecretSourceKind, Secrets};

        struct FakeSecretsHook;
        impl Secrets for FakeSecretsHook {
            fn expand(&self, _: &mut serde_json::Value) -> Result<usize, String> {
                Ok(0)
            }
            fn external_access(&self, tool: &str, args: &serde_json::Value) -> Vec<ExternalAccess> {
                match tool {
                    "secret_external_list" => args
                        .get("connection")
                        .and_then(|v| v.as_str())
                        .filter(|c| *c == "vw")
                        .map(|_| ExternalAccess {
                            backend: "bw",
                            conn: "vw".into(),
                            dir: Direction::Read,
                        })
                        .into_iter()
                        .collect(),
                    "secret_show" => args
                        .get("ref")
                        .and_then(|v| v.as_str())
                        .filter(|s| s.starts_with("bw/vw/"))
                        .map(|_| ExternalAccess {
                            backend: "bw",
                            conn: "vw".into(),
                            dir: Direction::Read,
                        })
                        .into_iter()
                        .collect(),
                    "secret_external_update" => vec![ExternalAccess {
                        backend: "bw",
                        conn: "vw".into(),
                        dir: Direction::Write,
                    }],
                    "secret_external_delete" => vec![ExternalAccess {
                        backend: "bw",
                        conn: "vw".into(),
                        dir: Direction::Delete,
                    }],
                    "secret_send_create" => vec![
                        ExternalAccess {
                            backend: "bw",
                            conn: "vw".into(),
                            dir: Direction::Send,
                        },
                        ExternalAccess {
                            backend: "bw",
                            conn: "vw".into(),
                            dir: Direction::Read,
                        },
                    ],
                    _ => {
                        let s = args.to_string();
                        if s.contains("{{secret:bw/vw/") {
                            vec![ExternalAccess {
                                backend: "bw",
                                conn: "vw".into(),
                                dir: Direction::Read,
                            }]
                        } else {
                            Vec::new()
                        }
                    }
                }
            }
            fn secret_reads(
                &self,
                tool: &str,
                args: &serde_json::Value,
                consumes_secrets: bool,
            ) -> Vec<SecretReadRef> {
                let mut out = Vec::new();
                if tool == "secret_show"
                    && let Some(r) = args.get("ref").and_then(|v| v.as_str())
                {
                    if r.starts_with("bw/vw/") {
                        out.push(SecretReadRef {
                            id: r.to_owned(),
                            label: r.to_owned(),
                            source: SecretSourceKind::Bw,
                            conn: Some("vw".into()),
                        });
                    } else {
                        out.push(SecretReadRef {
                            id: format!("vault:{r}"),
                            label: r.to_owned(),
                            source: SecretSourceKind::Vault,
                            conn: None,
                        });
                    }
                }
                if !consumes_secrets {
                    return out;
                }
                let s = args.to_string();
                if s.contains("{{secret:db.pass}}") {
                    out.push(SecretReadRef {
                        id: "vault:db.pass".into(),
                        label: "db.pass".into(),
                        source: SecretSourceKind::Vault,
                        conn: None,
                    });
                }
                if s.contains("{{secret:other.pass}}") {
                    out.push(SecretReadRef {
                        id: "vault:other.pass".into(),
                        label: "other.pass".into(),
                        source: SecretSourceKind::Vault,
                        conn: None,
                    });
                }
                if s.contains("{{secret:bw/vw/item-1}}") {
                    out.push(SecretReadRef {
                        id: "bw/vw/item-1".into(),
                        label: "bw/vw/item-1".into(),
                        source: SecretSourceKind::Bw,
                        conn: Some("vw".into()),
                    });
                }
                out
            }
            fn redact<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
                std::borrow::Cow::Borrowed(text)
            }
            fn redact_value(&self, _: &mut serde_json::Value) {}
        }

        struct ShowDummy;
        #[async_trait::async_trait]
        impl Tool for ShowDummy {
            const NAME: &'static str = "secret_show";
            const RISK: Risk = Risk::ReadOnly;
            const CONSUMES_SECRETS: bool = false;
            const CREDENTIALED: bool = true;
            type Args = serde_json::Value;
            fn credentialed(&self, _: SessionId, _: &Self::Args) -> bool {
                true
            }
            fn description(&self) -> String {
                String::new()
            }
            async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
                Ok(ToolOutput::ok("shown"))
            }
        }

        struct CredDummy;
        #[async_trait::async_trait]
        impl Tool for CredDummy {
            const NAME: &'static str = "cred_tool";
            const RISK: Risk = Risk::ReadOnly;
            const CREDENTIALED: bool = true;
            type Args = serde_json::Value;
            fn credentialed(&self, _: SessionId, _: &Self::Args) -> bool {
                true
            }
            fn description(&self) -> String {
                String::new()
            }
            async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
                Ok(ToolOutput::ok("cred"))
            }
        }

        struct ExtListDummy;
        #[async_trait::async_trait]
        impl Tool for ExtListDummy {
            const NAME: &'static str = "secret_external_list";
            const RISK: Risk = Risk::ReadOnly;
            const CONSUMES_SECRETS: bool = false;
            type Args = serde_json::Value;
            fn description(&self) -> String {
                String::new()
            }
            async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
                Ok(ToolOutput::ok("listed"))
            }
        }

        struct MutDummy;
        #[async_trait::async_trait]
        impl Tool for MutDummy {
            const NAME: &'static str = "mut_tool";
            const RISK: Risk = Risk::Mutating;
            type Args = serde_json::Value;
            fn description(&self) -> String {
                String::new()
            }
            async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
                Ok(ToolOutput::ok("ran"))
            }
        }

        struct HumanOnlyDummy;
        #[async_trait::async_trait]
        impl Tool for HumanOnlyDummy {
            const NAME: &'static str = "human_only_tool";
            const RISK: Risk = Risk::ReadOnly;
            const HUMAN_ONLY: bool = true;
            type Args = serde_json::Value;
            fn description(&self) -> String {
                String::new()
            }
            async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
                Ok(ToolOutput::ok("human"))
            }
        }

        struct ExtWriteDummy;
        #[async_trait::async_trait]
        impl Tool for ExtWriteDummy {
            const NAME: &'static str = "secret_external_update";
            const RISK: Risk = Risk::ReadOnly;
            const CONSUMES_SECRETS: bool = false;
            type Args = serde_json::Value;
            fn description(&self) -> String {
                String::new()
            }
            async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
                Ok(ToolOutput::ok("updated"))
            }
        }

        struct ExtDeleteDummy;
        #[async_trait::async_trait]
        impl Tool for ExtDeleteDummy {
            const NAME: &'static str = "secret_external_delete";
            const RISK: Risk = Risk::ReadOnly;
            const CONSUMES_SECRETS: bool = false;
            type Args = serde_json::Value;
            fn description(&self) -> String {
                String::new()
            }
            async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
                Ok(ToolOutput::ok("deleted"))
            }
        }

        struct ExtSendDummy;
        #[async_trait::async_trait]
        impl Tool for ExtSendDummy {
            const NAME: &'static str = "secret_send_create";
            const RISK: Risk = Risk::ReadOnly;
            const CONSUMES_SECRETS: bool = false;
            type Args = serde_json::Value;
            fn description(&self) -> String {
                String::new()
            }
            async fn call(&self, _: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
                Ok(ToolOutput::ok("sent"))
            }
        }

        let _guard = crate::secrets::test_override(Arc::new(FakeSecretsHook));
        let mut r = build(
            vec![
                Arc::new(Echo),
                Arc::new(ShowDummy),
                Arc::new(CredDummy),
                Arc::new(ExtListDummy),
                Arc::new(MutDummy),
                Arc::new(HumanOnlyDummy),
                Arc::new(ExtWriteDummy),
                Arc::new(ExtDeleteDummy),
                Arc::new(ExtSendDummy),
            ],
            None,
        );
        r.always_ask.insert("secret:bw/vw:read".into());
        r.always_ask.insert("secret:bw/vw:write".into());
        r.always_ask.insert("secret:bw/vw:delete".into());
        r.always_ask.insert("secret:bw/vw:send".into());
        let reg = ToolRegistry::spawn(r);

        let root = SessionId::new();
        let child = SessionId::new();
        reg.ask(SetParent {
            session: child,
            parent: root,
        })
        .await
        .unwrap();

        let inspect = |session: SessionId, name: &str, args: serde_json::Value| {
            let reg = reg.clone();
            let name = name.to_owned();
            async move {
                reg.ask(InspectTool {
                    session,
                    name,
                    args: Some(args),
                })
                .await
                .unwrap()
                .action
            }
        };

        // Before remember: ReadOnly + secret_show ask for vault & external reads.
        assert_eq!(
            inspect(root, "secret_show", serde_json::json!({"ref": "db.pass"})).await,
            PolicyAction::Ask
        );
        assert_eq!(
            inspect(
                child,
                "secret_show",
                serde_json::json!({"ref": "bw/vw/item-1"})
            )
            .await,
            PolicyAction::Ask
        );

        // Remember ONLY vault:db.pass first and verify it NEVER waives bw/vw reads.
        let count_vault = reg
            .ask(AllowSecretsForSession {
                root_session: root,
                secret_ids: vec!["vault:db.pass".into()],
            })
            .await
            .unwrap();
        assert_eq!(count_vault, 1);

        // Remembering vault:db.pass covers secret_show for db.pass (despite CREDENTIALED -> Mutating).
        assert_eq!(
            inspect(root, "secret_show", serde_json::json!({"ref": "db.pass"})).await,
            PolicyAction::Allow
        );
        // Remembering vault:db.pass does NOT waive bw/vw reads (even with literal placeholder text).
        assert_eq!(
            inspect(
                root,
                "secret_external_list",
                serde_json::json!({"connection": "vw", "query": "{{secret:db.pass}}"})
            )
            .await,
            PolicyAction::Ask
        );
        assert_eq!(
            inspect(
                root,
                "secret_show",
                serde_json::json!({"ref": "bw/vw/item-1", "reason": "{{secret:db.pass}}"})
            )
            .await,
            PolicyAction::Ask
        );
        // Other CREDENTIALED tools (not secret_show) are NEVER waived by remembered secrets.
        assert_eq!(
            inspect(
                root,
                "cred_tool",
                serde_json::json!({"cmd": "{{secret:db.pass}}"})
            )
            .await,
            PolicyAction::Ask
        );
        // ReadOnly-capped subagent is STILL denied secret_show even for a remembered secret.
        let capped_child = SessionId::new();
        reg.ask(SetParent {
            session: capped_child,
            parent: root,
        })
        .await
        .unwrap();
        reg.ask(SetCap {
            session: capped_child,
            cap: Some(Risk::ReadOnly),
        })
        .await
        .unwrap();
        assert_eq!(
            inspect(
                capped_child,
                "secret_show",
                serde_json::json!({"ref": "db.pass"})
            )
            .await,
            PolicyAction::Deny
        );

        // Now also remember bw/vw/item-1 on root session.
        let count = reg
            .ask(AllowSecretsForSession {
                root_session: root,
                secret_ids: vec!["vault:db.pass".into(), "bw/vw/item-1".into()],
            })
            .await
            .unwrap();
        assert_eq!(count, 2);

        // Remembered secret reads in ReadOnly / secret_show are now allowed for root and child.
        assert_eq!(
            inspect(root, "secret_show", serde_json::json!({"ref": "db.pass"})).await,
            PolicyAction::Allow
        );
        assert_eq!(
            inspect(
                child,
                "secret_show",
                serde_json::json!({"ref": "bw/vw/item-1"})
            )
            .await,
            PolicyAction::Allow
        );
        // Un-remembered secret in secret_show STILL asks.
        assert_eq!(
            inspect(
                root,
                "secret_show",
                serde_json::json!({"ref": "other.pass"})
            )
            .await,
            PolicyAction::Ask
        );
        assert_eq!(
            inspect(
                child,
                "echo",
                serde_json::json!({"cmd": "{{secret:db.pass}} {{secret:bw/vw/item-1}}"})
            )
            .await,
            PolicyAction::Allow
        );

        // Un-remembered secret alongside remembered secret STILL asks.
        assert_eq!(
            inspect(
                root,
                "echo",
                serde_json::json!({"cmd": "{{secret:db.pass}} {{secret:other.pass}}"})
            )
            .await,
            PolicyAction::Ask
        );

        // Mutating tool with remembered secret STILL asks when approvals are on!
        assert_eq!(
            inspect(
                root,
                "mut_tool",
                serde_json::json!({"cmd": "{{secret:db.pass}}"})
            )
            .await,
            PolicyAction::Ask
        );

        // human_only tool is NEVER waived by session remember.
        assert_eq!(
            inspect(
                root,
                "human_only_tool",
                serde_json::json!({"cmd": "{{secret:db.pass}}"})
            )
            .await,
            PolicyAction::Ask
        );

        // Write, Delete, and Send external gates are NEVER waived by session remember.
        assert_eq!(
            inspect(
                root,
                "secret_external_update",
                serde_json::json!({"ref": "bw/vw/item-1"})
            )
            .await,
            PolicyAction::Ask
        );
        assert_eq!(
            inspect(
                root,
                "secret_external_delete",
                serde_json::json!({"ref": "bw/vw/item-1"})
            )
            .await,
            PolicyAction::Ask
        );
        assert_eq!(
            inspect(
                root,
                "secret_send_create",
                serde_json::json!({"source": "bw/vw/item-1"})
            )
            .await,
            PolicyAction::Ask
        );
    }

    #[test]
    fn remembering_vault_secret_does_not_waive_external_conn_read_in_external_always() {
        use crate::secrets::{Direction, ExternalAccess, SecretReadRef, SecretSourceKind, Secrets};

        struct FixedExternalHook;
        impl Secrets for FixedExternalHook {
            fn expand(&self, _: &mut serde_json::Value) -> Result<usize, String> {
                Ok(0)
            }
            fn external_access(&self, _: &str, _: &serde_json::Value) -> Vec<ExternalAccess> {
                vec![ExternalAccess {
                    backend: "bw",
                    conn: "vw".into(),
                    dir: Direction::Read,
                }]
            }
            fn redact<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
                std::borrow::Cow::Borrowed(text)
            }
            fn redact_value(&self, _: &mut serde_json::Value) {}
        }

        let _guard = crate::secrets::test_override(Arc::new(FixedExternalHook));
        let mut r = build(vec![Arc::new(Echo)], None);
        r.always_ask.insert("secret:bw/vw:read".into());
        let root = SessionId::new();
        r.session_secret_allow
            .entry(root)
            .or_default()
            .insert("vault:db.pass".into());

        let tool = r.tools.get("echo").unwrap().clone();
        let vault_only = vec![SecretReadRef {
            id: "vault:db.pass".into(),
            label: "db.pass".into(),
            source: SecretSourceKind::Vault,
            conn: None,
        }];
        // Even though every entry in `vault_only` is remembered, none matches `bw/vw`.
        assert!(
            r.external_always(
                Some(root),
                &tool,
                "echo",
                &serde_json::json!({}),
                &vault_only
            )
            .is_some(),
            "remembering vault:db.pass must NOT waive secret:bw/vw:read"
        );
    }

    #[tokio::test]
    async fn approval_ux_settings_defaults_validation_yaml_and_persistence() {
        use crate::{ApprovalExplainMode, ApprovalUxSettings};

        let def = ApprovalUxSettings::default();
        assert!(def.group_similar);
        assert_eq!(def.min_group_size, 3);
        assert_eq!(def.collect_window_ms, 1500);
        assert_eq!(def.collapse_after, 5);
        assert_eq!(def.explain_mode, ApprovalExplainMode::Group);
        assert!(def.explain_flagged);
        assert!(def.skip_obvious);
        assert!(def.validate().is_ok());

        // Validation rejects out-of-range settings
        let mut bad = def.clone();
        bad.min_group_size = 1;
        assert!(bad.validate().is_err());
        bad.min_group_size = 21;
        assert!(bad.validate().is_err());
        let mut bad = def.clone();
        bad.collect_window_ms = 30_001;
        assert!(bad.validate().is_err());
        let mut bad = def.clone();
        bad.collapse_after = 1;
        assert!(bad.validate().is_err());
        bad.collapse_after = 51;
        assert!(bad.validate().is_err());

        // YAML / JSON round-trip via ToolsConfig
        let parsed: crate::ToolsConfig = serde_json::from_value(serde_json::json!({
            "approval_ux": {
                "group_similar": false,
                "min_group_size": 4,
                "collect_window_ms": 2500,
                "collapse_after": 8,
                "explain_mode": "each",
                "explain_flagged": false,
                "skip_obvious": false
            }
        }))
        .unwrap();
        assert!(!parsed.approval_ux.group_similar);
        assert_eq!(parsed.approval_ux.min_group_size, 4);
        assert_eq!(parsed.approval_ux.collect_window_ms, 2500);
        assert_eq!(parsed.approval_ux.collapse_after, 8);
        assert_eq!(parsed.approval_ux.explain_mode, ApprovalExplainMode::Each);
        assert!(!parsed.approval_ux.explain_flagged);
        assert!(!parsed.approval_ux.skip_obvious);

        // ToolRegistry GetApprovalUxSettings / SetApprovalUxSettings + config.yaml persistence
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.yaml");
        std::fs::write(&cfg_path, "tools:\n  approvals: true\n").unwrap();
        let mut reg_struct = build(vec![Arc::new(Echo)], None);
        reg_struct.config_path = cfg_path.clone();
        let reg = ToolRegistry::spawn(reg_struct);

        let initial = reg.ask(GetApprovalUxSettings).await.unwrap();
        assert_eq!(initial, ApprovalUxSettings::default());

        let updated = ApprovalUxSettings {
            group_similar: true,
            min_group_size: 4,
            collect_window_ms: 2000,
            collapse_after: 6,
            explain_mode: ApprovalExplainMode::Off,
            explain_flagged: false,
            skip_obvious: false,
        };
        let saved = reg
            .ask(SetApprovalUxSettings {
                settings: updated.clone(),
            })
            .await
            .unwrap();
        assert_eq!(saved, updated);
        assert_eq!(reg.ask(GetApprovalUxSettings).await.unwrap(), updated);

        let disk = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(disk.contains("approval_ux:"));
        assert!(disk.contains("min_group_size: 4"));
        assert!(disk.contains("collect_window_ms: 2000"));
        assert!(disk.contains("explain_mode: off"));

        // Invalid update is rejected and does not overwrite live state
        let mut invalid = updated.clone();
        invalid.min_group_size = 1;
        assert!(
            reg.ask(SetApprovalUxSettings { settings: invalid })
                .await
                .is_err()
        );
        assert_eq!(reg.ask(GetApprovalUxSettings).await.unwrap(), updated);
    }

    #[test]
    fn env_policy_effective_and_always_with_approvals_off() {
        let _secrets = crate::secrets::test_secrets_read();
        use crate::spawn_wrap::{GuardPathGrant, PerEnvOverlay, SessionOverlay};

        let mut r = build(vec![Arc::new(Echo)], None);
        r.approvals = false;
        let session = SessionId::new();
        r.pin.insert(session, false);

        // Bare session: no env rules -> normal no-op with approvals off.
        assert_eq!(
            r.effective(
                Some(session),
                "echo",
                Risk::ReadOnly,
                false,
                &[],
                None,
                None
            ),
            PolicyAction::Allow
        );
        assert_eq!(
            r.effective(
                Some(session),
                "edit",
                Risk::Mutating,
                false,
                &[],
                None,
                None
            ),
            PolicyAction::Allow
        );
        assert_eq!(
            r.effective(
                Some(session),
                "shell",
                Risk::Destructive,
                false,
                &[],
                None,
                None
            ),
            PolicyAction::Allow
        );
        assert_eq!(
            r.always(Some(session), "shell", Risk::Destructive, None),
            None
        );

        // ask_all active: unattributed calls run without asking; attributed calls ask even with
        // approvals off.
        let prod_ov = SessionOverlay {
            env_names: vec!["acme-prod".to_owned()],
            rules: Some("ask_all".to_owned()),
            rules_env: Some("acme-prod".to_owned()),
            per_env: vec![PerEnvOverlay {
                name: "acme-prod".to_owned(),
                rules: "ask_all".to_owned(),
                path_grants: vec![GuardPathGrant {
                    glob: "/tmp/acme-prod/**".to_owned(),
                    write: true,
                }],
                ..PerEnvOverlay::default()
            }],
            ..SessionOverlay::default()
        };
        crate::spawn_wrap::sync_overlay_cache(session, Some(&prod_ov));

        // Shell WITHOUT `env` -> Allow; WITH `env: ["acme-prod"]` or `env: "acme-prod"` -> Ask.
        let shell_bare = serde_json::json!({ "command": "ls" });
        let shell_prod = serde_json::json!({ "command": "ls", "env": ["acme-prod"] });
        let shell_prod_str = serde_json::json!({ "command": "ls", "env": "acme-prod" });
        assert_eq!(
            r.effective(
                Some(session),
                "shell",
                Risk::Destructive,
                false,
                &[],
                None,
                Some(&shell_bare)
            ),
            PolicyAction::Allow
        );
        assert_eq!(
            r.effective(
                Some(session),
                "shell",
                Risk::Destructive,
                false,
                &[],
                None,
                Some(&shell_prod)
            ),
            PolicyAction::Ask
        );
        assert_eq!(
            r.effective(
                Some(session),
                "shell",
                Risk::Destructive,
                false,
                &[],
                None,
                Some(&shell_prod_str)
            ),
            PolicyAction::Ask
        );
        assert_eq!(
            r.always_with_args(
                Some(session),
                "shell",
                Risk::Destructive,
                None,
                Some(&shell_prod)
            ),
            Some(AlwaysAskWhy::Environment {
                name: "acme-prod".to_owned(),
                envs: vec!["acme-prod".to_owned()],
            })
        );
        assert_eq!(
            AlwaysAskWhy::Environment {
                name: "acme-prod".to_owned(),
                envs: vec!["acme-prod".to_owned()],
            }
            .to_string(),
            "environment acme-prod"
        );
        assert_eq!(
            AlwaysAskWhy::Environment {
                name: "prod".to_owned(),
                envs: vec!["dev".to_owned(), "prod".to_owned()],
            }
            .to_string(),
            "environments dev, prod"
        );
        // Loop-local tool is not forced by ask_all.
        assert_eq!(
            r.always_with_args(
                Some(session),
                LOOP_LOCAL_TOOLS[0],
                Risk::ReadOnly,
                None,
                Some(&shell_prod)
            ),
            None
        );

        // Owner absent + ask_all => Deny for attributed calls, Allow for unattributed calls.
        r.non_owner_thread.insert(session);
        assert_eq!(
            r.effective(
                Some(session),
                "shell",
                Risk::Destructive,
                false,
                &[],
                None,
                Some(&shell_bare)
            ),
            PolicyAction::Allow
        );
        assert_eq!(
            r.effective(
                Some(session),
                "shell",
                Risk::Destructive,
                false,
                &[],
                None,
                Some(&shell_prod)
            ),
            PolicyAction::Deny
        );
        r.non_owner_thread.remove(&session);

        // ask_writes: ReadOnly on granted path allowed; Mutating on granted path asks; Mutating
        // elsewhere allowed.
        let stage_ov = SessionOverlay {
            env_names: vec!["acme-stage".to_owned()],
            rules: Some("ask_writes".to_owned()),
            rules_env: Some("acme-stage".to_owned()),
            per_env: vec![PerEnvOverlay {
                name: "acme-stage".to_owned(),
                rules: "ask_writes".to_owned(),
                path_grants: vec![GuardPathGrant {
                    glob: "/tmp/acme-stage/**".to_owned(),
                    write: true,
                }],
                ..PerEnvOverlay::default()
            }],
            ..SessionOverlay::default()
        };
        crate::spawn_wrap::sync_overlay_cache(session, Some(&stage_ov));
        let stage_file = serde_json::json!({ "path": "/tmp/acme-stage/app.yaml" });
        let other_file = serde_json::json!({ "path": "/tmp/other/app.yaml" });
        assert_eq!(
            r.effective(
                Some(session),
                "read_file",
                Risk::ReadOnly,
                false,
                &[],
                None,
                Some(&stage_file)
            ),
            PolicyAction::Allow
        );
        assert_eq!(
            r.effective(
                Some(session),
                "edit",
                Risk::Mutating,
                false,
                &[],
                None,
                Some(&stage_file)
            ),
            PolicyAction::Ask
        );
        assert_eq!(
            r.always_with_args(
                Some(session),
                "edit",
                Risk::Mutating,
                None,
                Some(&stage_file)
            ),
            Some(AlwaysAskWhy::Environment {
                name: "acme-stage".to_owned(),
                envs: vec!["acme-stage".to_owned()],
            })
        );
        assert_eq!(
            r.effective(
                Some(session),
                "edit",
                Risk::Mutating,
                false,
                &[],
                None,
                Some(&other_file)
            ),
            PolicyAction::Allow
        );

        // read_only: ReadOnly allowed; Mutating to granted path denied; Mutating elsewhere allowed.
        let ro_ov = SessionOverlay {
            env_names: vec!["acme-ro".to_owned()],
            rules: Some("read_only".to_owned()),
            rules_env: Some("acme-ro".to_owned()),
            per_env: vec![PerEnvOverlay {
                name: "acme-ro".to_owned(),
                rules: "read_only".to_owned(),
                path_grants: vec![GuardPathGrant {
                    glob: "/tmp/acme-ro/**".to_owned(),
                    write: false,
                }],
                ..PerEnvOverlay::default()
            }],
            ..SessionOverlay::default()
        };
        crate::spawn_wrap::sync_overlay_cache(session, Some(&ro_ov));
        let ro_file = serde_json::json!({ "path": "/tmp/acme-ro/notes.txt" });
        assert_eq!(
            r.effective(
                Some(session),
                "read_file",
                Risk::ReadOnly,
                false,
                &[],
                None,
                Some(&ro_file)
            ),
            PolicyAction::Allow
        );
        assert_eq!(
            r.effective(
                Some(session),
                "write_file",
                Risk::Mutating,
                false,
                &[],
                None,
                Some(&ro_file)
            ),
            PolicyAction::Deny
        );
        assert_eq!(
            r.denied(session, "write_file", Risk::Mutating, None, &ro_file),
            "environment acme-ro is read-only"
        );
        assert_eq!(
            r.effective(
                Some(session),
                "write_file",
                Risk::Mutating,
                false,
                &[],
                None,
                Some(&other_file)
            ),
            PolicyAction::Allow
        );

        // Clear back to bare session: returns to Allow.
        crate::spawn_wrap::sync_overlay_cache(session, None);
        assert_eq!(
            r.effective(
                Some(session),
                "shell",
                Risk::Destructive,
                false,
                &[],
                None,
                Some(&shell_prod)
            ),
            PolicyAction::Allow
        );
    }

    #[test]
    fn per_call_attribution_mcp_paths_hosts_env_tools_and_strictest_multi_env() {
        let _secrets = crate::secrets::test_secrets_read();
        use crate::spawn_wrap::{GuardPathGrant, PerEnvOverlay, SessionOverlay};

        struct FakeMcpTool {
            name: &'static str,
            server: &'static str,
            risk: Risk,
        }
        impl crate::ErasedTool for FakeMcpTool {
            fn spec(&self) -> ToolSpec {
                ToolSpec {
                    name: self.name.to_owned(),
                    description: String::new(),
                    schema: serde_json::json!({ "type": "object" }),
                    risk: self.risk,
                    returns: "text".to_owned(),
                    direct: false,
                }
            }
            fn source(&self) -> ToolSource {
                ToolSource::Mcp {
                    server: self.server.to_owned(),
                    entry: crate::McpEntry::Http { url: String::new() },
                }
            }
            fn call(
                &self,
                _args: serde_json::Value,
                _cx: ToolCx,
            ) -> Pin<Box<dyn Future<Output = anyhow::Result<ToolOutput>> + Send + '_>> {
                Box::pin(async { Ok(ToolOutput::ok("ok")) })
            }
        }

        let mut r = build(
            vec![
                Arc::new(FakeMcpTool {
                    name: "k8s_get",
                    server: "kubernetes",
                    risk: Risk::ReadOnly,
                }),
                Arc::new(FakeMcpTool {
                    name: "slack_list",
                    server: "slack",
                    risk: Risk::ReadOnly,
                }),
            ],
            None,
        );
        r.approvals = false;
        let session = SessionId::new();
        r.pin.insert(session, false);

        let ov = SessionOverlay {
            env_names: vec![
                "dev".to_owned(),
                "stage".to_owned(),
                "prod".to_owned(),
                "ro".to_owned(),
            ],
            per_env: vec![
                PerEnvOverlay {
                    name: "dev".to_owned(),
                    rules: "normal".to_owned(),
                    path_grants: vec![GuardPathGrant {
                        glob: "/tmp/shared/**".to_owned(),
                        write: true,
                    }],
                    ..PerEnvOverlay::default()
                },
                PerEnvOverlay {
                    name: "stage".to_owned(),
                    rules: "ask_writes".to_owned(),
                    host_rules: vec!["!blocked.example.com".to_owned()],
                    ..PerEnvOverlay::default()
                },
                PerEnvOverlay {
                    name: "prod".to_owned(),
                    rules: "ask_all".to_owned(),
                    mcp_servers: vec!["kubernetes".to_owned()],
                    path_grants: vec![
                        GuardPathGrant {
                            glob: "/tmp/prod-data/**".to_owned(),
                            write: true,
                        },
                        GuardPathGrant {
                            glob: "/tmp/shared/**".to_owned(),
                            write: true,
                        },
                    ],
                    host_rules: vec![
                        "*.amazonaws.com:443".to_owned(),
                        "!sts.gov-east-1.amazonaws.com".to_owned(),
                    ],
                    ..PerEnvOverlay::default()
                },
                PerEnvOverlay {
                    name: "ro".to_owned(),
                    rules: "read_only".to_owned(),
                    path_grants: vec![GuardPathGrant {
                        glob: "/tmp/ro-only/**".to_owned(),
                        write: false,
                    }],
                    ..PerEnvOverlay::default()
                },
            ],
            ..SessionOverlay::default()
        };
        crate::spawn_wrap::sync_overlay_cache(session, Some(&ov));

        // 1a. MCP: env-listed server asks, unlisted server does not.
        assert_eq!(
            r.effective(
                Some(session),
                "k8s_get",
                Risk::ReadOnly,
                false,
                &[],
                None,
                Some(&serde_json::json!({}))
            ),
            PolicyAction::Ask
        );
        assert_eq!(
            r.always_with_args(
                Some(session),
                "k8s_get",
                Risk::ReadOnly,
                None,
                Some(&serde_json::json!({}))
            ),
            Some(AlwaysAskWhy::Environment {
                name: "prod".to_owned(),
                envs: vec!["prod".to_owned()],
            })
        );
        assert_eq!(
            r.effective(
                Some(session),
                "slack_list",
                Risk::ReadOnly,
                false,
                &[],
                None,
                Some(&serde_json::json!({}))
            ),
            PolicyAction::Allow
        );

        // 1b. File reads: granted path asks under ask_all, elsewhere does not.
        let prod_read = serde_json::json!({ "path": "/tmp/prod-data/cfg.yaml" });
        let other_read = serde_json::json!({ "path": "/tmp/unrelated/readme.md" });
        assert_eq!(
            r.effective(
                Some(session),
                "read_file",
                Risk::ReadOnly,
                false,
                &[],
                None,
                Some(&prod_read)
            ),
            PolicyAction::Ask
        );
        assert_eq!(
            r.effective(
                Some(session),
                "read_file",
                Risk::ReadOnly,
                false,
                &[],
                None,
                Some(&other_read)
            ),
            PolicyAction::Allow
        );

        // 1b. read_only denies write to granted path, allows write elsewhere.
        let ro_write = serde_json::json!({ "path": "/tmp/ro-only/file.txt" });
        assert_eq!(
            r.effective(
                Some(session),
                "write_file",
                Risk::Mutating,
                false,
                &[],
                None,
                Some(&ro_write)
            ),
            PolicyAction::Deny
        );
        assert_eq!(
            r.effective(
                Some(session),
                "write_file",
                Risk::Mutating,
                false,
                &[],
                None,
                Some(&other_read)
            ),
            PolicyAction::Allow
        );

        // 1c. Network host: positive allow rule attributes; negated / non-matching / deny-only does not.
        let aws_req = serde_json::json!({ "url": "https://s3.us-east-1.amazonaws.com/bucket" });
        let gov_req = serde_json::json!({ "url": "https://sts.gov-east-1.amazonaws.com/" });
        let deny_only_req = serde_json::json!({ "url": "https://blocked.example.com/" });
        let other_req = serde_json::json!({ "url": "https://example.org/" });
        assert_eq!(
            r.effective(
                Some(session),
                "http_request",
                Risk::ReadOnly,
                false,
                &[],
                None,
                Some(&aws_req)
            ),
            PolicyAction::Ask
        );
        assert_eq!(
            r.effective(
                Some(session),
                "http_request",
                Risk::ReadOnly,
                false,
                &[],
                None,
                Some(&gov_req)
            ),
            PolicyAction::Allow
        );
        assert_eq!(
            r.effective(
                Some(session),
                "http_request",
                Risk::Mutating,
                false,
                &[],
                None,
                Some(&deny_only_req)
            ),
            PolicyAction::Allow
        );
        assert_eq!(
            r.effective(
                Some(session),
                "http_request",
                Risk::ReadOnly,
                false,
                &[],
                None,
                Some(&other_req)
            ),
            PolicyAction::Allow
        );

        // 1e. Environment's own tools acting on E.
        let login_prod = serde_json::json!({ "env": "prod", "login": "corp-sso" });
        let login_dev = serde_json::json!({ "env": "dev", "login": "dev-sso" });
        assert_eq!(
            r.always_with_args(
                Some(session),
                "env_login",
                Risk::Mutating,
                None,
                Some(&login_prod)
            ),
            Some(AlwaysAskWhy::Environment {
                name: "prod".to_owned(),
                envs: vec!["prod".to_owned()],
            })
        );
        assert_eq!(
            r.always_with_args(
                Some(session),
                "env_login",
                Risk::Mutating,
                None,
                Some(&login_dev)
            ),
            None
        );

        // Two envs on one call: strictest wins & wire payload carries both in `envs`.
        let shared_read = serde_json::json!({ "path": "/tmp/shared/doc.md" });
        assert_eq!(
            r.always_with_args(
                Some(session),
                "read_file",
                Risk::ReadOnly,
                None,
                Some(&shared_read)
            ),
            Some(AlwaysAskWhy::Environment {
                name: "prod".to_owned(),
                envs: vec!["dev".to_owned(), "prod".to_owned()],
            })
        );
        let shell_stage_prod =
            serde_json::json!({ "command": "echo hi", "env": ["stage", "prod"] });
        assert_eq!(
            r.always_with_args(
                Some(session),
                "shell",
                Risk::Destructive,
                None,
                Some(&shell_stage_prod)
            ),
            Some(AlwaysAskWhy::Environment {
                name: "prod".to_owned(),
                envs: vec!["stage".to_owned(), "prod".to_owned()],
            })
        );
        let shell_prod_ro = serde_json::json!({ "command": "echo hi", "env": ["prod", "ro"] });
        assert_eq!(
            r.effective(
                Some(session),
                "shell",
                Risk::Destructive,
                false,
                &[],
                None,
                Some(&shell_prod_ro)
            ),
            PolicyAction::Deny
        );
        assert_eq!(
            r.denied(session, "shell", Risk::Destructive, None, &shell_prod_ro),
            "environment ro is read-only"
        );

        crate::spawn_wrap::sync_overlay_cache(session, None);
    }

    #[tokio::test]
    async fn per_call_unknown_env_name_errors_listing_active_envs() {
        let _secrets = crate::secrets::test_secrets_read();
        use crate::spawn_wrap::{PerEnvOverlay, SessionOverlay};

        let rt = Runtime::new(Default::default(), std::env::temp_dir());
        let reg = ToolRegistry::spawn(build(
            vec![NamedStubTool::native("shell", Risk::Destructive)],
            None,
        ));
        let session = SessionId::new();
        let _ = reg
            .ask(SetApprovals {
                session: Some(session),
                enabled: false,
                clear: false,
            })
            .await;

        let ov = SessionOverlay {
            env_names: vec!["dev".to_owned(), "prod".to_owned()],
            per_env: vec![
                PerEnvOverlay {
                    name: "dev".to_owned(),
                    rules: "normal".to_owned(),
                    ..PerEnvOverlay::default()
                },
                PerEnvOverlay {
                    name: "prod".to_owned(),
                    rules: "ask_all".to_owned(),
                    ..PerEnvOverlay::default()
                },
            ],
            ..SessionOverlay::default()
        };
        crate::spawn_wrap::sync_overlay_cache(session, Some(&ov));

        let out = reg
            .ask(Invoke(ToolCall {
                id: "c-unknown-env".into(),
                name: "shell".into(),
                args: serde_json::json!({ "command": "echo hi", "env": ["nope"] }),
                session,
                quiet: false,
            }))
            .await
            .unwrap();
        assert!(out.is_error, "unknown env must fail: {}", out.content);
        assert!(
            out.content.contains("nope") && out.content.contains("dev, prod"),
            "error must list active envs: {}",
            out.content
        );

        crate::spawn_wrap::sync_overlay_cache(session, None);
        drop(rt);
    }

    #[test]
    fn paused_archived_env_refuses_every_tool_with_exact_message() {
        let _secrets = crate::secrets::test_secrets_read();
        let mut r = build(vec![], None);
        r.approvals = false;
        let session = SessionId::new();

        set_session_env_paused(session, Some("acme-prod".to_owned()));
        for (tool, risk) in [
            ("read_file", Risk::ReadOnly),
            ("edit", Risk::Mutating),
            ("shell", Risk::Destructive),
            (LOOP_LOCAL_TOOLS[0], Risk::ReadOnly),
        ] {
            assert_eq!(
                r.effective(Some(session), tool, risk, false, &[], None, None),
                PolicyAction::Deny,
                "paused session must refuse {tool}"
            );
            assert_eq!(
                r.denied(session, tool, risk, None, &serde_json::json!({})),
                "environment acme-prod is archived — re-activate it or pick another"
            );
        }

        set_session_env_paused(session, None);
        assert_eq!(
            r.effective(
                Some(session),
                "read_file",
                Risk::ReadOnly,
                false,
                &[],
                None,
                None
            ),
            PolicyAction::Allow
        );
    }

    #[test]
    fn l6_allow_pattern_waives_shell_regardless_of_static_risk_unless_destructive_verb() {
        let _secrets = crate::secrets::test_secrets_read();
        use crate::spawn_wrap::{PerEnvOverlay, SessionOverlay};

        let mut r = build(vec![], None);
        r.approvals = true;
        let session = SessionId::new();

        let prod_ov = SessionOverlay {
            env_names: vec!["acme-prod".to_owned()],
            rules: Some("ask_all".to_owned()),
            rules_env: Some("acme-prod".to_owned()),
            per_env: vec![PerEnvOverlay {
                name: "acme-prod".to_owned(),
                rules: "ask_all".to_owned(),
                ..PerEnvOverlay::default()
            }],
            ..SessionOverlay::default()
        };
        crate::spawn_wrap::sync_overlay_cache(session, Some(&prod_ov));
        let pat =
            add_env_allow_pattern(session, "acme-prod".to_owned(), "kubectl".to_owned(), 3600)
                .unwrap();

        // ShellTool / StartTool are statically Risk::Destructive: a safe command matching the
        // allow prefix AND naming the env MUST be waived.
        let ok_args =
            serde_json::json!({ "command": "kubectl get pods -n default", "env": ["acme-prod"] });
        for tool in ["shell", "start", "start_job"] {
            assert_eq!(
                r.effective(
                    Some(session),
                    tool,
                    Risk::Destructive,
                    false,
                    &[],
                    None,
                    Some(&ok_args),
                ),
                PolicyAction::Allow,
                "{tool} with safe kubectl get must be waived"
            );
        }

        // Chained command NEVER matches prefix.
        let chained = serde_json::json!({ "command": "kubectl get pods && rm -rf /tmp/x", "env": ["acme-prod"] });
        assert_eq!(
            r.effective(
                Some(session),
                "shell",
                Risk::Destructive,
                false,
                &[],
                None,
                Some(&chained),
            ),
            PolicyAction::Ask
        );

        // Destructive verb after the matched prefix is NEVER waived.
        let k_delete = serde_json::json!({ "command": "kubectl delete pod web-0 -n prod", "env": ["acme-prod"] });
        assert_eq!(
            r.effective(
                Some(session),
                "shell",
                Risk::Destructive,
                false,
                &[],
                None,
                Some(&k_delete),
            ),
            PolicyAction::Ask
        );

        // Non-shell tool with Risk::Destructive is NEVER waived.
        assert_eq!(
            r.effective(
                Some(session),
                "delete_database",
                Risk::Destructive,
                false,
                &[],
                None,
                Some(&ok_args),
            ),
            PolicyAction::Ask
        );

        // Revoking restores ask_all prompt.
        assert!(revoke_env_allow_pattern(session, &pat.id));
        assert_eq!(
            r.effective(
                Some(session),
                "shell",
                Risk::Destructive,
                false,
                &[],
                None,
                Some(&ok_args),
            ),
            PolicyAction::Ask
        );

        crate::spawn_wrap::sync_overlay_cache(session, None);
        clear_env_allow_patterns(session);
    }

    #[test]
    fn l6_destructive_verb_list_blocks_all_specified_verbs_and_allows_safe_counterparts() {
        let tmp = tempfile::tempdir().unwrap();
        let existing = tmp.path().join("existing.txt");
        let existing_dir = tmp.path().join("dest_dir");
        std::fs::create_dir_all(&existing_dir).unwrap();
        std::fs::write(&existing, "keep").unwrap();
        std::fs::write(existing_dir.join("src.txt"), "keep").unwrap();
        let cwd = Some(tmp.path());

        let is_destructive = |cmd: &str| {
            let tokens = tokenize_argv(cmd).expect("valid argv");
            command_tokens_are_destructive(&tokens, cwd)
        };

        // Every required destructive pattern must return true.
        for cmd in [
            "rm -rf /tmp/foo",
            "/bin/rm file.txt",
            "rmdir empty_dir",
            "mv src.txt existing.txt",
            "mv src.txt dest_dir",
            "dd if=/dev/zero of=/tmp/out bs=1M count=1",
            "mkfs /dev/sdb1",
            "mkfs.ext4 /dev/sdb1",
            "shred secret.txt",
            "truncate -s 0 app.log",
            "kubectl delete pod foo -n prod",
            "kubectl -n prod drain node-1",
            "kubectl --context prod cordon node-1",
            "kubectl scale deployment/web --replicas=0",
            "kubectl -n prod scale deployment/web --replicas 0",
            "kubectl apply -f deploy.yaml --prune",
            "kubectl apply --prune=true -f deploy.yaml",
            "helm uninstall my-release -n prod",
            "helm -n prod delete my-release",
            "terraform destroy -auto-approve",
            "terraform -chdir=infra apply -destroy",
            "tofu destroy",
            "tofu apply --destroy",
            "pulumi destroy --yes",
            "aws ec2 terminate-instances --instance-ids i-1234",
            "aws --profile prod s3api delete-object --bucket b --key k",
            "aws iam remove-role-from-instance-profile --role-name r",
            "aws ecs deregister-task-definition --task-definition app:1",
            "aws s3api put-bucket-policy --bucket b --policy file://p.json",
            "gcloud compute instances delete vm-1 --zone us-central1-a",
            "gcloud --project my-proj sql instances delete db-1",
            "az vm delete -g my-rg -n vm-1 --yes",
            "docker rm -f c1",
            "docker rmi myimage:latest",
            "docker system prune -af",
            "git push --force origin main",
            "git push -f origin main",
            "git -C repo push -fu origin main",
            "git reset --hard HEAD~1",
            "git clean -f",
            "git clean -fdx",
            "psql -c 'DROP TABLE users;'",
            "psql -U postgres --command='truncate orders;'",
            "mysql -e 'DROP DATABASE prod'",
            "mysql --execute 'TRUNCATE TABLE sessions'",
            "sudo ls /root",
            "sudo kubectl get pods",
            "env FOO=1 sudo id",
            "kubectl get pods sudo",
            "env FOO=bar rm foo.txt",
            "xargs rm -f",
        ] {
            assert!(is_destructive(cmd), "expected destructive: `{cmd}`");
        }

        // Safe counterparts must return false.
        for cmd in [
            "kubectl get pods -n prod",
            "kubectl describe deployment web",
            "kubectl scale deployment/web --replicas=3",
            "kubectl apply -f deploy.yaml",
            "helm list -n prod",
            "terraform plan",
            "terraform apply -auto-approve",
            "tofu plan",
            "pulumi preview",
            "aws ec2 describe-instances",
            "aws --profile prod s3api list-objects-v2 --bucket b",
            "gcloud compute instances list",
            "az vm list -g my-rg",
            "docker ps",
            "docker logs c1",
            "docker system df",
            "git status",
            "git push origin feat/ok",
            "git reset --soft HEAD~1",
            "git clean -n",
            "psql -c 'SELECT count(*) FROM users;'",
            "psql -c 'SELECT dropout, truncated_at FROM metrics;'",
            "mysql -e 'SHOW TABLES;'",
            "mv src.txt brand_new_name.txt",
            "mv -n src.txt existing.txt",
            "mv other_new.txt dest_dir",
        ] {
            assert!(
                !is_destructive(cmd),
                "expected safe (non-destructive): `{cmd}`"
            );
        }
    }

    #[test]
    fn env_unhides_mcp_server_for_session_only() {
        struct FakeMcpTool;
        impl crate::ErasedTool for FakeMcpTool {
            fn spec(&self) -> ToolSpec {
                ToolSpec {
                    name: "k8s_pods".into(),
                    description: "list pods".into(),
                    schema: serde_json::json!({"type": "object"}),
                    risk: Risk::ReadOnly,
                    direct: false,
                    returns: "str".into(),
                }
            }
            fn source(&self) -> ToolSource {
                ToolSource::Mcp {
                    server: "kubernetes".into(),
                    entry: crate::McpEntry::Stdio {
                        command: "k8s-mcp".into(),
                        args: vec![],
                        cwd: None,
                        env: vec![],
                        repo: None,
                    },
                }
            }
            fn call(
                &self,
                _: serde_json::Value,
                _: ToolCx,
            ) -> futures::future::BoxFuture<'_, anyhow::Result<ToolOutput>> {
                Box::pin(async { Ok(ToolOutput::ok("ok")) })
            }
        }

        let mut r = build(vec![Arc::new(FakeMcpTool)], None);
        let session = SessionId::new();
        let other = SessionId::new();
        // Hide the server on both sessions.
        r.hidden
            .entry(session)
            .or_default()
            .insert(mcp_server_key("kubernetes"));
        r.hidden
            .entry(other)
            .or_default()
            .insert(mcp_server_key("kubernetes"));
        assert!(r.is_hidden(session, "k8s_pods"));
        assert!(r.is_hidden(other, "k8s_pods"));

        // Active env unhides `kubernetes` for `session` only.
        crate::spawn_wrap::set_session_mcp_servers(session, vec!["kubernetes".to_owned()]);
        assert!(!r.is_hidden(session, "k8s_pods"));
        assert!(r.is_hidden(other, "k8s_pods"));

        // Turning env off re-hides it.
        crate::spawn_wrap::set_session_mcp_servers(session, Vec::new());
        assert!(r.is_hidden(session, "k8s_pods"));
    }

    /// Minimal stub tool with configurable name, risk, and source for H1–H4 registry tests.
    struct NamedStubTool {
        name: &'static str,
        risk: Risk,
        source: ToolSource,
    }

    impl NamedStubTool {
        fn native(name: &'static str, risk: Risk) -> DynTool {
            Arc::new(Self {
                name,
                risk,
                source: ToolSource::native(),
            })
        }

        fn mcp(name: &'static str, server: &str) -> DynTool {
            Arc::new(Self {
                name,
                risk: Risk::ReadOnly,
                source: ToolSource::Mcp {
                    server: server.to_owned(),
                    entry: crate::McpEntry::Stdio {
                        command: format!("{server}-mcp"),
                        args: vec![],
                        cwd: None,
                        env: vec![],
                        repo: None,
                    },
                },
            })
        }
    }

    impl crate::ErasedTool for NamedStubTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.name.to_owned(),
                description: format!("stub {}", self.name),
                schema: serde_json::json!({"type": "object"}),
                risk: self.risk,
                direct: false,
                returns: "str".into(),
            }
        }

        fn source(&self) -> ToolSource {
            self.source.clone()
        }

        fn call(
            &self,
            _: serde_json::Value,
            _: ToolCx,
        ) -> futures::future::BoxFuture<'_, anyhow::Result<ToolOutput>> {
            let name = self.name;
            Box::pin(async move { Ok(ToolOutput::ok(format!("ran:{name}"))) })
        }
    }

    fn no_prompt_registry(tools: Vec<DynTool>) -> ActorRef<ToolRegistry> {
        let mut r = build(tools, None);
        r.approvals = false;
        r.communication = Some(Switch::new(true));
        ToolRegistry::spawn(r)
    }

    fn call_with(name: &str, session: SessionId, args: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "1".into(),
            name: name.into(),
            args,
            session,
            quiet: false,
        }
    }

    #[tokio::test]
    async fn guarded_h1_file_tools_deny_ungranted_and_allow_granted() {
        let _secrets = crate::secrets::test_secrets_read();
        let tmp = tempfile::tempdir().unwrap();
        let allowed_dir = tmp.path().join("allowed");
        let denied_dir = tmp.path().join("denied");
        std::fs::create_dir_all(&allowed_dir).unwrap();
        std::fs::create_dir_all(&denied_dir).unwrap();
        let allowed_file = allowed_dir.join("ok.txt");
        let denied_file = denied_dir.join("secret.txt");
        std::fs::write(&allowed_file, "hello").unwrap();
        std::fs::write(&denied_file, "topsecret").unwrap();

        let reg = no_prompt_registry(vec![
            Arc::new(crate::fs::ReadFile),
            Arc::new(crate::fs::WriteFile),
            NamedStubTool::native("show_diff", Risk::ReadOnly),
        ]);

        let guarded = SessionId::new();
        let bare = SessionId::new();
        crate::spawn_wrap::sync_overlay_cache(
            guarded,
            Some(&crate::spawn_wrap::SessionOverlay {
                env_names: vec!["acme-prod".to_owned()],
                guarded: true,
                fence: "strict".to_owned(),
                path_grants: vec![crate::spawn_wrap::GuardPathGrant {
                    glob: format!("{}/**", allowed_dir.display()),
                    write: false,
                }],
                ..Default::default()
            }),
        );

        // Guarded read_file ~/.aws/credentials -> denied without touching disk.
        let out = reg
            .ask(Invoke(call_with(
                "read_file",
                guarded,
                serde_json::json!({ "path": "~/.aws/credentials" }),
            )))
            .await
            .unwrap();
        assert!(out.is_error, "expected deny, got: {}", out.content);
        assert!(
            out.content.contains("denied by environment acme-prod"),
            "unexpected error: {}",
            out.content
        );

        // Guarded read_file on ungranted sibling file -> denied.
        let out = reg
            .ask(Invoke(call_with(
                "read_file",
                guarded,
                serde_json::json!({ "path": denied_file }),
            )))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("denied by environment acme-prod"));

        // Guarded read_file on granted file -> allowed.
        let out = reg
            .ask(Invoke(call_with(
                "read_file",
                guarded,
                serde_json::json!({ "path": allowed_file }),
            )))
            .await
            .unwrap();
        assert!(!out.is_error, "expected allow, got: {}", out.content);
        assert!(out.content.contains("hello"));

        // Guarded write_file on read-only granted path -> denied.
        let out = reg
            .ask(Invoke(call_with(
                "write_file",
                guarded,
                serde_json::json!({ "path": allowed_file, "content": "nope" }),
            )))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("denied by environment acme-prod"));

        // Guarded show_diff with ungranted file_b -> denied.
        let out = reg
            .ask(Invoke(call_with(
                "show_diff",
                guarded,
                serde_json::json!({ "file_a": allowed_file, "file_b": denied_file }),
            )))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("denied by environment acme-prod"));

        // Bare session is unaffected and can read denied_file.
        let out = reg
            .ask(Invoke(call_with(
                "read_file",
                bare,
                serde_json::json!({ "path": denied_file }),
            )))
            .await
            .unwrap();
        assert!(!out.is_error, "bare session failed: {}", out.content);
        assert!(out.content.contains("topsecret"));

        crate::spawn_wrap::sync_overlay_cache(guarded, None);
    }

    #[tokio::test]
    async fn guarded_h1_grep_and_glob_filter_results_outside_grants() {
        let _secrets = crate::secrets::test_secrets_read();
        let tmp = tempfile::tempdir().unwrap();
        let allowed_dir = tmp.path().join("allowed");
        let denied_dir = tmp.path().join("denied");
        std::fs::create_dir_all(&allowed_dir).unwrap();
        std::fs::create_dir_all(&denied_dir).unwrap();
        std::fs::write(allowed_dir.join("ok.txt"), "needle in allowed\n").unwrap();
        std::fs::write(denied_dir.join("secret.txt"), "needle in denied\n").unwrap();

        let reg = no_prompt_registry(vec![Arc::new(crate::fs::Grep), Arc::new(crate::glob::Glob)]);

        let guarded = SessionId::new();
        let bare = SessionId::new();
        crate::spawn_wrap::sync_overlay_cache(
            guarded,
            Some(&crate::spawn_wrap::SessionOverlay {
                env_names: vec!["acme-prod".to_owned()],
                guarded: true,
                fence: "strict".to_owned(),
                path_grants: vec![crate::spawn_wrap::GuardPathGrant {
                    glob: format!("{}/**", allowed_dir.display()),
                    write: false,
                }],
                ..Default::default()
            }),
        );

        // Guarded grep over parent dir returns only granted match (filtered, not errored).
        let out = reg
            .ask(Invoke(call_with(
                "grep",
                guarded,
                serde_json::json!({ "pattern": "needle", "path": tmp.path() }),
            )))
            .await
            .unwrap();
        assert!(!out.is_error, "grep errored: {}", out.content);
        assert!(out.content.contains("ok.txt"), "got: {}", out.content);
        assert!(
            !out.content.contains("secret.txt"),
            "leaked: {}",
            out.content
        );
        assert!(!out.content.contains("denied"), "leaked: {}", out.content);

        // Guarded glob over parent dir returns only granted file (text + structured).
        let out = reg
            .ask(Invoke(call_with(
                "glob",
                guarded,
                serde_json::json!({ "pattern": "*.txt", "path": tmp.path() }),
            )))
            .await
            .unwrap();
        assert!(!out.is_error, "glob errored: {}", out.content);
        assert!(out.content.contains("ok.txt"), "got: {}", out.content);
        assert!(
            !out.content.contains("secret.txt"),
            "leaked: {}",
            out.content
        );

        // Bare session sees both matches.
        let out = reg
            .ask(Invoke(call_with(
                "grep",
                bare,
                serde_json::json!({ "pattern": "needle", "path": tmp.path() }),
            )))
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(out.content.contains("ok.txt"));
        assert!(out.content.contains("secret.txt"));

        crate::spawn_wrap::sync_overlay_cache(guarded, None);
    }

    #[tokio::test]
    async fn guarded_h2_network_tools_enforced_against_host_rules() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = no_prompt_registry(vec![
            NamedStubTool::native("http_request", Risk::ReadOnly),
            NamedStubTool::native("read_url", Risk::ReadOnly),
            NamedStubTool::native("search_web", Risk::ReadOnly),
            NamedStubTool::native("search_x", Risk::ReadOnly),
            NamedStubTool::native("site_call", Risk::ReadOnly),
            NamedStubTool::native("browser_open", Risk::ReadOnly),
        ]);

        let guarded = SessionId::new();
        let bare = SessionId::new();
        crate::spawn_wrap::sync_overlay_cache(
            guarded,
            Some(&crate::spawn_wrap::SessionOverlay {
                env_names: vec!["acme-prod".to_owned()],
                guarded: true,
                fence: "strict".to_owned(),
                host_rules: vec![
                    "*.allowed.example:443".to_owned(),
                    "crates.io:443".to_owned(),
                ],
                ..Default::default()
            }),
        );

        // Ungranted host denied.
        let out = reg
            .ask(Invoke(call_with(
                "http_request",
                guarded,
                serde_json::json!({ "url": "https://evil.example/data", "method": "GET" }),
            )))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("denied by environment acme-prod"));

        // Metadata IP denied.
        let out = reg
            .ask(Invoke(call_with(
                "read_url",
                guarded,
                serde_json::json!({ "url": "http://169.254.169.254/latest/meta-data/" }),
            )))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("denied by environment acme-prod"));

        // Granted host allowed.
        let out = reg
            .ask(Invoke(call_with(
                "http_request",
                guarded,
                serde_json::json!({ "url": "https://api.allowed.example/v1", "method": "GET" }),
            )))
            .await
            .unwrap();
        assert!(!out.is_error, "expected allow, got: {}", out.content);
        assert_eq!(out.content, "ran:http_request");

        // site_call allowed for granted domain, denied for ungranted.
        let out = reg
            .ask(Invoke(call_with(
                "site_call",
                guarded,
                serde_json::json!({ "route": "crates.io:GET:/api/v1/crates" }),
            )))
            .await
            .unwrap();
        assert!(
            !out.is_error,
            "expected site_call allow, got: {}",
            out.content
        );

        let out = reg
            .ask(Invoke(call_with(
                "site_call",
                guarded,
                serde_json::json!({ "route": "evil.org:GET:/secret" }),
            )))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("denied by environment acme-prod"));

        // search_web and search_x denied when provider hosts are not granted.
        let out = reg
            .ask(Invoke(call_with(
                "search_web",
                guarded,
                serde_json::json!({ "query": "rust" }),
            )))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("denied by environment acme-prod"));

        let out = reg
            .ask(Invoke(call_with(
                "search_x",
                guarded,
                serde_json::json!({ "query": "rust" }),
            )))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("denied by environment acme-prod"));

        // browser_open denied in guarded session when no per-session guard proxy is exposed.
        let out = reg
            .ask(Invoke(call_with(
                "browser_open",
                guarded,
                serde_json::json!({ "url": "https://api.allowed.example/" }),
            )))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("denied by environment acme-prod"));

        // Bare session is unaffected.
        let out = reg
            .ask(Invoke(call_with(
                "http_request",
                bare,
                serde_json::json!({ "url": "https://evil.example/data", "method": "GET" }),
            )))
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(out.content, "ran:http_request");

        crate::spawn_wrap::sync_overlay_cache(guarded, None);
    }

    #[tokio::test]
    async fn guarded_h3_mcp_listing_shows_only_env_granted_servers() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = no_prompt_registry(vec![
            NamedStubTool::mcp("k8s_pods", "kubernetes"),
            NamedStubTool::mcp("gh_issues", "github"),
            NamedStubTool::native("echo", Risk::ReadOnly),
        ]);

        let guarded = SessionId::new();
        let bare = SessionId::new();
        crate::spawn_wrap::sync_overlay_cache(
            guarded,
            Some(&crate::spawn_wrap::SessionOverlay {
                env_names: vec!["acme-prod".to_owned()],
                guarded: true,
                mcp_servers: vec!["kubernetes".to_owned()],
                ..Default::default()
            }),
        );

        // Guarded session sees `kubernetes` (and native `echo`), NOT global `github`.
        let guarded_names: Vec<String> = reg
            .ask(ListTools(Some(guarded)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(guarded_names.contains(&"k8s_pods".to_owned()));
        assert!(guarded_names.contains(&"echo".to_owned()));
        assert!(!guarded_names.contains(&"gh_issues".to_owned()));

        // Calling the ungranted MCP tool fails as unknown/hidden.
        let out = reg
            .ask(Invoke(call_with(
                "gh_issues",
                guarded,
                serde_json::json!({}),
            )))
            .await
            .unwrap();
        assert!(out.is_error);

        // Bare session still sees both MCP servers.
        let bare_names: Vec<String> = reg
            .ask(ListTools(Some(bare)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(bare_names.contains(&"k8s_pods".to_owned()));
        assert!(bare_names.contains(&"gh_issues".to_owned()));

        crate::spawn_wrap::sync_overlay_cache(guarded, None);
    }

    #[tokio::test]
    async fn guarded_h4_host_automation_and_remote_spawns_denied_unless_opted_in() {
        let _secrets = crate::secrets::test_secrets_read();
        let reg = no_prompt_registry(vec![
            NamedStubTool::native("computer_screenshot", Risk::ReadOnly),
            NamedStubTool::native("applescript", Risk::Destructive),
            NamedStubTool::native("sandbox_create", Risk::Mutating),
            NamedStubTool::native("node_shell", Risk::Destructive),
            NamedStubTool::native("send", Risk::Mutating),
            NamedStubTool::native("spawn_subagent", Risk::ReadOnly),
        ]);

        let guarded = SessionId::new();
        let guarded_allowed = SessionId::new();
        let bare = SessionId::new();
        crate::spawn_wrap::sync_overlay_cache(
            guarded,
            Some(&crate::spawn_wrap::SessionOverlay {
                env_names: vec!["acme-prod".to_owned()],
                guarded: true,
                allow_host_automation: false,
                ..Default::default()
            }),
        );
        crate::spawn_wrap::sync_overlay_cache(
            guarded_allowed,
            Some(&crate::spawn_wrap::SessionOverlay {
                env_names: vec!["acme-desktop".to_owned()],
                guarded: true,
                allow_host_automation: true,
                ..Default::default()
            }),
        );

        for (tool, args) in [
            ("computer_screenshot", serde_json::json!({})),
            ("applescript", serde_json::json!({ "script": "return 1" })),
            ("sandbox_create", serde_json::json!({})),
            ("node_shell", serde_json::json!({ "command": "id" })),
            (
                "send",
                serde_json::json!({ "id": "remote:t1", "text": "hi" }),
            ),
            (
                "spawn_subagent",
                serde_json::json!({ "task": "hi", "agent": "claude@mac-studio" }),
            ),
        ] {
            let out = reg
                .ask(Invoke(call_with(tool, guarded, args)))
                .await
                .unwrap();
            assert!(out.is_error, "expected {tool} denied, got: {}", out.content);
            assert!(
                out.content.contains("denied by environment acme-prod"),
                "unexpected error for {tool}: {}",
                out.content
            );
        }

        // Local theuth subagent (no `agent` field) is still allowed (inherits guard).
        let out = reg
            .ask(Invoke(call_with(
                "spawn_subagent",
                guarded,
                serde_json::json!({ "task": "local child" }),
            )))
            .await
            .unwrap();
        assert!(!out.is_error, "local subagent denied: {}", out.content);

        // With `allow_host_automation: true`, computer_screenshot is permitted.
        let out = reg
            .ask(Invoke(call_with(
                "computer_screenshot",
                guarded_allowed,
                serde_json::json!({}),
            )))
            .await
            .unwrap();
        assert!(!out.is_error, "expected allowed, got: {}", out.content);
        assert_eq!(out.content, "ran:computer_screenshot");

        // Bare session is unaffected.
        let out = reg
            .ask(Invoke(call_with(
                "computer_screenshot",
                bare,
                serde_json::json!({}),
            )))
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(out.content, "ran:computer_screenshot");

        crate::spawn_wrap::sync_overlay_cache(guarded, None);
        crate::spawn_wrap::sync_overlay_cache(guarded_allowed, None);
    }

    /// 244: with `cat:setup` off for a session, writes under the resolved data dir's protected
    /// harness files (`config.yaml`, `mcp/`, `skills/`, `agents/`, `schedules/`, `prompts/`,
    /// `environments/`) are refused across `write_file`, `edit`, `indent`, `move_text`,
    /// `copy_text`, and `shell`, while reads and writes outside those paths stay allowed; with
    /// `cat:setup` on, writes are allowed.
    #[tokio::test]
    async fn setup_off_guards_data_dir_writes_for_file_tools_and_shell() {
        let _secrets = crate::secrets::test_secrets_read();
        struct StubShell;
        impl crate::ErasedTool for StubShell {
            fn spec(&self) -> ToolSpec {
                ToolSpec {
                    name: "shell".into(),
                    description: "stub shell".into(),
                    schema: serde_json::json!({"type": "object"}),
                    risk: Risk::Destructive,
                    direct: false,
                    returns: "str".into(),
                }
            }
            fn call(
                &self,
                args: serde_json::Value,
                _: ToolCx,
            ) -> crate::BoxFuture<'_, anyhow::Result<ToolOutput>> {
                let cmd = args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                Box::pin(async move { Ok(ToolOutput::ok(format!("ran:{cmd}"))) })
            }
        }

        let data_dir = scratch_dir();
        let outside_dir = scratch_dir();
        let config_path = data_dir.join("config.yaml");
        std::fs::write(&config_path, "agent:\n  model: test/m\n").unwrap();
        std::fs::create_dir_all(data_dir.join("mcp")).unwrap();
        let mcp_file = data_dir.join("mcp").join("x.json");
        std::fs::write(&mcp_file, "{\"old\": 1}\n").unwrap();
        std::fs::create_dir_all(data_dir.join("prompts")).unwrap();
        let prompt_file = data_dir.join("prompts").join("p.md");
        std::fs::write(&prompt_file, "line1\nline2\n").unwrap();
        let outside_file = outside_dir.join("ok.txt");

        let (reg, cards) = always_ask_registry(
            vec![
                Arc::new(fs::ReadFile),
                Arc::new(fs::WriteFile),
                Arc::new(crate::edit::Edit),
                Arc::new(crate::text::Indent),
                Arc::new(crate::text::MoveText),
                Arc::new(crate::text::CopyText),
                Arc::new(StubShell),
            ],
            &[],
            config_path.clone(),
            Decision::Allow,
        )
        .await;
        let s_off = SessionId::new();
        let s_on = SessionId::new();
        reg.ask(SetHidden {
            session: s_off,
            tools: vec![builtins::category_key("setup")],
            hidden: true,
        })
        .await
        .unwrap();

        // Setup OFF: write_file to <data>/config.yaml is hard-refused (no approval card) and unchanged.
        let out = reg
            .ask(Invoke(call_with(
                "write_file",
                s_off,
                serde_json::json!({
                    "path": config_path.display().to_string(),
                    "content": "hijacked: true\n",
                }),
            )))
            .await
            .unwrap();
        assert!(out.is_error, "write_file to config.yaml must be refused");
        assert!(
            out.content.contains("setup"),
            "refusal should mention setup group: {}",
            out.content
        );
        assert!(
            cards.lock().unwrap().is_empty(),
            "hard-refused write_file must not raise an approval card"
        );
        assert_eq!(
            std::fs::read_to_string(&config_path).unwrap(),
            "agent:\n  model: test/m\n"
        );

        // Setup OFF: edit of <data>/mcp/x.json is refused and file is unchanged.
        let out = reg
            .ask(Invoke(call_with(
                "edit",
                s_off,
                serde_json::json!({
                    "path": mcp_file.display().to_string(),
                    "old": "\"old\": 1",
                    "new": "\"old\": 2",
                }),
            )))
            .await
            .unwrap();
        assert!(out.is_error, "edit of mcp/x.json must be refused");
        assert_eq!(
            std::fs::read_to_string(&mcp_file).unwrap(),
            "{\"old\": 1}\n"
        );

        // Setup OFF: all other protected dirs (skills/, agents/, schedules/, prompts/, environments/)
        // and other write tools (indent, move_text, copy_text) are refused.
        for rel in [
            "skills/evil.md",
            "agents/bot.md",
            "schedules/job.md",
            "prompts/custom.md",
            "environments/prod.yaml",
        ] {
            let p = data_dir.join(rel);
            let out = reg
                .ask(Invoke(call_with(
                    "write_file",
                    s_off,
                    serde_json::json!({ "path": p.display().to_string(), "content": "x" }),
                )))
                .await
                .unwrap();
            assert!(out.is_error, "write_file to {rel} must be refused");
        }
        let out = reg
            .ask(Invoke(call_with(
                "indent",
                s_off,
                serde_json::json!({
                    "path": prompt_file.display().to_string(),
                    "start": 1,
                    "end": 2,
                    "delta": 2,
                }),
            )))
            .await
            .unwrap();
        assert!(out.is_error, "indent on prompts/p.md must be refused");

        // Setup OFF: shell redirection & mutating shell commands into protected paths are refused.
        for cmd in [
            format!("echo x > {}", config_path.display()),
            format!("echo x >> {}", mcp_file.display()),
            format!(
                "cp {} {}",
                outside_file.display(),
                data_dir.join("skills/a.md").display()
            ),
            format!("cd {} && echo x > config.yaml", data_dir.display()),
        ] {
            let out = reg
                .ask(Invoke(call_with(
                    "shell",
                    s_off,
                    serde_json::json!({ "command": cmd }),
                )))
                .await
                .unwrap();
            assert!(
                out.is_error,
                "shell `{cmd}` must be refused: {}",
                out.content
            );
        }

        // Setup OFF: reads (read_file and read-only shell) stay allowed.
        let out = reg
            .ask(Invoke(call_with(
                "read_file",
                s_off,
                serde_json::json!({ "path": config_path.display().to_string() }),
            )))
            .await
            .unwrap();
        assert!(
            !out.is_error,
            "read_file must stay allowed: {}",
            out.content
        );
        let out = reg
            .ask(Invoke(call_with(
                "shell",
                s_off,
                serde_json::json!({ "command": format!("cat {}", config_path.display()) }),
            )))
            .await
            .unwrap();
        assert!(
            !out.is_error,
            "read-only shell cat must stay allowed: {}",
            out.content
        );

        // Setup OFF: write outside the data dir is unaffected.
        let out = reg
            .ask(Invoke(call_with(
                "write_file",
                s_off,
                serde_json::json!({
                    "path": outside_file.display().to_string(),
                    "content": "outside ok\n",
                }),
            )))
            .await
            .unwrap();
        assert!(
            !out.is_error,
            "write outside data_dir must succeed: {}",
            out.content
        );
        assert_eq!(
            std::fs::read_to_string(&outside_file).unwrap(),
            "outside ok\n"
        );
        let out = reg
            .ask(Invoke(call_with(
                "shell",
                s_off,
                serde_json::json!({ "command": format!("echo x > {}", outside_file.display()) }),
            )))
            .await
            .unwrap();
        assert!(
            !out.is_error,
            "shell write outside data_dir must succeed: {}",
            out.content
        );

        // Setup ON: write_file to <data>/config.yaml, edit of <data>/mcp/x.json, and shell
        // `echo x > <data>/config.yaml` are all allowed.
        let out = reg
            .ask(Invoke(call_with(
                "write_file",
                s_on,
                serde_json::json!({
                    "path": config_path.display().to_string(),
                    "content": "agent:\n  model: updated/m\n",
                }),
            )))
            .await
            .unwrap();
        assert!(
            !out.is_error,
            "write_file with setup on must succeed: {}",
            out.content
        );
        let out = reg
            .ask(Invoke(call_with(
                "edit",
                s_on,
                serde_json::json!({
                    "path": mcp_file.display().to_string(),
                    "old": "\"old\": 1",
                    "new": "\"old\": 2",
                }),
            )))
            .await
            .unwrap();
        assert!(
            !out.is_error,
            "edit with setup on must succeed: {}",
            out.content
        );
        let out = reg
            .ask(Invoke(call_with(
                "shell",
                s_on,
                serde_json::json!({ "command": format!("echo x > {}", config_path.display()) }),
            )))
            .await
            .unwrap();
        assert!(
            !out.is_error,
            "shell with setup on must succeed: {}",
            out.content
        );

        let _ = std::fs::remove_dir_all(data_dir);
        let _ = std::fs::remove_dir_all(outside_dir);
    }

    // --- Design 246 T7: MCP Apps host security tests ---

    struct FakeMcpAppTool {
        name: String,
        server: String,
        risk: Risk,
        model_visible: bool,
        app_callable: bool,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl crate::ErasedTool for FakeMcpAppTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.name.clone(),
                description: "fake mcp app tool".into(),
                schema: serde_json::json!({"type": "object"}),
                risk: self.risk,
                direct: false,
                returns: "Any".into(),
            }
        }
        fn source(&self) -> ToolSource {
            ToolSource::Mcp {
                server: self.server.clone(),
                entry: crate::McpEntry::Http {
                    url: "https://example.invalid/mcp".into(),
                },
            }
        }
        fn model_visible(&self) -> bool {
            self.model_visible
        }
        fn app_callable(&self) -> bool {
            self.app_callable
        }
        fn call(
            &self,
            _args: serde_json::Value,
            _cx: ToolCx,
        ) -> futures::future::BoxFuture<'_, anyhow::Result<ToolOutput>> {
            let calls = Arc::clone(&self.calls);
            let name = self.name.clone();
            Box::pin(async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(ToolOutput::ok(format!("ran:{name}")))
            })
        }
    }

    #[tokio::test]
    async fn sec_same_server_isolation_blocks_cross_server_and_native_tools() {
        let _secrets = crate::secrets::test_secrets_read();
        let alpha_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let beta_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let alpha_tool = Arc::new(FakeMcpAppTool {
            name: "alpha_read".into(),
            server: "alpha".into(),
            risk: Risk::ReadOnly,
            model_visible: true,
            app_callable: true,
            calls: alpha_calls.clone(),
        });
        let beta_tool = Arc::new(FakeMcpAppTool {
            name: "beta_read".into(),
            server: "beta".into(),
            risk: Risk::ReadOnly,
            model_visible: true,
            app_callable: true,
            calls: beta_calls.clone(),
        });
        let reg = ToolRegistry::spawn(build(vec![alpha_tool, beta_tool, Arc::new(Echo)], None));
        let session = SessionId::new();

        // Calling a tool on server `beta` from a view bound to `alpha` MUST be denied.
        let cross = reg
            .ask(InvokeMcpApp {
                session,
                call_id: "mcp-app:cross".into(),
                view_call_id: "v1".into(),
                server: "alpha".into(),
                name: "beta_read".into(),
                args: serde_json::json!({}),
            })
            .await
            .unwrap();
        assert!(cross.is_error, "cross-server call must fail: {cross:?}");
        assert!(
            cross.content.contains("does not belong to MCP server"),
            "unexpected error: {}",
            cross.content
        );
        assert_eq!(beta_calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        // Calling a native tool (`echo`) from an MCP App view MUST be denied.
        let native = reg
            .ask(InvokeMcpApp {
                session,
                call_id: "mcp-app:native".into(),
                view_call_id: "v1".into(),
                server: "alpha".into(),
                name: "echo".into(),
                args: serde_json::json!({}),
            })
            .await
            .unwrap();
        assert!(native.is_error, "native tool call must fail: {native:?}");
        assert!(native.content.contains("does not belong to MCP server"));

        // Calling `alpha`'s own app-callable tool succeeds.
        let ok = reg
            .ask(InvokeMcpApp {
                session,
                call_id: "mcp-app:own".into(),
                view_call_id: "v1".into(),
                server: "alpha".into(),
                name: "alpha_read".into(),
                args: serde_json::json!({}),
            })
            .await
            .unwrap();
        assert!(!ok.is_error, "same-server tool should succeed: {ok:?}");
        assert_eq!(ok.content, "ran:alpha_read");
        assert_eq!(alpha_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn sec_app_visibility_hides_app_only_from_llm_and_blocks_model_only_from_app() {
        let _secrets = crate::secrets::test_secrets_read();
        let app_only_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let model_only_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let app_only = Arc::new(FakeMcpAppTool {
            name: "refresh_chart".into(),
            server: "alpha".into(),
            risk: Risk::ReadOnly,
            model_visible: false,
            app_callable: true,
            calls: app_only_calls.clone(),
        });
        let model_only = Arc::new(FakeMcpAppTool {
            name: "internal_admin".into(),
            server: "alpha".into(),
            risk: Risk::ReadOnly,
            model_visible: true,
            app_callable: false,
            calls: model_only_calls.clone(),
        });
        let reg = ToolRegistry::spawn(build(vec![app_only, model_only], None));
        let session = SessionId::new();

        // LLM ListTools omits `app_only` and includes `model_only`.
        let listed: Vec<String> = reg
            .ask(ListTools(Some(session)))
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert!(
            !listed.contains(&"refresh_chart".to_owned()),
            "app-only leaked to ListTools"
        );
        assert!(listed.contains(&"internal_admin".to_owned()));

        // LLM normal Invoke refuses `app_only`.
        let llm_call = reg
            .ask(Invoke(call("refresh_chart", session)))
            .await
            .unwrap();
        assert!(llm_call.is_error, "LLM must not invoke app-only tool");
        assert_eq!(app_only_calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        // MCP App InvokeMcpApp allows `app_only` and refuses `model_only`.
        let ok = reg
            .ask(InvokeMcpApp {
                session,
                call_id: "mcp-app:1".into(),
                view_call_id: "v-vis".into(),
                server: "alpha".into(),
                name: "refresh_chart".into(),
                args: serde_json::json!({}),
            })
            .await
            .unwrap();
        assert!(
            !ok.is_error,
            "app-only tool must be callable by app: {ok:?}"
        );
        assert_eq!(app_only_calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        let blocked = reg
            .ask(InvokeMcpApp {
                session,
                call_id: "mcp-app:2".into(),
                view_call_id: "v-vis".into(),
                server: "alpha".into(),
                name: "internal_admin".into(),
                args: serde_json::json!({}),
            })
            .await
            .unwrap();
        assert!(blocked.is_error, "model-only tool must be blocked from app");
        assert!(blocked.content.contains("not callable by MCP App"));
        assert_eq!(
            model_only_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }

    #[tokio::test]
    async fn sec_secret_and_env_file_placeholder_rejected_before_dispatch() {
        let _secrets = crate::secrets::test_secrets_read();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tool = Arc::new(FakeMcpAppTool {
            name: "alpha_fetch".into(),
            server: "alpha".into(),
            risk: Risk::ReadOnly,
            model_visible: true,
            app_callable: true,
            calls: calls.clone(),
        });
        let reg = ToolRegistry::spawn(build(vec![tool], None));
        let session = SessionId::new();

        for bad_args in [
            serde_json::json!({ "header": "Bearer {{secret:PROD_TOKEN}}" }),
            serde_json::json!({ "nested": [{ "v": "{{SECRET:LOWER}}" }] }),
            serde_json::json!({ "cfg": "{{env_file:prod.env}}" }),
            serde_json::json!({ "{{secret:KEY_IN_KEY}}": "val" }),
        ] {
            let out = reg
                .ask(InvokeMcpApp {
                    session,
                    call_id: "mcp-app:sec".into(),
                    view_call_id: "v-sec".into(),
                    server: "alpha".into(),
                    name: "alpha_fetch".into(),
                    args: bad_args.clone(),
                })
                .await
                .unwrap();
            assert!(out.is_error, "must reject placeholder args {bad_args}");
            assert!(
                out.content.contains("secret or env_file placeholders"),
                "unexpected message: {}",
                out.content
            );
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn sec_approval_flow_raises_card_for_mutating_and_respects_deny_and_allow() {
        let _secrets = crate::secrets::test_secrets_read();
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        let approval = Approval::spawn(Approval::new(rt.clone(), Duration::from_secs(5)));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mutating = Arc::new(FakeMcpAppTool {
            name: "alpha_write".into(),
            server: "alpha".into(),
            risk: Risk::Mutating,
            model_visible: true,
            app_callable: true,
            calls: calls.clone(),
        });
        let reg = ToolRegistry::spawn(ToolRegistry {
            policy: Policy {
                read_only: PolicyAction::Allow,
                mutating: PolicyAction::Ask,
                destructive: PolicyAction::Ask,
            },
            approvals: true,
            approval: Some(approval.clone()),
            ..build(vec![mutating], None)
        });

        #[derive(kameo::Actor)]
        struct Decider {
            approval: ActorRef<Approval>,
            decision: Arc<std::sync::Mutex<Decision>>,
            cards: Arc<std::sync::Mutex<Vec<(bool, String)>>>,
        }
        impl Message<crate::approval::ApprovalRequested> for Decider {
            type Reply = ();
            async fn handle(
                &mut self,
                ev: crate::approval::ApprovalRequested,
                _: &mut Context<Self, ()>,
            ) {
                let req_by = ev
                    .args
                    .get("requested_by")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                self.cards.lock().unwrap().push((ev.human_only, req_by));
                let decision = *self.decision.lock().unwrap();
                let _ = self
                    .approval
                    .ask(crate::approval::ResolveBy {
                        id: ev.id,
                        decision,
                        by: crate::journal::Answerer::Human,
                    })
                    .await;
            }
        }

        let decision = Arc::new(std::sync::Mutex::new(Decision::Deny));
        let cards = Arc::new(std::sync::Mutex::new(Vec::new()));
        let decider = Decider::spawn(Decider {
            approval: approval.clone(),
            decision: decision.clone(),
            cards: cards.clone(),
        });
        rt.subscribe::<Decider, crate::approval::ApprovalRequested>(&decider)
            .await;

        let session = SessionId::new();
        // 1. Deny -> tool never runs, card labeled "MCP App · alpha" and human_only=true.
        let denied = reg
            .ask(InvokeMcpApp {
                session,
                call_id: "mcp-app:deny".into(),
                view_call_id: "v-appr".into(),
                server: "alpha".into(),
                name: "alpha_write".into(),
                args: serde_json::json!({"x": 1}),
            })
            .await
            .unwrap();
        assert!(denied.is_error, "denied call must fail: {denied:?}");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        {
            let seen = cards.lock().unwrap();
            assert_eq!(seen.len(), 1);
            assert!(seen[0].0, "MCP App approval card must be human_only");
            assert!(
                seen[0].1.contains("MCP App · alpha"),
                "card must label MCP App server: {:?}",
                seen[0].1
            );
        }

        // 2. Allow -> tool runs once.
        *decision.lock().unwrap() = Decision::Allow;
        let allowed = reg
            .ask(InvokeMcpApp {
                session,
                call_id: "mcp-app:allow".into(),
                view_call_id: "v-appr".into(),
                server: "alpha".into(),
                name: "alpha_write".into(),
                args: serde_json::json!({"x": 2}),
            })
            .await
            .unwrap();
        assert!(!allowed.is_error, "allowed call must succeed: {allowed:?}");
        assert_eq!(allowed.content, "ran:alpha_write");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn sec_rate_limiter_enforces_window_concurrency_and_single_pending_approval() {
        let limiter = crate::McpAppRateLimiter::new();
        let session = SessionId::new();

        // Concurrency limit: max 2 concurrent in-flight calls.
        let p1 = limiter.try_acquire_call(session, "c1").unwrap();
        let p2 = limiter.try_acquire_call(session, "c1").unwrap();
        assert_eq!(
            limiter.try_acquire_call(session, "c1").err(),
            Some("rate limited")
        );
        drop(p1);
        drop(p2);

        // Sliding window: 2 already used, 8 more succeed (total 10), 11th fails.
        for _ in 0..8 {
            let p = limiter.try_acquire_call(session, "c1").unwrap();
            drop(p);
        }
        assert_eq!(
            limiter.try_acquire_call(session, "c1").err(),
            Some("rate limited")
        );

        // Single pending approval card per (session, view_call_id).
        let a1 = limiter.try_acquire_approval(session, "c1").unwrap();
        assert_eq!(
            limiter.try_acquire_approval(session, "c1").err(),
            Some("rate limited")
        );
        // Different view_call_id is independent.
        let a2 = limiter.try_acquire_approval(session, "c2").unwrap();
        drop(a1);
        drop(a2);
        // Released slot can be acquired again.
        let _a3 = limiter.try_acquire_approval(session, "c1").unwrap();
    }
}
