//! The vector formats (GeoJSON, Shapefile, KML/KMZ) and their ops over the common model.

use crate::geoops::{
    Filter, Reproj, centroid, coords_to_native, distance, effective_crs, layer_bounds,
    looks_geographic, rect_json, reproject_layer,
};
use crate::io;
use crate::map::{self, Display, LegendItem, MapSpec, Styled};
use crate::model::{
    Crs, Feat, Field, Layer, geom_family, geom_type, json_type, to_wkt, value_text,
};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use geo::BoundingRect;
use geo_types::{Coord, Geometry, Point, Rect};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    GeoJson,
    Shapefile,
    Kml,
    GeoPackage,
}

const VOPS: &[Op] = &[
    Op::Inspect,
    Op::Query,
    Op::Render,
    Op::Convert,
    Op::Diff,
    Op::Edit,
];

pub static GEOJSON: FormatInfo = FormatInfo {
    id: "geojson",
    name: "GeoJSON (RFC 7946)",
    family: "gis",
    extensions: &["geojson", "json"],
    used_for: "Vector features (points, lines, polygons) with properties in WGS84: web maps, open data, GIS interchange.",
    ops: VOPS,
    convert_to: &["shp", "kml", "kmz", "csv", "geojson", "png", "svg"],
};

pub static SHAPEFILE: FormatInfo = FormatInfo {
    id: "shapefile",
    name: "Esri Shapefile (.shp + .shx/.dbf/.prj/.cpg)",
    family: "gis",
    extensions: &["shp", "dbf", "shx"],
    used_for: "Classic GIS vector layer: one geometry type plus a dBASE attribute table and a .prj CRS.",
    ops: VOPS,
    convert_to: &["geojson", "kml", "kmz", "csv", "shp", "png", "svg"],
};

pub static KML: FormatInfo = FormatInfo {
    id: "kml",
    name: "KML / KMZ (Google Earth)",
    family: "gis",
    extensions: &["kml", "kmz"],
    used_for: "Placemarks, paths and polygons with folders and styles for Google Earth / Maps; KMZ is zipped KML.",
    ops: VOPS,
    convert_to: &["geojson", "shp", "csv", "kml", "kmz", "png", "svg"],
};

pub static GEOPACKAGE: FormatInfo = FormatInfo {
    id: "geopackage",
    name: "OGC GeoPackage (.gpkg)",
    family: "gis",
    extensions: &["gpkg"],
    used_for: "SQLite container of vector feature tables and raster tile pyramids: the modern single-file GIS exchange format.",
    ops: &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff],
    convert_to: &["geojson", "shp", "kml", "kmz", "csv", "png", "svg"],
};

pub struct VectorFormat(pub Kind);

/// Read any supported vector file by extension; `args.layer` picks a GeoPackage feature table.
pub fn read_any(path: &Path, args: &Value) -> Result<Layer, FmtError> {
    match crate::ext(path).as_str() {
        "shp" | "dbf" | "shx" | "prj" | "cpg" => io::read_shapefile(path),
        "kml" | "kmz" => io::read_kml(path),
        "geojson" | "json" => io::read_geojson(path),
        "gpkg" => crate::gpkg::Gpkg::open(path)?.layer(args.get("layer").and_then(Value::as_str)),
        e => Err(FmtError::Unsupported(format!(
            "not a vector file this crate reads: .{e}"
        ))),
    }
}

fn name_field(layer: &Layer) -> Option<String> {
    const CANDS: &[&str] = &[
        "name", "NAME", "Name", "NAME_EN", "name_en", "ADMIN", "title", "label", "id",
    ];
    CANDS
        .iter()
        .find(|c| layer.fields.iter().any(|f| f.name == **c))
        .map(|s| s.to_string())
}

fn wgs84_reproj(layer_crs: &Crs) -> Option<Reproj> {
    layer_crs.def.as_ref()?;
    Reproj::new(layer_crs, "EPSG:4326").ok()
}

// ---------------------------------------------------------------- inspect

fn field_stats(layer: &Layer, f: &Field) -> Value {
    let mut non_null = 0usize;
    let mut distinct: BTreeMap<String, usize> = BTreeMap::new();
    let mut samples: Vec<Value> = Vec::new();
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for ft in &layer.feats {
        let Some(v) = ft.props.get(&f.name) else {
            continue;
        };
        if v.is_null() || v.as_str().is_some_and(str::is_empty) {
            continue;
        }
        non_null += 1;
        if let Some(n) = v.as_f64() {
            lo = lo.min(n);
            hi = hi.max(n);
        }
        if distinct.len() < 1000 {
            let t = value_text(v);
            if !distinct.contains_key(&t) && samples.len() < 3 {
                let mut s = v.clone();
                if let Value::String(st) = &mut s
                    && st.len() > 80
                {
                    let cut = (0..=80)
                        .rev()
                        .find(|i| st.is_char_boundary(*i))
                        .unwrap_or(0);
                    st.truncate(cut);
                    st.push('…');
                }
                samples.push(s);
            }
            *distinct.entry(t).or_default() += 1;
        }
    }
    let mut o = json!({"name": f.name, "type": f.ty, "non_null": non_null, "samples": samples});
    if let Some(d) = &f.declared {
        o["declared"] = json!(d);
    }
    o["distinct"] = if distinct.len() >= 1000 {
        json!(">=1000")
    } else {
        json!(distinct.len())
    };
    if lo.is_finite() {
        o["min"] = json!(lo);
        o["max"] = json!(hi);
    }
    o
}

fn inspect_layer(ctx: &Ctx, layer: &Layer) -> OpResult {
    let mut types: BTreeMap<&str, usize> = BTreeMap::new();
    let mut nulls = 0usize;
    for f in &layer.feats {
        match &f.geom {
            Some(g) => *types.entry(geom_type(g)).or_default() += 1,
            None => nulls += 1,
        }
    }
    let crs = effective_crs(layer);
    let bounds = layer_bounds(&layer.feats);
    let wgs = bounds.and_then(|b| wgs84_reproj(&crs).and_then(|r| r.rect(b)));
    let truncated = layer.fields.len() > ctx.max_rows;
    let fields: Vec<Value> = layer
        .fields
        .iter()
        .take(ctx.max_rows)
        .map(|f| field_stats(layer, f))
        .collect();
    let nf = name_field(layer);
    let sample: Vec<Value> = layer
        .feats
        .iter()
        .take(3)
        .enumerate()
        .map(|(i, f)| {
            let props: Map<String, Value> = f.props.iter().take(12).map(|(k, v)| (k.clone(), v.clone())).collect();
            json!({"index": i, "id": f.id, "geometry": f.geom.as_ref().map(geom_type), "properties": props})
        })
        .collect();
    let mut summary = json!({
        "layer": layer.name,
        "feature_count": layer.feats.len(),
        "geometry_types": types,
        "null_geometries": nulls,
        "crs": crs.summary(),
        "bbox_native": bounds.map(|b| rect_json(&b)),
        "bbox_wgs84": wgs.map(|b| rect_json(&b)),
        "field_count": layer.fields.len(),
        "fields": fields,
        "name_field": nf,
        "sample_features": sample,
    });
    for (k, v) in &layer.extra {
        summary[k] = v.clone();
    }
    OpResult {
        summary,
        outputs: vec![],
        truncated,
    }
}

