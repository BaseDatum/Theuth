//! Compile a [`GuardPolicy`] / [`GuardProfile`] into a [`nono::CapabilitySet`].
//!
//! Design doc 232 §7 & §17.2 (B1–B9):
//! - macOS/Linux system read defaults (`/usr`, `/bin`, `/sbin`, `/System`,
//!   `/Library/Developer`, `/opt/homebrew`, `/etc`, `/private/etc`, `/dev`,
//!   tmp dirs, and safe toolchain dirs derived from `$PATH`).
//! - Session `config_dir` (read-only), plus optional single-file `shell_state_file` (rw).
//! - `cwd` (`readwrite` unless `read_only`).
//! - **B1 (`presets`):** expands built-in presets (e.g. `toolchain-caches`) into rw/r grants.
//! - **B2 (`keychain`):** macOS securityd/SecurityServer/secd/keychaind/security.agent Mach
//!   lookups + Keychains dirs; Linux secret-service D-Bus session socket.
//! - **B3 (`sockets`):** `nono::UnixSocketCapability` `Connect` grants (expanding `$SSH_AUTH_SOCK`).
//! - **B4 (`direct_allows`):** kernel-level outbound TCP allows for explicit `ip:port`,
//!   `cidr:port`, and resolved `hostname:port` rules (Seatbelt `(remote tcp ...)` on macOS;
//!   Landlock `NetPort(ConnectTcp)` on Linux).
//! - **B5 (loopback & `allow_listen`):** loopback direct allows (`localhost:<port>`) and
//!   per-port loopback bind/inbound permissions for `allow_listen`.
//! - **B7 (`ca_paths`):** read-only grants for CA bundle files/dirs from spawn env vars.
//! - **B8 (canonicalization & git worktrees):** canonicalizes all grants (realpath) and
//!   grants the git common dir (`git rev-parse --git-common-dir` from `cwd`) rw subpaths
//!   `objects/`, `refs/`, `logs/`, `worktrees/<name>/`, plus read-only `HEAD`/`config`.
//! - Never implicitly grants `~/.aws`, `~/.kube`, `~/.ssh`, `~/.config/gcloud`,
//!   `~/.azure`, `~/.docker/config.json`, `~/.netrc`, or the theuth data dir unless
//!   an explicit [`GuardPathGrant`] names them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use access_rules::Fence;
use anyhow::Context;
use globset::GlobBuilder;
use nono::{AccessMode, CapabilitySet, NetworkMode, UnixSocketCapability, UnixSocketMode};
use tools::spawn_wrap::{GuardPathGrant, GuardProfile};

use crate::policy::{DirectAllow, GuardPolicy, POLICY_VERSION, default_data_dir, protected_paths};
use crate::presets::expand_preset;
use crate::rules::HostRuleSet;
use crate::seatbelt::{is_known_credential_file, path_variants};

/// Maximum concrete filesystem paths added from a single glob expansion.
const MAX_GLOB_MATCHES: usize = 512;
/// Maximum filesystem entries inspected while walking a glob prefix.
const MAX_WALK_ENTRIES: usize = 4096;
/// Maximum directory depth when walking a general glob.
const MAX_WALK_DEPTH: usize = 16;

/// macOS Mach services re-allowed when `policy.keychain == true` (232 §17.2 B2).
///
/// Mirrors the exact 5 services `nono` 0.82 denies by default in Seatbelt; emitting these
/// as platform rules places them after `nono`'s denies so Seatbelt last-match wins.
pub const MACOS_KEYCHAIN_MACH_SERVICES: &[&str] = &[
    "com.apple.SecurityServer",
    "com.apple.securityd",
    "com.apple.security.keychaind",
    "com.apple.secd",
    "com.apple.security.agent",
];

/// Summary of compiled capabilities and any skipped/protected paths (useful for diagnostics & tests).
#[derive(Clone, Debug)]
pub struct CompiledPolicy {
    /// Ready-to-apply `nono` capability set (used for `strict` fence and Linux fallback).
    pub caps: CapabilitySet,
    /// Direct macOS Seatbelt profile string for `open`/`standard` fences (§20.3).
    pub seatbelt_profile: Option<String>,
    /// Concrete canonicalized paths granted by explicit `GuardPathGrant` / preset / CA / git expansions.
    pub expanded_grants: Vec<(PathBuf, AccessMode)>,
    /// Implicit candidate paths skipped because they were missing, unsafe, or protected.
    pub skipped_implicit: Vec<PathBuf>,
    /// Human-readable enforcement diagnostics (e.g. `port-wide` fallback warnings,
    /// Linux `linux-userns-fallback` notices).
    pub diagnostics: Vec<String>,
}

/// Discovered git repository common dir and per-worktree git dir (232 §17.2 B8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitWorktreeDirs {
    /// Canonicalized common git directory (`git rev-parse --git-common-dir`).
    pub common_dir: PathBuf,
    /// Canonicalized per-worktree git directory (`git rev-parse --git-dir`).
    pub git_dir: PathBuf,
}

pub use crate::portable::parse_profile_fence;

/// Convenience helper: compile a [`GuardProfile`] directly into a [`CompiledPolicy`].
///
/// Static `direct_allows` (`cidr:port` in strict, `localhost:port`) are extracted from
/// `profile.host_rules`; exact `host:port` / `ip:port` relays are started in
/// [`crate::wrap::GuardSpawnWrap::configure_session`].
pub fn compile_profile(
    profile: &GuardProfile,
    proxy_port: Option<u16>,
) -> anyhow::Result<CompiledPolicy> {
    let fence = parse_profile_fence(&profile.fence)?;
    let direct_allows = HostRuleSet::parse_all_with_fence(&profile.host_rules, fence)
        .map(|rs| rs.non_relay_direct_allows())
        .unwrap_or_default();
    let policy = GuardPolicy {
        version: POLICY_VERSION,
        session: profile.session,
        env_names: profile.env_names.clone(),
        config_dir: profile.config_dir.clone(),
        cwd: profile.cwd.clone(),
        tmp_dir: Some(profile.config_dir.join("tmp")),
        shell_state_file: None,
        read_only: profile.read_only,
        is_pty: false,
        fence,
        deny_paths: profile.deny_paths.clone(),
        relay_ports: Vec::new(),
        paths: profile.paths.clone(),
        presets: profile.presets.clone(),
        sockets: profile.sockets.clone(),
        keychain: profile.keychain,
        allow_listen: profile.allow_listen.clone(),
        direct_allows,
        ca_paths: Vec::new(),
        env_vars: BTreeMap::new(),
        proxy_port,
        path_env: std::env::var("PATH").ok(),
        data_dir: default_data_dir(),
        home_dir: dirs::home_dir(),
    };
    compile_policy(&policy)
}

