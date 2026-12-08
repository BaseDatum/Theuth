//! One-shot, schema-typed model call from a Monty Python cell (`invoke`; design doc 245).
//!
//! Signature in Python:
//! `value = await invoke(instruction, *, schema=None, model=None, effort=None, budget=None, timeout_secs=120, **vars)`
//!
//! - **One-shot**: one model call, no tools, over [`InvokeSideCall`] / [`crate::loop_::side::Side::call_cancellable`].
//! - **Default model**: the user's subagent default (`agent.subagents.model`, else the session model),
//!   with `agent.subagents.effort` when unset.
//! - **Variables**: each kwarg in `**vars` is rendered once as `<var name="NAME">…</var>` (dicts/lists
//!   as compact JSON via `serde_json`), capped at [`MAX_VARS_BYTES`] UTF-8 bytes total.
//! - **Typed result**: with `schema`, asks for JSON only, strips ```` ```json ```` fences, parses and
//!   validates in the runtime via `jsonschema`, retries once with the validation error appended, and
//!   raises `InvokeError` (carrying the error and raw model text) on a second failure or budget exhaustion.
//! - **Concurrency**: bounded per session by `agent.invoke.max_in_flight` (default 8).
//! - **Budget & limits**: writes a `model_calls` row of kind `CallKind::Invoke` (`"invoke"`),
//!   passes both the session `Budget` and the hourly `check_model_call` gate, and enforces optional
//!   per-call `budget = {"usd": ..., "calls": ...}` across the call and its schema retry.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::SideReply;
use crate::loop_::InvokeSideCall;

/// Tool name in the registry and Monty runtime.
pub const NAME: &str = "invoke";

/// Total rendered UTF-8 byte cap for all `<var name="...">…</var>` blocks combined.
pub const MAX_VARS_BYTES: usize = 200_000;

/// Default wall-clock timeout in seconds when `timeout_secs` is omitted.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;

/// Maximum number of Unicode scalar values kept in [`InvokeCallRecord::instruction_head`].
pub const INSTRUCTION_HEAD_CHARS: usize = 120;

const SYSTEM_PLAIN: &str = "You are executing a one-shot task. Follow the instruction precisely and return only the requested result with no extra commentary.";

const SYSTEM_JSON: &str = "You are executing a one-shot structured output task. Respond with ONLY valid JSON matching the provided JSON Schema. Do not include any prose before or after the JSON.";

/// Optional per-call budget cap covering one `invoke` call and its schema retry.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InvokeBudget {
    /// Maximum spend in USD for this call (including its schema retry, if any).
    #[serde(default)]
    pub usd: Option<f64>,
    /// Maximum model calls allowed for this call (including its schema retry, if any).
    #[serde(default)]
    pub calls: Option<u32>,
}

/// Arguments for [`InvokeTool`].
#[derive(Debug, Deserialize, JsonSchema)]
pub struct InvokeArgs {
    /// Task instruction for the one-shot model call.
    pub instruction: String,
    /// Optional JSON Schema object. When provided, the model must return JSON conforming
    /// to this schema (validated in the runtime, retried once on mismatch) and the parsed
    /// value is returned directly as a Python dict/value.
    #[serde(default)]
    pub schema: Option<Value>,
    /// Optional model id (`provider/model` or bare id). Omit to use the user's subagent
    /// default (`agent.subagents.model`, else the session model).
    #[serde(default)]
    pub model: Option<String>,
    /// Optional reasoning effort (`low`, `medium`, `high`, `off`, `default`, or a token
    /// budget). Omit to use the user's subagent default effort.
    #[serde(default)]
    pub effort: Option<String>,
    /// Optional per-call budget cap (`{"usd": ..., "calls": ...}`) covering this call and
    /// its schema retry.
    #[serde(default)]
    pub budget: Option<InvokeBudget>,
    /// Wall-clock timeout in seconds (default: 120).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Named variables rendered once as `<var name="NAME">…</var>` (dicts/lists as JSON).
    #[serde(flatten)]
    pub vars: Map<String, Value>,
}

