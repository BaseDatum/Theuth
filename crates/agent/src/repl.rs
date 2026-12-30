//! Persistent Python runtime over monty-pool: bridge, inventory, persistence (design doc 08).
//!
//! One [`Repl`] per live turn owns a `Checkout`; every registered tool is an
//! `async` function inside the sandbox, routed through the registry's
//! `Invoke` (policy, approvals) exactly like a direct call. The heap is
//! dumped after every cell to `<data_dir>/runtime/<session>.monty` and
//! restored on the next open.
//!
//! The system runtime index is rebuilt at turn start. Successful server adds
//! also return the caller's live Python signatures, for use later in that turn;
//! `tools()` and `help()` always query the session-filtered live registry.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

use futures::future::join_all;
use kameo::actor::ActorRef;
#[cfg(any(target_os = "ios", feature = "inproc-monty"))]
mod inproc;

#[cfg(any(target_os = "ios", feature = "inproc-monty"))]
use inproc::{InProcCheckout as Checkout, InProcPool as Pool};
#[cfg(any(target_os = "ios", feature = "inproc-monty"))]
pub use inproc::{
    InProcCheckout as MontyCheckout, InProcPool as MontyPool, MountSpec, MountSpecMode, OnPrint,
    PoolError, PrintFuture, ReplConfig, ResumeValue, TurnEvent, on_print_sync,
};
#[cfg(not(any(target_os = "ios", feature = "inproc-monty")))]
pub use monty_pool::{
    Checkout as MontyCheckout, MountSpec, MountSpecMode, OnPrint, Pool as MontyPool, PoolError,
    PrintFuture, ReplConfig, ResumeValue, TurnEvent, on_print_sync,
};
#[cfg(not(any(target_os = "ios", feature = "inproc-monty")))]
use monty_pool::{Checkout, Pool, PoolConfig};
use monty_types::{
    CallArgs, ExcType, MontyException, MontyObject, NameLookupResult, ObjectRef, OsPolicy,
    ResourceLimits, SandboxTimeZone, SleepMode,
    unstable::{self, MontyNode},
};
use parking_lot::Mutex;
use platform::files::write_atomic;
use regex::Regex;
use runtime::{SessionId, TurnId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tools::{Invoke, ListTools, Risk, ToolOutput, ToolRegistry, ToolSpec};

use crate::AgentEvent;
use crate::advisor;
use crate::endless::Endless;
use crate::loop_::{CellPermit, CellRunning, endless_tools};
use crate::status;
use crate::todo::{self, Todo};

/// Tool name.
pub const NAME: &str = "python";
/// Cap on stdout and on the result repr in a cell result (design doc 08 §3.3).
pub const RUN_OUTPUT_CHARS: usize = 8_000;
/// Sandbox heap limit (08 §4.5).
pub const MAX_MEMORY: usize = 512 << 20;
/// Restore cap (131 D6): a saved heap above this is set aside as `.stale` at
/// the next open instead of restored. Dumping copies the heap, so a dump
/// whose size nears `MAX_MEMORY / 2` kills the worker; the cap sits well
/// below. Unmeasured default (the largest healthy dump seen was 46 MB, the
/// failing one 168 MB).
pub const DUMP_HARD_BYTES: u64 = 64 << 20;
/// Early warning (131 D6): a dump above this adds a footer once per turn
/// telling the model to `del` or spill the large bindings.
pub const DUMP_SOFT_BYTES: u64 = DUMP_HARD_BYTES / 2;
/// Pool-side hard deadline per protocol turn (08 §4.5).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Host calls the pool services per checkout (08 §4.5).
const MAX_SUSPENSIONS: usize = 100_000;
/// Longest single `time.sleep`/`asyncio.sleep`; the worker clamps longer delays
/// (`SleepMode::System`), the host waits. No runtime config section exists to
/// slot this into, so a constant like the limits above.
const MAX_SLEEP: Duration = Duration::from_secs(300);
/// Cumulative sleep per checkout (one turn, like `MAX_SUSPENSIONS`); the pool
/// rejects the sleep that would exceed it with an uncatchable `TimeoutError`,
/// so a sleeping loop cannot hang a session (`ResourceLimits::max_total_sleep`).
const MAX_TOTAL_SLEEP: Duration = Duration::from_secs(600);
/// Head / tail kept when output exceeds [`RUN_OUTPUT_CHARS`].
const HEAD_CHARS: usize = 6_000;
const TAIL_CHARS: usize = 2_000;
/// Characters of an inner tool output shown in [`AgentEvent::ToolCallFinished`].
const DISPLAY_CHARS: usize = 2_000;
/// Summary length in a signature line.
const SUMMARY_CHARS: usize = 140;

const DESCRIPTION: &str = "Run Python in your persistent runtime - your working memory. Globals, functions and \
imports persist across calls and across sessions. Tools are async functions named as listed under \
\"Runtime\" in the system prompt; bind every result to a name (`src = await read_file(path=\"x.rs\")`) and \
work on it in Python; run several at once with `await asyncio.gather(a(), b())`. The value of the last \
expression is returned; stdout is returned too, capped - print only what you need to decide the next \
step, never a whole file or result. `tools(query)` lists tools, `help(name)` shows one tool's full \
parameters and description, `bindings()` lists your persisted globals, and `unbind(*names)` removes \
persisted globals you no longer need (returning those removed; unknown names are ignored) to free \
runtime memory. `/cwd` is the working directory (read-only); write files with `write_file()`.";

pub(crate) const RUNTIME_BLOCK: &str = "## Runtime
`python` runs a sandboxed Python 3.14 subset (Monty): no third-party packages, no
generators, no class inheritance; stdlib: json re math datetime time random copy collections
itertools functools dataclasses pathlib base64 hashlib decimal bisect csv tomllib os.path
fnmatch annotationlib asyncio(gather, sleep). State persists, except
names starting with `_`, which do not carry across cells. Imports and variables persist
across cells; a cell is type-checked before it runs and, if it fails, nothing ran and
nothing is lost. `asyncio.gather` takes positional awaitables only - no `return_exceptions=`
or other keyword arguments (monty limitation); to tolerate individual failures wrap each call
in an `async def` that try/excepts. A cell that raises before awaiting a tool future leaves
that call un-run. `shell()` returns the output when
the command finishes within a few seconds, otherwise `{\"job\": id, \"log\": path}`; the
result arrives later as <job_result>, the way a timer's message arrives as <reminder>. A PTY
job whose screen stops changing for a minute wakes you with <job_idle> and the screen: the
program is likely waiting on you. Waiting for something? Prefer `remind_me_in(seconds, message)`:
it returns immediately, the session is free, and your message comes back as a <reminder> input
when the timer fires. `asyncio.sleep` is for sub-minute pauses inside one cell.

The runtime is your working memory; the conversation is for decisions. Every tool call
is an `await` expression - bind its result to a name (`src = await read_file(path=\"x.rs\")`)
and work on it in Python: slice, filter, regex, count, diff. `read_file()` returns a header
line (`[read_file <path>: N lines, B bytes, @<id>; …]`) then `N<tab>text` lines; pass
`numbers=False` when you want the file's raw text. `@<id>` names that read's snapshot: line
refs take it (`path#L40-L52@<id>` in `move_text`, `copy_text`, `clip`; `L40-L52@<id>` in
`indent` and `edit(range=...)`), so text is moved, copied or re-indented without retyping it.
Print only what you need to decide the next step, never a whole file or a whole result;
the full value stays in the variable and survives compaction and restart. Use Python for
loops, conditions and parsing; use `shell()` to run programs, not to write shell programs.
Discover a tool's full parameters with `help(name)` - the index below is names and
signatures only. `bindings()` lists every persisted global with its type and length, and
`unbind(*names)` removes persisted globals you no longer need (returning the names removed;
unknown names are ignored) to free heap memory; a cell result only footers the names that cell
bound or changed. The tools defined directly
for you are awaitable here too, by the same name, except `python`, `advise`, `consult`, `trim` and `pin`.

Runtime functions (NOT direct tools — call each as `r = await name(...)` inside `python`; all `async`):
";

/// Arguments of the `python` tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct PythonArgs {
    /// Python source to run in the persistent runtime.
    pub code: String,
}

/// Spec of the loop-local `python` tool.
pub fn spec() -> ToolSpec {
    ToolSpec {
        name: NAME.into(),
        description: DESCRIPTION.into(),
        schema: serde_json::to_value(schemars::schema_for!(PythonArgs)).unwrap_or_default(),
        risk: Risk::ReadOnly,
        direct: true,
        returns: "str".to_owned(),
    }
}

/// Direct tools a cell cannot await: the runtime itself, the advisor's
/// tools (which run on the loop and wait on another session), and the
/// loop-local context-mark tools (`trim`/`pin`). Named in [`RUNTIME_BLOCK`];
/// the type check's "not defined" for them says so.
pub const DIRECT_ONLY: [&str; 5] = [
    NAME,
    advisor::advise::NAME,
    advisor::consult::NAME,
    crate::context_marks::TRIM,
    crate::context_marks::PIN,
];

/// Builtin tool group gated by `agent.subagents.max_depth` (`tools::builtins::CATEGORIES`).
pub(crate) const SUBAGENTS_GROUP: &str = "subagents";

/// Whether `name` belongs to the `"subagents"` builtin tool group
/// (`spawn_subagent`, `stop_subagent`, `list_models`).
pub(crate) fn is_subagent_tool(name: &str) -> bool {
    tools::builtins::category_of(name) == SUBAGENTS_GROUP
}

/// Remove every tool in the `"subagents"` builtin group from `specs`.
pub(crate) fn filter_subagent_specs(specs: &mut Vec<ToolSpec>) {
    specs.retain(|s| !is_subagent_tool(&s.name));
}

/// Depth-limit marker for [`RunCx::spawn_limit`], derived from [`crate::supervisor::can_spawn`]:
/// `None` when the session may spawn, `Some(max_depth)` when it is at/above the limit.
pub(crate) fn spawn_limit(depth: u8, kind: crate::SessionKind, max_depth: u8) -> Option<u8> {
    (!crate::supervisor::can_spawn(depth, kind, max_depth)).then_some(max_depth)
}

/// Clear refusal shown when a session at `agent.subagents.max_depth` calls a
/// filtered subagent-group tool inside Python.
pub(crate) fn subagent_unavailable(name: &str, max_depth: u8) -> String {
    format!(
        "{name} is unavailable: this session is at the subagent depth limit (agent.subagents.max_depth = {max_depth})"
    )
}

/// Everything a cell needs from the turn.
#[derive(Clone)]
pub struct RunCx {
    /// Owning session.
    pub session: SessionId,
    /// Turn the cells run in.
    pub turn: TurnId,
    /// Event bus.
    pub rt: runtime::Runtime,
    /// Tool registry (`ListTools`, `Invoke`).
    pub registry: ActorRef<ToolRegistry>,
    /// `<data_dir>/spill`; `<spill_dir>/<session>` is mounted at `/spill`.
    pub spill_dir: PathBuf,
    /// Mounted read-only at `/cwd`.
    pub cwd: PathBuf,
    /// 50 §8: the turn's execution bound as the cell counts itself; `None`
    /// for a turn that holds no permit (opened by a human or the harness).
    pub(crate) permit: Option<CellPermit>,
    /// The loop-local direct tools of the turn a cell may await (`todo`,
    /// the endless tools): not in the registry, answered by [`Repl`] itself.
    pub(crate) local: Vec<ToolSpec>,
    /// The endless service behind `zoom`/`recall`/`date` in `local`.
    pub(crate) endless: Option<Endless>,
    /// `Some(max_depth)` when this session cannot spawn (`!supervisor::can_spawn`);
    /// omits the `"subagents"` builtin group from stubs and `tools()`, and refuses
    /// calls to them with a clear depth-limit message.
    pub(crate) spawn_limit: Option<u8>,
}

#[cfg(feature = "test-support")]
impl RunCx {
    /// A cell context for dependent crates' integration tests, without loop-local tools.
    pub fn for_test(
        rt: runtime::Runtime,
        registry: ActorRef<ToolRegistry>,
        session: SessionId,
    ) -> Self {
        Self {
            session,
            turn: TurnId::new(),
            spill_dir: rt.data_dir.join("spill"),
            cwd: rt.data_dir.clone(),
            rt,
            registry,
            permit: None,
            local: Vec::new(),
            endless: None,
            spawn_limit: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Pool
// ---------------------------------------------------------------------------

/// Python workers harness-wide (08 §9): a turn holds one from its first cell
/// to its end, so this bounds concurrently *executing* turns, independent of
/// the per-tree child caps (01 §2.6). Lazy: `min_processes` stays 0 so boot
/// never blocks spawning a subprocess before the first cell runs.
pub const REPL_POOL_MAX: usize = 48;

/// Start the worker pool on `worker`, spawned as `<worker> subprocess`. In
/// production that is this binary (`t subprocess`, 08 §9), so nothing has
/// to be installed. `None` (with one `warn!`) when the pool fails to start:
/// the runtime is off for the process.
#[cfg(not(any(target_os = "ios", feature = "inproc-monty")))]
pub async fn open_pool(worker: &Path, max_processes: usize) -> Option<Arc<MontyPool>> {
    let mut pool = PoolConfig::subprocess(worker);
    pool.min_processes = 0;
    pool.max_processes = max_processes.max(1);
    pool.request_timeout = Some(REQUEST_TIMEOUT);
    pool.max_checkouts_per_worker = Some(100);
    match Pool::new(pool).await {
        Ok(p) => {
            tracing::info!("python runtime on: {} subprocess", worker.display());
            Some(Arc::new(p))
        }
        Err(e) => {
            tracing::warn!("worker pool failed to start ({e}); python runtime disabled");
            None
        }
    }
}

/// Start an in-process Monty Python worker pool with up to `max_workers`
/// dedicated OS threads (used on iOS and under `--features inproc-monty`).
#[cfg(any(target_os = "ios", feature = "inproc-monty"))]
pub fn open_inproc_pool(max_workers: usize) -> Arc<MontyPool> {
    let cap = max_workers.max(1);
    tracing::info!("python runtime on: in-process pool ({cap} workers)");
    Arc::new(MontyPool::new(cap))
}

/// Start the platform-appropriate Monty pool (in-process on iOS/`inproc-monty`,
/// subprocess worker using the current binary otherwise).
pub async fn open_default_pool(max_workers: usize) -> Option<Arc<MontyPool>> {
    #[cfg(any(target_os = "ios", feature = "inproc-monty"))]
    {
        Some(open_inproc_pool(max_workers))
    }
    #[cfg(not(any(target_os = "ios", feature = "inproc-monty")))]
    {
        let exe = std::env::current_exe().ok()?;
        open_pool(&exe, max_workers).await
    }
}

const STUBS_BEGIN: &str = "# --- theuth-stubs-begin ---\n";
const STUBS_END: &str = "# --- theuth-stubs-end ---\n";
const REDECLARE_BEGIN: &str = "# --- theuth-redeclare-begin ---\n";
const REDECLARE_END: &str = "# --- theuth-redeclare-end ---\n";

/// Render sentinel-delimited `.pyi` stubs for `specs` plus optional `extra_stubs`
/// so [`rebase_dump_stubs`] can atomically replace the entire managed block on warm restore.
pub fn managed_stubs(specs: &[ToolSpec], extra_stubs: &str) -> String {
    let mut out = String::from(STUBS_BEGIN);
    out.push_str(&stubs(specs));
    if !extra_stubs.is_empty() {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(extra_stubs);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str(STUBS_END);
    out
}

/// Build a session [`ReplConfig`] matching [`Repl::open_with`] (with optional extra `.pyi` stubs
/// appended after the session tool stubs, e.g. for Deck cooperative builtins).
pub fn session_repl_config(specs: &[ToolSpec], extra_stubs: &str, max_memory: usize) -> ReplConfig {
    let type_stubs = managed_stubs(specs, extra_stubs);
    ReplConfig {
        limits: Some(ResourceLimits {
            max_memory: Some(max_memory),
            max_suspensions: MAX_SUSPENSIONS,
            max_total_sleep: Some(MAX_TOTAL_SLEEP),
            ..ResourceLimits::default()
        }),
        type_check: true,
        type_check_stubs: Some(type_stubs),
        // The worker answers `datetime.now()`/`date.today()` itself (beta.2
        // `OsPolicy`); pin its zone to the host's so naive values read as
        // host local time, as the host-answered calls did before.
        os_policy: OsPolicy {
            timezone: SandboxTimeZone::Fixed {
                offset_seconds: chrono::Local::now().offset().local_minus_utc(),
                name: None,
            },
            sleep: SleepMode::System(MAX_SLEEP),
            ..OsPolicy::default()
        },
        ..ReplConfig::default()
    }
}

/// Build read-only `/cwd` and `/spill` mounts matching [`Repl::open_with`] (omitting `/spill`
/// when host paths nest, which Monty forbids).
pub fn session_mounts(cwd: &Path, spill: &Path) -> Vec<MountSpec> {
    let mut mounts = Vec::with_capacity(2);
    let _ = std::fs::create_dir_all(spill);
    let nested = match (std::fs::canonicalize(cwd), std::fs::canonicalize(spill)) {
        (Ok(a), Ok(b)) => a.starts_with(&b) || b.starts_with(&a),
        _ => false,
    };
    let spill_mount = if nested {
        None
    } else {
        Some(("/spill", spill))
    };
    for (virt, host) in std::iter::once(("/cwd", cwd)).chain(spill_mount) {
        match MountSpec::new(virt, host, MountSpecMode::ReadOnly) {
            Ok(m) => mounts.push(m),
            Err(e) => tracing::warn!("mount {virt} → {}: {e}", host.display()),
        }
    }
    mounts
}

/// Query all live tools visible to `session` (builtins, plugins, and configured MCP servers).
pub async fn session_tool_specs(
    registry: &ActorRef<ToolRegistry>,
    session: SessionId,
) -> Vec<ToolSpec> {
    registry
        .ask(ListTools(Some(session)))
        .await
        .unwrap_or_default()
}

/// Find the tool whose sanitised Python identifier matches `ident`.
/// Prefers an exact tool name match; warns and chooses deterministically if
/// multiple distinct tools collide on `sanitize_ident`.
pub fn find_session_tool<'a>(specs: &'a [ToolSpec], ident: &str) -> Option<&'a ToolSpec> {
    if let Some(exact) = specs.iter().find(|s| s.name == ident) {
        return Some(exact);
    }
    let mut matches: Vec<&ToolSpec> = specs
        .iter()
        .filter(|s| sanitize_ident(&s.name) == ident)
        .collect();
    if matches.len() > 1 {
        matches.sort_by(|a, b| a.name.cmp(&b.name));
        let names: Vec<&str> = matches.iter().map(|s| s.name.as_str()).collect();
        tracing::warn!(
            ident,
            ?names,
            chosen = matches[0].name.as_str(),
            "multiple session tools collide on Python identifier"
        );
    }
    matches.first().copied()
}

/// Test-only: a pool on the first python worker that answers a real checkout and
/// feed, so a stale `t`/`monty` on `PATH` (older worker protocol; `Pool::new` does
/// not handshake) is skipped rather than failing the test at its first checkout.
/// Candidates: `$THEUTH_WORKER`, `$THEUTH_MONTY_WORKER`, this build's own `t`
/// (`target/<profile>/t`, beside the test exe's `deps/`), then every `monty` and
/// `t` on `PATH`. `None` (noted on stderr) when none works, so the test skips.
#[cfg(all(
    any(test, feature = "test-support"),
    not(any(target_os = "ios", feature = "inproc-monty"))
))]
pub async fn test_pool(max_processes: usize) -> Option<Arc<Pool>> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for var in ["THEUTH_WORKER", "THEUTH_MONTY_WORKER"] {
        candidates.extend(std::env::var_os(var).map(PathBuf::from));
    }
    // The `t` that `cargo test` built sits in the profile dir: two levels up from the test
    // binary in the old `deps/` layout, deeper in Cargo 1.100's `build/<pkg>/<hash>/out/`
    // (253 row 0.2 pins 1.100.1). Look in every ancestor; the first `t` found wins.
    if let Ok(exe) = std::env::current_exe() {
        candidates.extend(exe.ancestors().skip(1).map(|dir| dir.join("t")));
    }
    if let Some(path) = std::env::var_os("PATH") {
        for name in ["monty", "t"] {
            candidates.extend(std::env::split_paths(&path).map(|d| d.join(name)));
        }
    }
    for worker in candidates.into_iter().filter(|p| p.is_file()) {
        let Some(pool) = open_pool(&worker, max_processes).await else {
            continue;
        };
        let probe = async {
            let mut c = pool.checkout(&ReplConfig::default()).await?;
            let mut quiet = on_print_sync(|_, _| {});
            let fed = c
                .feed("None".to_owned(), Vec::new(), Vec::new(), false, &mut quiet)
                .await;
            let _ = c.finish().await;
            fed.map(|_| ())
        };
        match probe.await {
            Ok(()) => {
                eprintln!("python worker {}", worker.display());
                return Some(pool);
            }
            Err(e) => eprintln!(
                "python worker {} unusable ({e}); build `t` (cargo build -p theuth --bin t) or set THEUTH_WORKER",
                worker.display()
            ),
        }
    }
    eprintln!("no compatible python worker; skipping the scenarios that need one");
    None
}

/// Test-only in-process Monty pool for iOS / `--features inproc-monty`.
#[cfg(all(
    any(test, feature = "test-support"),
    any(target_os = "ios", feature = "inproc-monty")
))]
pub async fn test_pool(max_processes: usize) -> Option<Arc<Pool>> {
    Some(open_inproc_pool(max_processes))
}

/// How long [`monty_sufficient`]'s type check may wait for a worker and answer.
const SUFFICIENT_CHECK: Duration = Duration::from_secs(10);

