//! Strict validation of [`WidgetSpec`] and the closed [`Node`] set.
//!
//! Ensures every agent-authored widget stays strictly within the reviewed native
//! vocabulary (App Store Guideline 2.5.2): no unknown node types, no script/HTML
//! injection, bounded depth & node count, safe URL schemes, and valid refresh bounds.

use std::collections::HashSet;

use serde_json::Value;

use crate::model::{
    ButtonIntent, ItemsOrBind, MAX_ALLOWED_INTERVAL_SECS, MIN_ALLOWED_INTERVAL_SECS, Node,
    NumberOrBind, ValuesOrBind, WidgetDataSource, WidgetFamily, WidgetSpec,
};

/// Closed list of allowed `Node.type` discriminants.
pub const ALLOWED_NODE_TYPES: &[&str] = &[
    "Stack",
    "Text",
    "Metric",
    "Gauge",
    "Sparkline",
    "List",
    "Symbol",
    "Spacer",
    "Divider",
    "Button",
    "Date",
];

/// Maximum nesting depth of a widget layout tree.
pub const MAX_TREE_DEPTH: usize = 12;

/// Maximum total nodes in a widget layout tree.
pub const MAX_NODE_COUNT: usize = 128;

/// Maximum serialized JSON byte length of a [`WidgetSpec`].
pub const MAX_SPEC_JSON_BYTES: usize = 64 * 1024;

/// Maximum characters in a widget name.
pub const MAX_NAME_LEN: usize = 80;

/// Maximum characters in any text/label/detail field.
pub const MAX_STRING_LEN: usize = 512;

/// Maximum points in a [`Node::Sparkline`].
pub const MAX_SPARKLINE_POINTS: usize = 120;

/// Maximum items in a [`Node::List`].
pub const MAX_LIST_ITEMS: usize = 20;

/// Validation error with a human- and agent-readable message.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid widget spec: {0}")]
pub struct ValidationError(pub String);

/// Parse and strictly validate a raw JSON layout value against the closed [`Node`] set.
///
/// Rejects unknown node types, unknown fields, invalid types, and structural violations
/// before deserializing into [`Node`].
pub fn parse_and_validate_layout(raw: &Value) -> Result<Node, ValidationError> {
    let mut count = 0usize;
    validate_node_json(raw, 0, &mut count, "$")?;
    let node: Node = serde_json::from_value(raw.clone())
        .map_err(|e| ValidationError(format!("layout schema error: {e}")))?;
    validate_node(&node, 0, &mut 0, "$")?;
    Ok(node)
}

/// Validate a complete [`WidgetSpec`].
pub fn validate_spec(spec: &WidgetSpec) -> Result<(), ValidationError> {
    if !spec.id.starts_with("w_") || spec.id.len() < 4 || spec.id.len() > 64 {
        return Err(ValidationError(format!(
            "widget id `{}` must start with `w_`",
            spec.id
        )));
    }
    let name = spec.name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_LEN {
        return Err(ValidationError(format!(
            "name must be 1..={MAX_NAME_LEN} non-whitespace characters"
        )));
    }
    if spec.rev == 0 {
        return Err(ValidationError("rev must be >= 1".into()));
    }
    validate_families(&spec.families)?;

    if !(MIN_ALLOWED_INTERVAL_SECS..=MAX_ALLOWED_INTERVAL_SECS)
        .contains(&spec.refresh.min_interval_secs)
    {
        return Err(ValidationError(format!(
            "refresh.min_interval_secs ({}) must be between {MIN_ALLOWED_INTERVAL_SECS} and {MAX_ALLOWED_INTERVAL_SECS}",
            spec.refresh.min_interval_secs
        )));
    }

    if let Some(ref data) = spec.data {
        validate_data_source(data)?;
    }

    if let Some(ref tap) = spec.tap
        && let Some(ref open) = tap.open
    {
        validate_url_or_template(open, "tap.open")?;
    }

    let mut count = 0usize;
    validate_node(&spec.layout, 0, &mut count, "$")?;

    let encoded = serde_json::to_vec(spec)
        .map_err(|e| ValidationError(format!("failed to serialize spec: {e}")))?;
    if encoded.len() > MAX_SPEC_JSON_BYTES {
        return Err(ValidationError(format!(
            "serialized widget spec ({} bytes) exceeds {MAX_SPEC_JSON_BYTES} byte cap",
            encoded.len()
        )));
    }
    Ok(())
}