/// Per-call telemetry emitted with an `invoke` call so the frontend can draw one
/// aggregated card per Python cell (`invoke ×N · model · tokens in/out · $ · failures`),
/// expanding to per-call rows (design doc 245).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct InvokeCallRecord {
    /// First ~120 chars of `instruction` (char-safe, truncated with `…`).
    pub instruction_head: String,
    /// Sorted names of `**vars` passed to the call.
    pub var_names: Vec<String>,
    /// Resolved model id that answered (or requested model / `"default"` if failed before dispatch).
    pub model: String,
    /// Total wall-clock latency across attempt(s), in milliseconds.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub latency_ms: u64,
    /// Total prompt tokens reported across attempt(s), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_in: Option<u32>,
    /// Total completion tokens reported across attempt(s), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_out: Option<u32>,
    /// Total priced cost in USD across attempt(s), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Number of schema-validation retries performed (`0` or `1`).
    pub retries: u32,
    /// Error summary if the invoke call failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Structured error raised by `invoke` (surfaced to Python as `RuntimeError: InvokeError: …`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvokeError {
    /// Human- and model-readable failure reason.
    pub message: String,
    /// Raw model response text, when a model call returned unparseable or invalid JSON.
    pub raw_text: Option<String>,
}

impl InvokeError {
    /// Error without raw model text (validation/config/budget/provider failure).
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            raw_text: None,
        }
    }

    /// Error carrying the raw model text that failed parsing or schema validation.
    pub fn with_raw(message: impl Into<String>, raw_text: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            raw_text: Some(raw_text.into()),
        }
    }
}

impl fmt::Display for InvokeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.raw_text {
            Some(raw) => write!(f, "InvokeError: {}\nraw: {raw}", self.message),
            None => write!(f, "InvokeError: {}", self.message),
        }
    }
}

impl std::error::Error for InvokeError {}

// ---------------------------------------------------------------------------
// Per-call UI record handoff (same pattern as peers::register_enclosing_call)
// ---------------------------------------------------------------------------

static RECORDS: LazyLock<Mutex<HashMap<(SessionId, String), InvokeCallRecord>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Store the UI telemetry record for `(session, call_id)` so `repl` / `loop_`
/// can attach it to `AgentEvent::ToolCallFinished` without polluting Python's return value.
pub(crate) fn store_record(session: SessionId, call_id: &str, record: InvokeCallRecord) {
    if call_id.is_empty() {
        return;
    }
    RECORDS.lock().insert((session, call_id.to_owned()), record);
}

/// Take the UI telemetry record for `(session, call_id)` when publishing `ToolCallFinished`.
pub(crate) fn take_record(session: SessionId, call_id: &str) -> Option<InvokeCallRecord> {
    if call_id.is_empty() {
        return None;
    }
    RECORDS.lock().remove(&(session, call_id.to_owned()))
}

/// Drop any uncollected records for a closed session or dropped REPL.
pub(crate) fn clear_records_for_session(session: SessionId) {
    RECORDS.lock().retain(|(s, _), _| *s != session);
}

// ---------------------------------------------------------------------------
// Validation, formatting, and JSON-schema helpers
// ---------------------------------------------------------------------------

/// First ~[`INSTRUCTION_HEAD_CHARS`] Unicode scalar values of `instruction`, collapsing
/// line breaks so the UI row preview stays one clean line. Never slices inside a UTF-8 char.
pub fn instruction_head(instruction: &str) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    let mut prev_space = true;
    for ch in instruction.trim().chars() {
        let mapped = if ch.is_whitespace() { ' ' } else { ch };
        if mapped == ' ' && prev_space {
            continue;
        }
        prev_space = mapped == ' ';
        if count >= INSTRUCTION_HEAD_CHARS {
            truncated = true;
            break;
        }
        out.push(mapped);
        count += 1;
    }
    if truncated {
        out.push('…');
    }
    out
}

/// Whether `name` is a safe ASCII identifier (`[A-Za-z_][A-Za-z0-9_]*`) that cannot
/// break the `<var name="...">` attribute syntax.
pub fn is_valid_var_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Render `**vars` once each as `<var name="NAME">…</var>` (dicts/lists as compact JSON)
/// and enforce [`MAX_VARS_BYTES`] measured in UTF-8 bytes. Returns `(rendered, var_names)`.
pub fn render_vars(vars: &Map<String, Value>) -> Result<(String, Vec<String>), InvokeError> {
    render_vars_with_cap(vars, MAX_VARS_BYTES)
}

