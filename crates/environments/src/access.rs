//! Access discovery, request computation, parent-chain widening, resolution, and Attention inbox
//! integration (design doc 232 §24).
//!
//! Security invariant: this module NEVER reads, logs, or returns secret values — only metadata
//! (vault names/notes, external secret refs/locations/keys, Machine inventory metadata, MCP server
//! names/tool counts, and environment summaries).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};
use std::time::Duration;

use chrono::Utc;
use kameo::actor::ActorRef;
use roster::attention::{AttentionItem, AttentionKind, RegisterSource, Source};
use runtime::{Runtime, SessionId};

use crate::config_files::{
    aws_file_has_profile, extract_aws_profile_stanza, extract_ini_sections,
    extract_kube_context_snippet, extract_kube_names, is_aws_file, is_kube_file,
    kube_file_has_context, merge_ini_files, merge_kubeconfigs_additive,
};
use crate::model::{
    AccessRequest, AccessRequestDecision, AccessRequestItem, AccessRequestItemInput,
    AccessRequestScope, AccessRequestStatus, AccessSearchResult, EnvStatus, Environment,
    EnvironmentChangeKind, EnvironmentsEvent, Fence, InventoryItem, MACHINE_ENV_NAME,
    MachineInventory, PathAccess, Primitive, PrimitiveCounts,
};
use crate::plugin::EnvironmentsService;
use crate::store::{EnvStore, StoreError, scan_secret_placeholders};
use crate::wildcard::{validate_host_rule, validate_path_glob};

/// Prefix of Attention inbox item IDs emitted for pending environment access requests (§24.2).
pub const ACCESS_REQUEST_ATTENTION_PREFIX: &str = "env_access:";

/// Timeout for each external secret manager `list()` call during discovery (failures are skipped quietly).
const EXTERNAL_LIST_TIMEOUT: Duration = Duration::from_secs(5);

/// Timeout for querying configured MCP servers during discovery.
const MCP_LIST_TIMEOUT: Duration = Duration::from_secs(2);

/// Metadata-only view of one local vault secret (NEVER carries a secret value).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultSecretMeta {
    /// Vault secret name.
    pub name: String,
    /// Optional user note.
    pub note: String,
    /// RFC3339 last-updated timestamp.
    pub updated: String,
}

/// Metadata-only view of one external secret manager entry (NEVER carries a secret value).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalSecretMeta {
    /// Origin label (`aws/<conn>` or `bw/<conn>`).
    pub source: String,
    /// Placeholder body (`aws/<conn>/<name>` or `bw/<conn>/<id>`).
    pub secret_ref: String,
    /// Display name in the external manager.
    pub display_name: String,
    /// Backend-specific entry kind (`string`, `json`, `login`, …).
    pub kind: String,
    /// Non-secret place (region/KMS alias or org/collection/folder).
    pub location: String,
    /// Non-secret field/key names.
    pub keys: Vec<String>,
}

/// Metadata-only view of one configured MCP server (NEVER carries env/header secret values).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerMeta {
    /// Configured MCP server name.
    pub name: String,
    /// Whether the server is currently connected.
    pub connected: bool,
    /// Number of tools exposed when connected.
    pub tool_count: usize,
}

/// Collected metadata-only sources consumed by [`search_access_with_sources`].
#[derive(Clone, Debug, Default)]
pub struct AccessSearchSources {
    /// Vault secret metadata (`vault.list()`).
    pub vault_secrets: Vec<VaultSecretMeta>,
    /// External secret manager metadata (`ExternalBackend::list()`).
    pub external_secrets: Vec<ExternalSecretMeta>,
    /// Machine workstation inventory (`machine.<engine>.inventory.yaml`).
    pub inventory: Option<MachineInventory>,
    /// Configured MCP servers (`tools::mcp::ListServers`).
    pub mcp_servers: Vec<McpServerMeta>,
    /// All environment definitions on disk.
    pub environments: Vec<Environment>,
}

/// Gather metadata-only discovery sources from vault, connected external managers, Machine
/// inventory, configured MCP servers, and environments on disk (§24.1).
///
/// External manager listing failures (locked, expired, offline, timeout) are skipped quietly.
pub async fn collect_search_sources(
    service: &EnvironmentsService,
    session: SessionId,
    query: Option<&str>,
) -> AccessSearchSources {
    let mut sources = AccessSearchSources::default();

    // 1. Vault secret names/notes (never values).
    if let Some(vault) = service.vault_handle() {
        sources.vault_secrets = vault
            .list()
            .into_iter()
            .map(|info| VaultSecretMeta {
                name: info.name,
                note: info.note,
                updated: info.updated,
            })
            .collect();
    }

    // 2. External secret manager listings (names/places only; skip quietly on failure).
    if let Ok(Some(secrets_actor)) =
        ActorRef::<secrets::SecretsActor>::lookup(secrets::SECRETS_ACTOR)
        && let Ok(externals) = secrets_actor.ask(secrets::connections::GetExternals).await
    {
        for backend in externals.all() {
            let source_label = format!("{}/{}", backend.backend(), backend.conn());
            let q = secrets::external::ListQuery {
                query: query
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                cursor: None,
                deleted: false,
            };
            match tokio::time::timeout(EXTERNAL_LIST_TIMEOUT, backend.list(q)).await {
                Ok(Ok(page)) => {
                    for entry in page.entries {
                        sources.external_secrets.push(ExternalSecretMeta {
                            source: source_label.clone(),
                            secret_ref: entry.r#ref,
                            display_name: entry.name,
                            kind: entry.kind,
                            location: entry.location,
                            keys: entry.keys,
                        });
                    }
                }
                Ok(Err(e)) => {
                    tracing::debug!(
                        source = %source_label,
                        error = %e,
                        "environments: skipping external secret listing on failure"
                    );
                }
                Err(_) => {
                    tracing::debug!(
                        source = %source_label,
                        "environments: skipping external secret listing on timeout"
                    );
                }
            }
        }
    }

    // 3. Machine inventory (metadata only) and 5. All stored environments — offloaded to blocking pool.
    let store_for_fs = service.store().clone();
    let engine_id = service.engine_id();
    let (inventory, environments) = tokio::task::spawn_blocking(move || {
        let inv = store_for_fs.get_machine_inventory(&engine_id).ok();
        let envs = store_for_fs.list().unwrap_or_default();
        (inv, envs)
    })
    .await
    .unwrap_or_default();
    sources.inventory = inventory;
    sources.environments = environments;

    // 4. Configured MCP servers (metadata only).
    if let Ok(Some(mcp_actor)) = ActorRef::<tools::mcp::Mcp>::lookup(tools::MCP_ACTOR)
        && let Ok(Ok(servers)) = tokio::time::timeout(
            MCP_LIST_TIMEOUT,
            mcp_actor.ask(tools::mcp::ListServers {
                session: Some(session),
            }),
        )
        .await
    {
        sources.mcp_servers = servers
            .into_iter()
            .map(|s| McpServerMeta {
                name: s.name,
                connected: s.connected,
                tool_count: s.tools.len(),
            })
            .collect();
    }

    sources
}

