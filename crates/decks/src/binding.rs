//! Pure Deck live data binding engine & bind report (design doc 229).
//!
//! Shared contract across backend and UI:
//! - A Deck "frame" is the JSON object emitted via `deck_emit(payload, durable=...)`.
//! - A bind path is a dot path into that frame (`kpis`, `raw.daily`, `rows.0.name`);
//!   an empty path selects the whole frame.
//! - Backend is the source of truth for computing per-section bind reports.

use document::deck::{DeckSection, SectionKind};
use serde_json::{Map, Value};

use crate::model::{BindStatus, ElementBindEntry, ScriptTypeError, SectionBindReport};

/// Resolve a dot path (`kpis`, `raw.daily`, `rows.0.name`) against `root`.
/// An empty (or whitespace-only) path returns `Some(root)`.
pub fn resolve_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Some(root);
    }
    let mut cur = root;
    for seg in trimmed.split('.') {
        if seg.is_empty() {
            return None;
        }
        cur = match cur {
            Value::Object(map) => map.get(seg)?,
            Value::Array(arr) => {
                let idx = seg.parse::<usize>().ok()?;
                arr.get(idx)?
            }
            _ => return None,
        };
    }
    Some(cur)
}

/// Merge a section-scoped `deck_emit(payload, ..., section=X)` into an existing frame object
/// under `section_path` without replacing or clobbering any other sections' keys.
///
/// Supports both top-level keys (`"kpis"`) and nested dot paths (`"raw.daily"`).
pub fn merge_section_payload(base: Option<&Value>, section_path: &str, payload: Value) -> Value {
    let trimmed = section_path.trim();
    if trimmed.is_empty() {
        return payload;
    }
    let mut root = match base {
        Some(Value::Object(map)) => Value::Object(map.clone()),
        _ => Value::Object(Map::new()),
    };
    let segments: Vec<&str> = trimmed.split('.').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return payload;
    }
    set_path_value(&mut root, &segments, payload);
    root
}

fn set_path_value(cur: &mut Value, segments: &[&str], payload: Value) {
    if !cur.is_object() {
        *cur = Value::Object(Map::new());
    }
    let map = cur.as_object_mut().expect("object ensured above");
    if segments.len() == 1 {
        map.insert(segments[0].to_owned(), payload);
        return;
    }
    let child = map
        .entry(segments[0].to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    set_path_value(child, &segments[1..], payload);
}

/// Returns true when `value` is a full `json-render` spec (`{ "root": "...", "elements": { ... } }`).
pub fn is_full_json_render_spec(value: &Value) -> bool {
    value.as_object().is_some_and(|obj| {
        obj.get("root")
            .and_then(Value::as_str)
            .is_some_and(|r| !r.is_empty())
            && obj.get("elements").and_then(Value::as_object).is_some()
    })
}

/// Whether `json_render` component `component_type` can bind directly to `value` per the contract:
/// - Object -> shallow-merged over props (valid for any component)
/// - Array -> primary list prop for list/chart/sparkline components
/// - Scalar (string/number/bool) -> `value` (Metric, Gauge, Progress) or `text` (Text, Heading)
/// - Null -> accepted (preserves authored defaults)
pub fn json_render_component_accepts_value(component_type: &str, value: &Value) -> bool {
    match value {
        Value::Object(_) | Value::Null => true,
        Value::Array(_) => matches!(
            component_type,
            "MetricGrid"
                | "Bars"
                | "Checklist"
                | "KeyValueList"
                | "Timeline"
                | "Steps"
                | "Tags"
                | "LinkList"
                | "FileList"
                | "Table"
                | "BarChart"
                | "LineChart"
                | "Sparkline"
        ),
        Value::String(_) | Value::Number(_) | Value::Bool(_) => {
            matches!(
                component_type,
                "Metric" | "Gauge" | "Progress" | "Text" | "Heading"
            )
        }
    }
}

/// Extract unique `{{path}}` / `{{path|default}}` interpolation paths in order of appearance.
pub fn extract_template_paths(text: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            break;
        };
        let inside = &after_open[..end];
        let raw_path = inside.split('|').next().unwrap_or("").trim();
        if !raw_path.is_empty()
            && !raw_path.contains('{')
            && !raw_path.contains('}')
            && !raw_path.chars().any(char::is_whitespace)
            && !paths.iter().any(|p| p == raw_path)
        {
            paths.push(raw_path.to_owned());
        }
        rest = &after_open[end + 2..];
    }
    paths
}

