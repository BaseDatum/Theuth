//! Toggleable, composable per-session access bundles (design doc 232).
//!
//! Provides:
//! - [`model`]: §13.2 data types, wire events (`environments.changed`), and summaries.
//! - [`store`]: per-machine YAML load/save/validate at `<data_dir>/environments/<name>.yaml`
//!   (not mesh-replicated, §25).
//! - [`wildcard`]: deterministic host/path wildcard matcher and [`explain()`].
//! - [`materialize`]: per-session file materialization (mode `0600`), multi-environment merging,
//!   secret expansion, and scrubber registration.
//! - [`tools`]: the six agent tools (`env_list`, `env_get`, `env_put`, `env_test`, `env_draft`,
//!   `env_request`).
//! - [`rpc`]: owner-audience `EnvironmentsApi` JSON-RPC methods.
//! - [`plugin`]: [`EnvironmentsPlugin`], [`EnvironmentsService`], `EnvOverlay` hook installation,
//!   and `auto_off` timers.

pub mod access;
pub(crate) mod config_files;
pub mod login;
pub mod materialize;
pub mod model;
pub mod plugin;
pub mod rpc;
pub mod store;
pub mod tools;
pub mod wildcard;

/// Built-in environments discovery & composition skill installed by `first_run()` (§15.3).
pub const ENVIRONMENTS_SKILL: &str = include_str!("../ENVIRONMENTS_SKILL.md");

pub use materialize::{
    MergedPolicy, RUNTIME_ENV_SUBDIR, SecretExpander, THEUTH_DATA_DISPLAY_LABEL,
    ToolsSecretExpander, cleanup_session_dir, compute_deny_paths, compute_deny_paths_with_home,
    compute_effective_confinement, default_runtime_root, format_hidden_paths, materialize,
    materialize_in, materialize_with, merge_policy, resolve_env_file_refs, session_env_dir,
    sweep_runtime_dir,
};
pub use model::{
    AccessDecision, AccessRequest, AccessRequestDecision, AccessRequestItem,
    AccessRequestItemInput, AccessRequestScope, AccessRequestStatus, AccessSearchResult,
    ActiveEnvSummary, AddAllowPatternResult, CheckItem, CheckKind, CheckReport,
    DeleteEnvironmentResult, EnvColor, EnvDraftReceipt, EnvListItem, EnvPolicy,
    EnvRequestAccessReceipt, EnvRequestReceipt, EnvStatus, Environment, EnvironmentChangeKind,
    EnvironmentSummary, EnvironmentsEvent, ExplainResult, ExplainTarget, Fence, GuardMode,
    InventoryItem, MACHINE_ENV_NAME, MachineInventory, MaterializedEnv, PathAccess, PolicyRules,
    Primitive, PrimitiveCounts, RevokeAllowPatternResult, SessionEnvironmentsState, default_parent,
};
pub use plugin::{
    ENVIRONMENTS_ACTOR, EnvironmentsActor, EnvironmentsPlugin, EnvironmentsService, GetService,
    ServiceHandle, declare_wire, project_environments, workspace_environments,
};
pub use rpc::{EnvironmentsApiClient, rpc_module};
pub use store::{
    ACCESS_REQUESTS_DB, ACCESS_REQUESTS_DIR, ACCESS_REQUESTS_TABLE, ALLOW_PATTERNS_DIR,
    APPROVED_SNAPSHOTS_DB, APPROVED_SNAPSHOTS_DIR, APPROVED_SNAPSHOTS_TABLE, ENVIRONMENTS_DB,
    ENVIRONMENTS_DIR, ENVIRONMENTS_TABLE, EnvStore, MAX_PRIMITIVES, MirrorSpec, StoreError,
    scan_secret_placeholders, validate_child_narrows_parent, validate_env_key,
    validate_environment, validate_filename, validate_name,
};
pub use wildcard::{
    Decision, HostMatcher, LabelPat, ParsedHostRule, ParsedHostTarget, PathGrant, PathGrantLike,
    canonicalize_ip, check_host, check_host_with_ips, check_path, check_path_with_home, check_url,
    explain, explain_host_rules, explain_with_home, explain_with_relays, is_private_host,
    is_private_ip, normalize_path_with_home, parse_host_rule, parse_host_target, preset_paths,
    resolve_realpath, validate_host_rule, validate_path_glob,
};