/// Pure, metadata-only search across all §24.1 sources.
///
/// - Computes `where` across the active environment(s)' parent chain + other approved environments.
/// - Sets `in_session` using active environments plus any ephemeral session grants.
/// - Honours `policy.discoverable` (if any active env sets `discoverable: false`, returns ONLY
///   items already in the session).
#[must_use]
pub fn search_access_with_sources(
    sources: &AccessSearchSources,
    active_env_names: &[String],
    ephemeral_grants: &[Primitive],
    query: Option<&str>,
    kinds: Option<&[String]>,
) -> Vec<AccessSearchResult> {
    let env_by_name: BTreeMap<&str, &Environment> = sources
        .environments
        .iter()
        .map(|e| (e.name.as_str(), e))
        .collect();

    let active_envs: Vec<&Environment> = active_env_names
        .iter()
        .filter_map(|n| env_by_name.get(n.as_str()).copied())
        .collect();

    let is_bare = active_envs.is_empty();
    // Strictest wins: if any active env disables discoverable, hide items outside the session.
    let discoverable = is_bare || active_envs.iter().all(|e| e.policy.discoverable);

    // Ordered parent-chain env names (closest to session first, excluding `machine`).
    let mut chain_order: Vec<String> = Vec::new();
    let mut chain_seen: BTreeSet<String> = BTreeSet::new();
    for env in &active_envs {
        let mut cursor = Some(*env);
        let mut guard_seen = BTreeSet::new();
        while let Some(cur) = cursor {
            if !guard_seen.insert(cur.name.as_str()) {
                break;
            }
            if chain_seen.insert(cur.name.clone()) {
                chain_order.push(cur.name.clone());
            }
            let parent = cur.effective_parent();
            if parent.is_empty() || parent == MACHINE_ENV_NAME {
                break;
            }
            cursor = env_by_name.get(parent).copied();
        }
    }

    let approved_envs: Vec<&Environment> = sources
        .environments
        .iter()
        .filter(|e| e.status == EnvStatus::Approved)
        .collect();

    let inventory_items: &[InventoryItem] = sources
        .inventory
        .as_ref()
        .map(|i| i.items.as_slice())
        .unwrap_or(&[]);

    // Helper: build `where` + `in_session` for a machine-backed item `(kind, name)`.
    let compute_placement = |kind: &str, name: &str, inv_item: Option<&InventoryItem>| {
        let in_active = active_envs
            .iter()
            .any(|e| env_contains_item(e, kind, name, inv_item));
        let in_ephemeral = primitives_contain_item(ephemeral_grants, kind, name, inv_item);
        let in_session = is_bare || in_active || in_ephemeral;

        let mut where_in = Vec::new();
        let mut seen_where = BTreeSet::new();
        // Active env(s) and their parent chain first.
        for cname in &chain_order {
            if let Some(env) = env_by_name.get(cname.as_str())
                && env_contains_item(env, kind, name, inv_item)
                && seen_where.insert(env.name.clone())
            {
                where_in.push(env.name.clone());
            }
        }
        // Any other approved environments containing this item.
        for env in &approved_envs {
            if env_contains_item(env, kind, name, inv_item) && seen_where.insert(env.name.clone()) {
                where_in.push(env.name.clone());
            }
        }
        // Machine root always holds vault, external, inventory, and configured MCP items.
        if seen_where.insert(MACHINE_ENV_NAME.to_owned()) {
            where_in.push(MACHINE_ENV_NAME.to_owned());
        }
        (where_in, in_session)
    };

    let mut results: Vec<AccessSearchResult> = Vec::new();
    let mut dedupe_keys: BTreeSet<(String, String)> = BTreeSet::new();

    // 1. Vault secrets
    for sec in &sources.vault_secrets {
        let key = ("vault_secret".to_owned(), sec.name.clone());
        if !dedupe_keys.insert(key) {
            continue;
        }
        let detail = if !sec.note.trim().is_empty() {
            if sec.updated.trim().is_empty() {
                sec.note.trim().to_owned()
            } else {
                format!("{} (updated {})", sec.note.trim(), sec.updated.trim())
            }
        } else if !sec.updated.trim().is_empty() {
            format!("vault secret (updated {})", sec.updated.trim())
        } else {
            "vault secret".to_owned()
        };
        let (where_in, in_session) = compute_placement("vault_secret", &sec.name, None);
        results.push(AccessSearchResult {
            kind: "vault_secret".to_owned(),
            name: sec.name.clone(),
            detail,
            source: "vault".to_owned(),
            where_in,
            in_session,
        });
    }

    // 2. External secrets
    for ext in &sources.external_secrets {
        let key = ("external_secret".to_owned(), ext.secret_ref.clone());
        if !dedupe_keys.insert(key) {
            continue;
        }
        let mut parts = Vec::new();
        if !ext.display_name.trim().is_empty() && ext.display_name != ext.secret_ref {
            parts.push(ext.display_name.trim().to_owned());
        }
        if !ext.kind.trim().is_empty() {
            parts.push(ext.kind.trim().to_owned());
        }
        if !ext.location.trim().is_empty() {
            parts.push(ext.location.trim().to_owned());
        }
        if !ext.keys.is_empty() {
            parts.push(format!("keys: {}", ext.keys.join(", ")));
        }
        let detail = if parts.is_empty() {
            ext.source.clone()
        } else {
            parts.join(" · ")
        };
        let (where_in, in_session) = compute_placement("external_secret", &ext.secret_ref, None);
        results.push(AccessSearchResult {
            kind: "external_secret".to_owned(),
            name: ext.secret_ref.clone(),
            detail,
            source: ext.source.clone(),
            where_in,
            in_session,
        });
    }

    // 3. Configured MCP servers
    for srv in &sources.mcp_servers {
        let key = ("mcp_server".to_owned(), srv.name.clone());
        if !dedupe_keys.insert(key) {
            continue;
        }
        let detail = if srv.connected {
            format!("connected · {} tools", srv.tool_count)
        } else {
            "configured MCP server".to_owned()
        };
        let (where_in, in_session) = compute_placement("mcp_server", &srv.name, None);
        results.push(AccessSearchResult {
            kind: "mcp_server".to_owned(),
            name: srv.name.clone(),
            detail,
            source: "mcp".to_owned(),
            where_in,
            in_session,
        });
    }

    // 4. Machine inventory items
    for item in inventory_items {
        let kind = item.kind.trim();
        let name = item.name.trim();
        if kind.is_empty() || name.is_empty() {
            continue;
        }
        let key = (kind.to_owned(), name.to_owned());
        if !dedupe_keys.insert(key) {
            continue;
        }
        let detail = if !item.detail.trim().is_empty() {
            item.detail.trim().to_owned()
        } else if !item.paths.is_empty() {
            item.paths.join(", ")
        } else {
            kind.to_owned()
        };
        let (where_in, in_session) = compute_placement(kind, name, Some(item));
        results.push(AccessSearchResult {
            kind: kind.to_owned(),
            name: name.to_owned(),
            detail,
            source: "inventory".to_owned(),
            where_in,
            in_session,
        });
    }

    // 5. Other approved environments (+ host/path rules declared in approved environments)
    for env in &approved_envs {
        let counts = PrimitiveCounts::from_primitives(&env.primitives);
        let in_session = active_env_names.iter().any(|n| n == &env.name);
        let key = ("environment".to_owned(), env.name.clone());
        if dedupe_keys.insert(key) {
            let detail = format!(
                "{} · {} (fence {}, rules {})",
                env.title,
                summarize_counts(&counts),
                env.policy.fence.as_str(),
                env.policy.rules.as_str()
            );
            let parent = env.effective_parent();
            let where_in = if parent.is_empty() {
                vec![MACHINE_ENV_NAME.to_owned()]
            } else {
                vec![parent.to_owned()]
            };
            results.push(AccessSearchResult {
                kind: "environment".to_owned(),
                name: env.name.clone(),
                detail,
                source: "environment".to_owned(),
                where_in,
                in_session,
            });
        }

        // Surface explicit host and path primitives from approved environments so agents can
        // discover existing network/path grants across parent/sibling environments.
        for prim in &env.primitives {
            match prim {
                Primitive::Host { rule } => {
                    let trimmed = rule.trim();
                    if trimmed.is_empty() || trimmed.starts_with('!') {
                        continue;
                    }
                    let key = ("host".to_owned(), trimmed.to_owned());
                    if !dedupe_keys.insert(key) {
                        continue;
                    }
                    let (where_in, item_in_session) = compute_placement("host", trimmed, None);
                    results.push(AccessSearchResult {
                        kind: "host".to_owned(),
                        name: trimmed.to_owned(),
                        detail: format!("host rule (from {})", env.name),
                        source: "environment".to_owned(),
                        where_in,
                        in_session: item_in_session,
                    });
                }
                Primitive::Path { glob, access } => {
                    let trimmed = glob.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let key = ("path".to_owned(), trimmed.to_owned());
                    if !dedupe_keys.insert(key) {
                        continue;
                    }
                    let access_label = match access {
                        PathAccess::Read => "read",
                        PathAccess::Readwrite => "readwrite",
                    };
                    let (where_in, item_in_session) = compute_placement("path", trimmed, None);
                    results.push(AccessSearchResult {
                        kind: "path".to_owned(),
                        name: trimmed.to_owned(),
                        detail: format!("path {access_label} (from {})", env.name),
                        source: "environment".to_owned(),
                        where_in,
                        in_session: item_in_session,
                    });
                }
                _ => {}
            }
        }
    }

    // Apply `policy.discoverable` gate (§24.1).
    if !discoverable {
        results.retain(|r| r.in_session);
    }

    // Apply `kinds` filter.
    if let Some(kind_filter) = kinds
        && !kind_filter.is_empty()
    {
        let allowed: BTreeSet<String> = kind_filter
            .iter()
            .map(|k| k.trim().to_ascii_lowercase())
            .filter(|k| !k.is_empty())
            .collect();
        if !allowed.is_empty() {
            results.retain(|r| allowed.contains(&r.kind.to_ascii_lowercase()));
        }
    }

    // Apply `query` substring filter (whitespace-separated tokens, all must match).
    if let Some(q) = query {
        let tokens: Vec<String> = q
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        if !tokens.is_empty() {
            results.retain(|r| {
                let hay = format!(
                    "{} {} {} {} {}",
                    r.kind,
                    r.name,
                    r.detail,
                    r.source,
                    r.where_in.join(" ")
                )
                .to_ascii_lowercase();
                tokens.iter().all(|tok| hay.contains(tok))
            });
        }
    }

    results.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
    results
}

/// Summarize primitive counts into a short human-readable string (metadata only).
fn summarize_counts(c: &PrimitiveCounts) -> String {
    let mut parts = Vec::new();
    if c.var > 0 {
        parts.push(format!("{} var", c.var));
    }
    if c.secret > 0 {
        parts.push(format!("{} secret", c.secret));
    }
    if c.file > 0 {
        parts.push(format!("{} file", c.file));
    }
    if c.path > 0 {
        parts.push(format!("{} path", c.path));
    }
    if c.host > 0 {
        parts.push(format!("{} host", c.host));
    }
    if c.mcp > 0 {
        parts.push(format!("{} mcp", c.mcp));
    }
    if c.login > 0 {
        parts.push(format!("{} login", c.login));
    }
    if c.socket > 0 {
        parts.push(format!("{} socket", c.socket));
    }
    if c.keychain > 0 {
        parts.push(format!("{} keychain", c.keychain));
    }
    if parts.is_empty() {
        "empty".to_owned()
    } else {
        parts.join(", ")
    }
}

/// Check if `env` already contains the discovered `(kind, name)` item.
pub(crate) fn env_contains_item(
    env: &Environment,
    kind: &str,
    name: &str,
    inv_item: Option<&InventoryItem>,
) -> bool {
    if kind == "environment" {
        return env.name == name;
    }
    primitives_contain_item(&env.primitives, kind, name, inv_item)
}

/// Check if a list of [`Primitive`]s already provides `(kind, name)`.
pub(crate) fn primitives_contain_item(
    primitives: &[Primitive],
    kind: &str,
    name: &str,
    inv_item: Option<&InventoryItem>,
) -> bool {
    match kind {
        "vault_secret" | "external_secret" => {
            let ref_body = strip_secret_wrapper(name);
            primitives.iter().any(|p| primitive_references_secret(p, ref_body))
        }
        "mcp_server" => primitives
            .iter()
            .any(|p| matches!(p, Primitive::Mcp { server, .. } if server == name)),
        "host" => primitives
            .iter()
            .any(|p| matches!(p, Primitive::Host { rule } if rule.trim() == name.trim())),
        "path" => {
            let norm = access_rules::normalize_path_with_home(name, None)
                .unwrap_or_else(|_| name.to_owned());
            primitives.iter().any(|p| match p {
                Primitive::Path { glob, .. } => {
                    let gnorm = access_rules::normalize_path_with_home(glob, None)
                        .unwrap_or_else(|_| glob.clone());
                    gnorm == norm
                }
                _ => false,
            })
        }
        "aws_profile" => primitives.iter().any(|p| match p {
            Primitive::File {
                filename,
                content,
                env,
                ..
            } if is_aws_file(filename, env.as_deref()) => {
                aws_file_has_profile(content, name)
            }
            _ => false,
        }),
        "kube_context" => primitives.iter().any(|p| match p {
            Primitive::File {
                filename,
                content,
                env,
                ..
            } if is_kube_file(filename, env.as_deref()) => {
                kube_file_has_context(content, name)
            }
            _ => false,
        }),
        "env_secret" => primitives.iter().any(|p| match p {
            Primitive::Secret { key, secret_ref } => {
                key == name || strip_secret_wrapper(secret_ref) == name
            }
            Primitive::Var { key, .. } => key == name,
            _ => false,
        }),
        _ => {
            // Inventory-backed items (ssh_key, gcloud_config, azure, docker_auth, git_host, other):
            // check if all declared inventory paths are covered by Path grants (or SSH socket).
            if let Some(item) = inv_item
                && !item.paths.is_empty()
            {
                let grants: Vec<access_rules::PathGrant> = primitives
                    .iter()
                    .filter_map(|p| match p {
                        Primitive::Path { glob, access } => Some(access_rules::PathGrant {
                            glob: glob.clone(),
                            write: *access == PathAccess::Readwrite,
                        }),
                        _ => None,
                    })
                    .collect();
                if !grants.is_empty() {
                    return item.paths.iter().all(|path| {
                        let norm = access_rules::normalize_path_with_home(path, None)
                            .unwrap_or_else(|_| path.clone());
                        access_rules::check_path_with_home(
                            &grants,
                            std::path::Path::new(&norm),
                            false,
                            None,
                            false,
                        )
                        .allow
                    });
                }
            }
            false
        }
    }
}