/// Validate that `families` is non-empty and contains no duplicates.
pub fn validate_families(families: &[WidgetFamily]) -> Result<(), ValidationError> {
    if families.is_empty() {
        return Err(ValidationError(
            "families must contain at least one WidgetFamily (e.g. [\"small\", \"medium\"])".into(),
        ));
    }
    let mut seen = HashSet::with_capacity(families.len());
    for f in families {
        if !seen.insert(*f) {
            return Err(ValidationError(format!(
                "duplicate family `{}` in families",
                f.as_str()
            )));
        }
    }
    Ok(())
}

fn validate_data_source(data: &WidgetDataSource) -> Result<(), ValidationError> {
    match data {
        WidgetDataSource::Deck { deck, key } => {
            if deck.trim().is_empty() {
                return Err(ValidationError("data.deck must not be empty".into()));
            }
            if let Some(k) = key
                && k.len() > 256
            {
                return Err(ValidationError("data.key must be <= 256 characters".into()));
            }
            Ok(())
        }
        WidgetDataSource::Static { value } => {
            let bytes = serde_json::to_vec(value)
                .map_err(|e| ValidationError(format!("invalid static data: {e}")))?;
            if bytes.len() > 32 * 1024 {
                return Err(ValidationError(
                    "data.static exceeds 32 KiB limit; bind to a Deck for larger/live data".into(),
                ));
            }
            Ok(())
        }
    }
}

fn validate_node_json(
    raw: &Value,
    depth: usize,
    count: &mut usize,
    path: &str,
) -> Result<(), ValidationError> {
    if depth > MAX_TREE_DEPTH {
        return Err(ValidationError(format!(
            "{path}: layout exceeds maximum nesting depth of {MAX_TREE_DEPTH}"
        )));
    }
    *count += 1;
    if *count > MAX_NODE_COUNT {
        return Err(ValidationError(format!(
            "{path}: layout exceeds maximum node count of {MAX_NODE_COUNT}"
        )));
    }
    let Some(obj) = raw.as_object() else {
        return Err(ValidationError(format!(
            "{path}: node must be a JSON object with a \"type\" field"
        )));
    };
    let Some(ty) = obj.get("type").and_then(Value::as_str) else {
        return Err(ValidationError(format!(
            "{path}: missing string \"type\" field; allowed types: {}",
            ALLOWED_NODE_TYPES.join(", ")
        )));
    };
    if !ALLOWED_NODE_TYPES.contains(&ty) {
        return Err(ValidationError(format!(
            "{path}: unknown node type `{ty}`; allowed closed Node set: {}",
            ALLOWED_NODE_TYPES.join(", ")
        )));
    }

    let allowed_fields: &[&str] = match ty {
        "Stack" => &["type", "dir", "gap", "align", "children"],
        "Text" => &["type", "text", "style", "tone", "lines"],
        "Metric" => &["type", "label", "value", "delta", "trend"],
        "Gauge" => &["type", "value", "min", "max", "label"],
        "Sparkline" => &["type", "values"],
        "List" => &["type", "items", "max"],
        "Symbol" => &["type", "name", "tone"],
        "Spacer" | "Divider" => &["type"],
        "Button" => &["type", "label", "symbol", "intent"],
        "Date" => &["type", "date", "style"],
        _ => unreachable!(),
    };

    for key in obj.keys() {
        if !allowed_fields.contains(&key.as_str()) {
            return Err(ValidationError(format!(
                "{path}: unexpected field `{key}` on `{ty}` node (allowed: {})",
                allowed_fields.join(", ")
            )));
        }
    }

    if ty == "Stack"
        && let Some(children) = obj.get("children")
    {
        let Some(arr) = children.as_array() else {
            return Err(ValidationError(format!(
                "{path}.children: must be an array of nodes"
            )));
        };
        for (i, child) in arr.iter().enumerate() {
            validate_node_json(child, depth + 1, count, &format!("{path}.children[{i}]"))?;
        }
    }

    Ok(())
}

