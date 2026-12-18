use formats::{Ctx, Format, Op, Registry};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_gis::register(&mut r);
    r
}

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::new(dir.path(), Duration::from_secs(120)).unwrap()
}

fn fmt<'a>(r: &'a Registry, id: &str) -> &'a dyn Format {
    r.get(id).unwrap()
}

fn png_size(p: &Path) -> (u32, u32) {
    let d = std::fs::read(p).unwrap();
    assert_eq!(&d[1..4], b"PNG", "{} is not a PNG", p.display());
    (
        u32::from_be_bytes(d[16..20].try_into().unwrap()),
        u32::from_be_bytes(d[20..24].try_into().unwrap()),
    )
}

fn first_png(r: &formats::OpResult) -> PathBuf {
    r.outputs
        .iter()
        .find(|o| o.path.extension().is_some_and(|e| e == "png"))
        .unwrap()
        .path
        .clone()
}

/// Keep a copy of rendered PNGs for eyeballing when GIS_KEEP is set.
fn keep(p: &Path) {
    if let Ok(d) = std::env::var("GIS_KEEP") {
        std::fs::create_dir_all(&d).unwrap();
        std::fs::copy(p, Path::new(&d).join(p.file_name().unwrap())).unwrap();
    }
}

#[test]
fn detect_picks_the_right_format() {
    let r = reg();
    for (f, id) in [
        ("rfc7946_example.geojson", "geojson"),
        ("ne_110m_admin_0_countries.shp", "shapefile"),
        ("ne_110m_admin_0_countries.dbf", "shapefile"),
        ("KML_Samples.kml", "kml"),
        ("KML_Samples.kmz", "kml"),
        ("byte.tif", "geotiff"),
    ] {
        assert_eq!(r.detect(&fx(f)).unwrap().info().id, id, "{f}");
    }
    for f in r.iter() {
        for op in f.info().ops {
            let s = f.args_schema(*op);
            assert_eq!(s["type"], "object", "{} {op:?}", f.info().id);
        }
    }
}

#[test]
fn geojson_spec_example_inspect() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let out = fmt(&r, "geojson")
        .inspect(&ctx(&d), &fx("rfc7946_example.geojson"), &json!({}))
        .unwrap();
    let s = &out.summary;
    assert_eq!(s["feature_count"], 3);
    assert_eq!(
        s["geometry_types"],
        json!({"LineString": 1, "Point": 1, "Polygon": 1})
    );
    assert_eq!(s["crs"]["epsg"], 4326);
    assert_eq!(s["bbox_native"], json!([100.0, 0.0, 105.0, 1.0]));
    let f: Vec<&str> = s["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(f, ["prop0", "prop1"]);
    assert_eq!(s["fields"][1]["type"], "mixed");
}

#[test]
fn shapefile_inspect_countries() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let out = fmt(&r, "shapefile")
        .inspect(&ctx(&d), &fx("ne_110m_admin_0_countries.shp"), &json!({}))
        .unwrap();
    let s = &out.summary;
    assert_eq!(s["feature_count"], 177);
    assert_eq!(s["crs"]["geographic"], true, "{}", s["crs"]);
    assert!(
        s["crs"]["name"].as_str().unwrap().contains("WGS"),
        "{}",
        s["crs"]
    );
    let b = s["bbox_wgs84"].as_array().unwrap();
    assert!(
        (b[0].as_f64().unwrap() + 180.0).abs() < 0.01
            && (b[2].as_f64().unwrap() - 180.0).abs() < 0.01
    );
    let fields = s["fields"].as_array().unwrap();
    let name = fields.iter().find(|f| f["name"] == "NAME").unwrap();
    assert_eq!(name["type"], "string");
    assert!(name["declared"].as_str().unwrap().starts_with("Character"));
    let pop = fields.iter().find(|f| f["name"] == "POP_EST").unwrap();
    assert!(pop["max"].as_f64().unwrap() > 1.0e9);
    assert_eq!(s["shape_type"], "Polygon");
    assert_eq!(s["encoding"], "UTF-8");
}

