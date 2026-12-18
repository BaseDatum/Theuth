//! Read and write GeoJSON, Shapefile and KML/KMZ through the common [`Layer`] model.

use crate::model::{
    Crs, Feat, Field, Layer, geom_family, geom_type, infer_fields, parse_err, to_wkt, value_text,
};
use formats::FmtError;
use geo_types::Geometry;
use serde_json::{Map, Value, json};
use std::io::Write;
use std::path::Path;

/// Refuse to slurp vector files bigger than this into memory.
pub const MAX_VECTOR_BYTES: u64 = 1 << 30;

fn check_size(path: &Path) -> Result<(), FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_VECTOR_BYTES {
        return Err(FmtError::TooLarge(format!(
            "{} is {} MB; vector files above 1 GiB are not loaded",
            path.display(),
            len >> 20
        )));
    }
    Ok(())
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("layer")
        .to_string()
}

// ---------------------------------------------------------------- GeoJSON

pub fn read_geojson(path: &Path) -> Result<Layer, FmtError> {
    check_size(path)?;
    let text = std::fs::read_to_string(path)?;
    let raw: Value = serde_json::from_str(&text).map_err(parse_err)?;
    let crs = raw
        .get("crs")
        .and_then(|c| c.get("properties"))
        .and_then(|p| p.get("name"))
        .and_then(Value::as_str)
        .map(|n| Crs::parse(n, "geojson-crs"))
        .unwrap_or_else(|| Crs::wgs84("geojson-default"));
    let gj: geojson::GeoJson = serde_json::from_value(raw.clone()).map_err(parse_err)?;
    let feats: Vec<geojson::Feature> = match gj {
        geojson::GeoJson::FeatureCollection(fc) => fc.features,
        geojson::GeoJson::Feature(f) => vec![f],
        geojson::GeoJson::Geometry(g) => vec![geojson::Feature {
            geometry: Some(g),
            ..Default::default()
        }],
    };
    let mut out = Vec::with_capacity(feats.len());
    for f in feats {
        let id = f.id.as_ref().map(|id| match id {
            geojson::feature::Id::String(s) => s.clone(),
            geojson::feature::Id::Number(n) => n.to_string(),
        });
        let geom = match f.geometry {
            Some(g) => Some(Geometry::<f64>::try_from(g).map_err(parse_err)?),
            None => None,
        };
        out.push(Feat {
            id,
            geom,
            props: f.properties.unwrap_or_default(),
        });
    }
    let fields = infer_fields(&out);
    let mut extra = Map::new();
    if let Some(n) = raw.get("name").and_then(Value::as_str) {
        extra.insert("collection_name".into(), json!(n));
    }
    Ok(Layer {
        name: stem(path),
        crs,
        fields,
        feats: out,
        extra,
    })
}

pub fn geojson_text(layer: &Layer) -> Result<String, FmtError> {
    let mut feats = Vec::with_capacity(layer.feats.len());
    for f in &layer.feats {
        let mut gf = geojson::Feature {
            geometry: f
                .geom
                .as_ref()
                .map(|g| geojson::Geometry::new(geojson::GeometryValue::from(g))),
            properties: Some(f.props.clone()),
            ..Default::default()
        };
        if let Some(id) = &f.id {
            gf.id = Some(match id.parse::<f64>() {
                Ok(n)
                    if !id.is_empty()
                        && id
                            .chars()
                            .all(|c| c.is_ascii_digit() || c == '-' || c == '.') =>
                {
                    geojson::feature::Id::Number(
                        serde_json::Number::from_f64(n).unwrap_or_else(|| 0.into()),
                    )
                }
                _ => geojson::feature::Id::String(id.clone()),
            });
        }
        feats.push(gf);
    }
    let fc = geojson::FeatureCollection::new(feats);
    let mut v = serde_json::to_value(&fc).map_err(|e| FmtError::Other(e.to_string()))?;
    if !layer.crs.is_wgs84()
        && let (Some(epsg), Some(obj)) = (layer.crs.epsg, v.as_object_mut())
    {
        obj.insert("crs".into(), json!({"type": "name", "properties": {"name": format!("urn:ogc:def:crs:EPSG::{epsg}")}}));
    }
    serde_json::to_string(&v).map_err(|e| FmtError::Other(e.to_string()))
}