// ---------------------------------------------------------------- query

fn row_for(
    layer: &Layer,
    i: usize,
    f: &Feat,
    to_wgs: Option<&Reproj>,
    fields: Option<&[String]>,
    include_wkt: bool,
) -> Value {
    let mut props = Map::new();
    match fields {
        Some(list) => {
            for k in list {
                props.insert(k.clone(), f.props.get(k).cloned().unwrap_or(Value::Null));
            }
        }
        None => props = f.props.clone(),
    }
    let c = f.geom.as_ref().and_then(centroid);
    let mut row = json!({
        "index": i,
        "id": f.id,
        "geometry_type": f.geom.as_ref().map(geom_type),
        "properties": props,
    });
    if let Some(c) = c {
        if let Some(r) = to_wgs
            && let Some((x, y)) = r.pt(c.x(), c.y())
        {
            row["centroid_wgs84"] = json!([round6(x), round6(y)]);
        }
        if !layer.crs.is_wgs84() {
            row["centroid_native"] = json!([c.x(), c.y()]);
        }
    }
    if include_wkt && let Some(g) = &f.geom {
        row["wkt"] = json!(to_wkt(g));
    }
    row
}

fn round6(v: f64) -> f64 {
    (v * 1e6).round() / 1e6
}

fn query_layer(ctx: &Ctx, layer: &Layer, args: &Value) -> Result<OpResult, FmtError> {
    let mut layer = layer.clone();
    layer.crs = effective_crs(&layer);
    let filter = Filter::parse(&layer.crs, args)?;
    let to_wgs = wgs84_reproj(&layer.crs);
    let fields: Option<Vec<String>> = args.get("fields").and_then(Value::as_array).map(|a| {
        a.iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect()
    });
    let include_wkt = args
        .get("include_wkt")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut hits: Vec<(usize, Option<f64>)> = Vec::new();
    for (i, f) in layer.feats.iter().enumerate() {
        if i % 4096 == 0 {
            ctx.check_deadline()?;
        }
        if filter.test(f) {
            hits.push((i, None));
        }
    }
    let mut dist_units = None;
    if let Some(n) = args.get("nearest").filter(|v| !v.is_null()) {
        let p = n
            .get("point")
            .and_then(Value::as_array)
            .ok_or_else(|| FmtError::Args("nearest.point must be [x, y]".into()))?;
        let (x, y) = (
            p.first().and_then(Value::as_f64),
            p.get(1).and_then(Value::as_f64),
        );
        let (Some(x), Some(y)) = (x, y) else {
            return Err(FmtError::Args("nearest.point must be numbers".into()));
        };
        let rp = coords_to_native(&layer.crs, args)?;
        let (x, y) = rp.pt(x, y).ok_or_else(|| {
            FmtError::Args("nearest.point cannot be transformed to the layer CRS".into())
        })?;
        let geographic = layer.crs.is_geographic()
            || (layer.crs.def.is_none()
                && layer_bounds(&layer.feats).is_some_and(|b| looks_geographic(&b)));
        dist_units = Some(if geographic {
            "metres (haversine)"
        } else {
            "CRS units"
        });
        let p = Point::new(x, y);
        for h in &mut hits {
            h.1 = layer.feats[h.0]
                .geom
                .as_ref()
                .and_then(|g| distance(g, &p, geographic));
        }
        hits.retain(|h| h.1.is_some());
        hits.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        let k = n.get("n").and_then(Value::as_u64).unwrap_or(5) as usize;
        hits.truncate(k);
    }
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|l| l as usize)
        .unwrap_or(ctx.max_rows)
        .min(ctx.max_rows);
    let matched = hits.len();
    let rows: Vec<Value> = hits
        .iter()
        .take(limit)
        .map(|(i, d)| {
            let mut r = row_for(
                &layer,
                *i,
                &layer.feats[*i],
                to_wgs.as_ref(),
                fields.as_deref(),
                include_wkt,
            );
            if let Some(d) = d {
                r["distance"] = json!((d * 1000.0).round() / 1000.0);
            }
            r
        })
        .collect();
    let mut outputs = vec![];
    if matched > 50 || args.get("csv").and_then(Value::as_bool) == Some(true) {
        let sub = Layer {
            feats: hits.iter().map(|(i, _)| layer.feats[*i].clone()).collect(),
            ..layer.clone()
        };
        let p = ctx.out_path(&format!("{}-query", layer.name), "csv");
        io::write_csv(&sub, &p)?;
        outputs.push(Output::file(p));
    }
    Ok(OpResult {
        summary: json!({
            "layer": layer.name,
            "feature_count": layer.feats.len(),
            "matched": matched,
            "returned": rows.len(),
            "distance_units": dist_units,
            "crs": layer.crs.name,
            "rows": rows,
        }),
        outputs,
        truncated: matched > rows.len(),
    })
}

// ---------------------------------------------------------------- render

fn default_style(fam: u8) -> (&'static str, &'static str, f64) {
    match fam {
        0 => ("#d7301f", "#ffffff", 1.0),
        1 => ("none", "#2b6cb0", 1.8),
        _ => ("#b8d3a8", "#4a6b47", 0.6),
    }
}

/// Clamp latitudes for Web Mercator.
fn clamp_lat(g: &Geometry<f64>) -> Geometry<f64> {
    use geo::MapCoords;
    g.map_coords(|c| Coord {
        x: c.x.clamp(-180.0, 180.0),
        y: c.y.clamp(-85.0, 85.0),
    })
}

