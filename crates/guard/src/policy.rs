//! JSON guard policy file format written (`0600`) for `t guard-exec` and unlinked on apply.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use access_rules::Fence;
use anyhow::Context;
use runtime::SessionId;
use serde::{Deserialize, Serialize};
use tools::spawn_wrap::GuardPathGrant;

/// Current JSON schema version for [`GuardPolicy`].
pub const POLICY_VERSION: u32 = 1;

/// Subdirectory under `<runtime>` holding short-lived guard policy files (mode `0700`,
/// outside per-session `config_dir`).
pub const GUARD_POLICIES_SUBDIR: &str = "guard-policies";

/// Internal `GuardPolicy::env_vars` key storing the exact daemon-side policy directory
/// so `t guard-exec` denies the daemon's real policy dir even after child `TMPDIR` is rewritten.
pub const GUARD_POLICY_DIR_ENV_KEY: &str = "THEUTH_GUARD_POLICY_DIR";

/// Daemon-private directory holding short-lived guard policy files
/// (`<runtime>/guard-policies/`, mode `0700`, outside per-session `config_dir`).
#[must_use]
pub fn default_guard_policies_dir() -> PathBuf {
    dirs::runtime_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("theuth")
        .join(GUARD_POLICIES_SUBDIR)
}

/// Environment variables naming custom CA certificate bundles or directories (232 §17.2 B7).
pub const CA_BUNDLE_ENV_VARS: &[&str] = &[
    "AWS_CA_BUNDLE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "REQUESTS_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "CURL_CA_BUNDLE",
];

/// A kernel-level direct outbound allow entry compiled from host rules with an explicit port
/// (232 §17.2 B4 & B5).
///
/// - Exact IP (`10.40.0.5:5432`) and CIDR (`10.40.0.0/16:5432`) rules compile directly.
/// - Loopback rules (`localhost:5432`, `127.0.0.1:5432`, `[::1]:5432`) set `loopback: true`.
/// - Exact `hostname:port` rules are resolved to validated IPs at `configure_session` and
///   refreshed periodically (every 5 min; affects new spawns only).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DirectAllow {
    /// Concrete target representation (`"localhost"`, an IP literal, or a CIDR).
    pub target: String,
    /// Explicit destination TCP port.
    pub port: u16,
    /// True when the destination is strictly loopback (`localhost`, `127.0.0.0/8`, `::1`).
    #[serde(default)]
    pub loopback: bool,
}

