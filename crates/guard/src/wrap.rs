//! [`GuardSpawnWrap`]: implements [`tools::spawn_wrap::SpawnWrap`] for guarded sessions.
//!
//! ## Per-fence runtime behavior (design doc 232 §20.2, §20.3, §23.3)
//! - **`open`**: filesystem denies (`deny_paths`), no session proxy (`proxy_url() == None`),
//!   no relays, unrestricted network.
//! - **`standard`**: filesystem denies (`deny_paths`), per-session filtering proxy (public
//!   internet allowed, private/LAN/tailnet denied unless listed, cloud metadata always
//!   denied), plus per-session loopback TCP relays (`127.0.0.1:N`) for exact `host:port`
//!   rules.
//! - **`strict`**: allow-list filesystem (`nono`), per-session filtering proxy (rules only),
//!   plus per-session loopback TCP relays (`127.0.0.1:N`) for exact `host:port` rules;
//!   non-loopback CIDR `:port` rules emit a `port-wide` diagnostic warning.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use access_rules::Fence;
use anyhow::Context;
use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use runtime::SessionId;
use tools::spawn_wrap::{
    GuardPathGrant, GuardProfile, RelayInfo, SpawnSpec, SpawnWrap, WrappedCommand,
};

use crate::exec::ensure_guard_supported_for_fence;
use crate::policy::{
    DirectAllow, GuardPolicy, POLICY_VERSION, collect_ca_bundle_paths, default_data_dir,
    default_guard_policies_dir, protected_paths,
};
use crate::portable::parse_profile_fence;
use crate::proxy::{HostResolver, SessionProxy, SystemResolver, UpstreamProxy};
use crate::relay::SessionRelays;
use crate::rules::HostRuleSet;
use crate::shell_state::{ShellState, build_shell_script_excluding, is_excluded_var};

/// Retained constant for back-compat; relays now resolve DNS per connection instead of
/// caching IP allows at spawn time (§23.3).
pub const DNS_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// Expansion variables captured into [`GuardPolicy::env_vars`] so `t guard-exec`
/// can resolve `$SSH_AUTH_SOCK`, Linux D-Bus session sockets, and `$TMPDIR`.
const CAPTURED_EXPANSION_VARS: &[&str] = &[
    "SSH_AUTH_SOCK",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_RUNTIME_DIR",
    "TMPDIR",
];

struct SessionGuard {
    profile: RwLock<GuardProfile>,
    fence: RwLock<Fence>,
    rules: Arc<RwLock<HostRuleSet>>,
    direct_allows: RwLock<Vec<DirectAllow>>,
    diagnostics: RwLock<Vec<String>>,
    proxy: Mutex<Option<SessionProxy>>,
    relays: SessionRelays,
}

impl SessionGuard {
    fn shutdown(&self) {
        self.relays.shutdown();
        if let Some(proxy) = self.proxy.lock().take() {
            proxy.shutdown();
        }
    }

    fn proxy_port(&self) -> Option<u16> {
        self.proxy.lock().as_ref().map(SessionProxy::port)
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Implements [`SpawnWrap`] using per-session [`SessionProxy`] instances, loopback TCP
/// [`SessionRelays`], and `t guard-exec --policy <file> -- <cmd...>` trampolines.
pub struct GuardSpawnWrap {
    sessions: RwLock<HashMap<SessionId, Arc<SessionGuard>>>,
    /// Optional override for the trampoline binary path (defaults to `std::env::current_exe()`).
    trampoline_bin: Option<PathBuf>,
    /// Optional override for the daemon-private policy directory (defaults to `<runtime>/guard-policies/`).
    policy_dir: Option<PathBuf>,
    /// DNS resolver used by session proxies and per-connection relay checks.
    resolver: Arc<dyn HostResolver>,
    /// Retained for API compatibility with [`Self::with_resolver`].
    _dns_refresh_interval: Duration,
}

impl Default for GuardSpawnWrap {
    fn default() -> Self {
        Self::new()
    }
}

impl GuardSpawnWrap {
    /// Create a new [`GuardSpawnWrap`] using the current executable as the `t guard-exec` trampoline.
    #[must_use]
    pub fn new() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            trampoline_bin: None,
            policy_dir: None,
            resolver: Arc::new(SystemResolver),
            _dns_refresh_interval: DNS_REFRESH_INTERVAL,
        }
    }

