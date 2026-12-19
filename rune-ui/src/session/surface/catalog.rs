//! Full 64-entry `json-render` catalog metadata and schema validation.
//! Lane: `session-surface-core`. React source: `crates/desktop/ui/src/components/chat/surface/catalog.ts`.

#![allow(dead_code, unused_variables)]

use serde_json::Value;

pub const CATALOG_TYPES: &[&str] = &[
    "Card", "Stack", "Grid", "Separator", "Heading", "Text", "Badge", "Alert", "Table",
    "KeyValueList", "Metric", "MetricGrid", "Progress", "Bars", "Timeline", "Checklist",
    "Tabs", "Accordion", "Steps", "Callout", "Code", "Diff", "Excerpt", "Tree", "Glossary",
    "Quote", "Image", "LinkList", "Tags", "Gauge", "Sparkline", "Person", "FileList",
    "Calendar", "Model3D", "Scene3D", "ActionButton", "StreamControls", "ResultBanner",
    "Graph", "Sequence", "BarChart", "LineChart", "ScatterChart", "RadarChart", "Waterfall",
    "Funnel", "Gantt", "Quadrant", "Treemap", "Sankey", "Venn", "Loop", "Layers", "Journey",
    "Fishbone", "StateMachine", "Entities", "Swimlane", "GraphDelta", "Heatmap", "Kanban",
    "TimelineAxis", "TreeDiagram",
];

pub fn is_diagram_kind(kind: &str) -> bool {
    matches!(
        kind,
        "Graph"
            | "Sequence"
            | "BarChart"
            | "LineChart"
            | "ScatterChart"
            | "RadarChart"
            | "Waterfall"
            | "Funnel"
            | "Gantt"
            | "Quadrant"
            | "Treemap"
            | "Sankey"
            | "Venn"
            | "Loop"
            | "Layers"
            | "Journey"
            | "Fishbone"
            | "StateMachine"
            | "Entities"
            | "Swimlane"
            | "GraphDelta"
            | "Heatmap"
            | "Kanban"
            | "TimelineAxis"
            | "TreeDiagram"
    )
}

/// Returns `true` if `kind` is a component in the closed `json-render` catalog.
pub fn is_known_kind(kind: &str) -> bool {
    CATALOG_TYPES.contains(&kind)
}

/// Returns `true` if `kind` accepts `children` references in a `SurfaceSpec`.
pub fn is_container_kind(kind: &str) -> bool {
    matches!(kind, "Card" | "Stack" | "Grid" | "Tabs" | "Accordion")
}

/// Returns `true` when `url` uses `http://` or `https://`.
pub fn is_http_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

/// Returns `true` when `src` is safe for an `Image` component (`https://`, `http://`, or `data:image/`).
pub fn is_safe_image_src(src: &str) -> bool {
    let trimmed = src.trim();
    if is_http_url(trimmed) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("data:image/png;")
        || lower.starts_with("data:image/jpeg;")
        || lower.starts_with("data:image/jpg;")
        || lower.starts_with("data:image/webp;")
        || lower.starts_with("data:image/gif;")
        || lower.starts_with("data:image/svg+xml;")
}

fn require_obj<'a>(kind: &str, props: &'a Value) -> Result<&'a serde_json::Map<String, Value>, String> {
    if props.is_null() {
        static EMPTY: std::sync::OnceLock<serde_json::Map<String, Value>> =
            std::sync::OnceLock::new();
        return Ok(EMPTY.get_or_init(serde_json::Map::new));
    }
    props
        .as_object()
        .ok_or_else(|| format!("{kind}: props must be an object"))
}

fn require_str<'a>(
    kind: &str,
    obj: &'a serde_json::Map<String, Value>,
    field: &str,
) -> Result<&'a str, String> {
    obj.get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{kind}: missing string prop `{field}`"))
}

fn require_non_empty_str<'a>(
    kind: &str,
    obj: &'a serde_json::Map<String, Value>,
    field: &str,
) -> Result<&'a str, String> {
    let s = require_str(kind, obj, field)?;
    if s.trim().is_empty() {
        return Err(format!("{kind}: prop `{field}` must not be empty"));
    }
    Ok(s)
}

fn require_array<'a>(
    kind: &str,
    obj: &'a serde_json::Map<String, Value>,
    field: &str,
) -> Result<&'a Vec<Value>, String> {
    obj.get(field)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{kind}: missing array prop `{field}`"))
}

