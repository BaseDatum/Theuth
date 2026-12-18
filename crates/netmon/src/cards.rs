//! json-render card builders for tool results (251 C8): `MetricGrid`, `Table`, `Sankey`, an area `LineChart`,
//! `Timeline` and `Alert`, wrapped in one `Card` by [`card`]. Builders clamp their input to the catalog limits
//! (rows, nodes, flows, labels, series) so a card a tool returns always validates.
//!
//! Each component builder returns one `{"type", "props"}` element; [`card`] returns the full spec
//! `{"root", "elements"}` that goes into a tool result's `card` field.

use serde_json::{Value, json};

/// Attribution every card showing a country or ASN carries (DB-IP Lite, CC BY 4.0; 251 A1.3).
pub const DBIP_ATTRIBUTION: &str = "IP geolocation by DB-IP.com";

/// Most table rows in a card (tools page the rest with `next_offset`).
pub const MAX_TABLE_ROWS: usize = 200;
/// Most Sankey nodes / flows (catalog limits).
pub const MAX_SANKEY_NODES: usize = 24;
/// Most Sankey flows (catalog limit).
pub const MAX_SANKEY_FLOWS: usize = 48;
/// Most chart x labels (catalog limit); the newest are kept.
pub const MAX_CHART_LABELS: usize = 60;
/// Most chart series (catalog limit).
pub const MAX_CHART_SERIES: usize = 8;

/// `Alert` tone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Informational.
    Info,
    /// Positive.
    Success,
    /// Caution.
    Warning,
    /// Failure / threat.
    Error,
}

/// The spec: a `Card` titled `title` whose children are `parts`, in order.
pub fn card(title: &str, parts: Vec<Value>) -> Value {
    let mut elements = serde_json::Map::new();
    let ids: Vec<String> = (0..parts.len()).map(|i| format!("e{i}")).collect();
    elements.insert(
        "card".into(),
        json!({"type": "Card", "props": {"title": title}, "children": ids}),
    );
    for (id, part) in ids.into_iter().zip(parts) {
        elements.insert(id, part);
    }
    json!({"root": "card", "elements": elements})
}

/// `MetricGrid` of `(label, value)` pairs (values preformatted).
pub fn metric_grid(items: &[(&str, String)]) -> Value {
    let items: Vec<Value> = items
        .iter()
        .map(|(l, v)| json!({"label": l, "value": v}))
        .collect();
    json!({"type": "MetricGrid", "props": {"items": items}})
}

/// `Table`; every row is padded or cut to `columns.len()` cells, at most [`MAX_TABLE_ROWS`] rows.
pub fn table(columns: &[&str], rows: impl IntoIterator<Item = Vec<String>>) -> Value {
    let n = columns.len();
    let rows: Vec<Vec<String>> = rows
        .into_iter()
        .take(MAX_TABLE_ROWS)
        .map(|mut r| {
            r.resize(n, String::new());
            r
        })
        .collect();
    json!({"type": "Table", "props": {"columns": columns, "rows": rows}})
}

/// `Sankey` of `nodes` `(id, label, stage)` and `flows` `(from, to, value)`: at most [`MAX_SANKEY_NODES`] nodes
/// (first come first kept) and [`MAX_SANKEY_FLOWS`] flows; flows naming a dropped node, self-flows and
/// non-positive values are left out. Callers keep the stages acyclic (app → host → country).
pub fn sankey(
    title: &str,
    unit: &str,
    nodes: &[(&str, &str, usize)],
    flows: &[(&str, &str, f64)],
) -> Value {
    let nodes = &nodes[..nodes.len().min(MAX_SANKEY_NODES)];
    let known = |id: &str| nodes.iter().any(|n| n.0 == id);
    let flows: Vec<Value> = flows
        .iter()
        .filter(|(f, t, v)| f != t && *v > 0.0 && known(f) && known(t))
        .take(MAX_SANKEY_FLOWS)
        .map(|(f, t, v)| json!({"from": f, "to": t, "value": v}))
        .collect();
    let nodes: Vec<Value> = nodes
        .iter()
        .map(|(id, l, s)| json!({"id": id, "label": l, "stage": s}))
        .collect();
    json!({"type": "Sankey", "props": {"title": title, "unit": unit, "nodes": nodes, "flows": flows}})
}