#[test]
fn shapefile_query_filters() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fmt(&r, "shapefile");
    let countries = fx("ne_110m_admin_0_countries.shp");
    // Attribute filter (AND).
    let q = f.query(&c, &countries, &json!({"where": [{"field": "CONTINENT", "op": "=", "value": "Africa"}, {"field": "POP_EST", "op": ">", "value": 100000000}], "fields": ["NAME", "POP_EST"]})).unwrap();
    let names: Vec<&str> = q.summary["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["properties"]["NAME"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"Nigeria") && names.contains(&"Ethiopia"),
        "{names:?}"
    );
    assert!(q.summary["rows"][0]["centroid_wgs84"].is_array());
    // Point in polygon: Paris.
    let q = f
        .query(&c, &countries, &json!({"contains_point": [2.35, 48.85]}))
        .unwrap();
    assert_eq!(q.summary["matched"], 1);
    assert_eq!(q.summary["rows"][0]["properties"]["NAME"], "France");
    // Bbox: Iberia.
    let q = f
        .query(
            &c,
            &countries,
            &json!({"bbox": [-9.0, 37.0, -1.0, 43.0], "fields": ["NAME"]}),
        )
        .unwrap();
    let names: Vec<&str> = q.summary["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["properties"]["NAME"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"Spain") && names.contains(&"Portugal"),
        "{names:?}"
    );
    // Many matches → CSV.
    let q = f
        .query(&c, &countries, &json!({"where": {"CONTINENT": "Africa"}}))
        .unwrap();
    assert_eq!(q.summary["matched"], 51);
    let csv = std::fs::read_to_string(&q.outputs[0].path).unwrap();
    assert_eq!(csv.lines().count(), 52);
    assert!(csv.lines().next().unwrap().ends_with("geometry_type,wkt"));
    // Nearest.
    let q = f
        .query(
            &c,
            &fx("ne_110m_populated_places_simple.shp"),
            &json!({"nearest": {"point": [2.30, 48.80], "n": 3}, "fields": ["name"]}),
        )
        .unwrap();
    assert_eq!(q.summary["rows"][0]["properties"]["name"], "Paris");
    let dist = q.summary["rows"][0]["distance"].as_f64().unwrap();
    assert!(dist > 1000.0 && dist < 20000.0, "{dist}");
    assert_eq!(q.summary["distance_units"], "metres (haversine)");
    // Bad op is an argument error.
    assert!(
        f.query(
            &c,
            &countries,
            &json!({"where": [{"field": "NAME", "op": "~~"}]})
        )
        .is_err()
    );
}

#[test]
fn shapefile_render_color_by() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let out = fmt(&r, "shapefile")
        .render(
            &ctx(&d),
            &fx("ne_110m_admin_0_countries.shp"),
            &json!({"color_by": "CONTINENT"}),
        )
        .unwrap();
    let png = first_png(&out);
    let (w, h) = png_size(&png);
    assert_eq!(w, 1600);
    assert!(h > 600 && h < 1700, "{h}");
    keep(&png);
    let svg = std::fs::read_to_string(
        out.outputs
            .iter()
            .find(|o| o.path.extension().unwrap() == "svg")
            .unwrap()
            .path
            .clone(),
    )
    .unwrap();
    assert!(
        svg.contains("Africa (51)"),
        "legend lists categories with counts"
    );
    assert!(svg.contains("°E") || svg.contains("°W"), "graticule labels");
    assert!(svg.contains(" km<"), "scale bar");
    // Numeric ramp + labels in native lon/lat.
    let out = fmt(&r, "shapefile")
        .render(&ctx(&d), &fx("ne_110m_admin_0_countries.shp"), &json!({"color_by": "POP_EST", "projection": "wgs84", "where": {"CONTINENT": "South America"}, "label_by": "NAME"}))
        .unwrap();
    let png = first_png(&out);
    keep(&png);
    assert_eq!(out.summary["features_drawn"], 13);
    // Lines and points.
    for f in [
        "ne_110m_rivers_lake_centerlines.shp",
        "ne_110m_populated_places_simple.shp",
    ] {
        let out = fmt(&r, "shapefile")
            .render(&ctx(&d), &fx(f), &json!({}))
            .unwrap();
        keep(&first_png(&out));
    }
}