/// Compile a [`GuardPolicy`] into a [`CompiledPolicy`].
///
/// - [`Fence::Strict`]: compiles an allow-list [`nono::CapabilitySet`].
/// - [`Fence::Open`] / [`Fence::Standard`]:
///   - macOS: builds an allow-default Seatbelt profile in `seatbelt_profile` (with explicit
///     `deny file-read*/file-write*` on `deny_paths`, keychain Mach denies when `!keychain`,
///     and network unrestricted for `open` or proxy + relays + loopback for `standard`).
///   - Linux: records userns availability diagnostics; actual mount-namespace masking +
///     Landlock network enforcement (or `$HOME`-siblings fallback) runs in `exec`.
pub fn compile_policy(policy: &GuardPolicy) -> anyhow::Result<CompiledPolicy> {
    if policy.fence < Fence::Strict {
        let mut caps = CapabilitySet::new();
        let mut diagnostics = Vec::new();
        if policy.fence == Fence::Open {
            caps.set_network_mode_mut(NetworkMode::AllowAll);
        } else {
            apply_network_policy(&mut caps, policy, &mut diagnostics)?;
        }
        if let Some(diag) = crate::linux_ns::probe_linux_userns_diagnostic() {
            diagnostics.push(diag);
        }
        let seatbelt_profile = Some(crate::seatbelt::generate_permissive_seatbelt_profile(
            policy,
        )?);
        return Ok(CompiledPolicy {
            caps,
            seatbelt_profile,
            expanded_grants: Vec::new(),
            skipped_implicit: Vec::new(),
            diagnostics,
        });
    }

    let home = policy.effective_home();
    let data_dir = policy.effective_data_dir();
    let protected = collect_protected_variants(home.as_deref(), data_dir.as_deref());

    let mut caps = CapabilitySet::new();
    let mut skipped_implicit = Vec::new();
    let mut expanded_grants = Vec::new();
    let mut diagnostics = Vec::new();

    // 1. Platform system read-only defaults.
    for dir in system_read_dirs() {
        let p = Path::new(dir);
        if overlaps_protected(p, &protected, home.as_deref()) {
            skipped_implicit.push(p.to_path_buf());
            continue;
        }
        try_add_existing(&mut caps, p, AccessMode::Read);
    }

    // 2. `/dev` read + minimal writable device nodes (`/dev/null`, `/dev/zero`, `/dev/tty`, etc.).
    let dev = Path::new("/dev");
    if dev.is_dir() {
        try_add_existing(&mut caps, dev, AccessMode::Read);
    }
    for dev_rw in ["/dev/null", "/dev/zero", "/dev/tty"] {
        try_add_existing(&mut caps, Path::new(dev_rw), AccessMode::ReadWrite);
    }
    if policy.is_pty {
        for pty_dev in ["/dev/ptmx", "/dev/pts"] {
            try_add_existing(&mut caps, Path::new(pty_dev), AccessMode::ReadWrite);
        }
    }

    // 3. Temp dirs: per-session tmp_dir (always rw if present) + safe system temp dirs.
    if let Some(tmp_dir) = &policy.tmp_dir
        && tmp_dir.is_dir()
    {
        try_add_existing(&mut caps, tmp_dir, AccessMode::ReadWrite);
    }
    let tmp_mode = if policy.read_only {
        AccessMode::Read
    } else {
        AccessMode::ReadWrite
    };
    for tmp in system_tmp_dirs() {
        if overlaps_protected(&tmp, &protected, home.as_deref()) {
            skipped_implicit.push(tmp);
            continue;
        }
        try_add_existing(&mut caps, &tmp, tmp_mode);
    }
    #[cfg(target_os = "macos")]
    {
        // If `DARWIN_USER_TEMP_DIR` was skipped because a test placed a fake HOME/data_dir
        // inside it, still grant narrow access to `<DARWIN_USER_TEMP_DIR>/xcrun_db*` so Apple's
        // `/usr/bin/git` (`xcrun`) shim works without EPERM noise while keeping the rest of
        // the fake HOME strictly confined.
        if let Some(darwin_tmp) = darwin_confstr_dir(libc::_CS_DARWIN_USER_TEMP_DIR)
            && overlaps_protected(&darwin_tmp, &protected, home.as_deref())
        {
            add_macos_xcrun_db_rules(&mut caps, &darwin_tmp, policy.read_only)?;
        }
    }

    // 4. Toolchain directories derived from `$PATH` (read-only; never `$HOME`, `/`, or protected).
    let path_env = policy
        .path_env
        .clone()
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    for entry in std::env::split_paths(&path_env) {
        if entry.as_os_str().is_empty() || !entry.is_absolute() {
            continue;
        }
        if is_unsafe_implicit_root(&entry, home.as_deref())
            || overlaps_protected(&entry, &protected, home.as_deref())
        {
            skipped_implicit.push(entry);
            continue;
        }
        if entry.is_dir() {
            try_add_existing(&mut caps, &entry, AccessMode::Read);
        } else {
            #[cfg(target_os = "macos")]
            {
                caps.add_path_metadata_dir(entry);
            }
        }
    }

    // 5. Session config_dir (read-only), plus optional single-file shell-state.json (rw).
    if policy.config_dir.is_dir() {
        try_add_existing(&mut caps, &policy.config_dir, AccessMode::Read);
    }
    if let Some(state_file) = &policy.shell_state_file
        && state_file.is_file()
    {
        try_add_existing(&mut caps, state_file, AccessMode::ReadWrite);
    }

    // 6. Explicit GuardPathGrant globs expanded at spawn time to concrete existing paths (B8 canonicalized).
    //    Explicit grants MAY name a narrow non-credential subpath inside a protected directory
    //    (e.g. `~/.aws/sso/cache/<sha1>.json`, `~/.aws/cli/cache`); we track canonicalized explicit
    //    user grants so macOS defense-in-depth rules deny `~/.aws` first and carve back ONLY narrow
    //    non-credential subpaths after the denies (B5).
    let mut explicitly_granted_paths: Vec<PathBuf> = Vec::new();
    let mut explicit_user_grants: Vec<(PathBuf, AccessMode)> = Vec::new();
    for grant in &policy.paths {
        let mode = if grant.write && !policy.read_only {
            AccessMode::ReadWrite
        } else {
            AccessMode::Read
        };
        match expand_glob_grant(grant, home.as_deref()) {
            Ok(matches) => {
                for matched in matches {
                    if let Some(canon) = try_add_existing(&mut caps, &matched, mode) {
                        expanded_grants.push((canon.clone(), mode));
                        explicitly_granted_paths.push(canon.clone());
                        explicit_user_grants.push((canon, mode));
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    glob = %grant.glob,
                    error = %err,
                    "skipping invalid guard path grant"
                );
            }
        }
    }

    // 6b. B1 built-in presets (e.g. `toolchain-caches`).
    let effective_tmpdir = policy
        .lookup_env("TMPDIR")
        .map(PathBuf::from)
        .or_else(|| policy.tmp_dir.clone())
        .or_else(|| Some(std::env::temp_dir()));
    for preset_name in &policy.presets {
        let Some(grants) = expand_preset(preset_name, home.as_deref(), effective_tmpdir.as_deref())
        else {
            tracing::warn!(preset = %preset_name, "ignoring unknown guard preset");
            continue;
        };
        for grant in grants {
            if is_unsafe_implicit_root(&grant.path, home.as_deref())
                || overlaps_protected(&grant.path, &protected, home.as_deref())
            {
                skipped_implicit.push(grant.path);
                continue;
            }
            let mode = if grant.write && !policy.read_only {
                AccessMode::ReadWrite
            } else {
                AccessMode::Read
            };
            if let Some(canon) = try_add_existing(&mut caps, &grant.path, mode) {
                expanded_grants.push((canon.clone(), mode));
                explicitly_granted_paths.push(canon);
            }
        }
    }

    // 6c. B7 CA bundle read grants (`AWS_CA_BUNDLE`, `SSL_CERT_FILE`, `SSL_CERT_DIR`,
    //     `REQUESTS_CA_BUNDLE`, `NODE_EXTRA_CA_CERTS`, `CURL_CA_BUNDLE`).
    //     B1: reject ANY CA file or directory that is (or is under) a protected/deny path,
    //     credential location, the theuth data dir, or `<runtime>/guard-policies/`.
    for raw_ca in &policy.ca_paths {
        let Some(expanded) = expand_path_vars_and_tilde(raw_ca, policy, home.as_deref()) else {
            continue;
        };
        if !expanded.is_absolute()
            || is_unsafe_implicit_root(&expanded, home.as_deref())
            || is_denied_or_protected_ca_path(&expanded, policy, &protected, home.as_deref())
        {
            skipped_implicit.push(expanded);
            continue;
        }
        if let Some(canon) = try_add_existing(&mut caps, &expanded, AccessMode::Read) {
            expanded_grants.push((canon, AccessMode::Read));
        }
    }

    // 6d. B2 Keychain access (macOS Mach lookups + Keychains dirs; Linux secret-service D-Bus).
    if policy.keychain {
        apply_keychain_grants(
            &mut caps,
            policy,
            home.as_deref(),
            &mut expanded_grants,
            &mut explicitly_granted_paths,
        )?;
    }

    // 6e. B3 Unix domain socket connect grants (expands `$SSH_AUTH_SOCK` and `~`).
    for raw_sock in &policy.sockets {
        let Some(expanded) = expand_path_vars_and_tilde(raw_sock, policy, home.as_deref()) else {
            tracing::debug!(socket = %raw_sock.display(), "skipping unexpanded socket grant");
            continue;
        };
        if !expanded.is_absolute() || is_unsafe_implicit_root(&expanded, home.as_deref()) {
            skipped_implicit.push(expanded);
            continue;
        }
        try_add_unix_socket_connect(&mut caps, &expanded);
    }

    // 7. Session cwd (`readwrite` unless `read_only`) + B8 git worktree common dir grants.
    //    Never grant `cwd` if `cwd` itself is equal to or inside a protected path
    //    unless explicitly named by a grant.
    let mut granted_roots: Vec<PathBuf> = explicit_user_grants
        .iter()
        .map(|(p, _)| p.clone())
        .collect();
    for tmp in system_tmp_dirs() {
        if !overlaps_protected(&tmp, &protected, home.as_deref()) {
            granted_roots.push(tmp);
        }
    }
    if policy.cwd.is_dir() {
        let cwd_inside_protected = is_inside_protected(&policy.cwd, &protected);
        let cwd_explicitly_granted = explicitly_granted_paths
            .iter()
            .any(|g| paths_overlap(&policy.cwd, g));
        if cwd_inside_protected && !cwd_explicitly_granted {
            tracing::warn!(
                cwd = %policy.cwd.display(),
                "refusing implicit cwd grant inside protected directory"
            );
            skipped_implicit.push(policy.cwd.clone());
        } else {
            let cwd_mode = if policy.read_only {
                AccessMode::Read
            } else {
                AccessMode::ReadWrite
            };
            if let Some(canon_cwd) = try_add_existing(&mut caps, &policy.cwd, cwd_mode) {
                granted_roots.push(canon_cwd);
            } else {
                granted_roots.push(policy.cwd.clone());
            }

            // B8: Git worktree common dir grants (`objects/`, `refs/`, `logs/`,
            // `worktrees/<name>/`, `packed-refs`, `*.lock` rw + `HEAD`, `config` read).
            if let Some(git_dirs) = discover_git_common_dir(&policy.cwd) {
                add_git_common_dir_grants(
                    &mut caps,
                    &git_dirs,
                    policy.read_only,
                    &protected,
                    &mut expanded_grants,
                    &mut explicitly_granted_paths,
                    &mut skipped_implicit,
                )?;
            }
        }
    }

    // Defense-in-depth on macOS (B5): whenever `cwd`, a broad explicit grant (e.g. `~/**`),
    // or a system temp dir covers any protected/denied path, emit Seatbelt denies FIRST
    // (propagating any `add_platform_rule` error fail-closed), then carve back ONLY narrow
    // explicitly granted non-credential subpaths (e.g. `~/.aws/sso/cache/<sha1>.json`,
    // `~/.aws/cli/cache`) AFTER the denies.
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (&granted_roots, &explicit_user_grants, &data_dir);
    }
    #[cfg(target_os = "macos")]
    {
        add_macos_protected_denies(
            &mut caps,
            policy,
            &granted_roots,
            &protected,
            &explicit_user_grants,
            home.as_deref(),
            data_dir.as_deref(),
        )?;
    }

    // 8. Network mode: proxy-only + relays + B4/B5 direct allows & allow_listen.
    apply_network_policy(&mut caps, policy, &mut diagnostics)?;

    caps.deduplicate();

    Ok(CompiledPolicy {
        caps,
        seatbelt_profile: None,
        expanded_grants,
        skipped_implicit,
        diagnostics,
    })
}

/// Apply B2 keychain grants:
/// - macOS: allow the 5 Keychain/security Mach lookup services + Keychains dirs.
/// - Linux: connect grant on the secret-service D-Bus session bus socket.
fn apply_keychain_grants(
    caps: &mut CapabilitySet,
    policy: &GuardPolicy,
    home: Option<&Path>,
    expanded_grants: &mut Vec<(PathBuf, AccessMode)>,
    explicitly_granted_paths: &mut Vec<PathBuf>,
) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        for svc in MACOS_KEYCHAIN_MACH_SERVICES {
            caps.add_platform_rule(format!("(allow mach-lookup (global-name \"{svc}\"))"))
                .with_context(|| format!("add macOS keychain Mach lookup rule for {svc}"))?;
        }
        let user_mode = if policy.read_only {
            AccessMode::Read
        } else {
            AccessMode::ReadWrite
        };
        if let Some(h) = home {
            let user_kc = h.join("Library/Keychains");
            if let Some(canon) = try_add_existing(caps, &user_kc, user_mode) {
                expanded_grants.push((canon.clone(), user_mode));
                explicitly_granted_paths.push(canon);
            }
        }
        for sys_kc in ["/Library/Keychains", "/System/Library/Keychains"] {
            if let Some(canon) = try_add_existing(caps, Path::new(sys_kc), AccessMode::Read) {
                expanded_grants.push((canon.clone(), AccessMode::Read));
                explicitly_granted_paths.push(canon);
            }
        }
        let _ = policy;
    }

    #[cfg(target_os = "linux")]
    {
        let _ = (home, expanded_grants, explicitly_granted_paths);
        let (sockets, has_abstract) = resolve_linux_dbus_session_sockets(policy);
        if has_abstract {
            // Landlock V6 abstract-socket scoping would block abstract D-Bus session buses.
            caps.set_ipc_mode_mut(nono::IpcMode::Full);
        }
        for sock in sockets {
            try_add_unix_socket_connect(caps, &sock);
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (
            caps,
            policy,
            home,
            expanded_grants,
            explicitly_granted_paths,
        );
    }

    Ok(())
}

