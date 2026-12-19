//! Deck OpenUI tool provider, static policy analyzer, and deterministic request-id dispatch.
//!
//! Ported from `crates/desktop/ui/src/components/decks/deck-openui-provider.ts`.
//!
//! Security & static analysis guarantees:
//! - Hard 64 KiB cap (`MAX_OPENUI_SOURCE_BYTES`) on OpenUI section source.
//! - Synthesizes `$deck_data = Query("deck_data", {})` and `$deck_status = Query("deck_status", {})`
//!   when the section references them without explicit declarations.
//! - Rejects `Query(...)` calling a mutating action (`mutates_state == true`).
//! - Rejects `refreshInterval` on any `Query(...)` calling an approved Monty action (only
//!   synthetic `deck_data` / `deck_status` or reactive live frames refresh automatically).
//! - Rejects `Mutation(...)` targeting `deck_data` or `deck_status`.
//! - Rejects any `Query(...)` or `Mutation(...)` referencing a tool not declared on the
//!   **approved** `active_script.declared_actions`.
//! - Computes deterministic FNV-1a 4×32-bit canonical request IDs matching `deck-openui-provider.ts`
//!   so retries of an action press hit the backend idempotency cache cleanly.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::app::State;
use crate::wire::methods;
use crate::wire::types::{DecksDeclaredAction, DecksRuntimeState, ScriptRevision};

/// Maximum OpenUI section source size (64 KiB), matching `MAX_OPENUI_SOURCE_BYTES`.
pub const MAX_OPENUI_SOURCE_BYTES: usize = 64 * 1024;
/// Synthetic read-only query tool exposing the section's bound live frame / snapshot data.
pub const DECK_DATA_TOOL: &str = "deck_data";
/// Synthetic read-only query tool exposing the Deck's runtime status (`state`, `stale`, etc.).
pub const DECK_STATUS_TOOL: &str = "deck_status";

/// Frozen seam (`CONTRACT.md`): OpenUI deck binding context shared across Deck OpenUI modules.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenUiDeckCtx {
    pub deck_id: String,
    pub section_id: String,
}

impl OpenUiDeckCtx {
    pub fn new(deck_id: impl Into<String>, section_id: impl Into<String>) -> Self {
        Self {
            deck_id: deck_id.into(),
            section_id: section_id.into(),
        }
    }
}

/// Snapshot of a tool exposed to a Deck OpenUI section (`deck_data`, `deck_status`, or an
/// approved `active_script.declared_actions` entry).
#[derive(Clone, Debug, PartialEq)]
pub struct DeckOpenUiToolSnapshot {
    pub name: String,
    pub title: String,
    pub description: String,
    pub mutates_state: bool,
    pub allow_while_paused: bool,
    pub synthetic: bool,
    pub schema: Value,
}

/// Static validation diagnostic produced by [`analyze_deck_openui_source`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeckOpenUiDiagnostic {
    pub code: String,
    pub statement: Option<String>,
    pub message: String,
}