#[test]
fn convert_round_trips() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let shp = fmt(&r, "shapefile");
    // shp → geojson → shp
    let gj = shp
        .convert(
            &c,
            &fx("ne_110m_admin_0_countries.shp"),
            "geojson",
            &json!({}),
        )
        .unwrap();
    let gj_path = gj.outputs[0].path.clone();
    let back = fmt(&r, "geojson")
        .inspect(&c, &gj_path, &json!({}))
        .unwrap();
    assert_eq!(back.summary["feature_count"], 177);
    let shp2 = fmt(&r, "geojson")
        .convert(&c, &gj_path, "shp", &json!({}))
        .unwrap();
    assert_eq!(shp2.summary["details"]["written"], 177);
    let shp2_path = shp2.outputs[0].path.clone();
    assert!(shp2_path.with_extension("prj").exists() && shp2_path.with_extension("dbf").exists());
    let q = shp
        .query(
            &c,
            &shp2_path,
            &json!({"where": {"NAME": "France"}, "fields": ["NAME", "POP_EST"]}),
        )
        .unwrap();
    assert_eq!(q.summary["matched"], 1);
    assert!(
        q.summary["rows"][0]["properties"]["POP_EST"]
            .as_f64()
            .unwrap()
            > 6.0e7
    );
    // shp → kml / kmz → read back
    let kml = shp
        .convert(
            &c,
            &fx("ne_110m_populated_places_simple.shp"),
            "kml",
            &json!({}),
        )
        .unwrap();
    let k = fmt(&r, "kml")
        .inspect(&c, &kml.outputs[0].path, &json!({}))
        .unwrap();
    assert_eq!(k.summary["feature_count"], 243);
    let kmz = shp
        .convert(
            &c,
            &fx("ne_110m_populated_places_simple.shp"),
            "kmz",
            &json!({}),
        )
        .unwrap();
    let q = fmt(&r, "kml")
        .query(
            &c,
            &kmz.outputs[0].path,
            &json!({"where": {"name": "Tokyo"}}),
        )
        .unwrap();
    assert_eq!(q.summary["matched"], 1);
    // csv with WKT
    let csv = fmt(&r, "geojson")
        .convert(&c, &fx("rfc7946_example.geojson"), "csv", &json!({}))
        .unwrap();
    let text = std::fs::read_to_string(&csv.outputs[0].path).unwrap();
    assert!(text.contains("POINT (102 0.5)"), "{text}");
    assert!(
        text.contains("POLYGON ((100 0, 101 0, 101 1, 100 1, 100 0))"),
        "{text}"
    );
    // Reprojection: to Web Mercator shapefile, then GeoJSON back to WGS84.
    let merc = fmt(&r, "geojson")
        .convert(
            &c,
            &fx("rfc7946_example.geojson"),
            "shp",
            &json!({"to_crs": "EPSG:3857"}),
        )
        .unwrap();
    let mi = shp.inspect(&c, &merc.outputs[0].path, &json!({})).unwrap();
    let bx = mi.summary["bbox_native"][0].as_f64().unwrap();
    assert!((bx - 11_131_949.08).abs() < 1.0, "{bx}");
    assert_eq!(mi.summary["crs"]["geographic"], false);
    let back = shp
        .convert(&c, &merc.outputs[0].path, "geojson", &json!({}))
        .unwrap();
    let bi = fmt(&r, "geojson")
        .inspect(&c, &back.outputs[0].path, &json!({}))
        .unwrap();
    let bb = bi.summary["bbox_native"][0].as_f64().unwrap();
    assert!((bb - 100.0).abs() < 1e-6, "{bb}");
    // png via convert
    let p = fmt(&r, "kml")
        .convert(&c, &fx("KML_Samples.kml"), "png", &json!({}))
        .unwrap();
    keep(&first_png(&p));
}