/// Parse `DBUS_SESSION_BUS_ADDRESS` into pathname Unix sockets plus whether any
/// `abstract=` socket transport is referenced (232 §17.2 B2, Linux).
#[must_use]
pub fn parse_dbus_session_sockets(addr: &str) -> (Vec<PathBuf>, bool) {
    let mut paths = Vec::new();
    let mut has_abstract = false;

    for entry in addr.split(';') {
        let Some(rest) = entry.trim().strip_prefix("unix:") else {
            continue;
        };
        for param in rest.split(',') {
            if let Some(raw_path) = param.strip_prefix("path=") {
                let decoded = decode_dbus_percent(raw_path);
                if !decoded.is_empty() {
                    let p = PathBuf::from(decoded);
                    if p.is_absolute() && !paths.contains(&p) {
                        paths.push(p);
                    }
                }
            } else if param.starts_with("abstract=") {
                has_abstract = true;
            }
        }
    }

    (paths, has_abstract)
}

#[cfg(target_os = "linux")]
fn resolve_linux_dbus_session_sockets(policy: &GuardPolicy) -> (Vec<PathBuf>, bool) {
    if let Some(addr) = policy.lookup_env("DBUS_SESSION_BUS_ADDRESS") {
        let (paths, has_abstract) = parse_dbus_session_sockets(&addr);
        if !paths.is_empty() || has_abstract {
            return (paths, has_abstract);
        }
    }
    let mut fallback = Vec::new();
    if let Some(xdg) = policy.lookup_env("XDG_RUNTIME_DIR") {
        let p = PathBuf::from(xdg).join("bus");
        if p.is_absolute() {
            fallback.push(p);
        }
    } else {
        // SAFETY: `geteuid` is always safe and side-effect-free on Unix.
        let uid = unsafe { libc::geteuid() };
        fallback.push(PathBuf::from(format!("/run/user/{uid}/bus")));
    }
    (fallback, false)
}

fn decode_dbus_percent(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Grant `UnixSocketCapability` (`Connect`) plus the corresponding `FsCapability`
/// required for `connect(2)` on both macOS Seatbelt and Linux Landlock (232 §17.2 B3).
fn try_add_unix_socket_connect(caps: &mut CapabilitySet, path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        tracing::debug!(socket = %path.display(), "skipping non-existent unix socket grant");
        return false;
    };
    let sock_res = if meta.is_dir() {
        UnixSocketCapability::new_dir(path, UnixSocketMode::Connect)
    } else {
        UnixSocketCapability::new_file(path, UnixSocketMode::Connect)
    };
    match sock_res {
        Ok(sock_cap) => {
            caps.add_unix_socket(sock_cap);
            // `nono` treats FsCapability and UnixSocketCapability as orthogonal layers;
            // connect(2) on a pathname socket also needs filesystem access on the socket node.
            try_add_existing(caps, path, AccessMode::ReadWrite);
            true
        }
        Err(err) => {
            tracing::debug!(socket = %path.display(), error = %err, "skipping unix socket capability");
            false
        }
    }
}