/// Declared `Query` or `Mutation` statement discovered in a Deck OpenUI section.
#[derive(Clone, Debug, PartialEq)]
pub struct DeckOpenUiBinding {
    pub statement_id: String,
    pub kind: OpenUiBindingKind,
    pub tool: String,
    pub has_refresh_interval: bool,
    pub args_preview: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenUiBindingKind {
    Query,
    Mutation,
}

/// Result of statically analyzing a Deck OpenUI section against the approved script.
#[derive(Clone, Debug, PartialEq)]
pub struct DeckOpenUiAnalysis {
    pub ok: bool,
    pub effective_source: String,
    pub diagnostics: Vec<DeckOpenUiDiagnostic>,
    pub bindings: Vec<DeckOpenUiBinding>,
    pub uses_deck_data: bool,
    pub uses_deck_status: bool,
}

/// Build the complete tool table exposed to a Deck OpenUI section.
///
/// Only the **approved** `active_script.declared_actions` are included (never pending or
/// rejected scripts), alongside the two synthetic read-only tools `deck_data` and `deck_status`.
pub fn build_deck_openui_tools(
    active_script: Option<&ScriptRevision>,
) -> BTreeMap<String, DeckOpenUiToolSnapshot> {
    let mut tools = BTreeMap::new();
    tools.insert(
        DECK_DATA_TOOL.to_owned(),
        DeckOpenUiToolSnapshot {
            name: DECK_DATA_TOOL.to_owned(),
            title: "Deck Data".to_owned(),
            description: "Current live frame or pinned snapshot data bound to this section."
                .to_owned(),
            mutates_state: false,
            allow_while_paused: true,
            synthetic: true,
            schema: serde_json::json!({ "type": "object", "properties": {} }),
        },
    );
    tools.insert(
        DECK_STATUS_TOOL.to_owned(),
        DeckOpenUiToolSnapshot {
            name: DECK_STATUS_TOOL.to_owned(),
            title: "Deck Status".to_owned(),
            description: "Current Deck runtime status (state, stale, runEpoch, lastOkAt, pinned)."
                .to_owned(),
            mutates_state: false,
            allow_while_paused: true,
            synthetic: true,
            schema: serde_json::json!({ "type": "object", "properties": {} }),
        },
    );

    if let Some(script) = active_script {
        for act in &script.declared_actions {
            if act.name == DECK_DATA_TOOL || act.name == DECK_STATUS_TOOL {
                continue;
            }
            tools.insert(act.name.clone(), tool_from_declared(act));
        }
    }
    tools
}

fn tool_from_declared(act: &DecksDeclaredAction) -> DeckOpenUiToolSnapshot {
    DeckOpenUiToolSnapshot {
        name: act.name.clone(),
        title: if act.title.is_empty() {
            act.name.clone()
        } else {
            act.title.clone()
        },
        description: act.description.clone(),
        mutates_state: act.mutates_state,
        allow_while_paused: act.allow_while_paused,
        synthetic: false,
        schema: act.schema.clone(),
    }
}

/// Statically analyze a Deck OpenUI section source against the approved tool catalog.
///
/// Mirrors `analyzeDeckOpenUISource` in `deck-openui-provider.ts`.
pub fn analyze_deck_openui_source(
    source: &str,
    active_script: Option<&ScriptRevision>,
) -> DeckOpenUiAnalysis {
    let mut diagnostics = Vec::new();
    let mut bindings = Vec::new();

    if source.len() > MAX_OPENUI_SOURCE_BYTES {
        diagnostics.push(DeckOpenUiDiagnostic {
            code: "source-too-large".to_owned(),
            statement: None,
            message: format!(
                "OpenUI section source exceeds {} bytes ({} bytes).",
                MAX_OPENUI_SOURCE_BYTES,
                source.len()
            ),
        });
        return DeckOpenUiAnalysis {
            ok: false,
            effective_source: String::new(),
            diagnostics,
            bindings,
            uses_deck_data: false,
            uses_deck_status: false,
        };
    }

    let trimmed = source.trim();
    if trimmed.is_empty() {
        diagnostics.push(DeckOpenUiDiagnostic {
            code: "empty-source".to_owned(),
            statement: None,
            message: "OpenUI section has no content.".to_owned(),
        });
        return DeckOpenUiAnalysis {
            ok: false,
            effective_source: String::new(),
            diagnostics,
            bindings,
            uses_deck_data: false,
            uses_deck_status: false,
        };
    }

    // Refuse password inputs up front (matching deck-openui-library.tsx).
    for violation in crate::deck::openui_library::find_password_input_violations(trimmed) {
        diagnostics.push(DeckOpenUiDiagnostic {
            code: "forbidden-password-input".to_owned(),
            statement: None,
            message: violation,
        });
    }

    let tools = build_deck_openui_tools(active_script);
    let uses_deck_data = contains_identifier(trimmed, "$deck_data");
    let uses_deck_status = contains_identifier(trimmed, "$deck_status");
    let declares_deck_data = declares_binding(trimmed, "$deck_data");
    let declares_deck_status = declares_binding(trimmed, "$deck_status");

    let mut prelude = String::new();
    if uses_deck_data && !declares_deck_data {
        prelude.push_str("$deck_data = Query(\"deck_data\", {})\n");
    }
    if uses_deck_status && !declares_deck_status {
        prelude.push_str("$deck_status = Query(\"deck_status\", {})\n");
    }
    let effective_source = if prelude.is_empty() {
        trimmed.to_owned()
    } else {
        format!("{prelude}{trimmed}")
    };

    // Scan statements for Query(...) and Mutation(...) calls and validate against policy.
    for stmt in parse_tool_bindings(&effective_source) {
        match tools.get(&stmt.tool) {
            None => {
                let hint = if active_script.is_none() {
                    " (deck has no approved active script)".to_owned()
                } else {
                    String::new()
                };
                diagnostics.push(DeckOpenUiDiagnostic {
                    code: "unknown-tool".to_owned(),
                    statement: Some(stmt.statement_id.clone()),
                    message: format!(
                        "{} references unknown or unapproved Deck action \"{}\"{hint}.",
                        stmt.statement_id, stmt.tool
                    ),
                });
            }
            Some(tool) => {
                match stmt.kind {
                    OpenUiBindingKind::Query => {
                        if tool.mutates_state {
                            diagnostics.push(DeckOpenUiDiagnostic {
                                code: "mutating-query".to_owned(),
                                statement: Some(stmt.statement_id.clone()),
                                message: format!(
                                    "Query {} cannot invoke mutating Deck action \"{}\"; use Mutation(...) instead.",
                                    stmt.statement_id, stmt.tool
                                ),
                            });
                        }
                        if stmt.has_refresh_interval && !tool.synthetic {
                            diagnostics.push(DeckOpenUiDiagnostic {
                                code: "polling-action-query".to_owned(),
                                statement: Some(stmt.statement_id.clone()),
                                message: format!(
                                    "Query {} cannot set refreshInterval on Monty action \"{}\"; use deck_data for live updates.",
                                    stmt.statement_id, stmt.tool
                                ),
                            });
                        }
                    }
                    OpenUiBindingKind::Mutation => {
                        if tool.synthetic {
                            diagnostics.push(DeckOpenUiDiagnostic {
                                code: "synthetic-mutation".to_owned(),
                                statement: Some(stmt.statement_id.clone()),
                                message: format!(
                                    "Mutation {} cannot target read-only synthetic tool \"{}\".",
                                    stmt.statement_id, stmt.tool
                                ),
                            });
                        }
                    }
                }
            }
        }
        bindings.push(stmt);
    }

    DeckOpenUiAnalysis {
        ok: diagnostics.is_empty(),
        effective_source,
        diagnostics,
        bindings,
        uses_deck_data,
        uses_deck_status,
    }
}

fn contains_identifier(src: &str, ident: &str) -> bool {
    let bytes = src.as_bytes();
    let mut offset = 0usize;
    while let Some(rel) = src[offset..].find(ident) {
        let pos = offset + rel;
        let end = pos + ident.len();
        let before_ok = pos == 0
            || !(bytes[pos - 1].is_ascii_alphanumeric()
                || bytes[pos - 1] == b'_'
                || bytes[pos - 1] == b'$');
        let after_ok = end == bytes.len()
            || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
        if before_ok && after_ok {
            return true;
        }
        offset = end;
    }
    false
}

fn declares_binding(src: &str, ident: &str) -> bool {
    for line in src.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix(ident) {
            let after = rest.trim_start();
            if after.starts_with('=') && !after.starts_with("==") {
                return true;
            }
        }
    }
    false
}

