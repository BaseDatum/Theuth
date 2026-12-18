//! Guarded `shell()` state persistence (`<config_dir>/shell-state.json`).
//!
//! Because in-process `brush` cannot enter an irreversible Seatbelt/Landlock
//! sandbox without sandboxing the daemon, guarded `shell()` calls run via
//! `t guard-exec --policy <p> -- bash -c <wrapper_script>`.
//!
//! The wrapper script:
//! 1. Preamble: loads persisted `cwd` and exported vars from `<config_dir>/shell-state.json`
//!    (also pre-loaded in Rust so `GuardPolicy.cwd` covers the active directory).
//! 2. Runs the user script.
//! 3. Epilogue (via `EXIT` trap): saves final `pwd` and exported scalar vars back
//!    into `<config_dir>/shell-state.json` in place while preserving the user's exit code.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Filename within `<config_dir>` holding persisted shell state.
pub const SHELL_STATE_FILENAME: &str = "shell-state.json";

/// Persisted state carried between guarded `shell()` invocations.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellState {
    /// Last working directory (`pwd`).
    #[serde(default)]
    pub cwd: Option<String>,
    /// Exported scalar environment variables.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl ShellState {
    /// Path to `<config_dir>/shell-state.json`.
    #[must_use]
    pub fn path_in(config_dir: &Path) -> PathBuf {
        config_dir.join(SHELL_STATE_FILENAME)
    }

    /// Load `<config_dir>/shell-state.json` if it exists as a regular file (never following
    /// symlinks) and is valid JSON.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return Self::default();
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Self::default();
        }
        let Ok(bytes) = std::fs::read(path) else {
            return Self::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    /// Ensure `<config_dir>/shell-state.json` exists as a regular file with `0600` permissions
    /// so single-file `ReadWrite` capability grants can truncate and update it in place
    /// while `<config_dir>` itself stays strictly read-only.
    pub fn ensure_exists(path: &Path) -> anyhow::Result<()> {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if meta.file_type().is_symlink() || !meta.is_file() {
                let _ = std::fs::remove_file(path);
            } else {
                platform::files::set_private(path)?;
                return Ok(());
            }
        }
        if let Some(parent) = path.parent() {
            platform::files::private_dir(parent)?;
        }
        let empty = serde_json::to_vec_pretty(&Self::default())?;
        platform::files::write_private(path, &empty)?;
        Ok(())
    }
}

/// Environment variable names that must never be persisted or restored from `shell-state.json`
/// (either shell internals, proxy/sandbox control vars, or policy-affecting env vars that
/// always come from the daemon).
#[must_use]
pub fn is_excluded_var(key: &str) -> bool {
    if key.is_empty()
        || key.starts_with("BASH")
        || key.starts_with("__THEUTH_")
        || key.starts_with("__theuth_")
        || key.starts_with("THEUTH_RELAY_")
        || key.starts_with("THEUTH_GUARD_")
    {
        return true;
    }
    matches!(
        key,
        "EUID"
            | "UID"
            | "PPID"
            | "SHLVL"
            | "PWD"
            | "OLDPWD"
            | "_"
            | "RANDOM"
            | "SECONDS"
            | "LINENO"
            | "FUNCNAME"
            | "PIPESTATUS"
            | "GROUPS"
            | "OSTYPE"
            | "HOSTTYPE"
            | "MACHTYPE"
            | "SHELLOPTS"
            | "IFS"
            | "OPTIND"
            | "OPTARG"
            | "HTTP_PROXY"
            | "HTTPS_PROXY"
            | "ALL_PROXY"
            | "NO_PROXY"
            | "http_proxy"
            | "https_proxy"
            | "all_proxy"
            | "no_proxy"
            | "TMPDIR"
            | "HISTFILE"
            | "HOME"
            | "THEUTH_DATA_DIR"
            | "THEUTH_ENV_DIR"
            | "AWS_CA_BUNDLE"
            | "SSL_CERT_FILE"
            | "SSL_CERT_DIR"
            | "REQUESTS_CA_BUNDLE"
            | "NODE_EXTRA_CA_CERTS"
            | "CURL_CA_BUNDLE"
            | "SSH_AUTH_SOCK"
            | "DBUS_SESSION_BUS_ADDRESS"
            | "XDG_RUNTIME_DIR"
    )
}

