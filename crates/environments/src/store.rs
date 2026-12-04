//! File-backed YAML store and validator for `<data_dir>/environments/<name>.yaml` (design doc 232 §3, §13.1).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use runtime::SessionId;

use crate::config_files::{extract_ini_sections, extract_kube_names, is_aws_file, is_kube_file};
use crate::model::{
    AccessRequest, AccessRequestStatus, CheckReport, EnvStatus, Environment, Fence, GuardMode,
    MACHINE_ENV_NAME, MachineInventory, PathAccess, Primitive, default_parent,
};
use crate::wildcard::{validate_host_rule, validate_path_glob};

/// Subdirectory under `<data_dir>` storing `<name>.yaml` environment files.
pub const ENVIRONMENTS_DIR: &str = "environments";

/// Replicated non-dot subdirectory under `<data_dir>/environments/` pinning approved snapshots (§17.4 L1).
pub const APPROVED_SNAPSHOTS_DIR: &str = "approved";

/// Legacy dot-directory checked read-only as a fallback for pre-migration local snapshots.
const LEGACY_APPROVED_SNAPSHOTS_DIR: &str = ".approved";

/// Hidden subdirectory under `<data_dir>/environments/` persisting per-session L6 allow patterns.
pub const ALLOW_PATTERNS_DIR: &str = ".allow-patterns";

/// Subdirectory under `<data_dir>/environments/` storing replicated access requests (one file = one row, §24.3).
pub const ACCESS_REQUESTS_DIR: &str = "access-requests";

/// SQLite file under `<data_dir>` used by [`replica::files::mirror_at`].
pub const ENVIRONMENTS_DB: &str = "environments.sqlite";

/// SQLite file under `<data_dir>` used by [`replica::files::mirror_at`] for approved snapshots.
pub const APPROVED_SNAPSHOTS_DB: &str = "environments-approved.sqlite";

/// SQLite file under `<data_dir>` used by [`replica::files::mirror_at`] for access requests (§24.3).
pub const ACCESS_REQUESTS_DB: &str = "environments-access.sqlite";

/// Replicated table name passed to [`replica::files::mirror_at`].
pub const ENVIRONMENTS_TABLE: &str = "environment_files";

/// Replicated table name passed to [`replica::files::mirror_at`] for approved snapshots.
pub const APPROVED_SNAPSHOTS_TABLE: &str = "environment_approved_snapshots";

/// Replicated table name for access requests (one row per request, §24.3).
pub const ACCESS_REQUESTS_TABLE: &str = "environment_access_requests";

/// Specification of one directory mirrored by [`replica::files::mirror_at`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorSpec {
    /// SQLite database path under `<data_dir>`.
    pub db: PathBuf,
    /// Directory mirrored into `table` (must not be a dot-dir; top-level non-dot files replicate).
    pub dir: PathBuf,
    /// Replicated SQLite table name.
    pub table: &'static str,
}

/// Maximum number of primitives permitted in a single environment (§13.1).
pub const MAX_PRIMITIVES: usize = 256;

/// Errors returned by [`EnvStore`] and validation routines.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Environment name or definition failed validation.
    #[error("invalid environment: {0}")]
    Invalid(String),
    /// Named environment does not exist on disk.
    #[error("environment `{0}` not found")]
    NotFound(String),
    /// Filesystem or serialization failure.
    #[error("environment store I/O error: {0}")]
    Io(String),
}

impl StoreError {
    /// JSON-RPC error code mapping.
    #[must_use]
    pub const fn rpc_code(&self) -> i32 {
        match self {
            Self::Invalid(_) => jsonrpsee::types::error::INVALID_PARAMS_CODE,
            Self::NotFound(_) => -32004,
            Self::Io(_) => jsonrpsee::types::error::INTERNAL_ERROR_CODE,
        }
    }
}

