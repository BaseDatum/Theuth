//! Bill of materials and component rows shared by query, convert and the iso drawing.

use serde_json::{Value, json};

use crate::model::{Component, Pcf};

#[derive(Clone, Debug)]
pub struct BomRow {
    pub pt: usize,
    pub item_code: String,
    pub size: String,
    pub description: String,
    pub kind: String,
    pub count: usize,
    /// Summed straight length in file coordinate units (pipe only).
    pub length: f64,
    pub weight: f64,
    pub records: Vec<usize>,
}

impl BomRow {
    /// Quantity text: pipe as length (m or ft), others as a count.
    pub fn qty(&self, pcf: &Pcf) -> String {
        if self.kind.starts_with("PIPE") {
            let mm = self.length * pcf.units.coord_to_mm();
            if pcf.units.coords.to_ascii_uppercase().starts_with("INCH") {
                format!("{:.1} ft", mm / 304.8)
            } else {
                format!("{:.2} m", mm / 1000.0)
            }
        } else {
            self.count.to_string()
        }
    }

    pub fn to_json(&self, pcf: &Pcf) -> Value {
        json!({
            "pt": self.pt,
            "item_code": self.item_code,
            "size": self.size,
            "description": self.description,
            "type": self.kind,
            "count": self.count,
            "qty": self.qty(pcf),
            "length": round(self.length),
            "length_m": round(self.length * pcf.units.coord_to_mm() / 1000.0),
            "weight": round(self.weight),
            "records": self.records.iter().map(|r| r + 1).collect::<Vec<_>>(),
        })
    }
}

pub fn round(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// Size text: one bore, or `a x b` when the bores differ (reducers, reducing tees, olets).
pub fn size_label(pcf: &Pcf, c: &Component) -> String {
    let mut bores: Vec<f64> = Vec::new();
    for b in c.all_points().filter_map(|p| p.bore).filter(|b| *b > 0.0) {
        if !bores.iter().any(|x| (x - b).abs() < 1e-6) {
            bores.push(b);
        }
    }
    if c.kind == "OLET" {
        // Olet points carry only the branch bore; the header bore is not in the record.
        bores.truncate(1);
    }
    // Compact multi-size form: `DN100x80`, `4"x3"`.
    bores
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let l = pcf.bore_label(*b);
            if i > 0 {
                l.trim_start_matches("DN").to_string()
            } else {
                l
            }
        })
        .collect::<Vec<_>>()
        .join("x")
}

pub fn in_bom(c: &Component) -> bool {
    c.kind != "WELD"
        && (c.item_code.is_some() || c.description.is_some() || c.kind.starts_with("PIPE"))
}

pub fn bom(pcf: &Pcf) -> Vec<BomRow> {
    let mut rows: Vec<BomRow> = Vec::new();
    for c in pcf.components.iter().filter(|c| in_bom(c)) {
        let code = c.item_code.clone().unwrap_or_default();
        let desc = c.description.clone().unwrap_or_default();
        let size = size_label(pcf, c);
        let pos = rows.iter().position(|r| {
            r.item_code == code && r.size == size && r.description == desc && r.kind == c.kind
        });
        let row = match pos {
            Some(p) => &mut rows[p],
            None => {
                rows.push(BomRow {
                    pt: 0,
                    item_code: code,
                    size,
                    description: desc,
                    kind: c.kind.clone(),
                    count: 0,
                    length: 0.0,
                    weight: 0.0,
                    records: Vec::new(),
                });
                rows.last_mut().unwrap()
            }
        };
        row.count += 1;
        if c.kind.starts_with("PIPE") {
            row.length += c.length();
        }
        row.weight += c.weight.unwrap_or(0.0);
        row.records.push(c.record);
    }
    // Pipe first, then fittings, flanges, valves, gaskets, bolts, supports (the usual iso BOM order).
    let rank = |k: &str| match crate::geom::group_of(k) {
        "pipe" => 0,
        "elbow" | "tee" | "reducer" | "fitting" => 1,
        "flange" => 2,
        "valve" | "instrument" | "filter" => 3,
        "gasket" => 4,
        "bolt" => 5,
        "support" => 7,
        _ => 6,
    };
    rows.sort_by(|a, b| {
        rank(&a.kind)
            .cmp(&rank(&b.kind))
            .then(a.item_code.cmp(&b.item_code))
            .then(a.size.cmp(&b.size))
    });
    for (i, r) in rows.iter_mut().enumerate() {
        r.pt = i + 1;
    }
    rows
}