/// Same as [`render_vars`] with an explicit byte cap (useful for boundary unit tests).
pub fn render_vars_with_cap(
    vars: &Map<String, Value>,
    cap_bytes: usize,
) -> Result<(String, Vec<String>), InvokeError> {
    let mut names = Vec::with_capacity(vars.len());
    let mut blocks = Vec::with_capacity(vars.len());
    for (name, val) in vars {
        if !is_valid_var_name(name) {
            return Err(InvokeError::new(format!(
                "invalid variable name {name:?}: variable names must be ASCII identifiers ([A-Za-z_][A-Za-z0-9_]*)"
            )));
        }
        names.push(name.clone());
        let body = match val {
            Value::String(s) => s.clone(),
            Value::Object(_) | Value::Array(_) => {
                serde_json::to_string(val).map_err(|e| InvokeError::new(format!("var `{name}` JSON encode: {e}")))?
            }
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            Value::Null => "null".to_owned(),
        };
        blocks.push(format!("<var name=\"{name}\">{body}</var>"));
    }
    let rendered = blocks.join("\n\n");
    let total_bytes = rendered.len();
    if total_bytes > cap_bytes {
        return Err(InvokeError::new(format!(
            "rendered variables size ({total_bytes} bytes) exceeds cap ({cap_bytes} bytes); chunk the input or use spawn_subagent"
        )));
    }
    Ok((rendered, names))
}

/// Strip leading/trailing markdown code fences (```` ```json ````, ```` ```JSON ````, ```` ``` ````)
/// from a model's JSON response before parsing.
pub fn strip_json_fences(raw: &str) -> &str {
    let s = raw.trim();
    if let Some(after_open) = s.strip_prefix("```") {
        // Opening fence line: optional language tag (e.g. `json`, `JSON`) up to `\n`.
        if let Some(nl) = after_open.find('\n') {
            let lang = after_open[..nl].trim();
            if lang.is_empty() || lang.eq_ignore_ascii_case("json") {
                let inner = &after_open[nl + 1..];
                let inner_trimmed = inner.trim_end();
                if let Some(body) = inner_trimmed.strip_suffix("```") {
                    return body.trim();
                }
            }
        }
    }
    s
}

/// Compile a caller-supplied JSON Schema dict via `jsonschema` (format validation off,
/// no external `$ref` retrieval — fails closed on invalid or external-ref schemas).
pub fn compile_schema(schema: &Value) -> Result<jsonschema::Validator, InvokeError> {
    if !schema.is_object() {
        return Err(InvokeError::new(
            "schema must be a JSON Schema object (dict)",
        ));
    }
    jsonschema::options()
        .should_validate_formats(false)
        .build(schema)
        .map_err(|e| InvokeError::new(format!("invalid schema: {e}")))
}

/// Strip fences, parse JSON, and validate against `validator`.
pub fn parse_and_validate(raw: &str, validator: &jsonschema::Validator) -> Result<Value, String> {
    let candidate = strip_json_fences(raw);
    let value: Value =
        serde_json::from_str(candidate).map_err(|e| format!("invalid JSON: {e}"))?;
    let errors: Vec<String> = validator
        .iter_errors(&value)
        .take(5)
        .map(|e| {
            let path = e.instance_path().to_string();
            if path.is_empty() {
                e.to_string()
            } else {
                format!("{path}: {e}")
            }
        })
        .collect();
    if errors.is_empty() {
        Ok(value)
    } else {
        Err(errors.join("; "))
    }
}

fn validate_budget(budget: &InvokeBudget) -> Result<(), InvokeError> {
    if let Some(calls) = budget.calls
        && calls == 0
    {
        return Err(InvokeError::new(
            "budget.calls=0 allows no model calls",
        ));
    }
    if let Some(usd) = budget.usd {
        if !usd.is_finite() || usd < 0.0 {
            return Err(InvokeError::new(format!(
                "invalid budget.usd: {usd} (must be a finite non-negative number)"
            )));
        }
        if usd == 0.0 {
            return Err(InvokeError::new(
                "budget.usd=0 allows no model calls",
            ));
        }
    }
    Ok(())
}