pub fn write_geojson(layer: &Layer, out: &Path) -> Result<(), FmtError> {
    std::fs::write(out, geojson_text(layer)?)?;
    Ok(())
}

// ---------------------------------------------------------------- Shapefile

/// The `.shp` for a path that may name any sidecar.
pub fn shp_path(path: &Path) -> std::path::PathBuf {
    match crate::ext(path).as_str() {
        "dbf" | "shx" | "prj" | "cpg" => path.with_extension("shp"),
        _ => path.to_path_buf(),
    }
}

fn dbf_value(v: &dbase::FieldValue) -> Value {
    use dbase::FieldValue as F;
    match v {
        F::Character(s) => s
            .as_ref()
            .map(|s| json!(s.trim_end()))
            .unwrap_or(Value::Null),
        F::Numeric(n) => match n {
            Some(n) if n.fract() == 0.0 && n.abs() < 9.0e15 => json!(*n as i64),
            Some(n) => json!(n),
            None => Value::Null,
        },
        F::Logical(b) => b.map(Value::Bool).unwrap_or(Value::Null),
        F::Date(d) => d
            .as_ref()
            .map(|d| json!(format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day())))
            .unwrap_or(Value::Null),
        F::Float(f) => f.map(|f| json!(f as f64)).unwrap_or(Value::Null),
        F::Integer(i) => json!(i),
        F::Currency(c) => json!(c),
        F::DateTime(dt) => json!(dt.to_unix_timestamp()),
        F::Double(d) => json!(d),
        F::Memo(m) => json!(m),
    }
}

pub fn read_shapefile(path: &Path) -> Result<Layer, FmtError> {
    let shp = shp_path(path);
    check_size(&shp)?;
    let prj = shp.with_extension("prj");
    let crs = match std::fs::read_to_string(&prj) {
        Ok(wkt) if !wkt.trim().is_empty() => Crs::parse(&wkt, "prj"),
        _ => Crs::unknown(),
    };
    let mut extra = Map::new();
    let dbf = shp.with_extension("dbf");
    let mut feats = Vec::new();
    let mut fields = Vec::new();
    let mut nulls = 0usize;
    let mut unconvertible = 0usize;
    let mut conv = |shape: shapefile::Shape| -> Option<Geometry<f64>> {
        if matches!(shape, shapefile::Shape::NullShape) {
            nulls += 1;
            return None;
        }
        match Geometry::<f64>::try_from(shape) {
            Ok(g) => Some(g),
            Err(_) => {
                unconvertible += 1;
                None
            }
        }
    };
    let header_type;
    if dbf.exists() {
        let dr = dbase::Reader::from_path(&dbf).map_err(parse_err)?;
        for fi in dr.fields() {
            fields.push(Field {
                name: fi.name().to_string(),
                ty: match fi.field_type() {
                    dbase::FieldType::Character | dbase::FieldType::Memo => "string",
                    dbase::FieldType::Date => "date",
                    dbase::FieldType::Logical => "boolean",
                    dbase::FieldType::Integer => "integer",
                    dbase::FieldType::DateTime => "integer",
                    _ => "number",
                }
                .into(),
                declared: Some(format!("{:?}({})", fi.field_type(), fi.length())),
            });
        }
        let mut reader = shapefile::Reader::from_path(&shp).map_err(parse_err)?;
        header_type = format!("{:?}", reader.header().shape_type);
        for (i, r) in reader.iter_shapes_and_records().enumerate() {
            let (shape, rec) = r.map_err(parse_err)?;
            let mut props = Map::new();
            for f in &fields {
                props.insert(
                    f.name.clone(),
                    rec.get(&f.name).map(dbf_value).unwrap_or(Value::Null),
                );
            }
            feats.push(Feat {
                id: Some(i.to_string()),
                geom: conv(shape),
                props,
            });
        }
        // Numeric(n,0) columns read as integers.
        let inferred = infer_fields(&feats);
        for f in &mut fields {
            if f.ty == "number"
                && let Some(i) = inferred.iter().find(|x| x.name == f.name)
                && i.ty == "integer"
            {
                f.ty = "integer".into();
            }
        }
    } else {
        let mut reader = shapefile::ShapeReader::from_path(&shp).map_err(parse_err)?;
        header_type = format!("{:?}", reader.header().shape_type);
        for (i, s) in reader.iter_shapes().enumerate() {
            feats.push(Feat {
                id: Some(i.to_string()),
                geom: conv(s.map_err(parse_err)?),
                props: Map::new(),
            });
        }
        extra.insert(
            "warning".into(),
            json!("no .dbf sidecar: attributes unavailable"),
        );
    }
    extra.insert("shape_type".into(), json!(header_type));
    let sidecars: Vec<&str> = ["shx", "dbf", "prj", "cpg", "qix", "sbn"]
        .into_iter()
        .filter(|e| shp.with_extension(e).exists())
        .collect();
    extra.insert("sidecars".into(), json!(sidecars));
    if let Ok(cpg) = std::fs::read_to_string(shp.with_extension("cpg")) {
        extra.insert("encoding".into(), json!(cpg.trim()));
    }
    if nulls > 0 {
        extra.insert("null_shapes".into(), json!(nulls));
    }
    if unconvertible > 0 {
        extra.insert("unconvertible_shapes".into(), json!(unconvertible));
    }
    Ok(Layer {
        name: stem(&shp),
        crs,
        fields,
        feats,
        extra,
    })
}

