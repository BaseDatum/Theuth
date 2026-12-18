//! Environment data model, wire events, and summaries (design doc 232 §3, §9, §13.2).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use runtime::SessionId;
use serde::{Deserialize, Serialize};

/// Badge/chip color for an environment.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum EnvColor {
    /// Default neutral badge.
    #[default]
    Neutral,
    /// Blue accent.
    Blue,
    /// Green accent.
    Green,
    /// Orange accent (common for staging/prod or `ask_all`).
    Orange,
    /// Red accent.
    Red,
    /// Purple accent.
    Purple,
}

impl EnvColor {
    /// Wire/contract string representation (`neutral` | `blue` | `green` | `orange` | `red` | `purple`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Neutral => "neutral",
            Self::Blue => "blue",
            Self::Green => "green",
            Self::Orange => "orange",
            Self::Red => "red",
            Self::Purple => "purple",
        }
    }
}

/// Reserved name of the implicit machine root environment (§20.1, §23.1).
pub const MACHINE_ENV_NAME: &str = "machine";

/// Default parent environment slug (`"machine"`, §20.1, §23.1).
#[must_use]
pub fn default_parent() -> String {
    MACHINE_ENV_NAME.to_owned()
}

/// Lifecycle status of an environment definition on disk (§13.2, §21.3, §23.1).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum EnvStatus {
    /// Draft (cannot be activated until a human approves it).
    #[default]
    Draft,
    /// Approved by a human; eligible for session activation.
    Approved,
    /// Archived (cannot be activated or resolved as a default; pauses live sessions carrying it).
    Archived,
}

/// User-facing containment fence dial (§20.2, §23.1).
///
/// Ordered from least strict to strictest (`Open < Standard < Strict`) so multi-environment
/// merges take `max()` and child environments may only narrow (`child.fence >= parent.fence`).
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Fence {
    /// Files: normal except removed credential locations + theuth data dir. Network: unrestricted.
    #[default]
    Open,
    /// Files: same as Open. Network: public internet allowed, private/LAN/tailnet denied unless
    /// listed, cloud metadata always denied.
    Standard,
    /// Allow-list only for paths and hosts.
    Strict,
}

impl Fence {
    /// Wire/contract string representation (`open` | `standard` | `strict`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Standard => "standard",
            Self::Strict => "strict",
        }
    }

    /// Convert to [`access_rules::Fence`].
    #[must_use]
    pub const fn to_access_rules(self) -> access_rules::Fence {
        match self {
            Self::Open => access_rules::Fence::Open,
            Self::Standard => access_rules::Fence::Standard,
            Self::Strict => access_rules::Fence::Strict,
        }
    }
}

/// Tool approval/mutation policy enforced while an environment is active.
///
/// Ordered from least strict to strictest (`Normal < AskWrites < AskAll < ReadOnly`)
/// so multi-environment merges take `max()`.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PolicyRules {
    /// No extra environment approval rules.
    #[default]
    Normal,
    /// Require human approval for mutating/destructive tools.
    AskWrites,
    /// Require human approval for every non-loop-local tool.
    AskAll,
    /// Deny mutating/destructive tools and write path queries.
    ReadOnly,
}

impl PolicyRules {
    /// Wire/contract string representation (`normal` | `ask_writes` | `ask_all` | `read_only`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::AskWrites => "ask_writes",
            Self::AskAll => "ask_all",
            Self::ReadOnly => "read_only",
        }
    }
}

/// Containment tier for an active environment.
///
/// Ordered from least strict to strictest (`Off < Sandboxed < Vm`).
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum GuardMode {
    /// Overlay and policy only; path/host rules are advisory.
    #[default]
    Off,
    /// OS confinement (`nono`) + in-daemon filtering proxy.
    Sandboxed,
    /// Reserved for microsandbox VM routing (rejected in v1).
    Vm,
}

impl GuardMode {
    /// Wire/contract string representation (`off` | `sandboxed` | `vm`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Sandboxed => "sandboxed",
            Self::Vm => "vm",
        }
    }
}

/// Access level granted by a `path` or `login.grants` primitive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PathAccess {
    /// Read-only access.
    Read,
    /// Read and write access.
    Readwrite,
}

/// Extra filesystem grant attached to a [`Primitive::Login`] for its credential caches (§16.1, §19.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct LoginGrant {
    /// Absolute or `~`-prefixed glob pattern.
    pub glob: String,
    /// Read or read-write access.
    pub access: PathAccess,
}

const fn default_true() -> bool {
    true
}

/// Default built-in presets enabled on new environments (§17.2 B1, §19.1).
#[must_use]
pub fn default_presets() -> Vec<String> {
    vec!["toolchain-caches".to_owned()]
}

/// One composable access primitive inside an [`Environment`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Primitive {
    /// Plain environment variable (`key=value`; may reference `{{env_file:<filename>}}`).
    Var {
        /// Environment variable name.
        key: String,
        /// Plain string value.
        value: String,
    },
    /// Secret-backed environment variable (stores only a `{{secret:...}}` placeholder).
    Secret {
        /// Environment variable name.
        key: String,
        /// Secret placeholder (`{{secret:NAME|aws/...|bw/...}}`).
        #[serde(rename = "ref")]
        secret_ref: String,
    },
    /// Generated config file materialized under `<runtime>/env/<session>/<filename>` (mode 0600).
    File {
        /// Basename under `<runtime>/env/<session>/` (no path separators).
        filename: String,
        /// File contents (may contain `{{secret:...}}` placeholders).
        content: String,
        /// Optional environment variable pointing to the materialized file path.
        #[serde(default)]
        env: Option<String>,
        /// Optional Unix file mode (default `0o600`).
        #[serde(default)]
        mode: Option<u32>,
    },
    /// Filesystem glob grant enforced in `guard: sandboxed`.
    Path {
        /// Absolute or `~`-prefixed glob (`*` = one segment, `**` = zero or more segments).
        glob: String,
        /// Read or read-write access.
        access: PathAccess,
    },
    /// Network host/wildcard/CIDR allow or `!` deny rule enforced by the session proxy.
    Host {
        /// `[!]<wildcard|host[:port]|cidr[:port]>`.
        rule: String,
    },
    /// MCP server unhidden and optionally launched with per-env environment overrides.
    Mcp {
        /// MCP server name.
        server: String,
        /// Optional env overrides (may contain `{{secret:...}}` and `{{env_file:...}}`).
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    /// Interactive or browser/device-code sign-in flow (232 §16, §17.3, §19.1).
    Login {
        /// Unique slug within the environment (`^[a-z0-9][a-z0-9-]{0,47}$`).
        name: String,
        /// Shell command run on human press outside the sandbox (never executed by an agent).
        command: String,
        /// Optional health-check command (`exit 0` = signed in; 15 s timeout).
        #[serde(default)]
        check: Option<String>,
        /// Prefer device-code mode (e.g. AWS `--use-device-code`) and display URL + code on the card.
        #[serde(default)]
        device_code: bool,
        /// Run in a visible PTY so the user can answer interactive prompts (MFA, passphrases). Defaults to `true`.
        #[serde(default = "default_true")]
        interactive: bool,
        /// Extra filesystem grants needed by guarded sandboxes for this login's credential caches.
        #[serde(default)]
        grants: Vec<LoginGrant>,
    },
    /// Unix domain socket connect grant (e.g. `$SSH_AUTH_SOCK`, `/var/run/docker.sock`) (§17.2 B3/B5, §19.1).
    Socket {
        /// Socket path or env-var reference (e.g. `$SSH_AUTH_SOCK`).
        path: String,
    },
    /// OS keychain / secret-service access grant (macOS securityd / Linux secret-service; high risk) (§17.2 B2, §19.1).
    Keychain {},
}