#[test]
fn kml_and_kmz_inspect() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let a = fmt(&r, "kml")
        .inspect(&c, &fx("KML_Samples.kml"), &json!({}))
        .unwrap();
    let b = fmt(&r, "kml")
        .inspect(&c, &fx("KML_Samples.kmz"), &json!({}))
        .unwrap();
    assert_eq!(a.summary["feature_count"], b.summary["feature_count"]);
    let n = a.summary["feature_count"].as_u64().unwrap();
    assert!(n >= 15, "{n}");
    assert_eq!(a.summary["crs"]["epsg"], 4326);
    let tree = a.summary["tree"].to_string();
    assert!(
        tree.contains("Placemarks") && tree.contains("Polygons"),
        "{tree}"
    );
    let q = fmt(&r, "kml")
        .query(
            &c,
            &fx("KML_Samples.kml"),
            &json!({"where": [{"field": "name", "op": "icontains", "value": "pentagon"}]}),
        )
        .unwrap();
    assert_eq!(q.summary["matched"], 1);
    assert!(
        q.summary["rows"][0]["properties"]["folder"]
            .as_str()
            .unwrap()
            .contains("/Polygons"),
        "{}",
        q.summary["rows"][0]
    );
}

#[test]
fn kml_edit_keeps_styles() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let out = d.path().join("edited.kml");
    let e = fmt(&r, "kml")
        .edit(&c, &fx("KML_Samples.kml"), &json!({"where": {"name": "The Pentagon"}, "set": {"status": "reviewed", "description": "checked"}, "out": out.to_str().unwrap()}))
        .unwrap();
    assert_eq!(e.summary["matched"], 1);
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.matches("<Style").count() >= 5, "styles survive");
    let q = fmt(&r, "kml")
        .query(&c, &out, &json!({"where": {"status": "reviewed"}}))
        .unwrap();
    assert_eq!(q.summary["matched"], 1);
    assert_eq!(q.summary["rows"][0]["properties"]["name"], "The Pentagon");
    assert_eq!(q.summary["rows"][0]["properties"]["description"], "checked");
    let before = fmt(&r, "kml")
        .inspect(&c, &fx("KML_Samples.kml"), &json!({}))
        .unwrap();
    let after = fmt(&r, "kml").inspect(&c, &out, &json!({})).unwrap();
    assert_eq!(
        before.summary["feature_count"],
        after.summary["feature_count"]
    );
    // KMZ edits stay KMZ.
    let outz = d.path().join("edited.kmz");
    fmt(&r, "kml")
        .edit(
            &c,
            &fx("KML_Samples.kmz"),
            &json!({"set": {"checked": true}, "out": outz.to_str().unwrap()}),
        )
        .unwrap();
    let q = fmt(&r, "kml")
        .query(&c, &outz, &json!({"where": {"checked": "true"}}))
        .unwrap();
    assert_eq!(q.summary["matched"], before.summary["feature_count"]);
}