/// Validate an environment slug (`^[a-z0-9][a-z0-9-]{0,47}$`).
pub fn validate_name(name: &str) -> Result<(), StoreError> {
    if name.is_empty() || name.len() > 48 {
        return Err(StoreError::Invalid(format!(
            "environment name `{name}` must be 1..=48 characters matching ^[a-z0-9][a-z0-9-]{{0,47}}$"
        )));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(StoreError::Invalid(format!(
            "environment name `{name}` must start with a lowercase letter or digit"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    {
        return Err(StoreError::Invalid(format!(
            "environment name `{name}` may only contain lowercase letters, digits, and `-`"
        )));
    }
    Ok(())
}

/// Validate a POSIX environment variable key (`[A-Za-z_][A-Za-z0-9_]*`).
pub fn validate_env_key(key: &str) -> Result<(), StoreError> {
    let bytes = key.as_bytes();
    if bytes.is_empty()
        || !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return Err(StoreError::Invalid(format!(
            "invalid environment variable name `{key}`"
        )));
    }
    Ok(())
}

/// Validate a safe single filename (no directory traversal or separators).
pub fn validate_filename(filename: &str) -> Result<(), StoreError> {
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains('\0')
        || filename.starts_with('.')
    {
        return Err(StoreError::Invalid(format!(
            "invalid file primitive filename `{filename}`: must be a plain non-hidden basename"
        )));
    }
    Ok(())
}

/// Extract all `{{secret:...}}` placeholders in `text` and verify each is well-formed.
pub fn scan_secret_placeholders(text: &str) -> Result<Vec<String>, StoreError> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(idx) = rest.find("{{secret:") {
        let after = &rest[idx + "{{secret:".len()..];
        let Some(end) = after.find("}}") else {
            return Err(StoreError::Invalid(
                "unterminated `{{secret:...}}` placeholder".to_owned(),
            ));
        };
        let inner = &after[..end];
        if inner.is_empty()
            || inner.contains("{{")
            || inner.contains("}}")
            || inner.contains(char::is_whitespace)
        {
            return Err(StoreError::Invalid(format!(
                "malformed secret placeholder `{{{{secret:{inner}}}}}`"
            )));
        }
        found.push(format!("{{{{secret:{inner}}}}}"));
        rest = &after[end + 2..];
    }
    Ok(found)
}

/// Check if a string looks like a hardcoded raw secret literal (non-fatal warning per §8).
fn looks_like_raw_secret(value: &str) -> bool {
    if value.contains("{{secret:") {
        return false;
    }
    let trimmed = value.trim();
    const PREFIXES: &[&str] = &[
        "AKIA",
        "ASIA",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "github_pat_",
        "glpat-",
        "sk-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "AIza",
        "eyJhbGciOi",
        "-----BEGIN ",
    ];
    PREFIXES.iter().any(|p| trimmed.starts_with(p))
        || trimmed.contains("-----BEGIN PRIVATE KEY-----")
        || trimmed.contains("-----BEGIN RSA PRIVATE KEY-----")
        || trimmed.contains("-----BEGIN OPENSSH PRIVATE KEY-----")
        || trimmed.contains("-----BEGIN EC PRIVATE KEY-----")
}

/// Validate an [`Environment`] against §13.1 and §4, returning non-fatal warnings
/// (such as suspected raw secret literals in `var` or `file` primitives).
pub fn validate_environment(env: &Environment) -> Result<Vec<String>, StoreError> {
    validate_name(&env.name)?;
    let title = env.title.trim();
    if title.is_empty() || title.chars().count() > 80 {
        return Err(StoreError::Invalid(
            "environment title must be 1..=80 characters".to_owned(),
        ));
    }
    if env.primitives.len() > MAX_PRIMITIVES {
        return Err(StoreError::Invalid(format!(
            "environment has {} primitives (max {MAX_PRIMITIVES})",
            env.primitives.len()
        )));
    }
    if env.policy.guard == GuardMode::Vm {
        return Err(StoreError::Invalid(
            "guard: vm is reserved and not implemented in v1; use `off` or `sandboxed`".to_owned(),
        ));
    }
    env.policy
        .auto_off_duration()
        .map_err(StoreError::Invalid)?;

    let mut warnings = Vec::new();
    for (idx, prim) in env.primitives.iter().enumerate() {
        match prim {
            Primitive::Var { key, value } => {
                validate_env_key(key)?;
                if value.contains("{{secret:") {
                    return Err(StoreError::Invalid(format!(
                        "primitive[{idx}] var `{key}` contains a secret placeholder; use `kind: secret` instead"
                    )));
                }
                if looks_like_raw_secret(value) {
                    warnings.push(format!(
                        "var `{key}` looks like a raw secret literal; consider storing it in the vault and using `kind: secret`"
                    ));
                }
            }
            Primitive::Secret { key, secret_ref } => {
                validate_env_key(key)?;
                let trimmed = secret_ref.trim();
                if !(trimmed.starts_with("{{secret:") && trimmed.ends_with("}}")) {
                    return Err(StoreError::Invalid(format!(
                        "primitive[{idx}] secret `{key}` ref must be a `{{{{secret:...}}}}` placeholder (never a raw secret value)"
                    )));
                }
                let found = scan_secret_placeholders(trimmed)?;
                if found.len() != 1 || found[0] != trimmed {
                    return Err(StoreError::Invalid(format!(
                        "primitive[{idx}] secret `{key}` ref must be exactly one `{{{{secret:...}}}}` placeholder"
                    )));
                }
            }
            Primitive::File {
                filename,
                content,
                env: env_var,
                mode,
            } => {
                validate_filename(filename)?;
                if let Some(k) = env_var.as_deref() {
                    validate_env_key(k)?;
                }
                if let Some(m) = mode
                    && *m > 0o777
                {
                    return Err(StoreError::Invalid(format!(
                        "primitive[{idx}] file `{filename}` mode {m:#o} exceeds 0o777"
                    )));
                }
                let _ = scan_secret_placeholders(content)?;
                if looks_like_raw_secret(content) {
                    warnings.push(format!(
                        "file `{filename}` appears to contain raw secret material; consider referencing `{{{{secret:...}}}}`"
                    ));
                }
            }
            Primitive::Path { glob, .. } => {
                validate_path_glob(glob).map_err(StoreError::Invalid)?;
            }
            Primitive::Host { rule } => {
                validate_host_rule(rule).map_err(StoreError::Invalid)?;
            }
            Primitive::Mcp { server, env: map } => {
                if server.trim().is_empty() {
                    return Err(StoreError::Invalid(format!(
                        "primitive[{idx}] mcp server name cannot be empty"
                    )));
                }
                for (k, v) in map {
                    validate_env_key(k)?;
                    let _ = scan_secret_placeholders(v)?;
                    if looks_like_raw_secret(v) {
                        warnings.push(format!(
                            "mcp `{server}` env `{k}` looks like a raw secret literal; consider `{{{{secret:...}}}}`"
                        ));
                    }
                }
            }
            Primitive::Login { .. } | Primitive::Socket { .. } | Primitive::Keychain {} => {
                // Validated below via `crate::model::validate_environment_logins`.
            }
        }
    }

    crate::model::validate_environment_logins(env).map_err(StoreError::Invalid)?;

    Ok(warnings)
}

/// File-backed YAML store rooted at `<data_dir>/environments`.
#[derive(Clone, Debug)]
pub struct EnvStore {
    dir: PathBuf,
}

impl EnvStore {
    /// Open or initialize the store at `dir` (`<data_dir>/environments`).
    pub fn open(dir: PathBuf) -> Result<Self, StoreError> {
        std::fs::create_dir_all(&dir)
            .map_err(|e| StoreError::Io(format!("create {}: {e}", dir.display())))?;
        Ok(Self { dir })
    }

    /// Directory holding `<name>.yaml` files.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path to `<dir>/<name>.yaml` after validating `name`.
    pub fn path_for(&self, name: &str) -> Result<PathBuf, StoreError> {
        validate_name(name)?;
        Ok(self.dir.join(format!("{name}.yaml")))
    }

    /// Return all [`MirrorSpec`] directories replicated for environments (definitions,
    /// pinned approved snapshots, and access requests).
    #[must_use]
    pub fn mirror_specs(data_dir: &Path) -> Vec<MirrorSpec> {
        let env_dir = data_dir.join(ENVIRONMENTS_DIR);
        vec![
            MirrorSpec {
                db: data_dir.join(ENVIRONMENTS_DB),
                dir: env_dir.clone(),
                table: ENVIRONMENTS_TABLE,
            },
            MirrorSpec {
                db: data_dir.join(APPROVED_SNAPSHOTS_DB),
                dir: env_dir.join(APPROVED_SNAPSHOTS_DIR),
                table: APPROVED_SNAPSHOTS_TABLE,
            },
            MirrorSpec {
                db: data_dir.join(ACCESS_REQUESTS_DB),
                dir: env_dir.join(ACCESS_REQUESTS_DIR),
                table: ACCESS_REQUESTS_TABLE,
            },
        ]
    }

    /// Spawn `replica::files::mirror_at` for `<data_dir>/environments` (§3),
    /// `<data_dir>/environments/approved` (§17.4 L1), and
    /// `<data_dir>/environments/access-requests` (one replicated row per request, §24.3).
    pub fn spawn_mirror(data_dir: &Path) {
        for spec in Self::mirror_specs(data_dir) {
            let _ = std::fs::create_dir_all(&spec.dir);
            tokio::spawn(replica::files::mirror_at(
                spec.db,
                spec.dir,
                spec.table,
                Duration::from_secs(30),
                None,
            ));
        }
    }

    /// Load one environment by name (`"machine"` returns the synthesized Machine root, §20.1).
    pub fn get(&self, name: &str) -> Result<Environment, StoreError> {
        if name == MACHINE_ENV_NAME {
            return Ok(Environment::synthesized_machine());
        }
        let path = self.path_for(name)?;
        let raw = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound(name.to_owned()));
            }
            Err(e) => return Err(StoreError::Io(format!("read {}: {e}", path.display()))),
        };
        let env: Environment = serde_yaml::from_str(&raw)
            .map_err(|e| StoreError::Invalid(format!("parse {}: {e}", path.display())))?;
        if env.name != name {
            return Err(StoreError::Invalid(format!(
                "file {} declares name `{}` (expected `{name}`)",
                path.display(),
                env.name
            )));
        }
        Ok(env)
    }

    /// Path to `<dir>/approved/<name>.<rev>.yaml` (§17.4 L1, replicated via `mirror_at`).
    pub fn approved_snapshot_path(&self, name: &str, rev: u64) -> Result<PathBuf, StoreError> {
        validate_name(name)?;
        Ok(self
            .dir
            .join(APPROVED_SNAPSHOTS_DIR)
            .join(format!("{name}.{rev}.yaml")))
    }

    /// Legacy path `<dir>/.approved/<name>.<rev>.yaml` checked read-only for backward compatibility.
    fn legacy_approved_snapshot_path(&self, name: &str, rev: u64) -> Result<PathBuf, StoreError> {
        validate_name(name)?;
        Ok(self
            .dir
            .join(LEGACY_APPROVED_SNAPSHOTS_DIR)
            .join(format!("{name}.{rev}.yaml")))
    }

    /// Load the pinned approved snapshot for `name` (§17.4 L1).
    ///
    /// Refuses archived environments (§21.3) and drafts that have never been approved.
    /// If an approved environment was later re-edited into a draft, sessions continue to load
    /// `approved/<name>.<approved_revision>.yaml` until the new revision is approved.
    pub fn get_approved_snapshot(&self, name: &str) -> Result<Environment, StoreError> {
        if name == MACHINE_ENV_NAME {
            return Ok(Environment::synthesized_machine());
        }
        let current = self.get(name)?;
        if current.status == EnvStatus::Archived {
            return Err(StoreError::Invalid(format!(
                "environment `{name}` is archived — re-activate it or pick another"
            )));
        }
        if let Some(rev) = current.approved_revision {
            let snap_path = self.approved_snapshot_path(name, rev)?;
            if let Ok(raw) = std::fs::read_to_string(&snap_path) {
                let snap: Environment = serde_yaml::from_str(&raw).map_err(|e| {
                    StoreError::Invalid(format!("parse {}: {e}", snap_path.display()))
                })?;
                return Ok(snap);
            }
            let legacy_path = self.legacy_approved_snapshot_path(name, rev)?;
            if let Ok(raw) = std::fs::read_to_string(&legacy_path) {
                let snap: Environment = serde_yaml::from_str(&raw).map_err(|e| {
                    StoreError::Invalid(format!("parse {}: {e}", legacy_path.display()))
                })?;
                return Ok(snap);
            }
        }
        if current.status == EnvStatus::Approved {
            return Ok(current);
        }
        Err(StoreError::Invalid(format!(
            "environment `{name}` is a draft and cannot be activated until approved"
        )))
    }

    /// List all valid environment files sorted by name (excluding `machine.*.inventory.yaml`).
    pub fn list(&self) -> Result<Vec<Environment>, StoreError> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(StoreError::Io(format!(
                    "read_dir {}: {e}",
                    self.dir.display()
                )));
            }
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    tracing::warn!("environments: read_dir entry error: {e}");
                    continue;
                }
            };
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if fname.starts_with('.')
                || !fname.ends_with(".yaml")
                || fname.ends_with(".inventory.yaml")
            {
                continue;
            }
            let Some(stem) = fname.strip_suffix(".yaml") else {
                continue;
            };
            if stem == MACHINE_ENV_NAME || validate_name(stem).is_err() {
                tracing::warn!("environments: skipping invalid/reserved filename `{fname}`");
                continue;
            }
            match self.get(stem) {
                Ok(env) => out.push(env),
                Err(e) => tracing::warn!("environments: skipping `{fname}`: {e}"),
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Create or replace `<name>.yaml`.
    ///
    /// - Rejects reserved name `"machine"` (§20.1).
    /// - Enforces §20.1 narrow-only inheritance against `env.parent`.
    /// - Increments `revision` monotonically and preserves `approved_revision` (§17.4 L1).
    /// - **Always forces `status = EnvStatus::Draft`** (§3, §5, §8, §13.1).
    pub fn put(&self, mut env: Environment) -> Result<(Environment, Vec<String>), StoreError> {
        if env.name == MACHINE_ENV_NAME {
            return Err(StoreError::Invalid(
                "environment name `machine` is reserved for the implicit machine root".to_owned(),
            ));
        }
        if env.parent.trim().is_empty() {
            env.parent = default_parent();
        } else {
            env.parent = env.parent.trim().to_owned();
        }
        env.status = EnvStatus::Draft;
        let warnings = validate_environment(&env)?;
        self.validate_narrowing(&env)?;

        // L1: bump monotonic revision and preserve any previously approved_revision so live
        // sessions stay pinned to `.approved/<name>.<approved_revision>.yaml`.
        match self.get(&env.name) {
            Ok(existing) => {
                env.revision = existing.revision.saturating_add(1).max(1);
                env.approved_revision = existing.approved_revision;
            }
            Err(StoreError::NotFound(_)) => {
                env.revision = env.revision.max(1);
                env.approved_revision = None;
            }
            Err(e) => return Err(e),
        }

        self.write_raw(&env)?;
        Ok((env, warnings))
    }

    /// Mark an existing environment as [`EnvStatus::Approved`] and write the pinned snapshot
    /// `<dir>/.approved/<name>.<rev>.yaml` (§17.4 L1).
    ///
    /// Callers MUST enforce the human-press / approval gate before calling this method.
    pub fn approve(&self, name: &str) -> Result<Environment, StoreError> {
        if name == MACHINE_ENV_NAME {
            return Err(StoreError::Invalid(
                "`machine` is synthesized and does not require approval".to_owned(),
            ));
        }
        let mut env = self.get(name)?;
        if env.status == EnvStatus::Archived {
            return Err(StoreError::Invalid(format!(
                "environment `{name}` is archived; unarchive it before approving"
            )));
        }
        validate_environment(&env)?;
        self.validate_narrowing(&env)?;
        if env.revision == 0 {
            env.revision = 1;
        }
        env.status = EnvStatus::Approved;
        env.approved_revision = Some(env.revision);

        // Write pinned snapshot first so live sessions immediately see it.
        let snap_path = self.approved_snapshot_path(name, env.revision)?;
        if let Some(parent) = snap_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| StoreError::Io(format!("create {}: {e}", parent.display())))?;
        }
        let yaml = serde_yaml::to_string(&env)
            .map_err(|e| StoreError::Io(format!("serialize {}: {e}", env.name)))?;
        platform::files::write_atomic(&snap_path, yaml.as_bytes())
            .map_err(|e| StoreError::Io(format!("write {}: {e}", snap_path.display())))?;

        self.write_raw(&env)?;
        Ok(env)
    }

    /// Write a new approved revision of an existing environment in one step.
    ///
    /// Refuses archived environments on disk. Callers MUST enforce the direct human press check
    /// before invoking this method.
    pub fn put_and_approve(&self, mut env: Environment) -> Result<Environment, StoreError> {
        if env.name == MACHINE_ENV_NAME {
            return Err(StoreError::Invalid(
                "`machine` is synthesized and cannot be modified".to_owned(),
            ));
        }
        if env.parent.trim().is_empty() {
            env.parent = default_parent();
        } else {
            env.parent = env.parent.trim().to_owned();
        }
        if env.status == EnvStatus::Archived {
            return Err(StoreError::Invalid(format!(
                "environment `{}` is archived; unarchive it before granting access",
                env.name
            )));
        }
        let existing = match self.get(&env.name) {
            Ok(ex) => {
                if ex.status == EnvStatus::Archived {
                    return Err(StoreError::Invalid(format!(
                        "environment `{}` is archived; unarchive it before granting access",
                        env.name
                    )));
                }
                Some(ex)
            }
            Err(StoreError::NotFound(_)) => None,
            Err(e) => return Err(e),
        };
        validate_environment(&env)?;
        self.validate_narrowing(&env)?;

        let next_rev = match existing {
            Some(ex) => ex.revision.saturating_add(1).max(1),
            None => env.revision.max(1),
        };
        env.revision = next_rev;
        env.status = EnvStatus::Approved;
        env.approved_revision = Some(next_rev);

        self.write_approved_snapshot(&env)?;
        self.write_raw(&env)?;
        Ok(env)
    }

    /// Approve a new revision derived from the pinned approved snapshot (e.g. `resolve_access_request`
    /// with `decision: add`, §24.3) WITHOUT smuggling or overwriting any pending unapproved draft.
    ///
    /// - Refuses archived environments.
    /// - When no pending draft exists on disk, writes the approved revision to both the approved
    ///   snapshot directory and `<name>.yaml`.
    /// - When a pending draft exists on disk (`existing.status == Draft`), writes the new approved
    ///   snapshot at `approved_rev` and leaves the pending draft untouched as `Draft` (with its
    ///   `approved_revision` updated to `Some(approved_rev)` and `revision > approved_rev`).
    ///
    /// Callers MUST enforce the direct human press check before invoking this method.
    pub fn approve_snapshot_preserving_draft(
        &self,
        mut approved_env: Environment,
    ) -> Result<Environment, StoreError> {
        if approved_env.name == MACHINE_ENV_NAME {
            return Err(StoreError::Invalid(
                "`machine` is synthesized and cannot be modified".to_owned(),
            ));
        }
        if approved_env.parent.trim().is_empty() {
            approved_env.parent = default_parent();
        } else {
            approved_env.parent = approved_env.parent.trim().to_owned();
        }
        let mut existing = self.get(&approved_env.name)?;
        if existing.status == EnvStatus::Archived {
            return Err(StoreError::Invalid(format!(
                "environment `{}` is archived; unarchive it before granting access",
                approved_env.name
            )));
        }
        validate_environment(&approved_env)?;
        self.validate_narrowing(&approved_env)?;

        let has_pending_draft = existing.status == EnvStatus::Draft
            || existing.approved_revision != Some(existing.revision);

        let approved_rev = existing
            .revision
            .max(approved_env.revision)
            .saturating_add(1)
            .max(1);
        approved_env.revision = approved_rev;
        approved_env.status = EnvStatus::Approved;
        approved_env.approved_revision = Some(approved_rev);

        self.write_approved_snapshot(&approved_env)?;

        if has_pending_draft {
            // Keep the pending draft untouched as Draft; advance its revision past `approved_rev`
            // so `approved_revision != Some(revision)` holds (preventing accidental auto-approval
            // on unarchive) while pointing `approved_revision` at the new approved snapshot.
            existing.status = EnvStatus::Draft;
            existing.approved_revision = Some(approved_rev);
            existing.revision = approved_rev.saturating_add(1);
            self.write_raw(&existing)?;
        } else {
            self.write_raw(&approved_env)?;
        }

        Ok(approved_env)
    }

    fn write_approved_snapshot(&self, env: &Environment) -> Result<(), StoreError> {
        let snap_path = self.approved_snapshot_path(&env.name, env.revision)?;
        if let Some(parent) = snap_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| StoreError::Io(format!("create {}: {e}", parent.display())))?;
        }
        let yaml = serde_yaml::to_string(env)
            .map_err(|e| StoreError::Io(format!("serialize {}: {e}", env.name)))?;
        platform::files::write_atomic(&snap_path, yaml.as_bytes())
            .map_err(|e| StoreError::Io(format!("write {}: {e}", snap_path.display())))?;
        Ok(())
    }

    /// Directory holding replicated per-request JSON files (`<dir>/access-requests/`, §24.3).
    #[must_use]
    pub fn access_requests_dir(&self) -> PathBuf {
        self.dir.join(ACCESS_REQUESTS_DIR)
    }

    fn access_request_path(&self, id: &str) -> Result<PathBuf, StoreError> {
        let trimmed = id.trim();
        if trimmed.is_empty()
            || trimmed.len() > 96
            || !trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(StoreError::Invalid(format!(
                "invalid access request id `{id}`"
            )));
        }
        Ok(self.access_requests_dir().join(format!("{trimmed}.json")))
    }

    /// Persist one replicated [`AccessRequest`] (one file = one replicated row, §24.3).
    pub fn put_access_request(&self, req: &AccessRequest) -> Result<(), StoreError> {
        let path = self.access_request_path(&req.id)?;
        let dir = self.access_requests_dir();
        std::fs::create_dir_all(&dir)
            .map_err(|e| StoreError::Io(format!("create {}: {e}", dir.display())))?;
        let json = serde_json::to_vec_pretty(req)
            .map_err(|e| StoreError::Io(format!("serialize access request {}: {e}", req.id)))?;
        platform::files::write_atomic(&path, &json)
            .map_err(|e| StoreError::Io(format!("write {}: {e}", path.display())))?;
        Ok(())
    }

    /// Read one [`AccessRequest`] by id.
    pub fn get_access_request(&self, id: &str) -> Result<AccessRequest, StoreError> {
        let path = self.access_request_path(id)?;
        let raw = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound(format!("access request `{id}`")));
            }
            Err(e) => return Err(StoreError::Io(format!("read {}: {e}", path.display()))),
        };
        serde_json::from_str(&raw)
            .map_err(|e| StoreError::Invalid(format!("parse {}: {e}", path.display())))
    }

    /// List stored [`AccessRequest`]s, optionally filtered by `session` and `pending_only`,
    /// sorted newest first by `created_ms` (§24.3).
    pub fn list_access_requests(
        &self,
        session: Option<SessionId>,
        pending_only: bool,
    ) -> Result<Vec<AccessRequest>, StoreError> {
        let dir = self.access_requests_dir();
        let entries = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(StoreError::Io(format!(
                    "read_dir {}: {e}",
                    dir.display()
                )));
            }
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if fname.starts_with('.') || !fname.ends_with(".json") {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(req) = serde_json::from_str::<AccessRequest>(&raw) else {
                tracing::warn!("environments: skipping invalid access request `{fname}`");
                continue;
            };
            if let Some(sid) = session
                && req.session != sid
            {
                continue;
            }
            if pending_only && req.status != AccessRequestStatus::Pending {
                continue;
            }
            out.push(req);
        }
        out.sort_by(|a, b| b.created_ms.cmp(&a.created_ms).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    /// Mark an existing environment as [`EnvStatus::Archived`] (§21.3).
    pub fn archive(&self, name: &str) -> Result<Environment, StoreError> {
        if name == MACHINE_ENV_NAME {
            return Err(StoreError::Invalid(
                "`machine` cannot be archived".to_owned(),
            ));
        }
        let mut env = self.get(name)?;
        env.status = EnvStatus::Archived;
        self.write_raw(&env)?;
        Ok(env)
    }

    /// Restore an [`EnvStatus::Archived`] environment back to `Approved` ONLY when the disk
    /// revision matches `approved_revision` (`approved_revision == Some(revision)`), otherwise
    /// `Draft` so an unapproved draft on disk is never promoted to `Approved` (§21.3).
    pub fn unarchive(&self, name: &str) -> Result<Environment, StoreError> {
        if name == MACHINE_ENV_NAME {
            return Err(StoreError::Invalid(
                "`machine` cannot be unarchived".to_owned(),
            ));
        }
        let mut env = self.get(name)?;
        if env.status != EnvStatus::Archived {
            return Ok(env);
        }
        env.status = if env.approved_revision == Some(env.revision) {
            EnvStatus::Approved
        } else {
            EnvStatus::Draft
        };
        self.write_raw(&env)?;
        Ok(env)
    }

    /// Attach a [`CheckReport`] from `env_test` while preserving the current `status`.
    pub fn set_checks(&self, name: &str, report: CheckReport) -> Result<Environment, StoreError> {
        if name == MACHINE_ENV_NAME {
            return Err(StoreError::Invalid(
                "`machine` is synthesized and cannot store checks".to_owned(),
            ));
        }
        let mut env = self.get(name)?;
        env.checks = Some(report);
        self.write_raw(&env)?;
        Ok(env)
    }

    /// Delete `<name>.yaml` from disk (refuses reserved `"machine"`).
    pub fn delete(&self, name: &str) -> Result<(), StoreError> {
        if name == MACHINE_ENV_NAME {
            return Err(StoreError::Invalid(
                "`machine` cannot be deleted".to_owned(),
            ));
        }
        let path = self.path_for(name)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(StoreError::NotFound(name.to_owned()))
            }
            Err(e) => Err(StoreError::Io(format!("remove {}: {e}", path.display()))),
        }
    }

    /// Validate §20.1 narrow-only inheritance of `child` against its `parent` chain.
    ///
    /// - Detects cycles and missing/archived parents.
    /// - When `parent == "machine"`, all machine resources are eligible (no narrowing violation).
    /// - Otherwise verifies `rules >= parent.rules`, `fence >= parent.fence`,
    ///   `allow_host_automation <= parent.allow_host_automation`, and that every kept secret,
    ///   MCP server, socket, keychain, login, AWS profile, kube context, path grant, and host
    ///   rule is within the parent's effective set — naming the exact widening item on error.
    pub fn validate_narrowing(&self, child: &Environment) -> Result<(), StoreError> {
        let parent_name = child.effective_parent();
        if parent_name.is_empty() || parent_name == MACHINE_ENV_NAME {
            return Ok(());
        }
        if parent_name == child.name {
            return Err(StoreError::Invalid(format!(
                "environment `{}` cannot be its own parent",
                child.name
            )));
        }
        // Detect cycles along the ancestor chain and verify every ancestor has an approved snapshot.
        let mut seen = BTreeSet::new();
        seen.insert(child.name.clone());
        let mut cursor = parent_name.to_owned();
        while !cursor.is_empty() && cursor != MACHINE_ENV_NAME {
            if !seen.insert(cursor.clone()) {
                return Err(StoreError::Invalid(format!(
                    "parent cycle detected involving `{cursor}`"
                )));
            }
            let current_anc = self.get(&cursor).map_err(|_| {
                StoreError::Invalid(format!(
                    "parent environment `{cursor}` does not exist"
                ))
            })?;
            if current_anc.status == EnvStatus::Archived {
                return Err(StoreError::Invalid(format!(
                    "parent environment `{cursor}` is archived"
                )));
            }
            let anc = self.get_approved_snapshot(&cursor)?;
            cursor = anc.effective_parent().to_owned();
        }

        let parent = self.get_approved_snapshot(parent_name)?;
        validate_child_narrows_parent(child, &parent)
    }

    /// Path to `<dir>/machine.<engine>.inventory.yaml` (§20.1, §23.1).
    #[must_use]
    pub fn inventory_path(&self, engine: &str) -> PathBuf {
        let safe: String = engine
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let slug = if safe.is_empty() { "local" } else { &safe };
        self.dir.join(format!("machine.{slug}.inventory.yaml"))
    }

    /// Read `environments/machine.<engine>.inventory.yaml` (returns empty inventory if absent).
    pub fn get_machine_inventory(&self, engine: &str) -> Result<MachineInventory, StoreError> {
        let path = self.inventory_path(engine);
        let raw = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(MachineInventory {
                    engine: engine.to_owned(),
                    scanned_at_ms: 0,
                    items: Vec::new(),
                });
            }
            Err(e) => return Err(StoreError::Io(format!("read {}: {e}", path.display()))),
        };
        serde_yaml::from_str(&raw)
            .map_err(|e| StoreError::Invalid(format!("parse {}: {e}", path.display())))
    }

    /// Persist `environments/machine.<engine>.inventory.yaml` (metadata only — rejects suspected
    /// raw secret values in item names or details, §20.1, §23.1).
    pub fn put_machine_inventory(
        &self,
        mut inv: MachineInventory,
        default_engine: &str,
    ) -> Result<MachineInventory, StoreError> {
        if inv.engine.trim().is_empty() {
            inv.engine = default_engine.to_owned();
        }
        if inv.scanned_at_ms <= 0 {
            inv.scanned_at_ms = chrono::Utc::now().timestamp_millis();
        }
        for (idx, item) in inv.items.iter().enumerate() {
            if item.kind.trim().is_empty() || item.name.trim().is_empty() {
                return Err(StoreError::Invalid(format!(
                    "inventory item[{idx}] requires non-empty `kind` and `name`"
                )));
            }
            if looks_like_raw_secret(&item.name) || looks_like_raw_secret(&item.detail) {
                return Err(StoreError::Invalid(format!(
                    "inventory item[{idx}] `{}` appears to contain a raw secret value (inventory must store metadata only)",
                    item.name
                )));
            }
        }
        let path = self.inventory_path(&inv.engine);
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| StoreError::Io(format!("create {}: {e}", self.dir.display())))?;
        let yaml = serde_yaml::to_string(&inv)
            .map_err(|e| StoreError::Io(format!("serialize machine inventory: {e}")))?;
        platform::files::write_atomic(&path, yaml.as_bytes())
            .map_err(|e| StoreError::Io(format!("write {}: {e}", path.display())))?;
        Ok(inv)
    }

    /// Persist per-session L6 allow patterns (§23.2).
    pub fn save_allow_patterns(
        &self,
        session: SessionId,
        patterns: &[tools::registry::EnvAllowPattern],
    ) -> Result<(), StoreError> {
        let dir = self.dir.join(ALLOW_PATTERNS_DIR);
        let path = dir.join(format!("{session}.json"));
        if patterns.is_empty() {
            let _ = std::fs::remove_file(&path);
            return Ok(());
        }
        std::fs::create_dir_all(&dir)
            .map_err(|e| StoreError::Io(format!("create {}: {e}", dir.display())))?;
        let json = serde_json::to_vec_pretty(patterns)
            .map_err(|e| StoreError::Io(format!("serialize allow patterns: {e}")))?;
        platform::files::write_atomic(&path, &json)
            .map_err(|e| StoreError::Io(format!("write {}: {e}", path.display())))?;
        Ok(())
    }

    /// Load persisted per-session L6 allow patterns (§23.2).
    #[must_use]
    pub fn load_allow_patterns(&self, session: SessionId) -> Vec<tools::registry::EnvAllowPattern> {
        let path = self
            .dir
            .join(ALLOW_PATTERNS_DIR)
            .join(format!("{session}.json"));
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    /// Delete persisted per-session L6 allow patterns.
    pub fn remove_allow_patterns(&self, session: SessionId) {
        let path = self
            .dir
            .join(ALLOW_PATTERNS_DIR)
            .join(format!("{session}.json"));
        let _ = std::fs::remove_file(path);
    }

    fn write_raw(&self, env: &Environment) -> Result<(), StoreError> {
        let path = self.path_for(&env.name)?;
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| StoreError::Io(format!("create {}: {e}", self.dir.display())))?;
        let yaml = serde_yaml::to_string(env)
            .map_err(|e| StoreError::Io(format!("serialize {}: {e}", env.name)))?;
        platform::files::write_atomic(&path, yaml.as_bytes())
            .map_err(|e| StoreError::Io(format!("write {}: {e}", path.display())))?;
        Ok(())
    }
}

