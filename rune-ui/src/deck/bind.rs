//! Live data binding resolution, template interpolation, and per-section bind
//! health reporting for Decks.
//!
//! Port of `crates/desktop/ui/src/components/decks/deck-bind.ts`.

#![allow(dead_code)]

use serde_json::{Map, Value};

use crate::session::surface::parse::repair_json;
use crate::wire::types::{
    BindStatus, DeckSection, ElementBindEntry, SectionBindReport, SectionKind,
};

/// Result of applying live Deck data bindings to a `json_render` section spec.
#[derive(Clone, Debug, PartialEq)]
pub struct ApplyDeckBindingsResult {
    /// Bound JSON string ready to feed into `surface::parse::parse_spec`.
    pub bound_json: String,
    /// Parsed bound value when JSON parsing succeeded.
    pub spec: Option<Value>,
    /// Overall section binding status.
    pub status: BindStatus,
    /// Element-level binding diagnostics.
    pub binds: Vec<ElementBindEntry>,
    /// Optional human-readable error/detail note.
    pub detail: Option<String>,
}

/// Frozen seam helper: user-facing short label for a `BindStatus` badge.
pub fn status_label(status: &BindStatus) -> &'static str {
    match status {
        BindStatus::Bound => "Live",
        BindStatus::MissingKey => "Missing key",
        BindStatus::Unsupported => "Unsupported",
        BindStatus::NoFrame => "Waiting",
        BindStatus::Static => "Static",
    }
}

/// Repair mildly malformed JSON (trailing commas, smart quotes, unquoted keys)
/// using the shared `surface::parse::repair_json` utility.
pub fn sanitize_json(raw: &str) -> String {
    repair_json(raw)
}

/// Returns `true` when `value` looks like a complete `json-render` specification
/// (`{ "root": "<id>", "elements": { ... } }`).
pub fn is_full_json_render_spec(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    let has_root = obj
        .get("root")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_elements = obj.get("elements").is_some_and(Value::is_object);
    has_root && has_elements
}

/// Resolve a dotted / bracketed path (e.g. `metrics.cpu`, `$.items[0].name`, `/series/0/value`)
/// against a JSON value.
pub fn resolve_bind_path<'a>(data: &'a Value, raw_path: &str) -> Option<&'a Value> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == "$" || trimmed == "/" {
        return Some(data);
    }

    // Strip optional leading `$.`, `$`, or `/`.
    let cleaned = trimmed
        .strip_prefix("$.")
        .or_else(|| trimmed.strip_prefix('$'))
        .or_else(|| trimmed.strip_prefix('/'))
        .unwrap_or(trimmed);

    if cleaned.is_empty() {
        return Some(data);
    }

    // Fast path: direct top-level object property match (handles keys with dots/slashes).
    if let Some(obj) = data.as_object()
        && let Some(val) = obj.get(cleaned)
    {
        return Some(val);
    }

    let tokens = parse_path_tokens(cleaned);
    if tokens.is_empty() {
        return Some(data);
    }

    let mut cur = data;
    for token in tokens {
        match cur {
            Value::Object(map) => {
                cur = map.get(&token)?;
            }
            Value::Array(arr) => {
                let idx = token.parse::<usize>().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

fn parse_path_tokens(path: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut buf = String::new();
    let chars: Vec<char> = path.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        match ch {
            '.' | '/' => {
                if !buf.is_empty() {
                    tokens.push(std::mem::take(&mut buf));
                }
                i += 1;
            }
            '[' => {
                if !buf.is_empty() {
                    tokens.push(std::mem::take(&mut buf));
                }
                i += 1;
                let mut inner = String::new();
                while i < chars.len() && chars[i] != ']' {
                    let c = chars[i];
                    if c != '"' && c != '\'' {
                        inner.push(c);
                    }
                    i += 1;
                }
                if i < chars.len() && chars[i] == ']' {
                    i += 1;
                }
                if !inner.is_empty() {
                    tokens.push(inner);
                }
            }
            _ => {
                buf.push(ch);
                i += 1;
            }
        }
    }
    if !buf.is_empty() {
        tokens.push(buf);
    }
    tokens
}

/// Extract all `{{path}}` template placeholder paths in order of appearance.
pub fn extract_placeholder_paths(text: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            break;
        };
        let key = after[..end].trim();
        if !key.is_empty() && !key.contains('{') && !key.contains('\n') {
            paths.push(key.to_string());
        }
        rest = &after[end + 2..];
    }
    paths
}