#[test]
fn edit_then_diff_geojson_and_shapefile() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let shp = fmt(&r, "shapefile");
    // Shapefile edit: never touches the input; default target <stem>.edited.shp.
    let src_dir = d.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    for e in ["shp", "shx", "dbf", "prj", "cpg"] {
        std::fs::copy(
            fx(&format!("ne_110m_admin_0_countries.{e}")),
            src_dir.join(format!("countries.{e}")),
        )
        .unwrap();
    }
    let input = src_dir.join("countries.shp");
    let before_bytes = std::fs::read(input.with_extension("dbf")).unwrap();
    let e = shp.edit(&c, &input, &json!({"where": [{"field": "CONTINENT", "op": "=", "value": "Oceania"}], "set": {"REGION_UN": "Pacific", "REVIEWED": 1}})).unwrap();
    assert_eq!(e.summary["matched"], 7);
    assert_eq!(
        std::fs::read(input.with_extension("dbf")).unwrap(),
        before_bytes
    );
    let edited = src_dir.join("countries.edited.shp");
    assert_eq!(e.outputs[0].path, edited);
    let q = shp
        .query(
            &c,
            &edited,
            &json!({"where": {"REVIEWED": 1}, "fields": ["NAME", "REGION_UN"]}),
        )
        .unwrap();
    assert_eq!(q.summary["matched"], 7);
    assert_eq!(q.summary["rows"][0]["properties"]["REGION_UN"], "Pacific");
    // Diff by id field: 7 changed with the exact property changes listed, plus before/after PNGs.
    let df = shp
        .diff(&c, &input, &edited, &json!({"id_field": "ADM0_A3"}))
        .unwrap();
    let s = &df.summary;
    assert_eq!(s["changed_count"], 7, "{s}");
    assert_eq!(s["added_count"], 0);
    assert_eq!(s["removed_count"], 0);
    assert_eq!(s["fields_added"], json!(["REVIEWED"]));
    let ch = &s["changed"][0];
    assert_eq!(ch["geometry_changed"], false);
    assert_eq!(ch["properties_changed"]["REGION_UN"]["after"], "Pacific");
    let roles: Vec<_> = df.outputs.iter().map(|o| o.role.clone().unwrap()).collect();
    assert_eq!(roles, ["before", "after"]);
    for o in &df.outputs {
        assert_eq!(png_size(&o.path).0, 1600);
        keep(&o.path);
    }
    // GeoJSON: drop one feature, add one, change one; hash-based pairing.
    let gj_dir = d.path().join("gj");
    std::fs::create_dir_all(&gj_dir).unwrap();
    let a = gj_dir.join("a.geojson");
    std::fs::copy(fx("rfc7946_example.geojson"), &a).unwrap();
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&a).unwrap()).unwrap();
    let feats = v["features"].as_array_mut().unwrap();
    feats.remove(0);
    feats[0]["properties"]["prop0"] = json!("changed");
    feats.push(json!({"type": "Feature", "geometry": {"type": "Point", "coordinates": [104.5, 0.8]}, "properties": {"prop0": "new"}}));
    let b = gj_dir.join("b.geojson");
    std::fs::write(&b, v.to_string()).unwrap();
    let df = fmt(&r, "geojson").diff(&c, &a, &b, &json!({})).unwrap();
    let s = &df.summary;
    assert_eq!(
        (
            s["added_count"].as_u64(),
            s["removed_count"].as_u64(),
            s["changed_count"].as_u64(),
            s["unchanged_count"].as_u64()
        ),
        (Some(1), Some(1), Some(1), Some(1)),
        "{s}"
    );
    assert_eq!(s["removed"][0]["geometry_type"], "Point");
    assert_eq!(
        s["changed"][0]["properties_changed"]["prop0"]["before"],
        "value0"
    );
    // GeoJSON edit writes <stem>.edited.geojson.
    let e = fmt(&r, "geojson")
        .edit(
            &c,
            &a,
            &json!({"contains_point": [100.5, 0.5], "set": {"inside": true}}),
        )
        .unwrap();
    assert_eq!(e.summary["matched"], 1);
    assert!(gj_dir.join("a.edited.geojson").exists());
}

// ---------------------------------------------------------------- GeoTIFF