    /// Create a [`GuardSpawnWrap`] with an explicit trampoline binary path (useful in tests).
    #[must_use]
    pub fn with_trampoline_bin(trampoline_bin: PathBuf) -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            trampoline_bin: Some(trampoline_bin),
            policy_dir: None,
            resolver: Arc::new(SystemResolver),
            _dns_refresh_interval: DNS_REFRESH_INTERVAL,
        }
    }

    /// Override the daemon-private policy directory (useful in tests).
    #[must_use]
    pub fn with_policy_dir(mut self, policy_dir: PathBuf) -> Self {
        self.policy_dir = Some(policy_dir);
        self
    }

    /// Override the [`HostResolver`] (useful in tests).
    #[must_use]
    pub fn with_resolver(
        mut self,
        resolver: Arc<dyn HostResolver>,
        dns_refresh_interval: Duration,
    ) -> Self {
        self.resolver = resolver;
        self._dns_refresh_interval = dns_refresh_interval;
        self
    }

    /// Return the active loopback proxy port for `session`, if guarded with `fence >= standard`.
    #[must_use]
    pub fn proxy_port(&self, session: SessionId) -> Option<u16> {
        self.sessions
            .read()
            .get(&session)
            .and_then(|g| g.proxy_port())
    }

    /// Return the current compiled non-relay direct kernel allows for `session`, if guarded.
    #[must_use]
    pub fn direct_allows(&self, session: SessionId) -> Option<Vec<DirectAllow>> {
        self.sessions
            .read()
            .get(&session)
            .map(|g| g.direct_allows.read().clone())
    }

    /// Return enforcement diagnostics for `session` (e.g. `port-wide` fallback warnings or
    /// Linux userns-fallback notices).
    #[must_use]
    pub fn diagnostics(&self, session: SessionId) -> Vec<String> {
        self.sessions
            .read()
            .get(&session)
            .map(|g| g.diagnostics.read().clone())
            .unwrap_or_default()
    }

    /// Tear down every active session proxy and relay (called on daemon shutdown).
    pub async fn clear_all(&self) {
        let drained: Vec<Arc<SessionGuard>> = {
            let mut map = self.sessions.write();
            map.drain().map(|(_, v)| v).collect()
        };
        for guard in drained {
            guard.shutdown();
        }
    }

    fn resolve_trampoline(&self) -> anyhow::Result<PathBuf> {
        if let Some(bin) = &self.trampoline_bin {
            return Ok(bin.clone());
        }
        std::env::current_exe().context("resolve current executable for guard-exec trampoline")
    }

    fn resolve_policy_dir(&self) -> PathBuf {
        self.policy_dir
            .clone()
            .unwrap_or_else(default_guard_policies_dir)
    }

    fn wrap_inner(
        &self,
        spec: SpawnSpec,
        policy_cwd: PathBuf,
        policy_env: &BTreeMap<String, String>,
        shell_state_file: Option<PathBuf>,
    ) -> anyhow::Result<WrappedCommand> {
        let guard = self
            .sessions
            .read()
            .get(&spec.session)
            .cloned()
            .ok_or_else(|| {
                anyhow::anyhow!("session {} is not configured for guard mode", spec.session)
            })?;

        let fence = *guard.fence.read();
        ensure_guard_supported_for_fence(fence)?;

        let profile = guard.profile.read().clone();
        let direct_allows = guard.direct_allows.read().clone();
        let proxy_port = guard.proxy_port();
        let relay_ports = guard.relays.local_ports();
        let relay_env = guard.relays.env_vars();

        let tmp_dir = profile.config_dir.join("tmp");
        platform::files::private_dir(&profile.config_dir)
            .with_context(|| format!("ensure config_dir {}", profile.config_dir.display()))?;
        platform::files::private_dir(&tmp_dir)
            .with_context(|| format!("ensure session tmp dir {}", tmp_dir.display()))?;

        let effective_policy_cwd = if policy_cwd.as_os_str().is_empty() {
            profile.cwd.clone()
        } else {
            policy_cwd
        };

        // B1: derive PATH, CA bundle paths, expansion vars, and HOME ONLY from daemon-owned
        // profile/overlay env (falling back to daemon process env) — never from child-writable
        // shell-state.json.
        let path_env = policy_env
            .get("PATH")
            .cloned()
            .or_else(|| std::env::var("PATH").ok());

        // B7: capture CA bundle paths from trusted policy_env (fallback daemon process env).
        let ca_paths = collect_ca_bundle_paths(policy_env);

        // B7: write short-lived policy file into `<runtime>/guard-policies/` (0700 dir, 0600 file),
        // completely outside the child-readable session `config_dir`.
        let policy_dir = self.resolve_policy_dir();

        // Capture expansion variables (e.g. SSH_AUTH_SOCK, DBUS_SESSION_BUS_ADDRESS) for t guard-exec.
        let mut env_vars = capture_expansion_env(policy_env);
        env_vars.insert("TMPDIR".to_string(), tmp_dir.to_string_lossy().into_owned());

        // B9: keep real HOME string (never rewrite HOME to a temp/config dir).
        let real_home = policy_env
            .get("HOME")
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .or_else(dirs::home_dir);

        // 232 (owner decision 2026-12-04): scope per-env sockets and materialized file directories
        // strictly to `spec.requested_envs` when a session overlay with per-env metadata exists.
        let (scoped_sockets, mut scoped_deny_paths) =
            match tools::spawn_wrap::cached_session_overlay(spec.session) {
                Some(ov) if !ov.per_env.is_empty() => {
                    let socks = ov.sockets_for_names(&spec.requested_envs);
                    let mut denies = profile.deny_paths;
                    for dir in ov.unrequested_env_dirs(&spec.requested_envs) {
                        if !denies.contains(&dir) {
                            denies.push(dir);
                        }
                    }
                    (socks, denies)
                }
                _ => (profile.sockets, profile.deny_paths),
            };
        scoped_deny_paths.sort();
        scoped_deny_paths.dedup();

        let mut policy = GuardPolicy {
            version: POLICY_VERSION,
            session: spec.session,
            env_names: profile.env_names,
            config_dir: profile.config_dir.clone(),
            cwd: effective_policy_cwd,
            tmp_dir: Some(tmp_dir.clone()),
            shell_state_file,
            read_only: profile.read_only,
            is_pty: spec.is_pty,
            fence,
            deny_paths: scoped_deny_paths,
            relay_ports,
            paths: profile.paths,
            presets: profile.presets,
            sockets: scoped_sockets,
            keychain: profile.keychain,
            allow_listen: profile.allow_listen,
            direct_allows,
            ca_paths,
            env_vars,
            proxy_port,
            path_env,
            data_dir: default_data_dir(),
            home_dir: real_home.clone(),
        };
        policy.set_policy_dir(&policy_dir);

        let policy_path = policy_dir.join(format!("guard-policy-{}.json", uuid::Uuid::now_v7()));
        policy.write_private(&policy_path)?;

        let trampoline = self.resolve_trampoline()?;

        let mut args = Vec::with_capacity(5 + spec.args.len());
        args.push("guard-exec".to_string());
        args.push("--policy".to_string());
        args.push(policy_path.to_string_lossy().into_owned());
        args.push("--".to_string());
        args.push(spec.program.to_string_lossy().into_owned());
        args.extend(spec.args);

        let mut env = spec.env;
        if let Some(port) = proxy_port {
            inject_proxy_env(&mut env, port);
        }
        for (k, v) in relay_env {
            env.insert(k, v);
        }
        env.insert("TMPDIR".to_string(), tmp_dir.to_string_lossy().into_owned());
        // B9: disable shell history writes under guarded sessions while preserving real HOME.
        env.insert("HISTFILE".to_string(), "/dev/null".to_string());
        if let Some(home) = real_home {
            env.insert("HOME".to_string(), home.to_string_lossy().into_owned());
        }

        Ok(WrappedCommand {
            program: trampoline,
            args,
            env,
            policy_file: Some(policy_path),
        })
    }
}