fn strip_secret_wrapper(s: &str) -> &str {
    let trimmed = s.trim();
    trimmed
        .strip_prefix("{{secret:")
        .and_then(|r| r.strip_suffix("}}"))
        .unwrap_or(trimmed)
}

fn secret_placeholder_matches(placeholder: &str, ref_body: &str) -> bool {
    let inner = strip_secret_wrapper(placeholder);
    if inner == ref_body {
        return true;
    }
    // Strip optional `:-N` version suffix or `#field` selector when matching base ref.
    let base_inner = inner
        .split(":-")
        .next()
        .unwrap_or(inner)
        .split('#')
        .next()
        .unwrap_or(inner);
    let base_ref = ref_body
        .split(":-")
        .next()
        .unwrap_or(ref_body)
        .split('#')
        .next()
        .unwrap_or(ref_body);
    base_inner == base_ref
}

fn primitive_references_secret(p: &Primitive, ref_body: &str) -> bool {
    match p {
        Primitive::Secret { secret_ref, .. } => secret_placeholder_matches(secret_ref, ref_body),
        Primitive::File { content, .. } => scan_secret_placeholders(content)
            .ok()
            .is_some_and(|refs| refs.iter().any(|r| secret_placeholder_matches(r, ref_body))),
        Primitive::Mcp { env, .. } => env.values().any(|v| {
            scan_secret_placeholders(v)
                .ok()
                .is_some_and(|refs| refs.iter().any(|r| secret_placeholder_matches(r, ref_body)))
        }),
        _ => false,
    }
}

/// Derive a valid POSIX env-var key from a secret name or external secret ref.
#[must_use]
pub fn derive_secret_env_key(name: &str) -> String {
    let body = strip_secret_wrapper(name);
    // For external refs like `aws/prod/app/dd-api-key` or `bw/ops/uuid#api_key`, prefer the tail.
    let candidate = if let Some((_, field)) = body.rsplit_once('#') {
        field
    } else if let Some((_, tail)) = body.rsplit_once('/') {
        tail
    } else {
        body
    };
    let mut key = String::with_capacity(candidate.len());
    for ch in candidate.chars() {
        if ch.is_ascii_alphanumeric() {
            key.push(ch.to_ascii_uppercase());
        } else if !key.ends_with('_') {
            key.push('_');
        }
    }
    let key = key.trim_matches('_').to_owned();
    if key.is_empty() {
        "SECRET_VALUE".to_owned()
    } else if key.as_bytes()[0].is_ascii_digit() {
        format!("SECRET_{key}")
    } else {
        key
    }
}

/// Canonical dedupe key for an access request's requested items.
#[must_use]
pub fn canonical_items_key(items: &[AccessRequestItem]) -> Vec<(String, String)> {
    let mut keys: Vec<(String, String)> = items
        .iter()
        .map(|i| (i.kind.trim().to_ascii_lowercase(), i.name.trim().to_owned()))
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// Walk the parent chain from `target_env` up to (but excluding) `"machine"`, returning the
/// environments in **parent-first (top-down)** order `[topmost_ancestor, ..., target_env]`.
pub fn parent_chain_top_down(
    store: &EnvStore,
    target_env: &str,
) -> Result<Vec<Environment>, StoreError> {
    if target_env == MACHINE_ENV_NAME {
        return Err(StoreError::Invalid(
            "cannot request access additions on the implicit `machine` root environment".to_owned(),
        ));
    }
    let mut chain = Vec::new();
    let mut seen = BTreeSet::new();
    let mut cursor = target_env.to_owned();
    while !cursor.is_empty() && cursor != MACHINE_ENV_NAME {
        if !seen.insert(cursor.clone()) {
            return Err(StoreError::Invalid(format!(
                "parent cycle detected involving `{cursor}`"
            )));
        }
        let env = store.get(&cursor)?;
        if env.status == EnvStatus::Archived {
            return Err(StoreError::Invalid(format!(
                "environment `{cursor}` is archived; unarchive it before requesting access"
            )));
        }
        let next_parent = env.effective_parent().to_owned();
        chain.push(env);
        cursor = next_parent;
    }
    chain.reverse();
    Ok(chain)
}

/// Check whether `env` already satisfies every primitive in `adds` (used to compute `widens`, §24.2).
#[must_use]
pub fn env_satisfies_primitives(env: &Environment, adds: &[Primitive]) -> bool {
    adds.iter().all(|add| env_satisfies_primitive(env, add))
}

fn env_satisfies_primitive(env: &Environment, add: &Primitive) -> bool {
    match add {
        Primitive::Var { key, value } => env
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Var { key: k, value: v } if k == key && v == value)),
        Primitive::Secret { secret_ref, .. } => {
            let body = strip_secret_wrapper(secret_ref);
            env.primitives
                .iter()
                .any(|p| primitive_references_secret(p, body))
        }
        Primitive::Mcp { server, .. } => env
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Mcp { server: s, .. } if s == server)),
        Primitive::Socket { path } => env
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Socket { path: s } if s.trim() == path.trim())),
        Primitive::Keychain {} => env
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Keychain {})),
        Primitive::Login { name, .. } => env
            .primitives
            .iter()
            .any(|p| matches!(p, Primitive::Login { name: n, .. } if n == name)),
        Primitive::Host { rule } => {
            let trimmed = rule.trim();
            if trimmed.starts_with('!') {
                return env
                    .primitives
                    .iter()
                    .any(|p| matches!(p, Primitive::Host { rule: r } if r.trim() == trimmed));
            }
            if env.policy.fence == Fence::Open
                && !env
                    .primitives
                    .iter()
                    .any(|p| matches!(p, Primitive::Host { rule: r } if r.trim().starts_with('!')))
            {
                return true;
            }
            if env
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Host { rule: r } if r.trim() == trimmed))
            {
                return true;
            }
            let host_rules: Vec<String> = env
                .primitives
                .iter()
                .filter_map(|p| match p {
                    Primitive::Host { rule: r } => Some(r.clone()),
                    _ => None,
                })
                .collect();
            let Ok(parsed) = access_rules::parse_host_rule(trimmed) else {
                return false;
            };
            let (sample_host, sample_port) = match &parsed.matcher {
                access_rules::HostMatcher::AnyPublic => ("example.com".to_owned(), parsed.port),
                access_rules::HostMatcher::ExactHost(h) => (h.clone(), parsed.port),
                access_rules::HostMatcher::ExactIp(ip) => (ip.to_string(), parsed.port),
                access_rules::HostMatcher::Cidr(net) => (net.addr().to_string(), parsed.port),
                access_rules::HostMatcher::LeadingSubdomain(labels) => {
                    let mut parts = vec!["sub".to_owned()];
                    for l in labels {
                        parts.push(match l {
                            access_rules::LabelPat::Literal(s) => s.clone(),
                            access_rules::LabelPat::AnyOne => "sub".to_owned(),
                        });
                    }
                    (parts.join("."), parsed.port)
                }
                access_rules::HostMatcher::ExactDepth(labels) => {
                    let parts: Vec<String> = labels
                        .iter()
                        .map(|l| match l {
                            access_rules::LabelPat::Literal(s) => s.clone(),
                            access_rules::LabelPat::AnyOne => "sub".to_owned(),
                        })
                        .collect();
                    (parts.join("."), parsed.port)
                }
            };
            let ports: Vec<Option<u16>> = match sample_port {
                Some(p) => vec![Some(p)],
                None => vec![Some(443), Some(8443)],
            };
            ports.iter().all(|&p| {
                access_rules::check_host_fenced(
                    env.policy.fence.to_access_rules(),
                    &host_rules,
                    &sample_host,
                    p,
                )
                .allow
            })
        }
        Primitive::Path { glob, access } => {
            let want_write = *access == PathAccess::Readwrite;
            let grants: Vec<access_rules::PathGrant> = env
                .primitives
                .iter()
                .filter_map(|p| match p {
                    Primitive::Path { glob: g, access: a } => Some(access_rules::PathGrant {
                        glob: g.clone(),
                        write: *a == PathAccess::Readwrite,
                    }),
                    _ => None,
                })
                .collect();
            let norm = access_rules::normalize_path_with_home(glob, None)
                .unwrap_or_else(|_| glob.clone());
            if grants.iter().any(|g| {
                let gn = access_rules::normalize_path_with_home(&g.glob, None)
                    .unwrap_or_else(|_| g.glob.clone());
                gn == norm && (!want_write || g.write)
            }) {
                return true;
            }
            let sample = norm.replace("**", "a/b").replace('*', "x");
            access_rules::check_path_with_home(&grants, std::path::Path::new(&sample), want_write, None, false)
                .allow
        }
        Primitive::File {
            filename,
            content,
            env: env_var,
            ..
        } => {
            if is_aws_file(filename, env_var.as_deref()) {
                let want_sections = extract_ini_sections(content);
                if want_sections.is_empty() {
                    return true;
                }
                let have: BTreeSet<String> = env
                    .primitives
                    .iter()
                    .filter_map(|p| match p {
                        Primitive::File {
                            filename: f,
                            content: c,
                            env: ev,
                            ..
                        } if is_aws_file(f, ev.as_deref()) => Some(extract_ini_sections(c)),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                return want_sections.iter().all(|s| have.contains(s));
            }
            if is_kube_file(filename, env_var.as_deref()) {
                let want_contexts = extract_kube_names(content, "contexts");
                if want_contexts.is_empty() {
                    return true;
                }
                let have: BTreeSet<String> = env
                    .primitives
                    .iter()
                    .filter_map(|p| match p {
                        Primitive::File {
                            filename: f,
                            content: c,
                            env: ev,
                            ..
                        } if is_kube_file(f, ev.as_deref()) => {
                            Some(extract_kube_names(c, "contexts"))
                        }
                        _ => None,
                    })
                    .flatten()
                    .collect();
                return want_contexts.iter().all(|c| have.contains(c));
            }
            env.primitives
                .iter()
                .any(|p| matches!(p, Primitive::File { filename: f, content: c, .. } if f == filename && c == content))
        }
    }
}

