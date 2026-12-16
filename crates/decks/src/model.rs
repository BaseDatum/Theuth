//! Wire, RPC, and storage data models for Decks (design doc 229).

use std::collections::BTreeMap;

use document::deck::{DeckDocSnapshot, DeckSection, SectionKind, SectionRevision};
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tools::{ApprovalId, Risk};
pub use tools::seat::{
    DEFAULT_DECK_INVOKE_CALLS_PER_DAY, DEFAULT_DECK_INVOKE_USD_PER_DAY, DeckInvokeLimits,
};

/// Upper bounds for script proposals, scheduling, and interactive outputs (229 H4).
pub const MAX_SCRIPT_CODE_BYTES: usize = 256 * 1024;
pub const MAX_DECLARED_ACTIONS: usize = 32;
pub const MAX_ACTION_NAME_BYTES: usize = 64;
pub const MAX_CHANGE_SUMMARY_BYTES: usize = 1024;
pub const MIN_INTERVAL_SECS: u64 = 1;
pub const MAX_INTERVAL_SECS: u64 = 86_400 * 30;
/// Owner `deck_schedule_set` cadence bounds: 5 seconds to 24 hours.
pub const MIN_SCHEDULE_INTERVAL_SECS: u64 = 5;
pub const MAX_SCHEDULE_INTERVAL_SECS: u64 = 86_400;
pub const MAX_ACTION_RESULT_BYTES: usize = 256 * 1024;

/// Upper bounds for Deck triggers and `deck_metric(...)` ingestion.
pub const MAX_TRIGGERS_PER_REVISION: usize = 16;
pub const MAX_TRIGGER_ID_BYTES: usize = 64;
pub const MAX_METRIC_NAME_BYTES: usize = 64;
pub const MAX_ROUTINE_NAME_BYTES: usize = 40;
pub const MAX_TRIGGER_MIN_SAMPLES: u32 = 10_000;
pub const MAX_TRIGGER_SUSTAIN_SECS: u64 = 86_400 * 7;
pub const MAX_TRIGGER_COOLDOWN_SECS: u64 = 86_400 * 30;
pub const MAX_METRICS_PER_TURN: usize = 64;
pub const MAX_METRIC_META_BYTES: usize = 2048;

/// Default icon key and validation bounds for sidebar-pinned Decks.
pub const DEFAULT_PIN_ICON: &str = "layout-dashboard";
pub const MAX_PIN_ICON_BYTES: usize = 64;
pub const MAX_PIN_COLOR_BYTES: usize = 32;
pub const MAX_PIN_LABEL_CHARS: usize = 80;

/// Clamp a script's polling/step interval into the safe bounded range `[1s, 30d]`.
pub fn clamp_interval_secs(secs: u64) -> u64 {
    secs.clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS)
}

/// Recursively sort JSON object keys so hashing/canonicalization is key-order independent.
pub fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&str, Value> = map
                .iter()
                .map(|(k, v)| (k.as_str(), canonicalize_json(v)))
                .collect();
            let mut out = serde_json::Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k.to_owned(), v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

/// Serialize `value` with recursively sorted object keys for deterministic digests.
pub fn canonical_json_string(value: &Value) -> String {
    serde_json::to_string(&canonicalize_json(value)).unwrap_or_else(|_| "null".to_owned())
}

/// Execution mode of a Deck script revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScriptMode {
    /// One-shot scheduled or on-demand collection (`on_step` or `collect`).
    Oneshot,
    /// Persistent streaming (`on_start` + cooperative `on_step` loop keeping checkout alive).
    Streaming,
    /// Both scheduled collection / streaming and interactive declared actions (`on_action`).
    Hybrid,
}

impl ScriptMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Oneshot => "oneshot",
            Self::Streaming => "streaming",
            Self::Hybrid => "hybrid",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "oneshot" => Self::Oneshot,
            "streaming" => Self::Streaming,
            _ => Self::Hybrid,
        }
    }
}

/// Review gate status of a Deck script revision.
/// Visual CRDT edits can never transition a revision to `Approved`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScriptStatus {
    PendingReview,
    Approved,
    Rejected,
    Superseded,
}

impl ScriptStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PendingReview => "pending_review",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Superseded => "superseded",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "approved" => Self::Approved,
            "rejected" => Self::Rejected,
            "superseded" => Self::Superseded,
            _ => Self::PendingReview,
        }
    }
}

/// A declared interactive action accepted by a Deck script.
/// Only declared actions whose `args` validate against `schema` can enter the Monty checkout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeclaredAction {
    /// Unique action identifier within the Deck script (e.g. `"triage_incident"`).
    pub name: String,
    /// Short user-facing title.
    pub title: String,
    /// Description of what the action does.
    #[serde(default)]
    pub description: String,
    /// JSON Schema object validating the action's `args` payload.
    pub schema: Value,
    /// Whether this action mutates persistent Monty state or external systems.
    #[serde(default = "default_true")]
    pub mutates_state: bool,
    /// Whether this action may run while the stream is `Paused` (checkout retained).
    #[serde(default = "default_true")]
    pub allow_while_paused: bool,
}

