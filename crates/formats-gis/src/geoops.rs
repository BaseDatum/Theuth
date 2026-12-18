//! Reprojection, bounds, attribute and spatial filters over the vector model.

use crate::model::{Crs, Feat, Layer, json_type, value_text};
use formats::FmtError;
use geo::{
    BoundingRect, Centroid, ClosestPoint, Distance, Euclidean, Haversine, Intersects, MapCoords,
};
use geo_types::{Coord, Geometry, Point, Rect};
use serde_json::{Value, json};

/// A CRS→CRS transform; `None` inside means identity.
pub struct Reproj(Option<proj_core::Transform>);

impl Reproj {
    pub fn new(from: &Crs, to: &str) -> Result<Self, FmtError> {
        let to_n = crate::model::normalize_crs_string(to);
        let from_def = match &from.def {
            Some(d) => d.clone(),
            None => "EPSG:4326".into(), // unknown CRS: callers decide whether that guess is safe
        };
        if from_def == to_n {
            return Ok(Self(None));
        }
        proj_wkt::transform_from_crs_strings_horizontal(&from_def, &to_n)
            .map(|t| Self(Some(t)))
            .map_err(|e| FmtError::Args(format!("cannot transform {} → {to}: {e}", from.name)))
    }

    pub fn identity() -> Self {
        Self(None)
    }

    pub fn is_identity(&self) -> bool {
        self.0.is_none()
    }

    pub fn pt(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        match &self.0 {
            None => Some((x, y)),
            Some(t) => t
                .convert((x, y))
                .ok()
                .filter(|(a, b)| a.is_finite() && b.is_finite()),
        }
    }

    pub fn geom(&self, g: &Geometry<f64>) -> Result<Geometry<f64>, FmtError> {
        match &self.0 {
            None => Ok(g.clone()),
            Some(t) => g.try_map_coords(|c: Coord<f64>| {
                t.convert((c.x, c.y))
                    .map(|(x, y)| Coord { x, y })
                    .map_err(|e| {
                        FmtError::Other(format!("reprojection failed at ({}, {}): {e}", c.x, c.y))
                    })
            }),
        }
    }

    /// Transform a rectangle by densifying its edges.
    pub fn rect(&self, r: Rect<f64>) -> Option<Rect<f64>> {
        if self.0.is_none() {
            return Some(r);
        }
        let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
        let n = 20;
        for i in 0..=n {
            let t = i as f64 / n as f64;
            let (w, h) = (r.width(), r.height());
            for (x, y) in [
                (r.min().x + w * t, r.min().y),
                (r.min().x + w * t, r.max().y),
                (r.min().x, r.min().y + h * t),
                (r.max().x, r.min().y + h * t),
            ] {
                if let Some((a, b)) = self.pt(x, y) {
                    lo = [lo[0].min(a), lo[1].min(b)];
                    hi = [hi[0].max(a), hi[1].max(b)];
                }
            }
        }
        lo[0]
            .is_finite()
            .then(|| Rect::new(Coord { x: lo[0], y: lo[1] }, Coord { x: hi[0], y: hi[1] }))
    }
}

pub fn rect_json(r: &Rect<f64>) -> Value {
    json!([r.min().x, r.min().y, r.max().x, r.max().y])
}

pub fn layer_bounds(feats: &[Feat]) -> Option<Rect<f64>> {
    let mut acc: Option<Rect<f64>> = None;
    for f in feats {
        if let Some(b) = f.geom.as_ref().and_then(|g| g.bounding_rect()) {
            acc = Some(match acc {
                None => b,
                Some(a) => Rect::new(
                    Coord {
                        x: a.min().x.min(b.min().x),
                        y: a.min().y.min(b.min().y),
                    },
                    Coord {
                        x: a.max().x.max(b.max().x),
                        y: a.max().y.max(b.max().y),
                    },
                ),
            });
        }
    }
    acc
}

pub fn looks_geographic(r: &Rect<f64>) -> bool {
    r.min().x >= -180.5 && r.max().x <= 360.5 && r.min().y >= -90.5 && r.max().y <= 90.5
}

/// The CRS to treat a layer as: its own, or WGS84 when unknown and the coordinates look like degrees.
pub fn effective_crs(layer: &Layer) -> Crs {
    if layer.crs.def.is_none()
        && let Some(b) = layer_bounds(&layer.feats)
        && looks_geographic(&b)
    {
        return Crs {
            source: "assumed-wgs84 (no CRS in file; coordinates look like degrees)",
            ..Crs::wgs84("assumed")
        };
    }
    layer.crs.clone()
}

/// Reproject a whole layer into `to`.
pub fn reproject_layer(layer: &Layer, to: &str) -> Result<Layer, FmtError> {
    let src = effective_crs(layer);
    if src.def.is_none() {
        return Err(FmtError::Args(
            "the layer has no CRS (.prj missing) and does not look geographic; cannot reproject"
                .into(),
        ));
    }
    let rp = Reproj::new(&src, to)?;
    let mut out = layer.clone();
    for f in &mut out.feats {
        if let Some(g) = &f.geom {
            f.geom = Some(rp.geom(g)?);
        }
    }
    out.crs = Crs::parse(to, "converted");
    Ok(out)
}