/// Area chart (`LineChart` variant `area`) over `labels` with `(name, values)` series: the newest
/// [`MAX_CHART_LABELS`] labels, at most [`MAX_CHART_SERIES`] series, each series padded/cut to the labels.
pub fn area_chart(
    title: &str,
    unit: &str,
    labels: &[String],
    series: &[(&str, Vec<f64>)],
) -> Value {
    let skip = labels.len().saturating_sub(MAX_CHART_LABELS);
    let labels = &labels[skip..];
    let series: Vec<Value> = series
        .iter()
        .take(MAX_CHART_SERIES)
        .map(|(name, values)| {
            let mut v: Vec<f64> = values.iter().skip(skip).copied().collect();
            v.resize(labels.len(), 0.0);
            json!({"name": name, "values": v})
        })
        .collect();
    json!({"type": "LineChart", "props": {"title": title, "unit": unit, "variant": "area", "labels": labels, "series": series}})
}

/// `Timeline` of `(when, title, detail)` items in the given order.
pub fn timeline(title: &str, items: &[(String, String, Option<String>)]) -> Value {
    let items: Vec<Value> = items
        .iter()
        .map(|(when, t, detail)| match detail {
            Some(d) => json!({"when": when, "title": t, "detail": d, "state": "done"}),
            None => json!({"when": when, "title": t, "state": "done"}),
        })
        .collect();
    json!({"type": "Timeline", "props": {"title": title, "items": items}})
}

/// `Alert` with a bold `title` line.
pub fn alert(tone: Tone, title: &str, message: &str) -> Value {
    let kind = match tone {
        Tone::Info => "info",
        Tone::Success => "success",
        Tone::Warning => "warning",
        Tone::Error => "error",
    };
    json!({"type": "Alert", "props": {"title": title, "message": message, "type": kind}})
}

/// The [`DBIP_ATTRIBUTION`] line, for cards that show a country or ASN.
pub fn attribution() -> Value {
    json!({"type": "Text", "props": {"text": DBIP_ATTRIBUTION}})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid(spec: &Value) {
        if let Err(e) = surface::parse(&spec.to_string()) {
            panic!("invalid card: {e:?}\n{spec:#}");
        }
    }

    #[test]
    fn every_builder_validates_against_the_catalog() {
        let labels: Vec<String> = (0..90).map(|i| format!("{i}s")).collect();
        let spec = card(
            "What is using my bandwidth",
            vec![
                metric_grid(&[
                    ("Down (5 min)", "1.9 GB".into()),
                    ("Up (5 min)", "212 MB".into()),
                ]),
                table(
                    &["process", "remote", "bytes"],
                    (0..300).map(|i| vec![format!("p{i}"), "1.1.1.1:443".into()]),
                ),
                sankey(
                    "app → host → country",
                    "MB",
                    &[
                        ("dbx", "Dropbox", 0),
                        ("h", "dropbox.com", 1),
                        ("us", "US", 2),
                    ],
                    &[
                        ("dbx", "h", 1180.0),
                        ("h", "us", 1180.0),
                        ("h", "h", 1.0),
                        ("x", "us", 2.0),
                        ("dbx", "us", 0.0),
                    ],
                ),
                area_chart(
                    "Bandwidth",
                    "B/s",
                    &labels,
                    &[("in", vec![1.0; 90]), ("out", vec![2.0; 10])],
                ),
                timeline(
                    "Findings",
                    &[("12:00".into(), "nxdomain_burst".into(), Some("curl".into()))],
                ),
                alert(
                    Tone::Error,
                    "Threat list hit",
                    "Feodo Tracker lists 203.0.113.9",
                ),
                attribution(),
            ],
        );
        valid(&spec);
        let e = &spec["elements"];
        assert_eq!(
            e["e1"]["props"]["rows"].as_array().unwrap().len(),
            MAX_TABLE_ROWS
        );
        assert_eq!(e["e1"]["props"]["rows"][0].as_array().unwrap().len(), 3);
        assert_eq!(e["e2"]["props"]["flows"].as_array().unwrap().len(), 2);
        assert_eq!(
            e["e3"]["props"]["labels"].as_array().unwrap().len(),
            MAX_CHART_LABELS
        );
        assert_eq!(e["e3"]["props"]["labels"][0], "30s");
        assert_eq!(
            e["e3"]["props"]["series"][1]["values"]
                .as_array()
                .unwrap()
                .len(),
            MAX_CHART_LABELS
        );
    }
}
