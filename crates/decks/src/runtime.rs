//! Monty Python runtime for Decks — reuses `agent::repl` pool, checkout construction,
//! live `ToolRegistry::Invoke` & `ListTools(session)`, full MCP namespace injection,
//! `.monty` persistence + `rebase_dump_stubs`, and `tools::secrets` redaction.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent::repl::{
    DIRECT_ONLY, DUMP_HARD_BYTES, MAX_MEMORY, MontyCheckout, MontyPool, MountSpec, PoolError,
    ReplConfig, ResumeValue, TurnEvent, find_session_tool, from_monty, help, merge_args,
    on_print_sync, os_answer, rebase_dump_stubs, sanitize_ident, session_mounts,
    session_repl_config, session_tool_specs, signature, summary, to_monty, tool_result,
};
use futures::future::join_all;
use kameo::actor::ActorRef;
use monty_types::{CallArgs, ExcType, MontyException, MontyObject, NameLookupResult};
use platform::files::write_atomic;
use runtime::SessionId;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tools::{Invoke, ToolCall, ToolOutput, ToolRegistry, ToolSpec};

use crate::binding::{merge_section_payload, parse_type_errors};
use crate::hub::{MAX_LIVE_FRAME_BYTES, MAX_SNAPSHOT_BYTES};
use crate::model::{
    MAX_ACTION_RESULT_BYTES, MAX_METRIC_META_BYTES, MAX_METRICS_PER_TURN, MetricSample,
    MetricValue, ScriptRevision, ScriptTypeError,
};
use crate::store::{StateCheckpoint, sha256_bytes};
use crate::triggers::is_safe_metric_name;

/// Error message returned when an in-flight Deck turn is cancelled (e.g., trust revocation or deletion).
pub const DECK_TURN_CANCELLED: &str = "deck execution cancelled";

/// Maximum concurrent Deck Monty workers in the dedicated Deck pool.
pub const DECK_POOL_MAX: usize = 16;

/// Dump `.monty` heap checkpoint at clean turn boundary every N steps.
pub const CHECKPOINT_EVERY_STEPS: u64 = 5;

/// Roll over to a fresh worker (via dump -> finish -> restore) every N steps so long-running
/// streams never exhaust `max_suspensions` or accumulate worker heap fragmentation.
pub const ROLLOVER_EVERY_STEPS: u64 = 50;

/// Minimum / maximum cooperative `deck_sleep(seconds)` clamp.
pub const MIN_SLEEP_SECS: f64 = 0.1;
pub const MAX_SLEEP_SECS: f64 = 3600.0;

/// Maximum `deck_emit(...)` calls allowed within a single Monty turn (229 H4).
/// Raised to 64 to support progressive section/cluster streaming editions with progress frames.
pub const MAX_EMITS_PER_TURN: usize = 64;

/// Maximum byte length for `deck_emit(..., section=...)` after redaction (229 H4).
pub const MAX_SECTION_NAME_BYTES: usize = 64;

/// Maximum captured stdout bytes per Monty turn (UTF-8 boundary-safe, 229 H4).
pub const MAX_STDOUT_BYTES: usize = 16_000;

/// Safety wall-clock cap for `deck_script_check` dry runs so checks always stay fast.
pub const DRY_RUN_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Type-checking `.pyi` stubs appended to the live session tool stubs for Deck cooperative builtins.
pub const DECK_BUILTIN_STUBS: &str = "\
def deck_emit(data: Any, durable: bool = False, section: str | None = None) -> None: ...
def deck_metric(name: str, value: float | int | bool, meta: Any = None) -> None: ...
def deck_checkpoint(state: Any) -> None: ...
def deck_sleep(seconds: float) -> None: ...
def deck_state() -> Any: ...
def deck_last_snapshot() -> Any: ...
def deck_spend() -> dict[str, Any]: ...
def deck_run_trigger() -> str: ...
def frontpage_record(items: list[dict[str, Any]] | None = None, edition: dict[str, Any] | None = None) -> dict[str, Any]: ...
";

/// Tools excluded from Deck script execution:
/// - `DIRECT_ONLY` (`python`, `advise`, `consult`) cannot run inside a Monty REPL cell (229 H1).
/// - Re-entrant `deck_*` and `show_deck` tools are blocked to prevent self-deadlock (229 B4).
///
/// All other builtins, plugins, and configured MCP tools remain exposed automatically.
pub fn is_blocked_deck_tool(name: &str) -> bool {
    DIRECT_ONLY.contains(&name) || name.starts_with("deck_") || name == "show_deck"
}

/// Fetch live session tool specs (including full configured MCP namespace) minus blocked
/// direct-only and re-entrant Deck tools.
pub async fn deck_tool_specs(
    registry: &ActorRef<ToolRegistry>,
    session: SessionId,
) -> Vec<ToolSpec> {
    let mut specs = session_tool_specs(registry, session).await;
    specs.retain(|s| !is_blocked_deck_tool(&s.name));
    specs
}

/// Fallback `.pyi` stub for `article_read` when optional `ArticleReader` is not registered
/// (e.g. minimal unit-test harnesses); scripts guard calls via `tools("article_read")`.
const OPTIONAL_ARTICLE_READ_STUB: &str = "\
async def article_read(ref: str | None = None, url: str | None = None, max_chars: int | None = None, offset: int | None = None, refresh: bool | None = None, rendered: bool | None = None) -> dict[str, Any]: ...
";

/// Build the Deck Monty [`ReplConfig`] using the exact same [`session_repl_config`] settings
/// as the interactive session `python` runtime, with Deck cooperative builtin stubs appended.
/// Reused identically by `DeckCheckout::open_or_restore`, rollover, and `deck_script_check`.
pub async fn deck_repl_config(
    registry: &ActorRef<ToolRegistry>,
    session: SessionId,
) -> ReplConfig {
    let specs = deck_tool_specs(registry, session).await;
    if specs.iter().any(|s| s.name == "article_read") {
        session_repl_config(&specs, DECK_BUILTIN_STUBS, MAX_MEMORY)
    } else {
        let extra = format!("{DECK_BUILTIN_STUBS}{OPTIONAL_ARTICLE_READ_STUB}");
        session_repl_config(&specs, &extra, MAX_MEMORY)
    }
}

/// Result of an ephemeral no-write dry-run check (`deck_script_check`).
#[derive(Clone, Debug)]
pub struct DryRunOutcome {
    pub type_errors: Vec<ScriptTypeError>,
    pub exception: Option<String>,
    pub frame: Option<Value>,
}

enum DriveError {
    Typing(String),
    Other(String),
}

impl DriveError {
    fn into_string(self) -> String {
        match self {
            Self::Typing(s) | Self::Other(s) => s,
        }
    }
}

impl From<&str> for DriveError {
    fn from(s: &str) -> Self {
        Self::Other(s.to_owned())
    }
}

impl From<String> for DriveError {
    fn from(s: String) -> Self {
        Self::Other(s)
    }
}

const ON_START_SNIPPET: &str = "\
try:
    _deck_start_fn = on_start
except NameError:
    _deck_start_fn = None
if _deck_start_fn is not None:
    await _deck_start_fn(_deck_last_state)
";

const ON_STEP_SNIPPET: &str = "\
_deck_step_fn = None
try:
    _deck_step_fn = on_step
except NameError:
    try:
        _deck_step_fn = collect
    except NameError:
        _deck_step_fn = None
if _deck_step_fn is None:
    raise RuntimeError('Deck script must define async def on_step() or async def collect()')
await _deck_step_fn()
";

/// One emission produced by Python calling `deck_emit(data, durable=..., section=...)`.
#[derive(Clone, Debug)]
pub struct EmittedPayload {
    pub data: Value,
    pub durable: bool,
    pub section: Option<String>,
}