#[test]
fn geotiff_inspect() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let g = fmt(&r, "geotiff");
    let s = g.inspect(&c, &fx("byte.tif"), &json!({})).unwrap().summary;
    assert_eq!(
        (
            s["width"].as_u64(),
            s["height"].as_u64(),
            s["bands"].as_u64()
        ),
        (Some(20), Some(20), Some(1))
    );
    assert_eq!(s["dtype"], "uint8");
    assert_eq!(s["crs"]["epsg"], 26711);
    assert_eq!(s["stats"][0]["stats"]["min"], 74.0);
    assert_eq!(s["stats"][0]["stats"]["max"], 255.0);
    assert_eq!(s["transform"]["pixel_size"], json!([60.0, -60.0]));
    let b = s["bbox_wgs84"].as_array().unwrap();
    assert!(
        b[0].as_f64().unwrap() < -117.6 && b[0].as_f64().unwrap() > -117.7,
        "{b:?}"
    );
    let s = g.inspect(&c, &fx("n43.tif"), &json!({})).unwrap().summary;
    assert_eq!(s["dtype"], "int16");
    assert_eq!(s["crs"]["epsg"], 4326);
    assert!(s["stats"][0]["stats"]["max"].as_f64().unwrap() > 100.0);
    let s = g
        .inspect(&c, &fx("rgbsmall.tif"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["bands"], 3);
    let s = g
        .inspect(&c, &fx("float32.tif"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["dtype"], "float32");
}

#[test]
fn geotiff_query_points_and_window() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let g = fmt(&r, "geotiff");
    // byte.tif origin (440720, 3751320), 60 m pixels: native point in pixel (0,0) and (3,2).
    let q = g.query(&c, &fx("byte.tif"), &json!({"coords": "native", "points": [[440750.0, 3751290.0], [440720.0 + 3.5 * 60.0, 3751320.0 - 2.5 * 60.0], [0.0, 0.0]]})).unwrap();
    let rows = q.summary["samples"].as_array().unwrap();
    assert_eq!(rows[0]["pixel"], json!([0, 0]));
    assert_eq!(rows[0]["values"][0], 107.0);
    assert_eq!(rows[1]["pixel"], json!([3, 2]));
    assert_eq!(rows[2]["inside"], false);
    let q = g
        .query(
            &c,
            &fx("byte.tif"),
            &json!({"coords": "pixel", "window": {"col": 0, "row": 0, "width": 20, "height": 20}}),
        )
        .unwrap();
    assert_eq!(q.summary["window"]["bands"][0]["stats"]["valid"], 400);
    assert_eq!(q.summary["window"]["bands"][0]["stats"]["min"], 74.0);
    // Lon/lat point on the DEM.
    let q = g
        .query(&c, &fx("n43.tif"), &json!({"points": [[-79.5, 43.5]]}))
        .unwrap();
    assert_eq!(q.summary["samples"][0]["inside"], true);
    assert!(q.summary["samples"][0]["values"][0].is_number());
}

