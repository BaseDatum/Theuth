//! Structured row normalization for `cad_audit` findings.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// One normalized finding row returned by `cad_audit`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuditFinding {
    /// Severity tier: `"critical"`, `"error"`, `"warning"`, or `"info"`.
    pub severity: String,
    /// Subsystem that produced the finding (`"health"`, `"dim_anomaly"`, `"db_integrity"`,
    /// `"standards"`, `"area_check"`, `"duplicate_block"`).
    pub source: String,
    /// Machine-readable rule/finding code.
    pub code: String,
    /// Layout name, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    /// CAD layer name, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    /// Entity handle, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Number of occurrences aggregated in this finding, when reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    /// Human-readable description of the finding.
    pub message: String,
    /// Suggested remediation, when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
}

/// Summary counts across severities.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingsSummary {
    /// Total structured finding rows.
    pub total: usize,
    /// Count of `critical` findings.
    pub critical: usize,
    /// Count of `error` findings.
    pub error: usize,
    /// Count of `warning` findings.
    pub warning: usize,
    /// Count of `info` findings.
    pub info: usize,
}

impl FindingsSummary {
    fn from_rows(rows: &[AuditFinding]) -> Self {
        let mut s = Self {
            total: rows.len(),
            ..Default::default()
        };
        for row in rows {
            match row.severity.as_str() {
                "critical" => s.critical += 1,
                "error" => s.error += 1,
                "warning" => s.warning += 1,
                _ => s.info += 1,
            }
        }
        s
    }
}

fn normalize_severity(raw: Option<&str>, fallback: &str) -> String {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("critical" | "fatal") => "critical".to_owned(),
        Some("error" | "err" | "high") => "error".to_owned(),
        Some("warning" | "warn" | "medium") => "warning".to_owned(),
        Some("info" | "low" | "notice") => "info".to_owned(),
        _ => fallback.to_owned(),
    }
}