/// Side-effects accumulated during one bounded Monty turn.
#[derive(Clone, Debug, Default)]
pub struct TurnEffects {
    pub emits: Vec<EmittedPayload>,
    pub metrics: Vec<MetricSample>,
    pub checkpoint_state: Option<Value>,
    pub next_sleep_secs: Option<f64>,
    pub stdout: String,
    pub tool_calls: u32,
}

/// Outcome of one bounded Monty turn.
#[derive(Clone, Debug)]
pub struct TurnOutcome {
    pub return_value: Value,
    pub effects: TurnEffects,
}

/// What triggered the current Deck Monty turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunTrigger {
    Startup,
    #[default]
    Scheduled,
    Manual,
    Action,
    DryRun,
}

impl RunTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::Scheduled => "scheduled",
            Self::Manual => "manual",
            Self::Action => "action",
            Self::DryRun => "dry_run",
        }
    }
}

/// Read-only context snapshot and host handles provided to cooperative builtins during a turn.
#[derive(Clone)]
pub struct TurnContext {
    pub last_state: Value,
    pub last_snapshot: Value,
    /// Owning Deck id when executing inside a Deck turn (for `frontpage_record`).
    pub deck_id: Option<String>,
    /// Store handle for `frontpage_record` persistence (skipped when `dry_run` is true).
    pub store: Option<crate::store::DeckStore>,
    /// When true (`deck_script_check`), `frontpage_record` validates without writing and
    /// billed model calls (`invoke`) are stubbed in-process.
    pub dry_run: bool,
    /// Origin of this turn (`startup`, `scheduled`, `manual`, `action`, `dry_run`).
    pub trigger: RunTrigger,
}

impl Default for TurnContext {
    fn default() -> Self {
        Self {
            last_state: Value::Null,
            last_snapshot: Value::Null,
            deck_id: None,
            store: None,
            dry_run: false,
            trigger: RunTrigger::Scheduled,
        }
    }
}

impl std::fmt::Debug for TurnContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnContext")
            .field("last_state", &self.last_state)
            .field("last_snapshot", &self.last_snapshot)
            .field("deck_id", &self.deck_id)
            .field("has_store", &self.store.is_some())
            .field("dry_run", &self.dry_run)
            .field("trigger", &self.trigger)
            .finish()
    }
}

/// Mode by which a [`DeckCheckout`] was initialized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartMode {
    /// Restored live Python heap/globals from compatible `.monty` file.
    WarmRestored,
    /// Fresh checkout loaded script source and ran `on_start(last_state)`.
    ColdStarted,
}

/// Single-owner Monty checkout for one Deck.
/// Never shared concurrently: owned exclusively by the Deck's single `DeckOwner` task.
pub struct DeckCheckout {
    pool: Arc<MontyPool>,
    registry: ActorRef<ToolRegistry>,
    session: SessionId,
    script_rev: u64,
    code_sha256: String,
    revision_sha256: String,
    cfg: ReplConfig,
    mounts: Vec<MountSpec>,
    dump_path: PathBuf,
    dump_hard_bytes: u64,
    checkout: Option<MontyCheckout>,
    steps_since_checkpoint: u64,
    steps_since_rollover: u64,
    call_seq: u64,
    last_dump: Option<Vec<u8>>,
    last_dump_sha256: Option<String>,
}

struct PendingTool {
    seq: u32,
    id: String,
    name: String,
    args: Value,
}

impl DeckCheckout {
    pub fn script_rev(&self) -> u64 {
        self.script_rev
    }

    pub fn code_sha256(&self) -> &str {
        &self.code_sha256
    }

    pub fn revision_sha256(&self) -> &str {
        &self.revision_sha256
    }

    /// SHA-256 hex digest of the last `.monty` dump bytes persisted on disk.
    pub fn last_dump_sha256(&self) -> Option<&str> {
        self.last_dump_sha256.as_deref()
    }

    pub fn is_alive(&self) -> bool {
        self.checkout
            .as_ref()
            .is_some_and(|c| c.worker_id().is_some())
    }

    #[cfg(test)]
    pub fn set_dump_hard_bytes_for_test(&mut self, cap: u64) {
        self.dump_hard_bytes = cap;
    }

    #[cfg(test)]
    pub fn force_rollover_for_test(&mut self) {
        self.steps_since_rollover = ROLLOVER_EVERY_STEPS;
    }