#[test]
fn geotiff_render_convert_diff() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let g = fmt(&r, "geotiff");
    let out = g
        .render(&c, &fx("n43.tif"), &json!({"band_label": "elevation (m)"}))
        .unwrap();
    assert_eq!(out.summary["style"], "hillshade");
    // Lake Ontario (flat at the minimum) is water; the relief gets a reported z-factor.
    let wf = out.summary["water_fraction"].as_f64().unwrap();
    assert!(wf > 0.2 && wf < 0.6, "{wf}");
    assert!(out.summary["z_factor"].as_f64().unwrap() >= 1.0);
    let off = g
        .render(&c, &fx("n43.tif"), &json!({"water": "off", "z_factor": 3}))
        .unwrap();
    assert_eq!(off.summary["water_fraction"], 0.0);
    assert_eq!(off.summary["z_factor"], 3.0);
    let p = first_png(&out);
    assert_eq!(png_size(&p).0, 1600);
    keep(&p);
    let out = g.render(&c, &fx("rgbsmall.tif"), &json!({})).unwrap();
    assert_eq!(out.summary["style"], "rgb");
    keep(&first_png(&out));
    let out = g
        .render(&c, &fx("byte.tif"), &json!({"style": "viridis"}))
        .unwrap();
    keep(&first_png(&out));
    // convert → png (raster pixels + world file) and csv
    let out = g.convert(&c, &fx("byte.tif"), "png", &json!({})).unwrap();
    assert_eq!(png_size(&out.outputs[0].path), (20, 20));
    let pgw = std::fs::read_to_string(&out.outputs[1].path).unwrap();
    assert_eq!(pgw.lines().next().unwrap(), "60");
    // Subsampled read path (strip streaming, every 2nd pixel): pixel size doubles in the world file.
    let out = g
        .convert(&c, &fx("byte.tif"), "png", &json!({"max_width": 10}))
        .unwrap();
    assert_eq!(png_size(&out.outputs[0].path), (10, 10));
    assert_eq!(
        std::fs::read_to_string(&out.outputs[1].path)
            .unwrap()
            .lines()
            .next()
            .unwrap(),
        "120"
    );
    let out = g.convert(&c, &fx("byte.tif"), "csv", &json!({})).unwrap();
    assert_eq!(
        std::fs::read_to_string(&out.outputs[0].path)
            .unwrap()
            .lines()
            .count(),
        401
    );
    // diff: identical vs. different grids
    let df = g
        .diff(&c, &fx("byte.tif"), &fx("byte.tif"), &json!({}))
        .unwrap();
    assert_eq!(df.summary["identical"], true);
    assert_eq!(df.outputs.len(), 2);
    assert!(
        g.diff(&c, &fx("byte.tif"), &fx("n43.tif"), &json!({}))
            .is_err()
    );
    assert!(!g.info().ops.contains(&Op::Edit));
}

/// Optional large raster (set GIS_LARGE_TIF); skipped when absent.
#[test]
fn large_geotiff_is_sampled_within_deadline() {
    let Ok(p) = std::env::var("GIS_LARGE_TIF") else {
        return;
    };
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let g = fmt(&r, "geotiff");
    let s = g.inspect(&c, Path::new(&p), &json!({})).unwrap().summary;
    assert!(s["width"].as_u64().unwrap() > 0);
    let out = g.render(&c, Path::new(&p), &json!({})).unwrap();
    keep(&first_png(&out));
}

// ---------------------------------------------------------------- GeoPackage