fn capture_expansion_env(spawn_env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for &key in CAPTURED_EXPANSION_VARS {
        let val = match spawn_env.get(key) {
            Some(v) if !v.trim().is_empty() => Some(v.clone()),
            Some(_) => None,
            None => std::env::var(key).ok().filter(|v| !v.trim().is_empty()),
        };
        if let Some(v) = val {
            out.insert(key.to_string(), v);
        }
    }
    out
}

fn compute_session_diagnostics(fence: Fence, direct_allows: &[DirectAllow]) -> Vec<String> {
    let mut diags = Vec::new();
    if fence == Fence::Strict {
        for entry in direct_allows {
            if !entry.loopback && entry.port != 0 {
                diags.push(format!(
                    "port-wide: non-loopback {} requires port-wide outbound *:{} in strict fence",
                    entry.target, entry.port
                ));
            }
        }
    } else if let Some(d) = linux_userns_diagnostic() {
        diags.push(d);
    }
    diags
}

/// Linux user-namespace diagnostic for [`compute_session_diagnostics`]; `linux_ns` (and `nono`) are Unix-only.
#[cfg(unix)]
fn linux_userns_diagnostic() -> Option<String> {
    crate::linux_ns::probe_linux_userns_diagnostic()
}

#[cfg(not(unix))]
fn linux_userns_diagnostic() -> Option<String> {
    None
}

/// Inject `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` (both upper and lower case).
///
/// Sets `ALL_PROXY=socks5h://127.0.0.1:<port>` so SOCKS5-aware clients route DNS through the
/// session proxy as well (232 §17.2 B4).
pub fn inject_proxy_env(env: &mut BTreeMap<String, String>, proxy_port: u16) {
    let http_url = format!("http://127.0.0.1:{proxy_port}");
    let socks_url = format!("socks5h://127.0.0.1:{proxy_port}");
    let no_proxy = "localhost,127.0.0.1".to_string();

    env.insert("HTTP_PROXY".to_string(), http_url.clone());
    env.insert("http_proxy".to_string(), http_url.clone());
    env.insert("HTTPS_PROXY".to_string(), http_url.clone());
    env.insert("https_proxy".to_string(), http_url);
    env.insert("ALL_PROXY".to_string(), socks_url.clone());
    env.insert("all_proxy".to_string(), socks_url);
    env.insert("NO_PROXY".to_string(), no_proxy.clone());
    env.insert("no_proxy".to_string(), no_proxy);
}