    /// Open a Deck checkout for `script`:
    /// - When `allow_warm_restore` is true and the `.monty` file bytes on disk match the
    ///   checkpoint's `(monty_dump_rev, monty_dump_revision_sha256, monty_dump_sha256)`,
    ///   warm-restores `<session>.monty` (rebasing live session/MCP stubs).
    /// - On any mismatch or tampering, deletes the stale/tampered `.monty` file and falls
    ///   back cleanly to cold start (`script.code` + `on_start(last_state)`).
    #[allow(clippy::too_many_arguments)]
    pub async fn open_or_restore(
        pool: Arc<MontyPool>,
        registry: ActorRef<ToolRegistry>,
        session: SessionId,
        cwd: &Path,
        spill_root: &Path,
        dump_path: PathBuf,
        script: &ScriptRevision,
        checkpoint: Option<&StateCheckpoint>,
        allow_warm_restore: bool,
        turn_cx: &TurnContext,
        cancel: &CancellationToken,
        on_emit: &mut (dyn FnMut(&EmittedPayload) + Send),
    ) -> Result<(Self, StartMode, TurnEffects), String> {
        if cancel.is_cancelled() {
            return Err(DECK_TURN_CANCELLED.into());
        }
        let cfg = deck_repl_config(&registry, session).await;
        let spill = spill_root.join(session.to_string());
        let mounts = session_mounts(cwd, &spill);

        let mut rt = Self {
            pool,
            registry,
            session,
            script_rev: script.rev,
            code_sha256: script.code_sha256.clone(),
            revision_sha256: script.revision_sha256.clone(),
            cfg,
            mounts,
            dump_path,
            dump_hard_bytes: DUMP_HARD_BYTES,
            checkout: None,
            steps_since_checkpoint: 0,
            steps_since_rollover: 0,
            call_seq: 0,
            last_dump: None,
            last_dump_sha256: None,
        };

        // Attempt warm `.monty` restore ONLY when:
        // 1. Caller allows warm restore (false after rollover dump-too-large),
        // 2. Checkpoint matches script rev AND canonical revision_sha256, AND
        // 3. Actual `.monty` file bytes SHA-256 matches checkpoint's monty_dump_sha256 (229 B2).
        let expected_dump_sha = if allow_warm_restore {
            checkpoint.and_then(|cp| {
                let rev_ok = cp.monty_dump_rev == Some(script.rev)
                    && cp.monty_dump_revision_sha256.as_deref()
                        == Some(script.revision_sha256.as_str());
                rev_ok
                    .then_some(cp.monty_dump_sha256.as_deref())
                    .flatten()
                    .filter(|s| !s.is_empty())
            })
        } else {
            None
        };

        if let Some(expected_sha) = expected_dump_sha
            && let Ok(meta) = std::fs::metadata(&rt.dump_path)
            && meta.len() > 0
            && meta.len() <= rt.dump_hard_bytes
            && let Ok(mut bytes) = std::fs::read(&rt.dump_path)
        {
            let actual_sha = sha256_bytes(&bytes);
            if actual_sha != expected_sha {
                tracing::warn!(
                    deck = %script.deck_id,
                    rev = script.rev,
                    expected = expected_sha,
                    actual = %actual_sha,
                    "refusing warm .monty restore: dump file SHA-256 mismatch; falling back to cold start"
                );
                let _ = std::fs::remove_file(&rt.dump_path);
            } else {
                if let Some(fresh_stubs) = rt.cfg.type_check_stubs.as_deref() {
                    rebase_dump_stubs(&mut bytes, None, fresh_stubs);
                }
                match rt.pool.checkout(&rt.cfg).await {
                    Ok(mut c) => {
                        let mut quiet = on_print_sync(|_, _| {});
                        if c.restore(bytes.clone(), Vec::new(), &mut quiet)
                            .await
                            .is_ok()
                        {
                            rt.checkout = Some(c);
                            rt.last_dump = Some(bytes);
                            rt.last_dump_sha256 = Some(actual_sha);
                            return Ok((rt, StartMode::WarmRestored, TurnEffects::default()));
                        }
                        drop(c);
                        tracing::warn!(
                            deck = %script.deck_id,
                            rev = script.rev,
                            "warm .monty restore failed; falling back to cold on_start"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(deck = %script.deck_id, "checkout failed on warm restore: {e}");
                    }
                }
            }
        }

        if cancel.is_cancelled() {
            return Err(DECK_TURN_CANCELLED.into());
        }

        // Cold start: fresh checkout -> load module code (type-checked!) -> call on_start(last_state).
        let c = rt
            .pool
            .checkout(&rt.cfg)
            .await
            .map_err(|e| format!("monty checkout failed: {e}"))?;
        rt.checkout = Some(c);

        let mut effects = TurnEffects::default();
        // 1. Load & type-check user script module.
        let load_out = rt
            .drive_snippet(&script.code, Vec::new(), false, turn_cx, cancel, on_emit)
            .await?;
        merge_effects(&mut effects, load_out.effects);

        // 2. Call optional `on_start(last_state)` with durable JSON last_state.
        let start_out = rt
            .drive_snippet(
                ON_START_SNIPPET,
                vec![("_deck_last_state".into(), to_monty(&turn_cx.last_state))],
                true,
                turn_cx,
                cancel,
                on_emit,
            )
            .await?;
        merge_effects(&mut effects, start_out.effects);

        if cancel.is_cancelled() {
            return Err(DECK_TURN_CANCELLED.into());
        }
        // Immediately snapshot initial heap so warm restore works on next restart.
        let _ = rt.checkpoint_heap().await;

        Ok((rt, StartMode::ColdStarted, effects))
    }

    /// Ephemeral no-write script check (`deck_script_check`):
    /// 1. Runs the exact same Monty/ty type check as `open_or_restore` (`deck_repl_config` + `skip_type_check = false`).
    /// 2. Runs optional `on_start(last_state)` + one collection step (`on_step` / `collect`) with real tools.
    /// 3. Writes nothing to SQLite, `.monty` dumps, checkpoints, or subscribers, and returns
    ///    structured `type_errors`, `exception`, and the resulting `frame`.
    #[allow(clippy::too_many_arguments)]
    pub async fn dry_run_check(
        pool: Arc<MontyPool>,
        registry: ActorRef<ToolRegistry>,
        session: SessionId,
        cwd: &Path,
        spill_root: &Path,
        code: &str,
        turn_cx: &TurnContext,
        cancel: &CancellationToken,
    ) -> Result<DryRunOutcome, String> {
        if cancel.is_cancelled() {
            return Err(DECK_TURN_CANCELLED.into());
        }
        let cfg = deck_repl_config(&registry, session).await;
        let mounts = if cwd.exists() {
            let spill = spill_root.join(session.to_string());
            session_mounts(cwd, &spill)
        } else {
            Vec::new()
        };
        let c = pool
            .checkout(&cfg)
            .await
            .map_err(|e| format!("monty checkout failed: {e}"))?;
        let mut rt = Self {
            pool,
            registry,
            session,
            script_rev: 0,
            code_sha256: String::new(),
            revision_sha256: String::new(),
            cfg,
            mounts,
            dump_path: PathBuf::new(),
            dump_hard_bytes: DUMP_HARD_BYTES,
            checkout: Some(c),
            steps_since_checkpoint: 0,
            steps_since_rollover: 0,
            call_seq: 0,
            last_dump: None,
            last_dump_sha256: None,
        };

        let mut dry_frame: Option<Value> = if turn_cx.last_snapshot.is_null() {
            None
        } else {
            Some(turn_cx.last_snapshot.clone())
        };
        let mut had_emit = false;

        let apply_dry_emits = |emits: &[EmittedPayload], frame: &mut Option<Value>, emitted: &mut bool| {
            for e in emits {
                *emitted = true;
                match e.section.as_deref() {
                    Some(sec) => {
                        *frame = Some(merge_section_payload(frame.as_ref(), sec, e.data.clone()));
                    }
                    None => {
                        *frame = Some(e.data.clone());
                    }
                }
            }
        };

        // 1. Load & type-check user script module (identical code path to open_or_restore).
        match rt
            .drive_snippet_typed(code, Vec::new(), false, turn_cx, cancel, &mut |_| {})
            .await
        {
            Ok(load_out) => {
                apply_dry_emits(&load_out.effects.emits, &mut dry_frame, &mut had_emit);
            }
            Err(DriveError::Typing(diag)) => {
                if let Some(c) = rt.checkout.take() {
                    let _ = c.finish().await;
                }
                return Ok(DryRunOutcome {
                    type_errors: parse_type_errors(&diag),
                    exception: None,
                    frame: None,
                });
            }
            Err(DriveError::Other(err)) => {
                if let Some(c) = rt.checkout.take() {
                    let _ = c.finish().await;
                }
                return Ok(DryRunOutcome {
                    type_errors: Vec::new(),
                    exception: Some(err),
                    frame: None,
                });
            }
        }

        // 2. Call optional `on_start(last_state)` with read-only last_state.
        match rt
            .drive_snippet_typed(
                ON_START_SNIPPET,
                vec![("_deck_last_state".into(), to_monty(&turn_cx.last_state))],
                true,
                turn_cx,
                cancel,
                &mut |_| {},
            )
            .await
        {
            Ok(start_out) => {
                apply_dry_emits(&start_out.effects.emits, &mut dry_frame, &mut had_emit);
            }
            Err(err) => {
                if let Some(c) = rt.checkout.take() {
                    let _ = c.finish().await;
                }
                return Ok(DryRunOutcome {
                    type_errors: Vec::new(),
                    exception: Some(err.into_string()),
                    frame: if had_emit { dry_frame } else { None },
                });
            }
        }

        // 3. Dry-run one bounded collection step (`on_step` / `collect`) with stubbed model calls.
        let step_res = match tokio::time::timeout(
            DRY_RUN_CHECK_TIMEOUT,
            rt.drive_snippet_typed(ON_STEP_SNIPPET, Vec::new(), true, turn_cx, cancel, &mut |_| {}),
        )
        .await
        {
            Ok(res) => res,
            Err(_) => Err(DriveError::Other(format!(
                "dry-run check timed out after {}s",
                DRY_RUN_CHECK_TIMEOUT.as_secs()
            ))),
        };

        // Release checkout cleanly without persisting any heap dump.
        if let Some(c) = rt.checkout.take() {
            let _ = c.finish().await;
        }

        match step_res {
            Ok(step_out) => {
                let step_had_emit = !step_out.effects.emits.is_empty();
                apply_dry_emits(&step_out.effects.emits, &mut dry_frame, &mut had_emit);
                if !step_had_emit && !step_out.return_value.is_null() {
                    had_emit = true;
                    dry_frame = Some(step_out.return_value);
                }
                Ok(DryRunOutcome {
                    type_errors: Vec::new(),
                    exception: None,
                    frame: if had_emit { dry_frame } else { None },
                })
            }
            Err(err) => Ok(DryRunOutcome {
                type_errors: Vec::new(),
                exception: Some(err.into_string()),
                frame: if had_emit { dry_frame } else { None },
            }),
        }
    }

    /// Execute a read-only (`mutates_state == false`) declared action on an ephemeral checkout
    /// loaded from the latest persisted checkpoint state so config/query actions never queue behind
    /// a busy primary checkout running a long collection step.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_readonly_action(
        pool: Arc<MontyPool>,
        registry: ActorRef<ToolRegistry>,
        session: SessionId,
        cwd: &Path,
        spill_root: &Path,
        script: &ScriptRevision,
        action: &str,
        args: &Value,
        ctx: &Value,
        turn_cx: &TurnContext,
        cancel: &CancellationToken,
    ) -> Result<TurnOutcome, String> {
        if cancel.is_cancelled() {
            return Err(DECK_TURN_CANCELLED.into());
        }
        let cfg = deck_repl_config(&registry, session).await;
        let mounts = if cwd.exists() {
            let spill = spill_root.join(session.to_string());
            session_mounts(cwd, &spill)
        } else {
            Vec::new()
        };
        let c = pool
            .checkout(&cfg)
            .await
            .map_err(|e| format!("monty checkout failed: {e}"))?;
        let mut rt = Self {
            pool,
            registry,
            session,
            script_rev: script.rev,
            code_sha256: script.code_sha256.clone(),
            revision_sha256: script.revision_sha256.clone(),
            cfg,
            mounts,
            dump_path: PathBuf::new(),
            dump_hard_bytes: DUMP_HARD_BYTES,
            checkout: Some(c),
            steps_since_checkpoint: 0,
            steps_since_rollover: 0,
            call_seq: 0,
            last_dump: None,
            last_dump_sha256: None,
        };

        let run_res: Result<TurnOutcome, String> = async {
            let _ = rt
                .drive_snippet(&script.code, Vec::new(), true, turn_cx, cancel, &mut |_| {})
                .await?;
            let _ = rt
                .drive_snippet(
                    ON_START_SNIPPET,
                    vec![("_deck_last_state".into(), to_monty(&turn_cx.last_state))],
                    true,
                    turn_cx,
                    cancel,
                    &mut |_| {},
                )
                .await?;
            let snippet = "\
try:
    _deck_action_fn = on_action
except NameError:
    raise RuntimeError('Deck script does not define async def on_action(action, args, ctx)')
await _deck_action_fn(_deck_action_name, _deck_action_args, _deck_action_ctx)
";
            let out = rt
                .drive_snippet(
                    snippet,
                    vec![
                        ("_deck_action_name".into(), MontyObject::string(action)),
                        ("_deck_action_args".into(), to_monty(args)),
                        ("_deck_action_ctx".into(), to_monty(ctx)),
                    ],
                    true,
                    turn_cx,
                    cancel,
                    &mut |_| {},
                )
                .await?;
            let ret_bytes = serde_json::to_vec(&out.return_value)
                .map(|b| b.len())
                .unwrap_or(usize::MAX);
            if ret_bytes > MAX_ACTION_RESULT_BYTES {
                return Err(format!(
                    "action return payload ({ret_bytes} bytes) exceeds cap ({MAX_ACTION_RESULT_BYTES} bytes)"
                ));
            }
            Ok(out)
        }
        .await;

        if let Some(c) = rt.checkout.take() {
            let _ = c.finish().await;
        }
        run_res
    }