fn default_true() -> bool {
    true
}

fn default_min_samples() -> u32 {
    1
}

/// Comparison operator for a host-evaluated Deck trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TriggerOp {
    Gt,
    Gte,
    Lt,
    Lte,
    Eq,
    Ne,
}

impl TriggerOp {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Gt => ">",
            Self::Gte => ">=",
            Self::Lt => "<",
            Self::Lte => "<=",
            Self::Eq => "==",
            Self::Ne => "!=",
        }
    }
}

/// Typed finite metric value reported by `deck_metric(name, value, meta=None)` or used as a trigger threshold.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum MetricValue {
    Bool(bool),
    Number(f64),
}

impl MetricValue {
    /// Normalize `-0.0` to `0.0` so serialization and canonical hashes stay deterministic.
    pub fn normalized(self) -> Self {
        match self {
            Self::Number(0.0) => Self::Number(0.0),
            other => other,
        }
    }

    pub fn is_finite(self) -> bool {
        match self {
            Self::Bool(_) => true,
            Self::Number(n) => n.is_finite(),
        }
    }

    pub fn to_json(self) -> Value {
        match self.normalized() {
            Self::Bool(b) => Value::Bool(b),
            Self::Number(n) => serde_json::json!(n),
        }
    }
}

/// How a Deck trigger re-arms after firing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TriggerResetMode {
    /// After firing, stay latched until the metric clears (or crosses `reset_threshold`) and cooldown expires.
    #[default]
    ReArmOnClear,
    /// After firing, reset condition state immediately and allow re-firing once cooldown expires and condition is met again.
    CooldownOnly,
}

/// Owner-reviewed host trigger attached to a [`ScriptRevision`].
/// Evaluated strictly host-side on `deck_metric(...)` samples; dispatches only an existing routine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TriggerSpec {
    /// Unique trigger identifier within this script revision.
    pub id: String,
    /// Metric name reported by `deck_metric(name, value, meta=None)`.
    pub metric: String,
    /// Comparison operator (`gt`, `gte`, `lt`, `lte`, `eq`, `ne`).
    pub op: TriggerOp,
    /// Threshold value (finite number or boolean).
    pub threshold: MetricValue,
    /// Optional numeric hysteresis reset threshold (numeric ops only; re-arms once metric clears past it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_threshold: Option<f64>,
    /// Consecutive matching samples required (ANDed with `sustain_secs`; default `1`).
    #[serde(default = "default_min_samples")]
    pub min_samples: u32,
    /// Minimum sustained wall-clock duration in seconds (default `0`). Requires a confirming matching sample at/after `first_match + sustain_secs`.
    #[serde(default)]
    pub sustain_secs: u64,
    /// Minimum cooldown in seconds after a fire before the trigger may fire again (default `0`).
    #[serde(default)]
    pub cooldown_secs: u64,
    /// Re-arming behavior after firing (`re_arm_on_clear` or `cooldown_only`).
    #[serde(default)]
    pub reset_mode: TriggerResetMode,
    /// Existing owner-approved routine name (`schedules/<routine>.md`) to fire.
    pub routine: String,
    /// Optional mesh source scope (`source_id`). When set, only fresh authenticated live samples
    /// from that registered mesh source evaluate this trigger (local `deck_metric` turns ignore
    /// source-scoped triggers). Multi-source `any`/`all`/`quorum`/`aggregate` scopes are a follow-up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
}

/// One metric sample emitted by `deck_metric(name, value, meta=None)` during a Monty turn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MetricSample {
    pub name: String,
    pub value: MetricValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    pub observed_at_ms: i64,
}

/// One immutable revision of a Deck's executable Monty script.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptRevision {
    pub deck_id: String,
    pub rev: u64,
    pub code: String,
    pub code_sha256: String,
    /// Canonical SHA-256 digest over `(code, declared_actions, mode, interval_secs, schedule_cron)`
    /// (`v=1` when `triggers` is empty; `v=2` including `triggers` when non-empty).
    /// Bound into `deck_script_approve(deck_id, rev, expected_digest)` to prevent mid-review swap.
    pub revision_sha256: String,
    pub declared_actions: Vec<DeclaredAction>,
    /// Owner-reviewed host triggers evaluated on `deck_metric(...)` samples.
    #[serde(default)]
    pub triggers: Vec<TriggerSpec>,
    /// Host-enforced daily `invoke` spend limits approved with this revision (249 §6.2, D6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<DeckInvokeLimits>,
    pub mode: ScriptMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_cron: Option<String>,
    pub status: ScriptStatus,
    pub proposed_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_at: Option<String>,
    /// True when this revision was automatically approved under an active machine-local Deck trust grant.
    #[serde(default)]
    pub auto_approved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_reason: Option<String>,
    pub change_summary: String,
    pub created_at: String,
}