/// Serialized guard policy handed from the daemon to `t guard-exec --policy <file>`.
///
/// Written with owner-only (`0600`) permissions into the session config dir and
/// unlinked immediately by `t guard-exec` upon reading, before `Sandbox::apply_auto`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardPolicy {
    /// Schema version (must equal [`POLICY_VERSION`]).
    pub version: u32,
    /// Owning session identifier.
    pub session: SessionId,
    /// Active environment names (for diagnostics).
    #[serde(default)]
    pub env_names: Vec<String>,
    /// Session config directory (granted read-only to the sandboxed child).
    pub config_dir: PathBuf,
    /// Working directory for the command (`readwrite` unless `read_only`).
    pub cwd: PathBuf,
    /// Per-session writable temporary directory (e.g. `<config_dir>/tmp`).
    #[serde(default)]
    pub tmp_dir: Option<PathBuf>,
    /// Optional single-file `shell-state.json` granted `readwrite` for `wrap_shell`
    /// state persistence while keeping `config_dir` itself strictly read-only.
    #[serde(default)]
    pub shell_state_file: Option<PathBuf>,
    /// When true, `cwd`, presets, worktree dirs, and path grants are capped at read-only.
    #[serde(default)]
    pub read_only: bool,
    /// When true, grants PTY device access (`/dev/tty`, `/dev/ptmx`).
    #[serde(default)]
    pub is_pty: bool,
    /// Enforcement fence level (`open` | `standard` | `strict`, §20.2, §23.3).
    #[serde(default)]
    pub fence: Fence,
    /// Credential and sensitive paths denied in `open` and `standard` fences (§23.3).
    #[serde(default)]
    pub deny_paths: Vec<PathBuf>,
    /// Local loopback TCP ports bound by per-session relays (`127.0.0.1:N`, §23.3).
    #[serde(default)]
    pub relay_ports: Vec<u16>,
    /// Environment filesystem grants (globs expanded to concrete existing paths at compile time).
    #[serde(default)]
    pub paths: Vec<GuardPathGrant>,
    /// Built-in filesystem preset names (e.g. `"toolchain-caches"`, §17.2 B1).
    #[serde(default)]
    pub presets: Vec<String>,
    /// Unix domain socket connect grants (e.g. `$SSH_AUTH_SOCK`, `/var/run/docker.sock`, §17.2 B3).
    #[serde(default)]
    pub sockets: Vec<PathBuf>,
    /// When true, allow OS keychain access (macOS Mach lookups + Keychains dirs;
    /// Linux secret-service D-Bus session socket, §17.2 B2).
    #[serde(default)]
    pub keychain: bool,
    /// Loopback TCP ports the guarded process is permitted to bind and listen on (§17.2 B5).
    #[serde(default)]
    pub allow_listen: Vec<u16>,
    /// Direct kernel-level outbound TCP allows compiled from explicit `ip:port`, `cidr:port`,
    /// `localhost:port`, and resolved `hostname:port` rules (§17.2 B4 & B5).
    #[serde(default)]
    pub direct_allows: Vec<DirectAllow>,
    /// Extra CA bundle files or directories granted read-only from spawn env vars (§17.2 B7).
    #[serde(default)]
    pub ca_paths: Vec<PathBuf>,
    /// Selected expansion environment variables captured from the spawn env (e.g.
    /// `SSH_AUTH_SOCK`, `DBUS_SESSION_BUS_ADDRESS`, `XDG_RUNTIME_DIR`, `TMPDIR`).
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
    /// Session loopback proxy port (`127.0.0.1:<port>`). `None` blocks all network
    /// except explicit `direct_allows` / `allow_listen`.
    #[serde(default)]
    pub proxy_port: Option<u16>,
    /// Optional `$PATH` snapshot used to derive read-only toolchain directories.
    #[serde(default)]
    pub path_env: Option<String>,
    /// Explicit theuth data dir (never implicitly granted unless named by a grant).
    #[serde(default)]
    pub data_dir: Option<PathBuf>,
    /// Explicit user home dir (defaults to `dirs::home_dir()` if omitted).
    #[serde(default)]
    pub home_dir: Option<PathBuf>,
}

impl GuardPolicy {
    /// Serialize and write this policy atomically with `0600` permissions inside a `0700` directory.
    pub fn write_private(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            platform::files::private_dir(parent)
                .with_context(|| format!("create policy dir {}", parent.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let meta = std::fs::symlink_metadata(parent)
                    .with_context(|| format!("stat policy dir {}", parent.display()))?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    anyhow::bail!(
                        "guard policy directory {} is not a real directory",
                        parent.display()
                    );
                }
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                    .with_context(|| format!("chmod 0700 policy dir {}", parent.display()))?;
            }
        }
        let bytes = serde_json::to_vec_pretty(self).context("serialize guard policy")?;
        platform::files::write_private(path, &bytes)
            .with_context(|| format!("write guard policy {}", path.display()))?;
        Ok(())
    }

    /// Read and immediately unlink a policy file (best-effort unlink even on parse failure).
    pub fn read_and_unlink(path: &Path) -> anyhow::Result<Self> {
        let bytes =
            std::fs::read(path).with_context(|| format!("read guard policy {}", path.display()));
        // Always unlink right after reading so the policy file never lingers for the child.
        let _ = std::fs::remove_file(path);
        let bytes = bytes?;
        let policy: Self = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse guard policy {}", path.display()))?;
        if policy.version != POLICY_VERSION {
            anyhow::bail!(
                "unsupported guard policy version {} (expected {})",
                policy.version,
                POLICY_VERSION
            );
        }
        Ok(policy)
    }

    /// Resolve the effective home directory for this policy.
    #[must_use]
    pub fn effective_home(&self) -> Option<PathBuf> {
        self.home_dir.clone().or_else(dirs::home_dir)
    }

    /// Resolve the effective theuth data directory for this policy.
    #[must_use]
    pub fn effective_data_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.data_dir {
            return Some(dir.clone());
        }
        if let Ok(env_dir) = std::env::var("THEUTH_DATA_DIR")
            && !env_dir.trim().is_empty()
        {
            return Some(PathBuf::from(env_dir));
        }
        self.effective_home().map(|h| h.join(".theuth"))
    }

    /// Look up an expansion variable in `self.env_vars` only (never falling back to
    /// the child process environment, which may contain rewritten `TMPDIR` or child-controlled vars).
    #[must_use]
    pub fn lookup_env(&self, key: &str) -> Option<String> {
        self.env_vars
            .get(key)
            .filter(|v| !v.trim().is_empty())
            .cloned()
    }

    /// Exact daemon-side policy directory recorded at wrap time, if present.
    #[must_use]
    pub fn policy_dir(&self) -> Option<PathBuf> {
        self.lookup_env(GUARD_POLICY_DIR_ENV_KEY).map(PathBuf::from)
    }

    /// Record the exact daemon-side policy directory used to write this policy file.
    pub fn set_policy_dir(&mut self, dir: impl Into<PathBuf>) {
        let path = dir.into();
        if !path.as_os_str().is_empty() {
            self.env_vars.insert(
                GUARD_POLICY_DIR_ENV_KEY.to_string(),
                path.to_string_lossy().into_owned(),
            );
        }
    }

    /// Resolve the effective guard policy directory to deny inside the sandbox:
    /// prefers the exact daemon-side directory recorded at wrap time, falling back
    /// to [`default_guard_policies_dir`] when absent (e.g. unit-test fixtures).
    #[must_use]
    pub fn effective_policy_dir(&self) -> PathBuf {
        self.policy_dir().unwrap_or_else(default_guard_policies_dir)
    }
}