/// Format a JSON value into inline display text for `{{path}}` template substitution.
pub fn format_bound_scalar(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value).unwrap_or_default(),
    }
}

/// Interpolate `{{path}}` placeholders in a template string against `data`.
/// Returns `(rendered, resolved_paths, missing_paths)`.
pub fn interpolate_template_string(
    template: &str,
    data: &Value,
) -> (String, Vec<String>, Vec<String>) {
    let mut out = String::with_capacity(template.len());
    let mut resolved = Vec::new();
    let mut missing = Vec::new();
    let mut rest = template;

    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let raw_expr = &after[..end];
        let path = raw_expr.trim();
        if path.is_empty() || path.contains('{') || path.contains('\n') {
            out.push_str("{{");
            out.push_str(raw_expr);
            out.push_str("}}");
        } else if let Some(val) = resolve_bind_path(data, path) {
            out.push_str(&format_bound_scalar(val));
            resolved.push(path.to_string());
        } else {
            // Preserve placeholder when missing so users/diagnostics can spot it.
            out.push_str("{{");
            out.push_str(raw_expr);
            out.push_str("}}");
            missing.push(path.to_string());
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    (out, resolved, missing)
}

/// Apply Deck live frame / snapshot bindings to a `json_render` section's JSON content.
///
/// Mirrors `applyDeckBindings` in `crates/desktop/ui/src/components/decks/deck-bind.ts`:
/// 1. If `data_key` resolves directly to a full `json-render` spec in `live_data`,
///    returns that spec verbatim (`BindStatus::Bound`).
/// 2. Parses `content` (repaired via `repair_json` when needed).
/// 3. Resolves section `data_key` scope (or whole frame if `data_key` is absent).
/// 4. Walks every element in `spec.elements`:
///    - Element-level `bind` / `$bind` (string path or `{ path, prop }` / prop map)
///      binds into the target component's primary data prop (`data`, `rows`, `items`, `value`, `text`, etc.).
///    - Nested `{ "$state": "/path" }` / `{ "$bind": "path" }` objects inside `props`.
///    - Inline `{{path}}` placeholders in string prop values.
/// 5. Merges bound scope into `spec.state` when `spec` uses `$state` expressions.
pub fn apply_deck_bindings(
    content: &str,
    data_key: Option<&str>,
    live_data: Option<&Value>,
) -> ApplyDeckBindingsResult {
    let trimmed_key = data_key.map(str::trim).filter(|k| !k.is_empty());

    // Case 1: Live data at `data_key` is itself a complete json-render spec.
    if let (Some(key), Some(data)) = (trimmed_key, live_data)
        && let Some(scoped) = resolve_bind_path(data, key)
        && is_full_json_render_spec(scoped)
    {
        let bound_json = serde_json::to_string(scoped).unwrap_or_else(|_| content.to_string());
        return ApplyDeckBindingsResult {
            bound_json,
            spec: Some(scoped.clone()),
            status: BindStatus::Bound,
            binds: Vec::new(),
            detail: None,
        };
    }

    // Parse section template JSON (repairing minor syntax glitches like trailing commas).
    let trimmed_content = content.trim();
    if trimmed_content.is_empty() {
        let status = match (trimmed_key, live_data) {
            (Some(_), None) => BindStatus::NoFrame,
            (Some(k), Some(d)) => {
                if resolve_bind_path(d, k).is_some() {
                    BindStatus::Bound
                } else {
                    BindStatus::MissingKey
                }
            }
            (None, _) => BindStatus::Static,
        };
        return ApplyDeckBindingsResult {
            bound_json: String::new(),
            spec: None,
            status,
            binds: Vec::new(),
            detail: Some("Empty json-render section content".into()),
        };
    }

    let parsed = serde_json::from_str::<Value>(trimmed_content)
        .or_else(|_| serde_json::from_str::<Value>(&sanitize_json(trimmed_content)));

    let mut spec = match parsed {
        Ok(val) => val,
        Err(err) => {
            return ApplyDeckBindingsResult {
                bound_json: content.to_string(),
                spec: None,
                status: BindStatus::Unsupported,
                binds: Vec::new(),
                detail: Some(format!("Invalid json-render JSON: {err}")),
            };
        }
    };

    // Determine scoped data context from `data_key`.
    let (scope_data, section_key_missing) = match (trimmed_key, live_data) {
        (Some(key), Some(data)) => match resolve_bind_path(data, key) {
            Some(v) => (Some(v), false),
            None => (None, true),
        },
        (Some(_), None) => (None, false),
        (None, Some(data)) => (Some(data), false),
        (None, None) => (None, false),
    };

    let mut binds = Vec::new();
    let mut saw_any_binding = trimmed_key.is_some();
    let mut saw_missing = section_key_missing;
    let mut saw_bound = trimmed_key.is_some() && scope_data.is_some();

    // If `spec.elements` exists, inspect & apply element-level bindings.
    if let Some(elements) = spec.get_mut("elements").and_then(Value::as_object_mut) {
        let element_ids: Vec<String> = elements.keys().cloned().collect();
        for el_id in element_ids {
            let Some(el_obj) = elements.get_mut(&el_id).and_then(Value::as_object_mut) else {
                continue;
            };
            let el_type = el_obj
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();

            // 1. Element-level `bind` or `$bind` attribute.
            let el_bind = el_obj
                .remove("bind")
                .or_else(|| el_obj.remove("$bind"));

            if let Some(bind_val) = el_bind {
                saw_any_binding = true;
                apply_element_bind_directive(
                    &el_id,
                    &el_type,
                    el_obj,
                    &bind_val,
                    scope_data,
                    live_data,
                    &mut binds,
                    &mut saw_bound,
                    &mut saw_missing,
                );
            }

            // 2. Walk `props` for `$bind` / `$state` / `{{path}}` templates.
            if let Some(props) = el_obj.get_mut("props") {
                let mut prop_binds = Vec::new();
                walk_and_bind_value(
                    &el_id,
                    props,
                    scope_data,
                    live_data,
                    &mut prop_binds,
                    &mut saw_any_binding,
                    &mut saw_bound,
                    &mut saw_missing,
                );
                binds.extend(prop_binds);
            }
        }
    }

    // Merge scoped live data into top-level `state` if live_data is an object so
    // `$state` pointers inside `surface` also evaluate against live frames.
    if let (Some(spec_obj), Some(data_val)) = (spec.as_object_mut(), scope_data.or(live_data))
        && let Some(data_map) = data_val.as_object()
    {
        let state_entry = spec_obj
            .entry("state".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(state_map) = state_entry.as_object_mut() {
            for (k, v) in data_map {
                state_map.insert(k.clone(), v.clone());
            }
        }
    }

    let status = if !saw_any_binding {
        BindStatus::Static
    } else if live_data.is_none() {
        BindStatus::NoFrame
    } else if saw_missing {
        BindStatus::MissingKey
    } else if saw_bound {
        BindStatus::Bound
    } else {
        BindStatus::Static
    };

    let bound_json = serde_json::to_string(&spec).unwrap_or_else(|_| content.to_string());
    let detail = if status == BindStatus::MissingKey {
        if let Some(k) = trimmed_key
            && section_key_missing
        {
            Some(format!("Key \"{k}\" not found in live frame"))
        } else {
            binds
                .iter()
                .find(|b| b.status == BindStatus::MissingKey)
                .map(|b| format!("Missing key \"{}\" on element \"{}\"", b.path, b.element))
        }
    } else {
        None
    };

    ApplyDeckBindingsResult {
        bound_json,
        spec: Some(spec),
        status,
        binds,
        detail,
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_element_bind_directive(
    el_id: &str,
    el_type: &str,
    el_obj: &mut Map<String, Value>,
    bind_val: &Value,
    scope_data: Option<&Value>,
    root_data: Option<&Value>,
    binds: &mut Vec<ElementBindEntry>,
    saw_bound: &mut bool,
    saw_missing: &mut bool,
) {
    match bind_val {
        Value::String(path) => {
            let trimmed = path.trim();
            if trimmed.is_empty() {
                return;
            }
            let target_prop = default_bind_prop_for_type(el_type);
            let resolved = resolve_with_fallback(scope_data, root_data, trimmed);
            let entry_status = match resolved {
                Some(val) => {
                    *saw_bound = true;
                    set_prop(el_obj, target_prop, val.clone());
                    BindStatus::Bound
                }
                None => {
                    if root_data.is_some() {
                        *saw_missing = true;
                        BindStatus::MissingKey
                    } else {
                        BindStatus::NoFrame
                    }
                }
            };
            binds.push(ElementBindEntry {
                element: el_id.to_string(),
                path: trimmed.to_string(),
                status: entry_status,
            });
        }
        Value::Object(map) => {
            // Supports `{ "path": "metrics.cpu", "prop": "value" }` OR `{ "value": "metrics.cpu", "delta": "metrics.delta" }`.
            if let Some(path) = map.get("path").and_then(Value::as_str) {
                let target_prop = map
                    .get("prop")
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| default_bind_prop_for_type(el_type));
                let resolved = resolve_with_fallback(scope_data, root_data, path);
                let entry_status = match resolved {
                    Some(val) => {
                        *saw_bound = true;
                        set_prop(el_obj, target_prop, val.clone());
                        BindStatus::Bound
                    }
                    None => {
                        if root_data.is_some() {
                            *saw_missing = true;
                            BindStatus::MissingKey
                        } else {
                            BindStatus::NoFrame
                        }
                    }
                };
                binds.push(ElementBindEntry {
                    element: el_id.to_string(),
                    path: path.to_string(),
                    status: entry_status,
                });
            } else {
                for (prop_name, path_val) in map {
                    let Some(path) = path_val.as_str() else {
                        continue;
                    };
                    let resolved = resolve_with_fallback(scope_data, root_data, path);
                    let entry_status = match resolved {
                        Some(val) => {
                            *saw_bound = true;
                            set_prop(el_obj, prop_name, val.clone());
                            BindStatus::Bound
                        }
                        None => {
                            if root_data.is_some() {
                                *saw_missing = true;
                                BindStatus::MissingKey
                            } else {
                                BindStatus::NoFrame
                            }
                        }
                    };
                    binds.push(ElementBindEntry {
                        element: el_id.to_string(),
                        path: path.to_string(),
                        status: entry_status,
                    });
                }
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_and_bind_value(
    el_id: &str,
    val: &mut Value,
    scope_data: Option<&Value>,
    root_data: Option<&Value>,
    binds: &mut Vec<ElementBindEntry>,
    saw_any_binding: &mut bool,
    saw_bound: &mut bool,
    saw_missing: &mut bool,
) {
    match val {
        Value::String(s) => {
            if !s.contains("{{") {
                return;
            }
            let placeholders = extract_placeholder_paths(s);
            if placeholders.is_empty() {
                return;
            }
            *saw_any_binding = true;

            // If the entire string is a single `{{path}}` and resolves to a non-string JSON
            // value (number/bool/array/object), preserve its typed JSON value when useful.
            let trimmed = s.trim();
            if placeholders.len() == 1
                && trimmed.starts_with("{{")
                && trimmed.ends_with("}}")
                && trimmed[2..trimmed.len() - 2].trim() == placeholders[0]
            {
                let path = &placeholders[0];
                if let Some(resolved) = resolve_with_fallback(scope_data, root_data, path) {
                    *saw_bound = true;
                    binds.push(ElementBindEntry {
                        element: el_id.to_string(),
                        path: path.clone(),
                        status: BindStatus::Bound,
                    });
                    *val = resolved.clone();
                    return;
                } else if root_data.is_some() {
                    *saw_missing = true;
                    binds.push(ElementBindEntry {
                        element: el_id.to_string(),
                        path: path.clone(),
                        status: BindStatus::MissingKey,
                    });
                    return;
                } else {
                    binds.push(ElementBindEntry {
                        element: el_id.to_string(),
                        path: path.clone(),
                        status: BindStatus::NoFrame,
                    });
                    return;
                }
            }

            if let Some(ctx) = scope_data.or(root_data) {
                let (rendered, resolved_paths, missing_paths) = interpolate_template_string(s, ctx);
                // Retry missing paths against root_data if scoped lookup missed.
                let (final_rendered, final_resolved, final_missing) = if !missing_paths.is_empty()
                    && scope_data.is_some()
                    && root_data.is_some()
                    && !std::ptr::eq(
                        scope_data.unwrap() as *const Value,
                        root_data.unwrap() as *const Value,
                    ) {
                    let (r2, res2, miss2) =
                        interpolate_template_string(&rendered, root_data.unwrap());
                    let mut all_res = resolved_paths;
                    all_res.extend(res2);
                    (r2, all_res, miss2)
                } else {
                    (rendered, resolved_paths, missing_paths)
                };

                for p in final_resolved {
                    *saw_bound = true;
                    binds.push(ElementBindEntry {
                        element: el_id.to_string(),
                        path: p,
                        status: BindStatus::Bound,
                    });
                }
                for p in final_missing {
                    *saw_missing = true;
                    binds.push(ElementBindEntry {
                        element: el_id.to_string(),
                        path: p,
                        status: BindStatus::MissingKey,
                    });
                }
                *s = final_rendered;
            } else {
                for p in placeholders {
                    binds.push(ElementBindEntry {
                        element: el_id.to_string(),
                        path: p,
                        status: BindStatus::NoFrame,
                    });
                }
            }
        }
        Value::Object(map) => {
            // Handle `{ "$bind": "path" }` or `{ "$state": "/path" }` expression objects.
            if map.len() == 1
                && let Some(path) = map
                    .get("$bind")
                    .or_else(|| map.get("$state"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            {
                *saw_any_binding = true;
                if let Some(resolved) = resolve_with_fallback(scope_data, root_data, &path) {
                    *saw_bound = true;
                    binds.push(ElementBindEntry {
                        element: el_id.to_string(),
                        path,
                        status: BindStatus::Bound,
                    });
                    *val = resolved.clone();
                } else if root_data.is_some() {
                    *saw_missing = true;
                    binds.push(ElementBindEntry {
                        element: el_id.to_string(),
                        path,
                        status: BindStatus::MissingKey,
                    });
                } else {
                    binds.push(ElementBindEntry {
                        element: el_id.to_string(),
                        path,
                        status: BindStatus::NoFrame,
                    });
                }
                return;
            }

            for child in map.values_mut() {
                walk_and_bind_value(
                    el_id,
                    child,
                    scope_data,
                    root_data,
                    binds,
                    saw_any_binding,
                    saw_bound,
                    saw_missing,
                );
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                walk_and_bind_value(
                    el_id,
                    item,
                    scope_data,
                    root_data,
                    binds,
                    saw_any_binding,
                    saw_bound,
                    saw_missing,
                );
            }
        }
        _ => {}
    }
}

fn resolve_with_fallback<'a>(
    scope_data: Option<&'a Value>,
    root_data: Option<&'a Value>,
    path: &str,
) -> Option<&'a Value> {
    scope_data
        .and_then(|d| resolve_bind_path(d, path))
        .or_else(|| root_data.and_then(|d| resolve_bind_path(d, path)))
}

fn set_prop(el_obj: &mut Map<String, Value>, prop_name: &str, value: Value) {
    let props = el_obj
        .entry("props".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(map) = props.as_object_mut() {
        map.insert(prop_name.to_string(), value);
    }
}

fn default_bind_prop_for_type(el_type: &str) -> &'static str {
    match el_type {
        "Table" | "DataTable" => "rows",
        "LineChart" | "BarChart" | "AreaChart" | "PieChart" | "Sparkline" | "Chart" => "data",
        "List" | "Timeline" | "Feed" | "KeyValueList" => "items",
        "Metric" | "Stat" | "Progress" | "Gauge" | "Meter" | "KPI" => "value",
        "Text" | "Heading" | "Markdown" | "Badge" | "Code" | "Callout" => "text",
        _ => "data",
    }
}

/// Compute a client-side `SectionBindReport` for any Deck section against the
/// latest live frame / snapshot payload (`deck-bind.ts`).
pub fn compute_section_bind_report(
    section: &DeckSection,
    live_data: Option<&Value>,
    last_frame_at: Option<&str>,
) -> SectionBindReport {
    let key = section
        .data_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty());

    match section.kind {
        SectionKind::JsonRender => {
            let res = apply_deck_bindings(&section.content, key, live_data);
            SectionBindReport {
                bind: key.map(str::to_string),
                binds: if res.binds.is_empty() {
                    None
                } else {
                    Some(res.binds)
                },
                detail: res.detail,
                kind: section.kind,
                last_frame_at: last_frame_at.map(str::to_string),
                section_id: section.id.clone(),
                status: res.status,
                title: section.title.clone(),
            }
        }
        SectionKind::Note => {
            let placeholders = extract_placeholder_paths(&section.content);
            let (status, detail) = compute_template_bind_status(key, &placeholders, live_data);
            SectionBindReport {
                bind: key.map(str::to_string),
                binds: None,
                detail,
                kind: section.kind,
                last_frame_at: last_frame_at.map(str::to_string),
                section_id: section.id.clone(),
                status,
                title: section.title.clone(),
            }
        }
        SectionKind::Html => {
            // HTML sections bind either via `data_key` or via `window.theuthDeck` / `onFrame`.
            let uses_bridge = section.content.contains("theuthDeck")
                || section.content.contains("onFrame")
                || section.content.contains("{{");
            let status = if let Some(k) = key {
                match live_data {
                    None => BindStatus::NoFrame,
                    Some(d) => {
                        if resolve_bind_path(d, k).is_some() {
                            BindStatus::Bound
                        } else {
                            BindStatus::MissingKey
                        }
                    }
                }
            } else if uses_bridge {
                if live_data.is_some() {
                    BindStatus::Bound
                } else {
                    BindStatus::NoFrame
                }
            } else {
                BindStatus::Static
            };
            let detail = if status == BindStatus::MissingKey {
                key.map(|k| format!("Key \"{k}\" not found in live frame"))
            } else {
                None
            };
            SectionBindReport {
                bind: key.map(str::to_string),
                binds: None,
                detail,
                kind: section.kind,
                last_frame_at: last_frame_at.map(str::to_string),
                section_id: section.id.clone(),
                status,
                title: section.title.clone(),
            }
        }
        SectionKind::Openui => {
            // OpenUI sections consume `$data` / `$deck_status` or `data_key`.
            let uses_live = key.is_some()
                || section.content.contains("$data")
                || section.content.contains("$frame")
                || section.content.contains("$deck_status")
                || section.content.contains("{{");
            let (status, detail) = if let Some(k) = key {
                match live_data {
                    None => (BindStatus::NoFrame, None),
                    Some(d) => {
                        if resolve_bind_path(d, k).is_some() {
                            (BindStatus::Bound, None)
                        } else {
                            (
                                BindStatus::MissingKey,
                                Some(format!("Key \"{k}\" not found in live frame")),
                            )
                        }
                    }
                }
            } else if uses_live {
                if live_data.is_some() {
                    (BindStatus::Bound, None)
                } else {
                    (BindStatus::NoFrame, None)
                }
            } else {
                (BindStatus::Static, None)
            };
            SectionBindReport {
                bind: key.map(str::to_string),
                binds: None,
                detail,
                kind: section.kind,
                last_frame_at: last_frame_at.map(str::to_string),
                section_id: section.id.clone(),
                status,
                title: section.title.clone(),
            }
        }
        SectionKind::Model3d => {
            let placeholders = extract_placeholder_paths(&section.content);
            let (status, detail) = compute_template_bind_status(key, &placeholders, live_data);
            SectionBindReport {
                bind: key.map(str::to_string),
                binds: None,
                detail,
                kind: section.kind,
                last_frame_at: last_frame_at.map(str::to_string),
                section_id: section.id.clone(),
                status,
                title: section.title.clone(),
            }
        }
    }
}

fn compute_template_bind_status(
    key: Option<&str>,
    placeholders: &[String],
    live_data: Option<&Value>,
) -> (BindStatus, Option<String>) {
    if key.is_none() && placeholders.is_empty() {
        return (BindStatus::Static, None);
    }
    let Some(data) = live_data else {
        return (BindStatus::NoFrame, None);
    };
    let scope = if let Some(k) = key {
        match resolve_bind_path(data, k) {
            Some(v) => v,
            None => {
                return (
                    BindStatus::MissingKey,
                    Some(format!("Key \"{k}\" not found in live frame")),
                );
            }
        }
    } else {
        data
    };

    for p in placeholders {
        if resolve_bind_path(scope, p).is_none() && resolve_bind_path(data, p).is_none() {
            return (
                BindStatus::MissingKey,
                Some(format!("Template placeholder \"{{{{{p}}}}}\" not found")),
            );
        }
    }
    (BindStatus::Bound, None)
}