/// 171 §6.2: whether a user cell's `code` can run on Monty — `Err(reason)` when not.
/// (a) the static scan [`surface::cell::monty_scan`]; (b) Monty's type check on a worker of
/// `pool`, check-only: the code is fed as the body of an `async def` that is never called,
/// so it is parsed and type-checked but nothing of it runs. A missing pool, a busy pool or a
/// worker failure leaves (b) unchecked (fail-open, like the fence checkers).
pub async fn monty_sufficient(pool: Option<&Pool>, code: &str) -> Result<(), String> {
    surface::cell::monty_scan(code)?;
    let Some(pool) = pool else {
        return Ok(());
    };
    let mut wrapped = String::from("async def __theuth_cell_check__():\n");
    for line in code.lines() {
        wrapped.push_str("    ");
        wrapped.push_str(line);
        wrapped.push('\n');
    }
    wrapped.push_str("    pass\n");
    let check = async {
        let cfg = ReplConfig {
            type_check: true,
            ..ReplConfig::default()
        };
        let mut c = pool.checkout(&cfg).await?;
        let mut quiet = on_print_sync(|_, _| {});
        let fed = c
            .feed(wrapped, Vec::new(), Vec::new(), false, &mut quiet)
            .await;
        if let Err(e) = c.finish().await {
            tracing::debug!("monty sufficiency checkout finish: {e}");
        }
        fed.map(|_| ())
    };
    match tokio::time::timeout(SUFFICIENT_CHECK, check).await {
        Ok(Ok(())) => Ok(()),
        // Defining the function ran nothing: a typing or compile error is Monty's "no" —
        // except names an earlier cell bound (the wrapper's one line comes first).
        Ok(Err(PoolError::Typing(why))) => match surface::cell::monty_reason(&why, 1) {
            Some(why) => Err(why),
            None => Ok(()),
        },
        Ok(Err(PoolError::Runtime(e))) => Err(e.to_string()),
        Ok(Err(e)) => {
            tracing::debug!("monty sufficiency check skipped: {e}");
            Ok(())
        }
        Err(_) => {
            tracing::debug!("monty sufficiency check timed out");
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Signatures, stubs, help, prompt block
// ---------------------------------------------------------------------------

/// Registered name → Python identifier (`a-b.c` → `a_b_c`).
pub fn sanitize_ident(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.starts_with(|c: char| c.is_ascii_digit()) {
        s.insert(0, '_');
    }
    s
}

/// One parameter of a tool schema.
struct Param<'a> {
    name: &'a str,
    schema: &'a Value,
    required: bool,
}

/// Parameters in signature order: required in schema order, then the rest sorted by name.
fn params(schema: &Value) -> Vec<Param<'_>> {
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut req: Vec<Param<'_>> = Vec::with_capacity(props.len());
    let mut opt: Vec<Param<'_>> = Vec::new();
    for (name, schema) in props {
        let required = required.contains(&name.as_str());
        let p = Param {
            name,
            schema,
            required,
        };
        if required { req.push(p) } else { opt.push(p) }
    }
    opt.sort_by(|a, b| a.name.cmp(b.name));
    req.extend(opt);
    req
}

/// Parameter names in the order [`stubs`] renders them, so a positional call
/// can be mapped to names (the sensor bridge's `# mcp:` tools).
pub(crate) fn param_order(schema: &Value) -> Vec<String> {
    params(schema).iter().map(|p| p.name.to_owned()).collect()
}

/// JSON Schema → Python type (codemcp `py_type`).
pub(crate) fn py_type(schema: &Value) -> String {
    if let Some(vals) = schema.get("enum").and_then(Value::as_array) {
        let lits: Vec<String> = vals.iter().map(py_literal).collect();
        return format!("Literal[{}]", lits.join(", "));
    }
    if let Some(alts) = schema
        .get("anyOf")
        .or_else(|| schema.get("oneOf"))
        .and_then(Value::as_array)
    {
        let mut seen = Vec::new();
        for t in alts.iter().map(py_type) {
            if !seen.contains(&t) {
                seen.push(t);
            }
        }
        return seen.join(" | ");
    }
    let ty = match schema.get("type") {
        Some(Value::String(t)) => t.as_str(),
        // `type: [T, "null"]` (schemars' nullable form)
        Some(Value::Array(ts)) => {
            let mut parts: Vec<String> = ts
                .iter()
                .filter_map(Value::as_str)
                .map(|t| py_type(&serde_json::json!({ "type": t })))
                .collect();
            parts.dedup();
            return parts.join(" | ");
        }
        _ => return "Any".into(),
    };
    match ty {
        "string" => "str".into(),
        "integer" => "int".into(),
        "number" => "float".into(),
        "boolean" => "bool".into(),
        "null" => "None".into(),
        "array" => format!(
            "list[{}]",
            schema.get("items").map_or_else(|| "Any".into(), py_type)
        ),
        "object" => "dict".into(),
        _ => "Any".into(),
    }
}

fn py_literal(v: &Value) -> String {
    match v {
        Value::String(s) => format!("{s:?}"),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

/// First sentence of the description, cut at [`SUMMARY_CHARS`].
pub fn summary(description: &str) -> String {
    let d = description.trim();
    let end = d
        .find(". ")
        .map(|i| i + 1)
        .into_iter()
        .chain(d.find('\n'))
        .min()
        .unwrap_or(d.len());
    let s = d[..end].trim_end();
    match s.char_indices().nth(SUMMARY_CHARS) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

fn render_params(spec: &ToolSpec, extra: bool) -> String {
    let mut parts: Vec<String> = params(&spec.schema)
        .iter()
        .map(|p| {
            let t = py_type(p.schema);
            if p.required {
                format!("{}: {t}", p.name)
            } else if t == "None" || t.ends_with("| None") {
                format!("{}: {t} = None", p.name)
            } else {
                format!("{}: {t} | None = None", p.name)
            }
        })
        .collect();
    if extra {
        parts.push("**extra: Any".into());
    }
    parts.join(", ")
}

/// `async def name(a: str, b: int | None = None) -> str  # summary` (08 §3.2).
pub fn signature(spec: &ToolSpec) -> String {
    let summary = summary(&spec.description);
    let mut s = format!(
        "async def {}({}) -> {}",
        sanitize_ident(&spec.name),
        render_params(spec, false),
        spec.returns
    );
    if !summary.is_empty() {
        s.push_str("  # ");
        s.push_str(&summary);
    }
    s
}

/// The `.pyi` for `ReplConfig.type_check_stubs` (08 §4.6).
pub fn stubs(specs: &[ToolSpec]) -> String {
    let mut out = String::from("from typing import Any, Literal\n");
    for spec in specs {
        out.push_str(&format!(
            "async def {}({}) -> {}: ...\n",
            sanitize_ident(&spec.name),
            render_params(spec, true),
            spec.returns
        ));
    }
    out.push_str("def tools(query: str | None = None) -> list[str]: ...\n");
    out.push_str("def help(name: str) -> str: ...\n");
    out.push_str("def bindings() -> list[str]: ...\n");
    out.push_str("def unbind(*names: str) -> list[str]: ...\n");
    // monty implements `open()` but its trimmed typeshed omits it.
    out.push_str("def open(file: str, mode: str = 'r', encoding: str | None = None) -> Any: ...\n");
    out
}

/// The tools the `## Runtime` index lists (08 §3.2): with `runtime_only` the
/// non-`direct` ones; without it (every tool direct) none. The loop bridges a
/// direct call of exactly these names (86 RUNTIME-BRIDGE).
pub fn indexed(specs: &[ToolSpec], runtime_only: bool) -> impl Iterator<Item = &ToolSpec> {
    specs.iter().filter(move |s| runtime_only && !s.direct)
}

/// The system prompt `## Runtime` block (08 §3.2). Lists exactly the tools that
/// are *not* in the direct array, so every tool is defined once ([`indexed`]).
/// Direct tools stay awaitable in a cell either way - the model knows them
/// from their definitions.
pub fn prompt_block(specs: &[ToolSpec], runtime_only: bool) -> String {
    prompt_block_with_header(specs, runtime_only, None)
}

/// Like [`prompt_block`], but replaces the leading `## Runtime` header text with `header`
/// when provided (for `core.runtime` prompt overrides).
pub fn prompt_block_with_header(
    specs: &[ToolSpec],
    runtime_only: bool,
    header: Option<&str>,
) -> String {
    let mut out = String::from(header.unwrap_or(RUNTIME_BLOCK));
    for spec in indexed(specs, runtime_only) {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&signature(spec));
        out.push('\n');
    }
    out
}

/// The cell a guessed direct call of runtime function `name` runs as (86
/// RUNTIME-BRIDGE): `_`-prefixed names do not persist, so the model's own
/// variables are never clobbered; the value is the cell's result.
pub fn bridge_cell(name: &str, args: &Value) -> String {
    let args = match args {
        Value::Null => "{}".to_owned(),
        v => v.to_string(),
    };
    format!(
        "import json as _j\n_v = await {}(**_j.loads({}))\n_v",
        sanitize_ident(name),
        py_str_literal(&args)
    )
}

/// First line of a bridged call's result: what happened and what to do next time.
pub fn bridge_note(name: &str) -> String {
    format!(
        "note: {name} is a runtime function, not a direct tool; it ran for you as python (await {name}(...)). \
         Next time call it from python yourself — `r = await {name}(...)` — so the result stays in a variable."
    )
}

/// `s` as a Python single-quoted string literal.
pub fn py_str_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// `help(name)` text (08 §4.2).
pub fn help(spec: &ToolSpec) -> String {
    let mut out = format!(
        "async def {}({}) -> {}\n\n{}\n",
        sanitize_ident(&spec.name),
        render_params(spec, false),
        spec.returns,
        spec.description.trim()
    );
    let ps = params(&spec.schema);
    if ps.is_empty() {
        return out;
    }
    let rows: Vec<(&str, String, &str, &str)> = ps
        .iter()
        .map(|p| {
            let mut ty = py_type(p.schema);
            if let Some(inner) = p.schema.get("properties").and_then(Value::as_object) {
                let fields: Vec<String> = inner
                    .iter()
                    .map(|(k, v)| format!("{k}: {}", py_type(v)))
                    .collect();
                ty = format!("dict {{{}}}", fields.join(", "));
            }
            let desc = p
                .schema
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            (
                p.name,
                ty,
                if p.required { "required" } else { "optional" },
                desc,
            )
        })
        .collect();
    let w_name = rows.iter().map(|r| r.0.len()).max().unwrap_or(0);
    let w_ty = rows.iter().map(|r| r.1.len()).max().unwrap_or(0);
    out.push('\n');
    for (name, ty, req, desc) in rows {
        out.push_str(&format!(
            "  {name:<w_name$}  {ty:<w_ty$}  {req:<8}   {desc}\n"
        ));
    }
    out
}

// ---------------------------------------------------------------------------
// Values across the boundary
// ---------------------------------------------------------------------------

/// JSON → sandbox value.
pub fn to_monty(v: &Value) -> MontyObject {
    match v {
        Value::Null => MontyObject::none(),
        Value::Bool(b) => MontyObject::bool(*b),
        Value::Number(n) => n.as_i64().map_or_else(
            || MontyObject::float(n.as_f64().unwrap_or(f64::NAN)),
            MontyObject::int,
        ),
        Value::String(s) => MontyObject::string(s.clone()),
        Value::Array(a) => MontyObject::list(a.iter().map(to_monty)),
        Value::Object(o) => MontyObject::dict(
            o.iter()
                .map(|(k, v)| (MontyObject::string(k.clone()), to_monty(v))),
        ),
    }
}

/// Sandbox value → JSON; dict keys are stringified, exotic values become their repr.
pub fn from_monty(o: ObjectRef<'_>) -> Value {
    if o.type_name() == "NoneType" {
        return Value::Null;
    }
    if let Some(b) = o.as_bool() {
        return Value::Bool(b);
    }
    if let Some(i) = o.as_int() {
        return Value::from(i);
    }
    if o.type_name() == "float" {
        return o
            .as_float()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number);
    }
    if let Some(s) = o.as_str() {
        return Value::String(s.to_owned());
    }
    if let Some(items) = o.items() {
        return Value::Array(items.into_iter().map(from_monty).collect());
    }
    if let Some(pairs) = o.pairs() {
        return Value::Object(
            pairs
                .into_iter()
                .map(|(k, v)| {
                    (
                        k.as_str().map_or_else(|| k.py_repr(), str::to_owned),
                        from_monty(v),
                    )
                })
                .collect(),
        );
    }
    // Leaves the stable accessors cannot read; `unstable` is the crate's own
    // escape hatch and may move at the next monty bump.
    match unstable::node(o) {
        MontyNode::Bytes(b) => Value::String(String::from_utf8_lossy(b).into_owned()),
        MontyNode::Date(d) => Value::String(format!("{:04}-{:02}-{:02}", d.year, d.month, d.day)),
        MontyNode::DateTime(d) => Value::String(format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            d.year, d.month, d.day, d.hour, d.minute, d.second
        )),
        _ => Value::String(o.py_repr()),
    }
}

// ---------------------------------------------------------------------------
// Inventory (08 §6)
// ---------------------------------------------------------------------------

static BIND_RES: LazyLock<[Regex; 5]> = LazyLock::new(|| {
    [
        Regex::new(r"(?m)^([A-Za-z_]\w*)\s*(?::[^=\n]+)?=[^=]").expect("assign re"),
        Regex::new(r"(?m)^(?:async\s+)?def\s+(\w+)").expect("def re"),
        Regex::new(r"(?m)^class\s+(\w+)").expect("class re"),
        Regex::new(r"(?m)^import\s+(\w+)(?:\S*\s+as\s+(\w+))?").expect("import re"),
        Regex::new(r"(?m)^from\s+\S+\s+import\s+(.+)").expect("from re"),
    ]
});

/// Top-level names a cell may bind (regex over column-0 lines).
// ponytail: regex, not a parser; tuple targets and augmented assignments are
// caught by the model printing. Swap in a parser if a transcript shows a gap.
pub fn candidates(code: &str) -> BTreeSet<String> {
    let [assign, def, class, import, from] = &*BIND_RES;
    let mut out = BTreeSet::new();
    for re in [assign, def, class] {
        out.extend(re.captures_iter(code).map(|c| c[1].to_owned()));
    }
    for c in import.captures_iter(code) {
        out.insert(
            c.get(2)
                .unwrap_or_else(|| c.get(1).expect("group 1"))
                .as_str()
                .to_owned(),
        );
    }
    for c in from.captures_iter(code) {
        for item in c[1].split(',') {
            let item = item.trim().trim_matches(['(', ')']).trim();
            let name = item.rsplit(" as ").next().unwrap_or(item).trim();
            if !name.is_empty() && name != "*" {
                out.insert(name.to_owned());
            }
        }
    }
    out.retain(|n| {
        !n.starts_with('_') && n != "tools" && n != "help" && n != "bindings" && n != "unbind"
    });
    out
}

/// Top-level import statements of a cell: bound name → the full line, so
/// a later cell that uses the name gets it re-imported in front of the
/// checked source (imports are idempotent; the heap does not change).
fn import_lines(code: &str) -> impl Iterator<Item = (String, String)> + '_ {
    code.lines()
        .filter(|l| l.starts_with("import ") || l.starts_with("from "))
        .flat_map(|l| candidates(l).into_iter().map(move |n| (n, l.to_owned())))
}

static IDENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[A-Za-z_]\w*\b").expect("ident re"));

/// The stored import statements a cell needs: those whose bound name the
/// cell uses as an identifier and does not bind itself. One line each,
/// deduplicated (a `from` line binding two names appears once).
fn prelude(
    imports: &BTreeMap<String, String>,
    code: &str,
    cell_names: &BTreeSet<String>,
) -> String {
    let idents: BTreeSet<&str> = IDENT_RE.find_iter(code).map(|m| m.as_str()).collect();
    let lines: BTreeSet<&str> = imports
        .iter()
        .filter(|(n, _)| idents.contains(n.as_str()) && !cell_names.contains(*n))
        .map(|(_, l)| l.as_str())
        .collect();
    lines.into_iter().collect::<Vec<_>>().join("\n")
}

static DIAG_RES: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        Regex::new(r"main\.py:(\d+):").expect("loc re"),
        Regex::new(r"(?m)^(\s*)(\d+) \|").expect("gutter re"),
        Regex::new(r"(?s)error\[([\w-]+)\]: ([^\n]*)\n.*?main\.py:(\d+):").expect("error re"),
    ]
});

/// `(code, message, line in the fed source)` of every `error[...]` in a
/// typing diagnostic.
fn diag_errors(diag: &str) -> Vec<(&str, &str, usize)> {
    DIAG_RES[2]
        .captures_iter(diag)
        .map(|c| {
            (
                c.get(1).expect("code").as_str(),
                c.get(2).expect("msg").as_str(),
                c[3].parse().unwrap_or(0),
            )
        })
        .collect()
}

/// Python keywords that can appear in binding regions (`for`, `with`, `if`, etc.)
/// and must never be treated as bound variable names.
const PY_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "case", "class",
    "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if",
    "import", "in", "is", "lambda", "match", "nonlocal", "not", "or", "pass", "raise", "return",
    "try", "while", "with", "yield",
];

fn is_bindable_ident(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('_')
        && name != "tools"
        && name != "help"
        && name != "bindings"
        && name != "unbind"
        && !PY_KEYWORDS.contains(&name)
}

/// Strip `# ...` comments outside string literals, UTF-8 safely.
fn strip_py_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if ch == '#' {
            return &line[..idx];
        }
    }
    line
}

/// Split a single physical line on top-level `;` (outside quotes and brackets), UTF-8 safely.
fn split_py_stmts(line: &str) -> Vec<&str> {
    let code = strip_py_comment(line);
    let mut out = Vec::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut depth: usize = 0;
    let mut start = 0;
    for (idx, ch) in code.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ';' if depth == 0 => {
                out.push(&code[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    out.push(&code[start..]);
    out
}

/// Extract bare target identifiers from a Python binding target expression
/// (`x`, `a, b`, `(a, *b)`, `x: int`), ignoring attributes (`a.b`), subscripts
/// (`a[i]`), calls (`f(x)`), and type annotations (`: Type`).
fn extract_target_idents(region: &str, out: &mut Vec<String>) {
    // Strip a trailing type annotation `x: T` (at bracket depth 0) so type names
    // in `T` are not mistaken for target variables.
    let target = {
        let mut depth: usize = 0;
        let mut quote: Option<char> = None;
        let mut escaped = false;
        let mut cut = region.len();
        for (idx, ch) in region.char_indices() {
            if let Some(q) = quote {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == q {
                    quote = None;
                }
                continue;
            }
            match ch {
                '\'' | '"' => quote = Some(ch),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth = depth.saturating_sub(1),
                ':' if depth == 0 => {
                    cut = idx;
                    break;
                }
                _ => {}
            }
        }
        &region[..cut]
    };

    // Walk top-level identifiers outside `[...]` subscripts; skip `.attr`, `obj.attr`,
    // and `obj[idx]`.
    let bytes = target.as_bytes();
    let mut bracket_depth: usize = 0;
    let mut i = 0;
    while i < bytes.len() {
        let ch = target[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if ch == '[' {
            bracket_depth += 1;
            i += ch_len;
            continue;
        }
        if ch == ']' {
            bracket_depth = bracket_depth.saturating_sub(1);
            i += ch_len;
            continue;
        }
        if bracket_depth > 0 {
            i += ch_len;
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            i += ch_len;
            while i < bytes.len() {
                let c = target[i..].chars().next().unwrap();
                if c.is_ascii_alphanumeric() || c == '_' {
                    i += c.len_utf8();
                } else {
                    break;
                }
            }
            let ident = &target[start..i];
            let prev = target[..start].trim_end().chars().next_back();
            let next = target[i..].trim_start().chars().next();
            if prev != Some('.')
                && !matches!(next, Some('.' | '[' | '('))
                && is_bindable_ident(ident)
            {
                out.push(ident.to_owned());
            }
        } else {
            i += ch_len;
        }
    }
}

/// Extract all target identifiers bound by a single Python statement (without
/// entering `def`/`class` bodies).
fn stmt_bound_idents(stmt: &str, out: &mut Vec<String>) {
    let mut s = stmt.trim();
    if s.is_empty() {
        return;
    }
    // Strip leading single-line suite headers like `if cond: x = 1` or `else: x = 1`.
    loop {
        if let Some(rest) = s
            .strip_prefix("async for ")
            .or_else(|| s.strip_prefix("for "))
        {
            if let Some((lhs, after_in)) = rest.split_once(" in ") {
                extract_target_idents(lhs, out);
                // If there is an inline body after `:`, inspect it too.
                if let Some((_, body)) = after_in.split_once(':') {
                    let body = body.trim();
                    if !body.is_empty() {
                        s = body;
                        continue;
                    }
                }
            }
            return;
        }
        if let Some(rest) = s
            .strip_prefix("async with ")
            .or_else(|| s.strip_prefix("with "))
        {
            let (header, body) = rest.split_once(':').unwrap_or((rest, ""));
            for item in header.split(',') {
                if let Some((_, alias)) = item.rsplit_once(" as ") {
                    extract_target_idents(alias, out);
                }
            }
            let body = body.trim();
            if !body.is_empty() {
                s = body;
                continue;
            }
            return;
        }
        if let Some(rest) = s.strip_prefix("except")
            && rest
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || c == ':' || c == '*')
        {
            let (header, body) = rest.split_once(':').unwrap_or((rest, ""));
            if let Some((_, alias)) = header.rsplit_once(" as ") {
                extract_target_idents(alias, out);
            }
            let body = body.trim();
            if !body.is_empty() {
                s = body;
                continue;
            }
            return;
        }
        if let Some(rest) = s
            .strip_prefix("async def ")
            .or_else(|| s.strip_prefix("def "))
            .or_else(|| s.strip_prefix("class "))
        {
            if let Some(m) = IDENT_RE.find(rest)
                && is_bindable_ident(m.as_str())
            {
                out.push(m.as_str().to_owned());
            }
            return;
        }
        if s.starts_with("import ") || s.starts_with("from ") {
            out.extend(candidates(s));
            return;
        }
        if s.starts_with("if ")
            || s.starts_with("elif ")
            || s.starts_with("while ")
            || s.starts_with("else:")
            || s.starts_with("try:")
            || s.starts_with("finally:")
        {
            if let Some((_, body)) = s.split_once(':') {
                let body = body.trim();
                if !body.is_empty() {
                    s = body;
                    continue;
                }
            }
            return;
        }
        break;
    }

    // Collect walrus targets `(x := ...)`.
    let mut rest_walrus = s;
    while let Some(pos) = rest_walrus.find(":=") {
        let before = rest_walrus[..pos].trim_end();
        if let Some(m) = IDENT_RE.find_iter(before).last()
            && m.end() == before.len()
            && is_bindable_ident(m.as_str())
        {
            out.push(m.as_str().to_owned());
        }
        rest_walrus = &rest_walrus[pos + 2..];
    }

    // Find all top-level assignment `=` / augmented-assignment positions (not `==`, `!=`, `<=`, `>=`, `:=`).
    let bytes = s.as_bytes();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut depth: usize = 0;
    let mut eq_positions = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let ch = s[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            i += ch_len;
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '=' if depth == 0 => {
                let prev = i.checked_sub(1).map(|p| bytes[p]);
                let next = bytes.get(i + 1).copied();
                if next == Some(b'=') {
                    // `==`: skip both
                    i += 2;
                    continue;
                }
                if matches!(prev, Some(b'!' | b'<' | b'>' | b':')) {
                    i += ch_len;
                    continue;
                }
                // Augmented assignment (`+=`, `-=`, etc.) or plain `=`.
                let cut = if matches!(
                    prev,
                    Some(b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^' | b'@')
                ) {
                    // Handle `//=`, `**=`, `<<=`, `>>=`.
                    let p2 = i.checked_sub(2).map(|p| bytes[p]);
                    if matches!(p2, Some(b'/' | b'*' | b'<' | b'>')) && p2 == prev {
                        i - 2
                    } else {
                        i - 1
                    }
                } else {
                    i
                };
                eq_positions.push((cut, i + 1));
            }
            _ => {}
        }
        i += ch_len;
    }

    let mut seg_start = 0;
    for (cut, after_eq) in eq_positions {
        extract_target_idents(&s[seg_start..cut], out);
        seg_start = after_eq;
    }
}

/// All module-scope names bound by `code` (including `for`/`with`/`except`
/// targets, tuple/chained assignments, and indented top-level blocks such as
/// `if`/`try`, while skipping `def`/`class` bodies). Unlike [`candidates`],
/// this is used solely for type-check rebinding tracking, never the `bindings:` footer.
fn extract_bound_names(code: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut skip_indent: Option<usize> = None;
    for line in code.lines() {
        let stripped = strip_py_comment(line);
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        if let Some(block_indent) = skip_indent {
            if indent > block_indent {
                continue;
            }
            skip_indent = None;
        }
        for stmt in split_py_stmts(line) {
            let st = stmt.trim();
            let starts_block =
                st.starts_with("def ") || st.starts_with("async def ") || st.starts_with("class ");
            let mut found = Vec::new();
            stmt_bound_idents(st, &mut found);
            out.extend(found);
            if starts_block && st.trim_end().ends_with(':') {
                skip_indent = Some(indent);
            }
        }
    }
    out
}

/// Extract user-bound names from a `.monty` dump's `committed_stubs` (everything
/// outside our sentinel-delimited tool stub block).
fn committed_user_names(bytes: &[u8]) -> BTreeSet<String> {
    let Ok(dump) = monty::Dump::load(bytes) else {
        return BTreeSet::new();
    };
    let Some(typing) = dump.type_check else {
        return BTreeSet::new();
    };
    let committed = &typing.committed_stubs;
    let user_src = if let Some(end_idx) = committed.find(STUBS_END) {
        &committed[end_idx + STUBS_END.len()..]
    } else {
        committed.as_str()
    };
    let mut clean = user_src.to_owned();
    strip_redeclare_blocks(&mut clean);
    extract_bound_names(&clean)
}

/// Remove every sentinel-delimited `_Any` redeclaration block from `committed_stubs`
/// so a rebinding cell does not permanently widen the rebound name to `Any` in
/// subsequent cells. Returns `true` if any block was removed.
fn strip_redeclare_blocks(committed: &mut String) -> bool {
    let mut changed = false;
    while let Some(start) = committed.find(REDECLARE_BEGIN) {
        let after_begin = start + REDECLARE_BEGIN.len();
        let Some(end_rel) = committed[after_begin..].find(REDECLARE_END) else {
            break;
        };
        let end_after = after_begin + end_rel + REDECLARE_END.len();
        committed.replace_range(start..end_after, "");
        changed = true;
    }
    changed
}

/// Names a line rebinds that are in `known`: the identifiers in its target
/// regions (`x = …`, `x: T = …`, `x += …`, `a, b = …`, `a = b = …`,
/// `for x in …`, `with … as x:`, `except … as e:`, `(x := …)`).
fn rebound_names_in(line: &str, known: &BTreeSet<String>) -> Vec<String> {
    let mut found = Vec::new();
    for stmt in split_py_stmts(line) {
        stmt_bound_idents(stmt, &mut found);
    }
    found.retain(|n| known.contains(n));
    found
}

/// The persisted names to redeclare (08 §4.6): the targets of every
/// `invalid-assignment` diagnostic that rebinds a name known to the session —
/// the checker declared it with the type it had in `repl_type_stubs.pyi`. Other
/// diagnostics in the same cell do not veto the retry: the old type usually
/// drags follow-on errors behind it (`m + 1` after `for m in [1, 2]` reports
/// `unsupported-operator` on `Match[str] | None`), and a retry that still fails
/// returns the original diagnostic. `None` when no diagnostic is such a rebinding.
fn redeclare_targets_known(
    errors: &[(&str, &str, usize)],
    src: &str,
    known: &BTreeSet<String>,
) -> Option<BTreeSet<String>> {
    let out: BTreeSet<String> = errors
        .iter()
        .filter(|(code, _, _)| *code == "invalid-assignment")
        .filter_map(|(_, _, line)| src.lines().nth(line.checked_sub(1)?))
        .flat_map(|l| rebound_names_in(l, known))
        .collect();
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
fn redeclare_targets(
    errors: &[(&str, &str, usize)],
    src: &str,
    names: &BTreeMap<String, Slot>,
) -> Option<BTreeSet<String>> {
    let known: BTreeSet<String> = names.keys().cloned().collect();
    redeclare_targets_known(errors, src, &known)
}

static UNRESOLVED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Name `(\w+)` used when not defined").expect("unresolved re"));

static NAME_ERROR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"name '(\w+)' is not defined").expect("name error re"));

/// Every diagnostic is an `unresolved-reference` to a name the heap holds:
/// a module the prelude could not reconstruct, an `outN`, a name bound by
/// an unchecked feed. The checker is wrong, the cell can run.
fn all_unresolved_held(errors: &[(&str, &str, usize)], names: &BTreeMap<String, Slot>) -> bool {
    !errors.is_empty()
        && errors.iter().all(|(code, msg, _)| {
            *code == "unresolved-reference"
                && UNRESOLVED_RE
                    .captures(msg)
                    .is_some_and(|c| names.contains_key(&c[1]))
        })
}

/// A [`DIRECT_ONLY`] tool's or depth-filtered subagent tool's "used when not
/// defined" diagnostic says why it is unavailable instead.
fn name_unavailable(diag: &str, spawn_limit: Option<u8>) -> String {
    UNRESOLVED_RE
        .replace_all(diag, |c: &regex::Captures<'_>| {
            if DIRECT_ONLY.contains(&&c[1]) {
                format!(
                    "`{}` is a direct tool; call it directly, not from python",
                    &c[1]
                )
            } else if let Some(max_depth) = spawn_limit
                && is_subagent_tool(&c[1])
            {
                subagent_unavailable(&c[1], max_depth)
            } else {
                c[0].to_owned()
            }
        })
        .into_owned()
}

/// Shift every `main.py:LINE:` and, in the snippets under a `main.py`
/// location, every ` N | ` gutter number down by `offset` (the prelude
/// lines the model did not write); gutter lines inside the prelude are
/// dropped. Snippets from other files (`stdlib/re.pyi`) are left alone.
fn rebase_lines(diag: &str, offset: usize) -> String {
    if offset == 0 {
        return diag.to_owned();
    }
    let [loc, gutter, _] = &*DIAG_RES;
    let mut out = String::with_capacity(diag.len());
    let mut in_main = false;
    for line in diag.lines() {
        if let Some(arrow) = line.find("--> ") {
            in_main = loc.is_match(&line[arrow..]);
            out.push_str(&loc.replace_all(line, |c: &regex::Captures| {
                format!(
                    "main.py:{}:",
                    c[1].parse::<usize>().unwrap_or(0).saturating_sub(offset)
                )
            }));
        } else if in_main && let Some(c) = gutter.captures(line) {
            let n: usize = c[2].parse().unwrap_or(0);
            if n <= offset {
                continue;
            }
            let width = c[1].len() + c[2].len();
            out.push_str(&format!("{:>width$} |", n - offset));
            out.push_str(&line[c.get(0).expect("m").end()..]);
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    if !diag.ends_with('\n') {
        out.pop();
    }
    out
}

/// One tracked global.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Slot {
    kind: String,
    len: Option<usize>,
}

/// `.names.json` row; `import` is the statement that bound the name, when
/// it was an import (absent in files written before it was tracked).
#[derive(Serialize, Deserialize)]
struct Entry {
    name: String,
    kind: String,
    len: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    import: Option<String>,
}

fn render_slots<'a>(it: impl Iterator<Item = (&'a String, &'a Slot)>) -> Option<String> {
    let parts = slot_items(it);
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn slot_items<'a>(it: impl Iterator<Item = (&'a String, &'a Slot)>) -> Vec<String> {
    it.map(|(n, s)| match s.len {
        Some(l) => format!("{n} ({}, {l})", s.kind),
        None => format!("{n} ({})", s.kind),
    })
    .collect()
}

/// Byte cap on a cell result's bindings footer (08 §3.3). The namespace lives
/// in the runtime (`bindings()`), not in every transcript row: one session
/// measured 402 cells × ~2.3k chars of footer ≈ 230k tokens, 66% of all its
/// tool-result text.
pub const FOOTER_CHARS: usize = 300;
const FOOTER_HINT: &str = "bindings (reuse, do not re-read; bindings() lists all): ";
const FOOTER_BARE: &str = "bindings: ";

/// The footer for the names this cell bound or changed, never longer than
/// [`FOOTER_CHARS`]: items that do not fit collapse into `… +n more`. `hint`
/// spells out the reuse rule; the caller sends it once per turn.
fn footer(items: &[String], hint: bool) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let mut out = String::from(if hint { FOOTER_HINT } else { FOOTER_BARE });
    let more_len = format!(" … +{} more", items.len()).len();
    let mut shown = 0;
    for item in items {
        let sep = if shown == 0 { "" } else { " · " };
        let reserve = if shown + 1 < items.len() { more_len } else { 0 };
        if out.len() + sep.len() + item.len() + reserve > FOOTER_CHARS {
            break;
        }
        out.push_str(sep);
        out.push_str(item);
        shown += 1;
    }
    if shown < items.len() {
        if shown > 0 {
            out.push(' ');
        }
        out.push_str(&format!("… +{} more", items.len() - shown));
    }
    Some(out)
}