    /// Clean-boundary maintenance: refresh tool/MCP stubs if `ListTools(session)` changed,
    /// or roll over worker after `ROLLOVER_EVERY_STEPS`. Preserves Python globals via `.monty` dump!
    /// Never installs an empty uninitialized VM when dump exceeds cap or fails (229 B8): returns
    /// `Err("rollover_dump_too_large")` / `Err("rollover_no_dump")` so `DeckOwner` performs a
    /// clean cold start (`on_start(last_state)`).
    pub async fn maybe_refresh_or_rollover(&mut self) -> Result<bool, String> {
        let fresh_cfg = deck_repl_config(&self.registry, self.session).await;
        let stubs_changed = fresh_cfg.type_check_stubs != self.cfg.type_check_stubs;
        let rollover_due = self.steps_since_rollover >= ROLLOVER_EVERY_STEPS;
        let dead = !self.is_alive();
        if !stubs_changed && !rollover_due && !dead {
            return Ok(false);
        }

        let mut dump_too_large = false;
        let mut bytes = if !dead {
            if let Some(c) = self.checkout.as_mut() {
                match c.dump().await {
                    Ok(b) if (b.len() as u64) <= self.dump_hard_bytes => Some(b),
                    Ok(_) => {
                        dump_too_large = true;
                        None
                    }
                    Err(_) => self.last_dump.clone(),
                }
            } else {
                self.last_dump.clone()
            }
        } else {
            self.last_dump.clone()
        };

        // Release old checkout cleanly.
        if let Some(old) = self.checkout.take() {
            let _ = old.finish().await;
        }

        let prev_stubs = self.cfg.type_check_stubs.clone();
        self.cfg = fresh_cfg;

        if dump_too_large {
            self.last_dump = None;
            self.last_dump_sha256 = None;
            let _ = std::fs::remove_file(&self.dump_path);
            return Err("rollover_dump_too_large".into());
        }

        let Some(ref mut dump_bytes) = bytes else {
            self.last_dump = None;
            self.last_dump_sha256 = None;
            return Err("rollover_no_dump".into());
        };

        if let Some(fresh_stubs) = self.cfg.type_check_stubs.as_deref() {
            rebase_dump_stubs(dump_bytes, prev_stubs.as_deref(), fresh_stubs);
        }

        let mut next = self
            .pool
            .checkout(&self.cfg)
            .await
            .map_err(|e| format!("monty rollover checkout failed: {e}"))?;
        let mut quiet = on_print_sync(|_, _| {});
        if next
            .restore(dump_bytes.clone(), Vec::new(), &mut quiet)
            .await
            .is_ok()
        {
            self.last_dump = Some(dump_bytes.clone());
            self.checkout = Some(next);
            self.steps_since_rollover = 0;
            return Ok(true);
        }
        drop(next);
        Err("rollover_restore_failed".into())
    }

    /// Execute one bounded collection / streaming step (`on_step()` or fallback `collect()`).
    pub async fn run_step(
        &mut self,
        turn_cx: &TurnContext,
        cancel: &CancellationToken,
        on_emit: &mut (dyn FnMut(&EmittedPayload) + Send),
    ) -> Result<TurnOutcome, String> {
        let out = self
            .drive_snippet(ON_STEP_SNIPPET, Vec::new(), true, turn_cx, cancel, on_emit)
            .await?;
        if cancel.is_cancelled() {
            return Err(DECK_TURN_CANCELLED.into());
        }
        self.steps_since_checkpoint += 1;
        self.steps_since_rollover += 1;
        if out.effects.checkpoint_state.is_some()
            || self.steps_since_checkpoint >= CHECKPOINT_EVERY_STEPS
        {
            let _ = self.checkpoint_heap().await;
            self.steps_since_checkpoint = 0;
        }
        Ok(out)
    }

    /// Execute one declared interactive action on the SAME checkout (`on_action(action, args, ctx)`).
    #[allow(clippy::too_many_arguments)]
    pub async fn run_action(
        &mut self,
        action: &str,
        args: &Value,
        ctx: &Value,
        turn_cx: &TurnContext,
        cancel: &CancellationToken,
        on_emit: &mut (dyn FnMut(&EmittedPayload) + Send),
    ) -> Result<TurnOutcome, String> {
        let snippet = "\
try:
    _deck_action_fn = on_action
except NameError:
    raise RuntimeError('Deck script does not define async def on_action(action, args, ctx)')
await _deck_action_fn(_deck_action_name, _deck_action_args, _deck_action_ctx)
";
        let out = self
            .drive_snippet(
                snippet,
                vec![
                    ("_deck_action_name".into(), MontyObject::string(action)),
                    ("_deck_action_args".into(), to_monty(args)),
                    ("_deck_action_ctx".into(), to_monty(ctx)),
                ],
                true,
                turn_cx,
                cancel,
                on_emit,
            )
            .await?;
        if cancel.is_cancelled() {
            return Err(DECK_TURN_CANCELLED.into());
        }
        let ret_bytes = serde_json::to_vec(&out.return_value)
            .map(|b| b.len())
            .unwrap_or(usize::MAX);
        if ret_bytes > MAX_ACTION_RESULT_BYTES {
            return Err(format!(
                "action return payload ({ret_bytes} bytes) exceeds cap ({MAX_ACTION_RESULT_BYTES} bytes)"
            ));
        }
        self.steps_since_checkpoint += 1;
        self.steps_since_rollover += 1;
        if out.effects.checkpoint_state.is_some()
            || self.steps_since_checkpoint >= CHECKPOINT_EVERY_STEPS
        {
            let _ = self.checkpoint_heap().await;
            self.steps_since_checkpoint = 0;
        }
        Ok(out)
    }