/// Write a shapefile set (.shp .shx .dbf .prj .cpg). Shapefiles hold one geometry family: the dominant one is
/// written and the others are skipped (counted in the return value).
pub fn write_shapefile(layer: &Layer, out: &Path) -> Result<Value, FmtError> {
    use std::collections::HashMap;
    let mut fam_count = [0usize; 4];
    for f in &layer.feats {
        if let Some(g) = &f.geom {
            fam_count[geom_family(g) as usize] += 1;
        }
    }
    let fam = (0..3).max_by_key(|&i| fam_count[i]).unwrap_or(0) as u8;
    // DBF names: ≤10 bytes, unique.
    let mut names: Vec<(String, String)> = Vec::new(); // (original, dbf)
    let mut used: HashMap<String, ()> = HashMap::new();
    for f in &layer.fields {
        let mut base: String = f
            .name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .take(10)
            .collect();
        if base.is_empty() {
            base = "FIELD".into();
        }
        let mut cand = base.clone();
        let mut n = 1;
        while used.contains_key(&cand.to_ascii_uppercase()) {
            let suf = n.to_string();
            cand = format!("{}{}", &base[..base.len().min(10 - suf.len())], suf);
            n += 1;
        }
        used.insert(cand.to_ascii_uppercase(), ());
        names.push((f.name.clone(), cand));
    }
    let mut builder = dbase::TableWriterBuilder::new();
    let mut kinds = Vec::new();
    for (f, (_, dbf)) in layer.fields.iter().zip(&names) {
        let fname =
            dbase::FieldName::try_from(dbf.as_str()).map_err(|e| FmtError::Other(e.to_string()))?;
        let kind = match f.ty.as_str() {
            "integer" => {
                builder = builder.add_numeric_field(fname, 18, 0);
                'i'
            }
            "number" => {
                builder = builder.add_numeric_field(fname, 24, 10);
                'n'
            }
            "boolean" => {
                builder = builder.add_logical_field(fname);
                'b'
            }
            _ => {
                let maxlen = layer
                    .feats
                    .iter()
                    .filter_map(|ft| ft.props.get(&f.name))
                    .map(|v| value_text(v).len())
                    .max()
                    .unwrap_or(1)
                    .clamp(1, 254);
                builder = builder.add_character_field(fname, maxlen as u8);
                'c'
            }
        };
        kinds.push(kind);
    }
    if layer.fields.is_empty() {
        builder = builder.add_numeric_field(
            dbase::FieldName::try_from("FID").map_err(|e| FmtError::Other(e.to_string()))?,
            10,
            0,
        );
    }
    let shp = out.with_extension("shp");
    let mut writer =
        shapefile::Writer::from_path(&shp, builder).map_err(|e| FmtError::Other(e.to_string()))?;
    let mut written = 0usize;
    let mut skipped = 0usize;
    for (i, f) in layer.feats.iter().enumerate() {
        let Some(g) = &f.geom else {
            skipped += 1;
            continue;
        };
        let g = match (fam, g) {
            (_, Geometry::GeometryCollection(_)) => {
                skipped += 1;
                continue;
            }
            (2, Geometry::Rect(r)) => Geometry::Polygon(r.to_polygon()),
            (2, Geometry::Triangle(t)) => Geometry::Polygon(t.to_polygon()),
            (1, Geometry::Line(l)) => {
                Geometry::LineString(geo_types::LineString::from(vec![l.start, l.end]))
            }
            _ if geom_family(g) == fam => g.clone(),
            _ => {
                skipped += 1;
                continue;
            }
        };
        let mut rec = dbase::Record::default();
        for ((orig, dbf), kind) in names.iter().zip(&kinds) {
            let v = f.props.get(orig).unwrap_or(&Value::Null);
            let fv = match kind {
                'i' | 'n' => dbase::FieldValue::Numeric(
                    v.as_f64()
                        .or_else(|| v.as_str().and_then(|s| s.parse().ok())),
                ),
                'b' => dbase::FieldValue::Logical(v.as_bool()),
                _ => dbase::FieldValue::Character(if v.is_null() {
                    None
                } else {
                    Some(value_text(v))
                }),
            };
            rec.insert(dbf.clone(), fv);
        }
        if layer.fields.is_empty() {
            rec.insert("FID".into(), dbase::FieldValue::Numeric(Some(i as f64)));
        }
        let shape = shapefile::Shape::try_from(g).map_err(|e| FmtError::Other(format!("{e:?}")))?;
        let r = match &shape {
            shapefile::Shape::Point(s) => writer.write_shape_and_record(s, &rec),
            shapefile::Shape::PointZ(s) => writer.write_shape_and_record(s, &rec),
            shapefile::Shape::PointM(s) => writer.write_shape_and_record(s, &rec),
            shapefile::Shape::Multipoint(s) => writer.write_shape_and_record(s, &rec),
            shapefile::Shape::Polyline(s) => writer.write_shape_and_record(s, &rec),
            shapefile::Shape::Polygon(s) => writer.write_shape_and_record(s, &rec),
            other => {
                return Err(FmtError::Other(format!(
                    "cannot write shape {}",
                    other.shapetype()
                )));
            }
        };
        r.map_err(|e| FmtError::Other(e.to_string()))?;
        written += 1;
    }
    drop(writer);
    std::fs::write(shp.with_extension("cpg"), "UTF-8")?;
    if let Some(def) = &layer.crs.def
        && let Ok(c) = proj_wkt::parse_crs(def)
        && let Ok(wkt) = proj_wkt::to_wkt(&c)
    {
        std::fs::write(shp.with_extension("prj"), wkt)?;
    }
    let renamed: Map<String, Value> = names
        .iter()
        .filter(|(a, b)| a != b)
        .map(|(a, b)| (a.clone(), json!(b)))
        .collect();
    let family = ["point", "line", "polygon"][fam as usize];
    Ok(json!({
        "geometry_family": family,
        "written": written,
        "skipped_other_geometry_or_null": skipped,
        "renamed_fields": renamed,
    }))
}