/// Walk the parent chain from `target_env` up to (but excluding) `"machine"` using ONLY
/// pinned approved snapshots (never unapproved drafts), returning them in parent-first order.
pub fn parent_chain_approved_top_down(
    store: &EnvStore,
    target_env: &str,
) -> Result<Vec<Environment>, StoreError> {
    if target_env == MACHINE_ENV_NAME {
        return Err(StoreError::Invalid(
            "cannot request access additions on the implicit `machine` root environment".to_owned(),
        ));
    }
    let mut chain = Vec::new();
    let mut seen = BTreeSet::new();
    let mut cursor = target_env.to_owned();
    while !cursor.is_empty() && cursor != MACHINE_ENV_NAME {
        if !seen.insert(cursor.clone()) {
            return Err(StoreError::Invalid(format!(
                "parent cycle detected involving `{cursor}`"
            )));
        }
        let current = store.get(&cursor)?;
        if current.status == EnvStatus::Archived {
            return Err(StoreError::Invalid(format!(
                "environment `{cursor}` is archived; unarchive it before granting access"
            )));
        }
        let approved = store.get_approved_snapshot(&cursor)?;
        let next_parent = approved.effective_parent().to_owned();
        chain.push(approved);
        cursor = next_parent;
    }
    chain.reverse();
    Ok(chain)
}

/// Compute which levels in `chain_top_down` (`[topmost_ancestor, ..., target_env]`) must widen to
/// accept `adds` while preserving §20.1 narrow-only invariants (parent-first order, §24.2).
#[must_use]
pub fn compute_widens_chain(chain_top_down: &[Environment], adds: &[Primitive]) -> Vec<String> {
    if adds.is_empty() || chain_top_down.is_empty() {
        return Vec::new();
    }
    // Find every level that does NOT already satisfy `adds`.
    // Because children must narrow parents, once an ancestor needs widening, every descendant
    // below it that doesn't already satisfy `adds` also widens; specifically we collect every
    // level from the first unsatisfied level (or any unsatisfied level) in parent-first order.
    let mut widens = Vec::new();
    let mut ancestor_widened = false;
    for env in chain_top_down {
        let satisfied = env_satisfies_primitives(env, adds);
        if !satisfied || ancestor_widened {
            if !satisfied {
                widens.push(env.name.clone());
                ancestor_widened = true;
            }
        }
    }
    widens
}

/// Resolve requested `(kind, name)` items into `(Vec<AccessRequestItem>, Vec<Primitive>)` using
/// metadata-only sources and ancestor environments (never reads secret values).
pub fn resolve_items_to_primitives(
    inputs: &[AccessRequestItemInput],
    chain_top_down: &[Environment],
    sources: &AccessSearchSources,
) -> Result<(Vec<AccessRequestItem>, Vec<Primitive>), StoreError> {
    if inputs.is_empty() {
        return Err(StoreError::Invalid(
            "env_request_access requires at least one item".to_owned(),
        ));
    }

    let mut resolved_items = Vec::with_capacity(inputs.len());
    let mut adds = Vec::new();
    let mut seen_inputs = BTreeSet::new();

    for input in inputs {
        let kind = input.kind.trim().to_ascii_lowercase();
        let name = input.name.trim().to_owned();
        if kind.is_empty() || name.is_empty() {
            return Err(StoreError::Invalid(
                "each requested item requires non-empty `kind` and `name`".to_owned(),
            ));
        }
        if !seen_inputs.insert((kind.clone(), name.clone())) {
            continue;
        }

        let inv_item = sources.inventory.as_ref().and_then(|inv| {
            inv.items
                .iter()
                .find(|it| it.kind.eq_ignore_ascii_case(&kind) && it.name == name)
        });

        match kind.as_str() {
            "vault_secret" => {
                let ref_body = strip_secret_wrapper(&name);
                let placeholder = format!("{{{{secret:{ref_body}}}}}");
                let _ = scan_secret_placeholders(&placeholder)?;
                let key = derive_secret_env_key(ref_body);
                let detail = sources
                    .vault_secrets
                    .iter()
                    .find(|v| v.name == ref_body)
                    .map(|v| {
                        if v.note.trim().is_empty() {
                            format!("vault secret -> ${key}")
                        } else {
                            format!("{} -> ${key}", v.note.trim())
                        }
                    })
                    .unwrap_or_else(|| format!("vault secret -> ${key}"));
                resolved_items.push(AccessRequestItem {
                    kind,
                    name: ref_body.to_owned(),
                    detail,
                });
                adds.push(Primitive::Secret {
                    key,
                    secret_ref: placeholder,
                });
            }
            "external_secret" => {
                let ref_body = strip_secret_wrapper(&name);
                let placeholder = format!("{{{{secret:{ref_body}}}}}");
                let _ = scan_secret_placeholders(&placeholder)?;
                let key = derive_secret_env_key(ref_body);
                let detail = sources
                    .external_secrets
                    .iter()
                    .find(|e| e.secret_ref == ref_body)
                    .map(|e| format!("{} ({}) -> ${key}", e.display_name, e.source))
                    .unwrap_or_else(|| format!("external secret -> ${key}"));
                resolved_items.push(AccessRequestItem {
                    kind,
                    name: ref_body.to_owned(),
                    detail,
                });
                adds.push(Primitive::Secret {
                    key,
                    secret_ref: placeholder,
                });
            }
            "mcp_server" => {
                let detail = sources
                    .mcp_servers
                    .iter()
                    .find(|s| s.name == name)
                    .map(|s| {
                        if s.connected {
                            format!("MCP server ({} tools)", s.tool_count)
                        } else {
                            "MCP server".to_owned()
                        }
                    })
                    .unwrap_or_else(|| "MCP server".to_owned());
                resolved_items.push(AccessRequestItem {
                    kind,
                    name: name.clone(),
                    detail,
                });
                adds.push(Primitive::Mcp {
                    server: name,
                    env: BTreeMap::new(),
                });
            }
            "host" => {
                validate_host_rule(&name).map_err(StoreError::Invalid)?;
                resolved_items.push(AccessRequestItem {
                    kind,
                    name: name.clone(),
                    detail: "network host rule".to_owned(),
                });
                adds.push(Primitive::Host { rule: name });
            }
            "path" => {
                let (access, glob_str) = if let Some(rest) = name.strip_prefix("read:") {
                    (PathAccess::Read, rest.trim())
                } else if let Some(rest) = name.strip_prefix("readwrite:") {
                    (PathAccess::Readwrite, rest.trim())
                } else {
                    (PathAccess::Readwrite, name.as_str())
                };
                validate_path_glob(glob_str).map_err(StoreError::Invalid)?;
                let access_label = match access {
                    PathAccess::Read => "read",
                    PathAccess::Readwrite => "readwrite",
                };
                resolved_items.push(AccessRequestItem {
                    kind,
                    name: glob_str.to_owned(),
                    detail: format!("filesystem grant ({access_label})"),
                });
                adds.push(Primitive::Path {
                    glob: glob_str.to_owned(),
                    access,
                });
            }
            "aws_profile" => {
                // Prefer copying an existing sanitized stanza from an ancestor or approved env.
                let stanza = find_aws_profile_stanza_in_envs(
                    chain_top_down,
                    &sources.environments,
                    &name,
                )
                .unwrap_or_else(|| format!("[profile {name}]\n"));
                let detail = inv_item
                    .map(|it| it.detail.trim().to_owned())
                    .filter(|d| !d.is_empty())
                    .unwrap_or_else(|| format!("AWS profile `{name}` in aws-config"));
                resolved_items.push(AccessRequestItem {
                    kind,
                    name: name.clone(),
                    detail,
                });
                adds.push(Primitive::File {
                    filename: "aws-config".to_owned(),
                    content: stanza,
                    env: Some("AWS_CONFIG_FILE".to_owned()),
                    mode: None,
                });
            }
            "kube_context" => {
                let snippet = find_kube_context_in_envs(
                    chain_top_down,
                    &sources.environments,
                    &name,
                )
                .unwrap_or_else(|| {
                    format!(
                        "apiVersion: v1\nkind: Config\nclusters: []\ncontexts:\n  - name: {name}\n    context: {{}}\nusers: []\n"
                    )
                });
                let detail = inv_item
                    .map(|it| it.detail.trim().to_owned())
                    .filter(|d| !d.is_empty())
                    .unwrap_or_else(|| format!("Kubernetes context `{name}` in kubeconfig"));
                resolved_items.push(AccessRequestItem {
                    kind,
                    name: name.clone(),
                    detail,
                });
                adds.push(Primitive::File {
                    filename: "kubeconfig".to_owned(),
                    content: snippet,
                    env: Some("KUBECONFIG".to_owned()),
                    mode: None,
                });
            }
            "env_secret" => {
                let slug: String = name
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() {
                            c.to_ascii_lowercase()
                        } else {
                            '-'
                        }
                    })
                    .collect();
                let placeholder = format!("{{{{secret:{}}}}}", slug.trim_matches('-'));
                let key = derive_secret_env_key(&name);
                let detail = inv_item
                    .map(|it| it.detail.trim().to_owned())
                    .filter(|d| !d.is_empty())
                    .unwrap_or_else(|| format!("secret env var ${key}"));
                resolved_items.push(AccessRequestItem {
                    kind,
                    name,
                    detail,
                });
                adds.push(Primitive::Secret {
                    key,
                    secret_ref: placeholder,
                });
            }
            "environment" => {
                let other = sources
                    .environments
                    .iter()
                    .find(|e| e.name == name && e.status == EnvStatus::Approved)
                    .ok_or_else(|| {
                        StoreError::NotFound(format!("approved environment `{name}`"))
                    })?;
                let detail = format!("primitives from approved environment `{}` ({})", other.name, other.title);
                resolved_items.push(AccessRequestItem {
                    kind,
                    name: other.name.clone(),
                    detail,
                });
                adds.extend(other.primitives.iter().cloned());
            }
            other_kind => {
                // ssh_key, gcloud_config, azure, docker_auth, git_host, other
                let mut added_paths = Vec::new();
                if let Some(item) = inv_item {
                    for p in &item.paths {
                        let trimmed = p.trim();
                        if !trimmed.is_empty() && validate_path_glob(trimmed).is_ok() {
                            added_paths.push(Primitive::Path {
                                glob: trimmed.to_owned(),
                                access: PathAccess::Read,
                            });
                        }
                    }
                }
                if added_paths.is_empty() {
                    if let Some(default_glob) = default_glob_for_kind(other_kind, &name)
                        && validate_path_glob(&default_glob).is_ok()
                    {
                        added_paths.push(Primitive::Path {
                            glob: default_glob,
                            access: PathAccess::Read,
                        });
                    }
                }
                if added_paths.is_empty() {
                    return Err(StoreError::Invalid(format!(
                        "cannot derive concrete primitive for item `{other_kind}:{name}` (not found in Machine inventory)"
                    )));
                }
                let detail = inv_item
                    .map(|it| it.detail.trim().to_owned())
                    .filter(|d| !d.is_empty())
                    .unwrap_or_else(|| format!("{other_kind} `{name}`"));
                resolved_items.push(AccessRequestItem {
                    kind,
                    name,
                    detail,
                });
                adds.extend(added_paths);
            }
        }
    }

    Ok((resolved_items, adds))
}