    /// Persist `.monty` heap snapshot atomically to disk at a clean turn boundary,
    /// returning the SHA-256 hex digest of the written `.monty` bytes (229 B2).
    pub async fn checkpoint_heap(&mut self) -> Result<String, String> {
        let Some(c) = self.checkout.as_mut() else {
            return Err("no active checkout".into());
        };
        if c.worker_id().is_none() {
            return Err("checkout worker is dead".into());
        }
        let bytes = c
            .dump()
            .await
            .map_err(|e| format!("monty dump failed: {e}"))?;
        if (bytes.len() as u64) > self.dump_hard_bytes {
            return Err(format!(
                "deck heap dump ({} bytes) exceeds cap ({})",
                bytes.len(),
                self.dump_hard_bytes
            ));
        }
        if let Some(parent) = self.dump_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let digest = sha256_bytes(&bytes);
        write_atomic(&self.dump_path, &bytes)
            .map_err(|e| format!("write {}: {e}", self.dump_path.display()))?;
        self.last_dump = Some(bytes);
        self.last_dump_sha256 = Some(digest.clone());
        Ok(digest)
    }

    /// Checkpoint and gracefully release the Monty worker back to the pool.
    /// Returns the SHA-256 digest of the saved `.monty` file bytes if checkpointing succeeded.
    pub async fn stop_and_release(mut self) -> Result<Option<String>, String> {
        let digest = self.checkpoint_heap().await.ok();
        if let Some(c) = self.checkout.take() {
            let _ = c.finish().await;
        }
        Ok(digest)
    }

    /// Core turn driver: mirrors `agent::repl::Repl::drive`, wiring full session/MCP tools
    /// through `ToolRegistry::Invoke` + cooperative Deck builtins.
    async fn drive_snippet(
        &mut self,
        code: &str,
        inputs: Vec<(String, MontyObject)>,
        skip_type_check: bool,
        turn_cx: &TurnContext,
        cancel: &CancellationToken,
        on_emit: &mut (dyn FnMut(&EmittedPayload) + Send),
    ) -> Result<TurnOutcome, String> {
        self.drive_snippet_typed(code, inputs, skip_type_check, turn_cx, cancel, on_emit)
            .await
            .map_err(DriveError::into_string)
    }

    async fn drive_snippet_typed(
        &mut self,
        code: &str,
        inputs: Vec<(String, MontyObject)>,
        skip_type_check: bool,
        turn_cx: &TurnContext,
        cancel: &CancellationToken,
        on_emit: &mut (dyn FnMut(&EmittedPayload) + Send),
    ) -> Result<TurnOutcome, DriveError> {
        if cancel.is_cancelled() {
            return Err(DECK_TURN_CANCELLED.into());
        }
        let checkout = self
            .checkout
            .as_mut()
            .ok_or_else(|| DriveError::Other("deck checkout is closed".to_owned()))?;
        if checkout.worker_id().is_none() {
            return Err("deck checkout worker died".into());
        }

        let mut effects = TurnEffects::default();
        let stdout_buf = Arc::new(parking_lot::Mutex::new(String::new()));
        let stdout_cap = stdout_buf.clone();
        let mut print_cb = on_print_sync(move |_, text| {
            let mut s = stdout_cap.lock();
            if s.len() < MAX_STDOUT_BYTES {
                let remaining = MAX_STDOUT_BYTES - s.len();
                if text.len() <= remaining {
                    s.push_str(text);
                } else {
                    let mut cut = remaining;
                    while cut > 0 && !text.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    s.push_str(&text[..cut]);
                }
            }
        });

        let mut pending: HashMap<u32, PendingTool> = HashMap::new();
        let mut inner_seq = 0u32;
        self.call_seq += 1;
        let turn_tag = format!("deck.{}.{}", self.session, self.call_seq);

        let mut ev = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(DECK_TURN_CANCELLED.into()),
            res = checkout.feed(
                code,
                inputs,
                self.mounts.clone(),
                skip_type_check,
                &mut print_cb,
            ) => res.map_err(format_pool_err)?,
        };