fn check_retry_budget(
    budget: &InvokeBudget,
    calls_made: u32,
    spent_nanos: u64,
) -> Result<(), String> {
    if let Some(max_calls) = budget.calls
        && calls_made >= max_calls
    {
        return Err(format!(
            "budget exhausted ({calls_made}/{max_calls} calls); retry refused"
        ));
    }
    if let Some(max_usd) = budget.usd {
        let spent_usd = spent_nanos as f64 / 1e9;
        if spent_usd >= max_usd {
            return Err(format!(
                "budget exhausted (${spent_usd:.6} >= ${max_usd:.6} USD); retry refused"
            ));
        }
    }
    Ok(())
}

fn build_user_prompt(instruction: &str, rendered_vars: &str, schema: Option<&Value>) -> String {
    let mut user = instruction.to_owned();
    if !rendered_vars.is_empty() {
        user.push_str("\n\n");
        user.push_str(rendered_vars);
    }
    if let Some(s) = schema {
        let schema_str = serde_json::to_string_pretty(s).unwrap_or_else(|_| s.to_string());
        user.push_str("\n\n<output_schema>\n");
        user.push_str(&schema_str);
        user.push_str("\n</output_schema>\n\nReturn ONLY valid JSON conforming to the schema above.");
    }
    user
}

fn build_retry_prompt(base_prompt: &str, raw_text: &str, validation_error: &str) -> String {
    format!(
        "{base_prompt}\n\nYour previous response failed JSON/schema validation.\nError: {validation_error}\nPrevious response:\n{raw_text}\n\nReturn ONLY valid JSON conforming to the schema."
    )
}

// ---------------------------------------------------------------------------
// Backend seam & Tool implementation
// ---------------------------------------------------------------------------

/// Dispatch seam for [`InvokeTool`]: production routes through the `Agents` supervisor
/// (`InvokeSideCall` → `Session` → per-session semaphore → `Side::call_cancellable`);
/// tests can plug in a direct `Session` actor or a deterministic fake.
#[async_trait::async_trait]
pub trait InvokeBackend: Send + Sync + 'static {
    /// Execute one no-tools, cancellable model attempt (`CallKind::Invoke`).
    async fn call(&self, req: InvokeSideCall) -> Result<SideReply, String>;
}

/// Default production backend: forwards [`InvokeSideCall`] to the `Agents` supervisor.
pub struct SupervisorInvokeBackend;

#[async_trait::async_trait]
impl InvokeBackend for SupervisorInvokeBackend {
    async fn call(&self, req: InvokeSideCall) -> Result<SideReply, String> {
        let agents = crate::peers::supervisor().map_err(str::to_owned)?;
        agents.ask(req).await.map_err(|e| match e {
            kameo::error::SendError::HandlerError(msg) => msg,
            other => format!("agent supervisor: {other}"),
        })
    }
}

/// The `invoke` runtime tool (`await invoke(instruction, *, schema=None, ...)`).
pub struct InvokeTool {
    backend: Arc<dyn InvokeBackend>,
}

impl Default for InvokeTool {
    fn default() -> Self {
        Self::new()
    }
}

impl InvokeTool {
    /// Production `invoke` tool backed by the `Agents` supervisor.
    pub fn new() -> Self {
        Self {
            backend: Arc::new(SupervisorInvokeBackend),
        }
    }

    /// Construct with a custom [`InvokeBackend`] (used by unit/integration tests).
    pub fn with_backend(backend: Arc<dyn InvokeBackend>) -> Self {
        Self { backend }
    }