/// The tracked inventory and its import statements from `.names.json`
/// (empty when absent or unreadable).
fn read_names(path: &Path) -> (BTreeMap<String, Slot>, BTreeMap<String, String>) {
    let rows = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<Entry>>(&b).ok())
        .unwrap_or_default();
    let mut names = BTreeMap::new();
    let mut imports = BTreeMap::new();
    for e in rows {
        if let Some(line) = e.import {
            imports.insert(e.name.clone(), line);
        }
        names.insert(
            e.name,
            Slot {
                kind: e.kind,
                len: e.len,
            },
        );
    }
    (names, imports)
}

/// The last persisted inventory of `session`, rendered like
/// [`Repl::render_inventory`]: for the compaction head when no [`Repl`] is
/// open in the turn (`/compact` between turns). `None` when nothing is tracked.
pub fn saved_inventory(data_dir: &Path, session: SessionId) -> Option<String> {
    let (names, _) = read_names(
        &data_dir
            .join("runtime")
            .join(format!("{session}.names.json")),
    );
    render_slots(names.iter())
}

fn probe_code(names: &BTreeSet<String>) -> String {
    let mut code = String::from("__inv = []\n");
    for n in names {
        code.push_str(&format!(
            "try: __inv.append(({n:?}, type({n}).__name__, len({n}) if isinstance({n}, (str, bytes, list, tuple, dict, set)) else None))\nexcept NameError: pass\n"
        ));
    }
    code.push_str("__inv");
    code
}

/// Bounded recursive byte-size estimate per tracked global, run only when the
/// once-per-turn soft-cap warning fires. Sampling bounds both memory and time
/// even on huge strings, deep containers, or cyclic graphs.
fn size_probe_code<'a>(names: impl IntoIterator<Item = &'a String>) -> String {
    let mut code = String::from(
        "def _th_sz(v, d, b):\n\
         \x20   if b[0] <= 0 or d <= 0:\n\
         \x20       return 0\n\
         \x20   b[0] -= 1\n\
         \x20   if isinstance(v, bytes):\n\
         \x20       return len(v)\n\
         \x20   if isinstance(v, str):\n\
         \x20       n = len(v)\n\
         \x20       if n <= 1024:\n\
         \x20           return len(v.encode('utf-8'))\n\
         \x20       s = v[:1024]\n\
         \x20       return n * len(s.encode('utf-8')) // len(s)\n\
         \x20   if isinstance(v, (list, tuple, set)):\n\
         \x20       n = len(v)\n\
         \x20       t = 64 + 8 * n\n\
         \x20       if n == 0:\n\
         \x20           return t\n\
         \x20       k = 0\n\
         \x20       acc = 0\n\
         \x20       for x in v:\n\
         \x20           acc += _th_sz(x, d - 1, b)\n\
         \x20           k += 1\n\
         \x20           if k >= 256 or b[0] <= 0:\n\
         \x20               break\n\
         \x20       if k > 0 and n > k:\n\
         \x20           acc = acc * n // k\n\
         \x20       return t + acc\n\
         \x20   if isinstance(v, dict):\n\
         \x20       n = len(v)\n\
         \x20       t = 64 + 32 * n\n\
         \x20       if n == 0:\n\
         \x20           return t\n\
         \x20       k = 0\n\
         \x20       acc = 0\n\
         \x20       for mk, mv in v.items():\n\
         \x20           acc += _th_sz(mk, d - 1, b) + _th_sz(mv, d - 1, b)\n\
         \x20           k += 1\n\
         \x20           if k >= 256 or b[0] <= 0:\n\
         \x20               break\n\
         \x20       if k > 0 and n > k:\n\
         \x20           acc = acc * n // k\n\
         \x20       return t + acc\n\
         \x20   if isinstance(v, (int, float, bool)) or v is None:\n\
         \x20       return 24\n\
         \x20   return 64\n\
         __sz = []\n",
    );
    for n in names {
        code.push_str(&format!(
            "try: __sz.append(({n:?}, _th_sz({n}, 8, [2000])))\nexcept NameError: pass\n"
        ));
    }
    code.push_str("__sz");
    code
}

// ---------------------------------------------------------------------------
// Output capping (08 §3.3)
// ---------------------------------------------------------------------------

/// Head + tail with `marker(omitted_chars)` between when `s` exceeds
/// [`RUN_OUTPUT_CHARS`].
fn cap(s: &str, marker: impl FnOnce(usize) -> String) -> String {
    let total = s.chars().count();
    if total <= RUN_OUTPUT_CHARS {
        return s.to_owned();
    }
    let head_end = s.char_indices().nth(HEAD_CHARS).map_or(s.len(), |(i, _)| i);
    let tail_start = s
        .char_indices()
        .nth(total - TAIL_CHARS)
        .map_or(s.len(), |(i, _)| i);
    format!(
        "{}\n{}\n{}",
        &s[..head_end],
        marker(total - HEAD_CHARS - TAIL_CHARS),
        &s[tail_start..]
    )
}

// ---------------------------------------------------------------------------
// The bridge
// ---------------------------------------------------------------------------

/// A pending inner tool call: sandbox future id → what to invoke.
#[derive(Clone)]
struct PendingCall {
    /// Invocation order within the cell (the `n` of `"{call_id}.{n}"`).
    seq: u32,
    id: String,
    name: String,
    args: Value,
    /// One of `cx.local`: answered here, not by the registry.
    local: bool,
}

/// Output of an inner call the cell created but never awaited.
const NOT_AWAITED: &str = "ERROR: not run: the cell ended before this call was awaited";
/// Output of an inner call that was in flight when the cell ended or was cancelled.
const CELL_ENDED_IN_FLIGHT: &str = "ERROR: not run: the cell ended before this call finished";

/// Inner calls whose `ToolCallStarted` went out and whose `ToolCallFinished`
/// has not been published yet (`false` = unawaited future; `true` = in flight
/// inside `ResolveFutures`). Whatever is left when the cell ends — return,
/// raise, host error, timeout — is finished as an error (`drain`); a cancelled
/// cell (dropped `drive`) does the same from `Drop`, so no UI card spins forever.
struct Pending<'a> {
    calls: HashMap<u32, (PendingCall, bool)>,
    cx: &'a RunCx,
}

impl Pending<'_> {
    /// Remaining calls in invocation order, leaving none.
    fn take(&mut self) -> Vec<(PendingCall, &'static str)> {
        let mut left: Vec<(PendingCall, &'static str)> = self
            .calls
            .drain()
            .map(|(_, (c, in_flight))| {
                (
                    c,
                    if in_flight {
                        CELL_ENDED_IN_FLIGHT
                    } else {
                        NOT_AWAITED
                    },
                )
            })
            .collect();
        left.sort_unstable_by_key(|(c, _)| c.seq);
        left
    }

    /// Finish every remaining call as not run; how many unawaited calls there were.
    async fn drain(&mut self) -> usize {
        let unawaited = self
            .calls
            .values()
            .filter(|(_, in_flight)| !in_flight)
            .count();
        let left = self.take();
        for (c, msg) in &left {
            self.cx.rt.publish(not_run(self.cx, c, msg)).await;
        }
        unawaited
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.calls.is_empty() {
            return;
        }
        let (left, cx) = (self.take(), self.cx.clone());
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            h.spawn(async move {
                for (c, msg) in &left {
                    cx.rt.publish(not_run(&cx, c, msg)).await;
                }
            });
        }
    }
}

fn not_run(cx: &RunCx, c: &PendingCall, msg: &str) -> AgentEvent {
    AgentEvent::ToolCallFinished {
        session: cx.session,
        turn: cx.turn,
        call_id: c.id.clone(),
        output: msg.into(),
        is_error: true,
        files: Vec::new(),
        mcp_app: None,
    }
}

/// A good dump and the inventory it was taken with (131 D5): restored
/// together, so `names` always describes the heap in the worker.
struct Snapshot {
    bytes: Vec<u8>,
    names: BTreeMap<String, Slot>,
    imports: BTreeMap<String, String>,
    committed_names: BTreeSet<String>,
}

/// Strip sentinel-delimited `_Any` redeclaration blocks from a `.monty` dump's
/// `committed_stubs` so subsequent cells type-check against each rebound global's
/// latest assignment rather than `Any`.
fn scrub_dump_redeclares(bytes: &mut Vec<u8>) {
    let scrub = || -> anyhow::Result<Option<Vec<u8>>> {
        let mut dump = monty::Dump::load(bytes)?;
        let Some(typing) = &mut dump.type_check else {
            return Ok(None);
        };
        if !strip_redeclare_blocks(&mut typing.committed_stubs) {
            return Ok(None);
        }
        let state = match &dump.state {
            monty::Session::Idle(state) => monty::SessionRef::Idle(state),
            monty::Session::Suspended(state) => monty::SessionRef::Suspended(state),
            monty::Session::Running(state) => monty::SessionRef::Running(state),
        };
        Ok(Some(monty::dump(
            &dump.script_name,
            dump.type_check.as_ref(),
            &dump.module_stubs,
            state,
        )?))
    };
    match scrub() {
        Ok(Some(cleaned)) => *bytes = cleaned,
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%error, "runtime: could not scrub redeclaration blocks from dump")
        }
    }
}

/// Monty's Load adopts the dump's typing state, not the checkout's fresh
/// configuration. Replace our sentinel-delimited stub block (or known stub
/// prefix), preserving committed user declarations; a reopened/legacy dump
/// without sentinels gets missing runtime `async def` and `def` declarations.
pub fn rebase_dump_stubs(bytes: &mut Vec<u8>, previous: Option<&str>, fresh: &str) {
    let rebase = || -> anyhow::Result<Option<Vec<u8>>> {
        let mut dump = monty::Dump::load(bytes)?;
        let Some(typing) = &mut dump.type_check else {
            return Ok(None);
        };
        let committed = &mut typing.committed_stubs;
        let stripped = strip_redeclare_blocks(committed);
        let mut stubs_changed = false;
        if let Some(start) = committed.find(STUBS_BEGIN)
            && let Some(end_rel) = committed[start + STUBS_BEGIN.len()..].find(STUBS_END)
        {
            let end_after = start + STUBS_BEGIN.len() + end_rel + STUBS_END.len();
            if &committed[start..end_after] != fresh {
                committed.replace_range(start..end_after, fresh);
                stubs_changed = true;
            }
        } else if let Some(previous) = previous.filter(|old| committed.starts_with(*old)) {
            if previous != fresh {
                committed.replace_range(..previous.len(), fresh);
                stubs_changed = true;
            }
        } else if previous.is_none() && committed.starts_with(fresh) {
            // already up to date
        } else {
            let missing: Vec<_> = {
                let declared: BTreeSet<_> = committed.lines().filter_map(stub_name).collect();
                fresh
                    .lines()
                    .filter(|line| line.starts_with("async def ") || line.starts_with("def "))
                    .filter(|line| stub_name(line).is_some_and(|name| !declared.contains(name)))
                    .collect()
            };
            if !missing.is_empty() {
                committed.push('\n');
                for declaration in missing {
                    committed.push_str(declaration);
                    committed.push('\n');
                }
                stubs_changed = true;
            }
        }
        if !stubs_changed && !stripped {
            return Ok(None);
        }
        let state = match &dump.state {
            monty::Session::Idle(state) => monty::SessionRef::Idle(state),
            monty::Session::Suspended(state) => monty::SessionRef::Suspended(state),
            monty::Session::Running(state) => monty::SessionRef::Running(state),
        };
        Ok(Some(monty::dump(
            &dump.script_name,
            dump.type_check.as_ref(),
            &dump.module_stubs,
            state,
        )?))
    };
    match rebase() {
        Ok(Some(rebased)) => *bytes = rebased,
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%error, "runtime: could not rebase tool stubs; restoring original snapshot")
        }
    }
}