        let result_obj = loop {
            if cancel.is_cancelled() {
                return Err(DECK_TURN_CANCELLED.into());
            }
            ev = match ev {
                TurnEvent::Complete(v) => break v,
                TurnEvent::NameLookup { name, .. } => {
                    let answer = match name.as_str() {
                        "deck_emit" | "deck_metric" | "deck_checkpoint" | "deck_sleep"
                        | "deck_state" | "deck_last_snapshot" | "deck_spend"
                        | "deck_run_trigger" | "frontpage_record" | "tools" | "help"
                        | "bindings" => {
                            NameLookupResult::Value(MontyObject::function(name, None))
                        }
                        blocked if is_blocked_deck_tool(blocked) => {
                            // Resolve blocked re-entrant/direct-only tools to a callable that
                            // fails with a clear RuntimeError instead of deadlocking (229 B4/H1).
                            NameLookupResult::Value(MontyObject::function(name, None))
                        }
                        _ => {
                            let specs = deck_tool_specs(&self.registry, self.session).await;
                            match find_session_tool(&specs, &name) {
                                Some(spec) => NameLookupResult::Value(MontyObject::function(
                                    name,
                                    Some(summary(&spec.description)),
                                )),
                                None => NameLookupResult::Undefined,
                            }
                        }
                    };
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(DECK_TURN_CANCELLED.into()),
                        res = checkout.resume_name_lookup(answer, &mut print_cb) => res.map_err(format_pool_err)?,
                    }
                }
                TurnEvent::FunctionCall {
                    function_name,
                    args,
                    call_id: fid,
                    ..
                } => {
                    let answer = match function_name.as_str() {
                        "deck_emit" => handle_deck_emit(&args, &mut effects, on_emit),
                        "deck_metric" => handle_deck_metric(&args, &mut effects),
                        "deck_checkpoint" => handle_deck_checkpoint(&args, &mut effects),
                        "deck_sleep" => handle_deck_sleep(&args, &mut effects),
                        "deck_state" => ResumeValue::Return(to_monty(&turn_cx.last_state)),
                        "deck_last_snapshot" => {
                            ResumeValue::Return(to_monty(&turn_cx.last_snapshot))
                        }
                        "deck_spend" => handle_deck_spend(self.session).await,
                        "deck_run_trigger" => {
                            ResumeValue::Return(MontyObject::string(turn_cx.trigger.as_str()))
                        }
                        "frontpage_record" => {
                            handle_frontpage_record(&args, self.session, turn_cx).await
                        }
                        "bindings" => ResumeValue::Return(MontyObject::list(
                            [
                                "bindings",
                                "deck_checkpoint",
                                "deck_emit",
                                "deck_last_snapshot",
                                "deck_metric",
                                "deck_run_trigger",
                                "deck_sleep",
                                "deck_spend",
                                "deck_state",
                                "frontpage_record",
                                "help",
                                "tools",
                            ]
                            .into_iter()
                            .map(MontyObject::string),
                        )),
                        "tools" => {
                            let query = first_arg(&args, "query").and_then(|q| q.as_str());
                            let specs = deck_tool_specs(&self.registry, self.session).await;
                            ResumeValue::Return(MontyObject::list(
                                specs
                                    .iter()
                                    .map(signature)
                                    .filter(|line| query.is_none_or(|q| line.contains(q)))
                                    .map(MontyObject::string),
                            ))
                        }
                        "help" => match first_arg(&args, "name").and_then(|q| q.as_str()) {
                            Some(name) => {
                                let specs = deck_tool_specs(&self.registry, self.session).await;
                                match find_session_tool(&specs, name) {
                                    Some(spec) => {
                                        ResumeValue::Return(MontyObject::string(help(spec)))
                                    }
                                    None => ResumeValue::Error(MontyException::new(
                                        ExcType::ValueError,
                                        Some(format!("help: unknown tool {name:?}")),
                                    )),
                                }
                            }
                            None => ResumeValue::Error(MontyException::new(
                                ExcType::TypeError,
                                Some("help(name: str) takes one string argument".into()),
                            )),
                        },
                        blocked if is_blocked_deck_tool(blocked) => {
                            ResumeValue::Error(MontyException::new(
                                ExcType::RuntimeError,
                                Some(format!(
                                    "tool `{blocked}` cannot be called from inside a Deck script (re-entrant or direct-only)"
                                )),
                            ))
                        }
                        _ => {
                            let specs = deck_tool_specs(&self.registry, self.session).await;
                            match find_session_tool(&specs, &function_name) {
                                Some(spec) => {
                                    inner_seq += 1;
                                    effects.tool_calls += 1;
                                    let call_id = format!("{turn_tag}.{inner_seq}");
                                    let merged = merge_args(spec, &args);
                                    pending.insert(
                                        fid,
                                        PendingTool {
                                            seq: inner_seq,
                                            id: call_id,
                                            name: spec.name.clone(),
                                            args: merged,
                                        },
                                    );
                                    ResumeValue::Future
                                }
                                None => ResumeValue::NotFound,
                            }
                        }
                    };
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(DECK_TURN_CANCELLED.into()),
                        res = checkout.resume(answer, &mut print_cb) => res.map_err(format_pool_err)?,
                    }
                }
                TurnEvent::ResolveFutures {
                    pending_call_ids, ..
                } => {
                    let mut calls: Vec<(u32, PendingTool)> = pending_call_ids
                        .iter()
                        .filter_map(|id| pending.remove(id).map(|c| (*id, c)))
                        .collect();
                    calls.sort_unstable_by_key(|(_, c)| c.seq);

                    let registry = self.registry.clone();
                    let session = self.session;
                    let is_dry_run = turn_cx.dry_run;
                    let invoke_fut = join_all(calls.iter().map(|(_, c)| {
                        let reg = registry.clone();
                        async move {
                            if is_dry_run && is_dry_run_stubbed_tool(&c.name) {
                                return stub_dry_run_tool_output(&c.name, &c.args);
                            }
                            reg.ask(Invoke(ToolCall {
                                id: c.id.clone(),
                                name: c.name.clone(),
                                args: c.args.clone(),
                                session,
                                quiet: false,
                            }))
                            .send()
                            .await
                            .unwrap_or_else(|e| ToolOutput::err(format!("tool registry: {e}")))
                        }
                    }));
                    let outs = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(DECK_TURN_CANCELLED.into()),
                        outs = invoke_fut => outs,
                    };

                    let mut results = Vec::with_capacity(calls.len());
                    for ((fid, call), out) in calls.into_iter().zip(outs) {
                        results.push((fid, tool_result(&call.name, out)));
                    }
                    for id in pending_call_ids {
                        if !results.iter().any(|(fid, _)| *fid == id) {
                            results.push((
                                id,
                                ResumeValue::Error(MontyException::new(
                                    ExcType::RuntimeError,
                                    Some("unknown pending call".into()),
                                )),
                            ));
                        }
                    }
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(DECK_TURN_CANCELLED.into()),
                        res = checkout.resume_futures(results, &mut print_cb) => res.map_err(format_pool_err)?,
                    }
                }
                TurnEvent::OsCall {
                    system_sleep: Some(delay),
                    ..
                } => {
                    // Clamp any direct time.sleep/asyncio.sleep inside one turn to 5s; scripts
                    // should use cooperative `deck_sleep(seconds)` for cadence between steps.
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(DECK_TURN_CANCELLED.into()),
                        _ = tokio::time::sleep(delay.min(std::time::Duration::from_secs(5))) => {}
                    }
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(DECK_TURN_CANCELLED.into()),
                        res = checkout.resume(ResumeValue::Return(MontyObject::none()), &mut print_cb) => {
                            res.map_err(format_pool_err)?
                        }
                    }
                }
                TurnEvent::OsCall {
                    function_name,
                    args,
                    ..
                } => {
                    let mounted = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(DECK_TURN_CANCELLED.into()),
                        res = checkout.resume_from_mounts(&mut print_cb) => res.map_err(format_pool_err)?,
                    };
                    match mounted {
                        Some(next) => next,
                        None => tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return Err(DECK_TURN_CANCELLED.into()),
                            res = checkout.resume(os_answer(&function_name, &args), &mut print_cb) => {
                                res.map_err(format_pool_err)?
                            }
                        },
                    }
                }
            };
        };

        let mut return_value = from_monty(result_obj.as_ref());
        tools::secrets::redact_value(&mut return_value);
        let raw_stdout = std::mem::take(&mut *stdout_buf.lock());
        effects.stdout = tools::secrets::redact(&raw_stdout).into_owned();
        Ok(TurnOutcome {
            return_value,
            effects,
        })
    }
}

fn first_arg<'a>(args: &'a CallArgs, name: &str) -> Option<monty_types::ObjectRef<'a>> {
    args.arg(0).or_else(|| args.kwarg(name))
}

fn handle_deck_emit(
    args: &CallArgs,
    effects: &mut TurnEffects,
    on_emit: &mut (dyn FnMut(&EmittedPayload) + Send),
) -> ResumeValue {
    if effects.emits.len() >= MAX_EMITS_PER_TURN {
        return ResumeValue::Error(MontyException::new(
            ExcType::ValueError,
            Some(format!(
                "deck_emit per-turn cap ({MAX_EMITS_PER_TURN}) exceeded"
            )),
        ));
    }
    let Some(data_ref) = first_arg(args, "data") else {
        return ResumeValue::Error(MontyException::new(
            ExcType::TypeError,
            Some("deck_emit(data, durable=False, section=None) requires data".into()),
        ));
    };
    let mut data = from_monty(data_ref);
    tools::secrets::redact_value(&mut data);

    let durable = args
        .arg(1)
        .or_else(|| args.kwarg("durable"))
        .map(from_monty)
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let raw_section = args
        .arg(2)
        .or_else(|| args.kwarg("section"))
        .and_then(|s| s.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty());
    let section = match raw_section {
        Some(s) => {
            let redacted = tools::secrets::redact(&s).into_owned();
            if redacted.len() > MAX_SECTION_NAME_BYTES {
                return ResumeValue::Error(MontyException::new(
                    ExcType::ValueError,
                    Some(format!(
                        "deck_emit section ({} bytes) exceeds cap ({MAX_SECTION_NAME_BYTES} bytes)",
                        redacted.len()
                    )),
                ));
            }
            Some(redacted)
        }
        None => None,
    };

    let max_bytes = if durable {
        MAX_SNAPSHOT_BYTES
    } else {
        MAX_LIVE_FRAME_BYTES
    };
    let encoded_len = serde_json::to_vec(&data)
        .map(|b| b.len())
        .unwrap_or(usize::MAX);
    if encoded_len > max_bytes {
        return ResumeValue::Error(MontyException::new(
            ExcType::ValueError,
            Some(format!(
                "deck_emit payload ({encoded_len} bytes) exceeds limit ({max_bytes} bytes)"
            )),
        ));
    }

    let payload = EmittedPayload {
        data,
        durable,
        section,
    };
    on_emit(&payload);
    effects.emits.push(payload);
    ResumeValue::Return(MontyObject::none())
}