fn parse_tool_bindings(src: &str) -> Vec<DeckOpenUiBinding> {
    let mut out = Vec::new();
    for line in src.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("//") || t.starts_with('#') {
            continue;
        }
        let Some((lhs, rhs)) = t.split_once('=') else {
            continue;
        };
        if rhs.starts_with('=') {
            continue;
        }
        let stmt_id = lhs.trim();
        if stmt_id.is_empty() {
            continue;
        }
        let rhs_trim = rhs.trim();
        let (kind, inner) = if let Some(rest) = rhs_trim.strip_prefix("Query(") {
            (OpenUiBindingKind::Query, rest)
        } else if let Some(rest) = rhs_trim.strip_prefix("Mutation(") {
            (OpenUiBindingKind::Mutation, rest)
        } else {
            continue;
        };

        let Some(tool_name) = extract_first_quoted_string(inner) else {
            continue;
        };
        let has_refresh_interval = inner.contains("refreshInterval");
        let args_preview = extract_args_object(inner).unwrap_or_else(|| Value::Object(Map::new()));
        out.push(DeckOpenUiBinding {
            statement_id: stmt_id.to_owned(),
            kind,
            tool: tool_name,
            has_refresh_interval,
            args_preview,
        });
    }
    out
}

fn extract_first_quoted_string(s: &str) -> Option<String> {
    let t = s.trim_start();
    let quote = t.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    for ch in t[1..].chars() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == quote {
            return Some(out);
        }
        out.push(ch);
    }
    None
}