// ---------------------------------------------------------------- filters

#[derive(Debug, Clone)]
pub struct Cond {
    pub field: String,
    pub op: String,
    pub value: Value,
}

/// Attribute + spatial filter, spatial parts already in the layer's native CRS.
pub struct Filter {
    pub conds: Vec<Cond>,
    pub bbox: Option<Geometry<f64>>,
    pub contains: Option<Point<f64>>,
}

pub const OPS: &[&str] = &[
    "=",
    "!=",
    "<",
    "<=",
    ">",
    ">=",
    "contains",
    "icontains",
    "startswith",
    "in",
    "not_in",
    "is_null",
    "not_null",
];

pub fn filter_schema() -> Value {
    json!({
        "where": {
            "description": "Attribute conditions, all must hold (AND). Either a list of {field, op, value} or an object {field: value} meaning equality.",
            "oneOf": [
                {"type": "array", "items": {"type": "object", "required": ["field"], "properties": {
                    "field": {"type": "string", "description": "Property name (case-sensitive; shapefile names are ≤10 chars)."},
                    "op": {"type": "string", "enum": OPS, "default": "=", "description": "Comparison. Numbers compare numerically, else as text. contains/icontains/startswith are text tests; in/not_in take a list."},
                    "value": {"description": "Value to compare with (list for in/not_in; omitted for is_null/not_null)."}
                }}},
                {"type": "object", "additionalProperties": true}
            ]
        },
        "bbox": {"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4, "description": "[minx, miny, maxx, maxy]; keeps features intersecting it. In `coords` CRS (lon/lat by default)."},
        "contains_point": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2, "description": "[x, y]; keeps features whose geometry contains/touches this point (point-in-polygon). In `coords` CRS."},
        "coords": {"type": "string", "default": "wgs84", "description": "CRS of bbox / contains_point / nearest.point: \"wgs84\" (lon/lat), \"native\" (the file's CRS) or any EPSG code like \"EPSG:3857\"."}
    })
}

fn parse_conds(v: Option<&Value>) -> Result<Vec<Cond>, FmtError> {
    let mut out = Vec::new();
    match v {
        None | Some(Value::Null) => {}
        Some(Value::Object(m)) => {
            for (k, v) in m {
                out.push(Cond {
                    field: k.clone(),
                    op: "=".into(),
                    value: v.clone(),
                });
            }
        }
        Some(Value::Array(a)) => {
            for c in a {
                let field = c
                    .get("field")
                    .and_then(Value::as_str)
                    .ok_or_else(|| FmtError::Args("each where item needs a \"field\"".into()))?;
                let op = c.get("op").and_then(Value::as_str).unwrap_or("=");
                let op = match op {
                    "==" | "eq" => "=",
                    "<>" | "ne" => "!=",
                    "lt" => "<",
                    "le" => "<=",
                    "gt" => ">",
                    "ge" => ">=",
                    o => o,
                };
                if !OPS.contains(&op) {
                    return Err(FmtError::Args(format!(
                        "unknown op {op:?}; use one of {OPS:?}"
                    )));
                }
                out.push(Cond {
                    field: field.into(),
                    op: op.into(),
                    value: c.get("value").cloned().unwrap_or(Value::Null),
                });
            }
        }
        Some(other) => {
            return Err(FmtError::Args(format!(
                "`where` must be a list or object, got {other}"
            )));
        }
    }
    Ok(out)
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(*b as u8 as f64),
        _ => None,
    }
}

fn eq(a: &Value, b: &Value) -> bool {
    match (num(a), num(b)) {
        (Some(x), Some(y)) if json_type(a) != "string" || json_type(b) != "string" => x == y,
        _ => value_text(a) == value_text(b),
    }
}

impl Cond {
    pub fn test(&self, props: &serde_json::Map<String, Value>) -> bool {
        let v = props.get(&self.field).unwrap_or(&Value::Null);
        let cmp = |f: fn(std::cmp::Ordering) -> bool| -> bool {
            if v.is_null() {
                return false;
            }
            match (num(v), num(&self.value)) {
                (Some(a), Some(b)) => a.partial_cmp(&b).map(f).unwrap_or(false),
                _ => f(value_text(v).cmp(&value_text(&self.value))),
            }
        };
        match self.op.as_str() {
            "=" => eq(v, &self.value),
            "!=" => !eq(v, &self.value),
            "<" => cmp(|o| o.is_lt()),
            "<=" => cmp(|o| o.is_le()),
            ">" => cmp(|o| o.is_gt()),
            ">=" => cmp(|o| o.is_ge()),
            "contains" => value_text(v).contains(&value_text(&self.value)),
            "icontains" => value_text(v)
                .to_lowercase()
                .contains(&value_text(&self.value).to_lowercase()),
            "startswith" => value_text(v).starts_with(&value_text(&self.value)),
            "in" => self
                .value
                .as_array()
                .is_some_and(|a| a.iter().any(|x| eq(v, x))),
            "not_in" => !self
                .value
                .as_array()
                .is_some_and(|a| a.iter().any(|x| eq(v, x))),
            "is_null" => v.is_null() || value_text(v).is_empty(),
            "not_null" => !(v.is_null() || value_text(v).is_empty()),
            _ => false,
        }
    }
}