/// Compute the per-section live data bind report for `sections` against the latest `frame`.
pub fn compute_bind_report(
    sections: &[DeckSection],
    frame: Option<&Value>,
    last_frame_at: Option<&str>,
) -> Vec<SectionBindReport> {
    sections
        .iter()
        .map(|sec| evaluate_section_bind(sec, frame, last_frame_at))
        .collect()
}

fn evaluate_section_bind(
    sec: &DeckSection,
    frame: Option<&Value>,
    last_frame_at: Option<&str>,
) -> SectionBindReport {
    let bind = sec
        .data_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let last_frame_at = last_frame_at.map(str::to_owned);

    match sec.kind {
        SectionKind::JsonRender => evaluate_json_render(sec, bind, frame, last_frame_at),
        SectionKind::Openui => evaluate_openui(sec, bind, frame, last_frame_at),
        SectionKind::Note => evaluate_note(sec, bind, frame, last_frame_at),
        SectionKind::Html => evaluate_html(sec, bind, frame, last_frame_at),
    }
}

fn evaluate_json_render(
    sec: &DeckSection,
    bind: Option<String>,
    frame: Option<&Value>,
    last_frame_at: Option<String>,
) -> SectionBindReport {
    let parsed_spec = serde_json::from_str::<Value>(&sec.content).ok();
    let mut element_defs: Vec<(String, String, String)> = Vec::new(); // (element_id, type, bind_path)
    let mut root_type: Option<String> = None;

    if let Some(ref spec) = parsed_spec
        && let Some(elements) = spec.get("elements").and_then(Value::as_object)
    {
        if let Some(root_id) = spec.get("root").and_then(Value::as_str) {
            root_type = elements
                .get(root_id)
                .and_then(|el| el.get("type"))
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        let mut keys: Vec<&String> = elements.keys().collect();
        keys.sort();
        for el_id in keys {
            if let Some(el_obj) = elements.get(el_id).and_then(Value::as_object)
                && let Some(path) = el_obj
                    .get("bind")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
            {
                let el_type = el_obj
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                element_defs.push((el_id.clone(), el_type, path.to_owned()));
            }
        }
    }

    let template_paths = extract_template_paths(&sec.content);
    let has_any_binding =
        bind.is_some() || !element_defs.is_empty() || !template_paths.is_empty();

    if !has_any_binding {
        return SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind: None,
            status: BindStatus::Static,
            last_frame_at,
            detail: Some(
                "static json_render spec (no data_key, element bind, or {{path}} templates)".into(),
            ),
            binds: Vec::new(),
        };
    }

    let Some(frame_val) = frame else {
        let binds = element_defs
            .into_iter()
            .map(|(element, _, path)| ElementBindEntry {
                element,
                path,
                status: BindStatus::NoFrame,
            })
            .collect();
        return SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind,
            status: BindStatus::NoFrame,
            last_frame_at,
            detail: Some("no frame emitted yet".into()),
            binds,
        };
    };

    // Resolve section-level `data_key` slice when set; otherwise resolve against whole frame.
    let slice = match bind.as_deref() {
        Some(dk) => match resolve_path(frame_val, dk) {
            Some(v) => v,
            None => {
                let detail = format!("frame is missing data_key `{dk}`");
                let binds = element_defs
                    .into_iter()
                    .map(|(element, _, path)| ElementBindEntry {
                        element,
                        path,
                        status: BindStatus::MissingKey,
                    })
                    .collect();
                return SectionBindReport {
                    section_id: sec.id.clone(),
                    title: sec.title.clone(),
                    kind: sec.kind,
                    bind,
                    status: BindStatus::MissingKey,
                    last_frame_at,
                    detail: Some(detail),
                    binds,
                };
            }
        },
        None => frame_val,
    };

    // Full json-render spec at `data_key` replaces the authored spec completely.
    if let Some(ref dk) = bind
        && is_full_json_render_spec(slice)
    {
        return SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind: Some(dk.clone()),
            status: BindStatus::Bound,
            last_frame_at,
            detail: Some(format!("data_key `{dk}` provides full json-render spec")),
            binds: Vec::new(),
        };
    }

    // Evaluate element-level `bind` paths against `slice`.
    let mut binds = Vec::with_capacity(element_defs.len());
    let mut missing_elements = Vec::new();
    let mut unsupported_elements = Vec::new();

    for (el_id, el_type, el_path) in element_defs {
        let status = match resolve_path(slice, &el_path) {
            None => {
                missing_elements.push(format!("{el_id}->{el_path}"));
                BindStatus::MissingKey
            }
            Some(val) => {
                if el_type.is_empty() || json_render_component_accepts_value(&el_type, val) {
                    BindStatus::Bound
                } else {
                    unsupported_elements.push(format!(
                        "{el_id} ({el_type}) cannot bind to {} at `{el_path}`",
                        json_kind_label(val)
                    ));
                    BindStatus::Unsupported
                }
            }
        };
        binds.push(ElementBindEntry {
            element: el_id,
            path: el_path,
            status,
        });
    }

    if !binds.is_empty() {
        let (status, detail) = if !unsupported_elements.is_empty() {
            (
                BindStatus::Unsupported,
                Some(unsupported_elements.join("; ")),
            )
        } else if !missing_elements.is_empty() {
            (
                BindStatus::MissingKey,
                Some(format!(
                    "missing element bind path(s): {}",
                    missing_elements.join(", ")
                )),
            )
        } else {
            (
                BindStatus::Bound,
                Some(format!("{} element bind(s) resolved", binds.len())),
            )
        };
        return SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind,
            status,
            last_frame_at,
            detail,
            binds,
        };
    }

    // No element-level `bind` entries: check template paths if present, else root compatibility with `data_key`.
    if !template_paths.is_empty() {
        let missing: Vec<&str> = template_paths
            .iter()
            .filter(|p| resolve_path(slice, p).is_none())
            .map(String::as_str)
            .collect();
        let (status, detail) = if missing.is_empty() {
            (
                BindStatus::Bound,
                Some(format!(
                    "{} template path(s) resolved",
                    template_paths.len()
                )),
            )
        } else {
            (
                BindStatus::MissingKey,
                Some(format!(
                    "missing template path(s): {}",
                    missing.join(", ")
                )),
            )
        };
        return SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind,
            status,
            last_frame_at,
            detail,
            binds,
        };
    }

    // Only `data_key` is set (non-spec value, no element binds, no templates): check root element compatibility.
    let dk_label = bind.as_deref().unwrap_or("").to_owned();
    if let Some(ref rt) = root_type
        && !json_render_component_accepts_value(rt, slice)
    {
        return SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind,
            status: BindStatus::Unsupported,
            last_frame_at,
            detail: Some(format!(
                "root component `{rt}` cannot bind directly to {} at `{dk_label}`",
                json_kind_label(slice)
            )),
            binds,
        };
    }

    SectionBindReport {
        section_id: sec.id.clone(),
        title: sec.title.clone(),
        kind: sec.kind,
        bind,
        status: BindStatus::Bound,
        last_frame_at,
        detail: Some(format!("bound to `{dk_label}`")),
        binds,
    }
}