fn extract_args_object(s: &str) -> Option<Value> {
    let start = s.find('{')?;
    let mut depth = 0usize;
    let mut in_str: Option<char> = None;
    let mut escaped = false;
    let mut end = None;
    for (i, ch) in s[start..].char_indices() {
        if let Some(q) = in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_str = Some(ch),
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end = Some(start + i + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let slice = &s[start..end?];
    serde_json::from_str::<Value>(slice).ok()
}

/// Canonical JSON serializer (sorted object keys recursively) so identical argument maps
/// hash identically regardless of insertion order.
pub fn canonical_json_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_owned()),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json_string).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    let ks = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_owned());
                    format!("{ks}:{}", canonical_json_string(&map[k]))
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

/// Deterministic 4×32-bit FNV-1a request ID matching `deterministicOpenUIRequestId` in
/// `deck-openui-provider.ts`.
pub fn deterministic_openui_request_id(
    deck_id: &str,
    section_id: &str,
    statement_id: &str,
    action: &str,
    args: &Value,
    generation: u64,
) -> String {
    let payload = format!(
        "{deck_id}\x1f{section_id}\x1f{statement_id}\x1f{action}\x1f{generation}\x1f{}",
        canonical_json_string(args)
    );
    let seeds: [u32; 4] = [0x811c_9dc5, 0x9e37_79b9, 0x243f_6a88, 0xb7e1_5162];
    let mut out = String::with_capacity(40);
    out.push_str("oui_");
    for seed in seeds {
        let mut h = seed;
        for b in payload.as_bytes() {
            h ^= u32::from(*b);
            h = h.wrapping_mul(0x0100_0193);
        }
        out.push_str(&format!("{h:08x}"));
    }
    out
}

/// Build the synthetic `deck_status` JSON payload for a Deck.
pub fn build_deck_status_value(s: &State, deck_id: &str) -> Value {
    let entry = s.deck.open.get(deck_id);
    let pinned = entry.is_some_and(|e| e.selected_snapshot_id.is_some());
    if let Some(detail) = entry.and_then(|e| e.detail.as_ref()) {
        let state_str = match detail.runtime.state {
            DecksRuntimeState::Stopped => "stopped",
            DecksRuntimeState::Starting => "starting",
            DecksRuntimeState::Streaming => "streaming",
            DecksRuntimeState::Paused => "paused",
            DecksRuntimeState::ScheduledIdle => "scheduled_idle",
            DecksRuntimeState::WaitingApproval => "waiting_approval",
            DecksRuntimeState::Error => "error",
        };
        serde_json::json!({
            "state": state_str,
            "stale": detail.runtime.stale,
            "runEpoch": detail.runtime.run_epoch,
            "lastOkAt": detail.runtime.last_ok_at,
            "pinned": pinned,
            "interactive": !pinned && detail.active_script.is_some(),
        })
    } else {
        serde_json::json!({
            "state": "stopped",
            "stale": false,
            "runEpoch": 0,
            "lastOkAt": Value::Null,
            "pinned": pinned,
            "interactive": false,
        })
    }
}

