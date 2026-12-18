//! The common vector model every vector format reads into and writes from.

use formats::FmtError;
use geo_types::Geometry;
use serde_json::{Map, Value};

/// A coordinate reference system as found in the file.
#[derive(Debug, Clone)]
pub struct Crs {
    /// What proj-wkt can parse: `EPSG:<code>`, WKT or a PROJ string. `None` when the file says nothing.
    pub def: Option<String>,
    /// Human name (e.g. "WGS 84", "NAD27 / UTM zone 11N").
    pub name: String,
    pub epsg: Option<u32>,
    /// Where it came from: "prj", "geokeys", "geojson-default", "geojson-crs", "kml-default", "none".
    pub source: &'static str,
}

impl Crs {
    pub fn wgs84(source: &'static str) -> Self {
        Self {
            def: Some("EPSG:4326".into()),
            name: "WGS 84".into(),
            epsg: Some(4326),
            source,
        }
    }

    pub fn unknown() -> Self {
        Self {
            def: None,
            name: "unknown".into(),
            epsg: None,
            source: "none",
        }
    }

    /// Parse any CRS string (EPSG code, WKT, PROJ) into a `Crs`.
    pub fn parse(def: &str, source: &'static str) -> Self {
        let def = def.trim().trim_start_matches('\u{feff}');
        let normalized = normalize_crs_string(def);
        match proj_wkt::parse_crs(&normalized) {
            Ok(c) => {
                let code = c.epsg();
                let epsg = (code != 0).then_some(code);
                let name = if c.name().is_empty() {
                    wkt_name(def).unwrap_or_else(|| normalized.clone())
                } else {
                    c.name().to_string()
                };
                Self {
                    def: Some(epsg.map(|e| format!("EPSG:{e}")).unwrap_or(normalized)),
                    name,
                    epsg,
                    source,
                }
            }
            Err(_) => Self {
                def: Some(normalized.clone()),
                name: wkt_name(def).unwrap_or(normalized),
                epsg: None,
                source,
            },
        }
    }

    pub fn is_wgs84(&self) -> bool {
        self.epsg == Some(4326) || self.def.as_deref() == Some("EPSG:4326")
    }

    /// Geographic (degrees) CRS? Unknown CRS counts as geographic when `bounds_look_geographic`.
    pub fn is_geographic(&self) -> bool {
        match &self.def {
            Some(d) => proj_wkt::parse_crs(d)
                .map(|c| c.is_geographic())
                .unwrap_or(false),
            None => false,
        }
    }

    pub fn summary(&self) -> Value {
        serde_json::json!({
            "name": self.name,
            "epsg": self.epsg,
            "source": self.source,
            "geographic": self.is_geographic(),
        })
    }
}

/// `urn:ogc:def:crs:EPSG::3857` / `EPSG:3857` / `3857` / `OGC:CRS84` → `EPSG:3857`.
pub fn normalize_crs_string(s: &str) -> String {
    let t = s.trim();
    let up = t.to_ascii_uppercase();
    if up.contains("CRS84") || up == "WGS84" || up == "WGS 84" {
        return "EPSG:4326".into();
    }
    if let Some(i) = up.rfind("EPSG") {
        let digits: String = up[i + 4..]
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if !digits.is_empty() && !up.contains('[') {
            return format!("EPSG:{digits}");
        }
    }
    if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) {
        return format!("EPSG:{t}");
    }
    t.to_string()
}

fn wkt_name(wkt: &str) -> Option<String> {
    let start = wkt.find('"')? + 1;
    let end = wkt[start..].find('"')? + start;
    Some(wkt[start..end].to_string())
}

/// One feature.
#[derive(Debug, Clone)]
pub struct Feat {
    pub id: Option<String>,
    pub geom: Option<Geometry<f64>>,
    pub props: Map<String, Value>,
}

/// One attribute column.
#[derive(Debug, Clone)]
pub struct Field {
    pub name: String,
    /// "string" | "integer" | "number" | "boolean" | "date" | "object" | "mixed" | "null"
    pub ty: String,
    /// Declared storage (shapefile: "C(40)", "N(18,0)").
    pub declared: Option<String>,
}

/// A vector layer.
#[derive(Debug, Clone)]
pub struct Layer {
    pub name: String,
    pub crs: Crs,
    pub fields: Vec<Field>,
    pub feats: Vec<Feat>,
    /// Format-specific extras shown by inspect (KML folder tree, shapefile header, ...).
    pub extra: Map<String, Value>,
}

pub fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "integer"
            } else {
                "number"
            }
        }
        Value::String(_) => "string",
        _ => "object",
    }
}