/// Top-level function or variable declarations in the checker's generated .pyi.
fn stub_name(line: &str) -> Option<&str> {
    if let Some(function) = line
        .strip_prefix("async def ")
        .or_else(|| line.strip_prefix("def "))
    {
        return function.split_once('(').map(|(name, _)| name);
    }
    let (name, _) = line.split_once(':')?;
    (!name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .then_some(name)
}

/// One session's runtime for one turn (08 §4).
pub struct Repl {
    pool: Arc<Pool>,
    cfg: ReplConfig,
    cx: RunCx,
    /// `None` between a crash and the next cell (re-checked-out lazily).
    // Monty's callback is Send, not Sync; exclusive access needs no locking.
    checkout: Option<Mutex<Checkout>>,
    mounts: Vec<MountSpec>,
    /// `<spill_dir>/<session>`: the `/spill` mount's host side; inner tool
    /// images are snapshotted here (52 §7.1).
    spill: PathBuf,
    dump_path: PathBuf,
    names_path: PathBuf,
    /// `<session>.lost`: a `<runtime>` line the turn-end dump could not
    /// deliver, read once by the next open (131 D3).
    lost_path: PathBuf,
    /// Last good dump: restored into a fresh checkout after a crash.
    last_dump: Option<Snapshot>,
    names: BTreeMap<String, Slot>,
    candidates: BTreeSet<String>,
    /// All module-scope names bound in committed cells (including `for`/`with`/
    /// tuple/indented bindings omitted from the `bindings:` footer), used so
    /// rebinding a persisted global to a new type is never refused by `ty`.
    committed_names: BTreeSet<String>,
    /// Bound name → the `import`/`from` line of a run cell that bound it;
    /// prepended to a later cell that uses the name so the checker knows it.
    imports: BTreeMap<String, String>,
    /// Names removed via `unbind()` during the current cell; cleared from the
    /// worker's heap and type stubs once `drive` returns.
    pending_unbind: Vec<String>,
    out_seq: u32,
    /// `<runtime>` line prepended to the next cell result.
    lost: Option<String>,
    /// Why the last worker was dropped after a failed dump (131 D7); cleared
    /// by a fresh checkout.
    dead_cause: Option<String>,
    /// Dumps above this get the size footer ([`DUMP_SOFT_BYTES`]; tests lower it).
    soft_bytes: u64,
    /// The size footer went out this turn.
    size_warned: bool,
    /// Inner calls the last `drive` finished as not run (created, never awaited).
    unawaited: usize,
    /// The reuse hint went out in a cell footer this turn (one `Repl` = one turn).
    hinted: bool,
    /// The batch's working copy of the todo list while `todo` is in
    /// `cx.local`: the loop sets it before a cell and reads it back after.
    pub(crate) todo: Vec<Todo>,
    /// The `set_status` calls cells of this batch made (212 §8), in order, while
    /// `set_status` is in `cx.local`: the loop takes them after the cell and applies each.
    pub(crate) status: Vec<status::Applied>,
    /// What a cell's `set_status` needs from the session (212 §8, §11): the loop sets it
    /// before a cell; `None` refuses the call.
    pub(crate) status_cx: Option<status::Cx>,
    /// Inner tool calls cells made since the loop last took the count, `todo` and
    /// `set_status` excluded: the status nudge's counter (212 §10).
    pub(crate) inner_calls: u32,
    /// Names of all inner theuth tools invoked by the last cell (for guardrail inspection).
    pub(crate) inner_call_names: Vec<String>,
    /// Whether any cell called `remind_me_in` or `cancel_reminder` since the
    /// loop last drained it.
    pub(crate) reminder_touched: bool,
    /// Concept ids cells read in full since the loop last took them (`knowledge_get`, the
    /// relevant rows of `peek_memory`; 10 §7, 212 §4.3).
    pub(crate) knowledge_read: Vec<String>,
    /// Trigger-tool `(name, args)` invoked inside the last cell for immediate
    /// knowledge-hint attachment on the enclosing python result (01a2589c-e717).
    pub(crate) trigger_calls: Vec<(String, Value)>,
    /// 235: the log index behind `log_*` in `cx.local` (set by the loop, like `status_cx`).
    pub(crate) log: Option<crate::log_index::LogIndex>,
    /// 235 §7: isolated-memory session set when the desk has `isolated_memory`; `None` = all.
    pub(crate) log_allowed: Option<Vec<SessionId>>,
    /// 235: log tool calls made from cells this turn (for `log: turn`).
    pub(crate) log_calls: u32,
    /// 235: elapsed milliseconds of log tool calls made from cells this turn.
    pub(crate) log_ms: u64,
}

impl Repl {
    /// Check out a worker and restore the session's dump if there is one.
    /// Never fails: a failed restore (or checkout) leaves a fresh/empty
    /// runtime and the first cell result says so.
    pub async fn open(pool: &Arc<Pool>, session: SessionId, data_dir: &Path, cx: RunCx) -> Repl {
        Self::open_with(pool, session, data_dir, cx, MAX_MEMORY, DUMP_SOFT_BYTES).await
    }

    /// [`Repl::open`] with the worker heap limit and the soft dump cap as
    /// parameters (tests cross them with small objects).
    pub(crate) async fn open_with(
        pool: &Arc<Pool>,
        session: SessionId,
        data_dir: &Path,
        cx: RunCx,
        max_memory: usize,
        soft_bytes: u64,
    ) -> Repl {
        let specs = specs(&cx).await;
        let cfg = session_repl_config(&specs, "", max_memory);
        let dir = data_dir.join("runtime");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!("runtime dir {}: {e}", dir.display());
        }
        let dump_path = dir.join(format!("{session}.monty"));
        let names_path = dir.join(format!("{session}.names.json"));
        let lost_path = dir.join(format!("{session}.lost"));
        let (mut names, mut imports) = read_names(&names_path);
        // The turn-end dump failed last time: its line opens this turn (D3).
        let mut lost = std::fs::read_to_string(&lost_path)
            .ok()
            .map(|s| s.trim_end().to_owned());
        if lost.is_some() {
            let _ = std::fs::remove_file(&lost_path);
        }
        // D6: metadata first — never read an oversize dump into memory.
        let size = std::fs::metadata(&dump_path).map(|m| m.len()).unwrap_or(0);
        let mut committed_names: BTreeSet<String> = names.keys().cloned().collect();
        let last_dump = if size > DUMP_HARD_BYTES {
            let stale = dump_path.with_extension("stale");
            let _ = std::fs::rename(&dump_path, &stale);
            let held =
                render_slots(names.iter()).map_or_else(String::new, |s| format!(" It held: {s}."));
            let line = format!(
                "<runtime> saved state ({} MB) exceeds the restore cap ({} MB) and was set aside as {}; the runtime is empty.{held}",
                mb(size),
                mb(DUMP_HARD_BYTES),
                stale.display()
            );
            tracing::warn!(session = %session, "{line}");
            note(&mut lost, line);
            names.clear();
            imports.clear();
            committed_names.clear();
            None
        } else {
            std::fs::read(&dump_path).ok().map(|mut bytes| {
                if let Some(fresh) = cfg.type_check_stubs.as_deref() {
                    rebase_dump_stubs(&mut bytes, None, fresh);
                }
                committed_names.extend(committed_user_names(&bytes));
                Snapshot {
                    bytes,
                    names: names.clone(),
                    imports: imports.clone(),
                    committed_names: committed_names.clone(),
                }
            })
        };
        let candidates = names.keys().cloned().collect();
        let spill = cx.spill_dir.join(session.to_string());
        let mounts = session_mounts(&cx.cwd, &spill);
        let mut repl = Repl {
            pool: Arc::clone(pool),
            cfg,
            cx,
            checkout: None,
            mounts,
            spill,
            last_dump,
            dump_path,
            names_path,
            lost_path,
            names,
            candidates,
            committed_names,
            imports,
            pending_unbind: Vec::new(),
            out_seq: 0,
            lost,
            dead_cause: None,
            soft_bytes,
            size_warned: false,
            unawaited: 0,
            hinted: false,
            todo: Vec::new(),
            status: Vec::new(),
            status_cx: None,
            inner_calls: 0,
            inner_call_names: Vec::new(),
            reminder_touched: false,
            knowledge_read: Vec::new(),
            trigger_calls: Vec::new(),
            log: None,
            log_allowed: None,
            log_calls: 0,
            log_ms: 0,
        };
        if let Err(e) = repl.ensure_checkout().await {
            tracing::warn!("python runtime checkout failed: {e}");
        }
        repl
    }

    /// Take a worker if we have none; restore the last dump into it. A dump
    /// that will not restore is renamed `.stale` and reported via `lost`.
    /// A checkout whose worker was taken (memory kill, crash, timeout:
    /// `worker_id()` is `None` once poisoned) counts as absent (131 D4).
    async fn ensure_checkout(&mut self) -> Result<(), PoolError> {
        match self.checkout.as_mut().map(Mutex::get_mut) {
            Some(c) if c.worker_id().is_some() => return Ok(()),
            Some(_) => {
                tracing::warn!(session = %self.cx.session, "runtime: dropping a dead checkout");
                self.checkout = None;
                self.roll_back();
            }
            None => {}
        }
        let mut c = self.checkout_warning().await?;
        if let Some(snap) = &self.last_dump {
            let mut quiet = on_print_sync(|_, _| {});
            if let Err(e) = c.restore(snap.bytes.clone(), Vec::new(), &mut quiet).await {
                tracing::warn!(
                    "runtime restore failed for {}: {e}",
                    self.dump_path.display()
                );
                let _ = std::fs::rename(&self.dump_path, self.dump_path.with_extension("stale"));
                let held = render_slots(self.names.iter())
                    .map_or_else(String::new, |s| format!(" It held: {s}."));
                note(
                    &mut self.lost,
                    format!(
                        "<runtime> saved state could not be restored ({e}); the runtime is empty.{held}"
                    ),
                );
                self.last_dump = None;
                self.names.clear();
                self.candidates.clear();
                self.committed_names.clear();
                self.imports.clear();
                self.pending_unbind.clear();
                drop(c);
                c = self.checkout_warning().await?;
            }
        }
        self.checkout = Some(Mutex::new(c));
        self.dead_cause = None;
        Ok(())
    }

    /// D5: the inventory back to what `last_dump` was taken with (empty
    /// without one); the names the rollback dropped, for the model.
    fn roll_back(&mut self) -> Vec<String> {
        let (names, imports, committed_names) = match &self.last_dump {
            Some(s) => (
                s.names.clone(),
                s.imports.clone(),
                s.committed_names.clone(),
            ),
            None => Default::default(),
        };
        let dropped = self
            .names
            .keys()
            .filter(|n| !names.contains_key(*n))
            .cloned()
            .collect();
        self.candidates = names.keys().cloned().collect();
        self.names = names;
        self.imports = imports;
        self.committed_names = committed_names;
        self.pending_unbind.clear();
        dropped
    }

    /// `Pool::checkout`, which waits without a timeout for a worker: after
    /// 5 s one WARN names the ceiling (08 §9), then the wait goes on.
    async fn checkout_warning(&mut self) -> Result<Checkout, PoolError> {
        let checkout = self.pool.checkout(&self.cfg);
        tokio::pin!(checkout);
        tokio::select! {
            c = &mut checkout => c,
            () = tokio::time::sleep(Duration::from_secs(5)) => {
                tracing::warn!(
                    session = %self.cx.session,
                    "python worker pool exhausted ({REPL_POOL_MAX} in use), waiting for a turn to end"
                );
                checkout.await
            }
        }
    }

    /// Stubs follow the live tool set without losing the heap. Load restores
    /// the dump's own typing state, so rebase its harness declarations before
    /// handing it to a fresh checkout.
    async fn refresh_stubs(&mut self) {
        let fresh = managed_stubs(&specs(&self.cx).await, "");
        if self.cfg.type_check_stubs.as_deref() == Some(fresh.as_str()) {
            return;
        }
        if let Some(snapshot) = &mut self.last_dump {
            rebase_dump_stubs(
                &mut snapshot.bytes,
                self.cfg.type_check_stubs.as_deref(),
                &fresh,
            );
        }
        self.cfg.type_check_stubs = Some(fresh);
        if let Some(c) = self.checkout.take() {
            tracing::info!(session = %self.cx.session, "runtime: tool set changed, refreshing stubs");
            if let Err(e) = c.into_inner().finish().await {
                tracing::debug!("runtime checkout finish: {e}");
            }
        }
    }

    /// Full inventory line for the compaction head; `None` when nothing is tracked.
    pub fn render_inventory(&self) -> Option<String> {
        render_slots(self.names.iter())
    }

    /// Run one cell (08 §4.1, §3.3, §6, §5). `call_id` is the `python` tool
    /// call's id; inner calls are `"{call_id}.{n}"`.
    /// Boxed so `Repl::run`'s multi-`drive` future does not bloat `Turn::execute`'s
    /// debug stack frame.
    pub fn run<'a>(
        &'a mut self,
        call_id: &'a str,
        code: &'a str,
    ) -> futures::future::BoxFuture<'a, ToolOutput> {
        Box::pin(self.run_inner(call_id, code))
    }

    async fn run_inner(&mut self, call_id: &str, code: &str) -> ToolOutput {
        self.refresh_stubs().await;
        if let Err(e) = self.ensure_checkout().await {
            return self.finish_output(
                format!("RuntimeError: runtime unavailable ({e})"),
                true,
                Vec::new(),
            );
        }
        let cell_names = candidates(code);
        self.candidates.extend(cell_names.iter().cloned());
        let before = self.names.clone();
        // Imports from earlier cells that this cell uses go in front of the
        // checked source (08 §4.6): the checker only knows what it checked.
        let prelude = prelude(&self.imports, code, &cell_names);
        let (mut src, mut offset) = if prelude.is_empty() {
            (code.to_owned(), 0)
        } else {
            (format!("{prelude}\n{code}"), prelude.lines().count())
        };

        let mut stdout = String::new();
        // 52 §7.1: every inner image this cell produced, in call/file order,
        // snapshotted as each inner result arrived. Owned by this call so a
        // dropped (cancelled) cell drops it and nothing reaches the next cell.
        let mut files = Vec::new();
        let mut on_print = on_print_sync(|_, t| stdout.push_str(t));
        let mut outcome = self
            .drive(&src, Vec::new(), false, call_id, &mut files, &mut on_print)
            .await;
        if offset > 0
            && let Err(PoolError::Typing(diag)) = &outcome
            && DIAG_RES[0]
                .captures_iter(diag)
                .any(|c| c[1].parse::<usize>().is_ok_and(|l| l <= offset))
        {
            // The prelude itself fails (a module no longer available): the
            // cell as written, its own diagnostics.
            src = code.to_owned();
            offset = 0;
            outcome = self
                .drive(&src, Vec::new(), false, call_id, &mut files, &mut on_print)
                .await;
        }
        let mut used_redeclare = false;
        if let Err(PoolError::Typing(diag)) = &outcome {
            let errors = diag_errors(diag);
            let mut known: BTreeSet<String> = self.committed_names.clone();
            known.extend(self.names.keys().cloned());
            if let Some(targets) = redeclare_targets_known(&errors, &src, &known) {
                // The checker declared each persisted name with the type it had
                // in `repl_type_stubs.pyi`; a sentinel-wrapped `Any` redeclaration
                // lets the cell rebind it, and `dump(true)` strips the sentinel
                // block and recycles the checkout so subsequent cells type-check
                // against the latest assignment rather than `Any`.
                let mut retry = String::from(REDECLARE_BEGIN);
                retry.push_str("from typing import Any as _Any\n");
                for n in &targets {
                    retry.push_str(&format!("{n}: _Any\n"));
                }
                retry.push_str(REDECLARE_END);
                retry.push_str(&src);
                let outcome2 = self
                    .drive(
                        &retry,
                        Vec::new(),
                        false,
                        call_id,
                        &mut files,
                        &mut on_print,
                    )
                    .await;
                if !matches!(outcome2, Err(PoolError::Typing(_))) {
                    offset += 3 + targets.len();
                    used_redeclare = outcome2.is_ok();
                    outcome = outcome2;
                }
            } else if all_unresolved_held(&errors, &self.names) {
                tracing::info!(
                    target: "runtime",
                    session = %self.cx.session,
                    "type check skipped: every unresolved name is in the heap"
                );
                outcome = self
                    .drive(&src, Vec::new(), true, call_id, &mut files, &mut on_print)
                    .await;
            }
        }
        drop(on_print);

        if outcome.is_ok() {
            for n in &cell_names {
                self.imports.remove(n);
            }
            self.imports.extend(import_lines(code));
            self.committed_names.extend(extract_bound_names(code));
        }
        let (mut body, is_error) = match outcome {
            Ok(v) => (render_value(&stdout, &v), false),
            Err(PoolError::Runtime(exc)) if exc.exc_type() != ExcType::MemoryError => {
                let mut text = exc.to_string();
                if exc.exc_type() == ExcType::NameError
                    && let Some(max_depth) = self.cx.spawn_limit
                    && let Some(cap) = NAME_ERROR_RE.captures(&text)
                    && is_subagent_tool(&cap[1])
                {
                    text = subagent_unavailable(&cap[1], max_depth);
                }
                if text.contains("gather() does not yet support keyword arguments") {
                    text.push_str(&format!(
                        "\nhint: monty's asyncio.gather takes positional awaitables only (no return_exceptions=); \
                         wrap each call in a small async helper that catches its exception instead. \
                         The {} tool calls created before the error were not run.",
                        self.unawaited
                    ));
                }
                (join_out(&stdout, &text), true)
            }
            Err(PoolError::Typing(diag)) => {
                return self.finish_output(
                    format!(
                        "type check failed (nothing ran; your variables are intact — resend the cell with the fix):\n{}",
                        name_unavailable(&rebase_lines(&diag, offset), self.cx.spawn_limit)
                    ),
                    true,
                    files,
                );
            }
            Err(e) => {
                // Worker gone (crash, memory limit, timeout, protocol): the heap
                // is untrusted; restore the previous dump into a fresh worker.
                let cause = match (&e, self.dead_cause.take()) {
                    (PoolError::Finished, Some(c)) => {
                        format!("worker was lost earlier: {c}; this call: {e}")
                    }
                    _ => e.to_string(),
                };
                self.checkout = None;
                let dropped = self.roll_back();
                let restored = match self.ensure_checkout().await {
                    Ok(()) if self.lost.is_none() => "state restored to after the previous cell",
                    _ => "state could not be restored",
                };
                let gone = if dropped.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; names bound since the last save are gone: {}",
                        dropped.join(", ")
                    )
                };
                return self.finish_output(
                    format!("RuntimeError: runtime crashed ({cause}); {restored} — this cell's effects are lost{gone}"),
                    true,
                    files,
                );
            }
        };

        // Bind oversize stdout as `outN` and probe the candidate names. The
        // checker only learns names from type-checked source (never from
        // `inputs`, never `_`-prefixed), so a checked placeholder declares the
        // name and the probe's input then overwrites its value.
        let mut cell_names = cell_names;
        let mut inputs = Vec::new();
        if stdout.chars().count() > RUN_OUTPUT_CHARS {
            self.out_seq += 1;
            let name = format!("out{}", self.out_seq);
            body = render_capped(&stdout, &name, &body);
            let mut quiet = on_print_sync(|_, _| {});
            if let Err(e) = self
                .drive(
                    &format!("{name} = ''"),
                    Vec::new(),
                    false,
                    "",
                    &mut Vec::new(),
                    &mut quiet,
                )
                .await
            {
                tracing::warn!("runtime: declaring {name}: {e}");
            }
            self.candidates.insert(name.clone());
            cell_names.insert(name.clone());
            inputs.push((name, MontyObject::string(stdout)));
        }
        let unbound = std::mem::take(&mut self.pending_unbind);
        let mut to_clear = Vec::new();
        for name in unbound {
            if cell_names.contains(&name) {
                self.candidates.insert(name);
            } else {
                inputs.push((name.clone(), MontyObject::none()));
                to_clear.push(name);
            }
        }
        if !to_clear.is_empty() {
            // Relax the worker's committed type stubs for unbound names so a later
            // cell can re-bind them with any type. `_Any` stays out of the
            // inventory (`_`-prefixed) and bare annotations are runtime no-ops.
            let mut relax = String::from("from typing import Any as _Any\n");
            for name in &to_clear {
                relax.push_str(&format!("{name}: _Any\n"));
            }
            let mut quiet = on_print_sync(|_, _| {});
            if let Err(e) = self
                .drive(&relax, Vec::new(), false, "", &mut Vec::new(), &mut quiet)
                .await
            {
                tracing::warn!("runtime: relaxing unbound types: {e}");
            }
        }
        if !self.candidates.is_empty() || !inputs.is_empty() {
            self.probe(inputs).await;
            self.imports.retain(|n, _| self.names.contains_key(n));
        }
        // Names this cell assigned, plus any tracked slot whose type or length
        // moved (a mutation through a call); the rest is one `bindings()` away.
        let changed = self
            .names
            .iter()
            .filter(|(n, s)| cell_names.contains(*n) || before.get(*n) != Some(s));
        if let Some(line) = footer(&slot_items(changed), !self.hinted) {
            self.hinted = true;
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(&line);
        }
        // The result is sealed before the dump: a failed dump's `<runtime>`
        // line belongs to the next cell ("after the previous cell"), and at
        // turn end to the sidecar.
        let mut out = self.finish_output(body, is_error, files);
        if let Some(size) = self.dump(used_redeclare).await
            && size > self.soft_bytes
            && !self.size_warned
        {
            self.size_warned = true;
            let largest = self.largest_bindings(3).await;
            out.content.push('\n');
            out.content.push_str(&size_footer(size, &largest));
        }
        out
    }

    /// Prepend the pending `<runtime>` line, fill in `(no output)`, attach
    /// the cell's inner images, and scrub known secret values (37 §3.4:
    /// `open('/cwd/.env').read()` after a `write_file` that expanded a
    /// placeholder).
    fn finish_output(&mut self, body: String, is_error: bool, files: Vec<PathBuf>) -> ToolOutput {
        let body = if body.is_empty() {
            "(no output)".to_owned()
        } else {
            body
        };
        let content = match self.lost.take() {
            Some(line) => format!("{line}\n{body}"),
            None => body,
        };
        let mut out = if is_error {
            ToolOutput::err(content)
        } else {
            ToolOutput::ok(content)
        };
        out.files = files;
        tools::secrets::redact_output(&mut out);
        out
    }

    /// Hidden feed: bind `inputs` as globals and read back `(name, type, len)`
    /// for every candidate; names that came back undefined are dropped.
    async fn probe(&mut self, inputs: Vec<(String, MontyObject)>) {
        let code = probe_code(&self.candidates);
        let mut quiet = on_print_sync(|_, _| {});
        match self
            .drive(&code, inputs, true, "", &mut Vec::new(), &mut quiet)
            .await
        {
            Ok(v) if v.type_name() == "list" => {
                let mut seen = BTreeMap::new();
                for row in v.as_ref().items().unwrap_or_default() {
                    if let Some(t) = row.items()
                        && let [name, kind, len] = t.as_slice()
                        && let (Some(name), Some(kind)) = (name.as_str(), kind.as_str())
                    {
                        seen.insert(
                            name.to_owned(),
                            Slot {
                                kind: kind.to_owned(),
                                len: len.as_int().and_then(|n| usize::try_from(n).ok()),
                            },
                        );
                    }
                }
                self.candidates.retain(|n| seen.contains_key(n));
                self.names = seen;
            }
            Ok(other) => tracing::warn!("runtime probe returned {}", other.py_repr()),
            Err(e) => tracing::warn!("runtime probe failed: {e}"),
        }
    }

    /// Approximate byte size of up to `limit` largest tracked globals, sorted
    /// largest-first (ties broken by name). Only called when the once-per-turn
    /// soft-cap warning fires; falls back to tracked `Slot::len` if probing fails.
    async fn largest_bindings(&mut self, limit: usize) -> Vec<(String, u64)> {
        if self.names.is_empty() || limit == 0 {
            return Vec::new();
        }
        if self.checkout.is_none() && self.ensure_checkout().await.is_err() {
            let mut rows: Vec<(String, u64)> = self
                .names
                .iter()
                .map(|(n, s)| (n.clone(), s.len.unwrap_or(0) as u64))
                .collect();
            rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            rows.truncate(limit);
            return rows;
        }
        let code = size_probe_code(self.names.keys());
        let mut quiet = on_print_sync(|_, _| {});
        let mut rows: Vec<(String, u64)> = match self
            .drive(&code, Vec::new(), true, "", &mut Vec::new(), &mut quiet)
            .await
        {
            Ok(v) if v.type_name() == "list" => v
                .as_ref()
                .items()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|row| {
                    let t = row.items()?;
                    let [name, bytes] = t.as_slice() else {
                        return None;
                    };
                    Some((
                        name.as_str()?.to_owned(),
                        bytes.as_int().and_then(|n| u64::try_from(n).ok())?,
                    ))
                })
                .collect(),
            _ => self
                .names
                .iter()
                .map(|(n, s)| (n.clone(), s.len.unwrap_or(0) as u64))
                .collect(),
        };
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        rows.truncate(limit);
        rows
    }

    /// Dump the heap and the inventory together (atomic renames) — or
    /// neither (131 D3): a failed dump means the worker is dead or untrusted
    /// (a MemoryError kills it), so the checkout is dropped, the inventory
    /// rolls back to the last good dump's and the model hears what is gone.
    /// When `scrub_redeclares` is true, strips temporary `_Any` redeclaration
    /// blocks from `committed_stubs` and recycles the checkout so the next cell
    /// restores the scrubbed typing state. `Some(size)` of the dump on success.
    async fn dump(&mut self, scrub_redeclares: bool) -> Option<u64> {
        let c = self.checkout.as_mut()?.get_mut();
        let mut bytes = match c.dump().await {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!(session = %self.cx.session, "runtime dump failed: {e}");
                self.checkout = None;
                let dropped = self.roll_back();
                let gone = if dropped.is_empty() {
                    String::new()
                } else {
                    format!(" — names bound since then are gone: {}", dropped.join(", "))
                };
                note(
                    &mut self.lost,
                    format!(
                        "<runtime> the heap could not be saved after the previous cell ({e}); state is as of the last successful save{gone}"
                    ),
                );
                self.dead_cause = Some(e.to_string());
                return None;
            }
        };
        if scrub_redeclares {
            scrub_dump_redeclares(&mut bytes);
        }
        let rows: Vec<Entry> = self
            .names
            .iter()
            .map(|(n, s)| Entry {
                name: n.clone(),
                kind: s.kind.clone(),
                len: s.len,
                import: self.imports.get(n).cloned(),
            })
            .collect();
        match write_atomic(&self.dump_path, &bytes) {
            Err(e) => tracing::warn!("runtime dump {}: {e}", self.dump_path.display()),
            Ok(()) => {
                if let Ok(json) = serde_json::to_vec(&rows)
                    && let Err(e) = write_atomic(&self.names_path, &json)
                {
                    tracing::warn!("runtime names {}: {e}", self.names_path.display());
                }
            }
        }
        let size = bytes.len() as u64;
        self.last_dump = Some(Snapshot {
            bytes,
            names: self.names.clone(),
            imports: self.imports.clone(),
            committed_names: self.committed_names.clone(),
        });
        if scrub_redeclares
            && let Some(c) = self.checkout.take()
            && let Err(e) = c.into_inner().finish().await
        {
            tracing::debug!("runtime checkout finish after redeclare scrub: {e}");
        }
        Some(size)
    }

    /// Dump and hand the worker back to the pool (turn end). A `<runtime>`
    /// line with no cell left to carry it goes to the `.lost` sidecar for
    /// the next turn's first cell (131 D3).
    pub async fn close(mut self) {
        self.dump(false).await;
        if let Some(line) = self.lost.take()
            && let Err(e) = write_atomic(&self.lost_path, line.as_bytes())
        {
            tracing::warn!("runtime lost line {}: {e}", self.lost_path.display());
        }
        if let Some(c) = self.checkout.take()
            && let Err(e) = c.into_inner().finish().await
        {
            tracing::debug!("runtime checkout finish: {e}");
        }
    }

    /// Feed one snippet and answer every suspension until it completes.
    /// Inner tool images are snapshotted the moment each result arrives and
    /// appended to `files` in call/file order (52 §7.1).
    async fn drive(
        &mut self,
        code: &str,
        inputs: Vec<(String, MontyObject)>,
        skip_type_check: bool,
        call_id: &str,
        files: &mut Vec<PathBuf>,
        on_print: OnPrint<'_>,
    ) -> Result<MontyObject, PoolError> {
        let Self {
            checkout,
            cx,
            mounts,
            spill,
            unawaited,
            names,
            candidates,
            imports,
            pending_unbind,
            todo: todos,
            status: status_set,
            status_cx,
            inner_calls,
            inner_call_names,
            reminder_touched,
            knowledge_read,
            trigger_calls,
            log,
            log_allowed,
            log_calls,
            log_ms,
            ..
        } = self;
        let (log, log_allowed): (&Option<crate::log_index::LogIndex>, &Option<Vec<SessionId>>) =
            (log, log_allowed);
        let (cx, spill): (&RunCx, &Path) = (cx, spill);
        let checkout = checkout.as_mut().ok_or(PoolError::Finished)?.get_mut();
        let mut pending = Pending {
            calls: HashMap::new(),
            cx,
        };
        let mut n = 0u32;
        // The loop is a block so every exit — value, exception, host error —
        // falls through to the drain below.
        let out: Result<MontyObject, PoolError> = async {
            // 50 §8: the interpreter executes from the feed until it completes,
            // except while it awaits its tool calls (`ResolveFutures`), where the
            // guard is dropped and only those calls count. Holding one includes
            // the permit; a dropped `drive` (cancelled cell) drops the guard.
            let mut running = hold(cx.permit.as_ref()).await?;
            let mut ev = checkout
                .feed(
                    code,
                    inputs,
                    mounts.clone(),
                    skip_type_check,
                    &mut *on_print,
                )
                .await?;
            loop {
                ev = match ev {
                    TurnEvent::Complete(v) => return Ok(v),
                    TurnEvent::NameLookup { name, .. } => {
                        let answer = match name.as_str() {
                            "tools" | "help" | "bindings" | "unbind" => {
                                NameLookupResult::Value(MontyObject::function(name, None))
                            }
                            _ => match find_tool(cx, &name).await {
                                Some(spec) => NameLookupResult::Value(MontyObject::function(
                                    name,
                                    Some(summary(&spec.description)),
                                )),
                                None => NameLookupResult::Undefined,
                            },
                        };
                        checkout.resume_name_lookup(answer, &mut *on_print).await?
                    }
                    TurnEvent::FunctionCall {
                        function_name,
                        args,
                        call_id: fid,
                        ..
                    } => {
                        let answer = match function_name.as_str() {
                            "tools" => {
                                let query = first_arg(&args, "query").and_then(|q| q.as_str());
                                ResumeValue::Return(MontyObject::list(
                                    specs(cx)
                                        .await
                                        .iter()
                                        .map(signature)
                                        .filter(|line| query.is_none_or(|q| line.contains(q)))
                                        .map(MontyObject::string),
                                ))
                            }
                            // The whole inventory as the footer would have listed it (08 §3.3).
                            "bindings" => ResumeValue::Return(MontyObject::list(
                                slot_items(names.iter())
                                    .into_iter()
                                    .map(MontyObject::string),
                            )),
                            // Drop named persisted globals so their heap values are freed;
                            // unknown names are ignored and removed names are returned.
                            "unbind" => {
                                if args.kwargs().next().is_some() {
                                    ResumeValue::Error(MontyException::new(
                                        ExcType::TypeError,
                                        Some(
                                            "unbind(*names: str) takes positional string variable names only"
                                                .into(),
                                        ),
                                    ))
                                } else {
                                    let mut requested = Vec::new();
                                    let mut bad = false;
                                    for arg in args.args() {
                                        if let Some(s) = arg.as_str() {
                                            requested.push(s.to_owned());
                                        } else {
                                            bad = true;
                                            break;
                                        }
                                    }
                                    if bad {
                                        ResumeValue::Error(MontyException::new(
                                            ExcType::TypeError,
                                            Some(
                                                "unbind(*names: str) takes string variable names"
                                                    .into(),
                                            ),
                                        ))
                                    } else {
                                        let mut removed = Vec::new();
                                        for name in requested {
                                            if names.remove(&name).is_some() {
                                                candidates.remove(&name);
                                                imports.remove(&name);
                                                pending_unbind.push(name.clone());
                                                removed.push(MontyObject::string(name));
                                            }
                                        }
                                        ResumeValue::Return(MontyObject::list(removed))
                                    }
                                }
                            }
                            "help" => match first_arg(&args, "name").and_then(|q| q.as_str()) {
                                Some(name) => match find_tool(cx, name).await {
                                    Some(spec) => {
                                        ResumeValue::Return(MontyObject::string(help(&spec)))
                                    }
                                    None => {
                                        let msg = match cx.spawn_limit {
                                            Some(max_depth) if is_subagent_tool(name) => {
                                                subagent_unavailable(name, max_depth)
                                            }
                                            _ => format!("help: unknown tool {name:?}"),
                                        };
                                        ResumeValue::Error(MontyException::new(
                                            ExcType::ValueError,
                                            Some(msg),
                                        ))
                                    }
                                },
                                _ => ResumeValue::Error(MontyException::new(
                                    ExcType::TypeError,
                                    Some("help(name: str) takes one string argument".into()),
                                )),
                            },
                            _ => match find_tool(cx, &function_name).await {
                                Some(spec) => {
                                    n += 1;
                                    inner_call_names.push(spec.name.clone());
                                    if spec.name != todo::NAME && spec.name != status::NAME {
                                        *inner_calls += 1;
                                    }
                                    if matches!(
                                        spec.name.as_str(),
                                        "remind_me_in" | "cancel_reminder"
                                    ) {
                                        *reminder_touched = true;
                                    }
                                    let id = format!("{call_id}.{n}");
                                    let args = merge_args(&spec, &args);
                                    cx.rt
                                        .publish(AgentEvent::ToolCallStarted {
                                            session: cx.session,
                                            turn: cx.turn,
                                            call_id: id.clone(),
                                            name: spec.name.clone(),
                                            args: args.clone(),
                                        })
                                        .await;
                                    pending.calls.insert(
                                        fid,
                                        (
                                            PendingCall {
                                                seq: n,
                                                id,
                                                local: cx.local.iter().any(|s| s.name == spec.name),
                                                name: spec.name,
                                                args,
                                            },
                                            false,
                                        ),
                                    );
                                    ResumeValue::Future
                                }
                                None => match cx.spawn_limit {
                                    Some(max_depth) if is_subagent_tool(&function_name) => {
                                        ResumeValue::Error(MontyException::new(
                                            ExcType::RuntimeError,
                                            Some(subagent_unavailable(&function_name, max_depth)),
                                        ))
                                    }
                                    _ => ResumeValue::NotFound,
                                },
                            },
                        };
                        checkout.resume(answer, &mut *on_print).await?
                    }
                    TurnEvent::ResolveFutures {
                        pending_call_ids, ..
                    } => {
                        // In invocation order (gather input order), whatever order
                        // the sandbox lists the futures in.
                        let mut calls: Vec<(u32, PendingCall)> = pending_call_ids
                            .iter()
                            .filter_map(|id| {
                                pending.calls.get_mut(id).and_then(|(c, in_flight)| {
                                    if *in_flight {
                                        None
                                    } else {
                                        *in_flight = true;
                                        Some((*id, c.clone()))
                                    }
                                })
                            })
                            .collect();
                        calls.sort_unstable_by_key(|(_, c)| c.seq);
                        // Suspended computation, not execution: the calls count
                        // themselves through the registry's seam (a blocking peer
                        // send or an approval alone releases the permit; a sibling
                        // still running keeps it), and the interpreter resumes only
                        // once a permit is held again.
                        drop(running.take());
                        // `todo` and `set_status` run first, in invocation order, on the
                        // one working copy; the rest run together.
                        let mut todo_outs: Vec<Option<ToolOutput>> =
                            Vec::with_capacity(calls.len());
                        for (_, c) in &calls {
                            todo_outs.push(if !c.local {
                                None
                            } else if c.name == todo::NAME {
                                Some(todo::call(todos, c.args.clone()))
                            } else if c.name == status::NAME {
                                Some(match status_cx.as_ref() {
                                    Some(scx) => {
                                        let (out, applied) =
                                            status::call(scx, c.args.clone()).await;
                                        status_set.extend(applied);
                                        out
                                    }
                                    None => ToolOutput::err(status::REFUSED),
                                })
                            } else {
                                None
                            });
                        }
                        // Each result's images are copied as it lands: a sibling
                        // still running may overwrite the same path next.
                        let outs = join_all(calls.iter().zip(todo_outs).map(
                            |((_, c), done)| async move {
                                let is_log = c.local && crate::loop_::log_tools::is_local(&c.name);
                                let t0 = is_log.then(std::time::Instant::now);
                                let mut out = if let Some(out) = done {
                                    out
                                } else if is_log {
                                    match log {
                                        Some(log) => {
                                            crate::loop_::log_tools::run(
                                                log,
                                                cx.session,
                                                log_allowed.clone(),
                                                &c.name,
                                                c.args.clone(),
                                                &cx.spill_dir.with_file_name("log_read"),
                                            )
                                            .await
                                        }
                                        None => ToolOutput::err(format!(
                                            "{}: log index is not available in this process",
                                            c.name
                                        )),
                                    }
                                } else if c.local {
                                    match &cx.endless {
                                        Some(e) => {
                                            endless_tools::run(
                                                e,
                                                cx.session,
                                                &c.name,
                                                &c.args,
                                                &cx.spill_dir.with_file_name("zoom"),
                                            )
                                            .await
                                        }
                                        None => ToolOutput::err(format!(
                                            "{}: not available in this process",
                                            c.name
                                        )),
                                    }
                                } else {
                                    if !call_id.is_empty()
                                        && c.name
                                            == <crate::peers::WaitPeerTool as tools::Tool>::NAME
                                    {
                                        crate::peers::register_enclosing_call(
                                            cx.session, &c.id, call_id,
                                        );
                                    }
                                    cx.registry
                                        .ask(Invoke(tools::ToolCall {
                                            id: c.id.clone(),
                                            name: c.name.clone(),
                                            args: c.args.clone(),
                                            session: cx.session,
                                            quiet: false,
                                        }))
                                        .send()
                                        .await
                                        .unwrap_or_else(|e| {
                                            ToolOutput::err(format!("tool registry: {e}"))
                                        })
                                };
                                let log_elapsed = t0.map(|t| t.elapsed().as_millis() as u64);
                                if c.name == "add_mcp_server" && !out.is_error
                                    && let Some(name) = c.args.get("name").and_then(Value::as_str)
                                {
                                    // The prompt index stays cache-stable for this turn.
                                    // DescribeTools supplies registered names and applies
                                    // the same session visibility/risk gates as help().
                                    for tool in cx.registry.ask(tools::DescribeTools(Some(cx.session))).await.unwrap_or_default() {
                                        if matches!(&tool.source, tools::ToolSource::Mcp { server, .. } if server == name) {
                                            out.content.push('\n');
                                            out.content.push_str(&signature(&tool.spec));
                                        }
                                    }
                                }
                                let originals = out.files.clone();
                                snapshot_files(&mut out, spill);
                                // R3-1: the sandbox keeps its own copy; zoom's scratch goes.
                                endless_tools::discard(&c.name, &originals).await;
                                if is_log && !originals.is_empty() {
                                    crate::loop_::log_tools::discard(&ToolOutput {
                                        content: String::new(),
                                        is_error: false,
                                        files: originals,
                                        structured: None,
                                    });
                                }
                                (out, log_elapsed)
                            },
                        ))
                        .await;
                        running = hold(cx.permit.as_ref()).await?;
                        let mut results = Vec::with_capacity(calls.len());
                        for ((fid, call), (mut out, log_elapsed)) in calls.into_iter().zip(outs) {
                            if let Some(ms) = log_elapsed {
                                *log_calls += 1;
                                *log_ms += ms;
                            }
                            knowledge_read.extend(knowledge_read_ids(&call.name, &call.args, &out));
                            if crate::loop_::is_hint_trigger_tool(&call.name) {
                                trigger_calls.push((call.name.clone(), call.args.clone()));
                            }
                            let raw_display =
                                crate::diff_output::native(&out.content, out.structured.as_ref());
                            let with_record = if call.name == crate::invoke::NAME
                                && let Some(rec) = crate::invoke::take_record(cx.session, &call.id)
                            {
                                std::borrow::Cow::Owned(crate::diff_output::attach_invoke(
                                    &raw_display,
                                    &rec,
                                ))
                            } else {
                                raw_display
                            };
                            pending.calls.remove(&fid);
                            cx.rt
                                .publish(AgentEvent::ToolCallFinished {
                                    session: cx.session,
                                    turn: cx.turn,
                                    call_id: call.id,
                                    output: crate::diff_output::display(
                                        &with_record,
                                        DISPLAY_CHARS,
                                    ),
                                    is_error: out.is_error,
                                    files: out.files.clone(),
                                    mcp_app: None,
                                })
                                .await;
                            files.append(&mut out.files);
                            results.push((fid, tool_result(&call.name, out)));
                        }
                        // Ids we never registered (should not happen): fail them
                        // rather than strand the sandbox.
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
                        checkout.resume_futures(results, &mut *on_print).await?
                    }
                    // `time.sleep`/`asyncio.sleep`: the worker clamps the delay to
                    // `MAX_SLEEP`, the pool charges `MAX_TOTAL_SLEEP`, and the host
                    // waits here — the wait is suspended computation like a tool
                    // call, not interpreter execution, so the permit is released.
                    // ponytail: the async form is answered settled after the wait,
                    // so `gather(sleep(n), tool())` waits n first; register the
                    // sleep as a `pending` future if overlap matters.
                    TurnEvent::OsCall {
                        system_sleep: Some(delay),
                        ..
                    } => {
                        drop(running.take());
                        tokio::time::sleep(delay).await;
                        running = hold(cx.permit.as_ref()).await?;
                        checkout
                            .resume(ResumeValue::Return(MontyObject::none()), &mut *on_print)
                            .await?
                    }
                    TurnEvent::OsCall {
                        function_name,
                        args,
                        ..
                    } => match checkout.resume_from_mounts(&mut *on_print).await? {
                        Some(ev) => ev,
                        None => {
                            checkout
                                .resume(os_answer(&function_name, &args), &mut *on_print)
                                .await?
                        }
                    },
                };
            }
        }
        .await;
        *unawaited = pending.drain().await;
        out
    }
}