/// Validate §20.1 narrow-only constraints of `child` against a concrete (non-`machine`) `parent`.
pub fn validate_child_narrows_parent(
    child: &Environment,
    parent: &Environment,
) -> Result<(), StoreError> {
    if child.policy.rules < parent.policy.rules {
        return Err(StoreError::Invalid(format!(
            "cannot widen policy.rules from `{}` (parent `{}`) to `{}`",
            parent.policy.rules.as_str(),
            parent.name,
            child.policy.rules.as_str()
        )));
    }
    if child.policy.fence < parent.policy.fence {
        return Err(StoreError::Invalid(format!(
            "cannot widen policy.fence from `{}` (parent `{}`) to `{}`",
            parent.policy.fence.as_str(),
            parent.name,
            child.policy.fence.as_str()
        )));
    }
    if child.policy.allow_host_automation && !parent.policy.allow_host_automation {
        return Err(StoreError::Invalid(format!(
            "cannot widen policy.allow_host_automation (disabled on parent `{}`)",
            parent.name
        )));
    }
    if child.policy.discoverable && !parent.policy.discoverable {
        return Err(StoreError::Invalid(format!(
            "cannot widen policy.discoverable (disabled on parent `{}`)",
            parent.name
        )));
    }

    // Collect parent's effective sets.
    let mut parent_secret_refs: BTreeSet<String> = BTreeSet::new();
    let mut parent_mcps: BTreeSet<String> = BTreeSet::new();
    let mut parent_sockets: BTreeSet<String> = BTreeSet::new();
    let mut parent_logins: BTreeSet<String> = BTreeSet::new();
    let mut parent_has_keychain = false;
    let mut parent_path_grants: Vec<access_rules::PathGrant> = Vec::new();
    let mut parent_host_rules: Vec<String> = Vec::new();
    let mut parent_aws_sections: BTreeSet<String> = BTreeSet::new();
    let mut parent_kube_contexts: BTreeSet<String> = BTreeSet::new();

    for p in &parent.primitives {
        match p {
            Primitive::Secret { secret_ref, .. } => {
                parent_secret_refs.insert(secret_ref.trim().to_owned());
            }
            Primitive::File {
                filename,
                content,
                env,
                ..
            } => {
                if let Ok(refs) = scan_secret_placeholders(content) {
                    parent_secret_refs.extend(refs);
                }
                if is_aws_file(filename, env.as_deref()) {
                    parent_aws_sections.extend(extract_ini_sections(content));
                }
                if is_kube_file(filename, env.as_deref()) {
                    parent_kube_contexts.extend(extract_kube_names(content, "contexts"));
                }
            }
            Primitive::Mcp { server, env } => {
                parent_mcps.insert(server.clone());
                for v in env.values() {
                    if let Ok(refs) = scan_secret_placeholders(v) {
                        parent_secret_refs.extend(refs);
                    }
                }
            }
            Primitive::Socket { path } => {
                parent_sockets.insert(path.trim().to_owned());
            }
            Primitive::Keychain {} => parent_has_keychain = true,
            Primitive::Login { name, grants, .. } => {
                parent_logins.insert(name.clone());
                for g in grants {
                    parent_path_grants.push(access_rules::PathGrant {
                        glob: g.glob.clone(),
                        write: g.access == PathAccess::Readwrite,
                    });
                }
            }
            Primitive::Path { glob, access } => {
                parent_path_grants.push(access_rules::PathGrant {
                    glob: glob.clone(),
                    write: *access == PathAccess::Readwrite,
                });
            }
            Primitive::Host { rule } => parent_host_rules.push(rule.clone()),
            Primitive::Var { .. } => {}
        }
    }

    for p in &child.primitives {
        match p {
            Primitive::Secret { key, secret_ref } => {
                if !parent_secret_refs.contains(secret_ref.trim()) {
                    return Err(StoreError::Invalid(format!(
                        "cannot widen secret `{key}` (`{secret_ref}`): not present in parent `{}`",
                        parent.name
                    )));
                }
            }
            Primitive::File {
                filename,
                content,
                env,
                ..
            } => {
                for r in scan_secret_placeholders(content)? {
                    if !parent_secret_refs.contains(&r) {
                        return Err(StoreError::Invalid(format!(
                            "cannot widen file `{filename}` secret ref `{r}`: not present in parent `{}`",
                            parent.name
                        )));
                    }
                }
                if is_aws_file(filename, env.as_deref()) && !parent_aws_sections.is_empty() {
                    for sec in extract_ini_sections(content) {
                        if !parent_aws_sections.contains(&sec) {
                            return Err(StoreError::Invalid(format!(
                                "cannot widen AWS section `[{sec}]` in `{filename}`: not present in parent `{}`",
                                parent.name
                            )));
                        }
                    }
                }
                if is_kube_file(filename, env.as_deref()) && !parent_kube_contexts.is_empty() {
                    for ctx in extract_kube_names(content, "contexts") {
                        if !parent_kube_contexts.contains(&ctx) {
                            return Err(StoreError::Invalid(format!(
                                "cannot widen kube context `{ctx}` in `{filename}`: not present in parent `{}`",
                                parent.name
                            )));
                        }
                    }
                }
            }
            Primitive::Mcp { server, env } => {
                if !parent_mcps.contains(server) {
                    return Err(StoreError::Invalid(format!(
                        "cannot widen MCP server `{server}`: not present in parent `{}`",
                        parent.name
                    )));
                }
                for (k, v) in env {
                    for r in scan_secret_placeholders(v)? {
                        if !parent_secret_refs.contains(&r) {
                            return Err(StoreError::Invalid(format!(
                                "cannot widen MCP `{server}` env `{k}` secret ref `{r}`: not present in parent `{}`",
                                parent.name
                            )));
                        }
                    }
                }
            }
            Primitive::Socket { path } => {
                if !parent_sockets.contains(path.trim()) {
                    return Err(StoreError::Invalid(format!(
                        "cannot widen socket `{path}`: not present in parent `{}`",
                        parent.name
                    )));
                }
            }
            Primitive::Keychain {} => {
                if !parent_has_keychain {
                    return Err(StoreError::Invalid(format!(
                        "cannot widen keychain grant: not present in parent `{}`",
                        parent.name
                    )));
                }
            }
            Primitive::Login { name, .. } => {
                if !parent_logins.contains(name) {
                    return Err(StoreError::Invalid(format!(
                        "cannot widen login `{name}`: not present in parent `{}`",
                        parent.name
                    )));
                }
            }
            Primitive::Path { glob, access } => {
                let want_write = *access == PathAccess::Readwrite;
                if parent.policy.fence == Fence::Strict {
                    if !path_glob_covered_by_parent(glob, want_write, &parent_path_grants) {
                        return Err(StoreError::Invalid(format!(
                            "cannot widen path grant `{glob}` ({access:?}): not covered by parent `{}`",
                            parent.name
                        )));
                    }
                } else if !parent_path_grants.is_empty() && looks_like_credential_path(glob) {
                    if !path_glob_covered_by_parent(glob, want_write, &parent_path_grants) {
                        return Err(StoreError::Invalid(format!(
                            "cannot widen credential path grant `{glob}`: not present in parent `{}`",
                            parent.name
                        )));
                    }
                }
            }
            Primitive::Host { rule } => {
                let trimmed = rule.trim();
                // Adding a `!` deny always narrows.
                if trimmed.starts_with('!') {
                    continue;
                }
                if !host_rule_covered_by_parent(trimmed, parent.policy.fence, &parent_host_rules) {
                    return Err(StoreError::Invalid(format!(
                        "cannot widen host rule `{trimmed}`: not allowed by parent `{}`",
                        parent.name
                    )));
                }
            }
            Primitive::Var { .. } => {}
        }
    }

    Ok(())
}