    async fn execute(&self, args: InvokeArgs, cx: ToolCx) -> ToolOutput {
        let started = Instant::now();
        let head = instruction_head(&args.instruction);
        let requested_model = args
            .model
            .clone()
            .unwrap_or_else(|| "default".to_owned());

        let finish_err = |err: InvokeError,
                          var_names: Vec<String>,
                          model: String,
                          tokens_in: Option<u32>,
                          tokens_out: Option<u32>,
                          cost_nanos: Option<u64>,
                          retries: u32| {
            let text = err.to_string();
            store_record(
                cx.session,
                &cx.call_id,
                InvokeCallRecord {
                    instruction_head: head.clone(),
                    var_names,
                    model,
                    latency_ms: started.elapsed().as_millis() as u64,
                    tokens_in,
                    tokens_out,
                    cost_usd: cost_nanos.map(|n| n as f64 / 1e9),
                    retries,
                    error: Some(err.message.clone()),
                },
            );
            ToolOutput::err(text)
        };

        let (rendered_vars, var_names) = match render_vars(&args.vars) {
            Ok(v) => v,
            Err(e) => {
                let mut raw_names: Vec<String> = args.vars.keys().cloned().collect();
                raw_names.sort();
                return finish_err(e, raw_names, requested_model, None, None, None, 0);
            }
        };

        if let Some(budget) = &args.budget
            && let Err(e) = validate_budget(budget)
        {
            return finish_err(e, var_names, requested_model, None, None, None, 0);
        }

        let validator = match &args.schema {
            Some(schema) => match compile_schema(schema) {
                Ok(v) => Some(v),
                Err(e) => {
                    return finish_err(e, var_names, requested_model, None, None, None, 0);
                }
            },
            None => None,
        };

        let timeout_secs = args.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
        if timeout_secs == 0 {
            return finish_err(
                InvokeError::new("timeout_secs must be greater than 0"),
                var_names,
                requested_model,
                None,
                None,
                None,
                0,
            );
        }
        let deadline = Duration::from_secs(timeout_secs);
        let system = if validator.is_some() {
            SYSTEM_JSON
        } else {
            SYSTEM_PLAIN
        };
        let base_prompt = build_user_prompt(
            &args.instruction,
            &rendered_vars,
            args.schema.as_ref(),
        );

        let mut total_in: Option<u32> = None;
        let mut total_out: Option<u32> = None;
        let mut total_cost_nanos: Option<u64> = None;
        let mut resolved_model = requested_model;

        let accumulate = |reply: &SideReply,
                          total_in: &mut Option<u32>,
                          total_out: &mut Option<u32>,
                          total_cost_nanos: &mut Option<u64>,
                          resolved_model: &mut String| {
            *resolved_model = reply.model.clone();
            if let Some(n) = reply.input_tokens {
                *total_in = Some(total_in.unwrap_or(0).saturating_add(n));
            }
            if let Some(n) = reply.output_tokens {
                *total_out = Some(total_out.unwrap_or(0).saturating_add(n));
            }
            if let Some(n) = reply.cost_nanos {
                *total_cost_nanos = Some(total_cost_nanos.unwrap_or(0).saturating_add(n));
            }
        };

        // Attempt 1.
        let reply1 = match self
            .backend
            .call(InvokeSideCall {
                session: cx.session,
                model: args.model.clone(),
                effort: args.effort.clone(),
                system: system.to_owned(),
                user: base_prompt.clone(),
                budget: deadline,
                cancel: cx.cancel.clone(),
            })
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return finish_err(
                    InvokeError::new(e),
                    var_names,
                    resolved_model,
                    total_in,
                    total_out,
                    total_cost_nanos,
                    0,
                );
            }
        };
        accumulate(
            &reply1,
            &mut total_in,
            &mut total_out,
            &mut total_cost_nanos,
            &mut resolved_model,
        );

        let Some(validator) = validator else {
            // Plain text mode.
            store_record(
                cx.session,
                &cx.call_id,
                InvokeCallRecord {
                    instruction_head: head,
                    var_names,
                    model: resolved_model,
                    latency_ms: started.elapsed().as_millis() as u64,
                    tokens_in: total_in,
                    tokens_out: total_out,
                    cost_usd: total_cost_nanos.map(|n| n as f64 / 1e9),
                    retries: 0,
                    error: None,
                },
            );
            return ToolOutput::ok(reply1.text);
        };

        // Schema mode: validate attempt 1.
        let first_err = match parse_and_validate(&reply1.text, &validator) {
            Ok(val) => {
                let text = serde_json::to_string(&val).unwrap_or_else(|_| reply1.text);
                store_record(
                    cx.session,
                    &cx.call_id,
                    InvokeCallRecord {
                        instruction_head: head,
                        var_names,
                        model: resolved_model,
                        latency_ms: started.elapsed().as_millis() as u64,
                        tokens_in: total_in,
                        tokens_out: total_out,
                        cost_usd: total_cost_nanos.map(|n| n as f64 / 1e9),
                        retries: 0,
                        error: None,
                    },
                );
                return ToolOutput {
                    content: text,
                    is_error: false,
                    structured: Some(val),
                    files: Vec::new(),
                };
            }
            Err(e) => e,
        };

        // Check per-call budget before retrying once.
        if let Some(budget) = &args.budget
            && let Err(why) = check_retry_budget(budget, 1, total_cost_nanos.unwrap_or(0))
        {
            return finish_err(
                InvokeError::with_raw(
                    format!("{why} (initial validation error: {first_err})"),
                    reply1.text,
                ),
                var_names,
                resolved_model,
                total_in,
                total_out,
                total_cost_nanos,
                0,
            );
        }

        // Check remaining wall-clock time before retrying.
        let remaining = deadline.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return finish_err(
                InvokeError::with_raw(
                    format!("timed out before schema retry (initial validation error: {first_err})"),
                    reply1.text,
                ),
                var_names,
                resolved_model,
                total_in,
                total_out,
                total_cost_nanos,
                0,
            );
        }

        // Attempt 2 (single schema-validation retry).
        let retry_prompt = build_retry_prompt(&base_prompt, &reply1.text, &first_err);
        let reply2 = match self
            .backend
            .call(InvokeSideCall {
                session: cx.session,
                model: args.model,
                effort: args.effort,
                system: system.to_owned(),
                user: retry_prompt,
                budget: remaining,
                cancel: cx.cancel,
            })
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return finish_err(
                    InvokeError::with_raw(
                        format!("schema retry call failed: {e} (initial error: {first_err})"),
                        reply1.text,
                    ),
                    var_names,
                    resolved_model,
                    total_in,
                    total_out,
                    total_cost_nanos,
                    1,
                );
            }
        };
        accumulate(
            &reply2,
            &mut total_in,
            &mut total_out,
            &mut total_cost_nanos,
            &mut resolved_model,
        );

        match parse_and_validate(&reply2.text, &validator) {
            Ok(val) => {
                let text = serde_json::to_string(&val).unwrap_or_else(|_| reply2.text);
                store_record(
                    cx.session,
                    &cx.call_id,
                    InvokeCallRecord {
                        instruction_head: head,
                        var_names,
                        model: resolved_model,
                        latency_ms: started.elapsed().as_millis() as u64,
                        tokens_in: total_in,
                        tokens_out: total_out,
                        cost_usd: total_cost_nanos.map(|n| n as f64 / 1e9),
                        retries: 1,
                        error: None,
                    },
                );
                ToolOutput {
                    content: text,
                    is_error: false,
                    structured: Some(val),
                    files: Vec::new(),
                }
            }
            Err(second_err) => finish_err(
                InvokeError::with_raw(
                    format!("schema validation failed after retry: {second_err}"),
                    reply2.text,
                ),
                var_names,
                resolved_model,
                total_in,
                total_out,
                total_cost_nanos,
                1,
            ),
        }
    }
}