fn require_number(
    kind: &str,
    obj: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<f64, String> {
    obj.get(field)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .ok_or_else(|| format!("{kind}: missing finite numeric prop `{field}`"))
}

/// Validate a single `SurfaceElement` against the closed 64-component catalog schema.
///
/// Mirrors the Zod validation in `catalog.ts` + structural checks in `parse.ts`.
pub fn validate_element(kind: &str, props: &Value, children: &[String]) -> Result<(), String> {
    if !is_known_kind(kind) {
        return Err(format!("unknown component `{kind}`"));
    }
    if !is_container_kind(kind) && !children.is_empty() {
        return Err(format!("{kind}: leaf component cannot have children"));
    }
    let obj = require_obj(kind, props)?;

    match kind {
        "Card" => {
            if let Some(v) = obj.get("tone").and_then(Value::as_str) {
                if !matches!(v, "default" | "muted" | "accent") {
                    return Err(format!("Card: invalid tone `{v}`"));
                }
            }
            if let Some(v) = obj.get("padding").and_then(Value::as_str) {
                if !matches!(v, "none" | "sm" | "md") {
                    return Err(format!("Card: invalid padding `{v}`"));
                }
            }
        }
        "Stack" => {
            if let Some(v) = obj.get("direction").and_then(Value::as_str) {
                if !matches!(v, "vertical" | "horizontal") {
                    return Err(format!("Stack: invalid direction `{v}`"));
                }
            }
            if let Some(v) = obj.get("gap").and_then(Value::as_str) {
                if !matches!(v, "none" | "xs" | "sm" | "md" | "lg") {
                    return Err(format!("Stack: invalid gap `{v}`"));
                }
            }
            if let Some(v) = obj.get("align").and_then(Value::as_str) {
                if !matches!(v, "start" | "center" | "end" | "stretch") {
                    return Err(format!("Stack: invalid align `{v}`"));
                }
            }
            if let Some(v) = obj.get("justify").and_then(Value::as_str) {
                if !matches!(v, "start" | "center" | "end" | "between") {
                    return Err(format!("Stack: invalid justify `{v}`"));
                }
            }
        }
        "Grid" => {
            if let Some(n) = obj.get("columns").and_then(Value::as_i64) {
                if !(1..=6).contains(&n) {
                    return Err(format!("Grid: columns {n} out of range 1..=6"));
                }
            }
            if let Some(v) = obj.get("gap").and_then(Value::as_str) {
                if !matches!(v, "xs" | "sm" | "md" | "lg") {
                    return Err(format!("Grid: invalid gap `{v}`"));
                }
            }
        }
        "Separator" => {}
        "Heading" => {
            require_str(kind, obj, "text")?;
            if let Some(n) = obj.get("level").and_then(Value::as_i64) {
                if !(1..=4).contains(&n) {
                    return Err(format!("Heading: level {n} out of range 1..=4"));
                }
            }
        }
        "Text" => {
            require_str(kind, obj, "content")?;
        }
        "Badge" => {
            require_str(kind, obj, "label")?;
        }
        "Alert" => {
            require_str(kind, obj, "title")?;
        }
        "Table" => {
            let cols = require_array(kind, obj, "columns")?;
            let rows = require_array(kind, obj, "rows")?;
            if cols.is_empty() {
                return Err("Table: columns must not be empty".to_owned());
            }
            if rows.len() > 200 {
                return Err("Table: exceeds 200 row limit".to_owned());
            }
        }
        "KeyValueList" => {
            let items = require_array(kind, obj, "items")?;
            if items.is_empty() {
                return Err("KeyValueList: items must not be empty".to_owned());
            }
        }
        "Metric" => {
            require_str(kind, obj, "label")?;
            if obj.get("value").is_none() {
                return Err("Metric: missing `value`".to_owned());
            }
        }
        "MetricGrid" => {
            let items = require_array(kind, obj, "items")?;
            if items.is_empty() {
                return Err("MetricGrid: items must not be empty".to_owned());
            }
            if let Some(n) = obj.get("columns").and_then(Value::as_i64) {
                if !(2..=4).contains(&n) {
                    return Err(format!("MetricGrid: columns {n} out of range 2..=4"));
                }
            }
        }
        "Progress" => {
            let val = require_number(kind, obj, "value")?;
            if !(0.0..=100.0).contains(&val) {
                return Err(format!("Progress: value {val} out of range 0..=100"));
            }
        }
        "Bars" => {
            let items = require_array(kind, obj, "items")?;
            if items.is_empty() {
                return Err("Bars: items must not be empty".to_owned());
            }
        }
        "Timeline" => {
            let events = require_array(kind, obj, "events")?;
            if events.is_empty() {
                return Err("Timeline: events must not be empty".to_owned());
            }
        }
        "Checklist" => {
            let items = require_array(kind, obj, "items")?;
            if items.is_empty() {
                return Err("Checklist: items must not be empty".to_owned());
            }
        }
        "Tabs" => {
            let labels = require_array(kind, obj, "labels")?;
            if labels.is_empty() {
                return Err("Tabs: labels must not be empty".to_owned());
            }
        }
        "Accordion" => {
            let titles = require_array(kind, obj, "titles")?;
            if titles.is_empty() {
                return Err("Accordion: titles must not be empty".to_owned());
            }
        }
        "Steps" => {
            let steps = require_array(kind, obj, "steps")?;
            if steps.is_empty() {
                return Err("Steps: steps must not be empty".to_owned());
            }
        }
        "Callout" => {
            require_str(kind, obj, "body")?;
        }
        "Code" => {
            require_str(kind, obj, "code")?;
        }
        "Diff" => {
            require_str(kind, obj, "before")?;
            require_str(kind, obj, "after")?;
        }
        "Excerpt" => {
            require_str(kind, obj, "code")?;
            let path = require_non_empty_str(kind, obj, "path")?;
            if path.contains("..") {
                return Err("Excerpt: path cannot contain `..`".to_owned());
            }
            if let Some(n) = obj.get("startLine").and_then(Value::as_i64) {
                if n < 1 {
                    return Err("Excerpt: startLine must be >= 1".to_owned());
                }
            }
        }
        "Tree" => {
            let nodes = require_array(kind, obj, "nodes")?;
            if nodes.is_empty() {
                return Err("Tree: nodes must not be empty".to_owned());
            }
        }
        "Glossary" => {
            let items = require_array(kind, obj, "items")?;
            if items.is_empty() {
                return Err("Glossary: items must not be empty".to_owned());
            }
        }
        "Quote" => {
            require_str(kind, obj, "text")?;
        }
        "Image" => {
            let src = require_non_empty_str(kind, obj, "src")?;
            if !is_safe_image_src(src) {
                return Err("Image: src must be https://, http://, or data:image/".to_owned());
            }
            require_str(kind, obj, "alt")?;
        }
        "LinkList" => {
            let items = require_array(kind, obj, "items")?;
            if items.is_empty() {
                return Err("LinkList: items must not be empty".to_owned());
            }
            for item in items {
                let Some(href) = item.get("href").and_then(Value::as_str) else {
                    return Err("LinkList: item missing `href`".to_owned());
                };
                if !is_http_url(href) {
                    return Err(format!("LinkList: disallowed href `{href}`"));
                }
            }
        }
        "Tags" => {
            let items = require_array(kind, obj, "items")?;
            if items.is_empty() {
                return Err("Tags: items must not be empty".to_owned());
            }
        }
        "Gauge" => {
            require_number(kind, obj, "value")?;
        }
        "Sparkline" => {
            let values = require_array(kind, obj, "values")?;
            if values.len() < 2 {
                return Err("Sparkline: requires at least 2 numeric values".to_owned());
            }
        }
        "Person" => {
            require_str(kind, obj, "name")?;
        }
        "FileList" => {
            let files = require_array(kind, obj, "files")?;
            if files.is_empty() {
                return Err("FileList: files must not be empty".to_owned());
            }
        }
        "Calendar" => {
            let items = require_array(kind, obj, "items")?;
            if items.is_empty() {
                return Err("Calendar: items must not be empty".to_owned());
            }
        }
        "Model3D" => {
            let has_code = obj.get("code").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
            let has_path = obj.get("path").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
            if !has_code && !has_path {
                return Err("Model3D: requires `code` or `path`".to_owned());
            }
            if let Some(h) = obj.get("height").and_then(Value::as_f64) {
                if !(160.0..=1200.0).contains(&h) {
                    return Err("Model3D: height must be in 160..=1200".to_owned());
                }
            }
        }
        "Scene3D" => {
            let has_scene = obj.get("scene").is_some_and(|v| !v.is_null());
            let has_path = obj.get("path").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
            if !has_scene && !has_path {
                return Err("Scene3D: requires `scene` or `path`".to_owned());
            }
            if let Some(h) = obj.get("height").and_then(Value::as_f64) {
                if !(160.0..=1200.0).contains(&h) {
                    return Err("Scene3D: height must be in 160..=1200".to_owned());
                }
            }
        }
        "ActionButton" => {
            require_non_empty_str(kind, obj, "label")?;
            require_non_empty_str(kind, obj, "action")?;
        }
        "StreamControls" | "ResultBanner" => {}
        // Diagram components — validate structural minimums, delegate rendering to surface::diagrams.
        "Graph" | "GraphDelta" => {
            let nodes = require_array(kind, obj, "nodes")?;
            if nodes.is_empty() || nodes.len() > 40 {
                return Err(format!("{kind}: nodes count must be 1..=40"));
            }
        }
        "Sequence" => {
            let actors = require_array(kind, obj, "actors")?;
            let steps = require_array(kind, obj, "steps")?;
            if actors.len() < 2 || actors.len() > 8 {
                return Err("Sequence: actors count must be 2..=8".to_owned());
            }
            if steps.is_empty() || steps.len() > 40 {
                return Err("Sequence: steps count must be 1..=40".to_owned());
            }
        }
        "BarChart" | "LineChart" => {
            require_array(kind, obj, "series")?;
        }
        "ScatterChart" => {
            require_array(kind, obj, "points")?;
        }
        "RadarChart" => {
            require_array(kind, obj, "axes")?;
            require_array(kind, obj, "series")?;
        }
        "Waterfall" | "Funnel" | "Gantt" | "Quadrant" | "Treemap" | "Sankey" | "Venn"
        | "Loop" | "Layers" | "Journey" | "Fishbone" | "StateMachine" | "Entities"
        | "Swimlane" | "Heatmap" | "Kanban" | "TimelineAxis" | "TreeDiagram" => {}
        _ => return Err(format!("unknown component `{kind}`")),
    }

    Ok(())
}
