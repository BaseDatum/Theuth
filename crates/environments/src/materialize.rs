//! Environment materialization and multi-environment merging (design doc 232 §5, §6, §11).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, bail};
use runtime::SessionId;
use tools::secrets::{ResolveCx, expand_with, resolve_external};
use zeroize::Zeroizing;

use crate::model::{
    Environment, Fence, GuardMode, MachineInventory, MaterializedEnv, PathAccess, PolicyRules,
    Primitive,
};
use crate::store::{scan_secret_placeholders, validate_filename};

/// Subdirectory under the OS runtime root holding per-session materialized environments.
pub const RUNTIME_ENV_SUBDIR: &str = "env";

/// Default per-process runtime root (`<os_runtime_dir>/theuth` or `<temp_dir>/theuth`).
#[must_use]
pub fn default_runtime_root() -> PathBuf {
    dirs::runtime_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("theuth")
}

/// Directory `<runtime_root>/env/<session>/` for one session's materialized state.
#[must_use]
pub fn session_env_dir(runtime_root: &Path, session: SessionId) -> PathBuf {
    runtime_root
        .join(RUNTIME_ENV_SUBDIR)
        .join(session.to_string())
}

/// Directory `<runtime_root>/env/<session>/envs/<env_name>/` for one active environment's
/// isolated materialized files (232 owner decision 2026-12-04).
#[must_use]
pub fn session_per_env_dir(runtime_root: &Path, session: SessionId, env_name: &str) -> PathBuf {
    session_env_dir(runtime_root, session)
        .join("envs")
        .join(env_name)
}

/// Explicit filesystem grants declared by one environment (`path` + `login.grants` +
/// `sso_cache_grants`, with `~` expanded). Excludes ambient presets (`toolchain-caches`) so
/// per-call attribution only matches paths the environment itself grants.
#[must_use]
pub fn explicit_path_grants(env: &Environment) -> Vec<tools::spawn_wrap::GuardPathGrant> {
    let mut grants = Vec::new();
    let mut seen: BTreeSet<(String, bool)> = BTreeSet::new();
    let mut push = |glob: &str, write: bool| {
        let expanded =
            access_rules::normalize_path_with_home(glob, None).unwrap_or_else(|_| glob.to_owned());
        if seen.insert((expanded.clone(), write)) {
            grants.push(tools::spawn_wrap::GuardPathGrant {
                glob: expanded,
                write,
            });
        }
    };
    let aws_cfg = crate::login::extract_aws_config_text(env);
    for grant in crate::login::sso_cache_grants(env, &aws_cfg) {
        push(&grant.glob, grant.access == PathAccess::Readwrite);
    }
    for prim in &env.primitives {
        match prim {
            Primitive::Path { glob, access } => push(glob, *access == PathAccess::Readwrite),
            Primitive::Login {
                grants: lgrants, ..
            } => {
                for g in lgrants {
                    push(&g.glob, g.access == PathAccess::Readwrite);
                }
            }
            _ => {}
        }
    }
    grants
}

/// Resolved Unix socket connect grants declared by one environment.
#[must_use]
pub fn resolved_sockets(env: &Environment) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for prim in &env.primitives {
        if let Primitive::Socket { path } = prim
            && let Some(resolved) = resolve_socket_path(path)
            && seen.insert(resolved.clone())
        {
            out.push(resolved);
        }
    }
    out
}

/// Materialize one active environment into its isolated directory
/// `<runtime_root>/env/<session>/envs/<env.name>/`.
pub async fn materialize_single_with(
    runtime_root: &Path,
    session: SessionId,
    env: &Environment,
    vault: Option<&Arc<secrets::Vault>>,
) -> anyhow::Result<MaterializedEnv> {
    let dir = session_per_env_dir(runtime_root, session, &env.name);
    let expander = ToolsSecretExpander {
        vault: vault.cloned(),
    };
    materialize_in(&dir, session, &[env], &expander).await
}

/// Remove stale per-env directories under `<runtime_root>/env/<session>/envs/` for environments
/// no longer in `active_names`, and remove any loose top-level credential files from
/// `<runtime_root>/env/<session>/` (keeping `shell-state.json`, `tmp/`, and `envs/`).
pub fn prune_session_env_dirs(runtime_root: &Path, session: SessionId, active_names: &[String]) {
    let root = session_env_dir(runtime_root, session);
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == "shell-state.json" || name.starts_with('.') {
                continue;
            }
            let _ = std::fs::remove_file(&path);
        }
    }
    let envs_root = root.join("envs");
    if let Ok(entries) = std::fs::read_dir(&envs_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !active_names.iter().any(|a| a == name) {
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
}

/// Startup sweep: purge any `<runtime_root>/env/*` directories left behind by a prior crash (§11).
pub fn sweep_runtime_dir(runtime_root: &Path) {
    let env_root = runtime_root.join(RUNTIME_ENV_SUBDIR);
    let Ok(entries) = std::fs::read_dir(&env_root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let res = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(e) = res {
            tracing::warn!(path = %path.display(), "environments: startup sweep failed: {e}");
        }
    }
}

/// Remove `<runtime_root>/env/<session>/` during teardown (§5).
pub fn cleanup_session_dir(runtime_root: &Path, session: SessionId) -> anyhow::Result<()> {
    let dir = session_env_dir(runtime_root, session);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("remove session env dir {}", dir.display()))?;
    }
    Ok(())
}

/// Effective merged policy across one or more active environments (§5, §15.2, §19.1–19.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedPolicy {
    /// Strictest active `policy.rules` (`ReadOnly > AskAll > AskWrites > Normal`).
    pub rules: PolicyRules,
    /// Name of the environment that imposed `rules` (`None` when `rules == Normal` or empty).
    pub rules_env: Option<String>,
    /// Strictest active `policy.fence` (`Strict > Standard > Open`, §20.2, §23.1).
    pub fence: Fence,
    /// Derived internal guard mode (`Sandboxed` for any non-machine env, §20.2, §23.1).
    pub guard: GuardMode,
    /// Union of all `path` and `login.grants` grants across active environments.
    pub paths: Vec<(String, PathAccess)>,
    /// Union of all raw `host` rules across active environments.
    pub host_rules: Vec<String>,
    /// Union of resolved Unix socket grants across active environments (§19.2).
    pub sockets: Vec<PathBuf>,
    /// Whether any active environment grants OS keychain / secret-service access (§19.2).
    pub keychain: bool,
    /// Union of allowed loopback listen ports across active environments (§19.2).
    pub allow_listen: Vec<u16>,
    /// Effective upstream HTTP proxy (`http://host:port`) if configured (§19.2).
    pub upstream_proxy: Option<String>,
    /// Union of active sandbox presets (e.g. `"toolchain-caches"`, §19.2).
    pub presets: Vec<String>,
    /// Whether host automation tools are permitted while guarded (§17.1 H4, §19.2).
    pub allow_host_automation: bool,
}

impl MergedPolicy {
    /// Build `GuardPathGrant`s for `GuardProfile::paths` (explicit `path` + `login.grants`,
    /// preserving original glob strings for guard compilation).
    #[must_use]
    pub fn guard_path_grants(&self) -> Vec<tools::spawn_wrap::GuardPathGrant> {
        self.paths
            .iter()
            .map(|(glob, access)| tools::spawn_wrap::GuardPathGrant {
                glob: glob.clone(),
                write: *access == PathAccess::Readwrite,
            })
            .collect()
    }

    /// Build `GuardPathGrant`s for `SessionOverlay::path_grants`: merged `path` grants +
    /// `login.grants` + built-in preset grants (`access_rules::preset_paths`), with `~` expanded.
    #[must_use]
    pub fn overlay_path_grants(&self) -> Vec<tools::spawn_wrap::GuardPathGrant> {
        let mut grants = Vec::with_capacity(self.paths.len() + self.presets.len() * 14);
        for (glob, access) in &self.paths {
            let expanded =
                access_rules::normalize_path_with_home(glob, None).unwrap_or_else(|_| glob.clone());
            grants.push(tools::spawn_wrap::GuardPathGrant {
                glob: expanded,
                write: *access == PathAccess::Readwrite,
            });
        }
        for preset in &self.presets {
            for (glob, write) in access_rules::preset_paths(preset) {
                let expanded = access_rules::normalize_path_with_home(&glob, None).unwrap_or(glob);
                grants.push(tools::spawn_wrap::GuardPathGrant {
                    glob: expanded,
                    write,
                });
            }
        }
        grants
    }
}