fn merge_type(a: &str, b: &str) -> String {
    match (a, b) {
        (x, "null") | ("null", x) => x.to_string(),
        (x, y) if x == y => x.to_string(),
        ("integer", "number") | ("number", "integer") => "number".into(),
        _ => "mixed".into(),
    }
}

/// Union of property keys in first-seen order with inferred types.
pub fn infer_fields(feats: &[Feat]) -> Vec<Field> {
    let mut fields: Vec<Field> = Vec::new();
    let mut idx: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for f in feats {
        for (k, v) in &f.props {
            let t = json_type(v);
            match idx.get(k) {
                Some(&i) => fields[i].ty = merge_type(&fields[i].ty, t),
                None => {
                    idx.insert(k.clone(), fields.len());
                    fields.push(Field {
                        name: k.clone(),
                        ty: t.to_string(),
                        declared: None,
                    });
                }
            }
        }
    }
    fields
}

pub fn geom_type(g: &Geometry<f64>) -> &'static str {
    match g {
        Geometry::Point(_) => "Point",
        Geometry::Line(_) => "LineString",
        Geometry::LineString(_) => "LineString",
        Geometry::Polygon(_) => "Polygon",
        Geometry::MultiPoint(_) => "MultiPoint",
        Geometry::MultiLineString(_) => "MultiLineString",
        Geometry::MultiPolygon(_) => "MultiPolygon",
        Geometry::GeometryCollection(_) => "GeometryCollection",
        Geometry::Rect(_) => "Polygon",
        Geometry::Triangle(_) => "Polygon",
    }
}

/// Coarse family: 0 point, 1 line, 2 polygon, 3 collection.
pub fn geom_family(g: &Geometry<f64>) -> u8 {
    match g {
        Geometry::Point(_) | Geometry::MultiPoint(_) => 0,
        Geometry::Line(_) | Geometry::LineString(_) | Geometry::MultiLineString(_) => 1,
        Geometry::Polygon(_)
        | Geometry::MultiPolygon(_)
        | Geometry::Rect(_)
        | Geometry::Triangle(_) => 2,
        Geometry::GeometryCollection(_) => 3,
    }
}

/// Plain text value of a property for CSV, labels and legends.
pub fn value_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub fn parse_err(e: impl std::fmt::Display) -> FmtError {
    FmtError::Parse(e.to_string())
}

/// Well-known text of a geometry.
pub fn to_wkt(g: &Geometry<f64>) -> String {
    use std::fmt::Write;
    fn coords(out: &mut String, cs: impl Iterator<Item = geo_types::Coord<f64>>) {
        out.push('(');
        for (i, c) in cs.enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "{} {}", c.x, c.y);
        }
        out.push(')');
    }
    fn poly(out: &mut String, p: &geo_types::Polygon<f64>) {
        out.push('(');
        coords(out, p.exterior().0.iter().copied());
        for r in p.interiors() {
            out.push_str(", ");
            coords(out, r.0.iter().copied());
        }
        out.push(')');
    }
    let mut s = String::new();
    match g {
        Geometry::Point(p) => {
            s.push_str("POINT ");
            coords(&mut s, std::iter::once(p.0));
        }
        Geometry::Line(l) => {
            s.push_str("LINESTRING ");
            coords(&mut s, [l.start, l.end].into_iter());
        }
        Geometry::LineString(l) => {
            s.push_str("LINESTRING ");
            coords(&mut s, l.0.iter().copied());
        }
        Geometry::Polygon(p) => {
            s.push_str("POLYGON ");
            poly(&mut s, p);
        }
        Geometry::MultiPoint(mp) => {
            s.push_str("MULTIPOINT ");
            coords(&mut s, mp.0.iter().map(|p| p.0));
        }
        Geometry::MultiLineString(ml) => {
            s.push_str("MULTILINESTRING (");
            for (i, l) in ml.0.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                coords(&mut s, l.0.iter().copied());
            }
            s.push(')');
        }
        Geometry::MultiPolygon(mp) => {
            s.push_str("MULTIPOLYGON (");
            for (i, p) in mp.0.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                poly(&mut s, p);
            }
            s.push(')');
        }
        Geometry::GeometryCollection(gc) => {
            s.push_str("GEOMETRYCOLLECTION (");
            for (i, g) in gc.0.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                s.push_str(&to_wkt(g));
            }
            s.push(')');
        }
        Geometry::Rect(r) => return to_wkt(&Geometry::Polygon(r.to_polygon())),
        Geometry::Triangle(t) => return to_wkt(&Geometry::Polygon(t.to_polygon())),
    }
    s
}