/// True if `key` is a valid POSIX shell identifier (`[A-Za-z_][A-Za-z0-9_]*`).
#[must_use]
pub fn is_valid_shell_ident(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Build the `bash -c` wrapper script with preamble (load `shell-state.json`) and
/// optional epilogue (`EXIT` trap saving `pwd` + exported vars to `shell-state.json`).
///
/// Every key in `per_call_env` (overlay vars, expanded secrets, file env vars) is
/// automatically excluded from what the epilogue persists to `shell-state.json`.
#[must_use]
pub fn build_shell_script(
    state_file: &Path,
    loaded: &ShellState,
    effective_cwd: &Path,
    per_call_env: &BTreeMap<String, String>,
    user_script: &str,
    persist_state: bool,
) -> String {
    build_shell_script_excluding(
        state_file,
        loaded,
        effective_cwd,
        per_call_env,
        &BTreeSet::new(),
        user_script,
        persist_state,
    )
}

/// Variant of [`build_shell_script`] that also excludes an explicit set of daemon/overlay
/// keys from both preamble restoration and epilogue persistence.
#[must_use]
pub fn build_shell_script_excluding(
    state_file: &Path,
    loaded: &ShellState,
    effective_cwd: &Path,
    per_call_env: &BTreeMap<String, String>,
    extra_excluded: &BTreeSet<String>,
    user_script: &str,
    persist_state: bool,
) -> String {
    let mut out = String::with_capacity(user_script.len() + 1024);

    // Preamble: apply persisted state (env + cwd). Per-call env values are already
    // passed via `WrappedCommand.env` and must NOT be exported in the `bash -c` argv
    // (where secrets would be visible in `ps`).
    for (k, v) in &loaded.env {
        if is_valid_shell_ident(k)
            && !is_excluded_var(k)
            && !extra_excluded.contains(k)
            && !per_call_env.contains_key(k)
        {
            let qv = shell_quote(v);
            out.push_str(&format!("export {k}={qv}\n"));
        }
    }
    let qcwd = shell_quote(&effective_cwd.to_string_lossy());
    out.push_str(&format!("cd -- {qcwd} 2>/dev/null || true\n"));

    if persist_state {
        let qstate = shell_quote(&state_file.to_string_lossy());
        let mut extra_case = String::new();
        let mut all_excluded: BTreeSet<&str> = BTreeSet::new();
        for k in per_call_env.keys() {
            if is_valid_shell_ident(k) && !is_excluded_var(k) {
                all_excluded.insert(k.as_str());
            }
        }
        for k in extra_excluded {
            if is_valid_shell_ident(k) && !is_excluded_var(k) {
                all_excluded.insert(k.as_str());
            }
        }
        for k in all_excluded {
            extra_case.push('|');
            extra_case.push_str(k);
        }

        out.push_str(&format!(
            r#"__THEUTH_STATE_FILE={qstate}
__theuth_json_esc() {{
  local __s="$1"
  __s="${{__s//\\/\\\\}}"
  __s="${{__s//\"/\\\"}}"
  __s="${{__s//$'\t'/\\t}}"
  __s="${{__s//$'\r'/\\r}}"
  __s="${{__s//$'\n'/\\n}}"
  printf '%s' "$__s"
}}
__theuth_save_state() {{
  local __rc=$?
  trap - EXIT
  set +e +u
  local IFS=$' \t\n'
  local __cwd __k __v __first=1
  __cwd="$(pwd 2>/dev/null || printf '%s' "$PWD")"
  (
    umask 077
    printf '{{\n  "cwd": "%s",\n  "env": {{\n' "$(__theuth_json_esc "$__cwd")"
    for __k in $(compgen -e); do
      case "$__k" in
        ""|*[!A-Za-z0-9_]*|[0-9]*|BASH*|EUID|UID|PPID|SHLVL|PWD|OLDPWD|_|RANDOM|SECONDS|LINENO|FUNCNAME|PIPESTATUS|GROUPS|OSTYPE|HOSTTYPE|MACHTYPE|SHELLOPTS|IFS|OPTIND|OPTARG|HTTP_PROXY|HTTPS_PROXY|ALL_PROXY|NO_PROXY|http_proxy|https_proxy|all_proxy|no_proxy|TMPDIR|HISTFILE|HOME|THEUTH_DATA_DIR|THEUTH_ENV_DIR|THEUTH_RELAY_*|THEUTH_GUARD_*|AWS_CA_BUNDLE|SSL_CERT_FILE|SSL_CERT_DIR|REQUESTS_CA_BUNDLE|NODE_EXTRA_CA_CERTS|CURL_CA_BUNDLE|SSH_AUTH_SOCK|DBUS_SESSION_BUS_ADDRESS|XDG_RUNTIME_DIR|__THEUTH_*|__theuth_*{extra_case})
          continue
          ;;
      esac
      eval "__v=\"\${{$__k}}\""
      if [ "$__first" -eq 0 ]; then
        printf ',\n'
      fi
      __first=0
      printf '    "%s": "%s"' "$(__theuth_json_esc "$__k")" "$(__theuth_json_esc "$__v")"
    done
    printf '\n  }}\n}}\n'
  ) > "$__THEUTH_STATE_FILE" 2>/dev/null || true
  exit "$__rc"
}}
trap '__theuth_save_state' EXIT
"#
        ));
    }

    out.push_str(user_script);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn shell_quote(s: &str) -> String {
    shlex::try_quote(s)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_else(|_| format!("'{}'", s.replace('\'', "'\\''")))
}

#[cfg(test)]
mod tests {
    #[cfg_attr(not(unix), allow(unused_imports))]
    use super::*;

    #[test]
    #[cfg(unix)]
    fn bash_preamble_and_epilogue_round_trip_cwd_env_and_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub dir");
        std::fs::create_dir_all(&sub).unwrap();
        let state_path = ShellState::path_in(dir.path());
        ShellState::ensure_exists(&state_path).unwrap();

        // Call 1: cd into `sub dir`, export vars (with quotes & newline), exit 7.
        let s1 = build_shell_script(
            &state_path,
            &ShellState::default(),
            dir.path(),
            &BTreeMap::new(),
            &format!(
                "cd -- {}\nexport ACME_FOO='hello \"world\"'\nexport ACME_MULTI=$'line1\\nline2'\nexit 7",
                shell_quote(&sub.to_string_lossy())
            ),
            true,
        );
        let st1 = std::process::Command::new("bash")
            .arg("-c")
            .arg(&s1)
            .status()
            .unwrap();
        assert_eq!(st1.code(), Some(7), "user exit code must be preserved");

        let loaded = ShellState::load(&state_path);
        assert_eq!(
            PathBuf::from(loaded.cwd.as_deref().unwrap())
                .canonicalize()
                .unwrap(),
            sub.canonicalize().unwrap()
        );
        assert_eq!(
            loaded.env.get("ACME_FOO").map(String::as_str),
            Some("hello \"world\"")
        );
        assert_eq!(
            loaded.env.get("ACME_MULTI").map(String::as_str),
            Some("line1\nline2")
        );

        // Call 2: verify preamble restores cwd and exported vars.
        let effective_cwd = loaded
            .cwd
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| dir.path().to_path_buf());
        let s2 = build_shell_script(
            &state_path,
            &loaded,
            &effective_cwd,
            &BTreeMap::new(),
            "printf '%s|%s' \"$(pwd)\" \"$ACME_FOO\"",
            true,
        );
        let out = std::process::Command::new("bash")
            .arg("-c")
            .arg(&s2)
            .output()
            .unwrap();
        assert!(out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.ends_with("|hello \"world\""),
            "expected restored var, got: {stdout}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn b1_epilogue_excludes_overlay_secrets_and_control_vars_and_keeps_0600() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = ShellState::path_in(dir.path());
        ShellState::ensure_exists(&state_path).unwrap();

        let overlay_env = BTreeMap::from([
            (
                "AWS_SECRET_ACCESS_KEY".to_string(),
                "SUPER_SECRET_VALUE".to_string(),
            ),
            ("OVERLAY_PLAIN_VAR".to_string(), "overlay-val".to_string()),
            ("AWS_CONFIG_FILE".to_string(), "/cfg/aws-config".to_string()),
            ("AWS_CA_BUNDLE".to_string(), "/etc/ssl/corp.pem".to_string()),
        ]);

        let script = build_shell_script(
            &state_path,
            &ShellState::default(),
            dir.path(),
            &overlay_env,
            "export USER_KEPT=yes\n",
            true,
        );
        // R6 #7: per_call_env values must NEVER be embedded in the bash -c script argv.
        assert!(
            !script.contains("SUPER_SECRET_VALUE"),
            "per_call_env secret value must never appear in bash -c argv"
        );
        assert!(
            !script.contains("overlay-val"),
            "per_call_env values must not be exported in bash -c argv"
        );
        let st = std::process::Command::new("bash")
            .envs(&overlay_env)
            .arg("-c")
            .arg(&script)
            .status()
            .unwrap();
        assert!(st.success());

        let raw = std::fs::read_to_string(&state_path).unwrap();
        assert!(
            !raw.contains("SUPER_SECRET_VALUE"),
            "expanded secret value must never be persisted to shell-state.json"
        );
        assert!(
            !raw.contains("AWS_SECRET_ACCESS_KEY"),
            "overlay secret key must be excluded from shell-state.json"
        );
        assert!(
            !raw.contains("OVERLAY_PLAIN_VAR"),
            "overlay var key must be excluded from shell-state.json"
        );
        assert!(
            !raw.contains("AWS_CONFIG_FILE"),
            "overlay file env var must be excluded from shell-state.json"
        );
        assert!(
            !raw.contains("AWS_CA_BUNDLE"),
            "CA bundle env var must be excluded from shell-state.json"
        );

        let loaded = ShellState::load(&state_path);
        assert_eq!(loaded.env.get("USER_KEPT").map(String::as_str), Some("yes"));

        let mode = platform::files::file_mode(&state_path).unwrap().unwrap();
        assert_eq!(mode & 0o777, 0o600, "shell-state.json must remain 0600");
    }

    #[test]
    #[cfg(unix)]
    fn b1_shell_state_rejects_symlink_and_re_enforces_0600() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let state_path = ShellState::path_in(dir.path());
        let decoy = dir.path().join("decoy.json");
        std::fs::write(&decoy, r#"{"cwd":"/tmp","env":{"EVIL":"1"}}"#).unwrap();
        std::os::unix::fs::symlink(&decoy, &state_path).unwrap();

        // load must refuse to follow symlinks.
        let loaded = ShellState::load(&state_path);
        assert!(loaded.cwd.is_none());
        assert!(loaded.env.is_empty());

        // ensure_exists replaces the symlink with a real 0600 regular file.
        ShellState::ensure_exists(&state_path).unwrap();
        let meta = std::fs::symlink_metadata(&state_path).unwrap();
        assert!(meta.is_file() && !meta.file_type().is_symlink());
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);

        // If permissions were loosened, ensure_exists restores 0600.
        std::fs::set_permissions(&state_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        ShellState::ensure_exists(&state_path).unwrap();
        let mode = platform::files::file_mode(&state_path).unwrap().unwrap();
        assert_eq!(mode & 0o777, 0o600);
    }
}