fn evaluate_openui(
    sec: &DeckSection,
    bind: Option<String>,
    frame: Option<&Value>,
    last_frame_at: Option<String>,
) -> SectionBindReport {
    let uses_deck_data = sec.content.contains("$deck_data");
    let uses_deck_status = sec.content.contains("$deck_status");

    if bind.is_none() && !uses_deck_data && !uses_deck_status {
        return SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind: None,
            status: BindStatus::Static,
            last_frame_at,
            detail: Some("static openui section (no $deck_data or $deck_status reference)".into()),
            binds: Vec::new(),
        };
    }

    if bind.is_none() && !uses_deck_data && uses_deck_status {
        return SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind: None,
            status: BindStatus::Bound,
            last_frame_at,
            detail: Some("bound to runtime $deck_status".into()),
            binds: Vec::new(),
        };
    }

    let Some(frame_val) = frame else {
        return SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind,
            status: BindStatus::NoFrame,
            last_frame_at,
            detail: Some("no frame emitted yet".into()),
            binds: Vec::new(),
        };
    };

    if let Some(ref dk) = bind {
        return match resolve_path(frame_val, dk) {
            Some(_) => SectionBindReport {
                section_id: sec.id.clone(),
                title: sec.title.clone(),
                kind: sec.kind,
                bind: Some(dk.clone()),
                status: BindStatus::Bound,
                last_frame_at,
                detail: Some(format!("$deck_data bound to `{dk}`")),
                binds: Vec::new(),
            },
            None => SectionBindReport {
                section_id: sec.id.clone(),
                title: sec.title.clone(),
                kind: sec.kind,
                bind: Some(dk.clone()),
                status: BindStatus::MissingKey,
                last_frame_at,
                detail: Some(format!("frame is missing data_key `{dk}`")),
                binds: Vec::new(),
            },
        };
    }

    SectionBindReport {
        section_id: sec.id.clone(),
        title: sec.title.clone(),
        kind: sec.kind,
        bind: None,
        status: BindStatus::Bound,
        last_frame_at,
        detail: Some("$deck_data bound to full frame".into()),
        binds: Vec::new(),
    }
}