/// Apply network mode, exact-host relay ports, B4 direct allows, and B5 loopback / `allow_listen`.
fn apply_network_policy(
    caps: &mut CapabilitySet,
    policy: &GuardPolicy,
    diagnostics: &mut Vec<String>,
) -> anyhow::Result<()> {
    let mut listen_ports: Vec<u16> = policy
        .allow_listen
        .iter()
        .copied()
        .filter(|&p| p != 0)
        .collect();
    listen_ports.sort_unstable();
    listen_ports.dedup();

    let mut relay_ports: Vec<u16> = policy
        .relay_ports
        .iter()
        .copied()
        .filter(|&p| p != 0)
        .collect();
    relay_ports.sort_unstable();
    relay_ports.dedup();

    #[cfg(target_os = "macos")]
    {
        // Keep `bind_ports` empty in ProxyOnly on macOS because nono's `bind_ports` emits
        // blanket `(allow network-bind)` and `(allow network-inbound)` on all interfaces/ports.
        // Instead, we emit per-port loopback rules `(local tcp "localhost:<port>")` below.
        match policy.proxy_port {
            Some(port) => {
                caps.set_network_mode_mut(NetworkMode::ProxyOnly {
                    port,
                    bind_ports: Vec::new(),
                });
            }
            None => {
                caps.set_network_mode_mut(NetworkMode::Blocked);
                if !policy.direct_allows.is_empty()
                    || !relay_ports.is_empty()
                    || !listen_ports.is_empty()
                {
                    caps.add_platform_rule(
                        "(allow system-socket (socket-domain AF_INET) (socket-type SOCK_STREAM))",
                    )?;
                    caps.add_platform_rule(
                        "(allow system-socket (socket-domain AF_INET6) (socket-type SOCK_STREAM))",
                    )?;
                }
            }
        }

        let mut emitted_rules = BTreeSet::new();

        // §23.3: Per-session exact-host loopback relays (`localhost:<N>`).
        for port in relay_ports {
            let rule = format!("(allow network-outbound (remote tcp \"localhost:{port}\"))");
            if emitted_rules.insert(rule.clone()) {
                caps.add_platform_rule(rule)?;
            }
        }

        // B4 & B5 direct outbound TCP allows.
        // - Loopback rules emit strictly `(allow network-outbound (remote tcp "localhost:<port>"))`.
        // - Non-loopback `*:port` rules are ONLY kept in `strict` (for CIDRs without a single relay
        //   target) with an explicit `port-wide` warning in diagnostics (§23.3).
        for entry in &policy.direct_allows {
            if entry.port == 0 {
                continue;
            }
            if !entry.loopback {
                if policy.fence != Fence::Strict {
                    continue;
                }
                diagnostics.push(format!(
                    "port-wide: macOS Seatbelt cannot filter non-loopback {} by IP; allowing outbound *:{}",
                    entry.target, entry.port
                ));
            }
            let rule = seatbelt_direct_allow_rule(entry);
            if emitted_rules.insert(rule.clone()) {
                caps.add_platform_rule(rule)?;
            }
        }

        // B5 loopback bind/inbound permissions for `allow_listen`.
        for port in listen_ports {
            let bind_rule = format!("(allow network-bind (local tcp \"localhost:{port}\"))");
            let inbound_rule = format!("(allow network-inbound (local tcp \"localhost:{port}\"))");
            if emitted_rules.insert(bind_rule.clone()) {
                caps.add_platform_rule(bind_rule)?;
            }
            if emitted_rules.insert(inbound_rule.clone()) {
                caps.add_platform_rule(inbound_rule)?;
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        match policy.proxy_port {
            Some(port) => {
                caps.set_network_mode_mut(NetworkMode::ProxyOnly {
                    port,
                    bind_ports: listen_ports,
                });
            }
            None => {
                caps.set_network_mode_mut(NetworkMode::Blocked);
                for port in listen_ports {
                    caps.add_tcp_bind_port(port);
                }
            }
        }

        let mut connect_ports = BTreeSet::new();
        for port in relay_ports {
            if Some(port) != policy.proxy_port && connect_ports.insert(port) {
                caps.add_tcp_connect_port(port);
            }
        }
        // B4 & B5: Landlock V4+ NetPort(ConnectTcp) per port.
        for entry in &policy.direct_allows {
            if entry.port == 0 {
                continue;
            }
            if !entry.loopback {
                if policy.fence != Fence::Strict {
                    continue;
                }
                diagnostics.push(format!(
                    "port-wide: Linux Landlock NetPort cannot filter {} by IP; allowing TCP connect to port {}",
                    entry.target, entry.port
                ));
            }
            if Some(entry.port) != policy.proxy_port && connect_ports.insert(entry.port) {
                caps.add_tcp_connect_port(entry.port);
            }
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (listen_ports, relay_ports, diagnostics);
        match policy.proxy_port {
            Some(port) => {
                caps.set_network_mode_mut(NetworkMode::ProxyOnly {
                    port,
                    bind_ports: Vec::new(),
                });
            }
            None => {
                caps.set_network_mode_mut(NetworkMode::Blocked);
            }
        }
    }

    Ok(())
}

/// Format the macOS Seatbelt outbound rule for a [`DirectAllow`].
#[must_use]
pub fn seatbelt_direct_allow_rule(entry: &DirectAllow) -> String {
    if entry.loopback {
        format!(
            "(allow network-outbound (remote tcp \"localhost:{}\"))",
            entry.port
        )
    } else {
        format!("(allow network-outbound (remote tcp \"*:{}\"))", entry.port)
    }
}

/// Discover canonicalized git common dir and git dir for `cwd` via
/// `git rev-parse --git-common-dir --git-dir` (232 §17.2 B8).
///
/// Returns `None` if `cwd` is not inside a git repository or `git` is unavailable.
#[must_use]
pub fn discover_git_common_dir(cwd: &Path) -> Option<GitWorktreeDirs> {
    if !cwd.is_dir() {
        return None;
    }
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--git-common-dir", "--git-dir"])
        .current_dir(cwd)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8(output.stdout).ok()?;
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    let common_raw = lines.next()?;
    let git_dir_raw = lines.next()?;

    let resolve = |raw: &str| -> Option<PathBuf> {
        let p = Path::new(raw);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        abs.canonicalize().ok()
    };

    let common_dir = resolve(common_raw)?;
    let git_dir = resolve(git_dir_raw)?;
    if !common_dir.is_dir() {
        return None;
    }
    Some(GitWorktreeDirs {
        common_dir,
        git_dir,
    })
}

/// Grant git worktree common-dir subpaths (232 §17.2 B8):
/// - rw (or read if `read_only`): `objects/`, `refs/`, `logs/`, `worktrees/<name>/`,
///   `packed-refs`, `packed-refs.lock`, and direct `*.lock` files under `<common_dir>` and
///   `worktrees/<name>/` (`index.lock`, `HEAD.lock`)
/// - read: `HEAD`, `config`, `commondir`, `info`
fn add_git_common_dir_grants(
    caps: &mut CapabilitySet,
    git: &GitWorktreeDirs,
    read_only: bool,
    protected: &[PathBuf],
    expanded_grants: &mut Vec<(PathBuf, AccessMode)>,
    explicitly_granted_paths: &mut Vec<PathBuf>,
    skipped_implicit: &mut Vec<PathBuf>,
) -> anyhow::Result<()> {
    if is_inside_protected(&git.common_dir, protected) {
        skipped_implicit.push(git.common_dir.clone());
        return Ok(());
    }

    let rw_mode = if read_only {
        AccessMode::Read
    } else {
        AccessMode::ReadWrite
    };

    for sub in ["objects", "refs", "logs"] {
        let p = git.common_dir.join(sub);
        if let Some(canon) = try_add_existing(caps, &p, rw_mode) {
            expanded_grants.push((canon.clone(), rw_mode));
            explicitly_granted_paths.push(canon);
        }
    }

    // `packed-refs` (and `packed-refs.lock` if present) directly under `<common_dir>`.
    for rw_file in ["packed-refs", "packed-refs.lock"] {
        let p = git.common_dir.join(rw_file);
        if let Some(canon) = try_add_existing(caps, &p, rw_mode) {
            expanded_grants.push((canon.clone(), rw_mode));
            explicitly_granted_paths.push(canon);
        }
    }

    // Linked worktree admin dir (`<common_dir>/worktrees/<name>/`).
    let worktrees_root = git.common_dir.join("worktrees");
    let is_linked_worktree =
        git.git_dir != git.common_dir && git.git_dir.starts_with(&worktrees_root);
    if is_linked_worktree && let Some(canon) = try_add_existing(caps, &git.git_dir, rw_mode) {
        expanded_grants.push((canon.clone(), rw_mode));
        explicitly_granted_paths.push(canon);
    }

    for ro in ["HEAD", "config", "commondir", "info"] {
        let p = git.common_dir.join(ro);
        if let Some(canon) = try_add_existing(caps, &p, AccessMode::Read) {
            expanded_grants.push((canon.clone(), AccessMode::Read));
            explicitly_granted_paths.push(canon);
        }
    }

    // On macOS Seatbelt, allow create/write/rename of `packed-refs`, `packed-refs.lock`, and
    // direct `*.lock` files under `<common_dir>` (and `index.lock` / `HEAD.lock` / `*.lock` under
    // `worktrees/<name>/`) even when those files do not exist yet at policy compile time.
    #[cfg(target_os = "macos")]
    {
        use crate::seatbelt::{escape_seatbelt_string, glob_to_seatbelt_regex};

        let mut emitted = BTreeSet::new();
        let mut emit = |rule: String| -> anyhow::Result<()> {
            if emitted.insert(rule.clone()) {
                caps.add_platform_rule(rule)?;
            }
            Ok(())
        };

        for variant in path_variants(&git.common_dir) {
            let Some(common_str) = variant.to_str() else {
                continue;
            };
            let base = common_str.trim_end_matches('/');

            let packed_refs = format!("{base}/packed-refs");
            let packed_refs_esc = escape_seatbelt_string(&packed_refs)?;
            emit(format!(
                "(allow file-read* (literal \"{packed_refs_esc}\"))"
            ))?;

            if !read_only {
                emit(format!(
                    "(allow file-write* (literal \"{packed_refs_esc}\"))"
                ))?;

                let packed_lock = format!("{base}/packed-refs.lock");
                let packed_lock_esc = escape_seatbelt_string(&packed_lock)?;
                emit(format!(
                    "(allow file-read* (literal \"{packed_lock_esc}\"))"
                ))?;
                emit(format!(
                    "(allow file-write* (literal \"{packed_lock_esc}\"))"
                ))?;

                let lock_re = glob_to_seatbelt_regex(&format!("{base}/*.lock"))?;
                emit(format!("(allow file-read* (regex \"{lock_re}\"))"))?;
                emit(format!("(allow file-write* (regex \"{lock_re}\"))"))?;
            }
        }

        if is_linked_worktree && !read_only {
            for variant in path_variants(&git.git_dir) {
                let Some(wt_str) = variant.to_str() else {
                    continue;
                };
                let base = wt_str.trim_end_matches('/');
                for lock_file in ["index.lock", "HEAD.lock"] {
                    let full = format!("{base}/{lock_file}");
                    let esc = escape_seatbelt_string(&full)?;
                    emit(format!("(allow file-read* (literal \"{esc}\"))"))?;
                    emit(format!("(allow file-write* (literal \"{esc}\"))"))?;
                }
                let lock_re = glob_to_seatbelt_regex(&format!("{base}/*.lock"))?;
                emit(format!("(allow file-read* (regex \"{lock_re}\"))"))?;
                emit(format!("(allow file-write* (regex \"{lock_re}\"))"))?;
            }
        }
    }

    Ok(())
}

/// Expand leading `$VAR` / `${VAR}` and `~` in a path (used for sockets and CA bundles).
#[must_use]
pub fn expand_path_vars_and_tilde(
    raw: &Path,
    policy: &GuardPolicy,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let s = raw.to_str()?.trim();
    if s.is_empty() {
        return None;
    }

    let expanded = if let Some(rest) = s.strip_prefix("${") {
        let close = rest.find('}')?;
        let var_name = &rest[..close];
        let tail = &rest[close + 1..];
        let val = policy.lookup_env(var_name)?;
        format!("{val}{tail}")
    } else if let Some(rest) = s.strip_prefix('$') {
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        if end == 0 {
            return None;
        }
        let var_name = &rest[..end];
        let tail = &rest[end..];
        let val = policy.lookup_env(var_name)?;
        format!("{val}{tail}")
    } else {
        s.to_string()
    };

    let tilde_expanded = expand_tilde(&expanded, home).ok()?;
    let p = PathBuf::from(tilde_expanded);
    if p.as_os_str().is_empty() {
        None
    } else {
        Some(p)
    }
}

/// Platform-specific system read-only defaults.
fn system_read_dirs() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &[
            "/usr",
            "/bin",
            "/sbin",
            "/System",
            "/Library/Developer",
            "/Library/Frameworks",
            "/Library/Apple",
            "/opt/homebrew",
            "/usr/local",
            "/etc",
            "/private/etc",
            "/private/var/db/timezone",
            "/var/select",
            "/private/var/select",
        ]
    }
    #[cfg(target_os = "linux")]
    {
        &[
            "/usr",
            "/bin",
            "/sbin",
            "/lib",
            "/lib64",
            "/lib32",
            "/etc",
            "/opt/homebrew",
            "/usr/local",
            "/proc/self",
            "/sys/devices/system/cpu",
        ]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        &["/usr", "/bin", "/sbin", "/etc"]
    }
}

#[cfg(target_os = "macos")]
fn darwin_confstr_dir(name: libc::c_int) -> Option<PathBuf> {
    // SAFETY: POSIX `confstr` with a null buffer and 0 length returns the required buffer size.
    let len = unsafe { libc::confstr(name, std::ptr::null_mut(), 0) };
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len];
    // SAFETY: `buf` is valid for `len` bytes as returned by `confstr`.
    let written =
        unsafe { libc::confstr(name, buf.as_mut_ptr().cast::<libc::c_char>(), buf.len()) };
    if written == 0 {
        return None;
    }
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let raw = std::str::from_utf8(&buf[..nul]).ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    let trimmed = raw.trim_end_matches('/');
    let p = PathBuf::from(if trimmed.is_empty() { "/" } else { trimmed });
    p.is_absolute().then_some(p)
}

#[cfg(target_os = "macos")]
fn darwin_user_temp_and_cache_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for key in [
        libc::_CS_DARWIN_USER_TEMP_DIR,
        libc::_CS_DARWIN_USER_CACHE_DIR,
    ] {
        if let Some(dir) = darwin_confstr_dir(key) {
            if !out.contains(&dir) {
                out.push(dir.clone());
            }
            if let Ok(canon) = dir.canonicalize()
                && !out.contains(&canon)
            {
                out.push(canon);
            }
        }
    }
    out
}

#[cfg(target_os = "macos")]
fn add_macos_xcrun_db_rules(
    caps: &mut CapabilitySet,
    darwin_tmp: &Path,
    read_only: bool,
) -> anyhow::Result<()> {
    use crate::seatbelt::{escape_seatbelt_string, glob_to_seatbelt_regex};

    let mode = if read_only {
        AccessMode::Read
    } else {
        AccessMode::ReadWrite
    };
    let db = darwin_tmp.join("xcrun_db");
    let _ = try_add_existing(caps, &db, mode);

    let mut emitted = BTreeSet::new();
    let mut emit = |rule: String| -> anyhow::Result<()> {
        if emitted.insert(rule.clone()) {
            caps.add_platform_rule(rule)?;
        }
        Ok(())
    };
    for variant in path_variants(darwin_tmp) {
        let Some(tmp_str) = variant.to_str() else {
            continue;
        };
        let base = tmp_str.trim_end_matches('/');
        let db_esc = escape_seatbelt_string(&format!("{base}/xcrun_db"))?;
        emit(format!("(allow file-read* (literal \"{db_esc}\"))"))?;
        if !read_only {
            emit(format!("(allow file-write* (literal \"{db_esc}\"))"))?;
        }
        let glob_re = glob_to_seatbelt_regex(&format!("{base}/xcrun_db*"))?;
        emit(format!("(allow file-read* (regex \"{glob_re}\"))"))?;
        if !read_only {
            emit(format!("(allow file-write* (regex \"{glob_re}\"))"))?;
        }
    }
    Ok(())
}

fn system_tmp_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("/tmp"), PathBuf::from("/var/tmp")];
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from("/private/tmp"));
        dirs.push(PathBuf::from("/private/var/tmp"));
        for darwin_dir in darwin_user_temp_and_cache_dirs() {
            if !dirs.contains(&darwin_dir) {
                dirs.push(darwin_dir);
            }
        }
    }
    let env_tmp = std::env::temp_dir();
    if env_tmp.is_absolute() && !dirs.contains(&env_tmp) {
        dirs.push(env_tmp);
    }
    dirs
}

/// Collect both lexical and canonical forms of every protected path so symlinked
/// prefixes (`/var` vs `/private/var`) match reliably.
fn collect_protected_variants(home: Option<&Path>, data_dir: Option<&Path>) -> Vec<PathBuf> {
    let base = protected_paths(home, data_dir);
    let mut out = Vec::with_capacity(base.len() * 2);
    for p in base {
        out.push(p.clone());
        if let Ok(canon) = p.canonicalize()
            && canon != p
        {
            out.push(canon);
        } else if let Some(parent) = p.parent()
            && let Some(name) = p.file_name()
            && let Ok(canon_parent) = parent.canonicalize()
        {
            let canon_like = canon_parent.join(name);
            if canon_like != p {
                out.push(canon_like);
            }
        }
    }
    out
}