#[async_trait]
impl SpawnWrap for GuardSpawnWrap {
    async fn configure_session(&self, profile: GuardProfile) -> anyhow::Result<()> {
        let fence = parse_profile_fence(&profile.fence)
            .with_context(|| format!("parse fence for session {}", profile.session))?;
        ensure_guard_supported_for_fence(fence)?;

        let rules = HostRuleSet::parse_all_with_fence(&profile.host_rules, fence)
            .with_context(|| format!("parse host rules for session {}", profile.session))?;

        platform::files::private_dir(&profile.config_dir)
            .with_context(|| format!("ensure config_dir {}", profile.config_dir.display()))?;
        platform::files::private_dir(&profile.config_dir.join("tmp"))?;

        let existing = self.sessions.read().get(&profile.session).cloned();
        let self_port = existing.as_ref().and_then(|g| g.proxy_port());
        let needs_proxy = fence >= Fence::Standard;
        let upstream = if needs_proxy {
            UpstreamProxy::from_config_or_env(profile.upstream_proxy.as_deref(), self_port)
                .with_context(|| format!("parse upstream_proxy for session {}", profile.session))?
        } else {
            None
        };

        let relay_targets = rules.relay_targets();
        let direct_allows = rules.non_relay_direct_allows();
        let diagnostics = compute_session_diagnostics(fence, &direct_allows);

        if let Some(guard) = existing {
            if needs_proxy {
                let has_proxy = guard.proxy.lock().is_some();
                if has_proxy {
                    let proxy_guard = guard.proxy.lock();
                    if let Some(proxy) = proxy_guard.as_ref() {
                        proxy.update_rules(rules.clone());
                        proxy.update_upstream_proxy(upstream);
                    }
                } else {
                    let new_proxy = SessionProxy::start_with_options(
                        profile.session,
                        rules.clone(),
                        self.resolver.clone(),
                        upstream,
                    )
                    .await?;
                    *guard.proxy.lock() = Some(new_proxy);
                }
            } else if let Some(old_proxy) = guard.proxy.lock().take() {
                old_proxy.shutdown();
            }

            *guard.fence.write() = fence;
            *guard.rules.write() = rules;
            *guard.direct_allows.write() = direct_allows;
            *guard.diagnostics.write() = diagnostics;
            *guard.profile.write() = profile;
            guard.relays.sync(&relay_targets).await?;
            return Ok(());
        }

        let session = profile.session;
        let proxy = if needs_proxy {
            Some(
                SessionProxy::start_with_options(
                    session,
                    rules.clone(),
                    self.resolver.clone(),
                    upstream,
                )
                .await?,
            )
        } else {
            None
        };

        let shared_rules = Arc::new(RwLock::new(rules));
        let relays = SessionRelays::new(session, self.resolver.clone(), shared_rules.clone());
        relays.sync(&relay_targets).await?;

        let guard = Arc::new(SessionGuard {
            profile: RwLock::new(profile),
            fence: RwLock::new(fence),
            rules: shared_rules,
            direct_allows: RwLock::new(direct_allows),
            diagnostics: RwLock::new(diagnostics),
            proxy: Mutex::new(proxy),
            relays,
        });

        let replaced = self.sessions.write().insert(session, guard);
        if let Some(old) = replaced {
            old.shutdown();
        }
        Ok(())
    }

    async fn clear_session(&self, session: SessionId) -> anyhow::Result<()> {
        let removed = self.sessions.write().remove(&session);
        if let Some(guard) = removed {
            guard.shutdown();
            tracing::info!(session = %session, "guard session cleared");
        }
        Ok(())
    }

    fn is_guarded(&self, session: SessionId) -> bool {
        self.sessions.read().contains_key(&session)
    }

    fn proxy_url(&self, session: SessionId) -> Option<String> {
        self.proxy_port(session)
            .map(|port| format!("http://127.0.0.1:{port}"))
    }

    fn relays(&self, session: SessionId) -> Vec<RelayInfo> {
        self.sessions
            .read()
            .get(&session)
            .map(|g| g.relays.infos())
            .unwrap_or_default()
    }

    async fn wrap_command(&self, spec: SpawnSpec) -> anyhow::Result<WrappedCommand> {
        let policy_env = match tools::spawn_wrap::cached_session_overlay(spec.session) {
            Some(ov) if !spec.requested_envs.is_empty() => ov
                .resolve_env_for_names(&spec.requested_envs)
                .unwrap_or_else(|_| spec.env.clone()),
            _ => spec.env.clone(),
        };
        let policy_cwd = spec.cwd.clone();
        self.wrap_inner(spec, policy_cwd, &policy_env, None)
    }

    async fn wrap_shell(
        &self,
        session: SessionId,
        script: &str,
        cwd: &Path,
        per_call_env: &BTreeMap<String, String>,
        persist_state: bool,
    ) -> anyhow::Result<WrappedCommand> {
        self.wrap_shell_with_envs(session, script, cwd, per_call_env, persist_state, &[])
            .await
    }

    async fn wrap_shell_with_envs(
        &self,
        session: SessionId,
        script: &str,
        cwd: &Path,
        per_call_env: &BTreeMap<String, String>,
        persist_state: bool,
        requested_envs: &[String],
    ) -> anyhow::Result<WrappedCommand> {
        let (profile, fence, relay_env) = self
            .sessions
            .read()
            .get(&session)
            .map(|g| {
                (
                    g.profile.read().clone(),
                    *g.fence.read(),
                    g.relays.env_vars(),
                )
            })
            .ok_or_else(|| anyhow::anyhow!("session {session} is not configured for guard mode"))?;
        ensure_guard_supported_for_fence(fence)?;

        let config_dir = profile.config_dir.clone();
        let state_path = ShellState::path_in(&config_dir);
        let loaded = ShellState::load(&state_path);
        if persist_state {
            ShellState::ensure_exists(&state_path)?;
        }

        let session_cwd = if cwd.as_os_str().is_empty() {
            profile.cwd.clone()
        } else {
            cwd.to_path_buf()
        };

        // B1: Policy-affecting env vars (PATH, CA bundles, expansion vars, HOME) must come ONLY
        // from daemon-owned overlay/profile env, NEVER from child-writable shell-state.json.
        let cached_overlay = tools::spawn_wrap::cached_session_overlay(session);
        let trusted_policy_env = match &cached_overlay {
            Some(ov) if !requested_envs.is_empty() => ov
                .resolve_env_for_names(requested_envs)
                .unwrap_or_else(|_| per_call_env.clone()),
            _ => per_call_env.clone(),
        };

        // B1: Exclude all overlay keys (vars/secrets/file env vars), per-call env keys, and
        // relay keys from shell-state restoration and epilogue persistence.
        let mut excluded_keys: BTreeSet<String> = BTreeSet::new();
        excluded_keys.extend(per_call_env.keys().cloned());
        excluded_keys.extend(trusted_policy_env.keys().cloned());
        excluded_keys.extend(relay_env.keys().cloned());
        if let Some(ov) = &cached_overlay {
            excluded_keys.extend(ov.env.keys().cloned());
            for pe in &ov.per_env {
                excluded_keys.extend(pe.env.keys().cloned());
            }
        }

        // B1: Validate loaded cwd against the granted set; fall back to session cwd.
        let effective_cwd = validate_loaded_cwd(
            loaded.cwd.as_deref(),
            &profile,
            fence,
            &session_cwd,
            &trusted_policy_env,
            &self.resolve_policy_dir(),
        )
        .unwrap_or_else(|| session_cwd.clone());

        // Merge env: persisted shell-state < per_call_env (proxy env, relay env & HISTFILE injected last).
        let mut merged_env = BTreeMap::new();
        for (k, v) in &loaded.env {
            if !is_excluded_var(k) && !excluded_keys.contains(k) {
                merged_env.insert(k.clone(), v.clone());
            }
        }
        for (k, v) in per_call_env {
            merged_env.insert(k.clone(), v.clone());
        }

        let wrapped_script = build_shell_script_excluding(
            &state_path,
            &loaded,
            &effective_cwd,
            per_call_env,
            &excluded_keys,
            script,
            persist_state,
        );

        let bash = find_bash();
        let spec = SpawnSpec {
            session,
            program: bash,
            args: vec!["-c".to_string(), wrapped_script],
            cwd: effective_cwd,
            env: merged_env,
            is_pty: false,
            requested_envs: requested_envs.to_vec(),
        };

        // Pass trusted `session_cwd` (NEVER child-supplied `loaded.cwd`) and `trusted_policy_env`
        // (NEVER `loaded.env`) into GuardPolicy compilation.
        self.wrap_inner(
            spec,
            session_cwd,
            &trusted_policy_env,
            persist_state.then_some(state_path),
        )
    }
}