/// Features → display plane.
fn to_display(layer: &Layer, display: Display) -> Result<Vec<Option<Geometry<f64>>>, FmtError> {
    let fwd = display.forward(&layer.crs)?;
    let pre =
        display == Display::WebMercator && (layer.crs.is_geographic() || layer.crs.def.is_none());
    layer
        .feats
        .iter()
        .map(|f| match &f.geom {
            None => Ok(None),
            Some(g) => {
                let g = if pre { clamp_lat(g) } else { g.clone() };
                fwd.geom(&g).map(Some)
            }
        })
        .collect()
}

fn extent_arg(
    args: &Value,
    layer_crs: &Crs,
    display: Display,
) -> Result<Option<Rect<f64>>, FmtError> {
    let Some(e) = args.get("extent").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let a: Vec<f64> = e
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default();
    if a.len() != 4 {
        return Err(FmtError::Args(
            "extent must be [minx, miny, maxx, maxy]".into(),
        ));
    }
    let r = Rect::new(Coord { x: a[0], y: a[1] }, Coord { x: a[2], y: a[3] });
    let c = args
        .get("coords")
        .and_then(Value::as_str)
        .unwrap_or("wgs84");
    let from = if c.eq_ignore_ascii_case("native") {
        layer_crs.clone()
    } else if c.eq_ignore_ascii_case("wgs84") {
        Crs::wgs84("args")
    } else {
        Crs::parse(c, "args")
    };
    let to = match display {
        Display::WebMercator => "EPSG:3857".to_string(),
        Display::Wgs84 => "EPSG:4326".to_string(),
        Display::Native => match &layer_crs.def {
            Some(d) => d.clone(),
            None => return Ok(Some(r)),
        },
    };
    Ok(Reproj::new(&from, &to)?.rect(r))
}

fn union(a: Option<Rect<f64>>, b: Option<Rect<f64>>) -> Option<Rect<f64>> {
    match (a, b) {
        (Some(a), Some(b)) => Some(Rect::new(
            Coord {
                x: a.min().x.min(b.min().x),
                y: a.min().y.min(b.min().y),
            },
            Coord {
                x: a.max().x.max(b.max().x),
                y: a.max().y.max(b.max().y),
            },
        )),
        (a, b) => a.or(b),
    }
}

fn bounds_of(gs: &[Option<Geometry<f64>>]) -> Option<Rect<f64>> {
    gs.iter()
        .flatten()
        .filter_map(|g| g.bounding_rect())
        .fold(None, |acc, b| union(acc, Some(b)))
}

pub struct Drawn {
    pub png: std::path::PathBuf,
    pub svg: std::path::PathBuf,
}

fn finish_map(
    ctx: &Ctx,
    stem: &str,
    spec: &MapSpec,
    styled: &[Styled],
    crs: &Crs,
    display: Display,
    width: u32,
) -> Result<Drawn, FmtError> {
    let tw = display.to_wgs84(crs);
    let fw = display.from_wgs84(crs);
    let svg = map::map_svg(spec, styled, tw.as_ref(), fw.as_ref());
    let svg_p = ctx.out_path(stem, "svg");
    std::fs::write(&svg_p, &svg)?;
    let png_p = ctx.out_path(stem, "png");
    formats::render::svg_to_png(&svg, &png_p, width)?;
    Ok(Drawn {
        png: png_p,
        svg: svg_p,
    })
}