/// Governance policy attached to an [`Environment`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EnvPolicy {
    /// Approval / read-only enforcement level.
    #[serde(default)]
    pub rules: PolicyRules,
    /// Containment fence dial (`open` | `standard` | `strict`; default `open`, §20.2, §23.1).
    #[serde(default)]
    pub fence: Fence,
    /// Derived internal containment mode (`off` | `sandboxed`; kept for back-compat, ignored for enforcement).
    #[serde(default)]
    pub guard: GuardMode,
    /// Optional humantime duration (e.g. `"30m"`, `"2h"`) after which the env turns itself off.
    #[serde(default)]
    pub auto_off: Option<String>,
    /// Whether child subagents automatically inherit this environment.
    #[serde(default)]
    pub inherit_to_subagents: bool,
    /// Built-in sandbox presets (default for new envs: `["toolchain-caches"]`; known: `"toolchain-caches"`).
    #[serde(default = "default_presets")]
    pub presets: Vec<String>,
    /// Loopback TCP ports guarded processes are allowed to bind (§17.2 B5, §19.1).
    #[serde(default)]
    pub allow_listen: Vec<u16>,
    /// Optional upstream HTTP proxy (`http://host:port`) the session proxy chains to (§17.2 B7, §19.1).
    #[serde(default)]
    pub upstream_proxy: Option<String>,
    /// Whether host automation tools (`computer_*`, `applescript`, etc.) are allowed while guarded (§17.1 H4, §19.1).
    #[serde(default)]
    pub allow_host_automation: bool,
    /// Whether `env_search_access` may surface items outside this session (default `true`, §24.1).
    #[serde(default = "default_true")]
    pub discoverable: bool,
}

impl Default for EnvPolicy {
    fn default() -> Self {
        Self {
            rules: PolicyRules::default(),
            fence: Fence::default(),
            guard: GuardMode::default(),
            auto_off: None,
            inherit_to_subagents: false,
            presets: default_presets(),
            allow_listen: Vec::new(),
            upstream_proxy: None,
            allow_host_automation: false,
            discoverable: true,
        }
    }
}

impl EnvPolicy {
    /// Parse `auto_off` into a [`Duration`] if present.
    pub fn auto_off_duration(&self) -> Result<Option<Duration>, String> {
        let Some(raw) = self.auto_off.as_deref() else {
            return Ok(None);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let d = humantime::parse_duration(trimmed)
            .map_err(|e| format!("invalid policy.auto_off `{raw}`: {e}"))?;
        if d.is_zero() {
            return Err("policy.auto_off must be greater than zero".to_owned());
        }
        Ok(Some(d))
    }
}

/// Kind of check item recorded by `env_test`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    /// Shell probe command run against the materialized environment.
    Command,
    /// Path expected to be denied by `explain()` / sandbox rules.
    DenyPath,
    /// Host expected to be denied by `explain()` / guard proxy rules.
    DenyHost,
}

/// One verification item inside a [`CheckReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct CheckItem {
    /// What kind of probe this row represents.
    pub kind: CheckKind,
    /// Command string, path, or host target tested.
    pub target: String,
    /// Whether the probe satisfied its expectation.
    pub ok: bool,
    /// Human-readable summary of the result.
    pub detail: String,
}

/// Last `env_test` verification report attached to an environment YAML file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct CheckReport {
    /// RFC3339 UTC timestamp when checks ran.
    pub ran_at: String,
    /// True when every item passed (or no items failed).
    pub passed: bool,
    /// Ordered list of check results.
    pub items: Vec<CheckItem>,
}

/// Full environment definition persisted at `<data_dir>/environments/<name>.yaml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Environment {
    /// Stable slug matching `^[a-z0-9][a-z0-9-]{0,47}$` and filename stem.
    pub name: String,
    /// Human-readable title (1..=80 chars).
    pub title: String,
    /// Parent environment slug (default `"machine"`, §20.1, §23.1).
    #[serde(default = "default_parent")]
    pub parent: String,
    /// Display color.
    #[serde(default)]
    pub color: EnvColor,
    /// Approval state (`draft` | `approved` | `archived`).
    #[serde(default)]
    pub status: EnvStatus,
    /// Creator attribution (`"human"` or `"agent:<session_id>"`).
    #[serde(default)]
    pub created_by: String,
    /// Ordered access primitives (0..=256).
    #[serde(default)]
    pub primitives: Vec<Primitive>,
    /// Policy settings.
    #[serde(default)]
    pub policy: EnvPolicy,
    /// Optional last `env_test` report.
    #[serde(default)]
    pub checks: Option<CheckReport>,
    /// Monotonically increasing edit revision (§17.4 L1, §19.1).
    #[serde(default)]
    pub revision: u64,
    /// Revision last approved by a human, if any (§17.4 L1, §19.1).
    #[serde(default)]
    pub approved_revision: Option<u64>,
    /// Effective derived guard mode on this machine (`off` | `sandboxed`), computed on read (never stored in YAML).
    #[serde(default)]
    pub guard: GuardMode,
    /// Computed credential/data locations hidden from chats using this environment (`~/…` display form, `"theuth data"` for the data dir).
    #[serde(default)]
    pub hidden_paths: Vec<String>,
}

impl Environment {
    /// Synthesize the implicit top-level `machine` environment (§20.1, §23.1).
    #[must_use]
    pub fn synthesized_machine() -> Self {
        Self {
            name: MACHINE_ENV_NAME.to_owned(),
            title: "Machine".to_owned(),
            parent: String::new(),
            color: EnvColor::Neutral,
            status: EnvStatus::Approved,
            created_by: "system".to_owned(),
            primitives: Vec::new(),
            policy: EnvPolicy {
                rules: PolicyRules::Normal,
                fence: Fence::Open,
                guard: GuardMode::Off,
                auto_off: None,
                inherit_to_subagents: false,
                presets: Vec::new(),
                allow_listen: Vec::new(),
                upstream_proxy: None,
                allow_host_automation: true,
                discoverable: true,
            },
            checks: None,
            revision: 0,
            approved_revision: Some(0),
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        }
    }