/// Resolve a `socket` primitive path (supports `$ENV_VAR` references such as `$SSH_AUTH_SOCK`).
fn resolve_socket_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(var_name) = trimmed.strip_prefix('$') {
        let var_name = var_name
            .strip_prefix('{')
            .and_then(|s| s.strip_suffix('}'))
            .unwrap_or(var_name);
        let val = std::env::var(var_name).ok()?;
        let val = val.trim();
        return (!val.is_empty()).then(|| PathBuf::from(val));
    }
    if let Ok(expanded) = access_rules::normalize_path_with_home(trimmed, None) {
        return Some(PathBuf::from(expanded));
    }
    Some(PathBuf::from(trimmed))
}

/// Merge policy and path/host/socket/keychain/preset rules across active environments
/// in activation order (§5, §16.2, §19.1–19.2, §20.2).
///
/// Automatically injects AWS SSO cache grants (`login::sso_cache_grants`) into `paths`.
pub fn merge_policy(envs: &[&Environment]) -> anyhow::Result<MergedPolicy> {
    let mut rules = PolicyRules::Normal;
    let mut rules_env: Option<String> = None;
    let mut fence = Fence::Open;
    let mut guard = GuardMode::Off;
    let mut paths = Vec::new();
    let mut seen_paths: BTreeSet<(String, bool)> = BTreeSet::new();
    let mut host_rules = Vec::new();
    let mut sockets = Vec::new();
    let mut seen_sockets = BTreeSet::new();
    let mut keychain = false;
    let mut allow_listen_set = BTreeSet::new();
    let mut upstream_proxy = None;
    let mut presets = Vec::new();
    let mut seen_presets = BTreeSet::new();
    let mut allow_host_automation = false;

    let mut push_path = |glob: String, access: PathAccess| {
        let is_write = access == PathAccess::Readwrite;
        if seen_paths.insert((glob.clone(), is_write)) {
            paths.push((glob, access));
        }
    };

    for env in envs {
        if env.policy.guard == GuardMode::Vm {
            bail!(
                "environment `{}` uses guard: vm, which is reserved and not implemented in v1",
                env.name
            );
        }
        if env.policy.rules > rules {
            rules = env.policy.rules;
            rules_env = Some(env.name.clone());
        }
        if env.policy.fence > fence {
            fence = env.policy.fence;
        }
        let derived = env.effective_guard();
        if derived > guard {
            guard = derived;
        }
        for port in &env.policy.allow_listen {
            allow_listen_set.insert(*port);
        }
        if let Some(proxy) = &env.policy.upstream_proxy {
            let trimmed = proxy.trim();
            if !trimmed.is_empty() {
                upstream_proxy = Some(trimmed.to_owned());
            }
        }
        for preset in &env.policy.presets {
            if seen_presets.insert(preset.clone()) {
                presets.push(preset.clone());
            }
        }
        if env.policy.allow_host_automation {
            allow_host_automation = true;
        }
        // Automatically attach AWS SSO cache grants for guarded sandboxes (§16.2, §19.3).
        let aws_cfg = crate::login::extract_aws_config_text(env);
        for grant in crate::login::sso_cache_grants(env, &aws_cfg) {
            push_path(grant.glob, grant.access);
        }
        for prim in &env.primitives {
            match prim {
                Primitive::Path { glob, access } => push_path(glob.clone(), *access),
                Primitive::Login { grants, .. } => {
                    for g in grants {
                        push_path(g.glob.clone(), g.access);
                    }
                }
                Primitive::Host { rule } => host_rules.push(rule.clone()),
                Primitive::Socket { path } => {
                    if let Some(resolved) = resolve_socket_path(path)
                        && seen_sockets.insert(resolved.clone())
                    {
                        sockets.push(resolved);
                    }
                }
                Primitive::Keychain {} => keychain = true,
                _ => {}
            }
        }
    }

    Ok(MergedPolicy {
        rules,
        rules_env,
        fence,
        guard,
        paths,
        host_rules,
        sockets,
        keychain,
        allow_listen: allow_listen_set.into_iter().collect(),
        upstream_proxy,
        presets,
        allow_host_automation,
    })
}

/// Compute `GuardProfile.deny_paths` for `open`/`standard` fences (§20.2, §23.3):
///
/// `(parent inventory credential paths ∪ access_rules::credential_paths())` minus any path
/// kept by `envs`' explicit `path` / `login.grants` / `sso_cache_grants`, plus `data_dir`
/// (the theuth data directory).
#[must_use]
pub fn compute_deny_paths(
    envs: &[&Environment],
    inventory: Option<&MachineInventory>,
    data_dir: &Path,
) -> Vec<PathBuf> {
    compute_deny_paths_with_home(envs, inventory, data_dir, None)
}