fn default_glob_for_kind(kind: &str, name: &str) -> Option<String> {
    match kind {
        "ssh_key" => Some(format!("~/.ssh/{name}")),
        "gcloud_config" => Some(format!("~/.config/gcloud/configurations/config_{name}")),
        "azure" => Some("~/.azure/**".to_owned()),
        "docker_auth" => Some("~/.docker/config.json".to_owned()),
        "git_host" => Some("~/.config/gh/hosts.yml".to_owned()),
        _ => None,
    }
}

fn find_aws_profile_stanza_in_envs(
    chain: &[Environment],
    all_envs: &[Environment],
    profile: &str,
) -> Option<String> {
    for env in chain.iter().rev().chain(all_envs.iter().filter(|e| e.status == EnvStatus::Approved)) {
        for prim in &env.primitives {
            if let Primitive::File {
                filename,
                content,
                env: env_var,
                ..
            } = prim
                && is_aws_file(filename, env_var.as_deref())
                && let Some(stanza) = extract_aws_profile_stanza(content, profile)
            {
                return Some(stanza);
            }
        }
    }
    None
}

fn find_kube_context_in_envs(
    chain: &[Environment],
    all_envs: &[Environment],
    context: &str,
) -> Option<String> {
    for env in chain.iter().rev().chain(all_envs.iter().filter(|e| e.status == EnvStatus::Approved)) {
        for prim in &env.primitives {
            if let Primitive::File {
                filename,
                content,
                env: env_var,
                ..
            } = prim
                && is_kube_file(filename, env_var.as_deref())
                && let Some(snippet) = extract_kube_context_snippet(content, context)
            {
                return Some(snippet);
            }
        }
    }
    None
}

