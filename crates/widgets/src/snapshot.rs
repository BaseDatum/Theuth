//! Deck-bound snapshot builder, `{{path}}` binding resolver, and snapshot-rebuild throttle.
//!
//! Resolves `WidgetSpec.data` against the bound Deck's latest frame (or static payload),
//! interpolates every `{{path}}` / `{{path|default}}` template inside `Node`, computes a
//! deterministic content hash, and throttles snapshot rebuilds using `refresh.min_interval_secs`
//! and content-hash deduplication. Apple WidgetKit push budgeting (60s coalesce, 6/hr, 48/day)
//! is enforced downstream by `link::widgets::WidgetPushBudget` and the relay.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::model::{
    ButtonIntent, ItemsOrBind, ListItem, MIN_ALLOWED_INTERVAL_SECS, Node, NumberOrBind, Tone,
    ValuesOrBind, WidgetDataSource, WidgetSnapshot, WidgetSpec,
};
use crate::validate::validate_resolved_url;

/// Milliseconds in one UTC day (`24 * 60 * 60 * 1000`).
pub const DAY_MS: u64 = 86_400_000;

/// Minimum staleness window in seconds (30 minutes).
const MIN_STALE_WINDOW_SECS: u64 = 1_800;

/// Resolve a dot path (`a.b.0.c`) against a JSON value.
/// Empty path or `.` returns `Some(root)`.
#[must_use]
pub fn resolve_dot_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "." {
        return Some(root);
    }
    decks::binding::resolve_path(root, trimmed)
}

/// Slice the snapshot's `data` object from `source` and the bound Deck's latest frame.
#[must_use]
pub fn resolve_data(source: Option<&WidgetDataSource>, deck_frame: Option<&Value>) -> Value {
    match source {
        None => json!({}),
        Some(WidgetDataSource::Static { value }) => value.clone(),
        Some(WidgetDataSource::Deck { key, .. }) => {
            let Some(frame) = deck_frame else {
                return json!({});
            };
            match key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(path) => resolve_dot_path(frame, path)
                    .cloned()
                    .unwrap_or_else(|| json!({})),
                None => frame.clone(),
            }
        }
    }
}

/// Format a resolved JSON value for inline string interpolation.
fn value_to_display(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(val).ok(),
    }
}

/// Interpolate every `{{path}}` or `{{path|default}}` placeholder in `template` against `data`.
#[must_use]
pub fn interpolate_template(template: &str, data: &Value) -> String {
    if !template.contains("{{") {
        return template.to_owned();
    }
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            // Unclosed `{{` — preserve verbatim without panicking.
            out.push_str(&rest[start..]);
            return out;
        };
        let expr = &after_open[..end];
        let (path_part, default_part) = match expr.split_once('|') {
            Some((p, d)) => (p.trim(), Some(d)),
            None => (expr.trim(), None),
        };
        let resolved = resolve_dot_path(data, path_part).and_then(value_to_display);
        if let Some(val) = resolved {
            out.push_str(&val);
        } else if let Some(fallback) = default_part {
            out.push_str(fallback);
        }
        rest = &after_open[end + 2..];
    }
    out.push_str(rest);
    out
}

/// Extract the binding path inside a full `"{{path}}"` expression.
fn extract_single_bind_path(expr: &str) -> Option<&str> {
    let trimmed = expr.trim();
    if trimmed.starts_with("{{") && trimmed.ends_with("}}") {
        let inner = &trimmed[2..trimmed.len() - 2];
        let path = inner.split('|').next().unwrap_or("").trim();
        if !path.is_empty() {
            return Some(path);
        }
    }
    None
}

fn value_as_f64(val: &Value) -> Option<f64> {
    match val {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
        _ => None,
    }
}

fn parse_tone(s: &str) -> Option<Tone> {
    match s.trim().to_ascii_lowercase().as_str() {
        "default" => Some(Tone::Default),
        "muted" => Some(Tone::Muted),
        "accent" => Some(Tone::Accent),
        "success" | "ok" | "good" => Some(Tone::Success),
        "warning" | "warn" => Some(Tone::Warning),
        "danger" | "error" | "bad" => Some(Tone::Danger),
        _ => None,
    }
}