/// Machine-local owner trust grant for autonomous Deck execution.
/// Stored exclusively in protected local SQLite (`deck_trust_grants`), NEVER in CRDT,
/// and never replicated or transferred across mesh home moves.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeckTrustState {
    pub trusted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Audit trail entry recording trust grants, revocations, and trusted auto-approvals.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeckTrustAuditEvent {
    pub id: i64,
    pub deck_id: String,
    /// One of `"granted"`, `"revoked"`, or `"auto_approved"`.
    pub event: String,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: String,
}

/// Durable last-good snapshot persisted separately from transient live frames.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeckSnapshot {
    pub snapshot_id: String,
    pub deck_id: String,
    pub script_rev: u64,
    pub run_epoch: u64,
    pub seq: u64,
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    pub created_at: String,
}

/// Transient in-memory live frame emitted via `deck_emit(...)`.
/// Never persisted to whiteboard Y.Doc or Deck CRDT Y.Doc.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LiveFrame {
    pub deck_id: String,
    pub script_rev: u64,
    pub run_epoch: u64,
    pub seq: u64,
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    pub emitted_at: String,
}

/// Pending tool approval surfaced when a Deck's Monty checkout invokes a gated tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PendingApproval {
    pub approval_id: ApprovalId,
    pub session_id: SessionId,
    pub tool: String,
    pub risk: Risk,
    pub args: Value,
}

/// Lifecycle state of a Deck's single runtime owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeState {
    Stopped,
    Starting,
    Streaming,
    Paused,
    ScheduledIdle,
    WaitingApproval,
    Error,
}

/// Observable runtime status for a Deck.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeckRuntimeStatus {
    pub deck_id: String,
    pub session_id: SessionId,
    pub state: RuntimeState,
    pub run_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_rev: Option<u64>,
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ok_snapshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ok_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_at: Option<String>,
    pub consecutive_failures: u32,
    pub step_count: u64,
    pub checkout_alive: bool,
    /// True when this machine's owner has granted permanent autonomous trust to this Deck.
    #[serde(default)]
    pub trusted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_approval: Option<PendingApproval>,
    /// Native Mesh Decks home ownership & per-source health model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh: Option<crate::mesh::DeckMeshStatus>,
}

/// Lifecycle control operations on a Deck runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeControlOp {
    /// Start persistent streaming or scheduled collection (approved revision only).
    Start,
    /// Pause stepping while retaining the live Monty checkout and globals.
    Pause,
    /// Resume a paused checkout immediately.
    Resume,
    /// Checkpoint state/.monty, release the checkout, and fence with a new `run_epoch`.
    Stop,
    /// Execute one bounded collection step immediately (approved revision only).
    RunOnce,
}

/// Structured error codes for [`InteractResponse`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InteractErrorCode {
    NoApprovedScript,
    RevisionMismatch,
    UndeclaredAction,
    InvalidArgs,
    Busy,
    TimedOut,
    WaitingApproval,
    Paused,
    ExecutionError,
    Conflict,
    NotHome,
}

/// Per-caller response to an interactive Deck action (`deck_interact`).
/// `result` is strictly private to the caller; shared broadcasts occur ONLY if Python called `deck_emit`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InteractResponse {
    pub request_id: String,
    pub action: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<InteractErrorCode>,
    /// Always `true`: return results belong only to this caller and are never broadcast.
    pub private: bool,
    /// `true` when returned from the idempotency cache without re-executing Python.
    pub cached: bool,
    pub run_epoch: u64,
    pub script_rev: u64,
}

/// Sidebar pin presentation metadata for a Deck (owner-only, persisted in `deck_meta`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeckPin {
    pub icon: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub order: i64,
}

/// Summary row for listing Decks (left rail popover & `/decks`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeckSummary {
    pub id: String,
    pub title: String,
    pub description: String,
    pub section_count: usize,
    pub session_id: SessionId,
    pub state: RuntimeState,
    pub stale: bool,
    #[serde(default)]
    pub trusted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_engine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<DeckPin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub updated_ms: i64,
}

/// Binding health status for a Deck section or `json_render` element.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BindStatus {
    Bound,
    MissingKey,
    Unsupported,
    NoFrame,
    Static,
}

/// Element-level data binding entry inside a `json_render` section.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ElementBindEntry {
    pub element: String,
    pub path: String,
    pub status: BindStatus,
}