    /// Derived internal guard mode (§20.2, §23.1): `machine` -> `Off`; any non-machine
    /// environment (which drops credentials or has `fence >= Standard`) -> `Sandboxed`.
    #[must_use]
    pub fn effective_guard(&self) -> GuardMode {
        if self.name == MACHINE_ENV_NAME {
            GuardMode::Off
        } else {
            GuardMode::Sandboxed
        }
    }

    /// Derived internal guard mode given whether credential deny paths are non-empty (§20.2, §23.1).
    #[must_use]
    pub fn effective_guard_with_denies(&self, has_deny_paths: bool) -> GuardMode {
        if self.name == MACHINE_ENV_NAME {
            GuardMode::Off
        } else if self.policy.fence >= Fence::Standard || has_deny_paths {
            GuardMode::Sandboxed
        } else {
            GuardMode::Off
        }
    }

    /// Effective normalized parent name (`"machine"` when empty on non-machine envs).
    #[must_use]
    pub fn effective_parent(&self) -> &str {
        if self.name == MACHINE_ENV_NAME {
            ""
        } else {
            let p = self.parent.trim();
            if p.is_empty() { MACHINE_ENV_NAME } else { p }
        }
    }

    /// Build an [`EnvironmentSummary`] with the given list of active sessions.
    #[must_use]
    pub fn summary(&self, active_sessions: Vec<SessionId>) -> EnvironmentSummary {
        self.summary_with_login(active_sessions, false)
    }

    /// Build an [`EnvironmentSummary`] with explicit `needs_login` health state.
    #[must_use]
    pub fn summary_with_login(
        &self,
        active_sessions: Vec<SessionId>,
        needs_login: bool,
    ) -> EnvironmentSummary {
        self.summary_with_confinement(
            active_sessions,
            needs_login,
            self.effective_guard(),
            Vec::new(),
        )
    }

    /// Build an [`EnvironmentSummary`] with explicit `needs_login`, derived `guard`, and `hidden_paths`.
    #[must_use]
    pub fn summary_with_confinement(
        &self,
        active_sessions: Vec<SessionId>,
        needs_login: bool,
        guard: GuardMode,
        hidden_paths: Vec<String>,
    ) -> EnvironmentSummary {
        let archived = self.status == EnvStatus::Archived;
        let paused = archived && !active_sessions.is_empty();
        EnvironmentSummary {
            name: self.name.clone(),
            title: self.title.clone(),
            parent: self.effective_parent().to_owned(),
            color: self.color,
            status: self.status,
            rules: self.policy.rules,
            fence: self.policy.fence,
            guard,
            hidden_paths,
            auto_off: self.policy.auto_off.clone(),
            primitive_counts: PrimitiveCounts::from_primitives(&self.primitives),
            checks_passed: self.checks.as_ref().map(|c| c.passed),
            active_sessions,
            needs_login,
            archived,
            paused,
        }
    }

    /// Build an [`ActiveEnvSummary`] for this environment with an optional expiry timestamp.
    #[must_use]
    pub fn active_summary(&self, expires_at_ms: Option<i64>) -> ActiveEnvSummary {
        self.active_summary_with_login(expires_at_ms, false, None)
    }

    /// Build an [`ActiveEnvSummary`] with explicit login health and credential expiry timestamps.
    #[must_use]
    pub fn active_summary_with_login(
        &self,
        expires_at_ms: Option<i64>,
        needs_login: bool,
        login_expires_at_ms: Option<i64>,
    ) -> ActiveEnvSummary {
        self.active_summary_full(expires_at_ms, needs_login, login_expires_at_ms, false)
    }

    /// Build an [`ActiveEnvSummary`] with full §23.1 metadata including `paused`.
    #[must_use]
    pub fn active_summary_full(
        &self,
        expires_at_ms: Option<i64>,
        needs_login: bool,
        login_expires_at_ms: Option<i64>,
        paused: bool,
    ) -> ActiveEnvSummary {
        let archived = self.status == EnvStatus::Archived;
        ActiveEnvSummary {
            name: self.name.clone(),
            title: self.title.clone(),
            parent: self.effective_parent().to_owned(),
            color: self.color,
            rules: self.policy.rules,
            fence: self.policy.fence,
            guard: self.effective_guard(),
            expires_at_ms,
            needs_login,
            login_expires_at_ms,
            archived,
            paused: paused || archived,
        }
    }
}

/// Target passed to [`crate::explain`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExplainTarget {
    /// Network target (`host`, `host:port`, IP, or `[ipv6]:port`).
    Host {
        /// Target host or host:port.
        target: String,
    },
    /// Filesystem target (absolute or `~`-prefixed path).
    Path {
        /// Target filesystem path.
        target: String,
        /// Whether write access is being queried (false = read).
        #[serde(default)]
        write: bool,
    },
}

/// Outcome returned by [`crate::explain`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum AccessDecision {
    /// Access permitted.
    Allow,
    /// Access denied.
    Deny,
}

/// Deterministic decision and explanation returned by [`crate::explain`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ExplainResult {
    /// Allow or deny.
    pub decision: AccessDecision,
    /// Matching rule string when a specific primitive decided the outcome.
    pub rule: Option<String>,
    /// Human-readable reason explaining the decision.
    pub reason: String,
}

/// Summary of one environment currently active on a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ActiveEnvSummary {
    /// Environment slug.
    pub name: String,
    /// Environment title.
    pub title: String,
    /// Parent environment slug (§20.1, §23.1).
    #[serde(default = "default_parent")]
    pub parent: String,
    /// Badge color.
    pub color: EnvColor,
    /// Policy rules for this environment.
    pub rules: PolicyRules,
    /// Containment fence dial (§20.2, §23.1).
    #[serde(default)]
    pub fence: Fence,
    /// Derived guard mode for this environment.
    pub guard: GuardMode,
    /// Unix epoch milliseconds when `auto_off` will deactivate this environment, if any.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub expires_at_ms: Option<i64>,
    /// True when any `login` primitive in this environment needs sign-in (§16.3, §19.1).
    #[serde(default)]
    pub needs_login: bool,
    /// Earliest known credential expiry across this environment's logins (Unix epoch ms), if derivable (§17.3 A3, §19.1).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub login_expires_at_ms: Option<i64>,
    /// True when this environment definition is archived (§21.3, §23.1).
    #[serde(default)]
    pub archived: bool,
    /// True when the session is paused because this active environment was archived/deleted (§21.3, §23.1).
    #[serde(default)]
    pub paused: bool,
}

/// Per-kind primitive counts shown in summaries and UI cards.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PrimitiveCounts {
    /// Count of `var` primitives.
    pub var: u32,
    /// Count of `secret` primitives.
    pub secret: u32,
    /// Count of `file` primitives.
    pub file: u32,
    /// Count of `path` primitives.
    pub path: u32,
    /// Count of `host` primitives.
    pub host: u32,
    /// Count of `mcp` primitives.
    pub mcp: u32,
    /// Count of `login` primitives (§16.1, §19.1).
    #[serde(default)]
    pub login: u32,
    /// Count of `socket` primitives (§19.1).
    #[serde(default)]
    pub socket: u32,
    /// Count of `keychain` primitives (§19.1).
    #[serde(default)]
    pub keychain: u32,
}