// ---------------------------------------------------------------- KML / KMZ

pub fn read_kml_tree(path: &Path) -> Result<kml::Kml<f64>, FmtError> {
    check_size(path)?;
    if crate::ext(path) == "kmz" || is_zip(path) {
        let mut r = kml::KmlReader::<_, f64>::from_kmz_path(path).map_err(parse_err)?;
        r.read().map_err(parse_err)
    } else {
        let mut r = kml::KmlReader::<_, f64>::from_path(path).map_err(parse_err)?;
        r.read().map_err(parse_err)
    }
}

fn is_zip(path: &Path) -> bool {
    std::fs::File::open(path)
        .and_then(|mut f| {
            let mut b = [0u8; 2];
            std::io::Read::read_exact(&mut f, &mut b).map(|_| b == *b"PK")
        })
        .unwrap_or(false)
}

/// Visit every Placemark depth-first in document order with its folder path.
pub fn walk_placemarks(
    k: &mut kml::Kml<f64>,
    path: &mut Vec<String>,
    f: &mut dyn FnMut(&mut kml::types::Placemark<f64>, &[String]),
) {
    use kml::Kml;
    match k {
        Kml::KmlDocument(d) => {
            for e in &mut d.elements {
                walk_placemarks(e, path, f);
            }
        }
        Kml::Document { attrs: _, elements } => {
            let name = doc_name(elements);
            path.push(name.unwrap_or_else(|| "Document".into()));
            for e in elements {
                walk_placemarks(e, path, f);
            }
            path.pop();
        }
        Kml::Folder(fo) => {
            path.push(fo.name.clone().unwrap_or_else(|| "Folder".into()));
            for e in &mut fo.elements {
                walk_placemarks(e, path, f);
            }
            path.pop();
        }
        Kml::Placemark(p) => f(p, path),
        _ => {}
    }
}