fn is_unsafe_implicit_root(path: &Path, home: Option<&Path>) -> bool {
    let check = |p: &Path| -> bool {
        if p == Path::new("/") || p == Path::new("/Users") || p == Path::new("/home") {
            return true;
        }
        if let Some(h) = home {
            if p == h {
                return true;
            }
            if let Ok(ch) = h.canonicalize()
                && p == ch
            {
                return true;
            }
        }
        false
    };
    if check(path) {
        return true;
    }
    if let Ok(canon) = path.canonicalize()
        && check(&canon)
    {
        return true;
    }
    false
}

/// True if `candidate` is equal to, inside, or an ancestor of any protected path.
fn overlaps_protected(candidate: &Path, protected: &[PathBuf], home: Option<&Path>) -> bool {
    if is_unsafe_implicit_root(candidate, home) {
        return true;
    }
    let canon = candidate.canonicalize().ok();
    for prot in protected {
        if paths_overlap(candidate, prot) {
            return true;
        }
        if let Some(c) = &canon
            && paths_overlap(c, prot)
        {
            return true;
        }
    }
    false
}

/// True if `candidate` is equal to or inside a protected path (but NOT a strict ancestor).
fn is_inside_protected(candidate: &Path, protected: &[PathBuf]) -> bool {
    let canon = candidate.canonicalize().ok();
    for prot in protected {
        if candidate.starts_with(prot) {
            return true;
        }
        if let Some(c) = &canon
            && c.starts_with(prot)
        {
            return true;
        }
    }
    false
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// True if a candidate CA bundle file or directory is (or is under / overlaps) a protected
/// path, a credential location, `policy.deny_paths`, the theuth `data_dir`, or
/// `<runtime>/guard-policies/` (B1).
fn is_denied_or_protected_ca_path(
    candidate: &Path,
    policy: &GuardPolicy,
    protected: &[PathBuf],
    home: Option<&Path>,
) -> bool {
    if overlaps_protected(candidate, protected, home) {
        return true;
    }

    let cand_variants = path_variants(candidate);

    // Reject anything under `<runtime>/guard-policies/` or `~/Library/Keychains` (when !keychain).
    let policies_dir = policy.effective_policy_dir();
    for pv in path_variants(&policies_dir) {
        if cand_variants.iter().any(|cv| paths_overlap(cv, &pv)) {
            return true;
        }
    }
    if !policy.keychain
        && let Some(h) = home
    {
        for kv in path_variants(&h.join("Library/Keychains")) {
            if cand_variants.iter().any(|cv| paths_overlap(cv, &kv)) {
                return true;
            }
        }
    }

    // Reject known credential files (e.g. ~/.aws/credentials, ~/.ssh/id_*, ~/.pgpass, etc.).
    if is_known_credential_file(candidate, home) {
        return true;
    }

    // Reject anything matching or overlapping `policy.deny_paths`.
    for raw_deny in &policy.deny_paths {
        let Some(expanded) = expand_path_vars_and_tilde(raw_deny, policy, home) else {
            continue;
        };
        if !expanded.is_absolute() {
            continue;
        }
        let expanded_str = expanded.to_string_lossy();
        if has_glob_meta(&expanded_str) {
            let is_ssh_id_glob = expanded_str.ends_with("/.ssh/id_*");
            if let Ok(matcher) = GlobBuilder::new(&expanded_str)
                .literal_separator(true)
                .build()
                .map(|g| g.compile_matcher())
            {
                for cv in &cand_variants {
                    if is_ssh_id_glob && cv.extension().and_then(|e| e.to_str()) == Some("pub") {
                        continue;
                    }
                    if matcher.is_match(cv) {
                        return true;
                    }
                }
            }
            if let Some(parent) = expanded.parent()
                && let Some(pat) = expanded.file_name().and_then(|n| n.to_str())
            {
                for pv in path_variants(parent) {
                    let full = pv.join(pat);
                    if let Some(full_str) = full.to_str()
                        && let Ok(matcher) = GlobBuilder::new(full_str)
                            .literal_separator(true)
                            .build()
                            .map(|g| g.compile_matcher())
                    {
                        for cv in &cand_variants {
                            if is_ssh_id_glob
                                && cv.extension().and_then(|e| e.to_str()) == Some("pub")
                            {
                                continue;
                            }
                            if matcher.is_match(cv) {
                                return true;
                            }
                        }
                    }
                }
            }
        } else {
            let deny_variants = path_variants(&expanded);
            if cand_variants
                .iter()
                .any(|cv| deny_variants.iter().any(|dv| paths_overlap(cv, dv)))
            {
                return true;
            }
        }
    }

    false
}

#[cfg(target_os = "macos")]
fn add_macos_protected_denies(
    caps: &mut CapabilitySet,
    policy: &GuardPolicy,
    granted_roots: &[PathBuf],
    protected: &[PathBuf],
    explicit_user_grants: &[(PathBuf, AccessMode)],
    home: Option<&Path>,
    data_dir: Option<&Path>,
) -> anyhow::Result<()> {
    use crate::seatbelt::{escape_seatbelt_string, glob_to_seatbelt_regex, is_narrow_carve_back};
    let root_variants: Vec<PathBuf> = granted_roots
        .iter()
        .flat_map(|r| path_variants(r))
        .collect();
    let covered_by_granted_root = |target: &Path| -> bool {
        let t_vars = path_variants(target);
        t_vars
            .iter()
            .any(|tv| root_variants.iter().any(|rv| tv.starts_with(rv)))
    };

    let policies_dir = policy.effective_policy_dir();
    let mut forbidden_roots: Vec<PathBuf> = vec![policies_dir.clone()];
    if let Some(d) = data_dir {
        forbidden_roots.push(d.to_path_buf());
    }

    // Collect all concrete deny targets: protected paths, guard-policies, ~/Library/Keychains
    // (when !keychain), and explicit policy.deny_paths.
    let mut deny_targets: Vec<PathBuf> = protected.to_vec();
    deny_targets.push(policies_dir);
    if !policy.keychain
        && let Some(h) = home
    {
        let user_kc = h.join("Library/Keychains");
        deny_targets.push(user_kc.clone());
        forbidden_roots.push(user_kc);
    }

    let mut deny_globs: Vec<String> = Vec::new();
    for raw_deny in &policy.deny_paths {
        let Some(expanded) = expand_path_vars_and_tilde(raw_deny, policy, home) else {
            continue;
        };
        if !expanded.is_absolute() {
            continue;
        }
        let expanded_str = expanded.to_string_lossy();
        if has_glob_meta(&expanded_str) {
            let is_ssh_id_glob = expanded_str.ends_with("/.ssh/id_*");
            deny_globs.push(expanded_str.clone().into_owned());
            let grant = GuardPathGrant {
                glob: expanded_str.into_owned(),
                write: false,
            };
            if let Ok(matches) = expand_glob_grant(&grant, home) {
                for m in matches {
                    if is_ssh_id_glob && m.extension().and_then(|e| e.to_str()) == Some("pub") {
                        continue;
                    }
                    deny_targets.push(m);
                }
            }
        } else {
            deny_targets.push(expanded);
        }
    }

    let mut emitted_rules = BTreeSet::new();
    let mut emitted_deny_targets: Vec<PathBuf> = Vec::new();

    // 1. Emit denies FIRST for every protected/denied path covered by a broad granted root.
    //    Never skip denying `~/.aws` just because a subpath like `~/.aws/sso/cache` is granted!
    for target in &deny_targets {
        if !covered_by_granted_root(target) {
            continue;
        }
        emitted_deny_targets.push(target.clone());
        for variant in path_variants(target) {
            let Some(prot_str) = variant.to_str() else {
                continue;
            };
            let escaped = escape_seatbelt_string(prot_str)?;
            let filter = if variant.is_file() {
                format!("(literal \"{escaped}\")")
            } else {
                format!("(subpath \"{escaped}\")")
            };
            for op in ["file-read*", "file-write*"] {
                let rule = format!("(deny {op} {filter})");
                if emitted_rules.insert(rule.clone()) {
                    caps.add_platform_rule(rule)
                        .with_context(|| format!("add macOS Seatbelt deny rule for {prot_str}"))?;
                }
            }
        }
    }

    // Emit regex denies for glob entries in `policy.deny_paths` whose parent is covered.
    for raw_glob in &deny_globs {
        let p = Path::new(raw_glob);
        let Some(parent) = p.parent() else {
            continue;
        };
        if !covered_by_granted_root(parent) {
            continue;
        }
        let Some(file_pat) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let is_ssh_id_glob = raw_glob.ends_with("/.ssh/id_*");
        for p_var in path_variants(parent) {
            let full_glob = p_var.join(file_pat);
            let Some(full_str) = full_glob.to_str() else {
                continue;
            };
            let re = glob_to_seatbelt_regex(full_str)?;
            for op in ["file-read*", "file-write*"] {
                let rule = format!("(deny {op} (regex \"{re}\"))");
                if emitted_rules.insert(rule.clone()) {
                    caps.add_platform_rule(rule)
                        .with_context(|| format!("add macOS Seatbelt glob deny for {full_str}"))?;
                }
            }
            if is_ssh_id_glob {
                let pub_glob = format!("{full_str}.pub");
                let pub_re = glob_to_seatbelt_regex(&pub_glob)?;
                let allow_pub = format!("(allow file-read* (regex \"{pub_re}\"))");
                if emitted_rules.insert(allow_pub.clone()) {
                    caps.add_platform_rule(allow_pub).with_context(|| {
                        format!("add macOS Seatbelt ssh .pub allow for {full_str}")
                    })?;
                }
            }
        }
    }

    // 2. Carve back AFTER denies ONLY narrow explicitly granted non-credential subpaths
    //    (e.g. `~/.aws/sso/cache/<sha1>.json`, `~/.aws/cli/cache`).
    let mut carve_seen = BTreeSet::new();
    for (grant_path, mode) in explicit_user_grants {
        if !is_narrow_carve_back(
            grant_path,
            &emitted_deny_targets,
            &deny_globs,
            &forbidden_roots,
            home,
        ) {
            continue;
        }
        for variant in path_variants(grant_path) {
            let Some(s) = variant.to_str() else {
                continue;
            };
            let escaped = escape_seatbelt_string(s)?;
            let filter = if variant.is_file() {
                format!("(literal \"{escaped}\")")
            } else {
                format!("(subpath \"{escaped}\")")
            };
            let read_rule = format!("(allow file-read* {filter})");
            if carve_seen.insert(read_rule.clone()) {
                caps.add_platform_rule(read_rule)
                    .with_context(|| format!("add macOS Seatbelt carve-back read rule for {s}"))?;
            }
            if *mode == AccessMode::ReadWrite && !policy.read_only {
                let write_rule = format!("(allow file-write* {filter})");
                if carve_seen.insert(write_rule.clone()) {
                    caps.add_platform_rule(write_rule).with_context(|| {
                        format!("add macOS Seatbelt carve-back write rule for {s}")
                    })?;
                }
            }
        }
    }

    Ok(())
}

/// Try adding an existing directory or file/device node to `caps`.
///
/// `nono::FsCapability::new_dir`/`new_file` canonicalizes `path` (realpath) while keeping
/// `original` so Seatbelt traverses symlinks cleanly (B8).
/// Returns the canonicalized `resolved` path when a capability was added.
fn try_add_existing(caps: &mut CapabilitySet, path: &Path, mode: AccessMode) -> Option<PathBuf> {
    let Ok(meta) = std::fs::metadata(path) else {
        return None;
    };
    let cap_res = if meta.is_dir() {
        nono::FsCapability::new_dir(path, mode)
    } else {
        nono::FsCapability::new_file(path, mode)
    };
    match cap_res {
        Ok(cap) => {
            let resolved = cap.resolved.clone();
            caps.add_fs(cap);
            Some(resolved)
        }
        Err(err) => {
            tracing::debug!(path = %path.display(), error = %err, "skipping path capability");
            None
        }
    }
}

/// Expand a single [`GuardPathGrant`] glob into concrete existing paths (bounded).
pub fn expand_glob_grant(
    grant: &GuardPathGrant,
    home: Option<&Path>,
) -> anyhow::Result<Vec<PathBuf>> {
    let expanded = expand_tilde(grant.glob.trim(), home)?;
    if !Path::new(&expanded).is_absolute() {
        anyhow::bail!("relative path grant '{}' is not allowed", grant.glob);
    }

    // Fast path 1: literal path (no glob metacharacters).
    if !has_glob_meta(&expanded) {
        let p = PathBuf::from(&expanded);
        return Ok(if p.exists() { vec![p] } else { Vec::new() });
    }

    // Fast path 2: `<literal_dir>/**` (recursive subtree grant).
    if let Some(prefix) = expanded.strip_suffix("/**")
        && !prefix.is_empty()
        && !has_glob_meta(prefix)
    {
        let p = PathBuf::from(prefix);
        return Ok(if p.exists() { vec![p] } else { Vec::new() });
    }

    // General glob: walk from the longest literal prefix directory.
    let prefix_dir = longest_literal_prefix(Path::new(&expanded));
    if !prefix_dir.is_dir() {
        return Ok(Vec::new());
    }

    let matcher = GlobBuilder::new(&expanded)
        .literal_separator(true)
        .build()
        .with_context(|| format!("compile glob '{}'", grant.glob))?
        .compile_matcher();

    // If pattern ends with `/**`, we can also short-circuit matching directories so
    // Landlock/Seatbelt gets one recursive directory capability per matching subtree.
    let subtree_matcher = expanded.strip_suffix("/**").and_then(|p| {
        GlobBuilder::new(p)
            .literal_separator(true)
            .build()
            .ok()
            .map(|g| g.compile_matcher())
    });

    let mut results = BTreeSet::new();
    let mut visited = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = vec![(prefix_dir, 0)];

    while let Some((dir, depth)) = stack.pop() {
        if visited >= MAX_WALK_ENTRIES || results.len() >= MAX_GLOB_MATCHES {
            break;
        }
        if depth > MAX_WALK_DEPTH {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        children.sort();
        for child in children {
            visited += 1;
            if visited > MAX_WALK_ENTRIES || results.len() >= MAX_GLOB_MATCHES {
                break;
            }
            let is_dir = child.is_dir();
            if is_dir
                && let Some(sm) = &subtree_matcher
                && sm.is_match(&child)
            {
                results.insert(child);
                continue;
            }
            if matcher.is_match(&child) {
                results.insert(child.clone());
            }
            if is_dir && depth < MAX_WALK_DEPTH {
                stack.push((child, depth + 1));
            }
        }
    }

    Ok(results.into_iter().collect())
}

fn expand_tilde(raw: &str, home: Option<&Path>) -> anyhow::Result<String> {
    if raw == "~" {
        let h = home.context("cannot expand '~': home directory unavailable")?;
        return Ok(h.to_string_lossy().into_owned());
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        let h = home.context("cannot expand '~/': home directory unavailable")?;
        return Ok(h.join(rest).to_string_lossy().into_owned());
    }
    Ok(raw.to_string())
}

fn has_glob_meta(s: &str) -> bool {
    s.contains('*') || s.contains('?') || s.contains('[') || s.contains('{')
}

fn longest_literal_prefix(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(s) => {
                if has_glob_meta(&s.to_string_lossy()) {
                    break;
                }
                out.push(s);
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presets::PRESET_TOOLCHAIN_CACHES;
    use runtime::SessionId;

    fn make_base_policy(
        home: &Path,
        config_dir: &Path,
        cwd: &Path,
        data_dir: &Path,
    ) -> GuardPolicy {
        GuardPolicy {
            version: POLICY_VERSION,
            session: SessionId::new(),
            env_names: vec!["test-env".to_string()],
            config_dir: config_dir.to_path_buf(),
            cwd: cwd.to_path_buf(),
            tmp_dir: Some(config_dir.join("tmp")),
            shell_state_file: None,
            read_only: false,
            is_pty: false,
            fence: Fence::Strict,
            deny_paths: Vec::new(),
            relay_ports: Vec::new(),
            paths: Vec::new(),
            presets: Vec::new(),
            sockets: Vec::new(),
            keychain: false,
            allow_listen: Vec::new(),
            direct_allows: Vec::new(),
            ca_paths: Vec::new(),
            env_vars: BTreeMap::new(),
            proxy_port: Some(41234),
            path_env: Some("/usr/bin:/bin".to_string()),
            data_dir: Some(data_dir.to_path_buf()),
            home_dir: Some(home.to_path_buf()),
        }
    }

    #[test]
    fn compile_sets_proxy_only_config_dir_read_and_cwd_access() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let tmp_dir = config_dir.join("tmp");
        let cwd = root.path().join("work");
        let data_dir = home.join(".theuth");
        for d in [&home, &config_dir, &tmp_dir, &cwd, &data_dir] {
            std::fs::create_dir_all(d).unwrap();
        }

        let policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        let compiled = compile_policy(&policy).unwrap();

        assert_eq!(
            *compiled.caps.network_mode(),
            NetworkMode::ProxyOnly {
                port: 41234,
                bind_ports: Vec::new(),
            }
        );

        let canon_cfg = config_dir.canonicalize().unwrap();
        let canon_cwd = cwd.canonicalize().unwrap();
        let canon_tmp = tmp_dir.canonicalize().unwrap();

        let has_cap = |target: &Path, mode: AccessMode| {
            compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == target && c.access == mode)
        };

        assert!(
            has_cap(&canon_cfg, AccessMode::Read),
            "config_dir must be Read"
        );
        assert!(
            has_cap(&canon_cwd, AccessMode::ReadWrite),
            "cwd must be ReadWrite"
        );
        assert!(
            has_cap(&canon_tmp, AccessMode::ReadWrite),
            "tmp_dir must be ReadWrite"
        );

        // Now verify read_only caps cwd to Read.
        let mut ro_policy = policy;
        ro_policy.read_only = true;
        let ro_compiled = compile_policy(&ro_policy).unwrap();
        assert!(
            ro_compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon_cwd && c.access == AccessMode::Read),
            "read_only must cap cwd to Read"
        );
    }

    #[test]
    fn protected_paths_never_granted_implicitly_even_via_path_env() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let cwd = root.path().join("work");
        let data_dir = home.join(".theuth");
        let aws_dir = home.join(".aws");
        let ssh_dir = home.join(".ssh");
        let kube_dir = home.join(".kube");
        let gcloud_dir = home.join(".config/gcloud");
        let azure_dir = home.join(".azure");
        let docker_dir = home.join(".docker");
        let safe_bin = home.join(".cargo/bin");

        for d in [
            &home,
            &config_dir,
            &cwd,
            &data_dir,
            &aws_dir,
            &ssh_dir,
            &kube_dir,
            &gcloud_dir,
            &azure_dir,
            &docker_dir,
            &safe_bin,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(aws_dir.join("credentials"), "dummy").unwrap();
        std::fs::write(docker_dir.join("config.json"), "{}").unwrap();
        std::fs::write(home.join(".netrc"), "dummy").unwrap();

        let mut policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        policy.path_env = Some(format!(
            "{}:{}:{}:{}:/usr/bin",
            home.display(),
            aws_dir.display(),
            data_dir.display(),
            safe_bin.display()
        ));

        let compiled = compile_policy(&policy).unwrap();

        let canon_home = home.canonicalize().unwrap();
        let canon_aws = aws_dir.canonicalize().unwrap();
        let canon_ssh = ssh_dir.canonicalize().unwrap();
        let canon_data = data_dir.canonicalize().unwrap();
        let canon_safe_bin = safe_bin.canonicalize().unwrap();

        let covers = |target: &Path| {
            compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| !c.is_file && target.starts_with(&c.resolved) || c.resolved == target)
        };

        assert!(!covers(&canon_home), "HOME must not be implicitly granted");
        assert!(!covers(&canon_aws), "~/.aws must not be implicitly granted");
        assert!(!covers(&canon_ssh), "~/.ssh must not be implicitly granted");
        assert!(
            !covers(&canon_data),
            "theuth data_dir must not be implicitly granted"
        );
        assert!(
            compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon_safe_bin && c.access == AccessMode::Read),
            "safe toolchain dir ~/.cargo/bin should be granted Read"
        );
    }

    #[test]
    fn glob_expansion_grants_only_matching_concrete_paths() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let cwd = root.path().join("work");
        let data_dir = home.join(".theuth");
        let sso_cache = home.join(".aws/sso/cache");
        let aws_creds = home.join(".aws/credentials");
        let proj_a = home.join("projects/alpha/cfg");
        let proj_b = home.join("projects/beta/cfg");

        for d in [
            &home,
            &config_dir,
            &cwd,
            &data_dir,
            &sso_cache,
            &proj_a,
            &proj_b,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&aws_creds, "dummy").unwrap();
        std::fs::write(proj_a.join("env.yaml"), "a: 1").unwrap();
        std::fs::write(proj_b.join("env.yaml"), "b: 2").unwrap();

        let mut policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        policy.paths = vec![
            GuardPathGrant {
                glob: "~/.aws/sso/cache/**".to_string(),
                write: false,
            },
            GuardPathGrant {
                glob: "~/projects/*/cfg/*.yaml".to_string(),
                write: true,
            },
        ];

        let compiled = compile_policy(&policy).unwrap();
        let canon_sso = sso_cache.canonicalize().unwrap();
        let canon_creds = aws_creds.canonicalize().unwrap();
        let canon_a_yaml = proj_a.join("env.yaml").canonicalize().unwrap();
        let canon_b_yaml = proj_b.join("env.yaml").canonicalize().unwrap();

        assert!(
            compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon_sso && c.access == AccessMode::Read)
        );
        assert!(
            !compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| canon_creds.starts_with(&c.resolved)),
            "~/.aws/credentials must remain ungranted even when ~/.aws/sso/cache/** is granted"
        );
        assert!(
            compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon_a_yaml
                    && c.access == AccessMode::ReadWrite
                    && c.is_file)
        );
        assert!(
            compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon_b_yaml
                    && c.access == AccessMode::ReadWrite
                    && c.is_file)
        );
    }

    #[test]
    fn b1_presets_compile_toolchain_caches_rw_and_rustup_ro() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let cwd = root.path().join("work");
        let data_dir = home.join(".theuth");
        let cache = home.join(".cache");
        let cargo_reg = home.join(".cargo/registry");
        let rustup = home.join(".rustup");
        let uv_cache = home.join(".local/share/uv");
        for d in [
            &home,
            &config_dir,
            &cwd,
            &data_dir,
            &cache,
            &cargo_reg,
            &rustup,
            &uv_cache,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }

        let mut policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        policy.presets = vec![PRESET_TOOLCHAIN_CACHES.to_string()];

        let compiled = compile_policy(&policy).unwrap();
        let has = |p: &Path, mode: AccessMode| {
            let canon = p.canonicalize().unwrap();
            compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon && c.access == mode)
        };
        assert!(has(&cache, AccessMode::ReadWrite));
        assert!(has(&cargo_reg, AccessMode::ReadWrite));
        assert!(has(&uv_cache, AccessMode::ReadWrite));
        assert!(has(&rustup, AccessMode::Read), "~/.rustup must stay Read");
    }

    #[test]
    fn b2_keychain_compiles_platform_rules_and_dbus_parser() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let cwd = root.path().join("work");
        let data_dir = home.join(".theuth");
        let user_kc = home.join("Library/Keychains");
        for d in [&home, &config_dir, &cwd, &data_dir, &user_kc] {
            std::fs::create_dir_all(d).unwrap();
        }

        let mut policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        policy.keychain = true;

        let compiled = compile_policy(&policy).unwrap();

        #[cfg(target_os = "macos")]
        {
            for svc in MACOS_KEYCHAIN_MACH_SERVICES {
                let expected = format!("(allow mach-lookup (global-name \"{svc}\"))");
                assert!(
                    compiled.caps.platform_rules().contains(&expected),
                    "missing macOS keychain rule: {expected}"
                );
            }
            let canon_kc = user_kc.canonicalize().unwrap();
            assert!(
                compiled
                    .caps
                    .fs_capabilities()
                    .iter()
                    .any(|c| c.resolved == canon_kc && c.access == AccessMode::ReadWrite)
            );
        }

        // Cross-platform unit test for Linux D-Bus address parsing.
        let (socks, has_abs) = parse_dbus_session_sockets(
            "unix:path=/run/user/1000/bus,guid=abc;unix:abstract=/tmp/dbus-123",
        );
        assert_eq!(socks, vec![PathBuf::from("/run/user/1000/bus")]);
        assert!(has_abs);
    }

    #[test]
    #[cfg(unix)]
    fn b3_sockets_expand_ssh_auth_sock_and_grant_connect() {
        use std::os::unix::net::UnixListener;

        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let cwd = root.path().join("work");
        let data_dir = home.join(".theuth");
        for d in [&home, &config_dir, &cwd, &data_dir] {
            std::fs::create_dir_all(d).unwrap();
        }

        let sock_path = root.path().join("agent.sock");
        let _listener = UnixListener::bind(&sock_path).unwrap();

        let mut policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        policy.sockets = vec![PathBuf::from("$SSH_AUTH_SOCK")];
        policy.env_vars.insert(
            "SSH_AUTH_SOCK".to_string(),
            sock_path.to_string_lossy().into_owned(),
        );

        let compiled = compile_policy(&policy).unwrap();
        let canon_sock = sock_path.canonicalize().unwrap();
        assert!(
            compiled
                .caps
                .unix_socket_capabilities()
                .iter()
                .any(|c| c.resolved == canon_sock && c.mode == UnixSocketMode::Connect),
            "expected UnixSocketCapability Connect for {}",
            canon_sock.display()
        );
    }

    #[test]
    fn b4_b5_direct_allows_and_allow_listen_compile_correctly() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let cwd = root.path().join("work");
        let data_dir = home.join(".theuth");
        for d in [&home, &config_dir, &cwd, &data_dir] {
            std::fs::create_dir_all(d).unwrap();
        }

        let mut policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        policy.direct_allows = vec![
            DirectAllow {
                target: "localhost".to_string(),
                port: 5432,
                loopback: true,
            },
            DirectAllow {
                target: "10.40.0.5".to_string(),
                port: 6379,
                loopback: false,
            },
        ];
        policy.allow_listen = vec![3000, 8080];

        let compiled = compile_policy(&policy).unwrap();

        #[cfg(target_os = "macos")]
        {
            let rules = compiled.caps.platform_rules();
            assert!(
                rules.contains(
                    &"(allow network-outbound (remote tcp \"localhost:5432\"))".to_string()
                )
            );
            assert!(
                rules.contains(&"(allow network-outbound (remote tcp \"*:6379\"))".to_string())
            );
            assert!(
                rules.contains(&"(allow network-bind (local tcp \"localhost:3000\"))".to_string())
            );
            assert!(
                rules.contains(
                    &"(allow network-inbound (local tcp \"localhost:3000\"))".to_string()
                )
            );
            assert!(
                rules.contains(&"(allow network-bind (local tcp \"localhost:8080\"))".to_string())
            );
            assert!(
                rules.contains(
                    &"(allow network-inbound (local tcp \"localhost:8080\"))".to_string()
                )
            );
        }

        #[cfg(target_os = "linux")]
        {
            assert!(compiled.caps.tcp_connect_ports().contains(&5432));
            assert!(compiled.caps.tcp_connect_ports().contains(&6379));
            assert_eq!(
                *compiled.caps.network_mode(),
                NetworkMode::ProxyOnly {
                    port: 41234,
                    bind_ports: vec![3000, 8080],
                }
            );
        }
    }

    #[test]
    fn b7_ca_bundle_paths_granted_readonly() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let cwd = root.path().join("work");
        let data_dir = home.join(".theuth");
        let ca_dir = root.path().join("corp-certs");
        for d in [&home, &config_dir, &cwd, &data_dir, &ca_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        let ca_file = root.path().join("corp-ca.pem");
        std::fs::write(&ca_file, "-----BEGIN CERTIFICATE-----\n").unwrap();

        let mut policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        policy.ca_paths = vec![ca_file.clone(), ca_dir.clone()];

        let compiled = compile_policy(&policy).unwrap();
        let canon_file = ca_file.canonicalize().unwrap();
        let canon_dir = ca_dir.canonicalize().unwrap();

        assert!(
            compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon_file && c.access == AccessMode::Read && c.is_file)
        );
        assert!(
            compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon_dir && c.access == AccessMode::Read && !c.is_file)
        );
    }

    #[test]
    #[cfg(unix)]
    fn b8_canonicalizes_symlink_grants_and_adds_git_worktree_common_dir() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let data_dir = home.join(".theuth");
        let real_dotfiles = root.path().join("dotfiles");
        let linked_config = home.join("linked-cfg");
        let repo = root.path().join("main-repo");
        let worktree = root.path().join("wt-feature");
        for d in [&home, &config_dir, &data_dir, &real_dotfiles, &repo] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(real_dotfiles.join("tool.toml"), "ok = true\n").unwrap();
        std::os::unix::fs::symlink(&real_dotfiles, &linked_config).unwrap();

        // Create a real git repo + linked worktree.
        let run_git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        run_git(&repo, &["add", "README.md"]);
        run_git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
        );
        run_git(
            &repo,
            &["worktree", "add", "-b", "feat", worktree.to_str().unwrap()],
        );

        let mut policy = make_base_policy(&home, &config_dir, &worktree, &data_dir);
        policy.paths = vec![GuardPathGrant {
            glob: "~/linked-cfg/**".to_string(),
            write: false,
        }];

        let compiled = compile_policy(&policy).unwrap();

        // Symlinked grant canonicalizes to real_dotfiles.
        let canon_dotfiles = real_dotfiles.canonicalize().unwrap();
        assert!(
            compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon_dotfiles && c.access == AccessMode::Read)
        );

        // Git common dir subpaths granted: objects/refs/logs/worktrees/wt-feature rw + HEAD/config read.
        let common_dir = repo.join(".git").canonicalize().unwrap();
        let has = |p: PathBuf, mode: AccessMode| {
            let canon = p.canonicalize().unwrap();
            compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon && c.access == mode)
        };
        assert!(has(common_dir.join("objects"), AccessMode::ReadWrite));
        assert!(has(common_dir.join("refs"), AccessMode::ReadWrite));
        assert!(has(common_dir.join("logs"), AccessMode::ReadWrite));
        assert!(has(
            common_dir.join("worktrees/wt-feature"),
            AccessMode::ReadWrite
        ));
        assert!(has(common_dir.join("HEAD"), AccessMode::Read));
        assert!(has(common_dir.join("config"), AccessMode::Read));

        // B8: packed-refs, packed-refs.lock, direct *.lock under common_dir, and
        // worktrees/<name>/{index.lock, HEAD.lock} are allowed on macOS; existing packed-refs
        // is ReadWrite (not Read) unless read_only.
        std::fs::write(common_dir.join("packed-refs"), "# pack-refs\n").unwrap();
        let compiled_with_packed = compile_policy(&policy).unwrap();
        let canon_packed = common_dir.join("packed-refs").canonicalize().unwrap();
        assert!(
            compiled_with_packed
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon_packed && c.access == AccessMode::ReadWrite),
            "existing packed-refs must be ReadWrite when not read_only"
        );
        #[cfg(target_os = "macos")]
        {
            let rules = compiled_with_packed.caps.platform_rules();
            let base = common_dir.to_string_lossy();
            let wt_base = common_dir.join("worktrees/wt-feature");
            let wt_str = wt_base.to_string_lossy();
            assert!(
                rules.iter().any(|r| {
                    r == &format!("(allow file-write* (literal \"{base}/packed-refs\"))")
                }),
                "missing packed-refs write rule"
            );
            assert!(
                rules.iter().any(|r| {
                    r == &format!("(allow file-write* (literal \"{base}/packed-refs.lock\"))")
                }),
                "missing packed-refs.lock write rule"
            );
            assert!(
                rules
                    .iter()
                    .any(|r| r.starts_with("(allow file-write* (regex \"^")
                        && r.contains("[^/]+\\\\.lock$\"))")),
                "missing direct *.lock regex rule: {rules:?}"
            );
            assert!(
                rules.iter().any(|r| {
                    r == &format!("(allow file-write* (literal \"{wt_str}/index.lock\"))")
                }),
                "missing worktree index.lock write rule"
            );
            assert!(
                rules.iter().any(|r| {
                    r == &format!("(allow file-write* (literal \"{wt_str}/HEAD.lock\"))")
                }),
                "missing worktree HEAD.lock write rule"
            );
        }

        // In read_only mode, packed-refs is capped to Read and no lock write rules are emitted.
        let mut ro_policy = policy;
        ro_policy.read_only = true;
        let compiled_ro = compile_policy(&ro_policy).unwrap();
        assert!(
            compiled_ro
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon_packed && c.access == AccessMode::Read),
            "read_only must cap packed-refs to Read"
        );
        #[cfg(target_os = "macos")]
        {
            let ro_rules = compiled_ro.caps.platform_rules();
            assert!(
                !ro_rules.iter().any(|r| r.contains("packed-refs.lock")),
                "read_only must not emit packed-refs.lock write rules"
            );
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn b8_grants_darwin_user_temp_and_cache_dirs_rw() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let cwd = root.path().join("work");
        let data_dir = home.join(".theuth");
        for d in [&home, &config_dir, &cwd, &data_dir] {
            std::fs::create_dir_all(d).unwrap();
        }

        let policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        let compiled = compile_policy(&policy).unwrap();

        for key in [
            libc::_CS_DARWIN_USER_TEMP_DIR,
            libc::_CS_DARWIN_USER_CACHE_DIR,
        ] {
            let dir = darwin_confstr_dir(key).expect("macOS confstr dir");
            let canon = dir.canonicalize().unwrap();
            assert!(
                compiled
                    .caps
                    .fs_capabilities()
                    .iter()
                    .any(|c| c.resolved == canon && c.access == AccessMode::ReadWrite),
                "expected ReadWrite capability for macOS per-user dir {}",
                canon.display()
            );
        }
    }

    #[test]
    fn strict_fence_emits_relay_localhost_rules_and_port_wide_warning_for_cidr() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let cwd = root.path().join("work");
        let data_dir = home.join(".theuth");
        for d in [&home, &config_dir, &cwd, &data_dir] {
            std::fs::create_dir_all(d).unwrap();
        }

        let mut policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        policy.relay_ports = vec![44222];
        policy.direct_allows = vec![DirectAllow {
            target: "10.50.0.0/16".to_string(),
            port: 6379,
            loopback: false,
        }];

        let compiled = compile_policy(&policy).unwrap();
        assert!(compiled.seatbelt_profile.is_none());
        #[cfg(target_os = "macos")]
        {
            assert!(
                compiled
                    .caps
                    .platform_rules()
                    .iter()
                    .any(|r| { r == "(allow network-outbound (remote tcp \"localhost:44222\"))" })
            );
            assert!(
                compiled
                    .caps
                    .platform_rules()
                    .iter()
                    .any(|r| { r == "(allow network-outbound (remote tcp \"*:6379\"))" })
            );
        }
        assert!(
            compiled
                .diagnostics
                .iter()
                .any(|d| d.contains("port-wide") && d.contains("6379")),
            "expected port-wide warning in diagnostics, got {:?}",
            compiled.diagnostics
        );
    }

    #[test]
    fn open_and_standard_compile_policy_build_permissive_seatbelt_profile() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let cwd = root.path().join("work");
        let data_dir = home.join(".theuth");
        for d in [&home, &config_dir, &cwd, &data_dir] {
            std::fs::create_dir_all(d).unwrap();
        }

        let mut open_policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        open_policy.fence = Fence::Open;
        open_policy.proxy_port = None;
        open_policy.deny_paths = vec![PathBuf::from("~/.aws/credentials")];

        let compiled_open = compile_policy(&open_policy).unwrap();
        assert_eq!(*compiled_open.caps.network_mode(), NetworkMode::AllowAll);
        let open_sb = compiled_open.seatbelt_profile.as_deref().unwrap();
        assert!(open_sb.contains("(allow default)"));
        assert!(!open_sb.contains("(deny network*)"));

        let mut std_policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        std_policy.fence = Fence::Standard;
        std_policy.relay_ports = vec![44333];
        std_policy.deny_paths = vec![PathBuf::from("~/.aws/credentials")];

        let compiled_std = compile_policy(&std_policy).unwrap();
        let std_sb = compiled_std.seatbelt_profile.as_deref().unwrap();
        assert!(std_sb.contains("(deny network*)"));
        assert!(std_sb.contains("localhost:41234"));
        assert!(std_sb.contains("localhost:44333"));
    }

    #[test]
    fn b1_ca_file_inside_protected_deny_or_data_dir_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let cwd = root.path().join("work");
        let data_dir = home.join(".theuth");
        let aws_dir = home.join(".aws");
        let ssh_dir = home.join(".ssh");
        let custom_deny_dir = root.path().join("custom-secret");
        let safe_ca_dir = root.path().join("corp-ca");
        for d in [
            &home,
            &config_dir,
            &cwd,
            &data_dir,
            &aws_dir,
            &ssh_dir,
            &custom_deny_dir,
            &safe_ca_dir,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        let aws_creds = aws_dir.join("credentials");
        let ssh_key = ssh_dir.join("id_ed25519");
        let vault_file = data_dir.join("vault.bin");
        let denied_file = custom_deny_dir.join("secret.pem");
        let safe_ca = safe_ca_dir.join("corp-root.pem");
        for f in [&aws_creds, &ssh_key, &vault_file, &denied_file, &safe_ca] {
            std::fs::write(f, "DATA").unwrap();
        }

        let mut policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        policy.deny_paths = vec![custom_deny_dir.clone()];
        policy.ca_paths = vec![
            aws_creds.clone(),
            ssh_key.clone(),
            vault_file.clone(),
            denied_file.clone(),
            safe_ca.clone(),
        ];

        let compiled = compile_policy(&policy).unwrap();
        let has_cap = |p: &Path| {
            let canon = p.canonicalize().unwrap();
            compiled
                .caps
                .fs_capabilities()
                .iter()
                .any(|c| c.resolved == canon)
        };

        assert!(
            !has_cap(&aws_creds),
            "CA file ~/.aws/credentials must be rejected"
        );
        assert!(
            !has_cap(&ssh_key),
            "CA file ~/.ssh/id_ed25519 must be rejected"
        );
        assert!(
            !has_cap(&vault_file),
            "CA file inside data_dir must be rejected"
        );
        assert!(
            !has_cap(&denied_file),
            "CA file inside deny_paths must be rejected"
        );
        assert!(
            has_cap(&safe_ca),
            "legitimate corp CA file outside protected areas must be allowed"
        );
    }

    #[test]
    fn b5_strict_broad_grant_denies_aws_and_carves_back_only_narrow_subpaths() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let cwd = root.path().join("work");
        let data_dir = home.join(".theuth");
        let sso_cache = home.join(".aws/sso/cache");
        let cli_cache = home.join(".aws/cli/cache");
        let sso_tok = sso_cache.join("a1b2c3.json");
        let aws_creds = home.join(".aws/credentials");
        for d in [&home, &config_dir, &cwd, &data_dir, &sso_cache, &cli_cache] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&sso_tok, "{}").unwrap();
        std::fs::write(&aws_creds, "SECRET").unwrap();

        let mut policy = make_base_policy(&home, &config_dir, &cwd, &data_dir);
        policy.paths = vec![
            GuardPathGrant {
                glob: "~/**".to_string(),
                write: true,
            },
            GuardPathGrant {
                glob: "~/.aws/sso/cache/a1b2c3.json".to_string(),
                write: true,
            },
            GuardPathGrant {
                glob: "~/.aws/cli/cache/**".to_string(),
                write: true,
            },
            GuardPathGrant {
                glob: "~/.aws/credentials".to_string(),
                write: false,
            },
        ];

        let compiled = compile_policy(&policy).unwrap();

        #[cfg(target_os = "macos")]
        {
            let rules = compiled.caps.platform_rules();
            let canon_aws = home.join(".aws").canonicalize().unwrap();
            let canon_sso = sso_tok.canonicalize().unwrap();
            let canon_cli = cli_cache.canonicalize().unwrap();
            let canon_creds = aws_creds.canonicalize().unwrap();

            let deny_aws_idx = rules
                .iter()
                .position(|r| {
                    r == &format!("(deny file-read* (subpath \"{}\"))", canon_aws.display())
                })
                .expect("must deny ~/.aws even when ~/.aws/sso/cache is granted");
            let allow_sso_idx = rules
                .iter()
                .position(|r| {
                    r == &format!("(allow file-read* (literal \"{}\"))", canon_sso.display())
                })
                .expect("must carve back narrow ~/.aws/sso/cache/<sha1>.json");
            let allow_cli_idx = rules
                .iter()
                .position(|r| {
                    r == &format!("(allow file-read* (subpath \"{}\"))", canon_cli.display())
                })
                .expect("must carve back narrow ~/.aws/cli/cache");
            assert!(
                allow_sso_idx > deny_aws_idx && allow_cli_idx > deny_aws_idx,
                "narrow carve-backs must appear AFTER ~/.aws deny"
            );
            assert!(
                !rules.iter().any(|r| r.starts_with("(allow ")
                    && r.contains(&canon_creds.to_string_lossy().to_string())),
                "credential file must never be carved back"
            );

            // Control chars / quotes in deny_paths must fail closed (return Err).
            let mut bad_policy = policy.clone();
            bad_policy.deny_paths.push(home.join("evil\"quoted"));
            assert!(
                compile_policy(&bad_policy).is_err(),
                "quote in SBPL path must fail closed"
            );
            let mut bad_ctrl = policy;
            bad_ctrl.deny_paths.push(home.join("evil\ninjected"));
            assert!(
                compile_policy(&bad_ctrl).is_err(),
                "control char in SBPL path must fail closed"
            );
        }
    }
}