fn handle_deck_checkpoint(args: &CallArgs, effects: &mut TurnEffects) -> ResumeValue {
    let Some(state_ref) = first_arg(args, "state") else {
        return ResumeValue::Error(MontyException::new(
            ExcType::TypeError,
            Some("deck_checkpoint(state) requires state".into()),
        ));
    };
    let mut state = from_monty(state_ref);
    tools::secrets::redact_value(&mut state);
    let encoded_len = serde_json::to_vec(&state)
        .map(|b| b.len())
        .unwrap_or(usize::MAX);
    if encoded_len > MAX_SNAPSHOT_BYTES {
        return ResumeValue::Error(MontyException::new(
            ExcType::ValueError,
            Some(format!(
                "deck_checkpoint state ({encoded_len} bytes) exceeds limit ({MAX_SNAPSHOT_BYTES} bytes)"
            )),
        ));
    }
    effects.checkpoint_state = Some(state);
    ResumeValue::Return(MontyObject::none())
}

fn handle_deck_sleep(args: &CallArgs, effects: &mut TurnEffects) -> ResumeValue {
    let Some(arg) = first_arg(args, "seconds") else {
        return ResumeValue::Error(MontyException::new(
            ExcType::TypeError,
            Some("deck_sleep(seconds) requires one numeric argument".into()),
        ));
    };
    let val = from_monty(arg);
    let secs = match &val {
        Value::Number(n) => match n.as_f64() {
            Some(f) => f,
            None => {
                return ResumeValue::Error(MontyException::new(
                    ExcType::ValueError,
                    Some("deck_sleep(seconds) requires a finite numeric value".into()),
                ));
            }
        },
        _ => {
            return ResumeValue::Error(MontyException::new(
                ExcType::TypeError,
                Some(
                    "deck_sleep(seconds) requires a finite int or float (not bool/str/None)".into(),
                ),
            ));
        }
    };
    if !secs.is_finite() || secs < 0.0 {
        return ResumeValue::Error(MontyException::new(
            ExcType::ValueError,
            Some("deck_sleep(seconds) requires a non-negative finite number".into()),
        ));
    }
    effects.next_sleep_secs = Some(secs.clamp(MIN_SLEEP_SECS, MAX_SLEEP_SECS));
    ResumeValue::Return(MontyObject::none())
}

fn handle_deck_metric(args: &CallArgs, effects: &mut TurnEffects) -> ResumeValue {
    if effects.metrics.len() >= MAX_METRICS_PER_TURN {
        return ResumeValue::Error(MontyException::new(
            ExcType::ValueError,
            Some(format!(
                "deck_metric per-turn cap ({MAX_METRICS_PER_TURN}) exceeded"
            )),
        ));
    }
    let Some(name_ref) = first_arg(args, "name") else {
        return ResumeValue::Error(MontyException::new(
            ExcType::TypeError,
            Some("deck_metric(name, value, meta=None) requires name".into()),
        ));
    };
    let Some(raw_name) = name_ref.as_str() else {
        return ResumeValue::Error(MontyException::new(
            ExcType::TypeError,
            Some("deck_metric name must be a str".into()),
        ));
    };
    let name = tools::secrets::redact(raw_name).into_owned();
    if name.trim() != name || !is_safe_metric_name(&name) {
        return ResumeValue::Error(MontyException::new(
            ExcType::ValueError,
            Some(format!(
                "deck_metric name {name:?} must be 1..=64 ASCII chars [A-Za-z0-9_.:/-]"
            )),
        ));
    }

    let Some(val_ref) = args.arg(1).or_else(|| args.kwarg("value")) else {
        return ResumeValue::Error(MontyException::new(
            ExcType::TypeError,
            Some("deck_metric(name, value, meta=None) requires value".into()),
        ));
    };
    let value = if let Some(b) = val_ref.as_bool() {
        MetricValue::Bool(b)
    } else if let Some(i) = val_ref.as_int() {
        let f = i as f64;
        if !f.is_finite() {
            return ResumeValue::Error(MontyException::new(
                ExcType::ValueError,
                Some("deck_metric value must be finite".into()),
            ));
        }
        MetricValue::Number(f).normalized()
    } else if val_ref.type_name() == "float" {
        match val_ref.as_float() {
            Some(f) if f.is_finite() => MetricValue::Number(f).normalized(),
            _ => {
                return ResumeValue::Error(MontyException::new(
                    ExcType::ValueError,
                    Some("deck_metric float value must be finite (NaN/Inf forbidden)".into()),
                ));
            }
        }
    } else {
        return ResumeValue::Error(MontyException::new(
            ExcType::TypeError,
            Some("deck_metric value must be a finite int, float, or bool".into()),
        ));
    };

    let meta = match args.arg(2).or_else(|| args.kwarg("meta")) {
        Some(m) if m.type_name() != "NoneType" => {
            let mut v = from_monty(m);
            tools::secrets::redact_value(&mut v);
            let encoded_len = serde_json::to_vec(&v)
                .map(|b| b.len())
                .unwrap_or(usize::MAX);
            if encoded_len > MAX_METRIC_META_BYTES {
                return ResumeValue::Error(MontyException::new(
                    ExcType::ValueError,
                    Some(format!(
                        "deck_metric meta ({encoded_len} bytes) exceeds cap ({MAX_METRIC_META_BYTES} bytes)"
                    )),
                ));
            }
            Some(v)
        }
        _ => None,
    };

    effects.metrics.push(MetricSample {
        name,
        value,
        meta,
        observed_at_ms: chrono::Utc::now().timestamp_millis(),
    });
    ResumeValue::Return(MontyObject::none())
}

async fn handle_deck_spend(session: SessionId) -> ResumeValue {
    let spend = if let Ok(Some(agents)) =
        kameo::actor::ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
    {
        match agents
            .ask(agent::QueryDeckInvokeSpend { session })
            .await
        {
            Ok(s) => s,
            Err(e) => {
                return ResumeValue::Error(MontyException::new(
                    ExcType::RuntimeError,
                    Some(format!("deck_spend: {e}")),
                ));
            }
        }
    } else {
        let (day, _) = agent::local_day_bounds();
        let limits = tools::seat::deck_invoke_limits(session);
        agent::DeckInvokeSpend {
            day,
            usd: 0.0,
            calls: 0,
            cap_usd: limits.invoke_usd_per_day,
            cap_calls: limits.invoke_calls_per_day,
        }
    };
    let val = serde_json::json!({
        "day": spend.day,
        "usd": spend.usd,
        "calls": spend.calls,
        "cap_usd": spend.cap_usd,
        "cap_calls": spend.cap_calls,
    });
    ResumeValue::Return(to_monty(&val))
}