impl PrimitiveCounts {
    /// Count each primitive kind in `primitives`.
    #[must_use]
    pub fn from_primitives(primitives: &[Primitive]) -> Self {
        let mut counts = Self::default();
        for p in primitives {
            match p {
                Primitive::Var { .. } => counts.var += 1,
                Primitive::Secret { .. } => counts.secret += 1,
                Primitive::File { .. } => counts.file += 1,
                Primitive::Path { .. } => counts.path += 1,
                Primitive::Host { .. } => counts.host += 1,
                Primitive::Mcp { .. } => counts.mcp += 1,
                Primitive::Login { .. } => counts.login += 1,
                Primitive::Socket { .. } => counts.socket += 1,
                Primitive::Keychain {} => counts.keychain += 1,
            }
        }
        counts
    }
}

/// Compact summary returned by `list_environments` and `env_draft`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EnvironmentSummary {
    /// Environment slug.
    pub name: String,
    /// Human-readable title.
    pub title: String,
    /// Parent environment slug (§20.1, §23.1).
    #[serde(default = "default_parent")]
    pub parent: String,
    /// Badge color.
    pub color: EnvColor,
    /// Approval status (`draft` | `approved` | `archived`).
    pub status: EnvStatus,
    /// Policy rules.
    pub rules: PolicyRules,
    /// Containment fence dial (§20.2, §23.1).
    #[serde(default)]
    pub fence: Fence,
    /// Derived guard mode.
    pub guard: GuardMode,
    /// Computed credential/data locations hidden from chats using this environment (`~/…` display form, `"theuth data"` for the data dir).
    #[serde(default)]
    pub hidden_paths: Vec<String>,
    /// Optional auto-off humantime duration string.
    pub auto_off: Option<String>,
    /// Counts per primitive kind.
    pub primitive_counts: PrimitiveCounts,
    /// Outcome of last `env_test`, or `None` if never tested.
    pub checks_passed: Option<bool>,
    /// Sessions currently carrying this environment.
    pub active_sessions: Vec<SessionId>,
    /// True when any `login` primitive in this environment needs sign-in (§16.3, §19.1).
    #[serde(default)]
    pub needs_login: bool,
    /// True when this environment is archived (§21.3, §23.1).
    #[serde(default)]
    pub archived: bool,
    /// True when live sessions carrying this environment are paused (§21.3, §23.1).
    #[serde(default)]
    pub paused: bool,
}

/// Active and inherited environment state for a single session (§13.2, §17.4 L5, §22, §23.2).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SessionEnvironmentsState {
    /// Currently active environments on the session.
    pub active: Vec<ActiveEnvSummary>,
    /// Environment names inherited from a parent session.
    pub inherited: Vec<String>,
    /// Environments queued to turn off after running jobs finish (§17.4 L5, §23.2).
    #[serde(default)]
    pub pending_off: Vec<String>,
    /// Running env-bound jobs/PTYs per active environment (§17.4 L5, §23.2).
    #[serde(default)]
    pub running_jobs: BTreeMap<String, u32>,
    /// Project/workspace `available` environments offered as one-tap chips (§22, §23.2).
    #[serde(default)]
    pub available: Vec<String>,
}

/// One discovered credential or server item in a [`MachineInventory`] (metadata only, §20.1, §23.1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct InventoryItem {
    /// Kind (`aws_profile|kube_context|ssh_key|gcloud_config|azure|docker_auth|git_host|env_secret|mcp_server|other`).
    pub kind: String,
    /// Item display/profile/context/server name (never a secret value).
    pub name: String,
    /// Non-secret metadata summary (region, cluster URL, account ID, etc.).
    #[serde(default)]
    pub detail: String,
    /// Filesystem paths associated with this credential item (used to derive `deny_paths`, §20.2).
    #[serde(default)]
    pub paths: Vec<String>,
}

/// Discovered workstation inventory stored at `environments/machine.<engine>.inventory.yaml`
/// (metadata only, never secret values, §20.1, §23.1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MachineInventory {
    /// Engine identifier (mesh device id or local machine name).
    #[serde(default)]
    pub engine: String,
    /// Unix epoch milliseconds when this inventory scan was saved.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub scanned_at_ms: i64,
    /// Discovered metadata-only credential/server items.
    #[serde(default)]
    pub items: Vec<InventoryItem>,
}

/// Response of `add_env_allow_pattern` (§23.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AddAllowPatternResult {
    /// Stable allow-pattern identifier.
    pub id: String,
    /// Unix epoch milliseconds when the pattern expires.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub expires_at_ms: i64,
}

/// Response of `revoke_env_allow_pattern` (§23.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct RevokeAllowPatternResult {
    /// `true` if the allow pattern existed and was revoked.
    pub revoked: bool,
}

/// Output of [`crate::materialize`] (in-memory only; never serialized to disk).
#[derive(Clone, Debug)]
pub struct MaterializedEnv {
    /// Per-session directory `<runtime>/env/<session>/` holding generated files.
    pub config_dir: PathBuf,
    /// Merged `var` + expanded `secret` + `file` env vars.
    pub env: BTreeMap<String, String>,
    /// Files written under `config_dir` (mode `0600` by default).
    pub files: Vec<PathBuf>,
    /// MCP server name -> expanded env overrides.
    pub mcp_servers: BTreeMap<String, BTreeMap<String, String>>,
    /// Secret placeholders expanded and registered with the vault scrubber.
    pub secret_refs: Vec<String>,
}

/// Response of `delete_environment` (§13.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct DeleteEnvironmentResult {
    /// Always `true` when the environment file was removed.
    pub deleted: bool,
    /// Sessions from which the deleted environment was detached.
    pub detached_sessions: Vec<SessionId>,
}

/// Kind of mutation reported in [`EnvironmentsEvent::EnvironmentsChanged`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentChangeKind {
    /// Environment created or updated (`env_put` / `put_environment`).
    Put,
    /// Environment approved by a human (`approve_environment`).
    Approved,
    /// Environment archived (`archive_environment`, §21.3).
    Archived,
    /// Environment unarchived (`unarchive_environment`, §21.3).
    Unarchived,
    /// Environment deleted (`delete_environment`).
    Deleted,
    /// Environment tested and checks updated (`env_test` / `test_environment`).
    Tested,
}

/// Health/run state of one `login` primitive (§16.2, §16.3).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LoginStatus {
    /// Health check passed (exit 0).
    Ok,
    /// Health check failed or credentials expired; sign-in required.
    Expired,
    /// Not yet checked or no health-check command configured.
    #[default]
    Unknown,
    /// Interactive or device-code sign-in is currently running.
    Running,
}