fn fmt_pt(p: [f64; 3]) -> String {
    format!("{} {} {}", round(p[0]), round(p[1]), round(p[2]))
}

/// One flat row per component (records numbered 1-based in file order).
pub fn component_row(pcf: &Pcf, c: &Component) -> Value {
    let attrs = pcf.attributes(c.record);
    let extra: serde_json::Map<String, Value> = attrs
        .into_iter()
        .filter(|(k, _)| {
            !matches!(
                k.split('#').next().unwrap_or(""),
                "END-POINT"
                    | "CENTRE-POINT"
                    | "BRANCH1-POINT"
                    | "BRANCH2-POINT"
                    | "CO-ORDS"
                    | "SKEY"
                    | "ITEM-CODE"
                    | "ITEM-DESCRIPTION"
                    | "DESCRIPTION"
                    | "WEIGHT"
            )
        })
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    json!({
        "record": c.record + 1,
        "type": c.kind,
        "skey": c.skey,
        "item_code": c.item_code,
        "description": c.description,
        "size": size_label(pcf, c),
        "bore": c.main_bore(),
        "identifier": c.identifier,
        "pipeline": c.pipeline.map(|p| pcf.pipelines[p].reference.clone()),
        "length": if c.end_points.len() >= 2 { Some(round(c.length())) } else { None },
        "end_points": c.end_points.iter().map(|e| json!({"xyz": fmt_pt(e.pos), "bore": e.bore, "end_type": e.end_type})).collect::<Vec<_>>(),
        "centre": c.centre.map(fmt_pt),
        "branch1": c.branch1.as_ref().map(|e| json!({"xyz": fmt_pt(e.pos), "bore": e.bore, "end_type": e.end_type})),
        "co_ords": c.co_ords.as_ref().map(|e| fmt_pt(e.pos)),
        "weight": c.weight,
        "continuation": c.continuation,
        "attributes": extra,
    })
}

pub const CSV_HEADERS: &[&str] = &[
    "record",
    "type",
    "skey",
    "item_code",
    "description",
    "size",
    "bore",
    "length",
    "x1",
    "y1",
    "z1",
    "x2",
    "y2",
    "z2",
    "identifier",
    "pipeline",
    "weight",
    "attributes",
];

pub fn component_csv_row(pcf: &Pcf, c: &Component) -> Vec<String> {
    let p = |i: usize, k: usize| {
        c.end_points
            .get(i)
            .map(|e| e.pos[k])
            .or_else(|| {
                if i == 0 {
                    c.co_ords
                        .as_ref()
                        .map(|e| e.pos[k])
                        .or(c.centre.map(|p| p[k]))
                } else {
                    None
                }
            })
            .map(|v| round(v).to_string())
            .unwrap_or_default()
    };
    let attrs = component_row(pcf, c)["attributes"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")))
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    vec![
        (c.record + 1).to_string(),
        c.kind.clone(),
        c.skey.clone().unwrap_or_default(),
        c.item_code.clone().unwrap_or_default(),
        c.description.clone().unwrap_or_default(),
        size_label(pcf, c),
        c.main_bore().map(|b| b.to_string()).unwrap_or_default(),
        if c.end_points.len() >= 2 {
            round(c.length()).to_string()
        } else {
            String::new()
        },
        p(0, 0),
        p(0, 1),
        p(0, 2),
        p(1, 0),
        p(1, 1),
        p(1, 2),
        c.identifier.clone().unwrap_or_default(),
        c.pipeline
            .map(|p| pcf.pipelines[p].reference.clone())
            .unwrap_or_default(),
        c.weight.map(|w| w.to_string()).unwrap_or_default(),
        attrs,
    ]
}