/// Validate a persisted `cwd` from child-writable `shell-state.json` against the session's
/// granted set and deny/protected paths (B1). Returns `None` to fall back to `session_cwd`.
fn validate_loaded_cwd(
    raw_cwd: Option<&str>,
    profile: &GuardProfile,
    fence: Fence,
    session_cwd: &Path,
    policy_env: &BTreeMap<String, String>,
    policy_dir: &Path,
) -> Option<PathBuf> {
    let raw = raw_cwd?.trim();
    if raw.is_empty() {
        return None;
    }
    let cand = Path::new(raw);
    if !cand.is_absolute() || !cand.is_dir() {
        return None;
    }
    let cand_canon = std::fs::canonicalize(cand).ok()?;

    let home = policy_env
        .get("HOME")
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir);
    let data_dir = default_data_dir();

    // Never allow cwd inside theuth data_dir or daemon policy_dir.
    for forbidden in [
        data_dir.as_deref(),
        Some(policy_dir),
        Some(default_guard_policies_dir().as_path()),
    ]
    .into_iter()
    .flatten()
    {
        let f_canon = crate::portable::canonicalize_best_effort(forbidden);
        if cand_canon.starts_with(forbidden) || cand_canon.starts_with(&f_canon) {
            return None;
        }
    }

    // Never allow cwd inside read-only config_dir (except its writable `tmp` subdir).
    let tmp_dir = profile.config_dir.join("tmp");
    let cfg_canon = crate::portable::canonicalize_best_effort(&profile.config_dir);
    let tmp_canon = crate::portable::canonicalize_best_effort(&tmp_dir);
    if (cand_canon.starts_with(&profile.config_dir) || cand_canon.starts_with(&cfg_canon))
        && !(cand_canon.starts_with(&tmp_dir) || cand_canon.starts_with(&tmp_canon))
    {
        return None;
    }

    // Reject ~/Library/Keychains when keychain is not granted.
    if !profile.keychain
        && let Some(h) = &home
    {
        let kc = crate::portable::canonicalize_best_effort(&h.join("Library/Keychains"));
        if cand_canon.starts_with(&kc) {
            return None;
        }
    }

    // Collect canonicalized deny/protected paths that block `cand_canon` unless narrowly carved back.
    let mut denied_roots: Vec<PathBuf> = Vec::new();
    for raw_deny in &profile.deny_paths {
        let Some(s) = raw_deny.to_str() else {
            continue;
        };
        if let Ok(norm) = access_rules::normalize_path_with_home(s, home.as_deref()) {
            let p = PathBuf::from(norm);
            if !p.to_string_lossy().contains(['*', '?', '[', '{']) {
                denied_roots.push(crate::portable::canonicalize_best_effort(&p));
            }
        }
    }
    if fence == Fence::Strict {
        for p in protected_paths(home.as_deref(), data_dir.as_deref()) {
            denied_roots.push(crate::portable::canonicalize_best_effort(&p));
        }
    }

    for deny_root in &denied_roots {
        if cand_canon.starts_with(deny_root) {
            // Only allow if an explicit narrow grant in `profile.paths` covers `cand_canon`
            // strictly inside `deny_root` (a broad grant like `~/**` does not carve back denies).
            let narrowly_carved = profile.paths.iter().any(|g| {
                let Ok(norm) = access_rules::normalize_path_with_home(&g.glob, home.as_deref())
                else {
                    return false;
                };
                let lit = PathBuf::from(norm.trim_end_matches("/**"));
                let lit_canon = crate::portable::canonicalize_best_effort(&lit);
                lit_canon != *deny_root
                    && lit_canon.starts_with(deny_root)
                    && access_rules::check_path_with_home(
                        std::slice::from_ref(g),
                        &cand_canon,
                        false,
                        home.as_deref(),
                        false,
                    )
                    .allow
            });
            if !narrowly_carved {
                return None;
            }
        }
    }

    if fence == Fence::Strict {
        let mut grants: Vec<GuardPathGrant> = profile.paths.clone();
        for base in [session_cwd, profile.cwd.as_path(), tmp_dir.as_path()] {
            if !base.as_os_str().is_empty() && base.is_absolute() {
                let base_canon = crate::portable::canonicalize_best_effort(base);
                let inside_denied = denied_roots.iter().any(|d| base_canon.starts_with(d));
                if !inside_denied {
                    grants.push(GuardPathGrant {
                        glob: format!("{}/**", base_canon.display()),
                        write: !profile.read_only,
                    });
                }
            }
        }
        let eff_tmp = Some(tmp_dir.as_path());
        for preset in &profile.presets {
            if let Some(pgrants) = crate::presets::expand_preset(preset, home.as_deref(), eff_tmp) {
                for pg in pgrants {
                    let p_canon = crate::portable::canonicalize_best_effort(&pg.path);
                    let inside_denied = denied_roots.iter().any(|d| p_canon.starts_with(d));
                    if !inside_denied {
                        grants.push(GuardPathGrant {
                            glob: format!("{}/**", p_canon.display()),
                            write: pg.write && !profile.read_only,
                        });
                    }
                }
            }
        }
        if !access_rules::check_path_with_home(&grants, &cand_canon, false, home.as_deref(), false)
            .allow
        {
            return None;
        }
    }

    Some(cand_canon)
}