fn looks_like_credential_path(glob: &str) -> bool {
    let norm = access_rules::normalize_path_with_home(glob, None).unwrap_or_else(|_| glob.to_owned());
    let sample = sample_path_for_glob(&norm);
    for cred in access_rules::credential_paths() {
        let cred_norm =
            access_rules::normalize_path_with_home(&cred, None).unwrap_or(cred);
        let cred_grant = [access_rules::PathGrant {
            glob: cred_norm.clone(),
            write: true,
        }];
        if access_rules::check_path(&cred_grant, Path::new(&sample), false).allow {
            return true;
        }
        let child_grant = [access_rules::PathGrant {
            glob: norm.clone(),
            write: true,
        }];
        let cred_sample = sample_path_for_glob(&cred_norm);
        if access_rules::check_path(&child_grant, Path::new(&cred_sample), false).allow {
            return true;
        }
    }
    false
}

fn sample_path_for_glob(glob: &str) -> String {
    glob.replace("**", "a/b").replace('*', "x")
}

fn path_glob_covered_by_parent(
    child_glob: &str,
    want_write: bool,
    parent_grants: &[access_rules::PathGrant],
) -> bool {
    let child_norm = access_rules::normalize_path_with_home(child_glob, None)
        .unwrap_or_else(|_| child_glob.to_owned());
    // Exact match check first (with access check)
    for pg in parent_grants {
        let pg_norm = access_rules::normalize_path_with_home(&pg.glob, None)
            .unwrap_or_else(|_| pg.glob.clone());
        if pg_norm == child_norm && (!want_write || pg.write) {
            return true;
        }
    }
    // Check that representative sample paths under `child_norm` are allowed by `parent_grants`,
    // and ensure a wider wildcard (`/**`) cannot match a narrower parent single-file grant.
    let samples = if child_norm.contains("**") {
        vec![
            child_norm.replace("**", "a"),
            child_norm.replace("**", "a/b/c"),
        ]
    } else if child_norm.contains('*') {
        vec![
            child_norm.replace('*', "a"),
            child_norm.replace('*', "other-entry"),
        ]
    } else {
        vec![child_norm]
    };
    samples.iter().all(|s| {
        access_rules::check_path_with_home(parent_grants, Path::new(s), want_write, None, false)
            .allow
    })
}

