# 245 — `invoke`: One-Shot, Schema-Typed Model Call for Monty Python Cells

## Summary

`invoke` is a `read_only` Monty runtime function (`DIRECT = false`) that runs a single no-tools model call over `InvokeSideCall` / `Side::call_cancellable`:

```python
value = await invoke(
    instruction,
    *,
    schema=None,
    model=None,
    effort=None,
    budget=None,
    timeout_secs=120,
    **vars,
)
```

* **Default model**: the user's subagent default (`agent.subagents.model`, falling back to the session model; effort `agent.subagents.effort`), independent of desk overrides.
* **Variables (`**vars`)**: each keyword argument is rendered once as `<var name="NAME">…</var>` (dicts/lists via `serde_json`), with ASCII identifier names and a total UTF-8 byte cap (`MAX_VARS_BYTES = 200_000`).
* **Typed results (`schema`)**: validated in the runtime with `jsonschema` (`should_validate_formats(false)`), stripping leading/trailing ```` ```json ```` fences. On parse or validation mismatch, retries once with the error appended; on a second failure (or per-call `budget` exhaustion) raises `RuntimeError: InvokeError: …` carrying the error and raw model text. Without `schema`, always returns `str`.
* **Concurrency & gates**: per-session semaphore `agent.invoke.max_in_flight` (default `8`), `model_calls` row with `kind = "invoke"` (`CallKind::Invoke`), session `Budget` refusal, and hourly `check_model_call` gate (now enforced on all `Side` calls).

## UI Telemetry Contract (`InvokeCallRecord`)

Inner tool calls made by a Python cell (`call_id = "<cell_id>"`) are emitted as standard `AgentEvent::ToolCallStarted` / `AgentEvent::ToolCallFinished` pairs with `call_id = "<cell_id>.<n>"` (`crates/agent/src/repl.rs`), which `ToolRunCard.tsx` (`isPythonGroup` / `pythonGroup`) already folds under the enclosing Python call card.

When an inner `invoke` call finishes, the runtime appends a display-only carrier block to `AgentEvent::ToolCallFinished.output` (same carrier mechanism as `<theuth-diff-result>` in `crates/agent/src/diff_output.rs`, preserved intact across `DISPLAY_CHARS` truncation and stripped before any model-facing context):

```text
<tool output text>
<theuth-invoke-record>
{"instruction_head":"…","var_names":["doc"],"model":"anthropic/claude-haiku-4-5","latency_ms":642,"tokens_in":410,"tokens_out":88,"cost_usd":0.000762,"retries":0}
</theuth-invoke-record>
```

### Rust & JSON Schema (`agent::invoke::InvokeCallRecord`)

| Field | JSON Type | Required | Description |
|---|---|---|---|
| `instruction_head` | `string` | yes | First ~120 Unicode chars of `instruction` (whitespace collapsed, suffixed with `…` if truncated). |
| `var_names` | `string[]` | yes | Sorted names of `**vars` passed to the call. |
| `model` | `string` | yes | Resolved model id that answered (or requested model / `"default"` if failed before dispatch). |
| `latency_ms` | `number` (`u64`) | yes | Total wall-clock latency across attempt(s) in milliseconds. |
| `tokens_in` | `number` (`u32`) | optional | Sum of prompt tokens across attempt(s); omitted when unreported. |
| `tokens_out` | `number` (`u32`) | optional | Sum of completion tokens across attempt(s); omitted when unreported. |
| `cost_usd` | `number` (`f64`) | optional | Sum of priced USD cost across attempt(s); omitted when unpriced. |
| `retries` | `number` (`u32`) | yes | Schema-validation retries performed (`0` or `1`). |
| `error` | `string` | optional | Error summary when the call failed; omitted on success. |

### Example JSON

Success with one schema retry:

```json
{
  "instruction_head": "Extract the invoice number, vendor name, and total amount from the document.",
  "var_names": ["doc", "hints"],
  "model": "anthropic/claude-haiku-4-5",
  "latency_ms": 1184,
  "tokens_in": 920,
  "tokens_out": 146,
  "cost_usd": 0.00147,
  "retries": 1
}
```

Failure after second schema mismatch:

```json
{
  "instruction_head": "Classify the support ticket severity.",
  "var_names": ["ticket"],
  "model": "anthropic/claude-haiku-4-5",
  "latency_ms": 830,
  "tokens_in": 512,
  "tokens_out": 44,
  "cost_usd": 0.000688,
  "retries": 1,
  "error": "schema validation failed after retry: /severity: \"urgent\" is not one of [\"low\",\"medium\",\"high\"]"
}
```

### Frontend Aggregation Guidance

For a Python cell group containing one or more inner `name === "invoke"` entries:
1. Extract the JSON payload between `\n<theuth-invoke-record>\n` and `\n</theuth-invoke-record>` from each finished entry's `result.output` (strip the carrier from displayed raw text).
2. Render a single collapsed summary row for the cell's `invoke` calls:
   `invoke ×{count} · {model} · {tokens_in}/{tokens_out} tok · ${cost_usd} · {failures} failed`
3. Expanding the row lists each call's `instruction_head`, `var_names`, `latency_ms`, `tokens_in`/`tokens_out`, `retries`, and `error` (if any).
