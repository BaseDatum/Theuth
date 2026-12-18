//! GeoPackage (OGC 12-128): feature tables (GPKG geometry blob + WKB) and tile matrix sets, read through the
//! pure-Rust SQLite reader in [`crate::sqlite`].

use crate::model::{Crs, Feat, Field, Layer};
use crate::sqlite::{Db, Table, Val};
use formats::FmtError;
use geo_types::{
    Coord, Geometry, LineString, MultiLineString, MultiPoint, MultiPolygon, Point, Polygon,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::Path;

fn perr(s: impl Into<String>) -> FmtError {
    FmtError::Parse(format!("geopackage: {}", s.into()))
}

pub struct Gpkg {
    db: Db,
    tables: HashMap<String, Table>,
    pub contents: Vec<Content>,
    srs: HashMap<i64, Srs>,
    geom_cols: HashMap<String, GeomCol>,
    pub wal: bool,
}

#[derive(Debug, Clone)]
pub struct Content {
    pub table: String,
    pub data_type: String,
    pub identifier: Option<String>,
    pub description: Option<String>,
    pub bounds: Option<[f64; 4]>,
    pub srs_id: Option<i64>,
}

#[derive(Debug, Clone)]
struct Srs {
    name: String,
    org: String,
    code: i64,
    definition: String,
}

#[derive(Debug, Clone)]
struct GeomCol {
    column: String,
    type_name: String,
    srs_id: i64,
    z: i64,
    m: i64,
}

fn get<'a>(t: &Table, row: &'a [Val], col: &str) -> &'a Val {
    t.columns
        .iter()
        .position(|c| c.eq_ignore_ascii_case(col))
        .and_then(|i| row.get(i))
        .unwrap_or(&Val::Null)
}

impl Gpkg {
    pub fn open(path: &Path) -> Result<Self, FmtError> {
        let db = Db::open(path)?;
        let tables = db.tables()?;
        let ct = tables
            .get("gpkg_contents")
            .ok_or_else(|| perr("no gpkg_contents table: not a GeoPackage"))?;
        let mut contents = Vec::new();
        db.rows(ct, usize::MAX, &mut |_, r| {
            let s = |c: &str| get(ct, &r, c).as_str().map(String::from);
            let f = |c: &str| get(ct, &r, c).as_f64();
            let bounds = match (f("min_x"), f("min_y"), f("max_x"), f("max_y")) {
                (Some(a), Some(b), Some(c), Some(d)) => Some([a, b, c, d]),
                _ => None,
            };
            contents.push(Content {
                table: s("table_name").unwrap_or_default(),
                data_type: s("data_type").unwrap_or_default(),
                identifier: s("identifier"),
                description: s("description").filter(|d| !d.is_empty()),
                bounds,
                srs_id: get(ct, &r, "srs_id").as_i64(),
            });
            Ok(())
        })?;
        let mut srs = HashMap::new();
        if let Some(st) = tables.get("gpkg_spatial_ref_sys") {
            db.rows(st, usize::MAX, &mut |_, r| {
                if let Some(id) = get(st, &r, "srs_id").as_i64() {
                    srs.insert(
                        id,
                        Srs {
                            name: get(st, &r, "srs_name").as_str().unwrap_or("").into(),
                            org: get(st, &r, "organization").as_str().unwrap_or("").into(),
                            code: get(st, &r, "organization_coordsys_id")
                                .as_i64()
                                .unwrap_or(-1),
                            definition: get(st, &r, "definition").as_str().unwrap_or("").into(),
                        },
                    );
                }
                Ok(())
            })?;
        }
        let mut geom_cols = HashMap::new();
        if let Some(gt) = tables.get("gpkg_geometry_columns") {
            db.rows(gt, usize::MAX, &mut |_, r| {
                if let Some(t) = get(gt, &r, "table_name").as_str() {
                    geom_cols.insert(
                        t.to_string(),
                        GeomCol {
                            column: get(gt, &r, "column_name").as_str().unwrap_or("geom").into(),
                            type_name: get(gt, &r, "geometry_type_name")
                                .as_str()
                                .unwrap_or("GEOMETRY")
                                .into(),
                            srs_id: get(gt, &r, "srs_id").as_i64().unwrap_or(0),
                            z: get(gt, &r, "z").as_i64().unwrap_or(0),
                            m: get(gt, &r, "m").as_i64().unwrap_or(0),
                        },
                    );
                }
                Ok(())
            })?;
        }
        Ok(Self {
            db,
            tables,
            contents,
            srs,
            geom_cols,
            wal: Db::has_wal(path),
        })
    }