impl LoginStatus {
    /// Wire/contract string representation (`ok` | `expired` | `unknown` | `running`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Expired => "expired",
            Self::Unknown => "unknown",
            Self::Running => "running",
        }
    }
}

/// Device-code verification URL and user code parsed from SSO/CLI output (§16.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct DeviceCodeInfo {
    /// Browser verification URL (e.g. `https://device.sso.us-east-1.amazonaws.com/`).
    pub url: String,
    /// User verification code (e.g. `ABCD-EFGH`).
    pub code: String,
}

/// Health status of a single `login` primitive (§16.2, §16.3, §17.3 A3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct LoginState {
    /// Login primitive name within the environment.
    pub name: String,
    /// Current state (`ok` | `expired` | `unknown` | `running`).
    pub state: LoginStatus,
    /// Unix epoch milliseconds when `check` last ran, or `None`.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub checked_at_ms: Option<i64>,
    /// Short scrubbed human-readable summary of the check output.
    pub detail: String,
    /// Optional credential expiry timestamp (Unix epoch ms) when derivable (§17.3 A3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub expires_at_ms: Option<i64>,
}

/// Response of `check_environment_logins` RPC (§16.3).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct CheckEnvironmentLoginsResult {
    /// Per-login health states in declaration order.
    pub logins: Vec<LoginState>,
}

/// Outcome of `run_login` / `run_environment_login` RPC (§16.3, §19.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct LoginOutcome {
    /// Post-run login state (`ok` | `expired` | `unknown`).
    pub state: LoginStatus,
    /// Scrubbed tail of command output.
    pub output_tail: String,
    /// Parsed device-code verification URL + code, if device-code flow was used.
    pub device: Option<DeviceCodeInfo>,
    /// Optional credential expiry timestamp (Unix epoch ms) when derivable after check rerun (§17.3 A3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub expires_at_ms: Option<i64>,
    /// Optional owner terminal id if run interactively in a visible PTY (§17.3 A2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<String>,
}

/// Receipt returned by the `env_login` agent tool (§16.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EnvLoginReceipt {
    /// Always `true` when the sign-in card was posted to chat.
    pub requested: bool,
    /// Stable identifier for the posted sign-in card.
    pub card_id: String,
    /// Target environment slug.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub env: String,
    /// Target login primitive name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub login: String,
    /// Optional agent-provided reason for requesting sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Maximum permitted length of a `login.command` or `login.check` string.
pub const MAX_LOGIN_COMMAND_LEN: usize = 4096;

/// Validate a `login` primitive slug (`^[a-z0-9][a-z0-9-]{0,47}$`, §16.1).
pub fn validate_login_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 48 {
        return Err(format!(
            "login name `{name}` must be 1..=48 characters matching ^[a-z0-9][a-z0-9-]{{0,47}}$"
        ));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(format!(
            "login name `{name}` must start with a lowercase letter or digit"
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    {
        return Err(format!(
            "login name `{name}` may only contain lowercase letters, digits, and `-`"
        ));
    }
    Ok(())
}

/// Validate a `login.command` or `login.check` shell command string.
pub fn validate_login_command(field: &str, command: &str) -> Result<(), String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} cannot be empty"));
    }
    if command.len() > MAX_LOGIN_COMMAND_LEN {
        return Err(format!(
            "{field} exceeds maximum length of {MAX_LOGIN_COMMAND_LEN} bytes"
        ));
    }
    if command.contains('\0') {
        return Err(format!("{field} cannot contain NUL bytes"));
    }
    Ok(())
}

/// Validate all `login` and `socket` primitives declared on `env` (names, uniqueness, commands, grants).
pub fn validate_environment_logins(env: &Environment) -> Result<(), String> {
    let mut seen_logins = std::collections::BTreeSet::new();
    for (idx, prim) in env.primitives.iter().enumerate() {
        match prim {
            Primitive::Login {
                name,
                command,
                check,
                grants,
                ..
            } => {
                validate_login_name(name).map_err(|e| format!("primitive[{idx}] {e}"))?;
                if !seen_logins.insert(name.as_str()) {
                    return Err(format!(
                        "primitive[{idx}] duplicate login name `{name}` in environment `{}`",
                        env.name
                    ));
                }
                validate_login_command("login command", command)
                    .map_err(|e| format!("primitive[{idx}] login `{name}`: {e}"))?;
                if let Some(check_cmd) = check.as_deref() {
                    validate_login_command("login check", check_cmd)
                        .map_err(|e| format!("primitive[{idx}] login `{name}`: {e}"))?;
                }
                for (gidx, grant) in grants.iter().enumerate() {
                    let g = grant.glob.trim();
                    if g.is_empty() || (!g.starts_with('/') && !g.starts_with('~')) {
                        return Err(format!(
                            "primitive[{idx}] login `{name}` grant[{gidx}] `{}` must be absolute or `~`-prefixed",
                            grant.glob
                        ));
                    }
                }
            }
            Primitive::Socket { path } => {
                let p = path.trim();
                if p.is_empty()
                    || (!p.starts_with('/') && !p.starts_with('~') && !p.starts_with('$'))
                {
                    return Err(format!(
                        "primitive[{idx}] socket path `{path}` must start with `/`, `~`, or `$`"
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Wire events published on topic `"environments.changed"` (§9, §16.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type")]
pub enum EnvironmentsEvent {
    /// An environment definition changed on disk.
    #[serde(rename = "EnvironmentsChanged")]
    EnvironmentsChanged {
        /// Environment name.
        name: String,
        /// Mutation kind (`put` | `approved` | `deleted` | `tested`).
        kind: EnvironmentChangeKind,
    },
    /// A session's active environment list changed.
    #[serde(rename = "SessionEnvironmentsChanged")]
    SessionEnvironmentsChanged {
        /// Affected session.
        session: SessionId,
        /// Current active environment summaries (with `expires_at_ms` where set).
        active: Vec<ActiveEnvSummary>,
    },
    /// Login health state updated for an environment (§16.2).
    #[serde(rename = "LoginState")]
    LoginState {
        /// Environment name.
        name: String,
        /// Latest per-login states.
        logins: Vec<LoginState>,
        /// True if any login in this environment currently needs sign-in.
        needs_login: bool,
        /// Earliest known credential expiry across logins (Unix epoch ms), if derivable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(type = "number | null"))]
        login_expires_at_ms: Option<i64>,
    },
    /// A new access request was filed by an agent (§24.2).
    #[serde(rename = "AccessRequested")]
    AccessRequested {
        /// The pending access request.
        request: AccessRequest,
    },
    /// A human granted an access request (either added to env chain or for this session only, §24.3).
    #[serde(rename = "AccessGranted")]
    AccessGranted {
        /// Resolved request id.
        request_id: String,
        /// Originating session.
        session: SessionId,
        /// Target environment slug.
        env: String,
        /// Resolution scope (`env` when added to env chain, `session` for ephemeral session grant).
        scope: AccessRequestScope,
        /// Parent-first environments widened and approved (empty for session-only grants).
        widens: Vec<String>,
        /// Items granted.
        items: Vec<AccessRequestItem>,
    },
    /// A human denied an access request (§24.3).
    #[serde(rename = "AccessDenied")]
    AccessDenied {
        /// Denied request id.
        request_id: String,
        /// Originating session.
        session: SessionId,
        /// Target environment slug.
        env: String,
        /// Optional human explanation note returned to the agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        /// Items denied.
        items: Vec<AccessRequestItem>,
    },
}

/// One metadata-only entry returned by `env_search_access` (never contains secret values, §24.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AccessSearchResult {
    /// Item kind (`vault_secret | external_secret | aws_profile | kube_context | ssh_key | gcloud_config | azure | docker_auth | git_host | env_secret | mcp_server | host | path | environment`).
    pub kind: String,
    /// Item identifier / name / rule (never a secret value).
    pub name: String,
    /// Metadata-only description (vault note, region, location, server summary, env title/counts).
    #[serde(default)]
    pub detail: String,
    /// Origin source (`vault`, `aws/<conn>`, `bw/<conn>`, `inventory`, `mcp`, `environment`).
    pub source: String,
    /// Environments / ancestors that already contain this item (`machine`, parent envs, etc.).
    #[serde(rename = "where", default)]
    pub where_in: Vec<String>,
    /// True when this item is already accessible in the calling session.
    pub in_session: bool,
}

/// Caller-supplied item reference passed to `env_request_access` (§24.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AccessRequestItemInput {
    /// Kind (matching `env_search_access` kinds).
    pub kind: String,
    /// Item name / identifier / rule.
    pub name: String,
}

/// Concrete item recorded on an [`AccessRequest`] (§24.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AccessRequestItem {
    /// Item kind.
    pub kind: String,
    /// Item name / identifier / rule.
    pub name: String,
    /// Non-secret metadata summary.
    #[serde(default)]
    pub detail: String,
}

/// Requested or granted scope of an access request (§24.2, §24.3).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum AccessRequestScope {
    /// Permanently add primitives to the environment (and any parent levels in `widens`).
    #[default]
    Env,
    /// Ephemeral grant merged into this session's overlay until session end or toggle-off.
    Session,
}

impl AccessRequestScope {
    /// Wire string representation (`env` | `session`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::Session => "session",
        }
    }
}

/// Lifecycle status of an [`AccessRequest`] (§24.3).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum AccessRequestStatus {
    /// Awaiting a human press.
    #[default]
    Pending,
    /// Added to the environment (and any widened parent levels) and approved.
    Added,
    /// Granted ephemerally for the requesting session only.
    Session,
    /// Denied by the human owner.
    Denied,
}

impl AccessRequestStatus {
    /// Wire string representation (`pending` | `added` | `session` | `denied`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Added => "added",
            Self::Session => "session",
            Self::Denied => "denied",
        }
    }
}