/// The `<name>` of a Document (stored as an Element child by the kml crate).
fn doc_name(elements: &[kml::Kml<f64>]) -> Option<String> {
    elements.iter().find_map(|e| match e {
        kml::Kml::Element(el) if el.name == "name" => el.content.clone(),
        _ => None,
    })
}

fn folder_tree(k: &kml::Kml<f64>) -> Option<Value> {
    use kml::Kml;
    let (name, kind, elements) = match k {
        Kml::KmlDocument(d) => {
            let kids: Vec<Value> = d.elements.iter().filter_map(folder_tree).collect();
            return if kids.len() == 1 {
                kids.into_iter().next()
            } else {
                Some(json!({"kind": "kml", "children": kids}))
            };
        }
        Kml::Document { elements, .. } => (
            doc_name(elements).unwrap_or_else(|| "Document".into()),
            "document",
            elements,
        ),
        Kml::Folder(f) => (
            f.name.clone().unwrap_or_else(|| "Folder".into()),
            "folder",
            &f.elements,
        ),
        _ => return None,
    };
    let placemarks = elements
        .iter()
        .filter(|e| matches!(e, Kml::Placemark(_)))
        .count();
    let styles = elements
        .iter()
        .filter(|e| matches!(e, Kml::Style(_) | Kml::StyleMap(_)))
        .count();
    let kids: Vec<Value> = elements.iter().filter_map(folder_tree).collect();
    let mut o = json!({"name": name, "kind": kind, "placemarks": placemarks});
    if styles > 0 {
        o["styles"] = json!(styles);
    }
    if !kids.is_empty() {
        o["children"] = json!(kids);
    }
    Some(o)
}

fn extended_data(children: &[kml::types::Element], props: &mut Map<String, Value>) {
    for c in children {
        if c.name == "ExtendedData" || c.name == "SchemaData" {
            extended_data(&c.children, props);
        } else if c.name == "Data" {
            if let Some(n) = c.attrs.get("name") {
                let v = c
                    .children
                    .iter()
                    .find(|x| x.name == "value")
                    .and_then(|x| x.content.clone())
                    .unwrap_or_default();
                props.insert(n.clone(), json!(v));
            }
        } else if c.name == "SimpleData"
            && let Some(n) = c.attrs.get("name")
        {
            props.insert(n.clone(), json!(c.content.clone().unwrap_or_default()));
        }
    }
}