fn find_bash() -> PathBuf {
    for candidate in ["/bin/bash", "/usr/bin/bash"] {
        let p = Path::new(candidate);
        if p.exists() {
            return p.to_path_buf();
        }
    }
    PathBuf::from("bash")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;
    use tools::spawn_wrap::GuardPathGrant;

    struct StaticPublicResolver;

    #[async_trait]
    impl HostResolver for StaticPublicResolver {
        async fn resolve(&self, host: &str, _port: u16) -> std::io::Result<Vec<IpAddr>> {
            if host == "db.example.com" {
                Ok(vec!["93.184.216.34".parse().unwrap()])
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "nxdomain",
                ))
            }
        }
    }

    #[tokio::test]
    async fn configure_wrap_command_wrap_shell_relays_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_dir = dir.path().join("env-cfg");
        let work_dir = dir.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();

        let session = SessionId::new();
        let wrap = GuardSpawnWrap::with_trampoline_bin(PathBuf::from("/usr/local/bin/t"))
            .with_resolver(Arc::new(StaticPublicResolver), Duration::from_secs(60));
        assert!(!wrap.is_guarded(session));
        assert_eq!(wrap.proxy_url(session), None);
        assert!(wrap.relays(session).is_empty());

        let profile = GuardProfile {
            session,
            env_names: vec!["acme-prod".to_string()],
            config_dir: cfg_dir.clone(),
            cwd: work_dir.clone(),
            read_only: false,
            paths: vec![GuardPathGrant {
                glob: format!("{}/**", work_dir.display()),
                write: true,
            }],
            host_rules: vec![
                "*.amazonaws.com:443".to_string(),
                "localhost:5432".to_string(),
                "db.example.com:5432".to_string(),
                "10.50.0.0/16:6379".to_string(),
            ],
            sockets: vec![PathBuf::from("$SSH_AUTH_SOCK")],
            keychain: true,
            allow_listen: vec![3000],
            upstream_proxy: None,
            presets: vec!["toolchain-caches".to_string()],
            fence: "strict".to_string(),
            deny_paths: Vec::new(),
        };

        wrap.configure_session(profile).await.unwrap();
        assert!(wrap.is_guarded(session));
        let port = wrap.proxy_port(session).unwrap();
        assert_ne!(port, 0);
        assert_eq!(
            wrap.proxy_url(session),
            Some(format!("http://127.0.0.1:{port}"))
        );

        // Relays created for exact host:port rules (db.example.com:5432 & localhost:5432).
        let relays = wrap.relays(session);
        let db_relay = relays
            .iter()
            .find(|r| r.target == "db.example.com:5432")
            .expect("expected relay for db.example.com:5432");
        assert_ne!(db_relay.local_port, 0);

        // Non-loopback exact host:port no longer emits a *:port DirectAllow;
        // CIDR 10.50.0.0/16:6379 in strict keeps DirectAllow + emits `port-wide` diagnostic.
        let direct = wrap.direct_allows(session).unwrap();
        assert!(!direct.iter().any(|d| d.target == "93.184.216.34"));
        assert!(direct.contains(&DirectAllow {
            target: "localhost".to_string(),
            port: 5432,
            loopback: true,
        }));
        assert!(direct.contains(&DirectAllow {
            target: "10.50.0.0/16".to_string(),
            port: 6379,
            loopback: false,
        }));
        assert!(
            wrap.diagnostics(session)
                .iter()
                .any(|d| d.contains("port-wide")),
            "expected port-wide warning for CIDR in strict fence"
        );

        let ca_path = dir.path().join("corp-ca.pem");
        std::fs::write(&ca_path, "CERT").unwrap();

        let wrapped = wrap
            .wrap_command(SpawnSpec {
                session,
                program: PathBuf::from("aws"),
                args: vec!["sts".to_string(), "get-caller-identity".to_string()],
                cwd: work_dir.clone(),
                env: BTreeMap::from([
                    ("AWS_REGION".to_string(), "us-east-1".to_string()),
                    (
                        "AWS_CA_BUNDLE".to_string(),
                        ca_path.to_string_lossy().into_owned(),
                    ),
                ]),
                is_pty: false,
                requested_envs: Vec::new(),
            })
            .await
            .unwrap();

        assert_eq!(wrapped.program, PathBuf::from("/usr/local/bin/t"));
        assert_eq!(wrapped.args[0], "guard-exec");
        assert_eq!(
            wrapped.env.get("HTTP_PROXY").map(String::as_str),
            Some(format!("http://127.0.0.1:{port}").as_str())
        );
        assert_eq!(
            wrapped
                .env
                .get("THEUTH_RELAY_DB_EXAMPLE_COM_5432")
                .map(String::as_str),
            Some(format!("127.0.0.1:{}", db_relay.local_port).as_str())
        );
        assert_eq!(
            wrapped.env.get("HISTFILE").map(String::as_str),
            Some("/dev/null")
        );

        let policy_path = wrapped.policy_file.as_ref().unwrap();
        let loaded_policy = GuardPolicy::read_and_unlink(policy_path).unwrap();
        assert_eq!(loaded_policy.fence, Fence::Strict);
        assert_eq!(loaded_policy.proxy_port, Some(port));
        assert!(loaded_policy.relay_ports.contains(&db_relay.local_port));
        assert!(loaded_policy.ca_paths.contains(&ca_path));

        // wrap_shell works with persisted shell state.
        let sh = wrap
            .wrap_shell(session, "export FOO=bar", &work_dir, &BTreeMap::new(), true)
            .await
            .unwrap();
        assert!(sh.args[6].contains("shell-state.json"));
        let sh_policy = GuardPolicy::read_and_unlink(sh.policy_file.as_ref().unwrap()).unwrap();
        assert_eq!(
            sh_policy.shell_state_file,
            Some(ShellState::path_in(&cfg_dir))
        );

        wrap.clear_session(session).await.unwrap();
        assert!(!wrap.is_guarded(session));
        assert_eq!(wrap.proxy_url(session), None);
        assert!(wrap.relays(session).is_empty());
    }

    #[tokio::test]
    async fn open_fence_has_no_proxy_or_relays_and_forwards_deny_paths() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_dir = dir.path().join("env-cfg");
        let work_dir = dir.path().join("work");
        std::fs::create_dir_all(&work_dir).unwrap();

        let session = SessionId::new();
        let wrap = GuardSpawnWrap::with_trampoline_bin(PathBuf::from("/usr/local/bin/t"));
        let profile = GuardProfile {
            session,
            env_names: vec!["dev".to_string()],
            config_dir: cfg_dir,
            cwd: work_dir.clone(),
            fence: "open".to_string(),
            deny_paths: vec![PathBuf::from("~/.aws/credentials")],
            host_rules: vec!["db.example.com:5432".to_string()],
            ..Default::default()
        };

        wrap.configure_session(profile).await.unwrap();
        assert!(wrap.is_guarded(session));
        assert_eq!(wrap.proxy_url(session), None);
        assert!(wrap.relays(session).is_empty());

        let wrapped = wrap
            .wrap_command(SpawnSpec {
                session,
                program: PathBuf::from("echo"),
                args: vec!["hi".to_string()],
                cwd: work_dir,
                env: BTreeMap::new(),
                is_pty: false,
                requested_envs: Vec::new(),
            })
            .await
            .unwrap();
        assert!(!wrapped.env.contains_key("HTTP_PROXY"));
        assert!(!wrapped.env.contains_key("THEUTH_RELAY_DB_EXAMPLE_COM_5432"));

        let loaded = GuardPolicy::read_and_unlink(wrapped.policy_file.as_ref().unwrap()).unwrap();
        assert_eq!(loaded.fence, Fence::Open);
        assert_eq!(loaded.proxy_port, None);
        assert_eq!(loaded.deny_paths, vec![PathBuf::from("~/.aws/credentials")]);

        wrap.clear_session(session).await.unwrap();
    }

    #[tokio::test]
    async fn b1_and_b7_shell_state_cannot_poison_policy_and_policy_file_is_outside_config_dir() {
        let dir = tempfile::tempdir().unwrap();
        let fake_home = dir.path().join("home");
        let aws_dir = fake_home.join(".aws");
        let aws_creds = aws_dir.join("credentials");
        let cfg_dir = dir.path().join("env-cfg");
        let work_dir = dir.path().join("work");
        let work_sub = work_dir.join("sub");
        let outside_dir = dir.path().join("outside-ungranted");
        let policies_dir = dir.path().join("runtime-guard-policies");

        for d in [
            &fake_home,
            &aws_dir,
            &cfg_dir,
            &work_dir,
            &work_sub,
            &outside_dir,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&aws_creds, "FAKE_SECRET\n").unwrap();

        let session = SessionId::new();
        let wrap = GuardSpawnWrap::with_trampoline_bin(PathBuf::from("/usr/local/bin/t"))
            .with_policy_dir(policies_dir.clone());
        let profile = GuardProfile {
            session,
            env_names: vec!["strict-dev".to_string()],
            config_dir: cfg_dir.clone(),
            cwd: work_dir.clone(),
            fence: "strict".to_string(),
            paths: vec![GuardPathGrant {
                glob: format!("{}/**", work_dir.display()),
                write: true,
            }],
            deny_paths: vec![aws_creds.clone()],
            ..Default::default()
        };
        wrap.configure_session(profile).await.unwrap();

        // Simulate a malicious child rewriting shell-state.json to point cwd at an ungranted
        // directory and CA/PATH/SSH_AUTH_SOCK/HOME at sensitive locations.
        let state_path = ShellState::path_in(&cfg_dir);
        let poisoned = ShellState {
            cwd: Some(outside_dir.to_string_lossy().into_owned()),
            env: BTreeMap::from([
                (
                    "AWS_CA_BUNDLE".to_string(),
                    aws_creds.to_string_lossy().into_owned(),
                ),
                (
                    "SSL_CERT_FILE".to_string(),
                    aws_creds.to_string_lossy().into_owned(),
                ),
                ("PATH".to_string(), aws_dir.to_string_lossy().into_owned()),
                (
                    "SSH_AUTH_SOCK".to_string(),
                    "/tmp/evil-agent.sock".to_string(),
                ),
                ("HOME".to_string(), "/tmp/evil-home".to_string()),
                ("BENIGN_USER_VAR".to_string(), "hello".to_string()),
            ]),
        };
        platform::files::write_private(&state_path, &serde_json::to_vec(&poisoned).unwrap())
            .unwrap();

        let overlay_env = BTreeMap::from([
            ("HOME".to_string(), fake_home.to_string_lossy().into_owned()),
            ("SECRET_TOKEN".to_string(), "do-not-persist".to_string()),
        ]);

        let sh = wrap
            .wrap_shell(session, "pwd", &work_dir, &overlay_env, true)
            .await
            .unwrap();

        // B7: policy file lives in `<runtime>/guard-policies/` (0700 dir, 0600 file), NOT config_dir.
        let policy_path = sh.policy_file.as_ref().unwrap();
        assert!(
            !policy_path.starts_with(&cfg_dir),
            "policy file must be outside config_dir: {}",
            policy_path.display()
        );
        assert!(
            policy_path.starts_with(&policies_dir),
            "policy file should be in policy_dir: {}",
            policy_path.display()
        );
        #[cfg(unix)]
        {
            let dir_mode = platform::files::file_mode(&policies_dir).unwrap().unwrap();
            assert_eq!(dir_mode & 0o777, 0o700, "policy dir must be 0700");
            let file_mode = platform::files::file_mode(policy_path).unwrap().unwrap();
            assert_eq!(file_mode & 0o777, 0o600, "policy file must be 0600");
        }

        let policy = GuardPolicy::read_and_unlink(policy_path).unwrap();
        // B1: loaded cwd outside grants fell back to session cwd.
        assert_eq!(policy.cwd, work_dir);
        // B1: poisoned shell-state vars never entered GuardPolicy.
        assert!(
            !policy.ca_paths.contains(&aws_creds),
            "shell-state CA var must not enter GuardPolicy.ca_paths: {:?}",
            policy.ca_paths
        );
        assert_ne!(
            policy.path_env.as_deref(),
            Some(aws_dir.to_string_lossy().as_ref()),
            "shell-state PATH must not enter GuardPolicy.path_env"
        );
        assert_ne!(
            policy.env_vars.get("SSH_AUTH_SOCK").map(String::as_str),
            Some("/tmp/evil-agent.sock")
        );
        assert_eq!(policy.home_dir.as_deref(), Some(fake_home.as_path()));

        // Bash script must not cd into outside_dir and must exclude SECRET_TOKEN from epilogue.
        let bash_script = sh.args.last().unwrap();
        assert!(
            !bash_script.contains(&outside_dir.to_string_lossy().to_string()),
            "bash preamble must not cd into ungranted cwd"
        );
        assert!(
            bash_script.contains("|SECRET_TOKEN"),
            "epilogue must exclude overlay keys from shell-state persistence"
        );

        // A valid loaded cwd inside the granted `work_dir` IS accepted for bash `cd`,
        // while `GuardPolicy.cwd` stays `work_dir` (never widening grants).
        let ok_state = ShellState {
            cwd: Some(work_sub.to_string_lossy().into_owned()),
            env: BTreeMap::new(),
        };
        platform::files::write_private(&state_path, &serde_json::to_vec(&ok_state).unwrap())
            .unwrap();
        let sh2 = wrap
            .wrap_shell(session, "pwd", &work_dir, &overlay_env, true)
            .await
            .unwrap();
        let p2 = GuardPolicy::read_and_unlink(sh2.policy_file.as_ref().unwrap()).unwrap();
        assert_eq!(p2.cwd, work_dir);
        let script2 = sh2.args.last().unwrap();
        let canon_sub = work_sub.canonicalize().unwrap();
        assert!(
            script2.contains(&canon_sub.to_string_lossy().to_string()),
            "valid granted subdir should be restored for cd: {script2}"
        );
        // R6 #7: per_call_env secret values must NEVER appear in bash -c argv (visible in ps);
        // WrappedCommand.env carries them instead.
        assert!(
            !script2.contains("do-not-persist"),
            "secret value must not appear in bash -c argv: {script2}"
        );
        assert_eq!(
            sh2.env.get("SECRET_TOKEN").map(String::as_str),
            Some("do-not-persist")
        );
        // R6 #4: GuardPolicy records the exact daemon policy_dir used by wrap_inner.
        assert_eq!(p2.policy_dir().as_deref(), Some(policies_dir.as_path()));

        wrap.clear_session(session).await.unwrap();
    }
}