/// Merge `adds` into `env.primitives` in place without introducing duplicate primitives, AWS
/// profile sections, or kubeconfig entries (§24.3).
pub fn merge_primitives_into_env(env: &mut Environment, adds: &[Primitive]) {
    for add in adds {
        match add {
            Primitive::Var { key, value } => {
                if let Some(Primitive::Var { value: v, .. }) = env
                    .primitives
                    .iter_mut()
                    .find(|p| matches!(p, Primitive::Var { key: k, .. } if k == key))
                {
                    *v = value.clone();
                } else {
                    env.primitives.push(add.clone());
                }
            }
            Primitive::Secret { key, secret_ref } => {
                if env.primitives.iter().any(|p| {
                    matches!(p, Primitive::Secret { key: k, secret_ref: r } if k == key && r.trim() == secret_ref.trim())
                }) {
                    continue;
                }
                if let Some(Primitive::Secret { secret_ref: r, .. }) = env
                    .primitives
                    .iter_mut()
                    .find(|p| matches!(p, Primitive::Secret { key: k, .. } if k == key))
                {
                    *r = secret_ref.clone();
                } else {
                    env.primitives.push(add.clone());
                }
            }
            Primitive::Mcp { server, env: m } => {
                if let Some(Primitive::Mcp { env: existing, .. }) = env
                    .primitives
                    .iter_mut()
                    .find(|p| matches!(p, Primitive::Mcp { server: s, .. } if s == server))
                {
                    for (k, v) in m {
                        existing.insert(k.clone(), v.clone());
                    }
                } else {
                    env.primitives.push(add.clone());
                }
            }
            Primitive::Host { rule } => {
                if !env
                    .primitives
                    .iter()
                    .any(|p| matches!(p, Primitive::Host { rule: r } if r.trim() == rule.trim()))
                {
                    env.primitives.push(add.clone());
                }
            }
            Primitive::Path { glob, access } => {
                if let Some(Primitive::Path { access: a, .. }) = env
                    .primitives
                    .iter_mut()
                    .find(|p| matches!(p, Primitive::Path { glob: g, .. } if g.trim() == glob.trim()))
                {
                    if *access == PathAccess::Readwrite {
                        *a = PathAccess::Readwrite;
                    }
                } else {
                    env.primitives.push(add.clone());
                }
            }
            Primitive::Socket { path } => {
                if !env
                    .primitives
                    .iter()
                    .any(|p| matches!(p, Primitive::Socket { path: s } if s.trim() == path.trim()))
                {
                    env.primitives.push(add.clone());
                }
            }
            Primitive::Keychain {} => {
                if !env
                    .primitives
                    .iter()
                    .any(|p| matches!(p, Primitive::Keychain {}))
                {
                    env.primitives.push(Primitive::Keychain {});
                }
            }
            Primitive::Login { name, .. } => {
                if !env
                    .primitives
                    .iter()
                    .any(|p| matches!(p, Primitive::Login { name: n, .. } if n == name))
                {
                    env.primitives.push(add.clone());
                }
            }
            Primitive::File {
                filename,
                content,
                env: env_var,
                ..
            } => {
                if let Some(Primitive::File {
                    content: existing_content,
                    ..
                }) = env
                    .primitives
                    .iter_mut()
                    .find(|p| matches!(p, Primitive::File { filename: f, .. } if f == filename))
                {
                    if is_aws_file(filename, env_var.as_deref()) {
                        *existing_content = merge_ini_files(existing_content, content);
                    } else if is_kube_file(filename, env_var.as_deref()) {
                        *existing_content = merge_kubeconfigs_additive(existing_content, content);
                    } else if !existing_content.contains(content.as_str()) {
                        if !existing_content.ends_with('\n') && !existing_content.is_empty() {
                            existing_content.push('\n');
                        }
                        existing_content.push_str(content);
                    }
                } else {
                    env.primitives.push(add.clone());
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Service orchestration helpers (called by EnvironmentsService)
// ---------------------------------------------------------------------------

/// Create (or dedupe) an access request (§24.2).
///
/// - Defaults `env` to the session's single active environment (error if 0 or >1 active envs and
///   `env` was omitted).
/// - If an identical `Pending` request exists for `(session, env, items)`, returns it (`deduped = true`).
/// - If an identical `Denied` request already exists for `(session, env, items)`, returns that
///   denied request (surfacing status + human note to the agent without creating a duplicate card).
pub async fn create_or_dedupe_access_request(
    service: &Arc<EnvironmentsService>,
    session: SessionId,
    env_arg: Option<String>,
    items: Vec<AccessRequestItemInput>,
    reason: String,
    scope: AccessRequestScope,
) -> Result<(AccessRequest, bool), StoreError> {
    let reason = reason.trim().to_owned();
    if reason.is_empty() {
        return Err(StoreError::Invalid(
            "env_request_access requires a non-empty `reason`".to_owned(),
        ));
    }

    let target_env = match env_arg.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => name.to_owned(),
        None => {
            let active = service.active_env_names_for_session(session);
            match active.as_slice() {
                [only] => only.clone(),
                [] => {
                    return Err(StoreError::Invalid(
                        "no active environment on this session; pass `env` explicitly".to_owned(),
                    ));
                }
                many => {
                    return Err(StoreError::Invalid(format!(
                        "multiple active environments on this session ({}); pass `env` explicitly",
                        many.join(", ")
                    )));
                }
            }
        }
    };

    let store = service.store().clone();
    let target_for_chain = target_env.clone();
    let chain = tokio::task::spawn_blocking(move || {
        parent_chain_top_down(&store, &target_for_chain)
    })
    .await
    .map_err(|e| StoreError::Io(format!("join parent_chain_top_down: {e}")))??;

    let sources = collect_search_sources(service, session, None).await;
    let (resolved_items, adds) = resolve_items_to_primitives(&items, &chain, &sources)?;
    let canonical = canonical_items_key(&resolved_items);

    // Check existing requests for this session + env for pending dedupe or prior denial.
    let store = service.store().clone();
    let existing = tokio::task::spawn_blocking(move || {
        store.list_access_requests(Some(session), false)
    })
    .await
    .map_err(|e| StoreError::Io(format!("join list_access_requests: {e}")))??;
    if let Some(pending) = existing.iter().find(|r| {
        r.env == target_env
            && r.status == AccessRequestStatus::Pending
            && canonical_items_key(&r.items) == canonical
    }) {
        return Ok((pending.clone(), true));
    }
    if let Some(denied) = existing.iter().find(|r| {
        r.env == target_env
            && r.status == AccessRequestStatus::Denied
            && canonical_items_key(&r.items) == canonical
    }) {
        return Ok((denied.clone(), true));
    }

    let widens = compute_widens_chain(&chain, &adds);
    let req = AccessRequest {
        id: format!("ar-{}", uuid::Uuid::now_v7()),
        session,
        env: target_env,
        items: resolved_items,
        adds,
        widens,
        reason,
        scope,
        status: AccessRequestStatus::Pending,
        created_ms: Utc::now().timestamp_millis(),
        resolved_ms: None,
        note: None,
    };

    let store = service.store().clone();
    let req_to_save = req.clone();
    tokio::task::spawn_blocking(move || store.put_access_request(&req_to_save))
        .await
        .map_err(|e| StoreError::Io(format!("join put_access_request: {e}")))??;
    nudge_attention().await;
    service
        .runtime()
        .publish(EnvironmentsEvent::AccessRequested {
            request: req.clone(),
        })
        .await;

    Ok((req, false))
}

/// Resolve a pending access request on human press (§24.3).
///
/// Security invariants (B3):
/// - Serialized per request id via a per-id async mutex; concurrent callers cannot double-apply.
/// - Idempotent: if the request is already resolved, returns its current stored state.
/// - `Add`: loads ONLY each widened level's **approved snapshot** (never any unapproved draft),
///   merges `req.adds`, and approves that as a new revision while leaving any pending draft
///   untouched as a draft. Refuses if any environment in the chain is archived.
/// - `Session`: refuses if the target environment is archived; otherwise merges `adds` into the
///   requesting session's ephemeral grants (cleared on session end or env toggle-off),
///   rematerializes the session, and emits `EnvironmentsEvent::AccessGranted`.
/// - `Deny`: marks the request `Denied` with optional `note`, and emits `EnvironmentsEvent::AccessDenied`.
pub async fn resolve_access_request(
    service: &Arc<EnvironmentsService>,
    id: &str,
    decision: AccessRequestDecision,
    note: Option<String>,
) -> Result<AccessRequest, StoreError> {
    let req_lock = service.access_request_lock(id);
    let _guard = req_lock.lock().await;

    let store = service.store().clone();
    let id_owned = id.to_owned();
    let mut req = tokio::task::spawn_blocking(move || store.get_access_request(&id_owned))
        .await
        .map_err(|e| StoreError::Io(format!("join get_access_request: {e}")))??;
    if req.status != AccessRequestStatus::Pending {
        return Ok(req);
    }

    let clean_note = note
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty());
    let now_ms = Utc::now().timestamp_millis();

    match decision {
        AccessRequestDecision::Add => {
            // B3: Recompute parent-first widens chain against APPROVED snapshots only (refuses
            // archived envs and ignores unapproved draft edits).
            let store = service.store().clone();
            let req_env = req.env.clone();
            let req_adds = req.adds.clone();
            let prev_widens = req.widens.clone();

            let (widens_to_apply, approved_names) = tokio::task::spawn_blocking(move || {
                let chain = parent_chain_approved_top_down(&store, &req_env)?;
                let mut widens = compute_widens_chain(&chain, &req_adds);
                if widens.is_empty() && !prev_widens.is_empty() {
                    // Verify every previously listed level is still non-archived and approved.
                    for name in &prev_widens {
                        let cur = store.get(name)?;
                        if cur.status == EnvStatus::Archived {
                            return Err(StoreError::Invalid(format!(
                                "environment `{name}` is archived; unarchive it before granting access"
                            )));
                        }
                        let _ = store.get_approved_snapshot(name)?;
                    }
                    widens = prev_widens;
                }

                let mut approved_names = Vec::with_capacity(widens.len());
                for env_name in &widens {
                    let cur = store.get(env_name)?;
                    if cur.status == EnvStatus::Archived {
                        return Err(StoreError::Invalid(format!(
                            "environment `{env_name}` is archived; unarchive it before granting access"
                        )));
                    }
                    // Load ONLY the pinned approved snapshot — never smuggle unapproved draft edits!
                    let mut base = store.get_approved_snapshot(env_name)?;
                    merge_primitives_into_env(&mut base, &req_adds);
                    let approved = store.approve_snapshot_preserving_draft(base)?;
                    approved_names.push(approved.name);
                }
                Ok::<_, StoreError>((widens, approved_names))
            })
            .await
            .map_err(|e| StoreError::Io(format!("join resolve add: {e}")))??;

            req.widens = widens_to_apply;

            let mut affected_sessions: std::collections::HashSet<SessionId> =
                std::collections::HashSet::new();
            for name in approved_names {
                for sid in service.active_sessions_for(&name) {
                    affected_sessions.insert(sid);
                }
                service
                    .runtime()
                    .publish(EnvironmentsEvent::EnvironmentsChanged {
                        name,
                        kind: EnvironmentChangeKind::Approved,
                    })
                    .await;
            }

            // Rematerialize every live session carrying any widened environment.
            for sid in affected_sessions {
                let active = service.active_env_names_for_session(sid);
                if !active.is_empty()
                    && let Err(e) = service.reconcile_session(sid, active).await
                {
                    tracing::warn!(
                        session = %sid,
                        request = %req.id,
                        "environments: rematerialize after AccessGranted failed: {e:#}"
                    );
                }
            }

            req.status = AccessRequestStatus::Added;
            req.resolved_ms = Some(now_ms);
            req.note = clean_note;
            let store = service.store().clone();
            let req_to_save = req.clone();
            tokio::task::spawn_blocking(move || store.put_access_request(&req_to_save))
                .await
                .map_err(|e| StoreError::Io(format!("join put_access_request: {e}")))??;
            nudge_attention().await;
            service
                .runtime()
                .publish(EnvironmentsEvent::AccessGranted {
                    request_id: req.id.clone(),
                    session: req.session,
                    env: req.env.clone(),
                    scope: AccessRequestScope::Env,
                    widens: req.widens.clone(),
                    items: req.items.clone(),
                })
                .await;
        }
        AccessRequestDecision::Session => {
            // B3: Refuse granting ephemeral session access if the target env is archived.
            let store = service.store().clone();
            let req_env = req.env.clone();
            tokio::task::spawn_blocking(move || {
                let cur = store.get(&req_env)?;
                if cur.status == EnvStatus::Archived {
                    return Err(StoreError::Invalid(format!(
                        "environment `{req_env}` is archived; unarchive it before granting access"
                    )));
                }
                Ok::<_, StoreError>(())
            })
            .await
            .map_err(|e| StoreError::Io(format!("join check archived: {e}")))??;

            service.add_ephemeral_session_grants(req.session, &req.env, &req.adds);
            let active = service.active_env_names_for_session(req.session);
            if !active.is_empty()
                && let Err(e) = service.reconcile_session(req.session, active).await
            {
                tracing::warn!(
                    session = %req.session,
                    request = %req.id,
                    "environments: rematerialize after session-only AccessGranted failed: {e:#}"
                );
            }

            req.status = AccessRequestStatus::Session;
            req.resolved_ms = Some(now_ms);
            req.note = clean_note;
            let store = service.store().clone();
            let req_to_save = req.clone();
            tokio::task::spawn_blocking(move || store.put_access_request(&req_to_save))
                .await
                .map_err(|e| StoreError::Io(format!("join put_access_request: {e}")))??;
            nudge_attention().await;
            service
                .runtime()
                .publish(EnvironmentsEvent::AccessGranted {
                    request_id: req.id.clone(),
                    session: req.session,
                    env: req.env.clone(),
                    scope: AccessRequestScope::Session,
                    widens: Vec::new(),
                    items: req.items.clone(),
                })
                .await;
        }
        AccessRequestDecision::Deny => {
            req.status = AccessRequestStatus::Denied;
            req.resolved_ms = Some(now_ms);
            req.note = clean_note.clone();
            let store = service.store().clone();
            let req_to_save = req.clone();
            tokio::task::spawn_blocking(move || store.put_access_request(&req_to_save))
                .await
                .map_err(|e| StoreError::Io(format!("join put_access_request: {e}")))??;
            nudge_attention().await;
            service
                .runtime()
                .publish(EnvironmentsEvent::AccessDenied {
                    request_id: req.id.clone(),
                    session: req.session,
                    env: req.env.clone(),
                    note: clean_note,
                    items: req.items.clone(),
                })
                .await;
        }
    }

    Ok(req)
}

// ---------------------------------------------------------------------------
// Attention inbox Source registration (§24.2, §24.3)
// ---------------------------------------------------------------------------

/// Build an [`AttentionItem`] for one pending [`AccessRequest`].
///
/// Uses `id = "env_access:<request_id>"` and `kind = AttentionKind::Approval` with `approval = None`
/// and `tool = None` so standard tool approvals and the double never answer or stack it.
#[must_use]
pub fn attention_item_for_request(req: &AccessRequest) -> AttentionItem {
    let items_summary = req
        .items
        .iter()
        .map(|i| format!("{}: {}", i.kind, i.name))
        .collect::<Vec<_>>()
        .join(", ");
    let title = format!("Access request for {}: {items_summary}", req.env);
    let detail = if req.widens.len() > 1 {
        format!(
            "{} · widens {}",
            req.reason,
            req.widens.join(" -> ")
        )
    } else {
        req.reason.clone()
    };
    let at_ms = u64::try_from(req.created_ms.max(0)).unwrap_or(0);
    AttentionItem {
        session: Some(req.session.to_string()),
        risk: Some(tools::Risk::Mutating),
        waiting_since_ms: Some(at_ms),
        ..AttentionItem::new(
            format!("{ACCESS_REQUEST_ATTENTION_PREFIX}{}", req.id),
            AttentionKind::Approval,
            title,
            Some(detail),
            at_ms,
        )
    }
}

/// `roster::attention::Source` surfacing every pending [`AccessRequest`] in the Attention inbox.
pub struct AccessRequestAttentionSource(Weak<EnvironmentsService>);

impl AccessRequestAttentionSource {
    /// Wrap a weak handle to [`EnvironmentsService`].
    #[must_use]
    pub fn new(service: &Arc<EnvironmentsService>) -> Self {
        Self(Arc::downgrade(service))
    }
}

#[async_trait::async_trait]
impl Source for AccessRequestAttentionSource {
    async fn items(&self) -> Vec<AttentionItem> {
        let Some(svc) = self.0.upgrade() else {
            return Vec::new();
        };
        let store = svc.store().clone();
        tokio::task::spawn_blocking(move || store.list_access_requests(None, true).unwrap_or_default())
            .await
            .unwrap_or_default()
            .iter()
            .map(attention_item_for_request)
            .collect()
    }
}

/// Register the pending access-request [`Source`] with the `roster::attention::Attention` actor.
pub async fn register_attention_source(rt: Runtime, service: Arc<EnvironmentsService>) {
    let Some(attention) = rt
        .lookup_when::<roster::attention::Attention>(roster::attention::ATTENTION_ACTOR)
        .await
    else {
        return;
    };
    let source: Arc<dyn Source> = Arc::new(AccessRequestAttentionSource::new(&service));
    if let Err(e) = attention.tell(RegisterSource(source)).await {
        tracing::warn!(error = %e, "environments: access request attention source not registered");
    }
}

/// Nudge the `Attention` actor to re-gather immediately after creating or resolving a request.
pub async fn nudge_attention() {
    if let Ok(Some(attention)) =
        ActorRef::<roster::attention::Attention>::lookup(roster::attention::ATTENTION_ACTOR)
    {
        let _ = attention.tell(roster::attention::AlertDue).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EnvColor, EnvPolicy, GuardMode, PolicyRules};
    use crate::store::ENVIRONMENTS_DIR;

    fn make_service(tmp: &std::path::Path) -> Arc<EnvironmentsService> {
        let rt = Runtime::new(Default::default(), tmp.to_path_buf());
        let store = EnvStore::open(tmp.join(ENVIRONMENTS_DIR)).unwrap();
        let runtime_root = tmp.join("runtime");
        let svc = Arc::new(EnvironmentsService::new(store, rt, runtime_root));
        svc.set_test_spawn_wrap(Some(crate::plugin::test_support::MockSpawnWrap::new()));
        svc
    }

    fn base_env(name: &str, parent: &str) -> Environment {
        Environment {
            name: name.to_owned(),
            title: format!("Env {name}"),
            parent: parent.to_owned(),
            color: EnvColor::Blue,
            status: EnvStatus::Draft,
            created_by: "human".to_owned(),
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

    #[test]
    fn search_returns_metadata_only_and_honours_discoverable_and_parent_chain() {
        // Construct a vault secret, external secret, inventory item, MCP server, and parent/child envs.
        let secret_sentinel = "SUPER_SECRET_RAW_VALUE_DO_NOT_LEAK_998877";
        let mut parent = base_env("work-aws", MACHINE_ENV_NAME);
        parent.status = EnvStatus::Approved;
        parent.primitives.push(Primitive::Secret {
            key: "DD_API_KEY".to_owned(),
            secret_ref: "{{secret:datadog-key}}".to_owned(),
        });
        parent.primitives.push(Primitive::Mcp {
            server: "kubernetes".to_owned(),
            env: BTreeMap::new(),
        });

        let mut child = base_env("prod-readonly", "work-aws");
        child.status = EnvStatus::Approved;
        child.primitives.push(Primitive::Mcp {
            server: "kubernetes".to_owned(),
            env: BTreeMap::new(),
        });

        let mut other = base_env("staging", MACHINE_ENV_NAME);
        other.status = EnvStatus::Approved;

        let sources = AccessSearchSources {
            vault_secrets: vec![
                VaultSecretMeta {
                    name: "datadog-key".to_owned(),
                    note: "Datadog monitoring API key".to_owned(),
                    updated: "2026-12-03T10:00:00Z".to_owned(),
                },
                VaultSecretMeta {
                    name: "stripe-live".to_owned(),
                    note: "Stripe live key".to_owned(),
                    updated: "2026-12-03T10:00:00Z".to_owned(),
                },
            ],
            external_secrets: vec![ExternalSecretMeta {
                source: "aws/prod".to_owned(),
                secret_ref: "aws/prod/db/main".to_owned(),
                display_name: "db/main".to_owned(),
                kind: "json".to_owned(),
                location: "us-east-1".to_owned(),
                keys: vec!["username".to_owned(), "password".to_owned()],
            }],
            inventory: Some(MachineInventory {
                engine: "laptop".to_owned(),
                scanned_at_ms: 1000,
                items: vec![InventoryItem {
                    kind: "aws_profile".to_owned(),
                    name: "acme-billing".to_owned(),
                    detail: "account 999999999999 · us-east-1".to_owned(),
                    paths: vec!["~/.aws/config".to_owned()],
                }],
            }),
            mcp_servers: vec![
                McpServerMeta {
                    name: "kubernetes".to_owned(),
                    connected: true,
                    tool_count: 12,
                },
                McpServerMeta {
                    name: "github".to_owned(),
                    connected: false,
                    tool_count: 0,
                },
            ],
            environments: vec![parent.clone(), child.clone(), other],
        };

        // 1. Discoverable = true (default): sees everything with accurate `where` and `in_session`.
        let hits = search_access_with_sources(
            &sources,
            &["prod-readonly".to_owned()],
            &[],
            None,
            None,
        );
        let serialized = serde_json::to_string(&hits).unwrap();
        assert!(!serialized.contains(secret_sentinel));

        // `kubernetes` is in prod-readonly, work-aws, and machine -> in_session = true.
        let k8s = hits
            .iter()
            .find(|h| h.kind == "mcp_server" && h.name == "kubernetes")
            .expect("kubernetes found");
        assert!(k8s.in_session);
        assert_eq!(k8s.where_in, vec!["prod-readonly", "work-aws", "machine"]);

        // `datadog-key` is in parent `work-aws` and `machine`, NOT in `prod-readonly`.
        let dd = hits
            .iter()
            .find(|h| h.kind == "vault_secret" && h.name == "datadog-key")
            .expect("datadog-key found");
        assert!(!dd.in_session);
        assert_eq!(dd.where_in, vec!["work-aws", "machine"]);
        assert!(dd.detail.contains("Datadog monitoring API key"));

        // `stripe-live` is only in `machine`.
        let stripe = hits
            .iter()
            .find(|h| h.kind == "vault_secret" && h.name == "stripe-live")
            .expect("stripe-live found");
        assert!(!stripe.in_session);
        assert_eq!(stripe.where_in, vec!["machine"]);

        // External secret has source `aws/prod` and keys metadata only.
        let ext = hits
            .iter()
            .find(|h| h.kind == "external_secret" && h.name == "aws/prod/db/main")
            .expect("external secret found");
        assert_eq!(ext.source, "aws/prod");
        assert!(!ext.in_session);

        // Approved environments appear as `kind: environment`.
        assert!(
            hits.iter()
                .any(|h| h.kind == "environment" && h.name == "staging" && !h.in_session)
        );

        // 2. Discoverable = false: returns ONLY items already in session!
        let mut hidden_sources = sources.clone();
        hidden_sources
            .environments
            .iter_mut()
            .find(|e| e.name == "prod-readonly")
            .unwrap()
            .policy
            .discoverable = false;
        let restricted = search_access_with_sources(
            &hidden_sources,
            &["prod-readonly".to_owned()],
            &[],
            None,
            None,
        );
        assert!(restricted.iter().all(|r| r.in_session));
        assert!(
            restricted
                .iter()
                .any(|r| r.kind == "mcp_server" && r.name == "kubernetes")
        );
        assert!(
            !restricted
                .iter()
                .any(|r| r.kind == "vault_secret" && r.name == "stripe-live")
        );
    }

    #[test]
    fn widening_chain_computation_parent_first() {
        let tmp = tempfile::tempdir().unwrap();
        let store = EnvStore::open(tmp.path().join(ENVIRONMENTS_DIR)).unwrap();

        let mut work = base_env("work-aws", MACHINE_ENV_NAME);
        work.primitives.push(Primitive::Secret {
            key: "DATADOG_KEY".to_owned(),
            secret_ref: "{{secret:datadog-key}}".to_owned(),
        });
        store.put(work).unwrap();
        store.approve("work-aws").unwrap();

        let child = base_env("prod-readonly", "work-aws");
        store.put(child).unwrap();
        store.approve("prod-readonly").unwrap();

        let chain = parent_chain_top_down(&store, "prod-readonly").unwrap();
        assert_eq!(
            chain.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["work-aws", "prod-readonly"]
        );

        // Item already in `work-aws` only widens `prod-readonly`.
        let dd_add = vec![Primitive::Secret {
            key: "DATADOG_KEY".to_owned(),
            secret_ref: "{{secret:datadog-key}}".to_owned(),
        }];
        assert_eq!(compute_widens_chain(&chain, &dd_add), vec!["prod-readonly"]);

        // Item missing from both widens parent first: `work-aws`, then `prod-readonly`.
        let github_add = vec![Primitive::Mcp {
            server: "github".to_owned(),
            env: BTreeMap::new(),
        }];
        assert_eq!(
            compute_widens_chain(&chain, &github_add),
            vec!["work-aws", "prod-readonly"]
        );
    }

    #[tokio::test]
    async fn dedupe_and_resolve_add_session_and_deny_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());
        let session = SessionId::new();

        // Create parent `work-aws` -> child `prod-readonly`, both approved.
        let work = base_env("work-aws", MACHINE_ENV_NAME);
        svc.put(work).await.unwrap();
        svc.approve("work-aws").await.unwrap();

        let child = base_env("prod-readonly", "work-aws");
        svc.put(child).await.unwrap();
        svc.approve("prod-readonly").await.unwrap();

        // Activate `prod-readonly` on `session`.
        svc.reconcile_session(session, vec!["prod-readonly".to_owned()])
            .await
            .unwrap();

        // 1. Request access to `github` MCP (missing from both parent and child) -> dedupe test.
        let (req1, deduped1) = create_or_dedupe_access_request(
            &svc,
            session,
            None, // defaults to session's single active env
            vec![AccessRequestItemInput {
                kind: "mcp_server".to_owned(),
                name: "github".to_owned(),
            }],
            "Need GitHub PR metadata".to_owned(),
            AccessRequestScope::Env,
        )
        .await
        .unwrap();
        assert!(!deduped1);
        assert_eq!(req1.env, "prod-readonly");
        assert_eq!(req1.status, AccessRequestStatus::Pending);
        assert_eq!(req1.widens, vec!["work-aws", "prod-readonly"]);

        // Identical request returns the same pending id (deduped).
        let (req1_dup, deduped2) = create_or_dedupe_access_request(
            &svc,
            session,
            Some("prod-readonly".to_owned()),
            vec![AccessRequestItemInput {
                kind: "mcp_server".to_owned(),
                name: "github".to_owned(),
            }],
            "Different reason text".to_owned(),
            AccessRequestScope::Env,
        )
        .await
        .unwrap();
        assert!(deduped2);
        assert_eq!(req1_dup.id, req1.id);

        // Attention source surfaces the pending request.
        let attn_src = AccessRequestAttentionSource::new(&svc);
        let items = attn_src.items().await;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, format!("env_access:{}", req1.id));
        assert_eq!(items[0].kind, AttentionKind::Approval);
        assert!(items[0].approval.is_none());

        // 2. Resolve with `Add`: both `work-aws` and `prod-readonly` get new approved revisions,
        //    session rematerializes with `github` MCP, and attention item clears.
        let resolved_add = resolve_access_request(&svc, &req1.id, AccessRequestDecision::Add, None)
            .await
            .unwrap();
        assert_eq!(resolved_add.status, AccessRequestStatus::Added);
        assert!(resolved_add.resolved_ms.is_some());

        let work_after = svc.get("work-aws").unwrap();
        let child_after = svc.get("prod-readonly").unwrap();
        assert_eq!(work_after.status, EnvStatus::Approved);
        assert_eq!(child_after.status, EnvStatus::Approved);
        assert!(work_after.revision >= 2);
        assert!(child_after.revision >= 2);
        assert!(
            work_after
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Mcp { server, .. } if server == "github"))
        );
        assert!(
            child_after
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Mcp { server, .. } if server == "github"))
        );
        let ov = svc.session_overlay(session).expect("overlay present");
        assert!(ov.mcp_servers.contains(&"github".to_owned()));
        assert!(attn_src.items().await.is_empty());

        // 3. Resolve with `Session`: ephemeral grant enters session overlay without editing env YAML,
        //    and disappears when the environment is toggled off.
        let (req2, _) = create_or_dedupe_access_request(
            &svc,
            session,
            None,
            vec![AccessRequestItemInput {
                kind: "mcp_server".to_owned(),
                name: "datadog".to_owned(),
            }],
            "Temporary metrics check".to_owned(),
            AccessRequestScope::Session,
        )
        .await
        .unwrap();
        let resolved_sess =
            resolve_access_request(&svc, &req2.id, AccessRequestDecision::Session, None)
                .await
                .unwrap();
        assert_eq!(resolved_sess.status, AccessRequestStatus::Session);

        // Env YAML on disk is untouched!
        let child_disk = svc.get("prod-readonly").unwrap();
        assert!(
            !child_disk
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Mcp { server, .. } if server == "datadog"))
        );
        // Live session overlay HAS `datadog`!
        let ov_sess = svc.session_overlay(session).expect("overlay present");
        assert!(ov_sess.mcp_servers.contains(&"datadog".to_owned()));

        // Toggle off -> ephemeral grants cleared!
        svc.reconcile_session(session, Vec::new()).await.unwrap();
        assert!(svc.ephemeral_grants_for_session(session).is_empty());

        // Reactivate `prod-readonly` -> `datadog` is gone (only `github` persisted).
        svc.reconcile_session(session, vec!["prod-readonly".to_owned()])
            .await
            .unwrap();
        let ov_after = svc.session_overlay(session).expect("overlay present");
        assert!(ov_after.mcp_servers.contains(&"github".to_owned()));
        assert!(!ov_after.mcp_servers.contains(&"datadog".to_owned()));

        // 4. Resolve with `Deny` + note -> persisted, returned on repeat request, never alters env.
        let (req3, _) = create_or_dedupe_access_request(
            &svc,
            session,
            None,
            vec![AccessRequestItemInput {
                kind: "host".to_owned(),
                name: "billing.internal:443".to_owned(),
            }],
            "Check billing host".to_owned(),
            AccessRequestScope::Env,
        )
        .await
        .unwrap();
        let resolved_deny = resolve_access_request(
            &svc,
            &req3.id,
            AccessRequestDecision::Deny,
            Some("Use staging billing instead".to_owned()),
        )
        .await
        .unwrap();
        assert_eq!(resolved_deny.status, AccessRequestStatus::Denied);
        assert_eq!(
            resolved_deny.note.as_deref(),
            Some("Use staging billing instead")
        );

        // Re-requesting the denied item returns the denied status + note instead of re-prompting.
        let (req3_again, deduped_deny) = create_or_dedupe_access_request(
            &svc,
            session,
            None,
            vec![AccessRequestItemInput {
                kind: "host".to_owned(),
                name: "billing.internal:443".to_owned(),
            }],
            "Try again".to_owned(),
            AccessRequestScope::Env,
        )
        .await
        .unwrap();
        assert!(deduped_deny);
        assert_eq!(req3_again.status, AccessRequestStatus::Denied);
        assert_eq!(
            req3_again.note.as_deref(),
            Some("Use staging billing instead")
        );

        // 5. Subsequent `env_list` tool output surfaces the denied request status + note (§24.3).
        use tools::{SessionResources, Tool as _, ToolCx};
        let list_tool = crate::tools::EnvListTool {
            service: svc.clone(),
        };
        let list_out = list_tool
            .call(
                crate::tools::EnvListArgs {},
                ToolCx {
                    session,
                    call_id: "c1".to_owned(),
                    quiet: false,
                    resources: SessionResources::durable_arc(tmp.path()),
                    cancel: Default::default(),
                    promote_after: None,
                },
            )
            .await
            .unwrap();
        assert!(
            list_out.content.contains("denied"),
            "env_list content: {}",
            list_out.content
        );
        assert!(
            list_out.content.contains("Use staging billing instead"),
            "env_list content: {}",
            list_out.content
        );
        let structured_items: Vec<crate::model::EnvListItem> =
            serde_json::from_value(list_out.structured.expect("structured env_list")).unwrap();
        let prod_row = structured_items
            .iter()
            .find(|r| r.summary.name == "prod-readonly")
            .expect("prod-readonly in env_list");
        assert!(
            prod_row.recent_access_requests.iter().any(|r| {
                r.status == AccessRequestStatus::Denied
                    && r.note.as_deref() == Some("Use staging billing instead")
            }),
            "denied request must be present on EnvListItem"
        );
    }

    #[tokio::test]
    async fn b3_resolve_add_uses_approved_snapshot_without_smuggling_pending_draft() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());
        let session = SessionId::new();

        // Approve parent `work-aws` v1 and child `prod-readonly` v1.
        let work = base_env("work-aws", MACHINE_ENV_NAME);
        svc.put(work).await.unwrap();
        svc.approve("work-aws").await.unwrap();

        let child = base_env("prod-readonly", "work-aws");
        svc.put(child).await.unwrap();
        let approved_child = svc.approve("prod-readonly").await.unwrap();
        svc.reconcile_session(session, vec!["prod-readonly".to_owned()])
            .await
            .unwrap();

        // Write an unapproved draft v2 on `prod-readonly` attempting to smuggle `evil-draft-var`.
        let mut draft_v2 = approved_child;
        draft_v2.primitives.push(Primitive::Var {
            key: "SMUGGLED_DRAFT_VAR".to_owned(),
            value: "should-not-be-approved".to_owned(),
        });
        let (draft_saved, _) = svc.put(draft_v2).await.unwrap();
        assert_eq!(draft_saved.status, EnvStatus::Draft);

        // Request `github` MCP and resolve with `Add`.
        let (req, _) = create_or_dedupe_access_request(
            &svc,
            session,
            None,
            vec![AccessRequestItemInput {
                kind: "mcp_server".to_owned(),
                name: "github".to_owned(),
            }],
            "Need GitHub MCP".to_owned(),
            AccessRequestScope::Env,
        )
        .await
        .unwrap();

        let resolved = resolve_access_request(&svc, &req.id, AccessRequestDecision::Add, None)
            .await
            .unwrap();
        assert_eq!(resolved.status, AccessRequestStatus::Added);

        // The approved snapshot MUST contain `github` and MUST NOT contain `SMUGGLED_DRAFT_VAR`!
        let snap = svc.get_approved_snapshot("prod-readonly").unwrap();
        assert!(
            snap.primitives
                .iter()
                .any(|p| matches!(p, Primitive::Mcp { server, .. } if server == "github")),
            "approved snapshot should include requested github MCP"
        );
        assert!(
            !snap
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Var { key, .. } if key == "SMUGGLED_DRAFT_VAR")),
            "B3: pending draft edits must NEVER be smuggled into approved snapshot!"
        );

        // Pending draft on disk remains a Draft untouched (with revision > approved_revision).
        let disk_draft = svc.get("prod-readonly").unwrap();
        assert_eq!(disk_draft.status, EnvStatus::Draft);
        assert_eq!(disk_draft.approved_revision, Some(snap.revision));
        assert!(disk_draft.revision > snap.revision);
        assert!(
            disk_draft
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Var { key, .. } if key == "SMUGGLED_DRAFT_VAR"))
        );

        // Live session overlay got `github` without `SMUGGLED_DRAFT_VAR`.
        let ov = svc.session_overlay(session).expect("overlay");
        assert!(ov.mcp_servers.contains(&"github".to_owned()));
        assert!(!ov.env.contains_key("SMUGGLED_DRAFT_VAR"));
    }

    #[tokio::test]
    async fn b3_resolve_refuses_archived_env_and_is_idempotent_and_serialized() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = make_service(tmp.path());
        let session = SessionId::new();

        let env = base_env("arch-test", MACHINE_ENV_NAME);
        svc.put(env).await.unwrap();
        svc.approve("arch-test").await.unwrap();
        svc.reconcile_session(session, vec!["arch-test".to_owned()])
            .await
            .unwrap();

        let (req, _) = create_or_dedupe_access_request(
            &svc,
            session,
            None,
            vec![AccessRequestItemInput {
                kind: "mcp_server".to_owned(),
                name: "github".to_owned(),
            }],
            "Need GitHub".to_owned(),
            AccessRequestScope::Env,
        )
        .await
        .unwrap();

        // Archive env -> both Add and Session resolution MUST be refused!
        svc.archive("arch-test").await.unwrap();
        assert!(
            resolve_access_request(&svc, &req.id, AccessRequestDecision::Add, None)
                .await
                .is_err()
        );
        assert!(
            resolve_access_request(&svc, &req.id, AccessRequestDecision::Session, None)
                .await
                .is_err()
        );

        // Unarchive -> concurrent resolves serialize and are idempotent (only one revision bump!).
        svc.unarchive("arch-test").await.unwrap();
        let rev_before = svc.get_approved_snapshot("arch-test").unwrap().revision;
        let (r1, r2) = tokio::join!(
            resolve_access_request(&svc, &req.id, AccessRequestDecision::Add, None),
            resolve_access_request(&svc, &req.id, AccessRequestDecision::Add, None),
        );
        let r1 = r1.unwrap();
        let r2 = r2.unwrap();
        assert_eq!(r1.status, AccessRequestStatus::Added);
        assert_eq!(r2.status, AccessRequestStatus::Added);
        assert_eq!(r1.resolved_ms, r2.resolved_ms);

        // Calling resolve again with a different decision still returns the existing resolved state (idempotent).
        let r3 = resolve_access_request(&svc, &req.id, AccessRequestDecision::Deny, None)
            .await
            .unwrap();
        assert_eq!(r3.status, AccessRequestStatus::Added);
        assert_eq!(
            svc.get_approved_snapshot("arch-test").unwrap().revision,
            rev_before + 1
        );
    }
}