/// Human decision passed to `resolve_access_request` (§24.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum AccessRequestDecision {
    /// Add primitives to every environment in `widens` (parent first) and approve.
    Add,
    /// Merge ephemeral primitives into the requesting session's overlay only.
    Session,
    /// Deny the request and surface optional note to the agent.
    Deny,
}

/// Replicated access request record (§24.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AccessRequest {
    /// Stable request identifier (`ar-<uuid>`).
    pub id: String,
    /// Requesting chat session.
    pub session: SessionId,
    /// Target environment slug.
    pub env: String,
    /// Requested metadata items.
    pub items: Vec<AccessRequestItem>,
    /// Concrete primitives adding these items will merge into the environment/session.
    pub adds: Vec<Primitive>,
    /// Parent-first list of environment slugs that must widen when approved with `decision: add`.
    #[serde(default)]
    pub widens: Vec<String>,
    /// One-line agent explanation shown on the card and in the attention inbox.
    pub reason: String,
    /// Preferred scope requested by the agent (`env` | `session`).
    #[serde(default)]
    pub scope: AccessRequestScope,
    /// Current lifecycle state (`pending` | `added` | `session` | `denied`).
    pub status: AccessRequestStatus,
    /// Unix epoch milliseconds when the request was created.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub created_ms: i64,
    /// Unix epoch milliseconds when a human resolved the request, if resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub resolved_ms: Option<i64>,
    /// Optional human note (especially on `denied`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Receipt returned by `env_request_access` (§24.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EnvRequestAccessReceipt {
    /// Stable request identifier.
    pub request_id: String,
    /// Current status (`pending` for new/deduped pending requests, or `denied` when matching a prior denial).
    pub status: AccessRequestStatus,
    /// Target environment slug.
    pub env: String,
    /// Requested items with metadata details.
    pub items: Vec<AccessRequestItem>,
    /// Concrete primitives computed for this request.
    pub adds: Vec<Primitive>,
    /// Parent-first environments that will widen if approved with `add`.
    pub widens: Vec<String>,
    /// Reason supplied by the agent.
    pub reason: String,
    /// Requested scope.
    pub scope: AccessRequestScope,
    /// Optional human note when previously denied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// True when an existing identical pending request was reused.
    #[serde(default)]
    pub deduped: bool,
}

impl wire::WireEvent for EnvironmentsEvent {
    const TOPIC: &'static str = "environments.changed";
    const VERSION: u32 = 1;
    /// 216 §7.3, reviewed: `key` names an env-var or vault/external secret identifier (never a
    /// secret value) and `device_code` is the boolean `--use-device-code` login flag.
    const REVIEWED_PUBLIC: &'static [&'static str] = &[
        "AccessRequested.request.adds.device_code",
        "AccessRequested.request.adds.key",
    ];

    fn policy(json: &serde_json::Value) -> wire::EventPolicy {
        let mut p = wire::EventPolicy::legacy_fields(json);
        match json.get("type").and_then(serde_json::Value::as_str) {
            Some("EnvironmentsChanged" | "LoginState") => {
                p.always_wanted = true;
            }
            Some("AccessRequested") if p.session.is_none() => {
                p.session = json
                    .get("request")
                    .and_then(|r| r.get("session"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
            }
            _ => {}
        }
        p
    }
}

/// One row returned by the `env_list` agent tool (§13.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EnvListItem {
    /// Standard environment summary fields.
    #[serde(flatten)]
    pub summary: EnvironmentSummary,
    /// Whether this environment is currently active on the calling session.
    pub active_here: bool,
    /// Recent access requests for this environment on the calling session (surfaces denials + notes, §24.3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_access_requests: Vec<AccessRequest>,
}

/// Deliverable card receipt returned by the `env_draft` tool (§13.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EnvDraftReceipt {
    /// Names of the draft environments shown on the card.
    pub names: Vec<String>,
    /// Summaries of the referenced environments.
    pub drafts: Vec<EnvironmentSummary>,
    /// Optional agent-provided summary text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Result returned by the `env_request` tool (§13.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EnvRequestReceipt {
    /// Approved environments successfully activated on the calling session.
    pub activated: Vec<String>,
    /// Environments that were denied or could not be activated.
    pub denied: Vec<String>,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Complete §3 YAML example from `docs/design/232-environments.md`.
    pub(crate) const DOC_SECTION_3_YAML: &str = r#"