fn validate_node(
    node: &Node,
    depth: usize,
    count: &mut usize,
    path: &str,
) -> Result<(), ValidationError> {
    if depth > MAX_TREE_DEPTH {
        return Err(ValidationError(format!(
            "{path}: layout exceeds maximum nesting depth of {MAX_TREE_DEPTH}"
        )));
    }
    *count += 1;
    if *count > MAX_NODE_COUNT {
        return Err(ValidationError(format!(
            "{path}: layout exceeds maximum node count of {MAX_NODE_COUNT}"
        )));
    }

    match node {
        Node::Stack { gap, children, .. } => {
            if let Some(g) = gap
                && (!g.is_finite() || *g < 0.0 || *g > 64.0)
            {
                return Err(ValidationError(format!(
                    "{path}.gap: must be finite and within 0..=64"
                )));
            }
            for (i, child) in children.iter().enumerate() {
                validate_node(child, depth + 1, count, &format!("{path}.children[{i}]"))?;
            }
        }
        Node::Text { text, lines, .. } => {
            check_str_len(text, &format!("{path}.text"))?;
            if let Some(l) = lines
                && !(1..=10).contains(l)
            {
                return Err(ValidationError(format!(
                    "{path}.lines: must be within 1..=10"
                )));
            }
        }
        Node::Metric {
            label,
            value,
            delta,
            ..
        } => {
            check_str_len(label, &format!("{path}.label"))?;
            check_str_len(value, &format!("{path}.value"))?;
            if let Some(d) = delta {
                check_str_len(d, &format!("{path}.delta"))?;
            }
        }
        Node::Gauge {
            value,
            min,
            max,
            label,
        } => {
            match value {
                NumberOrBind::Number(v) if !v.is_finite() => {
                    return Err(ValidationError(format!(
                        "{path}.value: must be a finite number"
                    )));
                }
                NumberOrBind::Bind(b) => validate_bind_expr(b, &format!("{path}.value"))?,
                NumberOrBind::Number(_) => {}
            }
            if let Some(lo) = min
                && !lo.is_finite()
            {
                return Err(ValidationError(format!("{path}.min: must be finite")));
            }
            if let Some(hi) = max
                && !hi.is_finite()
            {
                return Err(ValidationError(format!("{path}.max: must be finite")));
            }
            if let (Some(lo), Some(hi)) = (min, max)
                && hi <= lo
            {
                return Err(ValidationError(format!(
                    "{path}: gauge max ({hi}) must be greater than min ({lo})"
                )));
            }
            if let Some(l) = label {
                check_str_len(l, &format!("{path}.label"))?;
            }
        }
        Node::Sparkline { values } => match values {
            ValuesOrBind::Values(vals) => {
                if vals.len() > MAX_SPARKLINE_POINTS {
                    return Err(ValidationError(format!(
                        "{path}.values: exceeds {MAX_SPARKLINE_POINTS} points"
                    )));
                }
                if vals.iter().any(|v| !v.is_finite()) {
                    return Err(ValidationError(format!(
                        "{path}.values: all sparkline values must be finite numbers"
                    )));
                }
            }
            ValuesOrBind::Bind(b) => validate_bind_expr(b, &format!("{path}.values"))?,
        },
        Node::List { items, max } => {
            if let Some(m) = max
                && !(1..=MAX_LIST_ITEMS as u32).contains(m)
            {
                return Err(ValidationError(format!(
                    "{path}.max: must be within 1..={MAX_LIST_ITEMS}"
                )));
            }
            match items {
                ItemsOrBind::Items(rows) => {
                    if rows.len() > MAX_LIST_ITEMS {
                        return Err(ValidationError(format!(
                            "{path}.items: exceeds {MAX_LIST_ITEMS} items"
                        )));
                    }
                    for (i, item) in rows.iter().enumerate() {
                        check_str_len(&item.title, &format!("{path}.items[{i}].title"))?;
                        if let Some(ref d) = item.detail {
                            check_str_len(d, &format!("{path}.items[{i}].detail"))?;
                        }
                    }
                }
                ItemsOrBind::Bind(b) => validate_bind_expr(b, &format!("{path}.items"))?,
            }
        }
        Node::Symbol { name, .. } => {
            validate_symbol_name(name, &format!("{path}.name"))?;
        }
        Node::Spacer {} | Node::Divider {} => {}
        Node::Button {
            label,
            symbol,
            intent,
        } => {
            if label.trim().is_empty() {
                return Err(ValidationError(format!(
                    "{path}.label: button label must not be empty"
                )));
            }
            check_str_len(label, &format!("{path}.label"))?;
            if let Some(sym) = symbol {
                validate_symbol_name(sym, &format!("{path}.symbol"))?;
            }
            match intent {
                ButtonIntent::OpenUrl { url } => {
                    validate_url_or_template(url, &format!("{path}.intent.url"))?;
                }
                ButtonIntent::DeckAction { deck, action, .. } => {
                    if deck.trim().is_empty() {
                        return Err(ValidationError(format!(
                            "{path}.intent.deck: must not be empty"
                        )));
                    }
                    if action.trim().is_empty() {
                        return Err(ValidationError(format!(
                            "{path}.intent.action: must not be empty"
                        )));
                    }
                }
            }
        }
        Node::Date { date, .. } => {
            let trimmed = date.trim();
            if trimmed.is_empty() {
                return Err(ValidationError(format!(
                    "{path}.date: must be an RFC3339 timestamp or {{{{path}}}} binding"
                )));
            }
            if !contains_template(trimmed) && chrono::DateTime::parse_from_rfc3339(trimmed).is_err()
            {
                return Err(ValidationError(format!(
                    "{path}.date: `{trimmed}` is not valid RFC3339 (e.g. `2026-12-17T15:00:00Z`) and contains no {{{{path}}}} binding"
                )));
            }
        }
    }
    Ok(())
}

