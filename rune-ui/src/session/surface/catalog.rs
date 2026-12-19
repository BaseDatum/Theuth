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
            if obj.get("text").and_then(Value::as_str).is_none()
                && obj.get("content").and_then(Value::as_str).is_none()
            {
                return Err("Text: missing string prop `text`".to_owned());
            }
        }
        "Badge" => {
            if obj.get("text").and_then(Value::as_str).is_none()
                && obj.get("label").and_then(Value::as_str).is_none()
            {
                return Err("Badge: missing string prop `text`".to_owned());
            }
        }
        "Alert" => {
            if obj.get("message").and_then(Value::as_str).is_none()
                && obj.get("title").and_then(Value::as_str).is_none()
                && obj.get("body").and_then(Value::as_str).is_none()
            {
                return Err("Alert: missing string prop `message`".to_owned());
            }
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
            let max = obj.get("max").and_then(Value::as_f64).unwrap_or(100.0);
            if val < 0.0 || (max > 0.0 && val > max.max(100.0)) {
                return Err(format!("Progress: value {val} out of range"));
            }
        }
        "Bars" => {
            let items = require_array(kind, obj, "items")?;
            if items.is_empty() {
                return Err("Bars: items must not be empty".to_owned());
            }
        }
        "Timeline" => {
            let arr = obj
                .get("items")
                .or_else(|| obj.get("events"))
                .and_then(Value::as_array)
                .ok_or_else(|| "Timeline: missing array prop `items`".to_owned())?;
            if arr.is_empty() {
                return Err("Timeline: items must not be empty".to_owned());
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
            let steps = obj
                .get("items")
                .or_else(|| obj.get("steps"))
                .and_then(Value::as_array)
                .ok_or_else(|| "Steps: missing array prop `items`".to_owned())?;
            if steps.is_empty() {
                return Err("Steps: items must not be empty".to_owned());
            }
        }
        "Callout" => {
            if obj.get("text").and_then(Value::as_str).is_none()
                && obj.get("body").and_then(Value::as_str).is_none()
            {
                return Err("Callout: missing string prop `text`".to_owned());
            }
        }
        "Code" => {
            if obj.get("text").and_then(Value::as_str).is_none()
                && obj.get("code").and_then(Value::as_str).is_none()
            {
                return Err("Code: missing string prop `text`".to_owned());
            }
        }
        "Diff" => {
            require_str(kind, obj, "before")?;
            require_str(kind, obj, "after")?;
        }
        "Excerpt" => {
            if obj.get("text").and_then(Value::as_str).is_none()
                && obj.get("code").and_then(Value::as_str).is_none()
            {
                return Err("Excerpt: missing string prop `text`".to_owned());
            }
            let path = require_non_empty_str(kind, obj, "path")?;
            if path.contains("..") {
                return Err("Excerpt: path cannot contain `..`".to_owned());
            }
            if let Some(n) = obj
                .get("start")
                .or_else(|| obj.get("startLine"))
                .and_then(Value::as_i64)
            {
                if n < 1 {
                    return Err("Excerpt: start must be >= 1".to_owned());
                }
            }
        }
        "Tree" => {
            let nodes = obj
                .get("items")
                .or_else(|| obj.get("nodes"))
                .and_then(Value::as_array)
                .ok_or_else(|| "Tree: missing array prop `items`".to_owned())?;
            if nodes.is_empty() {
                return Err("Tree: items must not be empty".to_owned());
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
                let Some(href) = item
                    .get("url")
                    .or_else(|| item.get("href"))
                    .and_then(Value::as_str)
                else {
                    return Err("LinkList: item missing `url`".to_owned());
                };
                if !is_http_url(href) {
                    return Err(format!("LinkList: disallowed url `{href}`"));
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
            let files = obj
                .get("items")
                .or_else(|| obj.get("files"))
                .and_then(Value::as_array)
                .ok_or_else(|| "FileList: missing array prop `items`".to_owned())?;
            if files.is_empty() {
                return Err("FileList: items must not be empty".to_owned());
            }
        }
        "Calendar" => {
            let items = obj
                .get("days")
                .or_else(|| obj.get("items"))
                .and_then(Value::as_array)
                .ok_or_else(|| "Calendar: missing array prop `days`".to_owned())?;
            if items.is_empty() {
                return Err("Calendar: days must not be empty".to_owned());
            }
        }
        "Model3D" => {
            let has_artifact = obj
                .get("artifact")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 512);
            let has_code = obj
                .get("code")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let has_path = obj
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_artifact && !has_code && !has_path {
                return Err("Model3D: requires `artifact`, `code`, or `path`".to_owned());
            }
            if let Some(view) = obj.get("view").and_then(Value::as_str) {
                if !matches!(
                    view.trim().to_ascii_lowercase().as_str(),
                    "iso" | "front" | "back" | "left" | "right" | "top" | "bottom" | "bot" | "hero"
                ) {
                    return Err(format!("Model3D: invalid view preset `{view}`"));
                }
            }
            if let Some(h) = obj.get("height").and_then(Value::as_f64) {
                if !(160.0..=1200.0).contains(&h) {
                    return Err("Model3D: height must be in 160..=1200".to_owned());
                }
            }
        }
        "Scene3D" => {
            let has_spec = obj.get("spec").is_some_and(|v| v.is_object() || v.is_string());
            let has_scene = obj.get("scene").is_some_and(|v| !v.is_null());
            let has_path = obj
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_spec && !has_scene && !has_path {
                return Err("Scene3D: requires `spec`, `scene`, or `path`".to_owned());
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
        "Graph" => {
            let nodes = require_array(kind, obj, "nodes")?;
            if nodes.is_empty() || nodes.len() > 40 {
                return Err(format!("{kind}: nodes count must be 1..=40"));
            }
        }
        "GraphDelta" => {
            let has_before_after = obj.get("before").is_some_and(Value::is_object)
                && obj.get("after").is_some_and(Value::is_object);
            let has_nodes = obj
                .get("nodes")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if !has_before_after && !has_nodes {
                return Err("GraphDelta: requires `before` and `after` objects".to_owned());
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