impl Drop for Repl {
    fn drop(&mut self) {
        crate::peers::clear_enclosing_calls_for_session(self.cx.session);
        crate::invoke::clear_records_for_session(self.cx.session);
    }
}

/// 50 §8: count the interpreter as executing (permit held) until the guard
/// drops; nothing to count outside a bounded turn. `Err` when the turn ended
/// or was cancelled: the cell must not resume, and the worker — left
/// mid-turn on our side — is discarded like any abandoned protocol turn.
async fn hold(permit: Option<&CellPermit>) -> Result<Option<CellRunning<'_>>, PoolError> {
    match permit {
        None => Ok(None),
        Some(p) => p.run().await.map(Some).ok_or(PoolError::Protocol(
            "turn ended while the cell awaited its tool calls".into(),
        )),
    }
}

/// Every tool a cell may await: the turn's loop-local ones, then the
/// registry's tools `cx.session` sees (a registry tool a local one shadows is out).
/// When `cx.spawn_limit` is `Some(_)`, the `"subagents"` builtin group is omitted.
async fn specs(cx: &RunCx) -> Vec<ToolSpec> {
    let registry = cx
        .registry
        .ask(ListTools(Some(cx.session)))
        .await
        .unwrap_or_default();
    let mut specs = cx.local.clone();
    specs.extend(
        registry
            .into_iter()
            .filter(|s| !cx.local.iter().any(|l| l.name == s.name)),
    );
    if cx.spawn_limit.is_some() {
        filter_subagent_specs(&mut specs);
    }
    specs
}

/// Live name resolution: the tool whose sanitised name is `ident` (a local
/// one first, then first by sorted name on a clash).
async fn find_tool(cx: &RunCx, ident: &str) -> Option<ToolSpec> {
    specs(cx)
        .await
        .into_iter()
        .find(|s| sanitize_ident(&s.name) == ident)
}

fn first_arg<'a>(args: &'a CallArgs, name: &str) -> Option<ObjectRef<'a>> {
    args.arg(0).or_else(|| args.kwarg(name))
}

/// kwargs by name; positional args in signature order; unknown kwargs pass through.
pub fn merge_args(spec: &ToolSpec, args: &CallArgs) -> Value {
    let mut obj = serde_json::Map::new();
    for (name, v) in params(&spec.schema).iter().map(|p| p.name).zip(args.args()) {
        obj.insert(name.to_owned(), from_monty(v));
    }
    for (k, v) in args.kwargs() {
        let key = k.as_str().map_or_else(|| k.py_repr(), str::to_owned);
        obj.insert(key, from_monty(v));
    }
    Value::Object(obj)
}

/// 52 §7.1: replace each inner tool image path with a snapshot under `dir`,
/// taken now so a later inner call overwriting the same path (a second
/// screenshot) cannot change what this occurrence showed. Every occurrence
/// is kept — never deduplicated by path. A file that is not a bounded image
/// is dropped and named in the output, and the result becomes an error, so
/// neither the model nor the cell mistakes the omission for success; the
/// snapshots that did succeed still travel with it. Failure text carries the
/// file name and reason only — never bytes or the full path.
fn snapshot_files(out: &mut ToolOutput, dir: &Path) {
    let mut failed = String::new();
    out.files
        .retain_mut(|f| match tools::images::snapshot(f, dir) {
            Ok(p) => {
                *f = p;
                true
            }
            Err(e) => {
                failed.push_str(&format!("\nimage dropped: {e}"));
                false
            }
        });
    if !failed.is_empty() {
        out.content.push_str(&failed);
        out.is_error = true;
    }
}

/// The concept ids one successful call put in context verbatim, for the compaction head
/// (10 §7, 212 §4.3): a `knowledge_get`'s `id`, a `peek_memory`'s relevant rows. A peek's
/// rows count only for ids the call asked for, so a memory body quoting a relevant header
/// adds nothing. Used for direct calls and a cell's inner calls alike.
pub(crate) fn knowledge_read_ids(name: &str, args: &Value, out: &ToolOutput) -> Vec<String> {
    if out.is_error {
        return Vec::new();
    }
    if name == knowledge::tools::GET {
        return args
            .get("id")
            .and_then(Value::as_str)
            .map(|id| vec![id.to_owned()])
            .unwrap_or_default();
    }
    if name != knowledge::tools::PEEK {
        return Vec::new();
    }
    let asked: Vec<&str> = args
        .get("ids")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::trim))
        .collect();
    knowledge::tools::peek_relevant_ids(&out.content)
        .filter(|id| asked.contains(id))
        .map(str::to_owned)
        .collect()
}

/// Tool output → sandbox return value or exception (08 §3.3, §4.2).
pub fn tool_result(name: &str, out: ToolOutput) -> ResumeValue {
    if out.is_error {
        let exc = if out.content.ends_with("denied by user")
            || out.content.ends_with("denied by policy")
        {
            ExcType::PermissionError
        } else if out.content.ends_with("approval timed out") {
            ExcType::TimeoutError
        } else {
            ExcType::RuntimeError
        };
        let msg = if out.content.starts_with(name) || out.content.starts_with("InvokeError") {
            out.content
        } else {
            format!("{name}: {}", out.content)
        };
        return ResumeValue::Error(MontyException::new(exc, Some(msg)));
    }
    let value = match out.structured {
        Some(v) => to_monty(&v),
        None if name == crate::invoke::NAME => MontyObject::string(out.content),
        None => match serde_json::from_str::<Value>(&out.content) {
            Ok(v @ (Value::Object(_) | Value::Array(_))) => to_monty(&v),
            _ => MontyObject::string(out.content),
        },
    };
    ResumeValue::Return(value)
}

/// OS calls no mount covers: empty environment, else the call's own default
/// (`NotHandled`). Clocks are the worker's, in the host's zone (`os_policy`).
pub fn os_answer(function_name: &str, args: &CallArgs) -> ResumeValue {
    match function_name {
        "os.getenv" => {
            ResumeValue::Return(args.arg(1).map_or_else(MontyObject::none, |d| d.to_owned()))
        }
        "os.environ" => ResumeValue::Return(MontyObject::dict(Vec::new())),
        _ => ResumeValue::NotHandled,
    }
}

/// stdout + `→ repr` for a completed cell (uncapped stdout; capping happens
/// in [`render_capped`] once the `outN` name is known).
fn render_value(stdout: &str, v: &MontyObject) -> String {
    let repr = match v.type_name() {
        "NoneType" => None,
        _ => Some(cap(&v.py_repr(), |n| {
            format!("[… {n} chars omitted; the value is in the heap — slice or search it]")
        })),
    };
    join_out(stdout, &repr.map_or(String::new(), |r| format!("→ {r}")))
}

fn join_out(stdout: &str, rest: &str) -> String {
    let out = stdout.trim_end_matches('\n');
    match (out.is_empty(), rest.is_empty()) {
        (true, _) => rest.to_owned(),
        (false, true) => out.to_owned(),
        (false, false) => format!("{out}\n{rest}"),
    }
}

/// Re-render a body whose stdout exceeded the cap, now that it is bound as `name`.
fn render_capped(stdout: &str, name: &str, body: &str) -> String {
    let trimmed = stdout.trim_end_matches('\n');
    let rest = body
        .strip_prefix(trimmed)
        .map_or("", |r| r.trim_start_matches('\n'));
    let capped = cap(trimmed, |n| {
        format!("[… {n} chars omitted; full output bound to {name} — slice or search it]")
    });
    join_out(&capped, rest)
}

/// Queue a `<runtime>` line for the next cell result, after any pending one.
fn note(lost: &mut Option<String>, line: String) {
    match lost {
        Some(l) => {
            l.push('\n');
            l.push_str(&line);
        }
        None => *lost = Some(line),
    }
}

/// Whole MiB, rounded up, for the model-facing size lines.
fn mb(bytes: u64) -> u64 {
    bytes.div_ceil(1 << 20)
}

/// Human-readable byte size for per-binding heap summaries (rounded up at KB/MB).
fn format_bytes(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{} MB", bytes.div_ceil(1 << 20))
    } else if bytes >= 1 << 10 {
        format!("{} KB", bytes.div_ceil(1 << 10))
    } else {
        format!("{bytes} B")
    }
}

/// 131 D6: the once-per-turn warning under a dump above [`DUMP_SOFT_BYTES`].
fn size_footer(size: u64, largest: &[(String, u64)]) -> String {
    if largest.is_empty() {
        return format!(
            "runtime heap is {} MB saved (above {} MB it is set aside at the next turn) — free large bindings with unbind(\"name\") or write them to a file first",
            mb(size),
            mb(DUMP_HARD_BYTES),
        );
    }
    let top: Vec<String> = largest
        .iter()
        .take(3)
        .map(|(n, b)| format!("{n} {}", format_bytes(*b)))
        .collect();
    let call_args: Vec<String> = largest
        .iter()
        .take(2)
        .map(|(n, _)| format!("{n:?}"))
        .collect();
    format!(
        "runtime heap is {} MB saved (above {} MB it is set aside at the next turn); largest: {} — free them with unbind({}) or write them to a file first",
        mb(size),
        mb(DUMP_HARD_BYTES),
        top.join(", "),
        call_args.join(", "),
    )
}

/// What [`reset_session`] removed.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct ResetReport {
    /// Size of the removed `.monty` dump (0 when there was none).
    pub dump_bytes: u64,
    /// Names the removed inventory held.
    pub names: usize,
}