fn resolve_json_templates(val: &Value, data: &Value) -> Value {
    match val {
        Value::String(s) => Value::String(interpolate_template(s, data)),
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| resolve_json_templates(v, data))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), resolve_json_templates(v, data));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Recursively resolve every `{{path}}` binding in `node` against `data`.
///
/// The returned `Node` has concrete numbers in `Gauge.value`, concrete `Vec<f64>` in
/// `Sparkline.values`, concrete `Vec<ListItem>` in `List.items`, and all string fields
/// interpolated.
#[must_use]
pub fn resolve_node(node: &Node, data: &Value) -> Node {
    match node {
        Node::Stack {
            dir,
            gap,
            align,
            children,
        } => Node::Stack {
            dir: *dir,
            gap: *gap,
            align: *align,
            children: children.iter().map(|c| resolve_node(c, data)).collect(),
        },
        Node::Text {
            text,
            style,
            tone,
            lines,
        } => Node::Text {
            text: interpolate_template(text, data),
            style: *style,
            tone: *tone,
            lines: *lines,
        },
        Node::Metric {
            label,
            value,
            delta,
            trend,
        } => Node::Metric {
            label: interpolate_template(label, data),
            value: interpolate_template(value, data),
            delta: delta.as_deref().map(|d| interpolate_template(d, data)),
            trend: *trend,
        },
        Node::Gauge {
            value,
            min,
            max,
            label,
        } => {
            let resolved_val = match value {
                NumberOrBind::Number(n) => *n,
                NumberOrBind::Bind(expr) => extract_single_bind_path(expr)
                    .and_then(|p| resolve_dot_path(data, p))
                    .and_then(value_as_f64)
                    .or_else(|| interpolate_template(expr, data).trim().parse::<f64>().ok())
                    .filter(|v| v.is_finite())
                    .unwrap_or(min.unwrap_or(0.0)),
            };
            Node::Gauge {
                value: NumberOrBind::Number(resolved_val),
                min: *min,
                max: *max,
                label: label.as_deref().map(|l| interpolate_template(l, data)),
            }
        }
        Node::Sparkline { values } => {
            let resolved_vals = match values {
                ValuesOrBind::Values(v) => v.clone(),
                ValuesOrBind::Bind(expr) => extract_single_bind_path(expr)
                    .and_then(|p| resolve_dot_path(data, p))
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(value_as_f64).collect::<Vec<_>>())
                    .unwrap_or_default(),
            };
            Node::Sparkline {
                values: ValuesOrBind::Values(resolved_vals),
            }
        }
        Node::List { items, max } => {
            let mut resolved_items = match items {
                ItemsOrBind::Items(rows) => rows
                    .iter()
                    .map(|item| ListItem {
                        title: interpolate_template(&item.title, data),
                        detail: item
                            .detail
                            .as_deref()
                            .map(|d| interpolate_template(d, data)),
                        tone: item.tone,
                    })
                    .collect::<Vec<_>>(),
                ItemsOrBind::Bind(expr) => extract_single_bind_path(expr)
                    .and_then(|p| resolve_dot_path(data, p))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|entry| match entry {
                                Value::String(s) => Some(ListItem {
                                    title: s.clone(),
                                    detail: None,
                                    tone: None,
                                }),
                                Value::Object(obj) => {
                                    let title = obj
                                        .get("title")
                                        .or_else(|| obj.get("name"))
                                        .or_else(|| obj.get("label"))
                                        .and_then(value_to_display)?;
                                    let detail = obj
                                        .get("detail")
                                        .or_else(|| obj.get("subtitle"))
                                        .or_else(|| obj.get("value"))
                                        .and_then(value_to_display);
                                    let tone = obj
                                        .get("tone")
                                        .and_then(Value::as_str)
                                        .and_then(parse_tone);
                                    Some(ListItem {
                                        title,
                                        detail,
                                        tone,
                                    })
                                }
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
            };
            if let Some(cap) = max {
                resolved_items.truncate(*cap as usize);
            }
            Node::List {
                items: ItemsOrBind::Items(resolved_items),
                max: *max,
            }
        }
        Node::Symbol { name, tone } => Node::Symbol {
            name: interpolate_template(name, data),
            tone: *tone,
        },
        Node::Spacer {} => Node::Spacer {},
        Node::Divider {} => Node::Divider {},
        Node::Button {
            label,
            symbol,
            intent,
        } => {
            let resolved_intent = match intent {
                ButtonIntent::OpenUrl { url } => {
                    let resolved = interpolate_template(url, data);
                    let safe_url = if validate_resolved_url(&resolved, "button.intent.url").is_ok()
                    {
                        resolved
                    } else {
                        String::new()
                    };
                    ButtonIntent::OpenUrl { url: safe_url }
                }
                ButtonIntent::DeckAction { deck, action, args } => ButtonIntent::DeckAction {
                    deck: interpolate_template(deck, data),
                    action: interpolate_template(action, data),
                    args: args.as_ref().map(|a| resolve_json_templates(a, data)),
                },
            };
            Node::Button {
                label: interpolate_template(label, data),
                symbol: symbol.as_deref().map(|s| interpolate_template(s, data)),
                intent: resolved_intent,
            }
        }
        Node::Date { date, style } => Node::Date {
            date: interpolate_template(date, data),
            style: *style,
        },
    }
}