/// Transform from the args' `coords` CRS into the layer's native CRS.
pub fn coords_to_native(layer_crs: &Crs, args: &Value) -> Result<Reproj, FmtError> {
    let c = args
        .get("coords")
        .and_then(Value::as_str)
        .unwrap_or("wgs84");
    if c.eq_ignore_ascii_case("native") || layer_crs.def.is_none() {
        return Ok(Reproj::identity());
    }
    let from = if c.eq_ignore_ascii_case("wgs84") {
        Crs::wgs84("args")
    } else {
        Crs::parse(c, "args")
    };
    let to = layer_crs.def.clone().unwrap_or_else(|| "EPSG:4326".into());
    Reproj::new(&from, &to)
}

fn point_arg(v: &Value, what: &str) -> Result<(f64, f64), FmtError> {
    let a = v
        .as_array()
        .filter(|a| a.len() >= 2)
        .ok_or_else(|| FmtError::Args(format!("{what} must be [x, y]")))?;
    match (a[0].as_f64(), a[1].as_f64()) {
        (Some(x), Some(y)) => Ok((x, y)),
        _ => Err(FmtError::Args(format!("{what} must be numbers"))),
    }
}

impl Filter {
    pub fn parse(layer_crs: &Crs, args: &Value) -> Result<Self, FmtError> {
        let conds = parse_conds(args.get("where"))?;
        let rp = coords_to_native(layer_crs, args)?;
        let bbox = match args.get("bbox") {
            None | Some(Value::Null) => None,
            Some(b) => {
                let a: Vec<f64> = b
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_f64).collect())
                    .unwrap_or_default();
                if a.len() != 4 {
                    return Err(FmtError::Args(
                        "bbox must be [minx, miny, maxx, maxy]".into(),
                    ));
                }
                let r = Rect::new(Coord { x: a[0], y: a[1] }, Coord { x: a[2], y: a[3] });
                // Densified polygon so the box stays right after reprojection.
                Some(rp.geom(&Geometry::Polygon(densify_rect(r)))?)
            }
        };
        let contains = match args.get("contains_point") {
            None | Some(Value::Null) => None,
            Some(p) => {
                let (x, y) = point_arg(p, "contains_point")?;
                let (x, y) = rp
                    .pt(x, y)
                    .ok_or_else(|| FmtError::Args("contains_point outside the layer CRS".into()))?;
                Some(Point::new(x, y))
            }
        };
        Ok(Self {
            conds,
            bbox,
            contains,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.conds.is_empty() && self.bbox.is_none() && self.contains.is_none()
    }

    pub fn test(&self, f: &Feat) -> bool {
        if !self.conds.iter().all(|c| c.test(&f.props)) {
            return false;
        }
        if let Some(b) = &self.bbox {
            match &f.geom {
                Some(g) if g.intersects(b) => {}
                _ => return false,
            }
        }
        if let Some(p) = &self.contains {
            match &f.geom {
                Some(g) if g.intersects(p) => {}
                _ => return false,
            }
        }
        true
    }
}

fn densify_rect(r: Rect<f64>) -> geo_types::Polygon<f64> {
    let n = 16;
    let mut pts = Vec::new();
    let (x0, y0, x1, y1) = (r.min().x, r.min().y, r.max().x, r.max().y);
    for i in 0..n {
        pts.push(Coord {
            x: x0 + (x1 - x0) * i as f64 / n as f64,
            y: y0,
        });
    }
    for i in 0..n {
        pts.push(Coord {
            x: x1,
            y: y0 + (y1 - y0) * i as f64 / n as f64,
        });
    }
    for i in 0..n {
        pts.push(Coord {
            x: x1 - (x1 - x0) * i as f64 / n as f64,
            y: y1,
        });
    }
    for i in 0..n {
        pts.push(Coord {
            x: x0,
            y: y1 - (y1 - y0) * i as f64 / n as f64,
        });
    }
    pts.push(pts[0]);
    geo_types::Polygon::new(pts.into(), vec![])
}

/// Distance from `p` to `g`: metres (haversine) when geographic, else CRS units.
pub fn distance(g: &Geometry<f64>, p: &Point<f64>, geographic: bool) -> Option<f64> {
    if geographic {
        let q = match g.closest_point(p) {
            geo::Closest::Intersection(q) => return q.x().is_finite().then_some(0.0),
            geo::Closest::SinglePoint(q) => q,
            geo::Closest::Indeterminate => return None,
        };
        Some(Haversine.distance(*p, q))
    } else {
        Some(Euclidean.distance(p, g))
    }
}

pub fn centroid(g: &Geometry<f64>) -> Option<Point<f64>> {
    g.centroid()
}