fn evaluate_note(
    sec: &DeckSection,
    bind: Option<String>,
    frame: Option<&Value>,
    last_frame_at: Option<String>,
) -> SectionBindReport {
    let paths = extract_template_paths(&sec.content);

    // Note sections bind via `{{path}}` interpolation (including inside fenced json-render/mermaid
    // blocks), not bare `data_key`.
    if paths.is_empty() {
        let Some(ref dk) = bind else {
            return SectionBindReport {
                section_id: sec.id.clone(),
                title: sec.title.clone(),
                kind: sec.kind,
                bind: None,
                status: BindStatus::Static,
                last_frame_at,
                detail: Some("static markdown note (no {{path}} placeholders)".into()),
                binds: Vec::new(),
            };
        };
        let Some(frame_val) = frame else {
            return SectionBindReport {
                section_id: sec.id.clone(),
                title: sec.title.clone(),
                kind: sec.kind,
                bind,
                status: BindStatus::NoFrame,
                last_frame_at,
                detail: Some("no frame emitted yet".into()),
                binds: Vec::new(),
            };
        };
        return match resolve_path(frame_val, dk) {
            Some(_) => SectionBindReport {
                section_id: sec.id.clone(),
                title: sec.title.clone(),
                kind: sec.kind,
                bind: Some(dk.clone()),
                status: BindStatus::Unsupported,
                last_frame_at,
                detail: Some(format!(
                    "note sections ignore data_key `{dk}`; use {{{{{dk}}}}} interpolation in markdown"
                )),
                binds: Vec::new(),
            },
            None => SectionBindReport {
                section_id: sec.id.clone(),
                title: sec.title.clone(),
                kind: sec.kind,
                bind: Some(dk.clone()),
                status: BindStatus::MissingKey,
                last_frame_at,
                detail: Some(format!("frame is missing data_key `{dk}`")),
                binds: Vec::new(),
            },
        };
    }

    let Some(frame_val) = frame else {
        return SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind,
            status: BindStatus::NoFrame,
            last_frame_at,
            detail: Some("no frame emitted yet".into()),
            binds: Vec::new(),
        };
    };

    let missing: Vec<&str> = paths
        .iter()
        .filter(|p| resolve_path(frame_val, p).is_none())
        .map(String::as_str)
        .collect();
    if missing.is_empty() {
        SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind,
            status: BindStatus::Bound,
            last_frame_at,
            detail: Some(format!("{} {{{{path}}}} placeholder(s) resolved", paths.len())),
            binds: Vec::new(),
        }
    } else {
        SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind,
            status: BindStatus::MissingKey,
            last_frame_at,
            detail: Some(format!(
                "missing {{{{path}}}} key(s): {}",
                missing.join(", ")
            )),
            binds: Vec::new(),
        }
    }
}