/// Build a [`WidgetSnapshot`] from a [`WidgetSpec`] and an optional latest Deck frame.
#[must_use]
pub fn build_snapshot(
    spec: &WidgetSpec,
    deck_frame: Option<&Value>,
    now_ms: u64,
) -> WidgetSnapshot {
    let data = resolve_data(spec.data.as_ref(), deck_frame);
    let layout = resolve_node(&spec.layout, &data);
    let interval = spec
        .refresh
        .min_interval_secs
        .max(MIN_ALLOWED_INTERVAL_SECS);
    let stale_window_secs = interval.saturating_mul(2).max(MIN_STALE_WINDOW_SECS);
    let stale_after_ms = now_ms.saturating_add(stale_window_secs.saturating_mul(1000));
    WidgetSnapshot {
        widget_id: spec.id.clone(),
        rev: spec.rev,
        generated_ms: now_ms,
        layout,
        data,
        stale_after_ms,
    }
}

/// Deterministic SHA-256 hex digest of a snapshot's visual/data content (`rev`, `layout`, `data`),
/// ignoring `generated_ms` and `stale_after_ms`, used to skip redundant pushes.
#[must_use]
pub fn snapshot_content_hash(snapshot: &WidgetSnapshot) -> String {
    let payload = json!({
        "rev": snapshot.rev,
        "layout": &snapshot.layout,
        "data": &snapshot.data,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    hex::encode(digest)
}

/// UTC day bucket key for daily push budgeting (`now_ms / 86_400_000`).
#[must_use]
pub const fn utc_day_key(now_ms: u64) -> u64 {
    now_ms / DAY_MS
}

/// Persisted per-widget push rate-limiting state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushRateState {
    pub last_push_ms: Option<u64>,
    pub push_day_key: u64,
    pub pushes_today: u32,
    pub last_content_hash: Option<String>,
}

impl PushRateState {
    /// Count of pushes recorded in the current UTC day of `now_ms`.
    #[must_use]
    pub fn pushes_for_day(&self, now_ms: u64) -> u32 {
        if self.push_day_key == utc_day_key(now_ms) {
            self.pushes_today
        } else {
            0
        }
    }

    /// Record a relay upload / WidgetKit push at `now_ms` with `content_hash`.
    /// `pushed_count` is the number of WidgetKit APNs pushes dispatched immediately.
    pub fn record_upload(&mut self, now_ms: u64, content_hash: String, pushed_count: u32) {
        let day = utc_day_key(now_ms);
        if self.push_day_key != day {
            self.push_day_key = day;
            self.pushes_today = 0;
        }
        if pushed_count > 0 {
            self.pushes_today = self.pushes_today.saturating_add(pushed_count);
        }
        self.last_push_ms = Some(now_ms);
        self.last_content_hash = Some(content_hash);
    }

    /// Record a single push at `now_ms` with `content_hash`.
    pub fn record_push(&mut self, now_ms: u64, content_hash: String) {
        self.record_upload(now_ms, content_hash, 1);
    }
}

/// Outcome of checking whether a widget snapshot should be rebuilt and pushed now.
///
/// Apple WidgetKit push budgeting (60s coalesce, 6/hr, 48/day) is enforced by
/// `link::widgets::WidgetPushBudget` and the relay; this gate is strictly a
/// snapshot-rebuild throttle (`min_interval_secs` and content-hash deduplication).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushGateDecision {
    /// Allowed to rebuild and push the snapshot to the relay mailbox.
    Allow,
    /// Content hash matches the last rebuilt/pushed snapshot (no visual/data change).
    Unchanged,
    /// Throttled because `refresh.min_interval_secs` has not elapsed yet.
    MinInterval { retry_after_ms: u64 },
}

/// Evaluate whether a snapshot rebuild and relay upload is permitted at `now_ms`.
///
/// - `last_rebuild_ms`: timestamp of the previous allowed rebuild (fallback when `state.last_push_ms`
///   is `None`, e.g. when `link` is unavailable).
/// - `force`: bypasses `min_interval_secs` and content-hash deduplication (used on create,
///   update, and interactive `widget_action` triggers).
#[must_use]
pub fn evaluate_push_gate(
    state: &PushRateState,
    last_rebuild_ms: Option<u64>,
    min_interval_secs: u64,
    content_hash: &str,
    now_ms: u64,
    force: bool,
) -> PushGateDecision {
    if !force {
        if state.last_content_hash.as_deref() == Some(content_hash) {
            return PushGateDecision::Unchanged;
        }
        if let Some(last_ms) = state.last_push_ms.or(last_rebuild_ms) {
            let min_ms = min_interval_secs
                .max(MIN_ALLOWED_INTERVAL_SECS)
                .saturating_mul(1000);
            let elapsed = now_ms.saturating_sub(last_ms);
            if elapsed < min_ms {
                return PushGateDecision::MinInterval {
                    retry_after_ms: min_ms - elapsed,
                };
            }
        }
    }

    PushGateDecision::Allow
}