/// Deterministic variant of [`compute_deny_paths`] accepting an explicit `home` directory.
#[must_use]
pub fn compute_deny_paths_with_home(
    envs: &[&Environment],
    inventory: Option<&MachineInventory>,
    data_dir: &Path,
    home: Option<&Path>,
) -> Vec<PathBuf> {
    // Collect kept grants from active envs (path + login.grants + sso_cache_grants).
    let mut kept_grants: Vec<access_rules::PathGrant> = Vec::new();
    for env in envs {
        let aws_cfg = crate::login::extract_aws_config_text(env);
        for g in crate::login::sso_cache_grants(env, &aws_cfg) {
            kept_grants.push(access_rules::PathGrant {
                glob: g.glob,
                write: g.access == PathAccess::Readwrite,
            });
        }
        for p in &env.primitives {
            match p {
                Primitive::Path { glob, access } => kept_grants.push(access_rules::PathGrant {
                    glob: glob.clone(),
                    write: *access == PathAccess::Readwrite,
                }),
                Primitive::Login { grants, .. } => {
                    for g in grants {
                        kept_grants.push(access_rules::PathGrant {
                            glob: g.glob.clone(),
                            write: g.access == PathAccess::Readwrite,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    // Collect candidate credential paths from MachineInventory + access_rules::credential_paths().
    let mut candidates: Vec<String> = access_rules::credential_paths();
    if let Some(inv) = inventory {
        for item in &inv.items {
            for p in &item.paths {
                let trimmed = p.trim();
                if !trimmed.is_empty() {
                    candidates.push(trimmed.to_owned());
                }
            }
        }
    }

    let mut deny_set: BTreeSet<PathBuf> = BTreeSet::new();
    for raw in candidates {
        let expanded = access_rules::normalize_path_with_home(&raw, home).unwrap_or(raw);
        let has_glob = expanded.contains('*') || expanded.contains('?');
        if has_glob {
            if let Some(dir_target) = strip_trailing_dir_glob(&expanded) {
                // Directory-wide glob such as `~/.aws/sso/cache/**`: omit if kept, else deny dir.
                let sample = expanded.replace("**", "x").replace('*', "x");
                let kept = !kept_grants.is_empty()
                    && access_rules::check_path_with_home(
                        &kept_grants,
                        Path::new(&sample),
                        false,
                        home,
                        false,
                    )
                    .allow;
                if !kept && !dir_target.is_empty() {
                    deny_set.insert(PathBuf::from(dir_target));
                }
            } else {
                // Filename-level glob with literal prefix/suffix (e.g. `~/.ssh/id_*`):
                // NEVER collapse to parent dir (`~/.ssh`, which would block `config`/`known_hosts`).
                // Preserve the per-file glob pattern for Seatbelt/mount-ns AND expand any matching
                // existing files on disk (skipping `.pub` for `~/.ssh/id_*` and any kept files).
                let is_ssh_id_glob = expanded.ends_with("/.ssh/id_*");
                let sample = expanded.replace("**", "x").replace('*', "x");
                let all_kept = !kept_grants.is_empty()
                    && access_rules::check_path_with_home(
                        &kept_grants,
                        Path::new(&sample),
                        false,
                        home,
                        false,
                    )
                    .allow;
                if !all_kept {
                    deny_set.insert(PathBuf::from(&expanded));
                    expand_matching_files_into_deny_set(
                        &expanded,
                        is_ssh_id_glob,
                        &kept_grants,
                        home,
                        &mut deny_set,
                    );
                }
            }
        } else {
            // Concrete file or directory path: omit if explicitly kept by active env grants.
            let kept = !kept_grants.is_empty()
                && access_rules::check_path_with_home(
                    &kept_grants,
                    Path::new(&expanded),
                    false,
                    home,
                    false,
                )
                .allow;
            if !kept && !expanded.is_empty() {
                deny_set.insert(PathBuf::from(expanded));
            }
        }
    }

    // Always deny the theuth data directory itself (§20.2, §23.3).
    if !data_dir.as_os_str().is_empty() {
        deny_set.insert(data_dir.to_path_buf());
    }

    deny_set.into_iter().collect()
}

/// Display label shown in `hidden_paths` for the theuth data directory.
pub const THEUTH_DATA_DISPLAY_LABEL: &str = "theuth data";

/// Compute an environment's effective confinement `(guard, hidden_paths)` on this machine.
///
/// - `machine` always reports `(GuardMode::Off, vec![])`.
/// - Non-machine environments compute `deny_paths` against `inventory` + `access_rules::credential_paths()`
///   minus kept grants, plus `data_dir`, derive `guard = env.effective_guard_with_denies(!deny_paths.is_empty())`,
///   and format each deny path as home-relative `~/…` (with `data_dir` shown as `"theuth data"`).
#[must_use]
pub fn compute_effective_confinement(
    env: &Environment,
    inventory: Option<&MachineInventory>,
    data_dir: &Path,
    home: Option<&Path>,
) -> (GuardMode, Vec<String>) {
    if env.name == crate::model::MACHINE_ENV_NAME {
        return (GuardMode::Off, Vec::new());
    }
    let deny_paths = compute_deny_paths_with_home(&[env], inventory, data_dir, home);
    let guard = env.effective_guard_with_denies(!deny_paths.is_empty());
    let hidden_paths = format_hidden_paths(&deny_paths, data_dir, home);
    (guard, hidden_paths)
}

/// Format computed `deny_paths` for UI display: home-relative `~/…`, with `data_dir` shown as `"theuth data"`.
#[must_use]
pub fn format_hidden_paths(
    deny_paths: &[PathBuf],
    data_dir: &Path,
    home: Option<&Path>,
) -> Vec<String> {
    let resolved_home: Option<PathBuf> = home.map(Path::to_path_buf).or_else(dirs::home_dir);
    let mut paths: BTreeSet<String> = BTreeSet::new();
    let mut has_data_dir = false;

    for p in deny_paths {
        if !data_dir.as_os_str().is_empty() && p == data_dir {
            has_data_dir = true;
            continue;
        }
        let display = if let Some(ref h) = resolved_home
            && let Ok(rel) = p.strip_prefix(h)
        {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if rel_str.is_empty() {
                "~".to_owned()
            } else {
                format!("~/{rel_str}")
            }
        } else {
            p.to_string_lossy().replace('\\', "/")
        };
        if !display.is_empty() {
            paths.insert(display);
        }
    }

    let mut out: Vec<String> = paths.into_iter().collect();
    if has_data_dir {
        out.push(THEUTH_DATA_DISPLAY_LABEL.to_owned());
    }
    out
}

/// If `path` ends with a pure directory wildcard component (`/**` or `/*`) and has no earlier
/// glob wildcards, return the concrete directory prefix. Returns `None` for filename-level
/// globs with literal prefixes/suffixes (like `/Users/alice/.ssh/id_*`) so callers never
/// collapse them to their parent directory.
fn strip_trailing_dir_glob(path: &str) -> Option<String> {
    let p = Path::new(path);
    let last = p.file_name()?.to_str()?;
    if last != "*" && last != "**" {
        return None;
    }
    let parent = p.parent()?;
    let parent_str = parent.to_string_lossy();
    if parent_str.is_empty()
        || parent_str == "/"
        || parent_str.contains('*')
        || parent_str.contains('?')
    {
        return None;
    }
    Some(parent_str.into_owned())
}

/// Expand an existing parent directory for a filename-level glob (such as `~/.ssh/id_*`),
/// inserting each matching file path into `deny_set` while respecting `.pub` exclusions and
/// `kept_grants`.
fn expand_matching_files_into_deny_set(
    expanded_glob: &str,
    is_ssh_id_glob: bool,
    kept_grants: &[access_rules::PathGrant],
    home: Option<&Path>,
    deny_set: &mut BTreeSet<PathBuf>,
) {
    let glob_path = Path::new(expanded_glob);
    let (Some(parent), Some(file_pat)) = (
        glob_path.parent(),
        glob_path.file_name().and_then(|n| n.to_str()),
    ) else {
        return;
    };
    let Ok(matcher) = globset::GlobBuilder::new(file_pat)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
    else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !matcher.is_match(name) {
            continue;
        }
        if is_ssh_id_glob && path.extension().and_then(|e| e.to_str()) == Some("pub") {
            continue;
        }
        let kept = !kept_grants.is_empty()
            && access_rules::check_path_with_home(kept_grants, &path, false, home, false).allow;
        if !kept {
            deny_set.insert(path);
        }
    }
}

/// Secret expansion and scrubber registration abstraction used by [`materialize_in`].
#[async_trait::async_trait]
pub trait SecretExpander: Send + Sync {
    /// Expand every `{{secret:...}}` placeholder in every string leaf of `payload`
    /// and register all expanded values with the output scrubber.
    async fn expand_and_scrub(
        &self,
        session: SessionId,
        payload: &mut serde_json::Value,
        refs: &[String],
    ) -> anyhow::Result<()>;
}

/// Production [`SecretExpander`] backed by `tools::secrets` (`resolve_external` + `expand_with`)
/// and [`secrets::Vault::remember_external`].
pub struct ToolsSecretExpander {
    /// Optional vault handle used to ensure every expanded value is registered with the scrubber.
    pub vault: Option<Arc<secrets::Vault>>,
}

#[async_trait::async_trait]
impl SecretExpander for ToolsSecretExpander {
    async fn expand_and_scrub(
        &self,
        session: SessionId,
        payload: &mut serde_json::Value,
        refs: &[String],
    ) -> anyhow::Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        let cx = ResolveCx {
            session,
            call_id: format!("env-materialize-{}", uuid::Uuid::now_v7()),
            // Fail fast on locked external backends instead of blocking the `Agents` mailbox
            // on interactive unlock prompts (joint review #3).
            allow_interactive_unlock: false,
        };
        let fetched = resolve_external(payload, cx)
            .await
            .map_err(|e| anyhow::anyhow!("secret resolution failed: {e}"))?;

        // Register all fetched external secret values with the vault scrubber as well.
        if let Some(vault) = &self.vault {
            for placeholder in refs {
                if let Some(val) = fetched.get(placeholder) {
                    vault.remember_external(placeholder, val);
                }
            }
        }

        // Also resolve each unique placeholder individually when a vault handle is present so
        // local/external values are explicitly registered with `remember_external`.
        let mut ref_values: Vec<(String, Zeroizing<String>)> = Vec::new();
        if self.vault.is_some() {
            for placeholder in refs {
                let mut probe = serde_json::Value::String(placeholder.clone());
                if expand_with(&mut probe, &fetched).is_ok()
                    && let Some(val) = probe.as_str()
                    && val != placeholder
                {
                    ref_values.push((placeholder.clone(), Zeroizing::new(val.to_owned())));
                }
            }
        }

        expand_with(payload, &fetched)
            .map_err(|e| anyhow::anyhow!("secret expansion failed: {e}"))?;

        if let Some(vault) = &self.vault {
            for (placeholder, val) in &ref_values {
                vault.remember_external(placeholder, val);
            }
        }

        if tools::secrets::mentions(payload) {
            bail!(
                "one or more secret placeholders could not be expanded (is the secrets vault open?)"
            );
        }

        Ok(())
    }
}

/// Resolve `{{env_file:<filename>}}` tokens in `input` against `config_dir` (§3).
pub fn resolve_env_file_refs(input: &str, config_dir: &Path) -> anyhow::Result<String> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find("{{env_file:") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + "{{env_file:".len()..];
        let Some(end) = after.find("}}") else {
            bail!("unterminated `{{{{env_file:...}}}}` placeholder");
        };
        let filename = after[..end].trim();
        validate_filename(filename).map_err(|e| anyhow::anyhow!("{e}"))?;
        let full = config_dir.join(filename);
        out.push_str(&full.to_string_lossy());
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Materialize `envs` for `session` into `<default_runtime_root>/env/<session>/`.
pub async fn materialize(
    session: SessionId,
    envs: &[&Environment],
) -> anyhow::Result<MaterializedEnv> {
    let root = default_runtime_root();
    materialize_with(&root, session, envs, None).await
}

/// Materialize `envs` for `session` into `<runtime_root>/env/<session>/`, registering
/// expanded secret values with `vault` when supplied.
pub async fn materialize_with(
    runtime_root: &Path,
    session: SessionId,
    envs: &[&Environment],
    vault: Option<&Arc<secrets::Vault>>,
) -> anyhow::Result<MaterializedEnv> {
    let config_dir = session_env_dir(runtime_root, session);
    let expander = ToolsSecretExpander {
        vault: vault.cloned(),
    };
    materialize_in(&config_dir, session, envs, &expander).await
}

/// Materialize `envs` directly into `config_dir` using `expander`.
///
/// Merges multiple active environments in activation order (§5):
/// - `var`, `secret`, `file`: later wins on key/filename clash
/// - `mcp`: union of servers; per-server `env` maps merge in activation order
/// - `{{env_file:<filename>}}` expanded in `var.value` and `mcp.env`
/// - `{{secret:...}}` expanded in `secret.ref`, `file.content`, and `mcp.env`
/// - Files written atomically with mode `0600` (or explicit `file.mode`) inside a `0700` dir.
pub async fn materialize_in(
    config_dir: &Path,
    session: SessionId,
    envs: &[&Environment],
    expander: &dyn SecretExpander,
) -> anyhow::Result<MaterializedEnv> {
    // Reject guard: vm early before touching disk
    let _ = merge_policy(envs)?;

    platform::files::private_dir(config_dir)
        .with_context(|| format!("create private env dir {}", config_dir.display()))?;

    // L2 (§17.4): merge multiple environments with strict collision detection:
    // - Kubeconfigs merge into one file (contexts/clusters/users union; name clash -> error)
    // - AWS config & credentials files merge by INI [section] (duplicate section clash -> error)
    // - Plain vars / secrets / other files: identical values dedup, differing clash -> error
    // - MCP servers union; per-server env maps merge cleanly
    let mut env_vars: BTreeMap<String, String> = BTreeMap::new();
    let mut env_var_owners: BTreeMap<String, String> = BTreeMap::new();
    let mut file_specs: BTreeMap<String, (String, u32)> = BTreeMap::new();
    let mut file_owners: BTreeMap<String, String> = BTreeMap::new();
    let mut kube_sources: Vec<(String, String, u32)> = Vec::new();
    let mut kube_filename: Option<String> = None;
    let mut aws_config_sources: Vec<(String, String, u32)> = Vec::new();
    let mut aws_config_filename: Option<String> = None;
    let mut aws_creds_sources: Vec<(String, String, u32)> = Vec::new();
    let mut aws_creds_filename: Option<String> = None;
    let mut mcp_servers: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut mcp_env_owners: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut unique_refs: BTreeSet<String> = BTreeSet::new();

    for env in envs {
        for prim in &env.primitives {
            match prim {
                Primitive::Var { key, value } => {
                    let resolved = resolve_env_file_refs(value, config_dir)?;
                    for r in
                        scan_secret_placeholders(&resolved).map_err(|e| anyhow::anyhow!("{e}"))?
                    {
                        unique_refs.insert(r);
                    }
                    if let Some(existing) = env_vars.get(key)
                        && existing != &resolved
                    {
                        let prev_owner = env_var_owners
                            .get(key)
                            .map(String::as_str)
                            .unwrap_or("earlier environment");
                        if prev_owner != env.name {
                            bail!(
                                "environment clash on var `{key}` between `{prev_owner}` and `{}`",
                                env.name
                            );
                        }
                    }
                    env_vars.insert(key.clone(), resolved);
                    env_var_owners.insert(key.clone(), env.name.clone());
                }
                Primitive::Secret { key, secret_ref } => {
                    for r in
                        scan_secret_placeholders(secret_ref).map_err(|e| anyhow::anyhow!("{e}"))?
                    {
                        unique_refs.insert(r);
                    }
                    if let Some(existing) = env_vars.get(key)
                        && existing != secret_ref
                    {
                        let prev_owner = env_var_owners
                            .get(key)
                            .map(String::as_str)
                            .unwrap_or("earlier environment");
                        if prev_owner != env.name {
                            bail!(
                                "environment clash on secret var `{key}` between `{prev_owner}` and `{}`",
                                env.name
                            );
                        }
                    }
                    env_vars.insert(key.clone(), secret_ref.clone());
                    env_var_owners.insert(key.clone(), env.name.clone());
                }
                Primitive::File {
                    filename,
                    content,
                    env: env_key,
                    mode,
                } => {
                    validate_filename(filename).map_err(|e| anyhow::anyhow!("{e}"))?;
                    for r in
                        scan_secret_placeholders(content).map_err(|e| anyhow::anyhow!("{e}"))?
                    {
                        unique_refs.insert(r);
                    }
                    let file_mode = mode.unwrap_or(0o600);
                    if env_key.as_deref() == Some("KUBECONFIG") || filename == "kubeconfig" {
                        let target_name = kube_filename
                            .get_or_insert_with(|| filename.clone())
                            .clone();
                        kube_sources.push((env.name.clone(), content.clone(), file_mode));
                        if let Some(k) = env_key {
                            env_vars.insert(
                                k.clone(),
                                config_dir.join(&target_name).to_string_lossy().into_owned(),
                            );
                            env_var_owners.insert(k.clone(), env.name.clone());
                        }
                    } else if env_key.as_deref() == Some("AWS_CONFIG_FILE")
                        || filename == "aws-config"
                        || filename == "aws_config"
                    {
                        let target_name = aws_config_filename
                            .get_or_insert_with(|| filename.clone())
                            .clone();
                        aws_config_sources.push((env.name.clone(), content.clone(), file_mode));
                        if let Some(k) = env_key {
                            env_vars.insert(
                                k.clone(),
                                config_dir.join(&target_name).to_string_lossy().into_owned(),
                            );
                            env_var_owners.insert(k.clone(), env.name.clone());
                        }
                    } else if env_key.as_deref() == Some("AWS_SHARED_CREDENTIALS_FILE")
                        || filename == "aws-credentials"
                        || filename == "aws_credentials"
                    {
                        let target_name = aws_creds_filename
                            .get_or_insert_with(|| filename.clone())
                            .clone();
                        aws_creds_sources.push((env.name.clone(), content.clone(), file_mode));
                        if let Some(k) = env_key {
                            env_vars.insert(
                                k.clone(),
                                config_dir.join(&target_name).to_string_lossy().into_owned(),
                            );
                            env_var_owners.insert(k.clone(), env.name.clone());
                        }
                    } else {
                        if let Some((prev_content, _)) = file_specs.get(filename)
                            && prev_content != content
                            && file_owners.get(filename).map(String::as_str)
                                != Some(env.name.as_str())
                        {
                            let prev_owner = file_owners
                                .get(filename)
                                .map(String::as_str)
                                .unwrap_or("earlier environment");
                            bail!(
                                "environment clash on file `{filename}` between `{prev_owner}` and `{}`",
                                env.name
                            );
                        }
                        file_specs.insert(filename.clone(), (content.clone(), file_mode));
                        file_owners.insert(filename.clone(), env.name.clone());
                        if let Some(k) = env_key {
                            env_vars.insert(
                                k.clone(),
                                config_dir.join(filename).to_string_lossy().into_owned(),
                            );
                            env_var_owners.insert(k.clone(), env.name.clone());
                        }
                    }
                }
                Primitive::Mcp { server, env: map } => {
                    let entry = mcp_servers.entry(server.clone()).or_default();
                    for (k, v) in map {
                        let resolved = resolve_env_file_refs(v, config_dir)?;
                        for r in scan_secret_placeholders(&resolved)
                            .map_err(|e| anyhow::anyhow!("{e}"))?
                        {
                            unique_refs.insert(r);
                        }
                        if let Some(existing) = entry.get(k)
                            && existing != &resolved
                        {
                            let owner_key = (server.clone(), k.clone());
                            let prev_owner = mcp_env_owners
                                .get(&owner_key)
                                .map(String::as_str)
                                .unwrap_or("earlier environment");
                            if prev_owner != env.name {
                                bail!(
                                    "environment clash on mcp `{server}` env `{k}` between `{prev_owner}` and `{}`",
                                    env.name
                                );
                            }
                        }
                        entry.insert(k.clone(), resolved);
                        mcp_env_owners.insert((server.clone(), k.clone()), env.name.clone());
                    }
                }
                Primitive::Path { .. }
                | Primitive::Host { .. }
                | Primitive::Login { .. }
                | Primitive::Socket { .. }
                | Primitive::Keychain {} => {}
            }
        }
    }

    // L2: Merge collected kubeconfigs into one file.
    if let Some(fname) = kube_filename {
        let mode = kube_sources
            .iter()
            .map(|(_, _, m)| *m)
            .min()
            .unwrap_or(0o600);
        let merged = if kube_sources.len() == 1 {
            kube_sources[0].1.clone()
        } else {
            merge_kubeconfigs(&kube_sources)?
        };
        file_specs.insert(fname, (merged, mode));
    }

    // L2: Merge collected AWS config files into one file.
    if let Some(fname) = aws_config_filename {
        let mode = aws_config_sources
            .iter()
            .map(|(_, _, m)| *m)
            .min()
            .unwrap_or(0o600);
        let merged = if aws_config_sources.len() == 1 {
            aws_config_sources[0].1.clone()
        } else {
            merge_ini_configs("AWS config", &aws_config_sources)?
        };
        file_specs.insert(fname, (merged, mode));
    }

    // L2: Merge collected AWS credentials files into one file.
    if let Some(fname) = aws_creds_filename {
        let mode = aws_creds_sources
            .iter()
            .map(|(_, _, m)| *m)
            .min()
            .unwrap_or(0o600);
        let merged = if aws_creds_sources.len() == 1 {
            aws_creds_sources[0].1.clone()
        } else {
            merge_ini_configs("AWS credentials", &aws_creds_sources)?
        };
        file_specs.insert(fname, (merged, mode));
    }

    let secret_refs: Vec<String> = unique_refs.into_iter().collect();

    // Assemble one JSON payload so all placeholders expand in a single atomic resolution pass.
    let file_contents_only: BTreeMap<String, String> = file_specs
        .iter()
        .map(|(k, (content, _))| (k.clone(), content.clone()))
        .collect();
    let mut payload = serde_json::json!({
        "env": env_vars,
        "files": file_contents_only,
        "mcp": mcp_servers,
    });

    expander
        .expand_and_scrub(session, &mut payload, &secret_refs)
        .await?;

    let expanded_env: BTreeMap<String, String> =
        serde_json::from_value(payload["env"].take()).context("decode expanded env map")?;
    let expanded_files: BTreeMap<String, String> =
        serde_json::from_value(payload["files"].take()).context("decode expanded files map")?;
    let expanded_mcp: BTreeMap<String, BTreeMap<String, String>> =
        serde_json::from_value(payload["mcp"].take()).context("decode expanded mcp map")?;

    // Write generated files atomically with mode 0600 (or explicit mode).
    let mut written_files = Vec::with_capacity(expanded_files.len());
    let mut keep_names: BTreeSet<String> = BTreeSet::new();
    for (filename, content) in &expanded_files {
        let mode = file_specs.get(filename).map_or(0o600, |(_, m)| *m);
        let dest = config_dir.join(filename);
        platform::files::write_atomic_with_mode(&dest, content.as_bytes(), Some(mode))
            .with_context(|| format!("write materialized file {}", dest.display()))?;
        written_files.push(dest);
        keep_names.insert(filename.clone());
    }

    // Remove stale materialized files from earlier activations (keep shell-state.json and tmp/).
    if let Ok(entries) = std::fs::read_dir(config_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == "shell-state.json" || name.starts_with('.') || keep_names.contains(name) {
                continue;
            }
            let _ = std::fs::remove_file(&path);
        }
    }

    Ok(MaterializedEnv {
        config_dir: config_dir.to_path_buf(),
        env: expanded_env,
        files: written_files,
        mcp_servers: expanded_mcp,
        secret_refs,
    })
}

/// L2 (§17.4): merge multiple kubeconfig YAML documents into one unified kubeconfig,
/// rejecting duplicate cluster/context/user names with conflicting definitions.
fn merge_kubeconfigs(sources: &[(String, String, u32)]) -> anyhow::Result<String> {
    let mut clusters: Vec<serde_yaml::Value> = Vec::new();
    let mut contexts: Vec<serde_yaml::Value> = Vec::new();
    let mut users: Vec<serde_yaml::Value> = Vec::new();
    let mut seen_clusters: BTreeMap<String, (String, serde_yaml::Value)> = BTreeMap::new();
    let mut seen_contexts: BTreeMap<String, (String, serde_yaml::Value)> = BTreeMap::new();
    let mut seen_users: BTreeMap<String, (String, serde_yaml::Value)> = BTreeMap::new();
    let mut current_context: Option<String> = None;

    for (env_name, raw, _) in sources {
        let doc: serde_yaml::Value = serde_yaml::from_str(raw)
            .with_context(|| format!("parse kubeconfig in environment `{env_name}`"))?;
        if current_context.is_none()
            && let Some(cc) = doc.get("current-context").and_then(|v| v.as_str())
            && !cc.trim().is_empty()
        {
            current_context = Some(cc.to_owned());
        }
        merge_kube_section(
            env_name,
            "cluster",
            doc.get("clusters"),
            &mut seen_clusters,
            &mut clusters,
        )?;
        merge_kube_section(
            env_name,
            "context",
            doc.get("contexts"),
            &mut seen_contexts,
            &mut contexts,
        )?;
        merge_kube_section(
            env_name,
            "user",
            doc.get("users"),
            &mut seen_users,
            &mut users,
        )?;
    }

    let mut map = serde_yaml::Mapping::new();
    map.insert(
        serde_yaml::Value::String("apiVersion".to_owned()),
        serde_yaml::Value::String("v1".to_owned()),
    );
    map.insert(
        serde_yaml::Value::String("kind".to_owned()),
        serde_yaml::Value::String("Config".to_owned()),
    );
    if let Some(cc) = current_context {
        map.insert(
            serde_yaml::Value::String("current-context".to_owned()),
            serde_yaml::Value::String(cc),
        );
    }
    map.insert(
        serde_yaml::Value::String("clusters".to_owned()),
        serde_yaml::Value::Sequence(clusters),
    );
    map.insert(
        serde_yaml::Value::String("contexts".to_owned()),
        serde_yaml::Value::Sequence(contexts),
    );
    map.insert(
        serde_yaml::Value::String("users".to_owned()),
        serde_yaml::Value::Sequence(users),
    );
    serde_yaml::to_string(&serde_yaml::Value::Mapping(map)).context("serialize merged kubeconfig")
}

fn merge_kube_section(
    env_name: &str,
    label: &str,
    section: Option<&serde_yaml::Value>,
    seen: &mut BTreeMap<String, (String, serde_yaml::Value)>,
    out: &mut Vec<serde_yaml::Value>,
) -> anyhow::Result<()> {
    let Some(seq) = section.and_then(|v| v.as_sequence()) else {
        return Ok(());
    };
    for item in seq {
        let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
            out.push(item.clone());
            continue;
        };
        if let Some((prev_env, prev_item)) = seen.get(name) {
            if prev_item != item {
                bail!(
                    "kubeconfig merge clash: duplicate {label} `{name}` between `{prev_env}` and `{env_name}`"
                );
            }
        } else {
            seen.insert(name.to_owned(), (env_name.to_owned(), item.clone()));
            out.push(item.clone());
        }
    }
    Ok(())
}

/// L2 (§17.4): merge multiple INI config/credentials files (AWS config / AWS credentials)
/// by `[section]` header, rejecting duplicate section names with conflicting bodies.
fn merge_ini_configs(label: &str, sources: &[(String, String, u32)]) -> anyhow::Result<String> {
    let mut order: Vec<String> = Vec::new();
    let mut sections: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();

    for (env_name, raw, _) in sources {
        let parsed = parse_ini_sections(raw);
        for (header, body_lines) in parsed {
            if let Some((prev_env, prev_lines)) = sections.get(&header) {
                if prev_lines != &body_lines {
                    bail!(
                        "{label} merge clash: duplicate section `[{header}]` between `{prev_env}` and `{env_name}`"
                    );
                }
            } else {
                order.push(header.clone());
                sections.insert(header, (env_name.clone(), body_lines));
            }
        }
    }

    let mut out = String::new();
    for header in order {
        if let Some((_, lines)) = sections.get(&header) {
            out.push('[');
            out.push_str(&header);
            out.push_str("]\n");
            for l in lines {
                out.push_str(l);
                out.push('\n');
            }
            out.push('\n');
        }
    }
    Ok(out)
}

fn parse_ini_sections(raw: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    let mut current: Option<(String, Vec<String>)> = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if let Some(prev) = current.take() {
                out.push(prev);
            }
            let header = trimmed[1..trimmed.len() - 1].trim().to_owned();
            current = Some((header, Vec::new()));
        } else if let Some((_, ref mut body)) = current {
            body.push(trimmed.to_owned());
        }
    }
    if let Some(last) = current {
        out.push(last);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::model::{EnvColor, EnvPolicy, EnvStatus};

    struct MapSecretExpander {
        secrets: BTreeMap<String, String>,
        scrubbed: Mutex<Vec<(String, String)>>,
    }

    impl MapSecretExpander {
        fn new(pairs: &[(&str, &str)]) -> Self {
            Self {
                secrets: pairs
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
                scrubbed: Mutex::new(Vec::new()),
            }
        }

        fn replace_in_value(&self, v: &mut serde_json::Value) {
            match v {
                serde_json::Value::String(s) => {
                    for (ph, val) in &self.secrets {
                        if s.contains(ph) {
                            *s = s.replace(ph, val);
                        }
                    }
                }
                serde_json::Value::Array(arr) => {
                    for item in arr {
                        self.replace_in_value(item);
                    }
                }
                serde_json::Value::Object(map) => {
                    for item in map.values_mut() {
                        self.replace_in_value(item);
                    }
                }
                _ => {}
            }
        }
    }

    #[async_trait::async_trait]
    impl SecretExpander for MapSecretExpander {
        async fn expand_and_scrub(
            &self,
            _session: SessionId,
            payload: &mut serde_json::Value,
            refs: &[String],
        ) -> anyhow::Result<()> {
            let mut log = self.scrubbed.lock().unwrap();
            for r in refs {
                let val = self
                    .secrets
                    .get(r)
                    .ok_or_else(|| anyhow::anyhow!("missing test secret {r}"))?;
                log.push((r.clone(), val.clone()));
            }
            self.replace_in_value(payload);
            Ok(())
        }
    }

    #[tokio::test]
    async fn materialize_merges_envs_expands_secrets_and_sets_0600() {
        let tmp = tempfile::tempdir().unwrap();
        let session = SessionId::new();
        let config_dir = session_env_dir(tmp.path(), session);

        let env_a = Environment {
            name: "env-a".to_owned(),
            title: "Env A".to_owned(),
            parent: crate::model::default_parent(),
            color: EnvColor::Blue,
            status: EnvStatus::Approved,
            created_by: "human".to_owned(),
            primitives: vec![
                Primitive::Var {
                    key: "SHARED".to_owned(),
                    value: "same-value".to_owned(),
                },
                Primitive::Var {
                    key: "ONLY_A".to_owned(),
                    value: "a".to_owned(),
                },
                Primitive::File {
                    filename: "kubeconfig".to_owned(),
                    content: "apiVersion: v1\nkind: Config\ncurrent-context: ctx-a\nclusters:\n  - name: cl-a\n    cluster: { server: https://a.eks.internal }\ncontexts:\n  - name: ctx-a\n    context: { cluster: cl-a, user: u-a }\nusers:\n  - name: u-a\n    user: { token: \"{{secret:eks-tok}}\" }\n".to_owned(),
                    env: Some("KUBECONFIG".to_owned()),
                    mode: None,
                },
                Primitive::Path {
                    glob: "~/a/**".to_owned(),
                    access: PathAccess::Read,
                },
                Primitive::Host {
                    rule: "*.amazonaws.com:443".to_owned(),
                },
                Primitive::Mcp {
                    server: "kubernetes".to_owned(),
                    env: BTreeMap::from([
                        ("KUBECONFIG".to_owned(), "{{env_file:kubeconfig}}".to_owned()),
                        ("STAGE".to_owned(), "shared".to_owned()),
                    ]),
                },
            ],
            policy: EnvPolicy {
                rules: PolicyRules::AskWrites,
                fence: Fence::Open,
                guard: GuardMode::Off,
                auto_off: None,
                inherit_to_subagents: false,
                ..Default::default()
            },
            checks: None,
            revision: 0,
            approved_revision: None,
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        };

        let env_b = Environment {
            name: "env-b".to_owned(),
            title: "Env B".to_owned(),
            parent: crate::model::default_parent(),
            color: EnvColor::Orange,
            status: EnvStatus::Approved,
            created_by: "human".to_owned(),
            primitives: vec![
                Primitive::Var {
                    key: "SHARED".to_owned(),
                    value: "same-value".to_owned(),
                },
                Primitive::Secret {
                    key: "DD_API_KEY".to_owned(),
                    secret_ref: "{{secret:bw/ops/dd#api_key}}".to_owned(),
                },
                Primitive::File {
                    filename: "kubeconfig".to_owned(),
                    content: "apiVersion: v1\nkind: Config\ncurrent-context: ctx-b\nclusters:\n  - name: cl-b\n    cluster: { server: https://b.eks.internal }\ncontexts:\n  - name: ctx-b\n    context: { cluster: cl-b, user: u-b }\nusers:\n  - name: u-b\n    user: { token: \"{{secret:eks-tok}}\" }\n".to_owned(),
                    env: Some("KUBECONFIG".to_owned()),
                    mode: None,
                },
                Primitive::Path {
                    glob: "~/b/**".to_owned(),
                    access: PathAccess::Readwrite,
                },
                Primitive::Host {
                    rule: "!sts.gov-east-1.amazonaws.com".to_owned(),
                },
                Primitive::Mcp {
                    server: "kubernetes".to_owned(),
                    env: BTreeMap::from([
                        ("STAGE".to_owned(), "shared".to_owned()),
                        ("REGION".to_owned(), "us-east-1".to_owned()),
                    ]),
                },
                Primitive::Mcp {
                    server: "datadog".to_owned(),
                    env: BTreeMap::from([(
                        "DD_API_KEY".to_owned(),
                        "{{secret:bw/ops/dd#api_key}}".to_owned(),
                    )]),
                },
            ],
            policy: EnvPolicy {
                rules: PolicyRules::AskAll,
                fence: Fence::Standard,
                guard: GuardMode::Sandboxed,
                auto_off: Some("30m".to_owned()),
                inherit_to_subagents: true,
                ..Default::default()
            },
            checks: None,
            revision: 0,
            approved_revision: None,
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        };

        let expander = MapSecretExpander::new(&[
            ("{{secret:eks-tok}}", "bearer-secret-12345678"),
            ("{{secret:bw/ops/dd#api_key}}", "dd-key-abcdefghij"),
        ]);

        let mat = materialize_in(&config_dir, session, &[&env_a, &env_b], &expander)
            .await
            .expect("materialize");

        assert_eq!(
            mat.env.get("SHARED").map(String::as_str),
            Some("same-value")
        );
        assert_eq!(mat.env.get("ONLY_A").map(String::as_str), Some("a"));
        assert_eq!(
            mat.env.get("DD_API_KEY").map(String::as_str),
            Some("dd-key-abcdefghij")
        );
        // Merged kubeconfig has both ctx-a and ctx-b in one file with expanded secret
        let expected_kube = config_dir.join("kubeconfig");
        assert_eq!(
            mat.env.get("KUBECONFIG").map(String::as_str),
            Some(expected_kube.to_string_lossy().as_ref())
        );
        assert_eq!(mat.files, vec![expected_kube.clone()]);
        let kube_text = std::fs::read_to_string(&expected_kube).unwrap();
        assert!(
            kube_text.contains("ctx-a") && kube_text.contains("ctx-b"),
            "{kube_text}"
        );
        assert!(kube_text.contains("bearer-secret-12345678"), "{kube_text}");

        // Mode 0600 on Unix
        #[cfg(unix)]
        {
            let mode = platform::files::file_mode(&expected_kube).unwrap().unwrap();
            assert_eq!(mode, 0o600);
        }

        // MCP union + merge + {{env_file:...}} + {{secret:...}} expansion
        let k8s_env = mat.mcp_servers.get("kubernetes").expect("k8s mcp");
        assert_eq!(
            k8s_env.get("KUBECONFIG").map(String::as_str),
            Some(expected_kube.to_string_lossy().as_ref())
        );
        assert_eq!(k8s_env.get("STAGE").map(String::as_str), Some("shared"));
        assert_eq!(k8s_env.get("REGION").map(String::as_str), Some("us-east-1"));
        assert_eq!(
            mat.mcp_servers
                .get("datadog")
                .and_then(|m| m.get("DD_API_KEY"))
                .map(String::as_str),
            Some("dd-key-abcdefghij")
        );

        // Both secret refs tracked & registered for scrubbing
        assert_eq!(mat.secret_refs.len(), 2);
        assert_eq!(expander.scrubbed.lock().unwrap().len(), 2);

        // Strictest policy + fence wins + union of grants
        let merged = merge_policy(&[&env_a, &env_b]).unwrap();
        assert_eq!(merged.rules, PolicyRules::AskAll);
        assert_eq!(merged.rules_env.as_deref(), Some("env-b"));
        assert_eq!(merged.fence, Fence::Standard);
        assert_eq!(merged.guard, GuardMode::Sandboxed);
        assert_eq!(merged.paths.len(), 2);
        assert_eq!(merged.host_rules.len(), 2);
    }

    #[tokio::test]
    async fn l2_merge_rejects_var_kubeconfig_and_aws_profile_clashes() {
        let tmp = tempfile::tempdir().unwrap();
        let session = SessionId::new();
        let config_dir = session_env_dir(tmp.path(), session);
        let expander = MapSecretExpander::new(&[]);

        let make_env = |name: &str, prims: Vec<Primitive>| Environment {
            name: name.to_owned(),
            title: name.to_owned(),
            parent: crate::model::default_parent(),
            color: EnvColor::Neutral,
            status: EnvStatus::Approved,
            created_by: "human".to_owned(),
            primitives: prims,
            policy: EnvPolicy::default(),
            checks: None,
            revision: 1,
            approved_revision: Some(1),
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        };

        // 1. Plain var clash -> error
        let a = make_env(
            "a",
            vec![Primitive::Var {
                key: "STAGE".into(),
                value: "dev".into(),
            }],
        );
        let b = make_env(
            "b",
            vec![Primitive::Var {
                key: "STAGE".into(),
                value: "prod".into(),
            }],
        );
        let err = materialize_in(&config_dir, session, &[&a, &b], &expander)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("STAGE") && err.contains("clash"), "{err}");

        // 2. Kubeconfig context clash -> error
        let ka = make_env(
            "ka",
            vec![Primitive::File {
                filename: "kubeconfig".into(),
                content: "apiVersion: v1\nkind: Config\ncontexts:\n  - name: shared\n    context: { cluster: a, user: ua }\n".into(),
                env: Some("KUBECONFIG".into()),
                mode: None,
            }],
        );
        let kb = make_env(
            "kb",
            vec![Primitive::File {
                filename: "kubeconfig".into(),
                content: "apiVersion: v1\nkind: Config\ncontexts:\n  - name: shared\n    context: { cluster: b, user: ub }\n".into(),
                env: Some("KUBECONFIG".into()),
                mode: None,
            }],
        );
        let err = materialize_in(&config_dir, session, &[&ka, &kb], &expander)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("kubeconfig") && err.contains("shared"),
            "{err}"
        );

        // 3. AWS config merge succeeds for distinct profiles, fails on colliding profile
        let aa = make_env(
            "aa",
            vec![Primitive::File {
                filename: "aws-config".into(),
                content: "[profile dev]\nregion = us-east-1\n".into(),
                env: Some("AWS_CONFIG_FILE".into()),
                mode: None,
            }],
        );
        let ab = make_env(
            "ab",
            vec![Primitive::File {
                filename: "aws-config".into(),
                content: "[profile prod]\nregion = us-west-2\n".into(),
                env: Some("AWS_CONFIG_FILE".into()),
                mode: None,
            }],
        );
        let ok = materialize_in(&config_dir, session, &[&aa, &ab], &expander)
            .await
            .expect("distinct AWS profiles merge");
        let merged_aws = std::fs::read_to_string(ok.env.get("AWS_CONFIG_FILE").unwrap()).unwrap();
        assert!(merged_aws.contains("[profile dev]") && merged_aws.contains("[profile prod]"));

        let ac = make_env(
            "ac",
            vec![Primitive::File {
                filename: "aws-config".into(),
                content: "[profile dev]\nregion = eu-west-1\n".into(),
                env: Some("AWS_CONFIG_FILE".into()),
                mode: None,
            }],
        );
        let err = materialize_in(&config_dir, session, &[&aa, &ac], &expander)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("profile dev") && err.contains("clash"),
            "{err}"
        );
    }

    #[test]
    fn compute_deny_paths_subtracts_kept_grants_and_always_denies_data_dir() {
        let home = Path::new("/Users/ops");
        let data_dir = Path::new("/Users/ops/.theuth");
        let env = Environment {
            name: "acme-dev".to_owned(),
            title: "Acme Dev".to_owned(),
            parent: crate::model::default_parent(),
            color: EnvColor::Blue,
            status: EnvStatus::Approved,
            created_by: "human".to_owned(),
            primitives: vec![Primitive::Path {
                glob: "~/.aws/sso/cache/**".to_owned(),
                access: PathAccess::Readwrite,
            }],
            policy: EnvPolicy::default(),
            checks: None,
            revision: 1,
            approved_revision: Some(1),
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        };
        let inv = MachineInventory {
            engine: "eng-1".to_owned(),
            scanned_at_ms: 1,
            items: vec![crate::model::InventoryItem {
                kind: "ssh_key".to_owned(),
                name: "id_ed25519".to_owned(),
                detail: "ed25519".to_owned(),
                paths: vec!["~/.ssh/id_ed25519".to_owned()],
            }],
        };
        let denied = compute_deny_paths_with_home(&[&env], Some(&inv), data_dir, Some(home));
        assert!(denied.contains(&PathBuf::from("/Users/ops/.theuth")));
        assert!(denied.contains(&PathBuf::from("/Users/ops/.ssh/id_ed25519")));
        assert!(denied.contains(&PathBuf::from("/Users/ops/.aws/credentials")));
        assert!(!denied.contains(&PathBuf::from("/Users/ops/.aws/sso/cache")));
        // M5: `~/.ssh/id_*` must NEVER collapse to `~/.ssh` (which would block config/known_hosts).
        assert!(
            !denied.contains(&PathBuf::from("/Users/ops/.ssh")),
            "deny_paths must not collapse ~/.ssh/id_* to ~/.ssh: {denied:?}"
        );
        assert!(denied.contains(&PathBuf::from("/Users/ops/.ssh/id_*")));
    }

    #[test]
    fn m5_compute_deny_paths_keeps_ssh_config_and_known_hosts_while_denying_id_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let ssh_dir = home.join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::write(ssh_dir.join("config"), "Host *\n").unwrap();
        std::fs::write(ssh_dir.join("known_hosts"), "github.com ssh-ed25519 AAA\n").unwrap();
        std::fs::write(ssh_dir.join("id_custom"), "dummy").unwrap();
        std::fs::write(ssh_dir.join("id_custom.pub"), "ssh-ed25519 AAAA").unwrap();

        let env = Environment {
            name: "ssh-test".to_owned(),
            title: "SSH Test".to_owned(),
            parent: crate::model::default_parent(),
            color: EnvColor::Blue,
            status: EnvStatus::Approved,
            created_by: "human".to_owned(),
            primitives: Vec::new(),
            policy: EnvPolicy::default(),
            checks: None,
            revision: 1,
            approved_revision: Some(1),
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        };
        let denied = compute_deny_paths_with_home(&[&env], None, &home.join(".theuth"), Some(home));
        assert!(!denied.contains(&ssh_dir));
        assert!(!denied.contains(&ssh_dir.join("config")));
        assert!(!denied.contains(&ssh_dir.join("known_hosts")));
        assert!(!denied.contains(&ssh_dir.join("id_custom.pub")));
        assert!(denied.contains(&ssh_dir.join("id_custom")));
        assert!(denied.contains(&ssh_dir.join("id_*")));
    }

    #[tokio::test]
    async fn m5_var_secret_placeholders_are_scanned_and_mcp_env_clashes_fail() {
        let tmp = tempfile::tempdir().unwrap();
        let session = SessionId::new();
        let config_dir = session_env_dir(tmp.path(), session);

        // 1. Primitive::Var containing a secret placeholder is scanned into secret_refs and expanded/scrubbed.
        let env_var_sec = Environment {
            name: "var-sec".to_owned(),
            title: "Var Sec".to_owned(),
            parent: crate::model::default_parent(),
            color: EnvColor::Neutral,
            status: EnvStatus::Approved,
            created_by: "human".to_owned(),
            primitives: vec![Primitive::Var {
                key: "SNEAKY".to_owned(),
                value: "prefix-{{secret:my-secret}}".to_owned(),
            }],
            policy: EnvPolicy::default(),
            checks: None,
            revision: 1,
            approved_revision: Some(1),
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        };
        let expander = MapSecretExpander::new(&[("{{secret:my-secret}}", "real-secret-val")]);
        let mat = materialize_in(&config_dir, session, &[&env_var_sec], &expander)
            .await
            .unwrap();
        assert_eq!(mat.secret_refs, vec!["{{secret:my-secret}}".to_owned()]);
        assert_eq!(
            mat.env.get("SNEAKY").map(String::as_str),
            Some("prefix-real-secret-val")
        );
        assert_eq!(expander.scrubbed.lock().unwrap().len(), 1);

        // 2. Conflicting MCP env key values across two envs fail with collision error.
        let mcp_a = Environment {
            name: "mcp-a".to_owned(),
            title: "MCP A".to_owned(),
            parent: crate::model::default_parent(),
            color: EnvColor::Blue,
            status: EnvStatus::Approved,
            created_by: "human".to_owned(),
            primitives: vec![Primitive::Mcp {
                server: "kubernetes".to_owned(),
                env: BTreeMap::from([("NAMESPACE".to_owned(), "dev".to_owned())]),
            }],
            policy: EnvPolicy::default(),
            checks: None,
            revision: 1,
            approved_revision: Some(1),
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        };
        let mcp_b = Environment {
            name: "mcp-b".to_owned(),
            title: "MCP B".to_owned(),
            parent: crate::model::default_parent(),
            color: EnvColor::Orange,
            status: EnvStatus::Approved,
            created_by: "human".to_owned(),
            primitives: vec![Primitive::Mcp {
                server: "kubernetes".to_owned(),
                env: BTreeMap::from([("NAMESPACE".to_owned(), "prod".to_owned())]),
            }],
            policy: EnvPolicy::default(),
            checks: None,
            revision: 1,
            approved_revision: Some(1),
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        };
        let err = materialize_in(
            &config_dir,
            session,
            &[&mcp_a, &mcp_b],
            &MapSecretExpander::new(&[]),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("kubernetes") && err.contains("NAMESPACE") && err.contains("clash"),
            "{err}"
        );
    }

    #[test]
    fn effective_confinement_reports_sandboxed_and_hidden_paths_for_open_k8s_and_off_for_machine() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let data_dir = home.join(".theuth-test-data");

        // k8s-rwx-like env: fence open, stored guard: off, two kube paths kept.
        let k8s_rwx = Environment {
            name: "k8s-rwx".to_owned(),
            title: "K8s RWX".to_owned(),
            parent: crate::model::default_parent(),
            color: EnvColor::Blue,
            status: EnvStatus::Approved,
            created_by: "human".to_owned(),
            primitives: vec![
                Primitive::Path {
                    glob: "~/.kube/config".to_owned(),
                    access: PathAccess::Read,
                },
                Primitive::Path {
                    glob: "~/.kube/rwx/**".to_owned(),
                    access: PathAccess::Read,
                },
            ],
            policy: EnvPolicy {
                fence: Fence::Open,
                guard: GuardMode::Off,
                ..EnvPolicy::default()
            },
            checks: None,
            revision: 1,
            approved_revision: Some(1),
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        };
        let inv = MachineInventory {
            engine: "mac-test".to_owned(),
            scanned_at_ms: 1_700_000_000_000,
            items: vec![
                crate::model::InventoryItem {
                    kind: "kube_context".to_owned(),
                    name: "rwx".to_owned(),
                    detail: String::new(),
                    paths: vec![
                        "~/.kube/config".to_owned(),
                        "~/.kube/rwx/cluster.yaml".to_owned(),
                    ],
                },
                crate::model::InventoryItem {
                    kind: "gcloud_config".to_owned(),
                    name: "work".to_owned(),
                    detail: String::new(),
                    paths: vec!["~/.config/gcloud".to_owned()],
                },
            ],
        };

        let (guard, hidden) =
            compute_effective_confinement(&k8s_rwx, Some(&inv), &data_dir, Some(home));
        assert_eq!(guard, GuardMode::Sandboxed);
        assert!(
            hidden.iter().any(|p| p == "~/.config/gcloud"),
            "gcloud must be hidden in home-relative form: {hidden:?}"
        );
        assert!(
            hidden.iter().any(|p| p == THEUTH_DATA_DISPLAY_LABEL),
            "theuth data dir must be shown as '{THEUTH_DATA_DISPLAY_LABEL}': {hidden:?}"
        );
        assert!(
            !hidden.iter().any(|p| p == "~/.kube/config"),
            "kept kube path must not appear in hidden_paths: {hidden:?}"
        );
        assert!(
            !hidden.iter().any(|p| p.contains(".theuth-test-data")),
            "raw data_dir path must be replaced by '{THEUTH_DATA_DISPLAY_LABEL}': {hidden:?}"
        );

        // Machine environment always reports Off and no hidden paths.
        let machine = Environment::synthesized_machine();
        let (machine_guard, machine_hidden) =
            compute_effective_confinement(&machine, Some(&inv), &data_dir, Some(home));
        assert_eq!(machine_guard, GuardMode::Off);
        assert!(
            machine_hidden.is_empty(),
            "machine must hide nothing: {machine_hidden:?}"
        );
    }
}