/// Per-section data binding status computed by the backend against the latest frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SectionBindReport {
    pub section_id: String,
    pub title: String,
    pub kind: SectionKind,
    /// Primary bind path (`data_key`), or `null` when using whole frame / templates / static.
    pub bind: Option<String>,
    pub status: BindStatus,
    pub last_frame_at: Option<String>,
    pub detail: Option<String>,
    /// Element-level `bind` paths inside `json_render` sections.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub binds: Vec<ElementBindEntry>,
}

/// Coarse human-facing runtime state for `runtime_summary`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeSummaryState {
    Live,
    Paused,
    Stopped,
    Error,
    PendingReview,
    Idle,
}

/// Structured last runtime error with human-readable message, timestamp, and optional source line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LastErrorInfo {
    pub message: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// Concise UI- and agent-facing runtime summary exposed on `deck_get` / `deck_read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RuntimeSummary {
    pub state: RuntimeSummaryState,
    pub interval_secs: Option<u64>,
    pub cron: Option<String>,
    pub next_run_at: Option<String>,
    pub last_frame_at: Option<String>,
    pub last_error: Option<LastErrorInfo>,
}

/// One Monty/ty type-check diagnostic returned by `deck_script_check`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptTypeError {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// Dry-run result of `deck_script_check(deck_id, code)`: type check + one step with real tools, no writes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptCheckResult {
    pub ok: bool,
    #[serde(default)]
    pub type_errors: Vec<ScriptTypeError>,
    pub exception: Option<String>,
    pub frame: Option<Value>,
    #[serde(default)]
    pub bind_report: Vec<SectionBindReport>,
}

/// Result returned by agent `deck_runtime(op="run_once")` / `deck_script_run`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunOnceToolResult {
    #[serde(flatten)]
    pub status: DeckRuntimeStatus,
    pub frame: Option<Value>,
    #[serde(default)]
    pub bind_report: Vec<SectionBindReport>,
    pub error: Option<String>,
}

/// Full Deck detail payload for `/decks/$id` and `deck_get`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeckDetail {
    pub doc: DeckDocSnapshot,
    pub runtime: DeckRuntimeStatus,
    /// Human- and UI-friendly runtime summary including cadence, next run, last frame, and structured last error.
    pub runtime_summary: RuntimeSummary,
    /// Backend-computed live data binding report for every active section.
    #[serde(default)]
    pub bind_report: Vec<SectionBindReport>,
    /// Machine-local trust grant state for this Deck (never replicated via CRDT).
    #[serde(default)]
    pub trust: DeckTrustState,
    /// Recent machine-local trust audit events (grants, revocations, trusted auto-approvals).
    #[serde(default)]
    pub trust_audit: Vec<DeckTrustAuditEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_script: Option<ScriptRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_script: Option<ScriptRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_snapshot: Option<DeckSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_frame: Option<LiveFrame>,
}

/// Per-Deck bounded subscription event (`deck_subscribe`).
/// Flows over per-Deck channels, NEVER the global `RuntimeWire`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum DeckRuntimeEvent {
    /// Initial state sent immediately upon subscribing.
    Sync {
        status: DeckRuntimeStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_snapshot: Option<DeckSnapshot>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        live_frame: Option<LiveFrame>,
    },
    /// Transient live frame emitted by `deck_emit(data, durable=False)`.
    LiveFrame { frame: LiveFrame },
    /// Durable snapshot persisted by `deck_emit(data, durable=True)` or collection return.
    Snapshot { snapshot: DeckSnapshot },
    /// Runtime status change (streaming/paused/stopped/stale/error/epoch).
    Status { status: DeckRuntimeStatus },
    /// Per-source mesh health/sequence/lag/replay/error update emitted by home.
    SourceStatus {
        deck_id: String,
        home_engine_id: String,
        source: crate::mesh::DeckSourceStatus,
    },
    /// Tool approval pause surfaced to the Deck view.
    ApprovalPending { approval: PendingApproval },
    /// Tool approval resolved; Deck resumes or records denial.
    ApprovalCleared {
        approval_id: ApprovalId,
        approved: bool,
    },
    /// Subscription ended (Deck deleted or shutdown).
    Closed { reason: String },
}

/// Coarse global wire event for Deck list refresh (never carries live frames or snapshot payloads).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct DeckChanged {
    pub deck_id: String,
    pub title: String,
    pub updated_ms: i64,
    pub deleted: bool,
}

impl wire::WireEvent for DeckChanged {
    const TOPIC: &'static str = "decks.changed";
    const VERSION: u32 = 1;
}

/// Re-exports from `document::deck` for convenience in RPC/tool signatures.
pub use document::deck::SectionConflict;
pub type DeckSectionModel = DeckSection;
pub type SectionKindModel = SectionKind;
pub type SectionRevisionModel = SectionRevision;