fn str_field(obj: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn collect_layout_findings(val: &Value, default_layout: Option<&str>, out: &mut Vec<AuditFinding>) {
    let layout = str_field(val, &["active_layout", "layout"])
        .or_else(|| default_layout.map(ToOwned::to_owned));

    // 1. Health findings (`health.findings`).
    if let Some(items) = val
        .get("health")
        .and_then(|h| h.get("findings"))
        .and_then(Value::as_array)
    {
        for item in items {
            let message = str_field(item, &["message", "detail", "summary"])
                .unwrap_or_else(|| item.to_string());
            out.push(AuditFinding {
                severity: normalize_severity(item.get("severity").and_then(Value::as_str), "info"),
                source: "health".to_owned(),
                code: str_field(item, &["code", "id", "kind"])
                    .unwrap_or_else(|| "HEALTH_FINDING".to_owned()),
                layout: str_field(item, &["layout"]).or_else(|| layout.clone()),
                layer: str_field(item, &["layer"]),
                handle: str_field(item, &["handle"]),
                count: item.get("count").and_then(Value::as_u64),
                message,
                recommendation: str_field(item, &["recommendation", "hint"]),
            });
        }
    }

    // 2. Overridden / anomalous dimensions (`dim_anomalies`).
    if let Some(items) = val.get("dim_anomalies").and_then(Value::as_array) {
        for item in items {
            let message = str_field(item, &["message", "reason", "detail"]).unwrap_or_else(|| {
                let text = str_field(item, &["text", "override_text"]).unwrap_or_default();
                let measured = item
                    .get("measured")
                    .or_else(|| item.get("actual"))
                    .and_then(Value::as_f64);
                match (text.is_empty(), measured) {
                    (false, Some(m)) => {
                        format!("Dimension text '{text}' differs from measured {m:.3}")
                    }
                    (false, None) => format!("Dimension anomaly: '{text}'"),
                    _ => item.to_string(),
                }
            });
            out.push(AuditFinding {
                severity: normalize_severity(
                    item.get("severity").and_then(Value::as_str),
                    "warning",
                ),
                source: "dim_anomaly".to_owned(),
                code: str_field(item, &["code", "kind"])
                    .unwrap_or_else(|| "DIM_OVERRIDE_ANOMALY".to_owned()),
                layout: str_field(item, &["layout"]).or_else(|| layout.clone()),
                layer: str_field(item, &["layer"]),
                handle: str_field(item, &["handle", "entity_handle"]),
                count: None,
                message,
                recommendation: str_field(item, &["recommendation"]),
            });
        }
    }

    // 3. Database integrity findings (`db_integrity.findings`).
    if let Some(items) = val
        .get("db_integrity")
        .and_then(|d| d.get("findings"))
        .and_then(Value::as_array)
    {
        for item in items {
            let message = str_field(item, &["message", "detail", "description"])
                .unwrap_or_else(|| item.to_string());
            out.push(AuditFinding {
                severity: normalize_severity(
                    item.get("severity").and_then(Value::as_str),
                    "warning",
                ),
                source: "db_integrity".to_owned(),
                code: str_field(item, &["code", "kind"])
                    .unwrap_or_else(|| "DB_INTEGRITY".to_owned()),
                layout: str_field(item, &["layout"]).or_else(|| layout.clone()),
                layer: str_field(item, &["layer"]),
                handle: str_field(item, &["handle"]),
                count: item.get("count").and_then(Value::as_u64),
                message,
                recommendation: str_field(item, &["recommendation"]),
            });
        }
    }

    // 4. External standards violations (`standards_violations`).
    if let Some(items) = val.get("standards_violations").and_then(Value::as_array) {
        for item in items {
            let message = str_field(item, &["message", "detail", "description"])
                .unwrap_or_else(|| item.to_string());
            out.push(AuditFinding {
                severity: normalize_severity(
                    item.get("severity").and_then(Value::as_str),
                    "warning",
                ),
                source: "standards".to_owned(),
                code: str_field(item, &["code", "rule", "kind"])
                    .unwrap_or_else(|| "STANDARDS_VIOLATION".to_owned()),
                layout: str_field(item, &["layout"]).or_else(|| layout.clone()),
                layer: str_field(item, &["layer"]),
                handle: str_field(item, &["handle"]),
                count: item.get("count").and_then(Value::as_u64),
                message,
                recommendation: str_field(item, &["recommendation", "fix"]),
            });
        }
    }

    // 5. Area check anomalies (`area_checks`).
    if let Some(items) = val.get("area_checks").and_then(Value::as_array) {
        for item in items {
            let ok = item.get("ok").and_then(Value::as_bool).unwrap_or(false);
            if ok {
                continue;
            }
            let message = str_field(item, &["message", "detail", "label"])
                .unwrap_or_else(|| item.to_string());
            out.push(AuditFinding {
                severity: normalize_severity(
                    item.get("severity").and_then(Value::as_str),
                    "warning",
                ),
                source: "area_check".to_owned(),
                code: str_field(item, &["code", "kind"]).unwrap_or_else(|| "AREA_CHECK".to_owned()),
                layout: str_field(item, &["layout"]).or_else(|| layout.clone()),
                layer: str_field(item, &["layer"]),
                handle: str_field(item, &["handle"]),
                count: None,
                message,
                recommendation: str_field(item, &["recommendation"]),
            });
        }
    }

    // 6. Overlapping block duplicates (`overlapping_block_duplicates.items`).
    if let Some(items) = val
        .get("overlapping_block_duplicates")
        .and_then(|d| d.get("items"))
        .and_then(Value::as_array)
    {
        for item in items {
            let block = str_field(item, &["block_name", "block", "name"]).unwrap_or_default();
            let message = str_field(item, &["message", "detail"]).unwrap_or_else(|| {
                if block.is_empty() {
                    "Overlapping duplicate block insert".to_owned()
                } else {
                    format!("Overlapping duplicate block insert '{block}'")
                }
            });
            out.push(AuditFinding {
                severity: normalize_severity(
                    item.get("severity").and_then(Value::as_str),
                    "warning",
                ),
                source: "duplicate_block".to_owned(),
                code: "OVERLAPPING_BLOCK_DUPLICATE".to_owned(),
                layout: str_field(item, &["layout"]).or_else(|| layout.clone()),
                layer: str_field(item, &["layer"]),
                handle: str_field(item, &["handle"]),
                count: item.get("count").and_then(Value::as_u64),
                message,
                recommendation: Some("Remove overlapping duplicate INSERT entities.".to_owned()),
            });
        }
    }
}

/// Extract uniform structured finding rows from a raw `maiyulao-cad` `cad_audit` JSON value.
pub fn extract_audit_findings(raw: &Value) -> (Vec<AuditFinding>, FindingsSummary) {
    let mut rows = Vec::new();
    if let Some(layouts) = raw.get("layouts_data").and_then(Value::as_array) {
        for lay in layouts {
            collect_layout_findings(lay, None, &mut rows);
        }
    }
    collect_layout_findings(raw, None, &mut rows);
    let summary = FindingsSummary::from_rows(&rows);
    (rows, summary)
}

/// Attach top-level `findings`, `finding_count`, and `findings_by_severity` to a `cad_audit`
/// JSON result while preserving all original engine fields.
pub fn enrich_audit_value(val: &mut Value) -> (Vec<AuditFinding>, FindingsSummary) {
    let (rows, summary) = extract_audit_findings(val);
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "findings".to_owned(),
            serde_json::to_value(&rows).unwrap_or_else(|_| json!([])),
        );
        obj.insert("finding_count".to_owned(), json!(summary.total));
        obj.insert(
            "findings_by_severity".to_owned(),
            json!({
                "critical": summary.critical,
                "error": summary.error,
                "warning": summary.warning,
                "info": summary.info,
            }),
        );
    }
    (rows, summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_and_summarizes_findings_across_sources() {
        let mut raw = json!({
            "ok": true,
            "active_layout": "Model",
            "health": {
                "findings": [
                    {
                        "code": "MISSING_SHX_FONTS",
                        "severity": "info",
                        "count": 3,
                        "message": "3 referenced SHX font file(s) not found",
                        "recommendation": "Provide --shx-dir"
                    }
                ]
            },
            "dim_anomalies": [
                {
                    "handle": "A12",
                    "layer": "DIM",
                    "text": "2500",
                    "measured": 2400.0
                }
            ],
            "db_integrity": {
                "findings": [
                    {
                        "code": "ORPHAN_RECORD",
                        "severity": "error",
                        "message": "Orphaned dictionary entry"
                    }
                ]
            }
        });
        let (rows, summary) = enrich_audit_value(&mut raw);
        assert_eq!(summary.total, 3);
        assert_eq!(summary.info, 1);
        assert_eq!(summary.warning, 1);
        assert_eq!(summary.error, 1);
        assert_eq!(rows[0].code, "MISSING_SHX_FONTS");
        assert_eq!(rows[1].source, "dim_anomaly");
        assert_eq!(rows[1].handle.as_deref(), Some("A12"));
        assert_eq!(rows[2].severity, "error");
        assert_eq!(raw["finding_count"], 3);
        assert_eq!(raw["findings"].as_array().unwrap().len(), 3);
    }
}