/// Dispatch an approved Deck OpenUI `Query` or `Mutation` invocation via `methods::DeckInteract`.
///
/// Synthetic tools (`deck_data`, `deck_status`) resolve locally without an RPC. Approved Monty
/// actions are gated on `!pinned`, approved `active_script`, and paused-mode allowance before
/// calling `DeckInteract` with a deterministic request ID.
pub fn dispatch_deck_openui_tool(
    s: &mut State,
    ctx: &OpenUiDeckCtx,
    statement_id: &str,
    tool_name: &str,
    args: Value,
    generation: u64,
    on_done: impl FnOnce(&mut State, Result<Value, String>) + Send + 'static,
) {
    if tool_name == DECK_DATA_TOOL {
        let val = s
            .deck
            .open
            .get(&ctx.deck_id)
            .and_then(|e| {
                let data_key = e
                    .detail
                    .as_ref()
                    .and_then(|d| d.doc.sections.iter().find(|sec| sec.id == ctx.section_id))
                    .and_then(|sec| sec.data_key.as_deref());
                let raw = e
                    .live_data
                    .as_ref()
                    .or_else(|| e.detail.as_ref().and_then(|d| d.live_frame.as_ref()).map(|f| &f.data))
                    .or_else(|| e.detail.as_ref().and_then(|d| d.last_snapshot.as_ref()).map(|sn| &sn.data));
                if let Some(dk) = data_key.filter(|k| !k.trim().is_empty()) {
                    crate::deck::openui_library::resolve_binding(raw, dk)
                } else {
                    raw.cloned()
                }
            })
            .unwrap_or(Value::Null);
        on_done(s, Ok(val));
        return;
    }

    if tool_name == DECK_STATUS_TOOL {
        let val = build_deck_status_value(s, &ctx.deck_id);
        on_done(s, Ok(val));
        return;
    }

    let Some(entry) = s.deck.open.get(&ctx.deck_id) else {
        on_done(s, Err("Deck is not open".to_owned()));
        return;
    };
    if entry.selected_snapshot_id.is_some() {
        on_done(
            s,
            Err("Deck is pinned to a historical snapshot; actions are disabled".to_owned()),
        );
        return;
    }
    let Some(detail) = entry.detail.as_ref() else {
        on_done(s, Err("Deck detail is not loaded".to_owned()));
        return;
    };
    let Some(script) = detail.active_script.as_ref() else {
        on_done(
            s,
            Err("Deck has no approved active script; actions are unavailable".to_owned()),
        );
        return;
    };
    let Some(declared) = script.declared_actions.iter().find(|a| a.name == tool_name) else {
        on_done(
            s,
            Err(format!("Action \"{tool_name}\" is not declared in the approved Deck script")),
        );
        return;
    };
    if detail.runtime.state == DecksRuntimeState::Paused && !declared.allow_while_paused {
        on_done(
            s,
            Err(format!("Action \"{tool_name}\" cannot run while the Deck is paused")),
        );
        return;
    }

    let request_id = deterministic_openui_request_id(
        &ctx.deck_id,
        &ctx.section_id,
        statement_id,
        tool_name,
        &args,
        generation,
    );
    let expected_rev = Some(script.rev);

    s.rpc.call::<methods::DeckInteract>(
        (
            ctx.deck_id.clone(),
            tool_name.to_owned(),
            args,
            request_id,
            expected_rev,
            None,
        ),
        move |st, res, _tx| match res {
            Ok(resp) if resp.ok => on_done(st, Ok(resp.result.unwrap_or(Value::Null))),
            Ok(resp) => on_done(
                st,
                Err(resp.error.unwrap_or_else(|| "Deck action failed".to_owned())),
            ),
            Err(err) => on_done(st, Err(err.to_string())),
        },
    );
}