    fn crs(&self, srs_id: i64) -> Crs {
        let Some(s) = self.srs.get(&srs_id) else {
            return Crs::unknown();
        };
        if s.org.eq_ignore_ascii_case("EPSG") && s.code > 0 {
            let mut c = Crs::parse(&format!("EPSG:{}", s.code), "gpkg_spatial_ref_sys");
            if c.def.is_none() || proj_wkt::parse_crs(c.def.as_deref().unwrap_or("")).is_err() {
                c = Crs::parse(&s.definition, "gpkg_spatial_ref_sys");
            }
            if c.name.starts_with("EPSG:") && !s.name.is_empty() {
                c.name = s.name.clone();
            }
            return c;
        }
        if s.definition.trim().is_empty() || s.definition.trim().eq_ignore_ascii_case("undefined") {
            return Crs {
                name: s.name.clone(),
                ..Crs::unknown()
            };
        }
        Crs::parse(&s.definition, "gpkg_spatial_ref_sys")
    }

    pub fn feature_tables(&self) -> Vec<&Content> {
        self.contents
            .iter()
            .filter(|c| c.data_type == "features")
            .collect()
    }

    /// Read one feature table (default: the first in gpkg_contents).
    pub fn layer(&self, name: Option<&str>) -> Result<Layer, FmtError> {
        let feats = self.feature_tables();
        let c = match name {
            Some(n) => feats
                .iter()
                .find(|c| c.table == n)
                .copied()
                .ok_or_else(|| {
                    FmtError::Args(format!(
                        "no feature table {n:?}; feature tables: {}",
                        feats
                            .iter()
                            .map(|c| c.table.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                })?,
            None => feats.first().copied().ok_or_else(|| {
                FmtError::Args(
                    "this GeoPackage has no feature tables (tiles/attributes only); see inspect"
                        .into(),
                )
            })?,
        };
        let t = self.tables.get(&c.table).ok_or_else(|| {
            perr(format!(
                "table {} listed in gpkg_contents is missing",
                c.table
            ))
        })?;
        let gc = self.geom_cols.get(&c.table);
        let gcol = gc
            .map(|g| g.column.clone())
            .unwrap_or_else(|| "geom".into());
        let gi = t.columns.iter().position(|x| x.eq_ignore_ascii_case(&gcol));
        let fields: Vec<(usize, Field)> = t
            .columns
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != gi && Some(*i) != t.rowid_col)
            .map(|(i, name)| {
                let ty = t.types[i].to_ascii_uppercase();
                let kind = if ty.contains("INT") {
                    "integer"
                } else if ty.contains("REAL")
                    || ty.contains("DOUBLE")
                    || ty.contains("FLOAT")
                    || ty.contains("NUMERIC")
                {
                    "number"
                } else if ty == "BOOLEAN" {
                    "boolean"
                } else if ty.starts_with("DATE") {
                    "date"
                } else if ty == "BLOB" {
                    "object"
                } else {
                    "string"
                };
                (
                    i,
                    Field {
                        name: name.clone(),
                        ty: kind.into(),
                        declared: Some(t.types[i].clone()),
                    },
                )
            })
            .collect();
        let mut out = Vec::new();
        let mut bad = 0usize;
        self.db.rows(t, usize::MAX, &mut |rowid, r| {
            let mut props = Map::new();
            for (i, f) in &fields {
                let v = match &r[*i] {
                    Val::Null => Value::Null,
                    Val::Int(x) if f.ty == "boolean" => Value::Bool(*x != 0),
                    Val::Int(x) => json!(x),
                    Val::Real(x) => json!(x),
                    Val::Text(s) => json!(s),
                    Val::Blob(b) => json!(format!("<blob {} bytes>", b.len())),
                };
                props.insert(f.name.clone(), v);
            }
            let geom = match gi.map(|i| &r[i]) {
                Some(Val::Blob(b)) => match parse_gpkg_blob(b) {
                    Ok(g) => g,
                    Err(_) => {
                        bad += 1;
                        None
                    }
                },
                _ => None,
            };
            let id = t
                .rowid_col
                .map(|i| r[i].as_i64().unwrap_or(rowid))
                .unwrap_or(rowid);
            out.push(Feat {
                id: Some(id.to_string()),
                geom,
                props,
            });
            Ok(())
        })?;
        let srs_id = gc.map(|g| g.srs_id).or(c.srs_id).unwrap_or(0);
        let mut extra = Map::new();
        extra.insert("table".into(), json!(c.table));
        if let Some(d) = &c.description {
            extra.insert("description".into(), json!(d));
        }
        if let Some(g) = gc {
            extra.insert("geometry_column".into(), json!({"name": g.column, "type": g.type_name, "srs_id": g.srs_id, "z": g.z, "m": g.m}));
        }
        if let Some(b) = c.bounds {
            extra.insert("contents_bounds".into(), json!(b));
        }
        if bad > 0 {
            extra.insert("unreadable_geometries".into(), json!(bad));
        }
        if self.wal {
            extra.insert(
                "warning".into(),
                json!("a -wal file is present; uncheckpointed changes are not read"),
            );
        }
        Ok(Layer {
            name: c.table.clone(),
            crs: self.crs(srs_id),
            fields: fields.into_iter().map(|x| x.1).collect(),
            feats: out,
            extra,
        })
    }

    /// Everything in gpkg_contents, with tile matrix sets and per-zoom tile counts.
    pub fn overview(&self) -> Result<Value, FmtError> {
        let mut layers = Vec::new();
        let mut tiles = Vec::new();
        for c in &self.contents {
            let t = self.tables.get(&c.table);
            match c.data_type.as_str() {
                "tiles" | "2d-gridded-coverage" => tiles.push(self.tile_set(c)?),
                _ => {
                    let mut rows = 0usize;
                    if let Some(t) = t {
                        self.db.scan(t.root, &mut |_, _| {
                            rows += 1;
                            Ok(true)
                        })?;
                    }
                    let gc = self.geom_cols.get(&c.table);
                    layers.push(json!({
                        "table": c.table,
                        "data_type": c.data_type,
                        "identifier": c.identifier,
                        "rows": rows,
                        "geometry_type": gc.map(|g| g.type_name.clone()),
                        "srs": c.srs_id.map(|s| self.crs(s).name),
                        "bounds": c.bounds,
                    }));
                }
            }
        }
        Ok(json!({"contents": layers, "tile_sets": tiles}))
    }

    fn tile_set(&self, c: &Content) -> Result<Value, FmtError> {
        let mut set = json!({"table": c.table, "data_type": c.data_type, "srs": c.srs_id.map(|s| self.crs(s).name)});
        if let Some(ms) = self.tables.get("gpkg_tile_matrix_set") {
            self.db.rows(ms, usize::MAX, &mut |_, r| {
                if get(ms, &r, "table_name").as_str() == Some(&c.table) {
                    set["bounds"] = json!([
                        get(ms, &r, "min_x").as_f64(),
                        get(ms, &r, "min_y").as_f64(),
                        get(ms, &r, "max_x").as_f64(),
                        get(ms, &r, "max_y").as_f64()
                    ]);
                    set["srs_id"] = json!(get(ms, &r, "srs_id").as_i64());
                }
                Ok(())
            })?;
        }
        let mut counts: HashMap<i64, usize> = HashMap::new();
        if let Some(t) = self.tables.get(&c.table) {
            let zi = t
                .columns
                .iter()
                .position(|x| x.eq_ignore_ascii_case("zoom_level"));
            self.db.rows(t, usize::MAX, &mut |_, r| {
                if let Some(z) = zi.and_then(|i| r[i].as_i64()) {
                    *counts.entry(z).or_default() += 1;
                }
                Ok(())
            })?;
        }
        let mut levels = Vec::new();
        if let Some(tm) = self.tables.get("gpkg_tile_matrix") {
            self.db.rows(tm, usize::MAX, &mut |_, r| {
                if get(tm, &r, "table_name").as_str() == Some(&c.table) {
                    let z = get(tm, &r, "zoom_level").as_i64().unwrap_or(0);
                    levels.push(json!({
                        "zoom_level": z,
                        "matrix": [get(tm, &r, "matrix_width").as_i64(), get(tm, &r, "matrix_height").as_i64()],
                        "tile_px": [get(tm, &r, "tile_width").as_i64(), get(tm, &r, "tile_height").as_i64()],
                        "pixel_size": [get(tm, &r, "pixel_x_size").as_f64(), get(tm, &r, "pixel_y_size").as_f64()],
                        "tiles_stored": counts.get(&z).copied().unwrap_or(0),
                    }));
                }
                Ok(())
            })?;
        }
        levels.sort_by_key(|l| l["zoom_level"].as_i64());
        set["zoom_levels"] = json!(levels);
        Ok(set)
    }
}

// ---------------------------------------------------------------- geometry blobs

/// GeoPackage binary geometry: "GP", version, flags, srs_id, optional envelope, then WKB. `None` = empty.
pub fn parse_gpkg_blob(b: &[u8]) -> Result<Option<Geometry<f64>>, FmtError> {
    if b.len() < 8 || &b[..2] != b"GP" {
        // Plain WKB (some writers skip the header).
        return wkb(b, 0).map(|(g, _)| g);
    }
    let flags = b[3];
    if flags & 0x10 != 0 {
        return Ok(None);
    }
    let env = match (flags >> 1) & 0x07 {
        0 => 0,
        1 => 32,
        2 | 3 => 48,
        4 => 64,
        e => return Err(perr(format!("bad envelope code {e}"))),
    };
    wkb(b, 8 + env).map(|(g, _)| g)
}

struct Rd<'a> {
    b: &'a [u8],
    i: usize,
    le: bool,
}

impl Rd<'_> {
    fn u32(&mut self) -> Result<u32, FmtError> {
        let s: [u8; 4] = self
            .b
            .get(self.i..self.i + 4)
            .ok_or_else(|| perr("WKB truncated"))?
            .try_into()
            .expect("4 bytes");
        self.i += 4;
        Ok(if self.le {
            u32::from_le_bytes(s)
        } else {
            u32::from_be_bytes(s)
        })
    }
    fn f64(&mut self) -> Result<f64, FmtError> {
        let s: [u8; 8] = self
            .b
            .get(self.i..self.i + 8)
            .ok_or_else(|| perr("WKB truncated"))?
            .try_into()
            .expect("8 bytes");
        self.i += 8;
        Ok(if self.le {
            f64::from_le_bytes(s)
        } else {
            f64::from_be_bytes(s)
        })
    }
    fn coord(&mut self, dims: usize) -> Result<Coord<f64>, FmtError> {
        let x = self.f64()?;
        let y = self.f64()?;
        for _ in 2..dims {
            self.f64()?;
        }
        Ok(Coord { x, y })
    }
    fn coords(&mut self, dims: usize) -> Result<Vec<Coord<f64>>, FmtError> {
        let n = self.u32()? as usize;
        if n > self.b.len() / 16 {
            return Err(perr("WKB point count exceeds blob size"));
        }
        (0..n).map(|_| self.coord(dims)).collect()
    }
}