fn render_layer(ctx: &Ctx, layer: &Layer, args: &Value) -> Result<OpResult, FmtError> {
    let mut layer = layer.clone();
    layer.crs = effective_crs(&layer);
    let filter = Filter::parse(&layer.crs, args)?;
    if !filter.is_empty() {
        layer.feats.retain(|f| filter.test(f));
    }
    let display = Display::parse(args.get("projection").and_then(Value::as_str), &layer.crs)?;
    let geoms = to_display(&layer, display)?;
    let width = args
        .get("width")
        .and_then(Value::as_u64)
        .unwrap_or(1600)
        .clamp(200, 8000) as u32;
    let label_by = args.get("label_by").and_then(Value::as_str);
    let color_by = args.get("color_by").and_then(Value::as_str);
    if let Some(c) = color_by
        && !layer.fields.iter().any(|f| f.name == c)
    {
        return Err(FmtError::Args(format!(
            "color_by field {c:?} not found; fields: {}",
            layer
                .fields
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let mut fam_counts = [0usize; 4];
    for g in geoms.iter().flatten() {
        fam_counts[geom_family(g) as usize] += 1;
    }
    let dominant_fam = (0..3).max_by_key(|&i| fam_counts[i]).unwrap_or(2) as u8;
    // Colour assignment.
    let mut legend = Vec::new();
    let mut colorbar = None;
    let mut colors: Vec<Option<String>> = vec![None; layer.feats.len()];
    if let Some(cb) = color_by {
        let vals: Vec<&Value> = layer
            .feats
            .iter()
            .map(|f| f.props.get(cb).unwrap_or(&Value::Null))
            .collect();
        let numeric = vals
            .iter()
            .filter(|v| !v.is_null())
            .all(|v| matches!(json_type(v), "integer" | "number"));
        let distinct: std::collections::BTreeSet<String> = vals
            .iter()
            .filter(|v| !v.is_null())
            .map(|v| value_text(v))
            .collect();
        if numeric && distinct.len() > 12 {
            // Colour by rank (quantiles) so skewed data such as populations still spreads over the ramp.
            let mut nums: Vec<f64> = vals.iter().filter_map(|v| v.as_f64()).collect();
            nums.sort_by(f64::total_cmp);
            let (lo, hi) = (nums[0], nums[nums.len() - 1]);
            let denom = (nums.len() - 1).max(1) as f64;
            for (i, v) in vals.iter().enumerate() {
                colors[i] = v
                    .as_f64()
                    .map(|x| map::ramp(nums.partition_point(|n| *n < x) as f64 / denom));
            }
            let median = nums[nums.len() / 2];
            colorbar = Some((
                format!("{cb} · quantile scale, median {}", map::fmt_num(median)),
                lo,
                hi,
                (0..=10).map(|i| map::ramp(i as f64 / 10.0)).collect(),
            ));
        } else {
            let mut freq: HashMap<String, usize> = HashMap::new();
            for v in vals.iter().filter(|v| !v.is_null()) {
                *freq.entry(value_text(v)).or_default() += 1;
            }
            let mut cats: Vec<(String, usize)> = freq.into_iter().collect();
            cats.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            let top: Vec<String> = cats.iter().take(11).map(|c| c.0.clone()).collect();
            if numeric {
                // Few distinct numbers: keep numeric order in the legend.
            }
            let mut top_sorted = top.clone();
            if numeric {
                top_sorted.sort_by(|a, b| {
                    a.parse::<f64>()
                        .unwrap_or(0.0)
                        .partial_cmp(&b.parse::<f64>().unwrap_or(0.0))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            }
            for (k, c) in top_sorted.iter().enumerate() {
                let n = cats.iter().find(|x| &x.0 == c).map(|x| x.1).unwrap_or(0);
                legend.push(LegendItem {
                    color: map::PALETTE[k % map::PALETTE.len()].into(),
                    kind: dominant_fam,
                    label: format!("{c} ({n})"),
                });
            }
            let other = cats.len() > top.len();
            if other {
                let n: usize = cats.iter().skip(11).map(|c| c.1).sum();
                legend.push(LegendItem {
                    color: "#a0aec0".into(),
                    kind: dominant_fam,
                    label: format!("other ({n})"),
                });
            }
            for (i, v) in vals.iter().enumerate() {
                if v.is_null() {
                    continue;
                }
                let t = value_text(v);
                colors[i] = Some(match top_sorted.iter().position(|c| *c == t) {
                    Some(k) => map::PALETTE[k % map::PALETTE.len()].to_string(),
                    None => "#a0aec0".into(),
                });
            }
        }
    } else {
        for (fam, label) in [(2u8, "polygons"), (1, "lines"), (0, "points")] {
            if fam_counts[fam as usize] > 0 {
                let (fill, stroke, _) = default_style(fam);
                legend.push(LegendItem {
                    color: if fam == 1 { stroke.into() } else { fill.into() },
                    kind: fam,
                    label: format!("{} {label}", fam_counts[fam as usize]),
                });
            }
        }
    }
    let mut styled = Vec::new();
    for (i, g) in geoms.into_iter().enumerate() {
        let Some(g) = g else { continue };
        let fam = geom_family(&g).min(2);
        let (fill, stroke, sw) = default_style(fam);
        let (fill, stroke) = match (&colors[i], fam) {
            (Some(c), 0) => (c.clone(), "#ffffff".to_string()),
            (Some(c), 1) => ("none".into(), c.clone()),
            (Some(c), _) => (c.clone(), "#4a5568".into()),
            (None, _) if color_by.is_some() && fam != 1 => ("#e2e8f0".into(), stroke.to_string()),
            (None, _) => (fill.to_string(), stroke.to_string()),
        };
        let label = label_by
            .and_then(|l| layer.feats[i].props.get(l))
            .filter(|v| !v.is_null())
            .map(value_text);
        styled.push(Styled {
            geom: g,
            fill,
            stroke,
            stroke_width: sw,
            opacity: if fam == 2 { 0.9 } else { 1.0 },
            label,
        });
    }
    let ext = match extent_arg(args, &layer.crs, display)? {
        Some(e) => e,
        None => {
            let mut e = styled
                .iter()
                .filter_map(|s| s.geom.bounding_rect())
                .fold(None, |a, b| union(a, Some(b)))
                .ok_or_else(|| {
                    FmtError::Args(
                        "nothing to draw: no feature has a geometry (after filters)".into(),
                    )
                })?;
            if display == Display::WebMercator
                && e.max().y > -12_000_000.0
                && e.min().y < 12_000_000.0
            {
                // Keep polar areas (Antarctica at ±85°) from dominating world maps: clip the view to ±80°.
                const Y80: f64 = 15_538_711.1;
                e = Rect::new(
                    Coord {
                        x: e.min().x,
                        y: e.min().y.max(-Y80),
                    },
                    Coord {
                        x: e.max().x,
                        y: e.max().y.min(Y80),
                    },
                );
            }
            e
        }
    };
    let (extent, _, _) = map::fit_extent(ext, 0.04);
    let title = args
        .get("title")
        .and_then(Value::as_str)
        .map(String::from)
        .unwrap_or_else(|| layer.name.clone());
    let spec = MapSpec {
        title,
        subtitle: format!(
            "{} features · {} · drawn in {}",
            styled.len(),
            layer.crs.name,
            display.name(&layer.crs)
        ),
        extent,
        legend_title: color_by.map(String::from),
        legend,
        graticule: args
            .get("graticule")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        image: None,
        colorbar,
    };
    let d = finish_map(
        ctx,
        &format!("{}-map", layer.name),
        &spec,
        &styled,
        &layer.crs,
        display,
        width,
    )?;
    Ok(OpResult {
        summary: json!({
            "layer": layer.name,
            "features_drawn": styled.len(),
            "projection": display.name(&layer.crs),
            "extent_display": rect_json(&extent),
            "color_by": color_by,
            "width_px": width,
        }),
        outputs: vec![Output::file(d.png), Output::file(d.svg)],
        truncated: false,
    })
}

// ---------------------------------------------------------------- convert

fn convert_layer(
    ctx: &Ctx,
    path: &Path,
    layer: &Layer,
    to: &str,
    args: &Value,
) -> Result<OpResult, FmtError> {
    let to = to.trim_start_matches('.').to_ascii_lowercase();
    if to == "png" || to == "svg" {
        return render_layer(ctx, layer, args);
    }
    let mut layer = layer.clone();
    layer.crs = effective_crs(&layer);
    let mut reprojected = None;
    if let Some(t) = args.get("to_crs").and_then(Value::as_str) {
        layer = reproject_layer(&layer, t)?;
        reprojected = Some(layer.crs.name.clone());
    }
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out")
        .to_string();
    let mut extra = json!({});
    let out = match to.as_str() {
        "geojson" | "json" => {
            if args.get("to_crs").is_none() && !layer.crs.is_wgs84() && layer.crs.def.is_some() {
                // RFC 7946: GeoJSON is WGS84 lon/lat.
                layer = reproject_layer(&layer, "EPSG:4326")?;
                reprojected = Some(layer.crs.name.clone());
            }
            let p = ctx.out_path(&stem, "geojson");
            io::write_geojson(&layer, &p)?;
            p
        }
        "shp" | "shapefile" => {
            let p = ctx.out_path(&stem, "shp");
            extra = io::write_shapefile(&layer, &p)?;
            p
        }
        "kml" | "kmz" => {
            if !layer.crs.is_wgs84() && layer.crs.def.is_some() {
                layer = reproject_layer(&layer, "EPSG:4326")?;
                reprojected = Some(layer.crs.name.clone());
            }
            let text = io::kml_text(&layer);
            let p = ctx.out_path(&stem, &to);
            if to == "kmz" {
                io::write_kmz(text.as_bytes(), &p)?;
            } else {
                std::fs::write(&p, text)?;
            }
            p
        }
        "csv" => {
            let p = ctx.out_path(&stem, "csv");
            io::write_csv(&layer, &p)?;
            p
        }
        other => {
            return Err(FmtError::Unsupported(format!(
                "convert to {other:?}; supported: geojson, shp, kml, kmz, csv, png, svg"
            )));
        }
    };
    let mut outputs = vec![Output::file(&out)];
    if to == "shp" || to == "shapefile" {
        for e in ["shx", "dbf", "prj", "cpg"] {
            let p = out.with_extension(e);
            if p.exists() {
                outputs.push(Output::file(p));
            }
        }
    }
    Ok(OpResult {
        summary: json!({
            "from": path.display().to_string(),
            "to": to,
            "features": layer.feats.len(),
            "crs": layer.crs.name,
            "reprojected_to": reprojected,
            "details": extra,
            "output": out.display().to_string(),
        }),
        outputs,
        truncated: false,
    })
}

// ---------------------------------------------------------------- diff

fn hash_str(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    h.finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn geom_hash(f: &Feat) -> String {
    hash_str(&f.geom.as_ref().map(to_wkt).unwrap_or_default())
}

fn props_hash(f: &Feat) -> String {
    let sorted: BTreeMap<&String, String> =
        f.props.iter().map(|(k, v)| (k, v.to_string())).collect();
    hash_str(&format!("{sorted:?}"))
}

fn prop_changes(a: &Feat, b: &Feat) -> Map<String, Value> {
    let mut out = Map::new();
    let keys: std::collections::BTreeSet<&String> = a.props.keys().chain(b.props.keys()).collect();
    for k in keys {
        let (va, vb) = (
            a.props.get(k).unwrap_or(&Value::Null),
            b.props.get(k).unwrap_or(&Value::Null),
        );
        if va != vb {
            out.insert(k.clone(), json!({"before": va, "after": vb}));
        }
    }
    out
}

/// The diff key of a feature: the `id_field` property, or the feature id itself for "fid" / "id" / "$id"
/// (GeoPackage fids, GeoJSON ids) when no such property exists.
fn id_value(f: &Feat, idf: &str) -> Option<Value> {
    match f.props.get(idf) {
        Some(v) if !v.is_null() => Some(v.clone()),
        Some(_) => None,
        None if matches!(idf, "fid" | "id" | "$id") => f.id.clone().map(Value::String),
        None => None,
    }
}

fn diff_layers(ctx: &Ctx, a: &Layer, b: &Layer, args: &Value) -> Result<OpResult, FmtError> {
    let mut a = a.clone();
    a.crs = effective_crs(&a);
    let mut b = b.clone();
    b.crs = effective_crs(&b);
    if let (Some(da), Some(db)) = (&a.crs.def, &b.crs.def)
        && da != db
    {
        b = reproject_layer(&b, da)?;
    }
    let id_field = args.get("id_field").and_then(Value::as_str);
    let nf = name_field(&a);
    let label = |f: &Feat| nf.as_ref().and_then(|n| f.props.get(n)).map(value_text);
    // Pairing: (index in a, index in b)
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let mut a_left: Vec<usize> = Vec::new();
    let mut b_used = vec![false; b.feats.len()];
    if let Some(idf) = id_field {
        let mut bmap: HashMap<String, usize> = HashMap::new();
        for (j, f) in b.feats.iter().enumerate() {
            if let Some(v) = id_value(f, idf) {
                bmap.entry(value_text(&v)).or_insert(j);
            }
        }
        for (i, f) in a.feats.iter().enumerate() {
            match id_value(f, idf).and_then(|v| bmap.get(&value_text(&v))) {
                Some(&j) if !b_used[j] => {
                    b_used[j] = true;
                    pairs.push((i, j));
                }
                _ => a_left.push(i),
            }
        }
    } else {
        // Exact matches first, then same geometry, then same properties.
        let keyers: [&dyn Fn(&Feat) -> String; 3] = [
            &|f| format!("{}{}", geom_hash(f), props_hash(f)),
            &geom_hash,
            &props_hash,
        ];
        a_left = (0..a.feats.len()).collect();
        for key in keyers {
            let mut bmap: HashMap<String, Vec<usize>> = HashMap::new();
            for (j, f) in b.feats.iter().enumerate() {
                if !b_used[j] {
                    bmap.entry(key(f)).or_default().push(j);
                }
            }
            let mut still = Vec::new();
            for i in a_left {
                match bmap.get_mut(&key(&a.feats[i])).and_then(|v| {
                    if v.is_empty() {
                        None
                    } else {
                        Some(v.remove(0))
                    }
                }) {
                    Some(j) => {
                        b_used[j] = true;
                        pairs.push((i, j));
                    }
                    None => still.push(i),
                }
            }
            a_left = still;
        }
    }
    ctx.check_deadline()?;
    let key_of = |f: &Feat, i: usize| -> Value {
        match id_field {
            Some(idf) => id_value(f, idf).unwrap_or(Value::Null),
            None => json!(f.id.clone().unwrap_or_else(|| i.to_string())),
        }
    };
    let mut changed = Vec::new();
    let mut a_state = vec![0u8; a.feats.len()]; // 0 same, 1 removed, 2 changed
    let mut b_state = vec![0u8; b.feats.len()]; // 0 same, 3 added, 2 changed
    for &(i, j) in &pairs {
        let (fa, fb) = (&a.feats[i], &b.feats[j]);
        let gchg = geom_hash(fa) != geom_hash(fb);
        let pc = prop_changes(fa, fb);
        if gchg || !pc.is_empty() {
            a_state[i] = 2;
            b_state[j] = 2;
            changed.push(json!({"key": key_of(fa, i), "label": label(fa), "index_before": i, "index_after": j, "geometry_changed": gchg, "properties_changed": pc}));
        }
    }
    let removed: Vec<Value> = a_left
        .iter()
        .map(|&i| {
            a_state[i] = 1;
            json!({"key": key_of(&a.feats[i], i), "label": label(&a.feats[i]), "index_before": i, "geometry_type": a.feats[i].geom.as_ref().map(geom_type)})
        })
        .collect();
    let added: Vec<Value> = (0..b.feats.len())
        .filter(|j| !b_used[*j])
        .map(|j| {
            b_state[j] = 3;
            json!({"key": key_of(&b.feats[j], j), "label": label(&b.feats[j]), "index_after": j, "geometry_type": b.feats[j].geom.as_ref().map(geom_type)})
        })
        .collect();
    let unchanged = pairs.len() - changed.len();
    let schema_added: Vec<&str> = b
        .fields
        .iter()
        .filter(|f| !a.fields.iter().any(|x| x.name == f.name))
        .map(|f| f.name.as_str())
        .collect();
    let schema_removed: Vec<&str> = a
        .fields
        .iter()
        .filter(|f| !b.fields.iter().any(|x| x.name == f.name))
        .map(|f| f.name.as_str())
        .collect();
    let cap = ctx.max_rows;
    let truncated = added.len() > cap || removed.len() > cap || changed.len() > cap;
    // Visuals on a shared extent.
    let mut outputs = vec![];
    if args.get("render").and_then(Value::as_bool).unwrap_or(true) {
        let display = Display::parse(args.get("projection").and_then(Value::as_str), &a.crs)?;
        let ga = to_display(&a, display)?;
        let gb = to_display(&b, display)?;
        if let Some(ext) = union(bounds_of(&ga), bounds_of(&gb)) {
            let (extent, _, _) = map::fit_extent(ext, 0.04);
            let style = |g: Geometry<f64>, st: u8| {
                let fam = geom_family(&g).min(2);
                let (base_fill, base_stroke, sw) = default_style(fam);
                let c = match st {
                    1 => Some("#e53e3e"),
                    2 => Some("#dd6b20"),
                    3 => Some("#38a169"),
                    _ => None,
                };
                let (fill, stroke) = match (c, fam) {
                    (None, 2) => ("#d5dae1".to_string(), "#8a94a6".to_string()),
                    (None, 1) => ("none".into(), "#a0aec0".into()),
                    (None, _) => ("#a0aec0".into(), "#ffffff".into()),
                    (Some(c), 1) => ("none".into(), c.to_string()),
                    (Some(c), 0) => (c.to_string(), "#ffffff".into()),
                    (Some(c), _) => (c.to_string(), "#2d3748".into()),
                };
                let _ = (base_fill, base_stroke);
                Styled {
                    geom: g,
                    fill,
                    stroke,
                    stroke_width: if st > 0 && fam == 1 { 2.6 } else { sw },
                    opacity: 0.95,
                    label: None,
                }
            };
            let mk = |gs: Vec<Option<Geometry<f64>>>, states: &[u8]| -> Vec<Styled> {
                let mut v: Vec<(u8, Styled)> = gs
                    .into_iter()
                    .zip(states)
                    .filter_map(|(g, s)| g.map(|g| (*s, style(g, *s))))
                    .collect();
                v.sort_by_key(|x| x.0 > 0); // changes on top
                v.into_iter().map(|x| x.1).collect()
            };
            let fam = if a
                .feats
                .iter()
                .chain(&b.feats)
                .filter_map(|f| f.geom.as_ref())
                .all(|g| geom_family(g) == 0)
            {
                0
            } else {
                2
            };
            let leg = |items: &[(&str, &str, usize)]| -> Vec<LegendItem> {
                items
                    .iter()
                    .map(|(c, l, n)| LegendItem {
                        color: c.to_string(),
                        kind: fam,
                        label: format!("{l} ({n})"),
                    })
                    .collect()
            };
            let w = args
                .get("width")
                .and_then(Value::as_u64)
                .unwrap_or(1600)
                .clamp(200, 8000) as u32;
            let spec_a = MapSpec {
                title: format!("Before: {}", a.name),
                subtitle: format!("{} features · {}", a.feats.len(), display.name(&a.crs)),
                extent,
                legend_title: Some("Diff".into()),
                legend: leg(&[
                    ("#d5dae1", "unchanged", unchanged),
                    ("#e53e3e", "removed", removed.len()),
                    ("#dd6b20", "changed", changed.len()),
                ]),
                graticule: true,
                image: None,
                colorbar: None,
            };
            let spec_b = MapSpec {
                title: format!("After: {}", b.name),
                subtitle: format!("{} features · {}", b.feats.len(), display.name(&a.crs)),
                legend: leg(&[
                    ("#d5dae1", "unchanged", unchanged),
                    ("#38a169", "added", added.len()),
                    ("#dd6b20", "changed", changed.len()),
                ]),
                ..spec_a.clone_shallow()
            };
            let da = finish_map(
                ctx,
                &format!("{}-before", a.name),
                &spec_a,
                &mk(ga, &a_state),
                &a.crs,
                display,
                w,
            )?;
            let db = finish_map(
                ctx,
                &format!("{}-after", b.name),
                &spec_b,
                &mk(gb, &b_state),
                &a.crs,
                display,
                w,
            )?;
            outputs.push(Output::file(da.png).with_role("before"));
            outputs.push(Output::file(db.png).with_role("after"));
        }
    }
    Ok(OpResult {
        summary: json!({
            "matched_by": id_field.map(|f| format!("field {f}")).unwrap_or_else(|| "geometry + properties hash".into()),
            "before_count": a.feats.len(),
            "after_count": b.feats.len(),
            "added_count": added.len(),
            "removed_count": removed.len(),
            "changed_count": changed.len(),
            "unchanged_count": unchanged,
            "fields_added": schema_added,
            "fields_removed": schema_removed,
            "added": added.into_iter().take(cap).collect::<Vec<_>>(),
            "removed": removed.into_iter().take(cap).collect::<Vec<_>>(),
            "changed": changed.into_iter().take(cap).collect::<Vec<_>>(),
        }),
        outputs,
        truncated,
    })
}

impl MapSpec {
    fn clone_shallow(&self) -> MapSpec {
        MapSpec {
            title: self.title.clone(),
            subtitle: self.subtitle.clone(),
            extent: self.extent,
            legend_title: self.legend_title.clone(),
            legend: vec![],
            graticule: self.graticule,
            image: self.image.clone(),
            colorbar: self.colorbar.clone(),
        }
    }
}

// ---------------------------------------------------------------- edit

fn parse_set(args: &Value) -> Result<Map<String, Value>, FmtError> {
    let set = args
        .get("set")
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| FmtError::Args("edit needs \"set\": {field: value, ...}".into()))?;
    if set.is_empty() {
        return Err(FmtError::Args("\"set\" is empty".into()));
    }
    Ok(set)
}

fn edit_file(ctx: &Ctx, kind: Kind, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let _ = ctx;
    let set = parse_set(args)?;
    let target = formats::edit_target(path, args);
    if kind == Kind::Kml {
        return edit_kml(path, &target, args, &set);
    }
    let mut layer = read_any(path, args)?;
    layer.crs = effective_crs(&layer);
    let filter = Filter::parse(&layer.crs, args)?;
    let mut touched = Vec::new();
    for (i, f) in layer.feats.iter_mut().enumerate() {
        if filter.test(f) {
            for (k, v) in &set {
                f.props.insert(k.clone(), v.clone());
            }
            touched.push(i);
        }
    }
    for (k, v) in &set {
        match layer.fields.iter_mut().find(|f| &f.name == k) {
            Some(f) => {
                let t = json_type(v);
                if f.ty != t && t != "null" && !(f.ty == "number" && t == "integer") {
                    f.ty = if f.ty == "integer" && t == "number" {
                        "number".into()
                    } else {
                        "string".into()
                    };
                }
            }
            None => layer.fields.push(Field {
                name: k.clone(),
                ty: json_type(v).to_string(),
                declared: None,
            }),
        }
    }
    let mut outputs = vec![];
    let mut details = json!({});
    match kind {
        Kind::GeoJson => io::write_geojson(&layer, &target)?,
        Kind::Shapefile => {
            let shp = target.with_extension("shp");
            details = io::write_shapefile(&layer, &shp)?;
            for e in ["shx", "dbf", "prj", "cpg"] {
                if shp.with_extension(e).exists() {
                    outputs.push(Output::file(shp.with_extension(e)));
                }
            }
        }
        Kind::Kml | Kind::GeoPackage => {
            unreachable!("KML handled above; GeoPackage has no edit op")
        }
    }
    outputs.insert(0, Output::file(&target));
    Ok(OpResult {
        summary: json!({
            "matched": touched.len(),
            "set": set,
            "indices": touched.iter().take(ctx.max_rows).collect::<Vec<_>>(),
            "output": target.display().to_string(),
            "details": details,
        }),
        outputs,
        truncated: touched.len() > ctx.max_rows,
    })
}

/// Edit KML in its own tree so styles, folders and everything else survive.
fn edit_kml(
    path: &Path,
    target: &Path,
    args: &Value,
    set: &Map<String, Value>,
) -> Result<OpResult, FmtError> {
    let layer = io::read_kml(path)?;
    let filter = Filter::parse(&layer.crs, args)?;
    let hits: Vec<bool> = layer.feats.iter().map(|f| filter.test(f)).collect();
    let mut tree = io::read_kml_tree(path)?;
    let mut i = 0usize;
    walk_set(&mut tree, &hits, &mut i, set);
    let bytes = io::kml_tree_bytes(&tree)?;
    if crate::ext(target) == "kmz" {
        io::write_kmz(&bytes, target)?;
    } else {
        std::fs::write(target, &bytes)?;
    }
    let idx: Vec<usize> = hits
        .iter()
        .enumerate()
        .filter(|x| *x.1)
        .map(|x| x.0)
        .collect();
    Ok(OpResult {
        summary: json!({"matched": idx.len(), "set": set, "indices": idx, "output": target.display().to_string()}),
        outputs: vec![Output::file(target)],
        truncated: false,
    })
}

fn walk_set(tree: &mut kml::Kml<f64>, hits: &[bool], i: &mut usize, set: &Map<String, Value>) {
    io::walk_placemarks(tree, &mut Vec::new(), &mut |p, _| {
        if hits.get(*i).copied().unwrap_or(false) {
            for (k, v) in set {
                let text = value_text(v);
                match k.as_str() {
                    "name" => p.name = Some(text),
                    "description" => p.description = Some(text),
                    "style_url" => p.style_url = Some(text),
                    _ => set_extended(&mut p.children, k, &text),
                }
            }
        }
        *i += 1;
    });
}

fn set_extended(children: &mut Vec<kml::types::Element>, key: &str, text: &str) {
    use kml::types::Element;
    let ed = match children.iter().position(|c| c.name == "ExtendedData") {
        Some(p) => &mut children[p],
        None => {
            children.push(Element {
                name: "ExtendedData".into(),
                ..Default::default()
            });
            children.last_mut().expect("just pushed")
        }
    };
    // Existing <Data name=key> or <SchemaData><SimpleData name=key>.
    for c in &mut ed.children {
        if c.name == "Data" && c.attrs.get("name").map(String::as_str) == Some(key) {
            match c.children.iter_mut().find(|x| x.name == "value") {
                Some(v) => v.content = Some(text.into()),
                None => c.children.push(Element {
                    name: "value".into(),
                    content: Some(text.into()),
                    ..Default::default()
                }),
            }
            return;
        }
        if c.name == "SchemaData" {
            for s in &mut c.children {
                if s.name == "SimpleData" && s.attrs.get("name").map(String::as_str) == Some(key) {
                    s.content = Some(text.into());
                    return;
                }
            }
        }
    }
    let mut attrs = std::collections::HashMap::new();
    attrs.insert("name".to_string(), key.to_string());
    ed.children.push(Element {
        name: "Data".into(),
        attrs,
        content: None,
        children: vec![Element {
            name: "value".into(),
            content: Some(text.into()),
            ..Default::default()
        }],
    });
}

// ---------------------------------------------------------------- schemas

fn schema(op: Op) -> Value {
    let f = crate::geoops::filter_schema();
    let proj = json!({"type": "string", "enum": ["auto", "web_mercator", "wgs84", "native"], "default": "auto", "description": "Drawing plane: auto = Web Mercator for lon/lat data, the file's own CRS for projected data."});
    let mut props = Map::new();
    let mut add = |k: &str, v: Value| {
        props.insert(k.into(), v);
    };
    match op {
        Op::Inspect => {}
        Op::Query => {
            for (k, v) in f.as_object().into_iter().flatten() {
                add(k, v.clone());
            }
            add(
                "nearest",
                json!({"type": "object", "required": ["point"], "description": "Rank by distance to a point and keep the n nearest (after the other filters). Distance is metres for lon/lat data, CRS units otherwise.", "properties": {"point": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2}, "n": {"type": "integer", "default": 5}}}),
            );
            add(
                "fields",
                json!({"type": "array", "items": {"type": "string"}, "description": "Only these properties in each row (default: all)."}),
            );
            add(
                "limit",
                json!({"type": "integer", "description": "Max rows returned (capped by the server's max_rows)."}),
            );
            add(
                "include_wkt",
                json!({"type": "boolean", "default": false, "description": "Add each geometry as WKT."}),
            );
            add(
                "csv",
                json!({"type": "boolean", "default": false, "description": "Always write all matches to a CSV (written anyway above 50 matches)."}),
            );
        }
        Op::Render | Op::Convert => {
            for (k, v) in f.as_object().into_iter().flatten() {
                add(k, v.clone());
            }
            add("projection", proj);
            add(
                "color_by",
                json!({"type": "string", "description": "Property to colour by: numbers with many values get a continuous ramp + colour bar, otherwise categories with a legend."}),
            );
            add(
                "label_by",
                json!({"type": "string", "description": "Property drawn as a text label at each feature's centroid (first 300)."}),
            );
            add(
                "extent",
                json!({"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4, "description": "View window [minx, miny, maxx, maxy] in `coords` CRS (lon/lat by default). Default: fit the features."}),
            );
            add("title", json!({"type": "string"}));
            add(
                "graticule",
                json!({"type": "boolean", "default": true, "description": "Draw lon/lat grid lines with edge labels."}),
            );
            add(
                "width",
                json!({"type": "integer", "default": 1600, "description": "PNG width in pixels."}),
            );
            if op == Op::Convert {
                add(
                    "to_crs",
                    json!({"type": "string", "description": "Reproject vectors on the way, e.g. \"EPSG:3857\", \"EPSG:32633\" or WKT/PROJ. GeoJSON/KML outputs default to WGS84."}),
                );
            }
        }
        Op::Diff => {
            add(
                "id_field",
                json!({"type": "string", "description": "Property that identifies a feature in both files. Without it features are paired by geometry+properties hash, then by geometry, then by properties."}),
            );
            add("projection", proj);
            add(
                "render",
                json!({"type": "boolean", "default": true, "description": "Write before/after map PNGs on a shared extent (removed red, added green, changed orange)."}),
            );
            add("width", json!({"type": "integer", "default": 1600}));
        }
        Op::Edit => {
            for (k, v) in f.as_object().into_iter().flatten() {
                add(k, v.clone());
            }
            add(
                "set",
                json!({"type": "object", "description": "Properties to set on every matching feature, e.g. {\"status\": \"closed\"}. New fields are added. With no filter every feature matches. KML: name/description/style_url set the Placemark element, other keys go to ExtendedData."}),
            );
            add(
                "out",
                json!({"type": "string", "description": "Output path. Default <stem>.edited.<ext> next to the input."}),
            );
            add(
                "in_place",
                json!({"type": "boolean", "default": false, "description": "Overwrite the input instead."}),
            );
        }
    }
    let mut s = json!({"type": "object", "properties": props});
    if op == Op::Edit {
        s["required"] = json!(["set"]);
    }
    s
}

impl Format for VectorFormat {
    fn info(&self) -> &'static FormatInfo {
        match self.0 {
            Kind::GeoJson => &GEOJSON,
            Kind::Shapefile => &SHAPEFILE,
            Kind::Kml => &KML,
            Kind::GeoPackage => &GEOPACKAGE,
        }
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = crate::ext(path);
        match self.0 {
            Kind::GeoJson => {
                let text = String::from_utf8_lossy(&head[..head.len().min(4096)]);
                let gj = text.contains("\"FeatureCollection\"")
                    || text.contains("\"Feature\"")
                    || (text.contains("\"coordinates\"") && text.contains("\"type\""));
                match (ext.as_str(), gj) {
                    ("geojson", _) => 100,
                    ("json", true) => 90,
                    (_, true) if head.first().is_some_and(|c| *c == b'{') => 40,
                    _ => 0,
                }
            }
            Kind::Shapefile => {
                let magic = head.len() >= 4 && head[..4] == [0, 0, 0x27, 0x0a];
                match ext.as_str() {
                    "shp" if magic => 100,
                    "shp" => 60,
                    "shx" => 80,
                    "dbf" if path.with_extension("shp").exists() => 80,
                    _ if magic => 70,
                    _ => 0,
                }
            }
            Kind::Kml => {
                let text = String::from_utf8_lossy(&head[..head.len().min(4096)]);
                match ext.as_str() {
                    "kml" | "kmz" => 100,
                    _ if text.contains("<kml") => 80,
                    _ => 0,
                }
            }
            Kind::GeoPackage => {
                let sqlite = head.starts_with(b"SQLite format 3\0");
                let app = head
                    .get(68..72)
                    .is_some_and(|a| a == b"GPKG" || a == b"GP10" || a == b"GP11");
                match (ext.as_str(), sqlite, app) {
                    (_, true, true) => 100,
                    ("gpkg", true, _) => 90,
                    ("gpkg", false, _) => 30,
                    _ => 0,
                }
            }
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        let mut s = schema(op);
        if self.0 == Kind::GeoPackage {
            s["properties"]["layer"] = json!({"type": "string", "description": "Feature table to use (see inspect's contents). Default: the first feature table."});
        }
        s
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        if self.0 != Kind::GeoPackage {
            return Ok(inspect_layer(ctx, &read_any(path, args)?));
        }
        let g = crate::gpkg::Gpkg::open(path)?;
        let overview = g.overview()?;
        let mut out = if g.feature_tables().is_empty() {
            OpResult {
                summary: json!({}),
                outputs: vec![],
                truncated: false,
            }
        } else {
            inspect_layer(ctx, &g.layer(args.get("layer").and_then(Value::as_str))?)
        };
        out.summary["contents"] = overview["contents"].clone();
        out.summary["tile_sets"] = overview["tile_sets"].clone();
        Ok(out)
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        query_layer(ctx, &read_any(path, args)?, args)
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        render_layer(ctx, &read_any(path, args)?, args)
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        convert_layer(ctx, path, &read_any(path, args)?, to, args)
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        diff_layers(ctx, &read_any(a, args)?, &read_any(b, args)?, args)
    }

    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        if self.0 == Kind::GeoPackage {
            return Err(FmtError::Unsupported(
                "edit: GeoPackage is read-only here; convert to geojson/shp and edit that".into(),
            ));
        }
        edit_file(ctx, self.0, path, args)
    }
}