name: acme-prod
title: Acme Production
color: orange
status: approved
created_by: agent:session-0196b4e2
primitives:
  - kind: var
    key: AWS_SDK_LOAD_CONFIG
    value: "1"
  - kind: var
    key: ACME_ENV
    value: prod
  - kind: secret
    key: AWS_SHARED_CREDENTIALS_TOKEN_LEGACY
    ref: "{{secret:aws/corp/acme-legacy-token}}"
  - kind: secret
    key: DATADOG_API_KEY
    ref: "{{secret:bw/ops/dd-prod-uuid#api_key}}"
  - kind: file
    filename: aws-config
    env: AWS_CONFIG_FILE
    content: |
      [profile acme-core]
      sso_start_url = https://acme.awsapps.com/start
      sso_region = us-east-1
      sso_account_id = 111111111111
      sso_role_name = ReadOnlyOps
      region = us-east-1
      [profile acme-payments]
      sso_start_url = https://acme.awsapps.com/start
      sso_region = us-east-1
      sso_account_id = 222222222222
      sso_role_name = ReadOnlyOps
      region = us-east-1
      [profile acme-data]
      sso_start_url = https://acme.awsapps.com/start
      sso_region = us-east-1
      sso_account_id = 333333333333
      sso_role_name = ReadOnlyOps
      region = us-west-2
      [profile acme-edge]
      sso_start_url = https://acme.awsapps.com/start
      sso_region = us-east-1
      sso_account_id = 444444444444
      sso_role_name = ReadOnlyOps
      region = eu-west-1
  - kind: file
    filename: kubeconfig
    env: KUBECONFIG
    content: |
      apiVersion: v1
      kind: Config
      current-context: eks-core-us-east-1
      clusters:
        - { name: eks-core-us-east-1,     cluster: { server: https://core.eks.acme.internal } }
        - { name: eks-payments-us-east-1, cluster: { server: https://pay.eks.acme.internal } }
        - { name: eks-data-us-west-2,     cluster: { server: https://data.eks.acme.internal } }
        - { name: eks-edge-eu-west-1,     cluster: { server: https://edge.eks.acme.internal } }
        - { name: eks-ml-us-east-1,       cluster: { server: https://ml.eks.acme.internal } }
      contexts:
        - { name: eks-core-us-east-1,     context: { cluster: eks-core-us-east-1, user: acme-oidc } }
        - { name: eks-payments-us-east-1, context: { cluster: eks-payments-us-east-1, user: acme-oidc } }
        - { name: eks-data-us-west-2,     context: { cluster: eks-data-us-west-2, user: acme-oidc } }
        - { name: eks-edge-eu-west-1,     context: { cluster: eks-edge-eu-west-1, user: acme-oidc } }
        - { name: eks-ml-us-east-1,       context: { cluster: eks-ml-us-east-1, user: acme-oidc } }
      users:
        - name: acme-oidc
          user: { token: "{{secret:acme-eks-bearer}}" }
  - kind: path
    glob: "~/.aws/sso/cache/**"
    access: read
  - kind: path
    glob: "~/work/acme-infra/**"
    access: readwrite
  - kind: host
    rule: "*.amazonaws.com:443"
  - kind: host
    rule: "*.eks.acme.internal:443"
  - kind: host
    rule: "a.*.datadoghq.com:443"
  - kind: host
    rule: "10.40.0.0/16"
  - kind: host
    rule: "!sts.gov-east-1.amazonaws.com"
  - kind: mcp
    server: kubernetes
    env:
      KUBECONFIG: "{{env_file:kubeconfig}}"
  - kind: mcp
    server: datadog
    env:
      DD_API_KEY: "{{secret:bw/ops/dd-prod-uuid#api_key}}"
policy:
  rules: ask_all
  guard: sandboxed
  auto_off: 30m
  inherit_to_subagents: false
checks:
  ran_at: "2026-12-03T09:42:10Z"
  passed: true
  items:
    - kind: command
      target: "aws sts get-caller-identity --profile acme-core"
      ok: true
      detail: "exit 0 (account 111111111111)"
    - kind: deny_path
      target: "~/.ssh/id_ed25519"
      ok: true
      detail: "denied (default deny)"
    - kind: deny_host
      target: "169.254.169.254:80"
      ok: true
      detail: "denied (implicit private/metadata deny)"
"#;

    #[test]
    fn section_3_yaml_round_trips_losslessly() {
        let env: Environment = serde_yaml::from_str(DOC_SECTION_3_YAML).expect("parse §3 YAML");
        assert_eq!(env.name, "acme-prod");
        assert_eq!(env.title, "Acme Production");
        assert_eq!(env.color, EnvColor::Orange);
        assert_eq!(env.status, EnvStatus::Approved);
        assert_eq!(env.created_by, "agent:session-0196b4e2");
        assert_eq!(env.policy.rules, PolicyRules::AskAll);
        assert_eq!(env.policy.guard, GuardMode::Sandboxed);
        assert_eq!(env.policy.auto_off.as_deref(), Some("30m"));
        assert!(!env.policy.inherit_to_subagents);

        let counts = PrimitiveCounts::from_primitives(&env.primitives);
        assert_eq!(
            counts,
            PrimitiveCounts {
                var: 2,
                secret: 2,
                file: 2,
                path: 2,
                host: 5,
                mcp: 2,
                login: 0,
                socket: 0,
                keychain: 0,
            }
        );

        // Wave-1 YAML loads cleanly with Wave-2 serde defaults (§19.1).
        assert_eq!(env.policy.presets, vec!["toolchain-caches".to_owned()]);
        assert!(env.policy.allow_listen.is_empty());
        assert_eq!(env.policy.upstream_proxy, None);
        assert!(!env.policy.allow_host_automation);
        assert_eq!(env.revision, 0);
        assert_eq!(env.approved_revision, None);

        let checks = env.checks.as_ref().expect("checks present");
        assert!(checks.passed);
        assert_eq!(checks.items.len(), 3);
        assert_eq!(checks.items[0].kind, CheckKind::Command);
        assert_eq!(checks.items[1].kind, CheckKind::DenyPath);
        assert_eq!(checks.items[2].kind, CheckKind::DenyHost);

        // Round-trip through YAML and JSON
        let yaml = serde_yaml::to_string(&env).expect("serialize YAML");
        let reparsed_yaml: Environment = serde_yaml::from_str(&yaml).expect("reparse YAML");
        assert_eq!(env, reparsed_yaml);

        let json = serde_json::to_string(&env).expect("serialize JSON");
        let reparsed_json: Environment = serde_json::from_str(&json).expect("reparse JSON");
        assert_eq!(env, reparsed_json);
    }

    #[test]
    fn old_yaml_back_compat_and_wave2_primitives_round_trip() {
        // Minimal Wave-1 YAML without any Wave-2 fields
        let old_yaml = r#"
name: legacy-env
title: Legacy Env
policy:
  rules: ask_writes
  guard: sandboxed
"#;
        let legacy: Environment = serde_yaml::from_str(old_yaml).expect("load old YAML");
        assert_eq!(legacy.name, "legacy-env");
        assert_eq!(legacy.policy.presets, vec!["toolchain-caches".to_owned()]);
        assert!(legacy.policy.allow_listen.is_empty());
        assert_eq!(legacy.policy.upstream_proxy, None);
        assert!(!legacy.policy.allow_host_automation);
        assert_eq!(legacy.revision, 0);
        assert_eq!(legacy.approved_revision, None);

        // Explicit empty presets removes the default toolchain-caches preset
        let no_presets_yaml = r#"
name: bare-env
title: Bare Env
policy:
  presets: []
"#;
        let bare: Environment = serde_yaml::from_str(no_presets_yaml).expect("load bare YAML");
        assert!(bare.policy.presets.is_empty());

        // Wave-2 YAML with login (omitting interactive -> defaults to true), socket, keychain, revisions
        let wave2_yaml = r#"
name: corp-prod
title: Corp Prod
revision: 3
approved_revision: 2
primitives:
  - kind: login
    name: corp-sso
    command: "aws sso login --sso-session corp"
    check: "aws sts get-caller-identity --profile prod-admin"
    device_code: false
    grants:
      - glob: "~/.aws/cli/cache/**"
        access: readwrite
  - kind: socket
    path: "$SSH_AUTH_SOCK"
  - kind: keychain
policy:
  rules: ask_all
  guard: sandboxed
  allow_listen: [3000, 8080]
  upstream_proxy: "http://proxy.corp.internal:3128"
  allow_host_automation: false
"#;
        let env: Environment = serde_yaml::from_str(wave2_yaml).expect("load wave-2 YAML");
        assert_eq!(env.revision, 3);
        assert_eq!(env.approved_revision, Some(2));
        assert_eq!(env.policy.allow_listen, vec![3000, 8080]);
        assert_eq!(
            env.policy.upstream_proxy.as_deref(),
            Some("http://proxy.corp.internal:3128")
        );
        assert_eq!(env.policy.presets, vec!["toolchain-caches".to_owned()]);

        let counts = PrimitiveCounts::from_primitives(&env.primitives);
        assert_eq!(counts.login, 1);
        assert_eq!(counts.socket, 1);
        assert_eq!(counts.keychain, 1);

        match &env.primitives[0] {
            Primitive::Login {
                name,
                interactive,
                device_code,
                grants,
                ..
            } => {
                assert_eq!(name, "corp-sso");
                assert!(*interactive, "interactive must default to true");
                assert!(!*device_code);
                assert_eq!(grants.len(), 1);
            }
            other => panic!("expected Login, got {other:?}"),
        }

        assert!(validate_environment_logins(&env).is_ok());

        let reparsed: Environment =
            serde_yaml::from_str(&serde_yaml::to_string(&env).unwrap()).unwrap();
        assert_eq!(env, reparsed);
    }

    #[test]
    fn login_validation_rejects_bad_names_duplicates_and_empty_commands() {
        for bad in ["", "BadName", "-lead", "a_b", &"x".repeat(49)] {
            assert!(validate_login_name(bad).is_err(), "{bad}");
        }
        for good in ["corp-sso", "a", "0-sso-9", &"a".repeat(48)] {
            assert!(validate_login_name(good).is_ok(), "{good}");
        }
        assert!(validate_login_command("login command", "   ").is_err());
        assert!(validate_login_command("login command", "echo\0hi").is_err());
        assert!(validate_login_command("login command", "aws sso login").is_ok());

        let mut env = Environment {
            name: "test-env".to_owned(),
            title: "Test".to_owned(),
            parent: default_parent(),
            color: EnvColor::Neutral,
            status: EnvStatus::Draft,
            created_by: "human".to_owned(),
            primitives: vec![
                Primitive::Login {
                    name: "dup".to_owned(),
                    command: "aws sso login --sso-session corp".to_owned(),
                    check: None,
                    device_code: false,
                    interactive: true,
                    grants: Vec::new(),
                },
                Primitive::Login {
                    name: "dup".to_owned(),
                    command: "gcloud auth login".to_owned(),
                    check: None,
                    device_code: false,
                    interactive: true,
                    grants: Vec::new(),
                },
            ],
            policy: EnvPolicy::default(),
            checks: None,
            revision: 0,
            approved_revision: None,
            guard: GuardMode::Off,
            hidden_paths: Vec::new(),
        };
        assert!(validate_environment_logins(&env).is_err());

        // Relative grant rejected
        env.primitives.pop();
        if let Primitive::Login { grants, .. } = &mut env.primitives[0] {
            grants.push(LoginGrant {
                glob: "relative/path".to_owned(),
                access: PathAccess::Read,
            });
        }
        assert!(validate_environment_logins(&env).is_err());
    }

    #[test]
    fn policy_ordering_matches_strictness() {
        assert!(PolicyRules::Normal < PolicyRules::AskWrites);
        assert!(PolicyRules::AskWrites < PolicyRules::AskAll);
        assert!(PolicyRules::AskAll < PolicyRules::ReadOnly);

        assert!(GuardMode::Off < GuardMode::Sandboxed);
        assert!(GuardMode::Sandboxed < GuardMode::Vm);
    }

    #[test]
    fn environments_event_policy_routes_access_requested_and_broadcast_variants() {
        use wire::WireEvent as _;

        let changed = serde_json::to_value(EnvironmentsEvent::EnvironmentsChanged {
            name: "prod".into(),
            kind: EnvironmentChangeKind::Put,
        })
        .unwrap();
        let p = EnvironmentsEvent::policy(&changed);
        assert!(p.always_wanted);
        assert_eq!(p.session, None);

        let login = serde_json::to_value(EnvironmentsEvent::LoginState {
            name: "prod".into(),
            logins: Vec::new(),
            needs_login: true,
            login_expires_at_ms: None,
        })
        .unwrap();
        let p = EnvironmentsEvent::policy(&login);
        assert!(p.always_wanted);

        let sid = SessionId::new();
        let req = serde_json::to_value(EnvironmentsEvent::AccessRequested {
            request: AccessRequest {
                id: "req-1".into(),
                session: sid,
                env: "prod".into(),
                created_ms: 1,
                resolved_ms: None,
                status: AccessRequestStatus::Pending,
                items: Vec::new(),
                adds: Vec::new(),
                widens: Vec::new(),
                reason: "need read".into(),
                scope: AccessRequestScope::Session,
                note: None,
            },
        })
        .unwrap();
        let p = EnvironmentsEvent::policy(&req);
        assert!(!p.always_wanted);
        assert_eq!(p.session.as_deref(), Some(sid.to_string().as_str()));
    }
}