pub fn read_kml(path: &Path) -> Result<Layer, FmtError> {
    let mut tree = read_kml_tree(path)?;
    let mut feats = Vec::new();
    let mut err = None;
    walk_placemarks(&mut tree, &mut Vec::new(), &mut |p, folders| {
        let mut props = Map::new();
        props.insert(
            "name".into(),
            p.name.clone().map(Value::String).unwrap_or(Value::Null),
        );
        props.insert(
            "description".into(),
            p.description
                .clone()
                .map(|d| json!(d.trim()))
                .unwrap_or(Value::Null),
        );
        props.insert("folder".into(), json!(folders.join("/")));
        if let Some(s) = &p.style_url {
            props.insert("style_url".into(), json!(s));
        }
        extended_data(&p.children, &mut props);
        let geom = match p.geometry.clone() {
            Some(kml::types::Geometry::Element(_)) | None => None,
            Some(g) => match Geometry::<f64>::try_from(g) {
                Ok(g) => Some(g),
                Err(e) => {
                    err.get_or_insert(e.to_string());
                    None
                }
            },
        };
        let id = p.attrs.get("id").cloned();
        feats.push(Feat { id, geom, props });
    });
    let fields = infer_fields(&feats);
    let mut extra = Map::new();
    if let Some(t) = folder_tree(&tree) {
        extra.insert("tree".into(), t);
    }
    if let Some(e) = err {
        extra.insert("geometry_warning".into(), json!(e));
    }
    Ok(Layer {
        name: stem(path),
        crs: Crs::wgs84("kml-default"),
        fields,
        feats,
        extra,
    })
}

fn xml_esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn kml_geom(g: &Geometry<f64>, out: &mut String) {
    fn cs(c: impl Iterator<Item = geo_types::Coord<f64>>) -> String {
        c.map(|c| format!("{},{}", c.x, c.y))
            .collect::<Vec<_>>()
            .join(" ")
    }
    fn poly(p: &geo_types::Polygon<f64>, out: &mut String) {
        out.push_str("<Polygon><outerBoundaryIs><LinearRing><coordinates>");
        out.push_str(&cs(p.exterior().0.iter().copied()));
        out.push_str("</coordinates></LinearRing></outerBoundaryIs>");
        for r in p.interiors() {
            out.push_str("<innerBoundaryIs><LinearRing><coordinates>");
            out.push_str(&cs(r.0.iter().copied()));
            out.push_str("</coordinates></LinearRing></innerBoundaryIs>");
        }
        out.push_str("</Polygon>");
    }
    match g {
        Geometry::Point(p) => out.push_str(&format!(
            "<Point><coordinates>{},{}</coordinates></Point>",
            p.x(),
            p.y()
        )),
        Geometry::Line(l) => out.push_str(&format!(
            "<LineString><coordinates>{}</coordinates></LineString>",
            cs([l.start, l.end].into_iter())
        )),
        Geometry::LineString(l) => out.push_str(&format!(
            "<LineString><coordinates>{}</coordinates></LineString>",
            cs(l.0.iter().copied())
        )),
        Geometry::Polygon(p) => poly(p, out),
        Geometry::Rect(r) => poly(&r.to_polygon(), out),
        Geometry::Triangle(t) => poly(&t.to_polygon(), out),
        Geometry::MultiPoint(m) => {
            out.push_str("<MultiGeometry>");
            for p in &m.0 {
                kml_geom(&Geometry::Point(*p), out);
            }
            out.push_str("</MultiGeometry>");
        }
        Geometry::MultiLineString(m) => {
            out.push_str("<MultiGeometry>");
            for l in &m.0 {
                kml_geom(&Geometry::LineString(l.clone()), out);
            }
            out.push_str("</MultiGeometry>");
        }
        Geometry::MultiPolygon(m) => {
            out.push_str("<MultiGeometry>");
            for p in &m.0 {
                poly(p, out);
            }
            out.push_str("</MultiGeometry>");
        }
        Geometry::GeometryCollection(gc) => {
            out.push_str("<MultiGeometry>");
            for g in &gc.0 {
                kml_geom(g, out);
            }
            out.push_str("</MultiGeometry>");
        }
    }
}