fn check_str_len(s: &str, path: &str) -> Result<(), ValidationError> {
    if s.chars().count() > MAX_STRING_LEN {
        return Err(ValidationError(format!(
            "{path}: exceeds {MAX_STRING_LEN} characters"
        )));
    }
    Ok(())
}

fn contains_template(s: &str) -> bool {
    s.contains("{{") && s.contains("}}")
}

fn validate_bind_expr(expr: &str, path: &str) -> Result<(), ValidationError> {
    let trimmed = expr.trim();
    if !(trimmed.starts_with("{{") && trimmed.ends_with("}}")) {
        return Err(ValidationError(format!(
            "{path}: string binding must be a `{{{{path}}}}` expression"
        )));
    }
    let inner = trimmed[2..trimmed.len() - 2].trim();
    if inner.is_empty() {
        return Err(ValidationError(format!(
            "{path}: binding path inside `{{{{...}}}}` must not be empty"
        )));
    }
    Ok(())
}

fn validate_symbol_name(name: &str, path: &str) -> Result<(), ValidationError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 80 {
        return Err(ValidationError(format!(
            "{path}: SF Symbol name must be 1..=80 characters"
        )));
    }
    if contains_template(trimmed) {
        return Ok(());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ValidationError(format!(
            "{path}: invalid SF Symbol name `{trimmed}` (allowed: ASCII letters, digits, `.`, `_`, `-`)"
        )));
    }
    Ok(())
}

/// Allow `theuth://`, `https://`, `http://`, or a `{{path}}` template (validated again after resolution).
pub fn validate_url_or_template(raw: &str, path: &str) -> Result<(), ValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ValidationError(format!("{path}: URL must not be empty")));
    }
    // Reject obviously dangerous schemes even when combined with templates.
    let lower = trimmed.to_ascii_lowercase();
    for forbidden in ["javascript:", "data:", "vbscript:", "file:"] {
        if lower.starts_with(forbidden) {
            return Err(ValidationError(format!(
                "{path}: forbidden URL scheme `{forbidden}`"
            )));
        }
    }
    if contains_template(trimmed) {
        return Ok(());
    }
    validate_resolved_url(trimmed, path)
}

/// Validate a concrete URL after template resolution.
pub fn validate_resolved_url(raw: &str, path: &str) -> Result<(), ValidationError> {
    let parsed = url::Url::parse(raw)
        .map_err(|e| ValidationError(format!("{path}: invalid URL `{raw}`: {e}")))?;
    match parsed.scheme() {
        "theuth" | "https" | "http" => Ok(()),
        other => Err(ValidationError(format!(
            "{path}: unsupported URL scheme `{other}` (allowed: theuth, https, http)"
        ))),
    }
}