async fn handle_frontpage_record(
    args: &CallArgs,
    session: SessionId,
    turn_cx: &TurnContext,
) -> ResumeValue {
    let items_val = args
        .arg(0)
        .or_else(|| args.kwarg("items"))
        .map(from_monty)
        .unwrap_or(Value::Null);
    let edition_val = args
        .arg(1)
        .or_else(|| args.kwarg("edition"))
        .map(from_monty)
        .unwrap_or(Value::Null);

    let mut payload = serde_json::json!({
        "items": items_val,
        "edition": edition_val,
    });
    tools::secrets::redact_value(&mut payload);
    let raw_bytes = serde_json::to_vec(&payload)
        .map(|b| b.len())
        .unwrap_or(usize::MAX);
    if raw_bytes > crate::frontpage::MAX_FRONTPAGE_RECORD_BYTES {
        return ResumeValue::Error(MontyException::new(
            ExcType::ValueError,
            Some(format!(
                "frontpage_record payload ({raw_bytes} bytes) exceeds cap ({} bytes)",
                crate::frontpage::MAX_FRONTPAGE_RECORD_BYTES
            )),
        ));
    }

    let items: Vec<crate::frontpage::RecordItemInput> = match &payload["items"] {
        Value::Null => Vec::new(),
        v => match serde_json::from_value(v.clone()) {
            Ok(list) => list,
            Err(e) => {
                return ResumeValue::Error(MontyException::new(
                    ExcType::ValueError,
                    Some(format!("frontpage_record invalid items: {e}")),
                ));
            }
        },
    };
    let edition: Option<crate::frontpage::RecordEditionInput> = match &payload["edition"] {
        Value::Null => None,
        v => match serde_json::from_value(v.clone()) {
            Ok(ed) => Some(ed),
            Err(e) => {
                return ResumeValue::Error(MontyException::new(
                    ExcType::ValueError,
                    Some(format!("frontpage_record invalid edition: {e}")),
                ));
            }
        },
    };

    let Some(deck_id) = turn_cx.deck_id.as_deref() else {
        return ResumeValue::Error(MontyException::new(
            ExcType::RuntimeError,
            Some("frontpage_record requires a deck context".into()),
        ));
    };

    if turn_cx.dry_run {
        // Validate grammar & links without writing to SQLite during `deck_script_check`.
        if let Some(owner_deck) = tools::seat::deck_for_session(session)
            && owner_deck != deck_id
        {
            return ResumeValue::Error(MontyException::new(
                ExcType::RuntimeError,
                Some(format!(
                    "frontpage_record may only be called by deck `{deck_id}`'s own session"
                )),
            ));
        }
        let receipt = serde_json::json!({
            "items_recorded": items.len(),
            "edition_recorded": edition.as_ref().map(|e| e.n),
        });
        return ResumeValue::Return(to_monty(&receipt));
    }

    let Some(store) = turn_cx.store.as_ref() else {
        return ResumeValue::Error(MontyException::new(
            ExcType::RuntimeError,
            Some("frontpage_record store unavailable".into()),
        ));
    };

    match crate::frontpage::record_frontpage(
        store.pool(),
        deck_id,
        Some(session),
        &items,
        edition.as_ref(),
        raw_bytes,
    )
    .await
    {
        Ok(receipt) => {
            let val = serde_json::to_value(&receipt).unwrap_or(Value::Null);
            ResumeValue::Return(to_monty(&val))
        }
        Err(e) => ResumeValue::Error(MontyException::new(
            ExcType::ValueError,
            Some(format!("frontpage_record: {e}")),
        )),
    }
}

fn merge_effects(dst: &mut TurnEffects, src: TurnEffects) {
    dst.emits.extend(src.emits);
    dst.metrics.extend(src.metrics);
    if src.checkpoint_state.is_some() {
        dst.checkpoint_state = src.checkpoint_state;
    }
    if src.next_sleep_secs.is_some() {
        dst.next_sleep_secs = src.next_sleep_secs;
    }
    if !src.stdout.is_empty() {
        if !dst.stdout.is_empty() {
            dst.stdout.push('\n');
        }
        dst.stdout.push_str(&src.stdout);
    }
    dst.tool_calls += src.tool_calls;
}

fn format_pool_err(e: PoolError) -> DriveError {
    match e {
        PoolError::Typing(diag) => DriveError::Typing(tools::secrets::redact(&diag).into_owned()),
        other => {
            let raw = format!("{other}");
            DriveError::Other(tools::secrets::redact(&raw).into_owned())
        }
    }
}

/// Tools that incur billed model calls and MUST be stubbed during `deck_script_check` dry runs.
fn is_dry_run_stubbed_tool(name: &str) -> bool {
    matches!(name, "invoke" | "spawn_subagent" | "consult" | "advise")
}

/// Produce a fast, schema-valid stub [`ToolOutput`] during `deck_script_check` so dry-run checks
/// never trigger billed LLM calls, wait on network providers, or mutate daily spend / backoff state.
fn stub_dry_run_tool_output(name: &str, args: &Value) -> ToolOutput {
    if name == "invoke" {
        let first_ref = args
            .get("items")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|it| it.get("ref"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let value = match args.get("schema") {
            Some(schema) if schema.is_object() => {
                synthesize_stub_from_schema(schema, first_ref.as_deref(), None, 0)
            }
            _ => Value::String("dry-run stub".to_owned()),
        };
        let text = match &value {
            Value::String(s) => s.clone(),
            other => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_owned()),
        };
        return ToolOutput {
            structured: Some(value),
            ..ToolOutput::ok(text)
        };
    }
    let val = serde_json::json!({ "dry_run": true, "stubbed_tool": name });
    ToolOutput {
        structured: Some(val),
        ..ToolOutput::ok(format!("dry-run stub for {name}"))
    }
}

fn synthesize_stub_from_schema(
    schema: &Value,
    hint_ref: Option<&str>,
    field_name: Option<&str>,
    depth: usize,
) -> Value {
    if depth > 8 {
        return Value::Null;
    }
    if let Some(en) = schema.get("enum").and_then(Value::as_array)
        && let Some(first) = en.first()
    {
        return first.clone();
    }
    if let Some(c) = schema.get("const") {
        return c.clone();
    }
    let primary_type = match schema.get("type") {
        Some(Value::String(s)) => Some(s.as_str()),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null")
            .or_else(|| arr.first().and_then(Value::as_str)),
        _ => None,
    };
    match primary_type {
        Some("object") => {
            let mut map = serde_json::Map::new();
            let props = schema.get("properties").and_then(Value::as_object);
            if let Some(req) = schema.get("required").and_then(Value::as_array) {
                for key in req.iter().filter_map(Value::as_str) {
                    let child_schema = props
                        .and_then(|p| p.get(key))
                        .unwrap_or(&Value::Null);
                    map.insert(
                        key.to_owned(),
                        synthesize_stub_from_schema(child_schema, hint_ref, Some(key), depth + 1),
                    );
                }
            }
            Value::Object(map)
        }
        Some("array") => {
            let min_items = schema
                .get("minItems")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(2) as usize;
            let item_schema = schema.get("items").unwrap_or(&Value::Null);
            let mut arr = Vec::with_capacity(min_items);
            for _ in 0..min_items {
                arr.push(synthesize_stub_from_schema(
                    item_schema,
                    hint_ref,
                    field_name,
                    depth + 1,
                ));
            }
            Value::Array(arr)
        }
        Some("string") => {
            if matches!(field_name, Some("refs" | "items" | "briefs" | "ref"))
                && let Some(r) = hint_ref
            {
                return Value::String(r.to_owned());
            }
            let min_len = schema
                .get("minLength")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let mut s = "dry-run".to_owned();
            while s.len() < min_len {
                s.push('x');
            }
            if let Some(max_len) = schema.get("maxLength").and_then(Value::as_u64) {
                s.truncate(max_len as usize);
            }
            Value::String(s)
        }
        Some("integer") => {
            let v = schema
                .get("minimum")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            Value::Number(v.into())
        }
        Some("number") => {
            let v = schema
                .get("minimum")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            serde_json::Number::from_f64(v)
                .map(Value::Number)
                .unwrap_or_else(|| Value::Number(0.into()))
        }
        Some("boolean") => Value::Bool(false),
        _ => Value::Null,
    }
}

/// Ensure identifier helper is linked so scripts match `agent::repl` naming identically.
pub fn deck_tool_ident(name: &str) -> String {
    sanitize_ident(name)
}