#[test]
fn geopackage_inspect_query_render_convert() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    assert_eq!(
        r.detect(&fx("poly_golden.gpkg")).unwrap().info().id,
        "geopackage"
    );
    assert_eq!(
        r.detect(&fx("byte_tiles.gpkg")).unwrap().info().id,
        "geopackage"
    );
    let g = fmt(&r, "geopackage");
    // GDAL's poly golden file: 10 polygons in British National Grid.
    let s = g
        .inspect(&c, &fx("poly_golden.gpkg"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["feature_count"], 10);
    assert_eq!(s["geometry_types"], json!({"Polygon": 10}));
    assert_eq!(s["crs"]["epsg"], 27700);
    assert_eq!(s["contents"][0]["table"], "poly");
    assert_eq!(s["contents"][0]["rows"], 10);
    let fields: Vec<(&str, &str)> = s["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["name"].as_str().unwrap(), f["type"].as_str().unwrap()))
        .collect();
    assert_eq!(
        fields,
        [
            ("AREA", "number"),
            ("EAS_ID", "integer"),
            ("PRFEDEA", "string")
        ]
    );
    let b = s["bbox_native"].as_array().unwrap();
    assert!((b[0].as_f64().unwrap() - 478315.53).abs() < 0.01, "{b:?}");
    let q = g
        .query(
            &c,
            &fx("poly_golden.gpkg"),
            &json!({"where": {"EAS_ID": 168}}),
        )
        .unwrap();
    assert_eq!(q.summary["matched"], 1);
    assert_eq!(q.summary["rows"][0]["id"], "1");
    assert_eq!(q.summary["rows"][0]["properties"]["PRFEDEA"], "35043411");
    assert!(
        (q.summary["rows"][0]["properties"]["AREA"].as_f64().unwrap() - 215229.266).abs() < 1e-6
    );
    let out = g
        .render(
            &c,
            &fx("poly_golden.gpkg"),
            &json!({"color_by": "AREA", "label_by": "EAS_ID"}),
        )
        .unwrap();
    keep(&first_png(&out));
    let gj = g
        .convert(&c, &fx("poly_golden.gpkg"), "geojson", &json!({}))
        .unwrap();
    assert!(
        gj.summary["reprojected_to"]
            .as_str()
            .unwrap()
            .contains("WGS")
    );
    let back = fmt(&r, "geojson")
        .inspect(&c, &gj.outputs[0].path, &json!({}))
        .unwrap();
    assert_eq!(back.summary["feature_count"], 10);
    // Generated file: 300 points over interior B-tree pages, and a 3000-vertex LineString Z on overflow pages.
    let s = g
        .inspect(&c, &fx("gpkg_mixed.gpkg"), &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["feature_count"], 300);
    assert_eq!(s["contents"].as_array().unwrap().len(), 2);
    let q = g
        .query(
            &c,
            &fx("gpkg_mixed.gpkg"),
            &json!({"where": {"rank": 0}, "limit": 5}),
        )
        .unwrap();
    assert_eq!(q.summary["matched"], 43);
    let q = g
        .query(
            &c,
            &fx("gpkg_mixed.gpkg"),
            &json!({"nearest": {"point": [0.1, 37.1], "n": 1}}),
        )
        .unwrap();
    assert_eq!(q.summary["rows"][0]["properties"]["name"], "place 40");
    let s = g
        .inspect(&c, &fx("gpkg_mixed.gpkg"), &json!({"layer": "track"}))
        .unwrap()
        .summary;
    assert_eq!(s["geometry_types"], json!({"LineString": 1}));
    let b = s["bbox_native"].as_array().unwrap();
    assert_eq!(
        (b[0].as_f64().unwrap(), b[2].as_f64().unwrap()),
        (-5.0, 15.0)
    );
    assert!(
        g.query(&c, &fx("gpkg_mixed.gpkg"), &json!({"layer": "nope"}))
            .is_err()
    );
    // Tiles-only GeoPackage: the tile matrix set is described; feature ops say why they cannot run.
    let s = g
        .inspect(&c, &fx("byte_tiles.gpkg"), &json!({}))
        .unwrap()
        .summary;
    let ts = &s["tile_sets"][0];
    assert_eq!(ts["table"], "byte");
    assert_eq!(ts["srs"], "NAD27 / UTM zone 11N");
    assert_eq!(ts["zoom_levels"][0]["matrix"], json!([1, 1]));
    assert_eq!(ts["zoom_levels"][0]["tiles_stored"], 1);
    assert!(matches!(
        g.render(&c, &fx("byte_tiles.gpkg"), &json!({})),
        Err(formats::FmtError::Args(_))
    ));
}

#[test]
fn geopackage_diff_by_fid() {
    let r = reg();
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let df = fmt(&r, "geopackage")
        .diff(
            &c,
            &fx("poly_golden.gpkg"),
            &fx("poly_edited.gpkg"),
            &json!({"id_field": "fid"}),
        )
        .unwrap();
    let s = &df.summary;
    assert_eq!(
        (
            s["added_count"].as_u64(),
            s["removed_count"].as_u64(),
            s["changed_count"].as_u64()
        ),
        (Some(1), Some(1), Some(1)),
        "{s}"
    );
    assert_eq!(s["removed"][0]["key"], "3");
    assert_eq!(s["added"][0]["key"], "11");
    assert_eq!(s["changed"][0]["key"], "5");
    assert_eq!(
        s["changed"][0]["properties_changed"]["AREA"]["after"],
        999.5
    );
    assert_eq!(df.outputs.len(), 2);
    keep(&df.outputs[1].path);
}