#[async_trait::async_trait]
impl Tool for InvokeTool {
    const NAME: &'static str = NAME;
    const RISK: Risk = Risk::ReadOnly;
    const DIRECT: bool = false;
    const RETURNS: &'static str = "Any";
    type Args = InvokeArgs;

    fn promotable(&self) -> bool {
        false
    }

    fn description(&self) -> String {
        format!(
            "Run a one-shot, no-tools model call from Python: \
             `value = await invoke(instruction, *, schema=None, model=None, effort=None, budget=None, timeout_secs={DEFAULT_TIMEOUT_SECS}, **vars)`. \
             Default model is the user's subagent default (`agent.subagents.model`, else the session's model — unlike desk children spawned with `spawn_subagent`, which use the desk's model). \
             Pass named inputs via `**vars`; each is rendered once as `<var name=\"NAME\">…</var>` (dicts/lists as JSON), up to {MAX_VARS_BYTES} bytes total. \
             With `schema` (a JSON Schema dict), validates JSON in the runtime (stripping ```json fences), retries once on mismatch, and returns the parsed dict/value; raises InvokeError with raw text on a second failure. Without `schema`, returns plain text. \
             Optional `budget={{\"usd\": ..., \"calls\": ...}}` caps one call plus its retry. \
             Use `asyncio.gather` to fan out in parallel (bounded per session by `agent.invoke.max_in_flight`, default 8)."
        )
    }

    async fn call(&self, args: InvokeArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(self.execute(args, cx).await)
    }
}