/// Extract CA bundle paths named by [`CA_BUNDLE_ENV_VARS`] from `spawn_env`
/// (falling back to the current process environment when a key is absent from `spawn_env`).
#[must_use]
pub fn collect_ca_bundle_paths(spawn_env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for &key in CA_BUNDLE_ENV_VARS {
        let val = match spawn_env.get(key) {
            Some(v) => {
                if v.trim().is_empty() {
                    None
                } else {
                    Some(v.clone())
                }
            }
            None => std::env::var(key).ok().filter(|v| !v.trim().is_empty()),
        };
        if let Some(raw) = val {
            let p = PathBuf::from(raw.trim());
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// Default list of sensitive paths that must NEVER be implicitly granted
/// unless an explicit [`GuardPathGrant`] names them.
#[must_use]
pub fn protected_paths(home: Option<&Path>, data_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(h) = home {
        for rel in [
            ".aws",
            ".kube",
            ".ssh",
            ".config/gcloud",
            ".azure",
            ".docker/config.json",
            ".netrc",
        ] {
            out.push(h.join(rel));
        }
    }
    if let Some(d) = data_dir {
        out.push(d.to_path_buf());
    }
    out
}

/// Resolve default theuth data dir from `$THEUTH_DATA_DIR` or `~/.theuth`.
#[must_use]
pub fn default_data_dir() -> Option<PathBuf> {
    if let Ok(env_dir) = std::env::var("THEUTH_DATA_DIR")
        && !env_dir.trim().is_empty()
    {
        return Some(PathBuf::from(env_dir));
    }
    dirs::home_dir().map(|h| h.join(".theuth"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_file_round_trip_and_unlink() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.json");

        let policy = GuardPolicy {
            version: POLICY_VERSION,
            session: SessionId::new(),
            env_names: vec!["acme-prod".to_string()],
            config_dir: dir.path().to_path_buf(),
            cwd: dir.path().to_path_buf(),
            tmp_dir: Some(dir.path().join("tmp")),
            shell_state_file: Some(dir.path().join("shell-state.json")),
            read_only: false,
            is_pty: true,
            fence: Fence::Standard,
            deny_paths: vec![PathBuf::from("~/.aws/credentials")],
            relay_ports: vec![45678],
            paths: vec![GuardPathGrant {
                glob: "~/work/acme/**".to_string(),
                write: true,
            }],
            presets: vec!["toolchain-caches".to_string()],
            sockets: vec![PathBuf::from("$SSH_AUTH_SOCK")],
            keychain: true,
            allow_listen: vec![3000, 8080],
            direct_allows: vec![
                DirectAllow {
                    target: "localhost".to_string(),
                    port: 5432,
                    loopback: true,
                },
                DirectAllow {
                    target: "10.40.0.0/16".to_string(),
                    port: 5432,
                    loopback: false,
                },
            ],
            ca_paths: vec![PathBuf::from("/etc/ssl/corp-ca.pem")],
            env_vars: BTreeMap::from([(
                "SSH_AUTH_SOCK".to_string(),
                "/tmp/agent.sock".to_string(),
            )]),
            proxy_port: Some(43210),
            path_env: Some("/usr/bin:/bin".to_string()),
            data_dir: Some(dir.path().join(".theuth")),
            home_dir: Some(dir.path().to_path_buf()),
        };

        policy.write_private(&path).unwrap();
        assert!(path.exists());

        #[cfg(unix)]
        {
            let mode = platform::files::file_mode(&path).unwrap().unwrap();
            assert_eq!(mode & 0o777, 0o600, "policy file must be 0600");
        }

        let loaded = GuardPolicy::read_and_unlink(&path).unwrap();
        assert_eq!(loaded, policy);
        assert!(!path.exists(), "policy file must be unlinked after read");
    }

    #[test]
    fn bad_version_still_unlinks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.json");
        let bad = serde_json::json!({
            "version": 999,
            "session": SessionId::new(),
            "config_dir": dir.path(),
            "cwd": dir.path(),
        });
        std::fs::write(&path, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(GuardPolicy::read_and_unlink(&path).is_err());
        assert!(!path.exists(), "bad policy file must still be unlinked");
    }

    #[test]
    fn collect_ca_bundle_paths_reads_all_six_vars() {
        let env = BTreeMap::from([
            ("AWS_CA_BUNDLE".to_string(), "/ca/aws.pem".to_string()),
            ("SSL_CERT_FILE".to_string(), "/ca/ssl.pem".to_string()),
            ("SSL_CERT_DIR".to_string(), "/ca/certs".to_string()),
            (
                "REQUESTS_CA_BUNDLE".to_string(),
                "/ca/requests.pem".to_string(),
            ),
            (
                "NODE_EXTRA_CA_CERTS".to_string(),
                "/ca/node.pem".to_string(),
            ),
            ("CURL_CA_BUNDLE".to_string(), "/ca/curl.pem".to_string()),
        ]);
        let paths = collect_ca_bundle_paths(&env);
        assert_eq!(paths.len(), 6);
        assert!(paths.contains(&PathBuf::from("/ca/aws.pem")));
        assert!(paths.contains(&PathBuf::from("/ca/ssl.pem")));
        assert!(paths.contains(&PathBuf::from("/ca/certs")));
        assert!(paths.contains(&PathBuf::from("/ca/requests.pem")));
        assert!(paths.contains(&PathBuf::from("/ca/node.pem")));
        assert!(paths.contains(&PathBuf::from("/ca/curl.pem")));
    }

    #[test]
    fn r6_lookup_env_never_falls_back_to_process_env_and_policy_dir_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let mut policy = GuardPolicy {
            version: POLICY_VERSION,
            session: SessionId::new(),
            env_names: vec![],
            config_dir: dir.path().to_path_buf(),
            cwd: dir.path().to_path_buf(),
            tmp_dir: Some(dir.path().join("tmp")),
            shell_state_file: None,
            read_only: false,
            is_pty: false,
            fence: Fence::Standard,
            deny_paths: vec![],
            relay_ports: vec![],
            paths: vec![],
            presets: vec![],
            sockets: vec![],
            keychain: false,
            allow_listen: vec![],
            direct_allows: vec![],
            ca_paths: vec![],
            env_vars: BTreeMap::from([("CAPTURED_KEY".to_string(), "captured-val".to_string())]),
            proxy_port: None,
            path_env: None,
            data_dir: None,
            home_dir: Some(dir.path().to_path_buf()),
        };

        // PATH is guaranteed to exist in process env, but lookup_env must NOT read std::env::var.
        assert!(std::env::var("PATH").is_ok());
        assert_eq!(policy.lookup_env("PATH"), None);
        assert_eq!(
            policy.lookup_env("CAPTURED_KEY").as_deref(),
            Some("captured-val")
        );

        // set_policy_dir / policy_dir / effective_policy_dir round-trip through JSON.
        let daemon_policies = dir.path().join("daemon-runtime").join("guard-policies");
        policy.set_policy_dir(&daemon_policies);
        assert_eq!(
            policy.policy_dir().as_deref(),
            Some(daemon_policies.as_path())
        );
        assert_eq!(policy.effective_policy_dir(), daemon_policies);

        let file = dir.path().join("p.json");
        policy.write_private(&file).unwrap();
        let loaded = GuardPolicy::read_and_unlink(&file).unwrap();
        assert_eq!(
            loaded.policy_dir().as_deref(),
            Some(daemon_policies.as_path())
        );
        assert_eq!(loaded.effective_policy_dir(), daemon_policies);
    }
}