fn host_rule_covered_by_parent(
    child_rule: &str,
    parent_fence: Fence,
    parent_rules: &[String],
) -> bool {
    if parent_fence == Fence::Open && parent_rules.is_empty() {
        return true;
    }
    if parent_rules.iter().any(|r| r.trim() == child_rule) {
        return true;
    }
    let Ok(parsed) = access_rules::parse_host_rule(child_rule) else {
        return false;
    };
    // Build a representative host/port target for `child_rule` and check against parent's fence+rules.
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
    // If child omits port (`None`) while parent restricts ports, test an arbitrary non-443 port too.
    let ports_to_check: Vec<Option<u16>> = match sample_port {
        Some(p) => vec![Some(p)],
        None => vec![Some(443), Some(8443)],
    };
    ports_to_check.iter().all(|&p| {
        access_rules::check_host_fenced(parent_fence.to_access_rules(), parent_rules, &sample_host, p)
            .allow
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EnvColor, EnvPolicy, PolicyRules};

    fn sample_env(name: &str) -> Environment {
        Environment {
            name: name.to_owned(),
            title: "Sample Env".to_owned(),
            parent: default_parent(),
            color: EnvColor::Blue,
            status: EnvStatus::Approved, // should be downgraded by put()
            created_by: "agent:test".to_owned(),
            primitives: vec![
                Primitive::Var {
                    key: "APP_ENV".to_owned(),
                    value: "staging".to_owned(),
                },
                Primitive::Secret {
                    key: "API_TOKEN".to_owned(),
                    secret_ref: "{{secret:aws/prod/api-token}}".to_owned(),
                },
            ],
            policy: EnvPolicy {
                rules: PolicyRules::AskWrites,
                guard: GuardMode::Off,
                auto_off: Some("30m".to_owned()),
                inherit_to_subagents: false,
                ..EnvPolicy::default()
            },
            checks: None,
            revision: 0,
            approved_revision: None,
        }
    }

    #[test]
    fn put_always_forces_draft_and_approve_promotes() {
        let tmp = tempfile::tempdir().unwrap();
        let store = EnvStore::open(tmp.path().join(ENVIRONMENTS_DIR)).unwrap();

        let (saved, warnings) = store.put(sample_env("acme-staging")).unwrap();
        assert_eq!(saved.status, EnvStatus::Draft);
        assert!(warnings.is_empty());

        let loaded = store.get("acme-staging").unwrap();
        assert_eq!(loaded.status, EnvStatus::Draft);

        let approved = store.approve("acme-staging").unwrap();
        assert_eq!(approved.status, EnvStatus::Approved);
        assert_eq!(store.get("acme-staging").unwrap().status, EnvStatus::Approved);

        // Re-editing via put downgrades back to draft (§5)
        let (reedited, _) = store.put(approved).unwrap();
        assert_eq!(reedited.status, EnvStatus::Draft);
    }

    #[test]
    fn validation_rejects_bad_names_vm_guard_raw_secret_ref_and_relative_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let store = EnvStore::open(tmp.path().join(ENVIRONMENTS_DIR)).unwrap();

        for bad_name in ["", "Upper", "-bad", "a_b", "../escape", &"a".repeat(49)] {
            assert!(validate_name(bad_name).is_err(), "{bad_name}");
        }

        // guard: vm rejected in v1
        let mut vm_env = sample_env("vm-env");
        vm_env.policy.guard = GuardMode::Vm;
        assert!(store.put(vm_env).is_err());

        // raw value in secret primitive rejected
        let mut raw_sec = sample_env("raw-sec");
        raw_sec.primitives.push(Primitive::Secret {
            key: "BAD".to_owned(),
            secret_ref: "not-a-placeholder".to_owned(),
        });
        assert!(store.put(raw_sec).is_err());

        // warning on suspected raw secret in var
        let mut warn_env = sample_env("warn-env");
        warn_env.primitives.push(Primitive::Var {
            key: "GH_TOKEN".to_owned(),
            value: "ghp_1234567890abcdef".to_owned(),
        });
        let (_, warnings) = store.put(warn_env).unwrap();
        assert!(!warnings.is_empty());
    }

    #[test]
    fn machine_is_reserved_and_synthesized_and_inventory_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let store = EnvStore::open(tmp.path().join(ENVIRONMENTS_DIR)).unwrap();

        let m = store.get("machine").unwrap();
        assert_eq!(m.name, "machine");
        assert_eq!(m.status, EnvStatus::Approved);
        assert_eq!(m.effective_guard(), GuardMode::Off);
        assert!(store.put(sample_env("machine")).is_err());
        assert!(store.delete("machine").is_err());

        // Inventory round-trip & raw secret rejection
        let empty = store.get_machine_inventory("eng-1").unwrap();
        assert!(empty.items.is_empty());

        let inv = MachineInventory {
            engine: "eng-1".to_owned(),
            scanned_at_ms: 1_700_000_000_000,
            items: vec![crate::model::InventoryItem {
                kind: "aws_profile".to_owned(),
                name: "acme-core".to_owned(),
                detail: "region=us-east-1".to_owned(),
                paths: vec!["~/.aws/config".to_owned()],
            }],
        };
        store.put_machine_inventory(inv.clone(), "eng-1").unwrap();
        assert_eq!(store.get_machine_inventory("eng-1").unwrap(), inv);
        // Inventory file must NOT appear in store.list()
        assert!(store.list().unwrap().is_empty());

        let bad_inv = MachineInventory {
            engine: "eng-1".to_owned(),
            scanned_at_ms: 1,
            items: vec![crate::model::InventoryItem {
                kind: "env_secret".to_owned(),
                name: "GH_TOKEN".to_owned(),
                detail: "ghp_1234567890abcdef".to_owned(),
                paths: vec![],
            }],
        };
        assert!(store.put_machine_inventory(bad_inv, "eng-1").is_err());
    }

    #[test]
    fn narrow_only_validation_rejects_widening_and_allows_narrowing() {
        let tmp = tempfile::tempdir().unwrap();
        let store = EnvStore::open(tmp.path().join(ENVIRONMENTS_DIR)).unwrap();

        let mut parent = sample_env("acme-base");
        parent.policy.rules = PolicyRules::AskWrites;
        parent.policy.fence = Fence::Strict;
        parent.primitives.push(Primitive::Path {
            glob: "~/work/acme/**".to_owned(),
            access: PathAccess::Read,
        });
        parent.primitives.push(Primitive::Host {
            rule: "*.amazonaws.com:443".to_owned(),
        });
        parent.primitives.push(Primitive::Mcp {
            server: "kubernetes".to_owned(),
            env: Default::default(),
        });
        store.put(parent).unwrap();
        store.approve("acme-base").unwrap();

        // Valid narrowed child
        let mut child = sample_env("acme-narrow");
        child.parent = "acme-base".to_owned();
        child.policy.rules = PolicyRules::AskAll;
        child.policy.fence = Fence::Strict;
        child.primitives.push(Primitive::Path {
            glob: "~/work/acme/sub/**".to_owned(),
            access: PathAccess::Read,
        });
        child.primitives.push(Primitive::Host {
            rule: "sts.us-east-1.amazonaws.com:443".to_owned(),
        });
        child.primitives.push(Primitive::Mcp {
            server: "kubernetes".to_owned(),
            env: Default::default(),
        });
        assert!(store.put(child.clone()).is_ok());

        // Widening rules rejected
        let mut wide_rules = child.clone();
        wide_rules.policy.rules = PolicyRules::Normal;
        let err = store.put(wide_rules).unwrap_err().to_string();
        assert!(err.contains("policy.rules"), "{err}");

        // Widening fence rejected
        let mut wide_fence = child.clone();
        wide_fence.policy.fence = Fence::Open;
        let err = store.put(wide_fence).unwrap_err().to_string();
        assert!(err.contains("policy.fence"), "{err}");

        // Widening secret rejected
        let mut wide_secret = child.clone();
        wide_secret.primitives.push(Primitive::Secret {
            key: "EXTRA".to_owned(),
            secret_ref: "{{secret:unapproved-secret}}".to_owned(),
        });
        let err = store.put(wide_secret).unwrap_err().to_string();
        assert!(err.contains("EXTRA"), "{err}");

        // Widening MCP server rejected
        let mut wide_mcp = child.clone();
        wide_mcp.primitives.push(Primitive::Mcp {
            server: "github".to_owned(),
            env: Default::default(),
        });
        let err = store.put(wide_mcp).unwrap_err().to_string();
        assert!(err.contains("github"), "{err}");

        // Widening read -> readwrite path rejected
        let mut wide_path = child.clone();
        wide_path.primitives.push(Primitive::Path {
            glob: "~/work/acme/sub/**".to_owned(),
            access: PathAccess::Readwrite,
        });
        let err = store.put(wide_path).unwrap_err().to_string();
        assert!(err.contains("~/work/acme/sub/**"), "{err}");

        // Widening host rejected
        let mut wide_host = child;
        wide_host.primitives.push(Primitive::Host {
            rule: "evil.example.org:443".to_owned(),
        });
        let err = store.put(wide_host).unwrap_err().to_string();
        assert!(err.contains("evil.example.org:443"), "{err}");
    }

    #[test]
    fn l1_revision_pinning_and_archive_unarchive() {
        let tmp = tempfile::tempdir().unwrap();
        let store = EnvStore::open(tmp.path().join(ENVIRONMENTS_DIR)).unwrap();

        let (v1, _) = store.put(sample_env("pinned-env")).unwrap();
        assert_eq!(v1.revision, 1);
        assert_eq!(v1.approved_revision, None);
        assert!(store.get_approved_snapshot("pinned-env").is_err());

        let approved_v1 = store.approve("pinned-env").unwrap();
        assert_eq!(approved_v1.revision, 1);
        assert_eq!(approved_v1.approved_revision, Some(1));
        assert!(store.approved_snapshot_path("pinned-env", 1).unwrap().exists());

        // Edit into draft v2: approved snapshot stays pinned to v1!
        let mut edited = approved_v1.clone();
        edited.title = "Edited Draft V2".to_owned();
        let (v2_draft, _) = store.put(edited).unwrap();
        assert_eq!(v2_draft.status, EnvStatus::Draft);
        assert_eq!(v2_draft.revision, 2);
        assert_eq!(v2_draft.approved_revision, Some(1));

        let snap = store.get_approved_snapshot("pinned-env").unwrap();
        assert_eq!(snap.title, "Sample Env");
        assert_eq!(snap.revision, 1);

        // Archive blocks get_approved_snapshot; unarchive keeps Draft when disk YAML is a newer
        // draft (M2: approved_revision=Some(1) != Some(revision=2)), while pinned v1 snapshot remains loadable.
        let arch = store.archive("pinned-env").unwrap();
        assert_eq!(arch.status, EnvStatus::Archived);
        assert!(store.get_approved_snapshot("pinned-env").is_err());
        let unarch = store.unarchive("pinned-env").unwrap();
        assert_eq!(unarch.status, EnvStatus::Draft);
        assert_eq!(store.get_approved_snapshot("pinned-env").unwrap().revision, 1);

        // Once v2 is approved (approved_revision == Some(revision)), archive -> unarchive restores Approved.
        let approved_v2 = store.approve("pinned-env").unwrap();
        assert_eq!(approved_v2.approved_revision, Some(approved_v2.revision));
        store.archive("pinned-env").unwrap();
        let unarch_v2 = store.unarchive("pinned-env").unwrap();
        assert_eq!(unarch_v2.status, EnvStatus::Approved);
    }

    #[test]
    fn m2_validate_narrowing_uses_parent_approved_snapshot_not_draft() {
        let tmp = tempfile::tempdir().unwrap();
        let store = EnvStore::open(tmp.path().join(ENVIRONMENTS_DIR)).unwrap();

        // Approve narrow parent v1 (strict fence, only kubernetes MCP).
        let mut parent = sample_env("parent-env");
        parent.policy.fence = Fence::Strict;
        parent.primitives.push(Primitive::Mcp {
            server: "kubernetes".to_owned(),
            env: Default::default(),
        });
        store.put(parent).unwrap();
        let approved_parent = store.approve("parent-env").unwrap();

        // Draft a wider parent v2 on disk adding `github` MCP and loosening fence to Open (unapproved!).
        let mut wider_draft = approved_parent;
        wider_draft.policy.fence = Fence::Open;
        wider_draft.primitives.push(Primitive::Mcp {
            server: "github".to_owned(),
            env: Default::default(),
        });
        let (draft_saved, _) = store.put(wider_draft).unwrap();
        assert_eq!(draft_saved.status, EnvStatus::Draft);

        // Child attempting to inherit `github` from the unapproved parent draft MUST fail!
        let mut child = sample_env("child-env");
        child.parent = "parent-env".to_owned();
        child.policy.fence = Fence::Strict;
        child.primitives.push(Primitive::Mcp {
            server: "github".to_owned(),
            env: Default::default(),
        });
        let err = store.put(child).unwrap_err().to_string();
        assert!(err.contains("github"), "{err}");

        // Child with never-approved parent draft MUST also fail.
        let never_approved = sample_env("draft-only-parent");
        store.put(never_approved).unwrap();
        let mut child2 = sample_env("child-of-draft");
        child2.parent = "draft-only-parent".to_owned();
        assert!(store.put(child2).is_err());
    }

    #[test]
    fn m3_approved_snapshots_live_in_mirrored_non_dot_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path();
        let specs = EnvStore::mirror_specs(data_dir);

        let approved_spec = specs
            .iter()
            .find(|s| s.table == APPROVED_SNAPSHOTS_TABLE)
            .expect("approved snapshots must have a mirror_at spec");
        let dir_name = approved_spec
            .dir
            .file_name()
            .and_then(|n| n.to_str())
            .expect("dir basename");
        assert!(
            !dir_name.starts_with('.'),
            "mirrored approved snapshot dir must not be a dot-dir: {dir_name}"
        );

        let store = EnvStore::open(data_dir.join(ENVIRONMENTS_DIR)).unwrap();
        store.put(sample_env("replicated-env")).unwrap();
        let approved = store.approve("replicated-env").unwrap();
        let snap_path = store
            .approved_snapshot_path("replicated-env", approved.revision)
            .unwrap();
        assert!(snap_path.exists());
        assert_eq!(snap_path.parent(), Some(approved_spec.dir.as_path()));
        let fname = snap_path.file_name().and_then(|n| n.to_str()).unwrap();
        assert!(!fname.starts_with('.'));
    }
}