/// KML text for a layer already in WGS84.
pub fn kml_text(layer: &Layer) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<kml xmlns=\"http://www.opengis.net/kml/2.2\">\n<Document>\n",
    );
    s.push_str(&format!("<name>{}</name>\n", xml_esc(&layer.name)));
    let name_field = ["name", "NAME", "Name", "title"]
        .into_iter()
        .find(|n| layer.fields.iter().any(|f| f.name == *n));
    for f in &layer.feats {
        s.push_str("<Placemark");
        if let Some(id) = &f.id {
            s.push_str(&format!(" id=\"{}\"", xml_esc(id)));
        }
        s.push('>');
        if let Some(n) = name_field
            .and_then(|n| f.props.get(n))
            .filter(|v| !v.is_null())
        {
            s.push_str(&format!("<name>{}</name>", xml_esc(&value_text(n))));
        }
        if let Some(d) = f.props.get("description").filter(|v| !v.is_null()) {
            s.push_str(&format!(
                "<description>{}</description>",
                xml_esc(&value_text(d))
            ));
        }
        let data: Vec<_> = f
            .props
            .iter()
            .filter(|(k, v)| !v.is_null() && Some(k.as_str()) != name_field && *k != "description")
            .collect();
        if !data.is_empty() {
            s.push_str("<ExtendedData>");
            for (k, v) in data {
                s.push_str(&format!(
                    "<Data name=\"{}\"><value>{}</value></Data>",
                    xml_esc(k),
                    xml_esc(&value_text(v))
                ));
            }
            s.push_str("</ExtendedData>");
        }
        if let Some(g) = &f.geom {
            kml_geom(g, &mut s);
        }
        s.push_str("</Placemark>\n");
    }
    s.push_str("</Document>\n</kml>\n");
    s
}

/// Write `text` as `doc.kml` inside a KMZ archive.
pub fn write_kmz(text: &[u8], out: &Path) -> Result<(), FmtError> {
    let f = std::fs::File::create(out)?;
    let mut z = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    z.start_file("doc.kml", opts)
        .map_err(|e| FmtError::Other(e.to_string()))?;
    z.write_all(text)?;
    z.finish().map_err(|e| FmtError::Other(e.to_string()))?;
    Ok(())
}

/// Serialize a kml tree (after an edit) with the kml crate's writer.
pub fn kml_tree_bytes(tree: &kml::Kml<f64>) -> Result<Vec<u8>, FmtError> {
    let mut buf = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n".to_vec();
    let mut w = kml::KmlWriter::<_, f64>::from_writer(&mut buf);
    w.write(tree).map_err(|e| FmtError::Other(e.to_string()))?;
    Ok(buf)
}

// ---------------------------------------------------------------- CSV

pub fn write_csv(layer: &Layer, out: &Path) -> Result<(), FmtError> {
    let mut headers: Vec<String> = vec!["fid".into()];
    headers.extend(layer.fields.iter().map(|f| f.name.clone()));
    headers.push("geometry_type".into());
    headers.push("wkt".into());
    let rows: Vec<Vec<String>> = layer
        .feats
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let mut r = vec![f.id.clone().unwrap_or_else(|| i.to_string())];
            r.extend(
                layer
                    .fields
                    .iter()
                    .map(|fl| f.props.get(&fl.name).map(value_text).unwrap_or_default()),
            );
            r.push(
                f.geom
                    .as_ref()
                    .map(|g| geom_type(g).to_string())
                    .unwrap_or_default(),
            );
            r.push(f.geom.as_ref().map(to_wkt).unwrap_or_default());
            r
        })
        .collect();
    formats::table::write_csv(&headers, &rows, out)
}