fn evaluate_html(
    sec: &DeckSection,
    bind: Option<String>,
    frame: Option<&Value>,
    last_frame_at: Option<String>,
) -> SectionBindReport {
    let consumes_live = sec.content.contains("theuthDeck")
        || sec.content.contains("theuth-deck")
        || sec.content.contains("addEventListener('message'")
        || sec.content.contains("addEventListener(\"message\"")
        || sec.content.contains("onmessage");

    if !consumes_live {
        let Some(ref dk) = bind else {
            return SectionBindReport {
                section_id: sec.id.clone(),
                title: sec.title.clone(),
                kind: sec.kind,
                bind: None,
                status: BindStatus::Static,
                last_frame_at,
                detail: Some("static html section (does not subscribe to window.theuthDeck)".into()),
                binds: Vec::new(),
            };
        };
        let Some(frame_val) = frame else {
            return SectionBindReport {
                section_id: sec.id.clone(),
                title: sec.title.clone(),
                kind: sec.kind,
                bind,
                status: BindStatus::NoFrame,
                last_frame_at,
                detail: Some("no frame emitted yet".into()),
                binds: Vec::new(),
            };
        };
        return match resolve_path(frame_val, dk) {
            Some(_) => SectionBindReport {
                section_id: sec.id.clone(),
                title: sec.title.clone(),
                kind: sec.kind,
                bind: Some(dk.clone()),
                status: BindStatus::Unsupported,
                last_frame_at,
                detail: Some(format!(
                    "html section sets data_key `{dk}` but does not consume window.theuthDeck or postMessage"
                )),
                binds: Vec::new(),
            },
            None => SectionBindReport {
                section_id: sec.id.clone(),
                title: sec.title.clone(),
                kind: sec.kind,
                bind: Some(dk.clone()),
                status: BindStatus::MissingKey,
                last_frame_at,
                detail: Some(format!("frame is missing data_key `{dk}`")),
                binds: Vec::new(),
            },
        };
    }

    let Some(frame_val) = frame else {
        return SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind,
            status: BindStatus::NoFrame,
            last_frame_at,
            detail: Some("no frame emitted yet".into()),
            binds: Vec::new(),
        };
    };

    if let Some(ref dk) = bind
        && resolve_path(frame_val, dk).is_none()
    {
        return SectionBindReport {
            section_id: sec.id.clone(),
            title: sec.title.clone(),
            kind: sec.kind,
            bind: Some(dk.clone()),
            status: BindStatus::MissingKey,
            last_frame_at,
            detail: Some(format!("frame is missing data_key `{dk}`")),
            binds: Vec::new(),
        };
    }

    SectionBindReport {
        section_id: sec.id.clone(),
        title: sec.title.clone(),
        kind: sec.kind,
        bind,
        status: BindStatus::Bound,
        last_frame_at,
        detail: Some("receives live frames via window.theuthDeck / postMessage".into()),
        binds: Vec::new(),
    }
}