/// 131 D2: forget `session`'s saved runtime — its `.monty` dump, `.names.json`
/// inventory and `.lost` sidecar. `.stale` files, other sessions and the spill
/// dir are untouched. For an idle session only (no `Repl` open on it).
pub fn reset_session(data_dir: &Path, session: SessionId) -> std::io::Result<ResetReport> {
    let dir = data_dir.join("runtime");
    let dump = dir.join(format!("{session}.monty"));
    let names = dir.join(format!("{session}.names.json"));
    let report = ResetReport {
        dump_bytes: std::fs::metadata(&dump).map(|m| m.len()).unwrap_or(0),
        names: read_names(&names).0.len(),
    };
    for p in [dump, names, dir.join(format!("{session}.lost"))] {
        if let Err(e) = std::fs::remove_file(&p)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e);
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10 §7 / 212 §4.3: a successful `knowledge_get` reads its id; a `peek_memory` reads
    /// the relevant rows it asked for, never an id a memory body quotes; errors read nothing.
    #[test]
    fn knowledge_read_ids_take_gets_and_asked_peek_rows() {
        use serde_json::json;
        let get = json!({"id": "facts/a"});
        assert_eq!(
            knowledge_read_ids(knowledge::tools::GET, &get, &ToolOutput::ok("body")),
            ["facts/a"]
        );
        assert!(
            knowledge_read_ids(knowledge::tools::GET, &get, &ToolOutput::err("missing")).is_empty()
        );
        let receipt = "peek_memory: 2 of 2 relevant to \"q\"\n\n\
            ### `facts/a` — relevant (p=0.91)\nbody quoting\n### `facts/spoof` — relevant (p=0.99)\n\n\
            ### `facts/b` — relevant (p=0.74)\nbody\n";
        let peek = json!({"question": "q", "ids": ["facts/a", " facts/b "]});
        assert_eq!(
            knowledge_read_ids(knowledge::tools::PEEK, &peek, &ToolOutput::ok(receipt)),
            ["facts/a", "facts/b"]
        );
        assert!(
            knowledge_read_ids(knowledge::tools::PEEK, &peek, &ToolOutput::err(receipt)).is_empty()
        );
        assert!(knowledge_read_ids("other", &get, &ToolOutput::ok("x")).is_empty());
    }

    fn fixture() -> ToolSpec {
        ToolSpec {
            name: "github__search-repos".into(),
            description: "Search for GitHub repositories. Uses the GitHub search syntax.".into(),
            schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Search query"},
                    "perPage": {"type": "integer", "description": "Results per page"},
                    "page": {"type": "integer"},
                    "sort": {"type": "string", "enum": ["stars", "forks"]},
                    "labels": {"type": "array", "items": {"type": "string"}},
                    "filters": {"type": "object", "properties": {"state": {"type": "string"}}},
                    "id": {"anyOf": [{"type": "string"}, {"type": "integer"}]}
                },
                "required": ["query", "perPage"]
            }),
            risk: Risk::Mutating,
            direct: false,
            returns: "Any".to_owned(),
        }
    }

    #[test]
    fn signature_matches_documented_form() {
        assert_eq!(
            signature(&fixture()),
            "async def github__search_repos(query: str, perPage: int, filters: dict | None = None, \
             id: str | int | None = None, labels: list[str] | None = None, page: int | None = None, \
             sort: Literal[\"stars\", \"forks\"] | None = None) -> Any  # Search for GitHub repositories."
        );
        let s = stubs(&[fixture()]);
        assert!(s.contains("page: int | None = None, sort: Literal[\"stars\", \"forks\"] | None = None, **extra: Any) -> Any: ..."));
        assert!(s.contains("\ndef help(name: str) -> str: ...\n"));
        let h = help(&fixture());
        assert!(h.contains("  filters  dict {state: str}"), "{h}");
        assert!(
            h.contains("  query    str  ") && h.contains("  required   Search query\n"),
            "{h}"
        );
    }

    /// read-file-images: the runtime index shows only [`summary`] (first
    /// sentence, ≤ [`SUMMARY_CHARS`]); for `read_file` and `read_url` it must
    /// still say they return images, and the standing guidance says how to
    /// look at one.
    #[test]
    fn index_lines_and_guidance_name_images() {
        for line in [
            summary(&tools::Tool::description(&tools::fs::ReadFile)),
            summary(&web::tools::fetch_description(&[])),
        ] {
            assert!(
                line.contains("image") && line.contains("picture") && !line.ends_with('…'),
                "{line}"
            );
        }
        let scratch = crate::test_dir("image-guidance");
        let prompt = crate::frame::baseline(
            scratch.path(),
            None,
            "",
            "",
            None,
            None,
            false,
            false,
            false,
        );
        let guidance = prompt.split("## Guidance").nth(1).unwrap_or_default();
        assert!(
            guidance.contains("To look at an image") && guidance.contains("`read_file(path)`"),
            "{prompt}"
        );
    }

    /// The footer never outgrows [`FOOTER_CHARS`], whatever the namespace
    /// holds; the overflow is a count, and the hint is the caller's choice.
    #[test]
    fn footer_is_capped_regardless_of_namespace_size() {
        for n in [1usize, 5, 40, 600, 5000] {
            let names: BTreeMap<String, Slot> = (0..n)
                .map(|i| {
                    (
                        format!("w_result_{i}"),
                        Slot {
                            kind: "str".into(),
                            len: Some(30_000 + i),
                        },
                    )
                })
                .collect();
            let items = slot_items(names.iter());
            for hint in [true, false] {
                let line = footer(&items, hint).unwrap();
                assert!(
                    line.len() <= FOOTER_CHARS,
                    "{n}/{hint}: {} chars: {line}",
                    line.len()
                );
                assert_eq!(line.starts_with(FOOTER_HINT), hint, "{line}");
                assert!(line.contains("w_result_0 (str, 30000)"), "{line}");
                if n >= 600 {
                    assert!(line.contains(" more"), "{line}");
                } else if n == 1 {
                    assert!(!line.contains(" more"), "{line}");
                }
            }
        }
        assert_eq!(footer(&[], true), None);
        // one oversize item still yields a bounded line, not an empty prefix
        let huge = vec!["x".repeat(FOOTER_CHARS * 2)];
        let line = footer(&huge, false).unwrap();
        assert!(
            line.len() <= FOOTER_CHARS && line.ends_with("… +1 more"),
            "{line}"
        );
    }

    /// A tool is defined for the model exactly once: direct tools are absent
    /// from the runtime index; with `runtime_only: false` the index is empty.
    /// The bridge set is the same filter.
    #[test]
    fn runtime_index_excludes_direct_tools() {
        let runtime_only = fixture();
        let direct = ToolSpec {
            name: "ask_user".into(),
            direct: true,
            ..fixture()
        };
        let specs = [runtime_only, direct.clone()];
        let block = prompt_block(&specs, true);
        assert!(block.contains("async def github__search_repos("));
        assert!(!block.contains("async def ask_user("), "{block}");
        assert_eq!(
            indexed(&specs, true)
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["github__search-repos"]
        );
        assert!(!prompt_block(&[fixture(), direct], false).contains("async def "));
        assert_eq!(
            indexed(&specs, false).count(),
            0,
            "every tool direct: nothing to bridge"
        );
    }

    /// 86 RUNTIME-BRIDGE: the cell a guessed direct call runs as, and the
    /// literal that carries its arguments through any quoting.
    #[test]
    fn bridge_cell_and_py_str_literal() {
        assert_eq!(py_str_literal(""), "''");
        assert_eq!(py_str_literal("{}"), "'{}'");
        assert_eq!(py_str_literal(r#"{"a":"it's"}"#), r#"'{"a":"it\'s"}'"#);
        assert_eq!(py_str_literal("a\\b"), "'a\\\\b'");
        assert_eq!(py_str_literal("l1\nl2\r\tx"), "'l1\\nl2\\r\\tx'");
        assert_eq!(py_str_literal("héllo → 日本"), "'héllo → 日本'");

        assert_eq!(
            bridge_cell("knowledge_get", &serde_json::json!({"id": "facts/x"})),
            "import json as _j\n_v = await knowledge_get(**_j.loads('{\"id\":\"facts/x\"}'))\n_v"
        );
        assert_eq!(
            bridge_cell("list_dir", &Value::Null),
            "import json as _j\n_v = await list_dir(**_j.loads('{}'))\n_v"
        );
        assert_eq!(
            bridge_cell("github__search-repos", &serde_json::json!({})),
            "import json as _j\n_v = await github__search_repos(**_j.loads('{}'))\n_v"
        );
    }

    #[test]
    fn sanitize() {
        assert_eq!(sanitize_ident("a-b.c"), "a_b_c");
        assert_eq!(sanitize_ident("9lives"), "_9lives");
    }

    #[test]
    fn inventory_candidates() {
        let code = "import json\nimport collections as col\nfrom re import compile as rx, search\n\
                    x = 1\ny: int = 2\nz == 3\nw += 1\nif x:\n    inner = 5\n\
                    async def f():\n    pass\nclass K:\n    pass\n_hidden = 1\ntools = 3\n";
        let got: Vec<String> = candidates(code).into_iter().collect();
        assert_eq!(got, ["K", "col", "f", "json", "rx", "search", "x", "y"]);
    }

    #[test]
    fn prelude_picks_used_unbound_imports() {
        let imports: BTreeMap<String, String> = import_lines(
            "import re\nimport collections as col\nfrom os import path, sep\nx = 1\nif x:\n    import json\n",
        )
        .collect();
        assert_eq!(
            imports.keys().map(String::as_str).collect::<Vec<_>>(),
            ["col", "path", "re", "sep"]
        );
        assert_eq!(imports["sep"], "from os import path, sep");
        let code = "col.Counter(re.findall('a', s))\nsep = '/'\npath";
        assert_eq!(
            prelude(&imports, code, &candidates(code)),
            "from os import path, sep\nimport collections as col\nimport re"
        );
        assert_eq!(
            prelude(&imports, "json.loads(x)", &candidates("json.loads(x)")),
            ""
        );
    }

    /// Captured from `import re` (prelude) + `x = 1\nre.compile(x)`: the
    /// model's lines shift, the prelude line vanishes, the stdlib snippet
    /// under `stdlib/re.pyi` keeps its numbers.
    #[test]
    fn rebase_lines_shifts_locations_and_gutters() {
        let diag = "error[no-matching-overload]: No overload of function `compile` matches arguments\n \
                    --> main.py:3:1\n  |\n1 | import re\n2 | x = 1\n3 | re.compile(x)\n  | ^^^^^^^^^^^^^\n\
                    info: First overload defined here\n   --> stdlib/re.pyi:261:1\n    |\n\
                    261 | / @overload\n262 | | def compile(pattern: AnyStr, flags: _FlagsType = 0) -> Pattern[AnyStr]: ...\n    |\n\
                    info: Possible overloads for function `compile`:\n";
        assert_eq!(
            rebase_lines(diag, 1),
            "error[no-matching-overload]: No overload of function `compile` matches arguments\n \
             --> main.py:2:1\n  |\n1 | x = 1\n2 | re.compile(x)\n  | ^^^^^^^^^^^^^\n\
             info: First overload defined here\n   --> stdlib/re.pyi:261:1\n    |\n\
             261 | / @overload\n262 | | def compile(pattern: AnyStr, flags: _FlagsType = 0) -> Pattern[AnyStr]: ...\n    |\n\
             info: Possible overloads for function `compile`:\n"
        );
        assert_eq!(rebase_lines(diag, 0), diag);
    }

    /// Captured diagnostics classify into the two retries — or neither.
    #[test]
    fn typing_retry_classification() {
        let names: BTreeMap<String, Slot> = ["m", "items", "out1"]
            .into_iter()
            .map(|n| {
                (
                    n.to_owned(),
                    Slot {
                        kind: "int".into(),
                        len: None,
                    },
                )
            })
            .collect();
        let src = "import re\nfor m in items:\n    pass\nm = 'x'";
        let assign = "error[invalid-assignment]: Object of type `int` is not assignable to `Match[str] | None`\n \
                      --> main.py:2:5\n  |\n2 | for m in items:\n  |     ^\n\
                      error[invalid-assignment]: Object of type `Literal[\"x\"]` is not assignable to `Match[str] | None`\n \
                      --> main.py:4:5\n  |\n4 | m = 'x'\n  |     ^^^\n";
        let errors = diag_errors(assign);
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].0, "invalid-assignment");
        assert_eq!(
            redeclare_targets(&errors, src, &names),
            Some(BTreeSet::from(["m".to_owned()]))
        );
        assert!(!all_unresolved_held(&errors, &names));

        let unresolved = "error[unresolved-reference]: Name `out1` used when not defined\n \
                          --> main.py:1:5\n  |\n1 | len(out1)\n  |     ^^^^\n";
        let errors = diag_errors(unresolved);
        assert!(all_unresolved_held(&errors, &names));
        assert_eq!(redeclare_targets(&errors, "len(out1)", &names), None);
        let typo = unresolved.replace("out1", "nope");
        assert!(!all_unresolved_held(&diag_errors(&typo), &names));

        // follow-on errors ride along with the rebinding (retry is attempted,
        // a failure returns the original); an assignment to a name the heap
        // lacks is the model's own error
        let mixed = format!("{assign}{unresolved}");
        assert_eq!(
            redeclare_targets(&diag_errors(&mixed), src, &names),
            Some(BTreeSet::from(["m".to_owned()]))
        );
        assert!(!all_unresolved_held(&diag_errors(&mixed), &names));
        let fresh = "error[invalid-assignment]: Object of type `int` is not assignable to `str`\n \
                     --> main.py:1:1\n  |\n1 | z: str = 1\n  | ^\n";
        assert_eq!(
            redeclare_targets(&diag_errors(fresh), "z: str = 1", &names),
            None
        );
    }

    #[test]
    fn bound_names_and_redeclare_scrub_cover_loops_utf8_and_blocks() {
        let code = "\
for o in (10070, 12055): pass
async for a, b in pairs:
    pass
if True:
    T = \"café→ü; # not a comment\"
    c = d = 1
with ctx() as w:
    pass
try:
    x = 1; y = 2
except Exception as err:
    pass
def fn():
    local_only = 99
class Cls:
    class_local = 100
obj.attr = 1
arr[0] = 2
";
        let got: Vec<String> = extract_bound_names(code).into_iter().collect();
        assert_eq!(
            got,
            [
                "Cls", "T", "a", "b", "c", "d", "err", "fn", "o", "w", "x", "y"
            ]
        );

        let mut stubs = format!(
            "{STUBS_BEGIN}def tools() -> list[str]: ...\n{STUBS_END}\n\
             T = \"café→ü\"\n\
             {REDECLARE_BEGIN}from typing import Any as _Any\nT: _Any\n{REDECLARE_END}T = \"/Users/sky/café→ü\"\n"
        );
        assert!(strip_redeclare_blocks(&mut stubs));
        assert!(!stubs.contains(REDECLARE_BEGIN));
        assert!(!stubs.contains("T: _Any"));
        assert!(stubs.contains("T = \"café→ü\"\n"));
        assert!(stubs.contains("T = \"/Users/sky/café→ü\"\n"));
        assert!(!strip_redeclare_blocks(&mut stubs));
    }

    #[test]
    fn json_round_trip() {
        let v = serde_json::json!({"a": [1, 2.5, null, true, "s"], "b": {"c": {}}});
        assert_eq!(from_monty(to_monty(&v).as_ref()), v);
        let d = MontyObject::dict([(MontyObject::int(1), MontyObject::string("a"))]);
        assert_eq!(from_monty(d.as_ref()), serde_json::json!({"1": "a"}));
    }

    /// 171 §6.2: the static scan refuses packages, files and processes without a pool; the
    /// type check refuses a typing error and runs nothing (a raising cell passes).
    #[tokio::test]
    async fn monty_sufficient_scans_then_type_checks_without_running() {
        assert_eq!(monty_sufficient(None, "sum([1, 2, 3])").await, Ok(()));
        let pandas = monty_sufficient(None, "import pandas as pd\npd.read_csv('x')").await;
        assert!(pandas.unwrap_err().contains("pandas"));
        assert!(monty_sufficient(None, "open('x').read()").await.is_err());
        let Some(pool) = monty_pool().await else {
            return;
        };
        // A worker of another protocol version (a stale `monty` on PATH) cannot check.
        let probe = async {
            let mut c = pool.checkout(&ReplConfig::default()).await?;
            let mut quiet = on_print_sync(|_, _| {});
            let fed = c.feed("1", Vec::new(), Vec::new(), true, &mut quiet).await;
            let _ = c.finish().await;
            fed.map(|_| ())
        };
        if let Err(e) = probe.await {
            eprintln!("monty worker unusable ({e}); skipping the type check");
            return;
        }
        assert_eq!(
            monty_sufficient(Some(&pool), "total = sum([1, 2, 3])\ntotal").await,
            Ok(())
        );
        assert!(monty_sufficient(Some(&pool), "x: int = 'a'").await.is_err());
        assert_eq!(
            monty_sufficient(Some(&pool), "raise ValueError('ran')").await,
            Ok(())
        );
        // 171F B10: the reason is Monty's own error on the user's line; B10b: a name an
        // earlier cell bound is not a refusal.
        let rows = "rows: list[dict[str, str | float]] = [{\"usd\": 1.0, \"k\": \"a\"}]\n\
                    total = sum(r[\"usd\"] for r in rows)";
        let why = monty_sufficient(Some(&pool), rows).await.unwrap_err();
        assert!(
            why.contains("No overload") && why.starts_with("line 2: "),
            "{why}"
        );
        assert_eq!(
            monty_sufficient(Some(&pool), "print(rows_from_before)").await,
            Ok(())
        );
    }

    /// A pool over `$THEUTH_MONTY_WORKER` (any binary that serves
    /// `<binary> subprocess`, e.g. a debug `t`), else the `monty` binary on
    /// `PATH` (the test runner is not a worker); `None`, with a note, when
    /// neither exists so the test skips.
    #[cfg(not(any(target_os = "ios", feature = "inproc-monty")))]
    async fn monty_pool() -> Option<Arc<Pool>> {
        let monty = std::env::var_os("THEUTH_MONTY_WORKER")
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(|| {
                std::env::var_os("PATH").and_then(|path| {
                    std::env::split_paths(&path)
                        .map(|d| d.join("monty"))
                        .find(|p| p.is_file())
                })
            });
        let Some(monty) = monty else {
            eprintln!("no THEUTH_MONTY_WORKER and monty not on PATH; skipping");
            return None;
        };
        let pool = open_pool(&monty, 1).await;
        if pool.is_none() {
            eprintln!("monty pool failed to start; skipping");
        }
        pool
    }

    #[cfg(any(target_os = "ios", feature = "inproc-monty"))]
    async fn monty_pool() -> Option<Arc<Pool>> {
        Some(open_inproc_pool(2))
    }

    async fn run_cx(dir: &Path) -> RunCx {
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.to_path_buf());
        let registry = tools::registry::start(&rt).await.unwrap();
        RunCx {
            session: SessionId::new(),
            turn: TurnId::new(),
            rt,
            registry,
            spill_dir: dir.join("spill"),
            cwd: dir.to_path_buf(),
            permit: None,
            local: Vec::new(),
            endless: None,
            spawn_limit: None,
        }
    }

    async fn mcp_live_cx(dir: &Path) -> RunCx {
        let cx = run_cx(dir).await;
        if ActorRef::<tools::Mcp>::lookup(tools::MCP_ACTOR)
            .ok()
            .flatten()
            .is_some_and(|a| !a.is_alive())
        {
            kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(tools::MCP_ACTOR);
        }
        cx.registry
            .ask(tools::SetApprovals {
                session: Some(cx.session),
                enabled: false,
                clear: false,
            })
            .await
            .unwrap();
        tools::mcp::start(&cx.rt, cx.registry.clone(), tools::Policy::default())
            .await
            .unwrap();
        cx
    }

    fn mcp_live_entry() -> Value {
        serde_json::json!({"command": "python3", "args": [
            concat!(env!("CARGO_MANIFEST_DIR"), "/../tools/tests/mcp_live.py")
        ]})
    }

    #[test]
    fn mcp_live_watcher_refreshes_an_existing_python_checkout() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let dir = tempdir();
            let cx = mcp_live_cx(dir.path()).await;
            let mut repl = Repl::open(&pool, cx.session, dir.path(), cx.clone()).await;
            let out = repl
                .run(
                    "write",
                    &format!(
                        "marker = 'kept'\nawait write_file(path={:?}, content={:?})",
                        dir.path().join("mcp/watched.json").to_string_lossy(),
                        mcp_live_entry().to_string()
                    ),
                )
                .await;
            assert!(!out.is_error, "{}", out.content);
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if specs(&cx).await.iter().any(|s| s.name == "live_echo") {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .expect("watcher registers within five seconds");
            let out = repl
                .run(
                    "next",
                    "assert marker == 'kept'\nreply = await live_echo(value=marker)\nprint(reply)",
                )
                .await;
            assert!(
                !out.is_error && out.content.contains("live:kept:"),
                "watcher's next cell must refresh stubs without losing globals: {}",
                out.content
            );
            assert!(
                prompt_block(&specs(&cx).await, true)
                    .contains("async def live_echo(value: str) -> Any")
            );
            repl.close().await;
        });
    }

    #[test]
    fn mcp_live_remove_refreshes_restored_stubs() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let dir = tempdir();
            let cx = mcp_live_cx(dir.path()).await;
            ActorRef::<tools::Mcp>::lookup(tools::MCP_ACTOR)
                .unwrap()
                .unwrap()
                .ask(tools::AddServer {
                    name: "live".into(),
                    entry: mcp_live_entry(),
                })
                .await
                .unwrap();
            let mut repl = Repl::open(&pool, cx.session, dir.path(), cx.clone()).await;
            let out = repl
                .run(
                    "before",
                    "reply = await live_echo(value='before')\nprint(reply)",
                )
                .await;
            assert!(
                !out.is_error && out.content.contains("live:before:"),
                "{}",
                out.content
            );
            let out = repl
                .run("remove", "await remove_mcp_server(name='live')")
                .await;
            assert!(!out.is_error, "{}", out.content);
            let out = repl.run("next", "await live_echo(value='gone')").await;
            assert!(
                out.is_error
                    && out.content.starts_with("type check failed")
                    && out.content.contains("live_echo"),
                "removed tool must be absent from restored stubs: {}",
                out.content
            );
            assert!(!prompt_block(&specs(&cx).await, true).contains("async def live_echo("));
            repl.close().await;
        });
    }

    /// `set_mcp_hidden` on a chat reaches its subagent's live runtime at once: the next
    /// cell's function set (type-check stubs) and the `## Runtime` index lose the tool and a
    /// call of it is refused; showing it again brings it back. The runtime is never
    /// restarted by hand and keeps its globals throughout.
    #[test]
    fn hidden_tool_leaves_and_rejoins_the_live_runtime() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let dir = tempdir();
            let cx = run_cx(dir.path()).await;
            let parent = SessionId::new();
            cx.registry
                .tell(tools::SetParent {
                    session: cx.session,
                    parent,
                })
                .await
                .unwrap();
            std::fs::write(dir.path().join("seen.txt"), "x").unwrap();
            let listing = format!(
                "reply = await list_dir(path={:?})\nprint(marker, reply)",
                dir.path().to_string_lossy()
            );
            let hide = |hidden: bool| tools::SetHidden {
                session: parent,
                tools: vec!["list_dir".into()],
                hidden,
            };
            let mut repl = Repl::open(&pool, cx.session, dir.path(), cx.clone()).await;
            let out = repl
                .run("before", &format!("marker = 'kept'\n{listing}"))
                .await;
            assert!(
                !out.is_error && out.content.contains("seen.txt"),
                "{}",
                out.content
            );

            cx.registry.ask(hide(true)).await.unwrap();
            assert!(!prompt_block(&specs(&cx).await, true).contains("async def list_dir("));
            let out = repl.run("hidden", &listing).await;
            assert!(
                out.is_error && out.content.contains("list_dir"),
                "a hidden tool must be gone from the runtime: {}",
                out.content
            );
            assert!(find_tool(&cx, "list_dir").await.is_none());

            cx.registry.ask(hide(false)).await.unwrap();
            assert!(prompt_block(&specs(&cx).await, true).contains("async def list_dir("));
            let out = repl.run("shown", &listing).await;
            assert!(
                !out.is_error && out.content.contains("kept") && out.content.contains("seen.txt"),
                "a shown tool must be back, globals intact: {}",
                out.content
            );
            repl.close().await;
        });
    }

    /// 206: a builtin switched off harness-wide (`set_builtins_disabled`, here by its
    /// category key) leaves the live runtime at the next cell and comes back when switched
    /// on again, globals intact.
    #[test]
    fn builtins_disabled_tool_leaves_and_rejoins_the_live_runtime() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let dir = tempdir();
            let cx = run_cx(dir.path()).await;
            std::fs::write(dir.path().join("seen.txt"), "x").unwrap();
            let listing = format!(
                "reply = await list_dir(path={:?})\nprint(marker, reply)",
                dir.path().to_string_lossy()
            );
            let switch = |disabled: bool| tools::SetBuiltinsDisabled {
                names: vec![tools::category_key("files")],
                disabled,
            };
            let mut repl = Repl::open(&pool, cx.session, dir.path(), cx.clone()).await;
            let out = repl
                .run("before", &format!("marker = 'kept'\n{listing}"))
                .await;
            assert!(
                !out.is_error && out.content.contains("seen.txt"),
                "{}",
                out.content
            );

            cx.registry.ask(switch(true)).await.unwrap();
            assert!(!prompt_block(&specs(&cx).await, true).contains("async def list_dir("));
            let out = repl.run("off", &listing).await;
            assert!(
                out.is_error && out.content.contains("list_dir"),
                "a disabled builtin must be gone from the runtime: {}",
                out.content
            );
            assert!(find_tool(&cx, "list_dir").await.is_none());

            cx.registry.ask(switch(false)).await.unwrap();
            assert!(prompt_block(&specs(&cx).await, true).contains("async def list_dir("));
            let out = repl.run("on", &listing).await;
            assert!(
                !out.is_error && out.content.contains("kept") && out.content.contains("seen.txt"),
                "a switched-on builtin must be back, globals intact: {}",
                out.content
            );
            repl.close().await;
        });
    }

    /// A whole MCP server hidden for a chat (`mcp:<server>`) before its tools register stays
    /// hidden from a subagent's live runtime once they do, and showing it again brings
    /// them back at the next cell.
    #[test]
    fn hidden_server_stays_out_of_the_runtime_when_its_tools_register_later() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let dir = tempdir();
            let cx = mcp_live_cx(dir.path()).await;
            let parent = SessionId::new();
            cx.registry
                .tell(tools::SetParent {
                    session: cx.session,
                    parent,
                })
                .await
                .unwrap();
            let hide = |hidden: bool| tools::SetHidden {
                session: parent,
                tools: vec![tools::mcp_server_key("live")],
                hidden,
            };
            cx.registry.ask(hide(true)).await.unwrap();
            ActorRef::<tools::Mcp>::lookup(tools::MCP_ACTOR)
                .unwrap()
                .unwrap()
                .ask(tools::AddServer {
                    name: "live".into(),
                    entry: mcp_live_entry(),
                })
                .await
                .unwrap();
            let all = cx.registry.ask(ListTools(None)).await.unwrap();
            assert!(all.iter().any(|s| s.name == "live_echo"), "registered");
            assert!(!prompt_block(&specs(&cx).await, true).contains("async def live_echo("));
            let mut repl = Repl::open(&pool, cx.session, dir.path(), cx.clone()).await;
            let out = repl.run("hidden", "await live_echo(value='x')").await;
            assert!(
                out.is_error && out.content.contains("live_echo"),
                "{}",
                out.content
            );

            cx.registry.ask(hide(false)).await.unwrap();
            let out = repl
                .run(
                    "shown",
                    "reply = await live_echo(value='back')\nprint(reply)",
                )
                .await;
            assert!(
                !out.is_error && out.content.contains("live:back:"),
                "{}",
                out.content
            );
            repl.close().await;
        });
    }

    /// The popover's switch on an `off` server: `set_mcp_gate(live, null, null)` +
    /// `mcp_start` reaches a live runtime at its next cell; the chat's `mcp:live` hide
    /// still keeps it out of that chat's subagent; `off` stops it everywhere.
    #[test]
    fn switching_a_server_on_and_off_reaches_a_live_runtime() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let dir = tempdir();
            std::fs::create_dir_all(dir.path().join("mcp")).unwrap();
            std::fs::write(
                dir.path().join("mcp/config.yaml"),
                "servers:\n  live:\n    risk: off\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("mcp/live.json"),
                mcp_live_entry().to_string(),
            )
            .unwrap();
            let cx = mcp_live_cx(dir.path()).await;
            let parent = SessionId::new();
            cx.registry
                .tell(tools::SetParent {
                    session: cx.session,
                    parent,
                })
                .await
                .unwrap();
            let mcp = ActorRef::<tools::Mcp>::lookup(tools::MCP_ACTOR)
                .unwrap()
                .unwrap();
            let gate = |gate| tools::SetGate {
                server: "live".into(),
                tool: None,
                gate,
            };
            let mut repl = Repl::open(&pool, cx.session, dir.path(), cx.clone()).await;
            let out = repl.run("off", "await live_echo(value='x')").await;
            assert!(out.is_error, "{}", out.content);

            mcp.ask(gate(None)).await.unwrap();
            mcp.ask(tools::StartServer {
                name: "live".into(),
            })
            .await
            .unwrap();
            let out = repl
                .run("on", "reply = await live_echo(value='on')\nprint(reply)")
                .await;
            assert!(
                !out.is_error && out.content.contains("live:on:"),
                "{}",
                out.content
            );

            let hide = |hidden: bool| tools::SetHidden {
                session: parent,
                tools: vec![tools::mcp_server_key("live")],
                hidden,
            };
            cx.registry.ask(hide(true)).await.unwrap();
            let out = repl.run("hidden", "await live_echo(value='x')").await;
            assert!(out.is_error, "{}", out.content);
            cx.registry.ask(hide(false)).await.unwrap();

            mcp.ask(gate(Some(tools::Gate::Off))).await.unwrap();
            assert!(!prompt_block(&specs(&cx).await, true).contains("async def live_echo("));
            let out = repl.run("stopped", "await live_echo(value='x')").await;
            assert!(out.is_error, "{}", out.content);
            repl.close().await;
        });
    }

    #[test]
    fn mcp_live_stub_rebase_preserves_an_unreadable_dump() {
        let mut bytes = b"MONTY\0\xff\xfforiginal".to_vec();
        let original = bytes.clone();
        rebase_dump_stubs(&mut bytes, Some("old"), "fresh");
        assert_eq!(
            bytes, original,
            "codec failure must not alter the snapshot handed to Load"
        );
    }

    #[test]
    fn mcp_live_stub_rebase_preserves_globals_across_cells_and_reopen() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let dir = tempdir();
            let cx = mcp_live_cx(dir.path()).await;
            let mut repl = Repl::open(&pool, cx.session, dir.path(), cx.clone()).await;
            let payload = hex::encode((0..=255u8).collect::<Vec<_>>());
            let seed = format!(
                "import json\npayload = bytes.fromhex({payload:?})\nrows = [{{'text': 'naïve\\n\\u0000', 'n': 123456789012345}}]\nalias = rows\nfactor = 7\ndef scale(value: int) -> int:\n    return value * factor"
            );
            let seeded = repl.run("seed", &seed).await;
            assert!(!seeded.is_error, "{}", seeded.content);
            let probe = "assert alias is rows\nprint(json.dumps([payload.hex(), rows, scale(6)], ensure_ascii=False, sort_keys=True))";
            let before = repl.run("before", probe).await;
            assert!(!before.is_error, "{}", before.content);
            let added = repl
                .run(
                    "add",
                    &format!(
                        "added = await add_mcp_server(name='live', command='python3', args={})",
                        mcp_live_entry()["args"]
                    ),
                )
                .await;
            assert!(!added.is_error, "{}", added.content);
            let after = repl.run("after", &format!(
                "assert (await live_echo(value='globals')).startswith('live:globals:')\n{probe}"
            )).await;
            assert!(!after.is_error, "{}", after.content);
            assert_eq!(
                after.content.as_bytes(),
                before.content.as_bytes(),
                "the stub prefix rebase changed user globals"
            );
            repl.close().await;

            // A closed turn has no previous cfg in memory. The extra server
            // renames both tools, exercising missing-name declarations on reopen.
            ActorRef::<tools::Mcp>::lookup(tools::MCP_ACTOR)
                .unwrap()
                .unwrap()
                .ask(tools::AddServer {
                    name: "later".into(),
                    entry: mcp_live_entry(),
                })
                .await
                .unwrap();
            let mut repl = Repl::open(&pool, cx.session, dir.path(), cx).await;
            let reopened = repl.run("reopened", &format!(
                "assert (await later__live_echo(value='reopened')).startswith('live:reopened:')\n{probe}"
            )).await;
            assert!(!reopened.is_error, "{}", reopened.content);
            assert_eq!(
                reopened.content.as_bytes(),
                before.content.as_bytes(),
                "the missing-name rebase changed user globals"
            );
            let removed = repl.run("old-name", "await live_echo(value='gone')").await;
            assert!(
                removed.is_error && removed.content.contains("live_echo"),
                "a removed name must fail cleanly: {}",
                removed.content
            );
            repl.close().await;
        });
    }

    /// Drives a real checkout through `monty`; skipped when absent.
    #[test]
    fn capping_binds_out_name() {
        crate::with_test_registry(capping_scenario());
    }

    async fn capping_scenario() {
        let Some(pool) = monty_pool().await else {
            return;
        };
        let scratch = tempdir();
        let dir = scratch.path().to_path_buf();
        std::fs::write(dir.join("a.txt"), "hello mount").unwrap();
        let cx = run_cx(&dir).await;
        let session = cx.session;
        let mut repl = Repl::open(&pool, session, &dir, cx.clone()).await;
        let out = repl
            .run(
                "c1",
                "for i in range(3000):\n    print(f'line {i:04}')\nn = 3",
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
        assert!(
            out.content
                .contains("full output bound to out1 — slice or search it]"),
            "{}",
            out.content
        );
        assert!(out.content.starts_with("line 0000\n"));
        assert!(
            out.content.ends_with(
                "line 2999\nbindings (reuse, do not re-read; bindings() lists all): n (int) · out1 (str, 30000)"
            ),
            "{}",
            out.content
        );
        // bound as a global, visible to the type checker, survives dump/restore
        let out = repl.run("c2", "len(out1)").await;
        assert_eq!(out.content, "→ 30000", "{}", out.content);
        let out = repl.run("c3", "await nope(1)").await;
        assert!(
            out.is_error
                && out.content.starts_with(
                    "type check failed (nothing ran; your variables are intact — resend the cell with the fix):\n"
                ),
            "{}",
            out.content
        );
        // A direct tool no cell can await says so instead of "not defined".
        let out = repl.run("c3b", "await consult(question='x')").await;
        assert!(
            out.is_error
                && out
                    .content
                    .contains("`consult` is a direct tool; call it directly, not from python")
                && !out.content.contains("Name `consult` used when not defined"),
            "{}",
            out.content
        );
        let out = repl.run("c4", "r = [1, 2, 3]\nr").await;
        // second footer of the turn: bare, and only the names this cell touched
        assert_eq!(out.content, "→ [1, 2, 3]\nbindings: r (list, 3)");
        let out = repl.run("c4a", "bindings()").await;
        assert_eq!(
            out.content, "→ ['n (int)', 'out1 (str, 30000)', 'r (list, 3)']",
            "{}",
            out.content
        );
        assert_eq!(
            repl.render_inventory().as_deref(),
            Some("n (int) · out1 (str, 30000) · r (list, 3)")
        );
        // worker killed mid-session → fresh worker, previous dump restored
        #[cfg(not(any(target_os = "ios", feature = "inproc-monty")))]
        {
            let pid = repl.checkout.as_mut().unwrap().get_mut().pid().unwrap();
            std::process::Command::new("kill")
                .args(["-9", &pid.to_string()])
                .status()
                .unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            let out = repl.run("c4b", "r.append(4)\nr").await;
            assert!(
                out.is_error
                    && out.content.starts_with("RuntimeError: runtime crashed (")
                    && out.content.ends_with(
                        "state restored to after the previous cell — this cell's effects are lost"
                    ),
                "{}",
                out.content
            );
            let out = repl.run("c4c", "r").await;
            assert_eq!(out.content, "→ [1, 2, 3]");
        }
        repl.close().await;

        let mut repl = Repl::open(&pool, session, &dir, cx.clone()).await;
        let out = repl.run("c5", "r + [n]").await;
        assert_eq!(out.content, "→ [1, 2, 3, 3]");
        let out = repl.run("c6", "1/0").await;
        assert!(
            out.is_error && out.content.ends_with("ZeroDivisionError: division by zero"),
            "{}",
            out.content
        );
        // inner tool calls (positional + keyword, gathered) and the read-only mount
        let out = repl
            .run("c7", "import asyncio\nls, txt = await asyncio.gather(list_dir('/'), read_file(path='/nonexistent'))")
            .await;
        assert!(
            out.is_error && out.content.contains("RuntimeError: read_file:"),
            "{}",
            out.content
        );
        let out = repl.run("c8", "ls = await list_dir(path='/')\nmsg = ''\ntry:\n    await read_file('/nonexistent')\nexcept RuntimeError as e:\n    msg = str(e)\n(type(ls).__name__, msg[:10])").await;
        // c7's `import asyncio` bound a name on the way to its error, so the
        // reopened Repl's one hint went out there; c8 is bare.
        assert!(
            out.content
                .starts_with("→ ('str', 'read_file:')\nbindings: ls (str, "),
            "{}",
            out.content
        );
        assert!(out.content.contains(") · msg (str, "), "{}", out.content);
        let out = repl.run("c9", "open('/cwd/a.txt').read()").await;
        assert_eq!(out.content, "→ 'hello mount'");
        let out = repl
            .run("c10", "print(tools('read_file')[0][:19]); help('list_dir')")
            .await;
        // The help text holds an apostrophe (`session's`), so its repr is double-quoted.
        assert!(
            out.content.starts_with(
                "async def read_file\n→ \"async def list_dir(path: str) -> str\\n\\nList a directory"
            ),
            "{}",
            out.content
        );
        repl.close().await;

        // a corrupt dump → fresh runtime with the loss line naming what was held
        std::fs::write(
            dir.join("runtime").join(format!("{session}.monty")),
            b"garbage",
        )
        .unwrap();
        let mut repl = Repl::open(&pool, session, &dir, cx.clone()).await;
        let out = repl.run("c11", "1 + 1").await;
        assert!(
            out.content
                .starts_with("<runtime> saved state could not be restored"),
            "{}",
            out.content
        );
        assert!(
            out.content
                .contains("n (int) · out1 (str, 30000) · r (list, 3)")
                && out.content.ends_with("→ 2"),
            "{}",
            out.content
        );
        repl.close().await;
        // Same process-wide registry (`start` registers a global actor name),
        // fresh session and data dir.
        let scratch = tempdir();
        let dir = scratch.path().to_path_buf();
        inner_images_survive_overwrite_and_errors(
            &pool,
            &dir,
            RunCx {
                session: SessionId::new(),
                spill_dir: dir.join("spill"),
                cwd: dir.clone(),
                ..cx
            },
        )
        .await;
        pool.close().await;
    }

    /// A screenshot-like tool: writes a 1×1 grayscale image whose pixel is
    /// `v` to `<dir>/<name>.png` (`shot.png` by default, so successive calls
    /// overwrite the same path like a real screenshot tool). With `junk` it
    /// also lists a text file wearing `.png` and a path that does not exist.
    struct Shot(PathBuf);

    #[derive(Deserialize, JsonSchema)]
    struct ShotArgs {
        v: u8,
        name: Option<String>,
        junk: Option<bool>,
    }

    #[async_trait::async_trait]
    impl tools::Tool for Shot {
        const NAME: &'static str = "shot";
        const RISK: Risk = Risk::ReadOnly;
        type Args = ShotArgs;
        fn description(&self) -> String {
            "Take a screenshot.".into()
        }
        async fn call(&self, a: ShotArgs, _: tools::ToolCx) -> anyhow::Result<ToolOutput> {
            let mut bytes = Vec::new();
            let mut enc = png::Encoder::new(&mut bytes, 1, 1);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header()?;
            w.write_image_data(&[a.v])?;
            w.finish()?;
            let path = self
                .0
                .join(a.name.as_deref().unwrap_or("shot"))
                .with_extension("png");
            std::fs::write(&path, bytes)?;
            let mut files = vec![path];
            if a.junk.unwrap_or(false) {
                let junk = self.0.join("junk.png");
                std::fs::write(&junk, b"not a png")?;
                files.push(junk);
                files.push(self.0.join("missing.png"));
            }
            Ok(ToolOutput {
                files,
                ..ToolOutput::ok("shot")
            })
        }
    }

    fn pixel(p: &Path) -> u8 {
        let mut r = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(p).unwrap()))
            .read_info()
            .unwrap();
        let mut px = vec![0u8; r.output_buffer_size().unwrap()];
        r.next_frame(&mut px).unwrap();
        px[0]
    }

    /// 52 §7.1: inner images reach the cell result as snapshots taken when
    /// each inner result arrived, in call order, even when the same path was
    /// overwritten and even when the cell later raises; nothing carries over.
    async fn inner_images_survive_overwrite_and_errors(pool: &Arc<Pool>, dir: &Path, cx: RunCx) {
        let shot = dir.join("shot.png");
        cx.registry
            .ask(tools::registry::RegisterTool(Arc::new(Shot(
                dir.to_path_buf(),
            ))))
            .await
            .unwrap();
        let spill = dir.join("spill").join(cx.session.to_string());
        let mut repl = Repl::open(pool, cx.session, dir, cx).await;

        // Sequential overwrite: both occurrences survive, in order, as copies.
        let out = repl
            .run("c1", "a = await shot(v=1)\nb = await shot(v=2)\n(a, b)")
            .await;
        assert!(
            out.content.starts_with("→ ('shot', 'shot')"),
            "{}",
            out.content
        );
        assert_eq!(out.files.len(), 2, "{:?}", out.files);
        assert!(
            out.files
                .iter()
                .all(|f| f != &shot && f.starts_with(&spill)),
            "{:?}",
            out.files
        );
        assert_eq!([pixel(&out.files[0]), pixel(&out.files[1])], [1, 2]);
        assert_eq!(pixel(&shot), 2);

        // Gathered to distinct paths: gather input order, not completion order.
        let out = repl
            .run("c2", "import asyncio\nr = await asyncio.gather(shot(v=3, name='x'), shot(v=4, name='y'), shot(v=5, name='z'))")
            .await;
        assert!(!out.is_error, "{}", out.content);
        let px: Vec<u8> = out.files.iter().map(|f| pixel(f)).collect();
        assert_eq!(px, [3, 4, 5]);

        // A cell that raises after its screenshots still returns them.
        let out = repl
            .run("c3", "await shot(v=6)\nawait shot(v=7)\n1/0")
            .await;
        assert!(
            out.is_error && out.content.ends_with("ZeroDivisionError: division by zero"),
            "{}",
            out.content
        );
        let px: Vec<u8> = out.files.iter().map(|f| pixel(f)).collect();
        assert_eq!(px, [6, 7]);

        // A file that is not an image fails that inner call visibly — the
        // cell sees the exception, its text names the file, not the path —
        // while the good snapshot from the same result and later ones stay.
        let out = repl
            .run(
                "c4",
                "try:\n    await shot(v=8, junk=True)\nexcept RuntimeError as e:\n    err = str(e)\nawait shot(v=9)\nerr",
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
        assert!(
            out.content.contains("junk.png") && out.content.contains("missing.png"),
            "{}",
            out.content
        );
        assert!(
            !out.content.contains(dir.to_str().unwrap()),
            "{}",
            out.content
        );
        let px: Vec<u8> = out.files.iter().map(|f| pixel(f)).collect();
        assert_eq!(px, [8, 9]);

        // The next cell starts empty: no inheritance through the probe or the runtime.
        let out = repl.run("c5", "1 + 1").await;
        assert_eq!(out.content, "→ 2");
        assert!(out.files.is_empty(), "{:?}", out.files);
        repl.close().await;
    }

    /// Every `AgentEvent` on the bus, in order.
    #[derive(kameo::Actor)]
    struct Sink(tokio::sync::mpsc::UnboundedSender<AgentEvent>);

    impl kameo::message::Message<AgentEvent> for Sink {
        type Reply = ();
        async fn handle(&mut self, e: AgentEvent, _: &mut kameo::message::Context<Self, ()>) {
            let _ = self.0.send(e);
        }
    }

    /// A cell that creates tool futures and raises before awaiting them
    /// (monty's `gather` rejects keyword arguments after building the
    /// futures) finishes each started call as an error without running it,
    /// and the traceback carries the gather hint; skipped without `monty`.
    #[test]
    fn unawaited_inner_calls_are_finished_not_run() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            cx.registry
                .ask(tools::registry::RegisterTool(Arc::new(Shot(dir.clone()))))
                .await
                .unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let sink =
                kameo::actor::Spawn::spawn_with_mailbox(Sink(tx), runtime::subscriber_mailbox());
            cx.rt.subscribe::<Sink, AgentEvent>(&sink).await;
            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;
            let out = repl
                .run(
                    "c1",
                    "import asyncio\nr = await asyncio.gather(shot(v=1), shot(v=2), return_exceptions=True)",
                )
                .await;
            assert!(
                out.is_error
                    && out.content.contains(
                        "NotImplementedError: gather() does not yet support keyword arguments\n\
                         hint: monty's asyncio.gather takes positional awaitables only (no return_exceptions=); \
                         wrap each call in a small async helper that catches its exception instead. \
                         The 2 tool calls created before the error were not run.\n"
                    ),
                "{}",
                out.content
            );
            assert!(!dir.join("shot.png").exists(), "tool ran");
            let mut seen = Vec::new();
            for _ in 0..4 {
                let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                    .await
                    .expect("event")
                    .unwrap();
                seen.push(match ev {
                    AgentEvent::ToolCallStarted { call_id, .. } => (call_id, None),
                    AgentEvent::ToolCallFinished {
                        call_id,
                        output,
                        is_error,
                        files,
                        ..
                    } => {
                        assert!(is_error && files.is_empty());
                        (call_id, Some(output))
                    }
                    other => panic!("{other:?}"),
                });
            }
            let not_run = Some(NOT_AWAITED.to_owned());
            assert_eq!(
                seen,
                [
                    ("c1.1".to_owned(), None),
                    ("c1.2".to_owned(), None),
                    ("c1.1".to_owned(), not_run.clone()),
                    ("c1.2".to_owned(), not_run),
                ]
            );
            tokio::task::yield_now().await;
            assert!(rx.try_recv().is_err(), "extra event");
            repl.close().await;
        });
    }

    /// T-892: a cell that creates 4 `shell()` futures and ends normally without
    /// awaiting any of them never invokes the tool and emits terminal
    /// `ToolCallFinished { is_error: true, output: NOT_AWAITED }` for all 4;
    /// skipped without `monty`.
    #[test]
    fn unawaited_shell_futures_emit_terminal_events_on_cell_end() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct FakeShell(Arc<AtomicUsize>);

        #[derive(Deserialize, JsonSchema)]
        struct FakeShellArgs {
            #[allow(dead_code)]
            command: String,
        }

        #[async_trait::async_trait]
        impl tools::Tool for FakeShell {
            const NAME: &'static str = "shell";
            const RISK: Risk = Risk::ReadOnly;
            type Args = FakeShellArgs;
            fn description(&self) -> String {
                "fake shell".into()
            }
            async fn call(
                &self,
                _args: FakeShellArgs,
                _: tools::ToolCx,
            ) -> anyhow::Result<ToolOutput> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(ToolOutput::ok("ran"))
            }
        }

        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let runs = Arc::new(AtomicUsize::new(0));
            cx.registry
                .ask(tools::registry::RegisterTool(Arc::new(FakeShell(
                    Arc::clone(&runs),
                ))))
                .await
                .unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let sink =
                kameo::actor::Spawn::spawn_with_mailbox(Sink(tx), runtime::subscriber_mailbox());
            cx.rt.subscribe::<Sink, AgentEvent>(&sink).await;
            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;
            let out = repl
                .run(
                    "c1",
                    "f1 = shell(command='a')\nf2 = shell(command='b')\nf3 = shell(command='c')\nf4 = shell(command='d')\n42",
                )
                .await;
            assert!(!out.is_error, "{}", out.content);
            assert_eq!(runs.load(Ordering::SeqCst), 0, "unawaited shell ran");
            let mut started = Vec::new();
            let mut finished = Vec::new();
            for _ in 0..8 {
                let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                    .await
                    .expect("event")
                    .unwrap();
                match ev {
                    AgentEvent::ToolCallStarted { call_id, name, .. } => {
                        assert_eq!(name, "shell");
                        started.push(call_id);
                    }
                    AgentEvent::ToolCallFinished {
                        call_id,
                        output,
                        is_error,
                        files,
                        ..
                    } => {
                        assert!(is_error && files.is_empty());
                        assert_eq!(output, NOT_AWAITED);
                        finished.push(call_id);
                    }
                    other => panic!("{other:?}"),
                }
            }
            assert_eq!(started, ["c1.1", "c1.2", "c1.3", "c1.4"]);
            assert_eq!(finished, ["c1.1", "c1.2", "c1.3", "c1.4"]);
            tokio::task::yield_now().await;
            assert!(rx.try_recv().is_err(), "extra event");
            repl.close().await;
        });
    }

    /// T-892: cancelling (dropping) a cell while an inner call is in flight
    /// inside `ResolveFutures` still emits a terminal `ToolCallFinished` via
    /// `Pending::drop`; skipped without `monty`.
    #[test]
    fn cancelled_in_flight_inner_calls_emit_terminal_events() {
        struct BlockingShell(Arc<tokio::sync::Notify>);

        #[derive(Deserialize, JsonSchema)]
        struct BlockingShellArgs {
            #[allow(dead_code)]
            command: String,
        }

        #[async_trait::async_trait]
        impl tools::Tool for BlockingShell {
            const NAME: &'static str = "shell";
            const RISK: Risk = Risk::ReadOnly;
            type Args = BlockingShellArgs;
            fn description(&self) -> String {
                "blocking shell".into()
            }
            async fn call(
                &self,
                _args: BlockingShellArgs,
                _: tools::ToolCx,
            ) -> anyhow::Result<ToolOutput> {
                self.0.notify_one();
                std::future::pending::<anyhow::Result<ToolOutput>>().await
            }
        }

        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let entered = Arc::new(tokio::sync::Notify::new());
            cx.registry
                .ask(tools::registry::RegisterTool(Arc::new(BlockingShell(
                    Arc::clone(&entered),
                ))))
                .await
                .unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let sink =
                kameo::actor::Spawn::spawn_with_mailbox(Sink(tx), runtime::subscriber_mailbox());
            cx.rt.subscribe::<Sink, AgentEvent>(&sink).await;
            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;
            {
                let run_fut = repl.run("c1", "await shell(command='sleep 999')");
                tokio::pin!(run_fut);
                tokio::select! {
                    _ = entered.notified() => {}
                    _ = &mut run_fut => panic!("blocking shell should not finish"),
                }
            }
            let mut seen = Vec::new();
            for _ in 0..2 {
                let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                    .await
                    .expect("event")
                    .unwrap();
                seen.push(match ev {
                    AgentEvent::ToolCallStarted { call_id, .. } => (call_id, None),
                    AgentEvent::ToolCallFinished {
                        call_id,
                        output,
                        is_error,
                        ..
                    } => {
                        assert!(is_error);
                        (call_id, Some(output))
                    }
                    other => panic!("{other:?}"),
                });
            }
            assert_eq!(
                seen,
                [
                    ("c1.1".to_owned(), None),
                    ("c1.1".to_owned(), Some(CELL_ENDED_IN_FLIGHT.to_owned())),
                ]
            );
            repl.close().await;
        });
    }

    fn tempdir() -> crate::TestDir {
        crate::test_dir("repl")
    }

    /// A module imported in one cell is known to the checker in the next
    /// (the prelude), also after close/reopen; skipped without `monty`.
    #[test]
    fn imports_carry_across_cells() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;
            let out = repl.run("c1", "import re\nre.compile('a').pattern").await;
            assert_eq!(
                out.content,
                "→ 'a'\nbindings (reuse, do not re-read; bindings() lists all): re (module)"
            );
            let out = repl.run("c2", "re.compile('b').pattern").await;
            assert_eq!(out.content, "→ 'b'", "{}", out.content);
            // a diagnostic in the model's own line numbers, not the prelude's
            let out = repl.run("c3", "x = 1\nre.compile(x)").await;
            assert!(
                out.is_error
                    && out.content.contains("main.py:2:1\n")
                    && out.content.contains("\n1 | x = 1\n")
                    && out.content.contains("\n262 | | def compile("),
                "{}",
                out.content
            );
            repl.close().await;
            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;
            let out = repl.run("c4", "re.compile('c').pattern").await;
            assert_eq!(out.content, "→ 'c'", "{}", out.content);
            repl.close().await;
        });
    }

    /// A persisted name can be rebound to another type (redeclare retry),
    /// and a name the heap holds but the checker never saw (bound by a cell
    /// that then raised) is usable (skip retry); skipped without `monty`.
    #[test]
    fn persisted_names_rebind_and_resolve() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;
            let out = repl.run("c1", "import re\nm = re.match('a', 'a')").await;
            assert!(!out.is_error, "{}", out.content);
            // `for` targets are not candidates, but the probe sees `m`'s type
            // move (Match → int): a changed slot is footered, without the hint
            // the first cell already carried.
            let out = repl.run("c2", "for m in [1, 2]:\n    pass\nm + 1").await;
            assert_eq!(out.content, "→ 3\nbindings: m (int)", "{}", out.content);
            // the checker follows: later cells see the new type, no `_Any` leaks
            let out = repl.run("c3", "m = 'x'\nm * 2").await;
            assert_eq!(
                out.content, "→ 'xx'\nbindings: m (str, 1)",
                "{}",
                out.content
            );
            // a genuine error on a persisted name is still an error (the
            // checker's if it still types `m`, else the runtime's), never a run
            let out = repl.run("c4", "m + 1").await;
            assert!(
                out.is_error
                    && (out.content.contains("error[unsupported-operator]")
                        || out.content.contains("TypeError")),
                "{}",
                out.content
            );
            // bound, then the cell raised: in the heap, unknown to the checker
            let out = repl.run("c5", "k = 5\n1/0").await;
            assert!(out.is_error, "{}", out.content);
            let out = repl.run("c6", "k + 1").await;
            assert_eq!(out.content, "→ 6", "{}", out.content);
            repl.close().await;
        });
    }

    /// Regression (a): `for` loop target across cells, then rebinding to str and dict.
    #[test]
    fn persisted_for_target_can_be_rebound_across_cells() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;

            let out = repl.run("a1", "for o in (1, 2):\n    pass").await;
            assert!(!out.is_error, "a1: {}", out.content);
            let out = repl.run("a2", "for o in [4525, 4810]:\n    pass\no").await;
            assert!(
                !out.is_error && out.content.starts_with("→ 4810"),
                "a2: {}",
                out.content
            );
            let out = repl.run("a3", "o = 'x'\no").await;
            assert!(
                !out.is_error && out.content.starts_with("→ 'x'"),
                "a3: {}",
                out.content
            );
            let out = repl.run("a4", "o = {}\no").await;
            assert!(
                !out.is_error && out.content.starts_with("→ {}"),
                "a4: {}",
                out.content
            );
            repl.close().await;
            pool.close().await;
        });
    }

    /// Regression (b): string-literal globals (including ALL-CAPS and multi-byte UTF-8)
    /// can be reassigned across cells without pinning to their first `Literal[...]` type.
    #[test]
    fn persisted_string_literal_global_can_be_reassigned_with_utf8() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;

            let out = repl.run("b1", "T = \"a\"").await;
            assert!(!out.is_error, "b1: {}", out.content);
            let out = repl.run("b2", "T = \"b\"\nT").await;
            assert!(
                !out.is_error && out.content.starts_with("→ 'b'"),
                "b2: {}",
                out.content
            );
            let out = repl.run("b3", "U = \"café→ü\"").await;
            assert!(!out.is_error, "b3: {}", out.content);
            let out = repl.run("b4", "U = \"/Users/sky/café→ü\"\nU").await;
            assert!(
                !out.is_error && out.content.starts_with("→ '/Users/sky/café→ü'"),
                "b4: {}",
                out.content
            );
            // Reassigned string global remains typed as `str` (not `Any`):
            let out = repl.run("b4_typed", "U + 1").await;
            assert!(
                out.is_error && out.content.starts_with("type check failed"),
                "b4_typed expected type check error, got: {}",
                out.content
            );
            // Also verify rebinding from str to int stays typed as int.
            let out = repl.run("b5", "T = 42\nT + 1").await;
            assert!(
                !out.is_error && out.content.starts_with("→ 43"),
                "b5: {}",
                out.content
            );
            repl.close().await;
            pool.close().await;
        });
    }

    /// Regression (c): reads of persisted globals stay typed (`n = 5` rejects `n.upper()`,
    /// allows `n + 1`).
    #[test]
    fn persisted_global_reads_stay_typed() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;

            let out = repl.run("c1", "n = 5").await;
            assert!(!out.is_error, "c1: {}", out.content);
            let out = repl.run("c2", "n.upper()").await;
            assert!(
                out.is_error && out.content.starts_with("type check failed"),
                "c2 expected type check error, got: {}",
                out.content
            );
            let out = repl.run("c3", "n + 1").await;
            assert_eq!(out.content, "→ 6", "c3: {}", out.content);
            // After rebinding `n = 'hi'`, reads should still stay typed as `str`:
            let out = repl.run("c4", "n = 'hi'").await;
            assert!(!out.is_error, "c4: {}", out.content);
            let out = repl.run("c5", "n.upper()").await;
            assert_eq!(out.content, "→ 'HI'", "c5: {}", out.content);
            let out = repl.run("c6", "n + 1").await;
            assert!(
                out.is_error && out.content.starts_with("type check failed"),
                "c6 expected type check error after rebind to str, got: {}",
                out.content
            );
            repl.close().await;
            pool.close().await;
        });
    }

    /// Regression (d): rebinding and typed reads survive `.monty` dump/warm-restore.
    #[test]
    fn persisted_global_rebind_and_typing_survive_warm_restore() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;

            let out = repl
                .run("d0", "for p in (10, 20):\n    pass\nS = \"café→ü\"\nn = 5")
                .await;
            assert!(!out.is_error, "d0: {}", out.content);
            repl.close().await;

            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;
            let out = repl.run("d1", "p = 'rebound'\np").await;
            assert!(
                !out.is_error && out.content.starts_with("→ 'rebound'"),
                "d1 after restore: {}",
                out.content
            );
            let out = repl.run("d2", "S = \"updated→✓\"\nS").await;
            assert!(
                !out.is_error && out.content.starts_with("→ 'updated→✓'"),
                "d2 after restore: {}",
                out.content
            );
            let out = repl.run("d3", "n.upper()").await;
            assert!(
                out.is_error && out.content.starts_with("type check failed"),
                "d3 after restore expected type check error, got: {}",
                out.content
            );
            let out = repl.run("d4", "n + 1").await;
            assert_eq!(out.content, "→ 6", "d4 after restore: {}", out.content);
            repl.close().await;
            pool.close().await;
        });
    }

    /// `time.sleep`/`asyncio.sleep` reach the host as `system_sleep` and are
    /// waited out (beta.2 raised `RuntimeError: 'system.sleep' is not
    /// supported` while `drive` answered `NotHandled`); skipped without `monty`.
    #[test]
    fn sleeps_are_waited_host_side() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;
            let start = std::time::Instant::now();
            let out = repl
                .run(
                    "c1",
                    "import time, asyncio\nt = time.time()\ntime.sleep(0.2)\nawait asyncio.sleep(0.2)\ntime.time() - t >= 0.4",
                )
                .await;
            assert!(out.content.starts_with("→ True"), "{}", out.content);
            assert!(start.elapsed() >= Duration::from_millis(400));
            repl.close().await;
        });
    }

    /// 131 D3/D5/D7: a dump that kills the worker (MemoryError) drops the
    /// checkout, leaves `.monty`/`.names.json` at the last good save, rolls
    /// the inventory back to it, and the next cell runs in a fresh worker
    /// opening with the `<runtime>` line that names the cause and the lost
    /// names. At turn end the line goes through the `.lost` sidecar.
    /// Subprocess-only: relies on `monty_alloc::set_hard_limit` tripping
    /// during `dump()`.
    #[test]
    #[cfg(not(any(target_os = "ios", feature = "inproc-monty")))]
    fn dump_failure_keeps_heap_and_inventory_in_step() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let session = cx.session;
            let runtime = dir.join("runtime");
            let dump_path = runtime.join(format!("{session}.monty"));
            let names_path = runtime.join(format!("{session}.names.json"));
            let mut repl =
                Repl::open_with(&pool, session, &dir, cx.clone(), 32 << 20, DUMP_SOFT_BYTES).await;
            let out = repl.run("c1", "a = 1").await;
            assert!(!out.is_error, "{}", out.content);
            let good_dump = std::fs::read(&dump_path).unwrap();
            let good_names = std::fs::read(&names_path).unwrap();
            // fits the heap (worker baseline ~7 MiB under monty 1.4), but the
            // dump's copy crosses the 32 MiB limit
            let out = repl.run("c2", "b = bytes(20 << 20)").await;
            assert!(!out.is_error, "{}", out.content);
            assert!(repl.checkout.is_none(), "dead checkout kept");
            let cause = repl.dead_cause.clone().expect("dead cause");
            assert!(cause.contains("MemoryError"), "{cause}");
            assert_eq!(
                std::fs::read(&dump_path).unwrap(),
                good_dump,
                ".monty moved"
            );
            assert_eq!(
                std::fs::read(&names_path).unwrap(),
                good_names,
                "names.json moved"
            );
            assert_eq!(repl.render_inventory().as_deref(), Some("a (int)"));

            let out = repl.run("c3", "x = 1").await;
            assert!(!out.is_error, "{}", out.content);
            assert!(
                out.content.starts_with(
                    "<runtime> the heap could not be saved after the previous cell (MemoryError: "
                ) && out.content.contains(
                    "); state is as of the last successful save — names bound since then are gone: b\n"
                ),
                "{}",
                out.content
            );
            let out = repl.run("c4", "bindings()").await;
            assert_eq!(out.content, "→ ['a (int)', 'x (int)']", "{}", out.content);
            assert_eq!(
                repl.render_inventory().as_deref(),
                Some("a (int) · x (int)")
            );
            assert_eq!(repl.run("c5", "a + x").await.content, "→ 2");

            // the last cell of the turn loses its dump: no cell is left to carry
            // the line, so `close` writes it to the sidecar for the next open
            let out = repl.run("c6", "c = bytes(20 << 20)").await;
            assert!(!out.is_error, "{}", out.content);
            assert!(repl.checkout.is_none() && repl.lost.is_some());
            let lost_path = runtime.join(format!("{session}.lost"));
            repl.close().await;
            let line = std::fs::read_to_string(&lost_path).unwrap();
            assert!(
                line.starts_with(
                    "<runtime> the heap could not be saved after the previous cell (MemoryError: "
                ) && line.ends_with("names bound since then are gone: c"),
                "{line}"
            );
            let mut repl = Repl::open(&pool, session, &dir, cx.clone()).await;
            let out = repl.run("c10", "a + x").await;
            assert!(out.content.starts_with(&line), "{}", out.content);
            assert!(out.content.ends_with("\n→ 2"), "{}", out.content);
            assert!(!lost_path.exists(), "sidecar read once");
            assert!(!repl.run("c11", "1").await.content.contains("<runtime>"));
            repl.close().await;
            pool.close().await;
        });
    }

    /// 131 D6: a saved dump above the hard cap is not read; it is set aside
    /// as `.stale`, the first cell says so with the held names, and the
    /// runtime is empty.
    #[test]
    fn oversize_dump_is_set_aside_on_open() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let session = cx.session;
            let runtime = dir.join("runtime");
            std::fs::create_dir_all(&runtime).unwrap();
            let dump_path = runtime.join(format!("{session}.monty"));
            std::fs::File::create(&dump_path)
                .unwrap()
                .set_len(DUMP_HARD_BYTES + 1)
                .unwrap();
            std::fs::write(
                runtime.join(format!("{session}.names.json")),
                r#"[{"name":"p","kind":"int","len":null},{"name":"q","kind":"str","len":3}]"#,
            )
            .unwrap();
            let mut repl = Repl::open(&pool, session, &dir, cx.clone()).await;
            let out = repl.run("c1", "1 + 1").await;
            let stale = dump_path.with_extension("stale");
            assert_eq!(
                out.content,
                format!(
                    "<runtime> saved state (65 MB) exceeds the restore cap (64 MB) and was set aside as {}; the runtime is empty. It held: p (int) · q (str, 3).\n→ 2",
                    stale.display()
                )
            );
            assert!(
                stale.exists() && dump_path.exists(),
                "fresh small dump written"
            );
            assert!(std::fs::metadata(&dump_path).unwrap().len() < DUMP_HARD_BYTES);
            assert_eq!(repl.run("c2", "bindings()").await.content, "→ []");
            repl.close().await;
            pool.close().await;
        });
    }

    /// 131 D6: the soft-cap footer goes out once per turn.
    #[test]
    fn soft_cap_footer_once_per_turn() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let mut repl =
                Repl::open_with(&pool, cx.session, &dir, cx.clone(), MAX_MEMORY, 1).await;
            let out = repl.run("c1", "a = 1").await;
            let footer = out.content.lines().last().unwrap();
            assert!(
                footer.starts_with("runtime heap is ")
                    && footer.contains(&format!(
                        " MB saved (above {} MB it is set aside at the next turn); largest: a ",
                        DUMP_HARD_BYTES >> 20
                    ))
                    && footer
                        .contains(" — free them with unbind(\"a\") or write them to a file first")
                    && !footer.contains("del the large bindings"),
                "{}",
                out.content
            );
            let out = repl.run("c2", "b = 2").await;
            assert!(!out.content.contains("runtime heap is"), "{}", out.content);
            repl.close().await;
            pool.close().await;
        });
    }

    #[test]
    fn unbind_removes_global_frees_dump_and_allows_rebind_with_new_type() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let session = cx.session;
            let dump_path = dir.join("runtime").join(format!("{session}.monty"));
            let names_path = dir.join("runtime").join(format!("{session}.names.json"));
            let mut repl = Repl::open(&pool, session, &dir, cx.clone()).await;

            let out = repl.run("c1", "big = 'x' * 100000\nsmall = 1").await;
            assert!(!out.is_error, "{}", out.content);
            let dump_before = std::fs::metadata(&dump_path).unwrap().len();
            assert!(
                dump_before >= 100_000,
                "dump before unbind was {dump_before} bytes"
            );

            let out = repl.run("c2", "unbind('big', 'missing')").await;
            assert!(!out.is_error, "{}", out.content);
            assert_eq!(out.content, "→ ['big']", "{}", out.content);

            let dump_after = std::fs::metadata(&dump_path).unwrap().len();
            assert!(
                dump_after + 50_000 < dump_before,
                "expected dump to shrink after unbind: before={dump_before}, after={dump_after}"
            );
            let saved_names = std::fs::read_to_string(&names_path).unwrap();
            assert!(!saved_names.contains("\"big\""), "{saved_names}");

            let out = repl.run("c3", "bindings()").await;
            assert_eq!(out.content, "→ ['small (int)']", "{}", out.content);
            assert_eq!(repl.render_inventory().as_deref(), Some("small (int)"));

            // Re-binding the removed name with a different type must type-check and run.
            let out = repl.run("c4", "big = 5\nbig + small").await;
            assert!(!out.is_error, "{}", out.content);
            assert!(
                out.content.starts_with("→ 6"),
                "expected rebind to succeed with 6: {}",
                out.content
            );

            // Unbinding again and reopening from disk keeps it gone.
            let out = repl.run("c5", "unbind('big')").await;
            assert!(!out.is_error, "{}", out.content);
            assert_eq!(out.content, "→ ['big']", "{}", out.content);
            repl.close().await;

            let mut repl = Repl::open(&pool, session, &dir, cx.clone()).await;
            let out = repl.run("c6", "bindings()").await;
            assert_eq!(out.content, "→ ['small (int)']", "{}", out.content);
            repl.close().await;
            pool.close().await;
        });
    }

    #[test]
    fn heap_footer_names_largest_bindings_and_advises_unbind() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let mut repl =
                Repl::open_with(&pool, cx.session, &dir, cx.clone(), MAX_MEMORY, 1).await;

            let out = repl
                .run(
                    "c1",
                    "md = 'a' * 20000\nkb = 'b' * 8000\nrows = ['c' * 200 for _ in range(10)]\ntiny = 1",
                )
                .await;
            assert!(!out.is_error, "{}", out.content);
            let footer = out.content.lines().last().unwrap();
            assert!(footer.starts_with("runtime heap is "), "{footer}");
            assert!(!footer.contains("del the large bindings"), "{footer}");
            assert!(!footer.contains(" del "), "{footer}");
            assert!(footer.contains("largest: "), "{footer}");
            let pos_md = footer.find("md ").expect("md named in footer");
            let pos_kb = footer.find("kb ").expect("kb named in footer");
            let pos_rows = footer.find("rows ").expect("rows named in footer");
            assert!(pos_md < pos_kb && pos_kb < pos_rows, "{footer}");
            assert!(footer.contains("unbind(\"md\", \"kb\")"), "{footer}");

            // The suggested call works verbatim when copied.
            let out = repl.run("c2", "unbind(\"md\", \"kb\")").await;
            assert!(!out.is_error, "{}", out.content);
            assert_eq!(out.content, "→ ['md', 'kb']", "{}", out.content);
            repl.close().await;
            pool.close().await;
        });
    }

    #[test]
    fn heap_footer_handles_multibyte_utf8_names_and_values() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let mut repl =
                Repl::open_with(&pool, cx.session, &dir, cx.clone(), MAX_MEMORY, 1).await;

            let out = repl
                .run(
                    "c1",
                    "café = 'é→ü' * 2000\nnaïve_rows = ['é→ü' * 50] * 10\nz = 1",
                )
                .await;
            assert!(!out.is_error, "{}", out.content);
            let footer = out.content.lines().last().unwrap();
            assert!(footer.starts_with("runtime heap is "), "{footer}");
            assert!(footer.contains("café "), "{footer}");
            assert!(footer.contains("unbind("), "{footer}");
            assert!(!footer.contains("del the large bindings"), "{footer}");

            let out = repl.run("c2", "unbind('café')").await;
            assert!(!out.is_error, "{}", out.content);
            assert_eq!(out.content, "→ ['café']", "{}", out.content);
            repl.close().await;
            pool.close().await;
        });
    }

    /// 131 D2: the reset removes exactly the session's dump, inventory and
    /// sidecar; `.stale`, other sessions and the spill dir survive.
    #[test]
    fn reset_session_removes_dump_names_and_sidecar() {
        let scratch = tempdir();
        let dir = scratch.path().to_path_buf();
        let runtime = dir.join("runtime");
        std::fs::create_dir_all(&runtime).unwrap();
        let (s1, s2) = (SessionId::new(), SessionId::new());
        std::fs::write(runtime.join(format!("{s1}.monty")), b"12345").unwrap();
        std::fs::write(
            runtime.join(format!("{s1}.names.json")),
            r#"[{"name":"p","kind":"int","len":null},{"name":"q","kind":"str","len":3}]"#,
        )
        .unwrap();
        std::fs::write(runtime.join(format!("{s1}.lost")), b"<runtime> x").unwrap();
        std::fs::write(runtime.join(format!("{s1}.stale")), b"old").unwrap();
        std::fs::write(runtime.join(format!("{s2}.monty")), b"other").unwrap();
        std::fs::create_dir_all(dir.join("spill").join(s1.to_string())).unwrap();
        std::fs::write(dir.join("spill").join(s1.to_string()).join("f"), b"spill").unwrap();

        let r = reset_session(&dir, s1).unwrap();
        assert_eq!((r.dump_bytes, r.names), (5, 2));
        for suffix in ["monty", "names.json", "lost"] {
            assert!(!runtime.join(format!("{s1}.{suffix}")).exists(), "{suffix}");
        }
        assert!(runtime.join(format!("{s1}.stale")).exists());
        assert!(runtime.join(format!("{s2}.monty")).exists());
        assert!(dir.join("spill").join(s1.to_string()).join("f").exists());
        // idempotent: nothing to remove is not an error
        let r = reset_session(&dir, s1).unwrap();
        assert_eq!((r.dump_bytes, r.names), (0, 0));
    }

    /// 131 D3: a `.lost` sidecar opens the next turn's first cell result and
    /// is consumed by that open.
    #[test]
    fn lost_sidecar_is_read_once_on_open() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let runtime = dir.join("runtime");
            std::fs::create_dir_all(&runtime).unwrap();
            let lost_path = runtime.join(format!("{}.lost", cx.session));
            std::fs::write(
                &lost_path,
                "<runtime> the heap could not be saved after the previous cell (x)\n",
            )
            .unwrap();
            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;
            assert!(!lost_path.exists());
            let out = repl.run("c1", "1").await;
            assert_eq!(
                out.content,
                "<runtime> the heap could not be saved after the previous cell (x)\n→ 1"
            );
            assert_eq!(repl.run("c2", "2").await.content, "→ 2");
            repl.close().await;
            let mut repl = Repl::open(&pool, cx.session, &dir, cx.clone()).await;
            assert_eq!(repl.run("c3", "3").await.content, "→ 3");
            repl.close().await;
            pool.close().await;
        });
    }

    /// 131 D6 calibration (`cargo test -p agent --lib repl::measure_dump_knee -- --ignored --nocapture`):
    /// binds 8 MiB chunks under `$THEUTH_KNEE_LIMIT_MB` (default `MAX_MEMORY`)
    /// and dumps after each until the dump kills the worker; prints the
    /// largest dump that succeeded.
    #[test]
    #[ignore = "measurement, needs a worker binary"]
    fn measure_dump_knee() {
        crate::with_test_registry(async {
            let Some(pool) = monty_pool().await else {
                return;
            };
            let env_mb = |key: &str, default: usize| -> usize {
                std::env::var(key)
                    .ok()
                    .and_then(|s| s.parse::<usize>().ok())
                    .map_or(default, |mb| mb << 20)
            };
            let limit = env_mb("THEUTH_KNEE_LIMIT_MB", MAX_MEMORY);
            let chunk = env_mb("THEUTH_KNEE_CHUNK_MB", 8 << 20);
            let scratch = tempdir();
            let dir = scratch.path().to_path_buf();
            let cx = run_cx(&dir).await;
            let mut repl =
                Repl::open_with(&pool, cx.session, &dir, cx.clone(), limit, u64::MAX).await;
            let out = repl.run("c0", "chunks = []").await;
            assert!(!out.is_error, "{}", out.content);
            let mut best = 0u64;
            for step in 1.. {
                let out = repl
                    .run(
                        &format!("c{step}"),
                        &format!("chunks.append(bytes({chunk}))\nlen(chunks)"),
                    )
                    .await;
                if out.is_error || repl.checkout.is_none() {
                    eprintln!(
                        "step {step}: limit {} MiB, heap {} MiB: {} — largest dump {} MiB; cause: {:?}",
                        limit >> 20,
                        (step * chunk) >> 20,
                        if out.is_error {
                            "cell failed"
                        } else {
                            "dump failed"
                        },
                        best >> 20,
                        repl.dead_cause
                    );
                    eprintln!("{}", out.content);
                    break;
                }
                best = std::fs::metadata(dir.join("runtime").join(format!("{}.monty", cx.session)))
                    .map(|m| m.len())
                    .unwrap_or(0);
                eprintln!(
                    "step {step}: heap {} MiB, dump {} MiB ok",
                    (step * chunk) >> 20,
                    best >> 20
                );
            }
            pool.close().await;
        });
    }

    #[cfg(feature = "inproc-monty")]
    #[tokio::test]
    async fn inproc_monty_exec_persists_globals_and_resumes_async_tools() {
        let pool = open_inproc_pool(2);
        let cfg = ReplConfig {
            type_check: true,
            type_check_stubs: Some("async def echo_tool(msg: str) -> str: ...\n".to_owned()),
            ..ReplConfig::default()
        };

        // 1. Basic Python execution + stdout capture.
        let mut checkout = pool.checkout(&cfg).await.expect("checkout 1");
        assert!(checkout.worker_id().is_some());
        let mut printed = String::new();
        let mut on_print = on_print_sync(|_, chunk| printed.push_str(chunk));
        let ev = checkout
            .feed(
                "print('hello')\nx = 40 + 2\nx",
                Vec::new(),
                Vec::new(),
                false,
                &mut on_print,
            )
            .await
            .expect("cell 1");
        drop(on_print);
        assert_eq!(printed.trim(), "hello");
        match ev {
            TurnEvent::Complete(v) => assert_eq!(v.as_ref().as_int(), Some(42)),
            other => panic!("expected Complete(42), got {other:?}"),
        }

        // 2. Persisted globals across two cells.
        let mut quiet = on_print_sync(|_, _| {});
        let ev = checkout
            .feed("y = x * 2\ny", Vec::new(), Vec::new(), false, &mut quiet)
            .await
            .expect("cell 2");
        match ev {
            TurnEvent::Complete(v) => assert_eq!(v.as_ref().as_int(), Some(84)),
            other => panic!("expected Complete(84), got {other:?}"),
        }

        // 3. Async tool call suspension & resume (NameLookup -> FunctionCall -> ResolveFutures -> Complete).
        let mut ev = checkout
            .feed(
                "res = await echo_tool('ios-ready')\nf'{res}:{y}'",
                Vec::new(),
                Vec::new(),
                false,
                &mut quiet,
            )
            .await
            .expect("cell 3 start");
        let mut saw_lookup = false;
        let mut saw_call = false;
        let mut saw_resolve = false;
        let mut pending: HashMap<u32, String> = HashMap::new();
        let final_val = loop {
            ev = match ev {
                TurnEvent::Complete(v) => break v,
                TurnEvent::NameLookup { name, .. } => {
                    assert_eq!(name, "echo_tool");
                    saw_lookup = true;
                    checkout
                        .resume_name_lookup(
                            NameLookupResult::Value(MontyObject::function(name, None)),
                            &mut quiet,
                        )
                        .await
                        .expect("resume_name_lookup")
                }
                TurnEvent::FunctionCall {
                    function_name,
                    args,
                    call_id,
                    ..
                } => {
                    assert_eq!(function_name, "echo_tool");
                    let msg = args
                        .arg(0)
                        .and_then(|a| a.as_str())
                        .expect("positional msg")
                        .to_owned();
                    pending.insert(call_id, msg);
                    saw_call = true;
                    checkout
                        .resume(ResumeValue::Future, &mut quiet)
                        .await
                        .expect("resume future")
                }
                TurnEvent::ResolveFutures {
                    pending_call_ids, ..
                } => {
                    saw_resolve = true;
                    let settled = pending_call_ids
                        .into_iter()
                        .map(|id| {
                            let msg = pending.remove(&id).expect("pending call");
                            (
                                id,
                                ResumeValue::Return(MontyObject::string(format!("echo:{msg}"))),
                            )
                        })
                        .collect();
                    checkout
                        .resume_futures(settled, &mut quiet)
                        .await
                        .expect("resume_futures")
                }
                other => panic!("unexpected turn event: {other:?}"),
            };
        };
        let _ = saw_lookup;
        assert!(saw_call, "expected FunctionCall suspension");
        assert!(saw_resolve, "expected ResolveFutures suspension");
        assert_eq!(final_val.as_ref().as_str(), Some("echo:ios-ready:84"));

        // 4. Dump + restore into a fresh checkout preserves persisted state.
        let dump = checkout.dump().await.expect("dump");
        checkout.finish().await.expect("finish 1");

        let mut checkout2 = pool.checkout(&cfg).await.expect("checkout 2");
        let (reannounced, _) = checkout2
            .restore(dump, Vec::new(), &mut quiet)
            .await
            .expect("restore");
        assert!(reannounced.is_none());
        let ev = checkout2
            .feed("res", Vec::new(), Vec::new(), false, &mut quiet)
            .await
            .expect("cell 4 after restore");
        match ev {
            TurnEvent::Complete(v) => assert_eq!(v.as_ref().as_str(), Some("echo:ios-ready")),
            other => panic!("expected Complete('echo:ios-ready'), got {other:?}"),
        }
        checkout2.finish().await.expect("finish 2");
        pool.close().await;
    }

    #[test]
    fn find_session_tool_prefers_exact_and_resolves_collisions_deterministically() {
        let make = |name: &str| ToolSpec {
            name: name.to_string(),
            description: String::new(),
            schema: serde_json::json!({"type": "object", "properties": {}}),
            risk: tools::Risk::ReadOnly,
            returns: "Any".to_string(),
            direct: false,
        };
        let specs = vec![make("a-b"), make("a.b"), make("a_b")];
        assert_eq!(find_session_tool(&specs, "a_b").unwrap().name, "a_b");
        let colliding = vec![make("z.b"), make("z-b")];
        assert_eq!(find_session_tool(&colliding, "z_b").unwrap().name, "z-b");
    }

    #[cfg(feature = "inproc-monty")]
    #[tokio::test]
    async fn rebase_dump_stubs_replaces_sentinel_block_and_preserves_sync_defs() {
        let pool = Pool::new(2);
        let spec_a = ToolSpec {
            name: "old_tool".to_string(),
            description: String::new(),
            schema: serde_json::json!({"type": "object", "properties": {}}),
            risk: tools::Risk::ReadOnly,
            returns: "Any".to_string(),
            direct: false,
        };
        let spec_b = ToolSpec {
            name: "new_tool".to_string(),
            description: String::new(),
            schema: serde_json::json!({"type": "object", "properties": {}}),
            risk: tools::Risk::ReadOnly,
            returns: "Any".to_string(),
            direct: false,
        };
        let cfg1 = session_repl_config(
            std::slice::from_ref(&spec_a),
            "def deck_emit(data: Any) -> None: ...\n",
            MAX_MEMORY,
        );
        let mut quiet = on_print_sync(|_, _| {});
        let mut c1 = pool.checkout(&cfg1).await.expect("checkout 1");
        c1.feed(
            "user_val: int = 42\n",
            Vec::new(),
            Vec::new(),
            false,
            &mut quiet,
        )
        .await
        .expect("seed");
        let mut dump = c1.dump().await.expect("dump");
        c1.finish().await.expect("finish 1");

        // Warm restore passes previous = None with updated tool set + updated sync def signature.
        let fresh = managed_stubs(
            std::slice::from_ref(&spec_b),
            "def deck_emit(data: Any, durable: bool = True, section: str | None = None) -> None: ...\ndef deck_sleep(seconds: float) -> None: ...\n",
        );
        rebase_dump_stubs(&mut dump, None, &fresh);

        let parsed = monty::Dump::load(&dump).expect("parse rebased dump");
        let committed = &parsed
            .type_check
            .as_ref()
            .expect("type_check")
            .committed_stubs;
        assert!(
            !committed.contains("async def old_tool("),
            "deleted tool must be removed from managed sentinel block: {committed}"
        );
        assert!(
            committed.contains("async def new_tool("),
            "new tool must be present: {committed}"
        );
        assert!(
            committed.contains("def deck_emit(data: Any, durable: bool = True"),
            "sync def signature must be updated: {committed}"
        );
        assert!(
            committed.contains("def deck_sleep("),
            "new sync def must be added: {committed}"
        );
        assert!(
            committed.contains("user_val"),
            "user declarations must be preserved: {committed}"
        );

        // Also verify legacy dump (no sentinels) still adds missing sync `def ` stubs.
        let mut legacy = parsed;
        legacy.type_check.as_mut().unwrap().committed_stubs =
            "from typing import Any\nuser_x: int = 1\n".to_string();
        let state = match &legacy.state {
            monty::Session::Idle(s) => monty::SessionRef::Idle(s),
            monty::Session::Suspended(s) => monty::SessionRef::Suspended(s),
            monty::Session::Running(s) => monty::SessionRef::Running(s),
        };
        let mut legacy_bytes = monty::dump(
            &legacy.script_name,
            legacy.type_check.as_ref(),
            &legacy.module_stubs,
            state,
        )
        .expect("legacy dump");
        rebase_dump_stubs(&mut legacy_bytes, None, &fresh);
        let parsed_legacy = monty::Dump::load(&legacy_bytes).expect("parse legacy");
        let legacy_stubs = &parsed_legacy.type_check.unwrap().committed_stubs;
        assert!(
            legacy_stubs.contains("def deck_emit("),
            "legacy fallback must add sync def stubs: {legacy_stubs}"
        );
        assert!(
            legacy_stubs.contains("async def new_tool("),
            "legacy fallback must add async def stubs: {legacy_stubs}"
        );
        pool.close().await;
    }

    struct AllowCommunication;
    impl tools::CommunicationAccess for AllowCommunication {
        fn enabled(&self, _: SessionId) -> bool {
            true
        }
        fn generation(&self, _: SessionId) -> Option<tokio_util::sync::CancellationToken> {
            Some(tokio_util::sync::CancellationToken::new())
        }
    }

    async fn run_cx_with_subagent_tools(dir: &Path, spawn_limit: Option<u8>) -> RunCx {
        let mut cx = run_cx(dir).await;
        cx.spawn_limit = spawn_limit;
        let _ = cx
            .registry
            .ask(tools::InstallCommunicationAccess(Arc::new(
                AllowCommunication,
            )))
            .await;
        let nodes = crate::peers::Nodes::default();
        let _ = cx
            .registry
            .ask(tools::RegisterTool(Arc::new(
                crate::peers::SpawnSubagentTool {
                    data_dir: dir.to_path_buf(),
                    nodes,
                    child_defaults: None,
                },
            )))
            .await;
        let _ = cx
            .registry
            .ask(tools::RegisterTool(Arc::new(
                crate::peers::StopSubagentTool,
            )))
            .await;
        let _ = cx
            .registry
            .ask(tools::RegisterTool(Arc::new(crate::peers::ListModelsTool)))
            .await;
        let _ = cx
            .registry
            .ask(tools::RegisterTool(Arc::new(crate::peers::WaitPeerTool)))
            .await;
        cx
    }

    #[test]
    fn depth_limit_omits_spawn_stubs_and_refuses_call() {
        crate::with_test_registry(async {
            let pool = test_pool(2).await.expect("compatible monty worker");
            let dir = tempdir();
            let limit = spawn_limit(1, crate::SessionKind::Chat, 1);
            assert_eq!(limit, Some(1));
            let cx = run_cx_with_subagent_tools(dir.path(), limit).await;

            // Sanity: communication is enabled so the unfiltered registry includes `spawn_subagent`.
            let raw_specs = cx
                .registry
                .ask(ListTools(Some(cx.session)))
                .await
                .unwrap_or_default();
            assert!(
                raw_specs.iter().any(|s| s.name == "spawn_subagent"),
                "registry must expose spawn_subagent before depth filtering"
            );

            // Prompt's Runtime functions index and Monty `.pyi` stubs omit the `"subagents"` group.
            let live_specs = specs(&cx).await;
            let pyi = stubs(&live_specs);
            let index = prompt_block(&live_specs, true);
            for name in ["spawn_subagent", "stop_subagent", "list_models"] {
                assert!(
                    !pyi.contains(&format!("async def {name}(")),
                    "stub for {name} must be omitted at max_depth:\n{pyi}"
                );
                assert!(
                    !index.contains(&format!("async def {name}(")),
                    "runtime index must omit {name} at max_depth:\n{index}"
                );
            }
            // `wait_peer` is in `"peers"` (supports `replied:<id>` on any local peer) and stays.
            assert!(
                pyi.contains("async def wait_peer("),
                "wait_peer stays in stubs:\n{pyi}"
            );

            let mut repl = Repl::open(&pool, cx.session, dir.path(), cx.clone()).await;

            // `tools("spawn")` and the rest of the `"subagents"` group return nothing;
            // non-ASCII UTF-8 query returns nothing without panicking; `wait_peer` stays.
            let out = repl.run("t1", "tools('spawn')").await;
            assert!(!out.is_error, "{}", out.content);
            assert_eq!(out.content, "→ []", "{}", out.content);

            let out = repl
                .run("t2", "tools('stop_subagent') + tools('list_models')")
                .await;
            assert!(!out.is_error, "{}", out.content);
            assert_eq!(out.content, "→ []", "{}", out.content);

            let out = repl.run("t3", "tools('spawn—é')").await;
            assert!(!out.is_error, "{}", out.content);
            assert_eq!(out.content, "→ []", "{}", out.content);

            let out = repl.run("t4", "tools('wait_peer')").await;
            assert!(!out.is_error, "{}", out.content);
            assert!(
                out.content.contains("async def wait_peer("),
                "{}",
                out.content
            );

            // Calling a filtered name yields a clear depth-limit refusal, not a bare NameError.
            let out = repl.run("t5", "await spawn_subagent(task='work')").await;
            assert!(
                out.is_error
                    && out.content.contains(
                        "spawn_subagent is unavailable: this session is at the subagent depth limit (agent.subagents.max_depth = 1)"
                    )
                    && !out.content.contains("Name `spawn_subagent` used when not defined")
                    && !out.content.contains("NameError"),
                "{}",
                out.content
            );

            let out = repl.run("t6", "await stop_subagent(to='child')").await;
            assert!(
                out.is_error
                    && out.content.contains(
                        "stop_subagent is unavailable: this session is at the subagent depth limit (agent.subagents.max_depth = 1)"
                    ),
                "{}",
                out.content
            );

            let out = repl.run("t7", "await list_models()").await;
            assert!(
                out.is_error
                    && out.content.contains(
                        "list_models is unavailable: this session is at the subagent depth limit (agent.subagents.max_depth = 1)"
                    ),
                "{}",
                out.content
            );

            let out = repl.run("t8", "help('spawn_subagent')").await;
            assert!(
                out.is_error
                    && out.content.contains(
                        "spawn_subagent is unavailable: this session is at the subagent depth limit (agent.subagents.max_depth = 1)"
                    ),
                "{}",
                out.content
            );

            repl.close().await;
        });
    }

    #[test]
    fn below_max_depth_lists_spawn_in_tools_and_stubs() {
        crate::with_test_registry(async {
            let pool = test_pool(2).await.expect("compatible monty worker");
            let dir = tempdir();
            let base = run_cx_with_subagent_tools(dir.path(), None).await;

            // Root (depth 0, max_depth 1) and depth 1 with max_depth 2 both allow spawning.
            for (depth, max_depth) in [(0u8, 1u8), (1u8, 2u8)] {
                let limit = spawn_limit(depth, crate::SessionKind::Chat, max_depth);
                assert_eq!(limit, None);
                let cx = RunCx {
                    session: SessionId::new(),
                    turn: TurnId::new(),
                    spawn_limit: limit,
                    ..base.clone()
                };
                let live_specs = specs(&cx).await;
                let pyi = stubs(&live_specs);
                assert!(
                    pyi.contains("async def spawn_subagent(")
                        && pyi.contains("async def stop_subagent(")
                        && pyi.contains("async def list_models("),
                    "depth {depth} < max_depth {max_depth} must include subagent stubs:\n{pyi}"
                );
                let mut repl = Repl::open(&pool, cx.session, dir.path(), cx.clone()).await;
                let out = repl.run("b1", "tools('spawn')").await;
                assert!(!out.is_error, "{}", out.content);
                assert!(
                    out.content.contains("async def spawn_subagent("),
                    "depth {depth} < max_depth {max_depth} must list spawn_subagent: {}",
                    out.content
                );
                repl.close().await;
            }

            // Boundary contrast: depth 2 with max_depth 2 omits `spawn_subagent`.
            let at_limit = spawn_limit(2, crate::SessionKind::Chat, 2);
            assert_eq!(at_limit, Some(2));
            let cx = RunCx {
                session: SessionId::new(),
                turn: TurnId::new(),
                spawn_limit: at_limit,
                ..base.clone()
            };
            let mut repl = Repl::open(&pool, cx.session, dir.path(), cx.clone()).await;
            let out = repl.run("b2", "tools('spawn')").await;
            assert!(!out.is_error, "{}", out.content);
            assert_eq!(out.content, "→ []", "{}", out.content);
            repl.close().await;
        });
    }

    #[test]
    fn stream_exemption_lists_spawn_at_raw_depth_one() {
        crate::with_test_registry(async {
            let pool = test_pool(2).await.expect("compatible monty worker");
            let dir = tempdir();
            let base = run_cx_with_subagent_tools(dir.path(), None).await;

            // Raw depth 1, max_depth 1: Stream is exempt (effective depth 0), Chat is not.
            assert!(crate::supervisor::can_spawn(
                1,
                crate::SessionKind::Stream,
                1
            ));
            assert!(!crate::supervisor::can_spawn(
                1,
                crate::SessionKind::Chat,
                1
            ));
            let stream_limit = spawn_limit(1, crate::SessionKind::Stream, 1);
            assert_eq!(stream_limit, None);

            let cx_stream = RunCx {
                session: SessionId::new(),
                turn: TurnId::new(),
                spawn_limit: stream_limit,
                ..base.clone()
            };
            let mut repl_stream =
                Repl::open(&pool, cx_stream.session, dir.path(), cx_stream.clone()).await;
            let out = repl_stream.run("s1", "tools('spawn')").await;
            assert!(!out.is_error, "{}", out.content);
            assert!(
                out.content.contains("async def spawn_subagent("),
                "stream at raw depth 1 must list spawn_subagent when max_depth == 1: {}",
                out.content
            );
            repl_stream.close().await;

            // Ordinary Chat session at the exact same raw depth 1, max_depth 1 omits it.
            let chat_limit = spawn_limit(1, crate::SessionKind::Chat, 1);
            assert_eq!(chat_limit, Some(1));
            let cx_chat = RunCx {
                session: SessionId::new(),
                turn: TurnId::new(),
                spawn_limit: chat_limit,
                ..base.clone()
            };
            let mut repl_chat =
                Repl::open(&pool, cx_chat.session, dir.path(), cx_chat.clone()).await;
            let out = repl_chat.run("s2", "tools('spawn')").await;
            assert!(!out.is_error, "{}", out.content);
            assert_eq!(out.content, "→ []", "{}", out.content);
            repl_chat.close().await;
        });
    }
}