/// Parse ISO / EWKB WKB at `at`; returns the geometry (`None` when empty) and the end offset. 2D (Z/M dropped).
pub fn wkb(b: &[u8], at: usize) -> Result<(Option<Geometry<f64>>, usize), FmtError> {
    let le = match b.get(at) {
        Some(1) => true,
        Some(0) => false,
        _ => return Err(perr("bad WKB byte order")),
    };
    let mut r = Rd { b, i: at + 1, le };
    let raw = r.u32()?;
    let (mut z, mut m) = (raw & 0x8000_0000 != 0, raw & 0x4000_0000 != 0);
    if raw & 0x2000_0000 != 0 {
        r.u32()?; // EWKB SRID
    }
    let code = raw & 0x0fff_ffff;
    let base = code % 1000;
    match code / 1000 {
        1 => z = true,
        2 => m = true,
        3 => {
            z = true;
            m = true
        }
        _ => {}
    }
    let dims = 2 + z as usize + m as usize;
    let g: Option<Geometry<f64>> = match base {
        1 => {
            let c = r.coord(dims)?;
            (!(c.x.is_nan() && c.y.is_nan())).then_some(Geometry::Point(Point(c)))
        }
        2 => {
            let cs = r.coords(dims)?;
            (!cs.is_empty()).then_some(Geometry::LineString(LineString(cs)))
        }
        3 => {
            let nr = r.u32()? as usize;
            let mut rings = Vec::with_capacity(nr.min(1 << 16));
            for _ in 0..nr {
                rings.push(LineString(r.coords(dims)?));
            }
            if rings.is_empty() {
                None
            } else {
                let ext = rings.remove(0);
                Some(Geometry::Polygon(Polygon::new(ext, rings)))
            }
        }
        4..=7 => {
            let n = r.u32()? as usize;
            let mut parts = Vec::with_capacity(n.min(1 << 16));
            for _ in 0..n {
                let (g, end) = wkb(b, r.i)?;
                r.i = end;
                if let Some(g) = g {
                    parts.push(g);
                }
            }
            if parts.is_empty() {
                None
            } else {
                Some(match base {
                    4 => Geometry::MultiPoint(MultiPoint(
                        parts
                            .into_iter()
                            .filter_map(|g| {
                                if let Geometry::Point(p) = g {
                                    Some(p)
                                } else {
                                    None
                                }
                            })
                            .collect(),
                    )),
                    5 => Geometry::MultiLineString(MultiLineString(
                        parts
                            .into_iter()
                            .filter_map(|g| {
                                if let Geometry::LineString(l) = g {
                                    Some(l)
                                } else {
                                    None
                                }
                            })
                            .collect(),
                    )),
                    6 => Geometry::MultiPolygon(MultiPolygon(
                        parts
                            .into_iter()
                            .filter_map(|g| {
                                if let Geometry::Polygon(p) = g {
                                    Some(p)
                                } else {
                                    None
                                }
                            })
                            .collect(),
                    )),
                    _ => Geometry::GeometryCollection(geo_types::GeometryCollection(parts)),
                })
            }
        }
        t => {
            return Err(FmtError::Unsupported(format!(
                "WKB geometry type {t} (curves are not supported)"
            )));
        }
    };
    Ok((g, r.i))
}