fn json_kind_label(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Extract a 1-based Python source line number from a Monty exception or `ty` diagnostic.
pub fn extract_error_line(msg: &str) -> Option<u32> {
    // 1. `main.py:LINE:` (ty diagnostics / compact traceback)
    if let Some(idx) = msg.find("main.py:") {
        let rest = &msg[idx + "main.py:".len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(line) = digits.parse::<u32>()
            && line > 0
        {
            return Some(line);
        }
    }
    // 2. `line N` (standard Python traceback `File "...", line N`)
    for token in ["line ", "Line "] {
        let mut search = msg;
        while let Some(idx) = search.find(token) {
            let rest = &search[idx + token.len()..];
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(line) = digits.parse::<u32>()
                && line > 0
            {
                return Some(line);
            }
            search = rest;
        }
    }
    None
}

/// Parse Monty/ty typing diagnostics into structured [`ScriptTypeError`] entries.
pub fn parse_type_errors(diag: &str) -> Vec<ScriptTypeError> {
    let mut out = Vec::new();
    let lines: Vec<&str> = diag.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i].trim();
        if let Some(rest) = line.strip_prefix("error[")
            && let Some(close) = rest.find("]:")
        {
            let code = rest[..close].trim().to_owned();
            let message = rest[close + 2..].trim().to_owned();
            let mut src_line = None;
            let mut src_col = None;
            for lookahead in lines.iter().skip(i + 1).take(3) {
                let trimmed = lookahead.trim();
                if let Some(loc_idx) = trimmed.find("main.py:") {
                    let loc = &trimmed[loc_idx + "main.py:".len()..];
                    let mut parts = loc.split(':');
                    if let Some(l) = parts.next().and_then(|s| s.parse::<u32>().ok()) {
                        src_line = Some(l);
                    }
                    if let Some(c) = parts
                        .next()
                        .map(|s| s.chars().take_while(char::is_ascii_digit).collect::<String>())
                        .and_then(|s| s.parse::<u32>().ok())
                    {
                        src_col = Some(c);
                    }
                    break;
                }
            }
            out.push(ScriptTypeError {
                message,
                line: src_line,
                column: src_col,
                code: Some(code),
            });
        }
        i += 1;
    }
    if out.is_empty() && !diag.trim().is_empty() {
        out.push(ScriptTypeError {
            message: diag.trim().to_owned(),
            line: extract_error_line(diag),
            column: None,
            code: None,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_sec(id: &str, kind: SectionKind, content: &str, data_key: Option<&str>) -> DeckSection {
        DeckSection {
            id: id.to_owned(),
            alias: format!("s_{id}"),
            kind,
            title: format!("Section {id}"),
            content: content.to_owned(),
            col_span: 6,
            height: None,
            data_key: data_key.map(str::to_owned),
            archived: false,
            rev: 1,
            rank: 1000.0,
            created_at: 0,
            created_by: "owner".into(),
            updated_at: 0,
            updated_by: "owner".into(),
        }
    }

    #[test]
    fn resolve_dot_and_array_paths() {
        let frame = json!({
            "kpis": { "total": 42 },
            "rows": [
                { "name": "alpha", "count": 10 },
                { "name": "beta", "count": 20 }
            ]
        });
        assert_eq!(resolve_path(&frame, ""), Some(&frame));
        assert_eq!(resolve_path(&frame, "kpis.total"), Some(&json!(42)));
        assert_eq!(resolve_path(&frame, "rows.0.name"), Some(&json!("alpha")));
        assert_eq!(resolve_path(&frame, "rows.1.count"), Some(&json!(20)));
        assert_eq!(resolve_path(&frame, "rows.2.name"), None);
        assert_eq!(resolve_path(&frame, "missing.key"), None);
    }

    #[test]
    fn merge_section_payload_preserves_other_sections() {
        let base = json!({ "kpis": { "arr": 100 }, "daily": [1, 2, 3] });
        let merged = merge_section_payload(Some(&base), "kpis", json!({ "arr": 250 }));
        assert_eq!(merged["kpis"]["arr"], 250);
        assert_eq!(merged["daily"], json!([1, 2, 3]));

        let nested = merge_section_payload(Some(&merged), "raw.weekly", json!([7, 8]));
        assert_eq!(nested["raw"]["weekly"], json!([7, 8]));
        assert_eq!(nested["kpis"]["arr"], 250);
        assert_eq!(nested["daily"], json!([1, 2, 3]));
    }

    #[test]
    fn bind_report_json_render_full_spec_replace() {
        let sec = make_sec(
            "jr_full",
            SectionKind::JsonRender,
            r#"{"root":"r","elements":{"r":{"type":"Text","props":{"text":"placeholder"}}}}"#,
            Some("dynamic_spec"),
        );
        let frame = json!({
            "dynamic_spec": {
                "root": "grid",
                "elements": {
                    "grid": { "type": "MetricGrid", "props": { "items": [] } }
                }
            }
        });
        let report = compute_bind_report(&[sec], Some(&frame), Some("2026-11-30T10:00:00Z"));
        assert_eq!(report.len(), 1);
        assert_eq!(report[0].status, BindStatus::Bound);
        assert_eq!(report[0].bind.as_deref(), Some("dynamic_spec"));
        assert!(
            report[0]
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("full json-render spec")
        );
    }

    #[test]
    fn bind_report_json_render_element_binds_and_missing_key() {
        let content = json!({
            "root": "stack",
            "elements": {
                "stack": { "type": "Stack", "children": ["kpis", "chart", "missing_tbl"] },
                "kpis": { "type": "MetricGrid", "bind": "kpis", "props": { "items": [] } },
                "chart": { "type": "BarChart", "bind": "raw.daily", "props": {} },
                "missing_tbl": { "type": "Table", "bind": "raw.absent", "props": { "columns": [], "rows": [] } }
            }
        })
        .to_string();
        let sec = make_sec("jr_el", SectionKind::JsonRender, &content, None);
        let frame = json!({
            "kpis": [{ "label": "ARR", "value": "$500k" }],
            "raw": { "daily": [{ "label": "Mon", "value": 12 }] }
        });
        let report = compute_bind_report(&[sec], Some(&frame), Some("2026-11-30T10:00:00Z"));
        assert_eq!(report[0].status, BindStatus::MissingKey);
        assert_eq!(report[0].binds.len(), 3);
        let by_el: std::collections::HashMap<_, _> = report[0]
            .binds
            .iter()
            .map(|b| (b.element.as_str(), b.status))
            .collect();
        assert_eq!(by_el["kpis"], BindStatus::Bound);
        assert_eq!(by_el["chart"], BindStatus::Bound);
        assert_eq!(by_el["missing_tbl"], BindStatus::MissingKey);
    }

    #[test]
    fn bind_report_json_render_element_bind_scoped_by_data_key() {
        let content = json!({
            "root": "m",
            "elements": {
                "m": { "type": "Metric", "bind": "count", "props": { "label": "Count", "value": 0 } }
            }
        })
        .to_string();
        let sec = make_sec("jr_scoped", SectionKind::JsonRender, &content, Some("summary"));
        let frame = json!({ "summary": { "count": 99 } });
        let report = compute_bind_report(&[sec], Some(&frame), None);
        assert_eq!(report[0].status, BindStatus::Bound);
        assert_eq!(report[0].binds[0].status, BindStatus::Bound);
    }

    #[test]
    fn bind_report_note_dot_paths_and_unsupported() {
        let note_ok = make_sec(
            "n1",
            SectionKind::Note,
            "Total revenue: {{summary.total}} across {{rows.0.name}}.",
            None,
        );
        let note_missing = make_sec("n2", SectionKind::Note, "Missing: {{summary.nope}}", None);
        let note_unsupported = make_sec(
            "n3",
            SectionKind::Note,
            "Static markdown with data_key set",
            Some("summary"),
        );
        let note_static = make_sec("n4", SectionKind::Note, "Just text.", None);

        let frame = json!({
            "summary": { "total": "$12k" },
            "rows": [{ "name": "US-East" }]
        });
        let report = compute_bind_report(
            &[note_ok, note_missing, note_unsupported, note_static],
            Some(&frame),
            Some("2026-11-30T10:00:00Z"),
        );
        assert_eq!(report[0].status, BindStatus::Bound);
        assert_eq!(report[1].status, BindStatus::MissingKey);
        assert_eq!(report[2].status, BindStatus::Unsupported);
        assert_eq!(report[3].status, BindStatus::Static);
    }

    #[test]
    fn bind_report_openui_and_html_and_unsupported() {
        let oui_bound = make_sec(
            "o1",
            SectionKind::Openui,
            "$deck_data = {}\nroot = Card([TextContent($deck_data.title)])",
            Some("overview"),
        );
        let oui_missing = make_sec(
            "o2",
            SectionKind::Openui,
            "$deck_data = {}\nroot = Card([])",
            Some("missing_slice"),
        );
        let html_bound = make_sec(
            "h1",
            SectionKind::Html,
            "<script>window.theuthDeck.onData(d => console.log(d))</script>",
            None,
        );
        let html_unsupported = make_sec(
            "h2",
            SectionKind::Html,
            "<div>Hello without script</div>",
            Some("overview"),
        );
        let jr_unsupported = make_sec(
            "jr_bad",
            SectionKind::JsonRender,
            &json!({
                "root": "m",
                "elements": {
                    "m": { "type": "Metric", "bind": "arr", "props": { "label": "Bad" } }
                }
            })
            .to_string(),
            None,
        );

        let frame = json!({
            "overview": { "title": "Pulse" },
            "arr": [1, 2, 3]
        });
        let report = compute_bind_report(
            &[oui_bound, oui_missing, html_bound, html_unsupported, jr_unsupported],
            Some(&frame),
            Some("2026-11-30T10:00:00Z"),
        );
        assert_eq!(report[0].status, BindStatus::Bound);
        assert_eq!(report[1].status, BindStatus::MissingKey);
        assert_eq!(report[2].status, BindStatus::Bound);
        assert_eq!(report[3].status, BindStatus::Unsupported);
        assert_eq!(report[4].status, BindStatus::Unsupported);
        assert_eq!(report[4].binds[0].status, BindStatus::Unsupported);

        // No frame emitted yet -> NoFrame for dynamic sections.
        let no_frame_report = compute_bind_report(
            &[make_sec("h3", SectionKind::Html, "<script>window.theuthDeck.onData(()=>{})</script>", None)],
            None,
            None,
        );
        assert_eq!(no_frame_report[0].status, BindStatus::NoFrame);
    }

    #[test]
    fn extract_line_and_parse_type_errors_work() {
        assert_eq!(
            extract_error_line("Traceback (most recent call last):\n  File \"main.py\", line 14, in on_step\nRuntimeError: boom"),
            Some(14)
        );
        assert_eq!(
            extract_error_line("error[unsupported-operator]: Operator `+` is not supported\n --> main.py:7:12"),
            Some(7)
        );
        let errs = parse_type_errors(
            "error[unsupported-operator]: Operator `+` is not supported between `None | str | int` and `Literal[\"s\"]`\n --> main.py:4:12\n",
        );
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].line, Some(4));
        assert_eq!(errs[0].column, Some(12));
        assert_eq!(errs[0].code.as_deref(), Some("unsupported-operator"));
    }
}
