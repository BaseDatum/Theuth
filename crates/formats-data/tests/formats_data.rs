//! End-to-end tests of every data format and op on real files (see tests/fixtures/SOURCES.md).

use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, Format, OpResult, Registry};
use serde_json::{Value, json};

fn registry() -> Registry {
    let mut r = Registry::new();
    formats_data::register(&mut r);
    r
}

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

struct T {
    _dir: tempfile::TempDir,
    ctx: Ctx,
    reg: Registry,
}

fn setup() -> T {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = Ctx::new(dir.path(), Duration::from_secs(120)).expect("ctx");
    T {
        _dir: dir,
        ctx,
        reg: registry(),
    }
}

impl T {
    fn fmt(&self, p: &Path) -> &dyn Format {
        self.reg
            .detect(p)
            .unwrap_or_else(|e| panic!("detect {}: {e}", p.display()))
    }
    fn inspect(&self, p: &Path) -> OpResult {
        self.fmt(p)
            .inspect(&self.ctx, p, &json!({}))
            .expect("inspect")
    }
    fn query(&self, p: &Path, a: Value) -> OpResult {
        self.fmt(p)
            .query(&self.ctx, p, &a)
            .unwrap_or_else(|e| panic!("query {a}: {e}"))
    }
    fn render(&self, p: &Path, a: Value) -> OpResult {
        self.fmt(p)
            .render(&self.ctx, p, &a)
            .unwrap_or_else(|e| panic!("render {a}: {e}"))
    }
    fn convert(&self, p: &Path, to: &str, a: Value) -> OpResult {
        self.fmt(p)
            .convert(&self.ctx, p, to, &a)
            .unwrap_or_else(|e| panic!("convert {to} {a}: {e}"))
    }
    fn diff(&self, a: &Path, b: &Path, args: Value) -> OpResult {
        self.fmt(a)
            .diff(&self.ctx, a, b, &args)
            .unwrap_or_else(|e| panic!("diff: {e}"))
    }
}

fn assert_png(r: &OpResult) -> PathBuf {
    let png = r
        .outputs
        .iter()
        .find(|o| o.path.extension().is_some_and(|e| e == "png"))
        .expect("png output");
    let bytes = std::fs::read(&png.path).expect("png file");
    assert!(
        bytes.starts_with(b"\x89PNG"),
        "not a PNG: {}",
        png.path.display()
    );
    assert!(bytes.len() > 2000, "suspiciously small PNG");
    png.path.clone()
}

fn col(rows: &Value, name: &str) -> Vec<Value> {
    rows.as_array()
        .expect("rows")
        .iter()
        .map(|r| r[name].clone())
        .collect()
}

fn output(r: &OpResult, ext: &str) -> PathBuf {
    r.outputs
        .iter()
        .find(|o| o.path.extension().is_some_and(|e| e == ext))
        .unwrap_or_else(|| panic!("no .{ext} output"))
        .path
        .clone()
}

// ------------------------------------------------------------------------------------------------------------------
// Parquet

#[test]
fn parquet_detect_and_inspect() {
    let t = setup();
    let p = fx("alltypes_plain.parquet");
    assert_eq!(t.fmt(&p).info().id, "parquet");
    let s = t.inspect(&p).summary;
    assert_eq!(s["rows"], 8);
    assert_eq!(s["columns"], 11);
    assert_eq!(s["preview"].as_array().unwrap().len(), 5);
    let names: Vec<&str> = s["schema"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"id") && names.contains(&"timestamp_col"),
        "{names:?}"
    );

    let s = t.inspect(&fx("alltypes_tiny_pages_plain.parquet")).summary;
    assert_eq!(s["rows"], 7300);
    let id = &s["column_chunks"][0];
    assert_eq!(id["path"], "id");
    assert_eq!(id["min"], "0");
    assert_eq!(id["max"], "7299");

    let s = t.inspect(&fx("datapage_v2.snappy.parquet")).summary;
    assert_eq!(s["column_chunks"][0]["compression"], "SNAPPY");
    assert_eq!(s["column_chunks"][0]["null_count"], 1);
}

#[test]
fn parquet_query_filter_sort_head_tail_sample() {
    let t = setup();
    let p = fx("alltypes_tiny_pages_plain.parquet");
    let r = t.query(
        &p,
        json!({"where": "id >= 7290", "columns": ["id", "int_col"], "sort": "-id", "limit": 3}),
    );
    assert_eq!(
        col(&r.summary["rows"], "id"),
        vec![json!(7299), json!(7298), json!(7297)]
    );
    assert_eq!(r.summary["matched"], 10);
    assert_eq!(r.summary["columns"], json!(["id", "int_col"]));

    // Structured AND/OR filter.
    let r = t.query(
        &p,
        json!({"where": {"any": [{"col": "id", "op": "lt", "value": 2}, {"all": [{"col": "id", "op": "gt", "value": 7297}, {"col": "bool_col", "op": "eq", "value": true}]}]},
               "columns": ["id"], "sort": "id", "count": true}),
    );
    assert_eq!(
        col(&r.summary["rows"], "id"),
        vec![json!(0), json!(1), json!(7298)]
    );

    // String ops and `in`.
    let r = t.query(&p, json!({"where": [{"col": "string_col", "op": "in", "value": ["3", "4"]}, {"col": "id", "op": "lt", "value": 20}], "columns": ["id", "string_col"], "count": true}));
    assert_eq!(r.summary["matched"], 4);

    // Large head: JSON capped at max_rows, CSV holds all rows.
    let r = t.query(&p, json!({"limit": 1000, "columns": ["id", "float_col"]}));
    assert_eq!(r.summary["returned"], 1000);
    assert_eq!(r.summary["rows"].as_array().unwrap().len(), t.ctx.max_rows);
    assert!(r.truncated);
    let csv = std::fs::read_to_string(output(&r, "csv")).unwrap();
    assert_eq!(csv.lines().count(), 1001);

    let a = fx("alltypes_plain.parquet");
    let r = t.query(&a, json!({"tail": 2, "columns": ["id"]}));
    assert_eq!(r.summary["mode"], "tail");
    assert_eq!(col(&r.summary["rows"], "id"), vec![json!(0), json!(1)]);
    let r = t.query(&a, json!({"sample": 3, "seed": 7, "columns": ["id"]}));
    let mut ids: Vec<i64> = col(&r.summary["rows"], "id")
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 3);
    let r = t.query(&a, json!({"offset": 2, "limit": 2, "columns": ["id"]}));
    assert_eq!(col(&r.summary["rows"], "id"), vec![json!(6), json!(7)]);
}

#[test]
fn parquet_group_by_and_stats() {
    let t = setup();
    let p = fx("alltypes_tiny_pages_plain.parquet");
    let r = t.query(&p, json!({"group_by": "bool_col", "agg": ["count", "mean(int_col)", "max(id)", "nunique(string_col)"], "sort": "bool_col"}));
    let rows = r.summary["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["bool_col"], "false");
    assert_eq!(rows[0]["count"], 3650);
    assert_eq!(rows[1]["count"], 3650);
    assert_eq!(rows[0]["nunique(string_col)"], 5);
    assert!(rows[0]["mean(int_col)"].as_f64().is_some());

    let r = t.query(
        &p,
        json!({"group_by": ["month"], "agg": "sum(int_col)", "limit": 3}),
    );
    assert_eq!(r.summary["groups"], 3);

    let r = t.query(&p, json!({"stats": true}));
    let c = &r.summary["columns"];
    assert_eq!(r.summary["rows"], 7300);
    assert_eq!(c["id"]["min"], 0.0);
    assert_eq!(c["id"]["max"], 7299.0);
    assert_eq!(c["string_col"]["distinct"], 10);
    let r = t.query(&p, json!({"stats": ["float_col"], "where": "id < 10"}));
    assert_eq!(r.summary["columns"]["float_col"]["count"], 10);
}

#[test]
fn parquet_render_line_hist_bar() {
    let t = setup();
    let p = fx("alltypes_tiny_pages_plain.parquet");
    let r = t.render(&p, json!({}));
    assert_eq!(r.summary["points"], 7300);
    assert_png(&r);
    assert!(
        r.outputs
            .iter()
            .any(|o| o.path.extension().is_some_and(|e| e == "svg"))
    );
    let r = t.render(
        &p,
        json!({"kind": "scatter", "x": "id", "y": "double_col", "where": "id < 500"}),
    );
    assert_eq!(r.summary["points"], 500);
    assert_png(&r);
    let r = t.render(&p, json!({"kind": "hist", "y": "float_col", "bins": 10}));
    assert_eq!(r.summary["values"]["count"], 7300);
    assert_png(&r);
    let r = t.render(
        &p,
        json!({"kind": "bar", "x": "string_col", "y": "int_col"}),
    );
    assert_eq!(r.summary["bars"], 10);
    assert_png(&r);
    // Timestamp x axis.
    let r = t.render(
        &fx("alltypes_plain.parquet"),
        json!({"x": "timestamp_col", "y": ["id"]}),
    );
    assert_png(&r);
}

#[test]
fn parquet_convert_all_targets() {
    let t = setup();
    let p = fx("alltypes_plain.parquet");
    let csv = output(&t.convert(&p, "csv", json!({})), "csv");
    assert_eq!(std::fs::read_to_string(&csv).unwrap().lines().count(), 9);
    let tsv = output(
        &t.convert(&p, "tsv", json!({"columns": ["id", "string_col"]})),
        "tsv",
    );
    assert_eq!(
        std::fs::read_to_string(&tsv)
            .unwrap()
            .lines()
            .next()
            .unwrap(),
        "id\tstring_col"
    );
    let json_out = output(&t.convert(&p, "json", json!({"where": "id > 3"})), "json");
    let v: Value = serde_json::from_slice(&std::fs::read(&json_out).unwrap()).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 4);
    let r = t.convert(&p, "json", json!({"limit": 2}));
    assert!(r.truncated);
    let jl = output(&t.convert(&p, "jsonl", json!({})), "jsonl");
    assert_eq!(std::fs::read_to_string(&jl).unwrap().lines().count(), 8);
    let arrow = output(&t.convert(&p, "feather", json!({})), "arrow");
    assert_eq!(t.fmt(&arrow).info().id, "arrow");
    assert_eq!(t.inspect(&arrow).summary["rows"], 8);
    let pq = output(
        &t.convert(
            &p,
            "parquet",
            json!({"compression": "snappy", "columns": ["id", "double_col"]}),
        ),
        "parquet",
    );
    let s = t.inspect(&pq).summary;
    assert_eq!(s["rows"], 8);
    assert_eq!(s["columns"], 2);
    assert_eq!(s["column_chunks"][0]["compression"], "SNAPPY");
    // Nested lists survive a Parquet round trip and render as text in JSON.
    let nested = fx("nested_lists.snappy.parquet");
    let out = output(&t.convert(&nested, "parquet", json!({})), "parquet");
    assert_eq!(t.inspect(&out).summary["rows"], 3);
    let r = t.query(&nested, json!({}));
    assert!(r.summary["rows"][0]["a"].as_str().unwrap().starts_with('['));
    // convert to png = render
    assert_png(&t.convert(&p, "png", json!({"y": "id"})));
}

#[test]
fn parquet_vs_csv_diff_by_key_and_position() {
    let t = setup();
    let p = fx("alltypes_tiny_pages_plain.parquet");
    // B: the first 100 rows as CSV, with one value edited and one row dropped.
    let csv = output(
        &t.convert(
            &p,
            "csv",
            json!({"where": "id < 100", "columns": ["id", "int_col", "string_col"]}),
        ),
        "csv",
    );
    let text = std::fs::read_to_string(&csv).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let i = lines.iter().position(|l| l.starts_with("42,")).unwrap();
    let parts: Vec<&str> = lines[i].split(',').collect();
    lines[i] = format!("{},{},changed", parts[0], parts[1]);
    let j = lines.iter().position(|l| l.starts_with("7,")).unwrap();
    lines.remove(j);
    let b = t.ctx.out_dir.join("edited.csv");
    std::fs::write(&b, lines.join("\n") + "\n").unwrap();
    assert_eq!(t.fmt(&b).info().id, "csv");

    let a = output(
        &t.convert(
            &p,
            "parquet",
            json!({"where": "id < 100", "columns": ["id", "int_col", "string_col"]}),
        ),
        "parquet",
    );
    let r = t.diff(&a, &b, json!({"key": "id"}));
    let k = &r.summary["rows_by_key"];
    assert_eq!(k["removed"], 1);
    assert_eq!(k["removed_keys"], json!(["7"]));
    assert_eq!(k["added"], 0);
    assert_eq!(k["changed"], 1);
    assert_eq!(k["changed_rows"][0]["key"], "42");
    assert_eq!(k["changed_rows"][0]["cells"][0]["column"], "string_col");
    assert_eq!(k["changed_rows"][0]["cells"][0]["after"], "changed");
    assert_eq!(r.summary["rows"]["delta"], -1);
    // CSV infers Int64 where Parquet has Int32.
    assert!(
        r.summary["schema_changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["column"] == "id" && c["change"] == "type_changed")
    );
    assert!(output(&r, "csv").exists());
    assert_eq!(r.summary["identical"], false);

    // CSV side ops.
    let s = t.inspect(&b).summary;
    assert_eq!(s["rows"], 99);
    assert_eq!(s["delimiter"], ",");
    let r = t.query(&b, json!({"where": "string_col == 'changed'"}));
    assert_eq!(col(&r.summary["rows"], "id"), vec![json!(42)]);
    assert_png(&t.render(&b, json!({"x": "id", "y": "int_col"})));

    // Positional diff of a file with itself.
    let r = t.diff(&a, &a, json!({}));
    assert_eq!(r.summary["identical"], true);
    assert_eq!(r.summary["rows_by_position"]["changed"], 0);
}

// ------------------------------------------------------------------------------------------------------------------
// Arrow IPC / Feather

#[test]
fn arrow_file_and_stream() {
    let t = setup();
    let f = fx("generated_primitive.arrow_file");
    let s = fx("generated_primitive.arrows");
    assert_eq!(t.fmt(&f).info().id, "arrow");
    assert_eq!(t.fmt(&s).info().id, "arrow");
    let fi = t.inspect(&f).summary;
    let si = t.inspect(&s).summary;
    assert_eq!(fi["ipc_layout"], "file (Feather v2)");
    assert_eq!(si["ipc_layout"], "stream");
    assert_eq!(fi["rows"], si["rows"]);
    assert!(fi["rows"].as_u64().unwrap() > 0);
    assert_eq!(fi["columns"], 30);

    let r = t.query(&f, json!({"where": {"col": "int32_nullable", "op": "not_null"}, "columns": ["int32_nullable", "utf8_nullable"], "count": true}));
    let rows = r.summary["rows"].as_array().unwrap();
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|r| r["int32_nullable"].is_i64()));
    let r = t.query(
        &f,
        json!({"stats": ["float64_nullable", "utf8_nonnullable"]}),
    );
    assert!(
        r.summary["columns"]["float64_nullable"]["nulls"]
            .as_u64()
            .unwrap()
            > 0
    );

    assert_png(&t.render(&f, json!({"y": ["float64_nonnullable"], "kind": "scatter"})));
    let pq = output(&t.convert(&s, "parquet", json!({})), "parquet");
    assert_eq!(t.inspect(&pq).summary["rows"], fi["rows"]);

    let r = t.diff(&f, &s, json!({}));
    assert_eq!(r.summary["identical"], true, "{}", r.summary);
}

// ------------------------------------------------------------------------------------------------------------------
// HDF5

#[test]
fn hdf5_inspect_tree_and_filters() {
    let t = setup();
    let s = t.inspect(&fx("nested.h5")).summary;
    assert_eq!(s["arrays"], 3);
    assert_eq!(s["groups"], 4);
    assert_eq!(
        s["preview"]["/group1/subgroup/data"],
        json!([4.0, 5.0, 6.0])
    );
    let s = t.inspect(&fx("shuf.h5")).summary;
    let v = &s["tree"][1];
    assert_eq!(v["path"], "/values");
    assert_eq!(v["shape"], json!([100, 100]));
    assert_eq!(v["attrs"]["_filters"], json!(["Shuffle", "Deflate"]));
    assert_eq!(t.inspect(&fx("btv2.h5")).summary["tree"][1]["dtype"], "i32");
    assert_eq!(t.inspect(&fx("oldv1.h5")).summary["total_elements"], 20);
}

#[test]
fn hdf5_query_hyperslabs_and_stats() {
    let t = setup();
    let p = fx("shuf.h5");
    let first = t.inspect(&p).summary["preview"]["/values"].clone();
    let r = t.query(&p, json!({"var": "/values", "slice": "0:2, 0:3"}));
    assert_eq!(r.summary["returned"], 6);
    assert_eq!(r.summary["columns"], json!(["dim0", "dim1", "values"]));
    let vals = col(&r.summary["rows"], "values");
    assert_eq!(vals[..3], first.as_array().unwrap()[..3]);
    // Strided, negative and index selections (chunked + filtered storage).
    let r = t.query(
        &p,
        json!({"var": "values", "slice": [[0, 100, 50], "::50"]}),
    );
    assert_eq!(r.summary["returned"], 4);
    assert_eq!(
        col(&r.summary["rows"], "dim1"),
        vec![json!(0), json!(50), json!(0), json!(50)]
    );
    let r = t.query(&p, json!({"var": "values", "slice": "-1, 98:"}));
    assert_eq!(r.summary["columns"], json!(["dim1", "values"]));
    assert_eq!(col(&r.summary["rows"], "dim1"), vec![json!(98), json!(99)]);
    // Filter on the values, group-by over a dimension.
    let r = t.query(
        &p,
        json!({"var": "values", "where": "values > 3.5", "count": true}),
    );
    assert!(r.summary["matched"].as_u64().unwrap() >= 1);
    let r = t.query(
        &fx("oldv1.h5"),
        json!({"var": "data", "group_by": "dim0", "agg": "sum(data)", "sort": "dim0"}),
    );
    assert_eq!(r.summary["rows"][0]["sum(data)"], 10.0);
    assert_eq!(r.summary["groups"], 4);
    // Stats for every array, and for one selection.
    let r = t.query(&fx("nested.h5"), json!({"stats": true}));
    assert_eq!(r.summary["arrays"]["/group2/data"]["mean"], 8.0);
    let r = t.query(&p, json!({"var": "values", "slice": "0:10", "stats": true}));
    assert_eq!(r.summary["columns"]["values"]["count"], 1000);
}

#[test]
fn hdf5_render_convert() {
    let t = setup();
    let r = t.render(&fx("shuf.h5"), json!({}));
    assert_eq!(r.summary["kind"], "heatmap");
    assert_eq!(r.summary["image_rows"], 100);
    assert_png(&r);
    let r = t.render(&fx("shuf.h5"), json!({"kind": "hist", "bins": 40}));
    assert_eq!(r.summary["values"]["count"], 10000);
    assert_png(&r);
    let r = t.render(&fx("nested.h5"), json!({"var": "/group1/data"}));
    assert_eq!(r.summary["kind"], "line");
    assert_png(&r);
    let r = t.render(&fx("oldv1.h5"), json!({"slice": "2"}));
    assert_eq!(r.summary["kind"], "line");
    let csv = output(&t.convert(&fx("oldv1.h5"), "csv", json!({})), "csv");
    let text = std::fs::read_to_string(csv).unwrap();
    assert_eq!(text.lines().count(), 21);
    assert_eq!(text.lines().next().unwrap(), "dim0,dim1,data");
    let pq = output(
        &t.convert(&fx("shuf.h5"), "parquet", json!({"slice": "0:10"})),
        "parquet",
    );
    assert_eq!(t.inspect(&pq).summary["rows"], 1000);
}

#[test]
fn hdf5_diff_tree_and_values() {
    let t = setup();
    let r = t.diff(&fx("oldv1.h5"), &fx("btv2.h5"), json!({}));
    let c = &r.summary["metadata_changed"][0];
    assert_eq!(c["path"], "/data");
    assert_eq!(c["dtype"], json!({"before": "f64", "after": "i32"}));
    assert_eq!(c["shape"], json!({"before": [4, 5], "after": [4, 6]}));
    let r = t.diff(
        &fx("nested.h5"),
        &fx("oldv1.h5"),
        json!({"metadata_only": true}),
    );
    assert_eq!(r.summary["removed"].as_array().unwrap().len(), 6);
    assert_eq!(r.summary["added"][0]["path"], "/data");
    assert_eq!(
        t.diff(&fx("shuf.h5"), &fx("shuf.h5"), json!({})).summary["identical"],
        true
    );

    // Same layout, one value changed: data diff and before/after heatmaps on one scale.
    let mut vals: Vec<f64> = (0..20).map(f64::from).collect();
    vals[7] = 100.0;
    let mut b = hdf5_pure::FileBuilder::new();
    b.create_dataset("data")
        .with_f64_data(&vals)
        .with_shape(&[4, 5]);
    let edited = t.ctx.out_dir.join("oldv1-edited.h5");
    b.write(&edited).unwrap();
    let r = t.diff(&fx("oldv1.h5"), &edited, json!({"var": "/data"}));
    let d = &r.summary["data_changed"][0];
    assert_eq!(d["elements_changed"], 1);
    assert_eq!(d["first_changed_index"], json!([1, 2]));
    assert_eq!(d["max_abs_diff"], 93.0);
    let roles: Vec<_> = r.outputs.iter().filter_map(|o| o.role.clone()).collect();
    assert_eq!(roles, vec!["before", "after"]);
    for o in &r.outputs {
        assert!(std::fs::read(&o.path).unwrap().starts_with(b"\x89PNG"));
    }
}

// ------------------------------------------------------------------------------------------------------------------
// NetCDF

#[test]
fn netcdf_inspect_classic_and_nc4() {
    let t = setup();
    let p = fx("multi_var.nc");
    assert_eq!(t.fmt(&p).info().id, "netcdf");
    let s = t.inspect(&p).summary;
    assert_eq!(s["file"]["format"], "classic");
    assert_eq!(
        s["file"]["dimensions"]["/"][1],
        json!({"name": "y", "size": 4, "unlimited": false})
    );
    assert_eq!(s["arrays"], 3);
    assert_eq!(s["tree"][2]["dtype"], "float");
    let p = fx("nc4_basic.nc");
    assert_eq!(
        t.fmt(&p).info().id,
        "netcdf",
        "NetCDF-4 (HDF5 inside) must go to netcdf, not hdf5"
    );
    let s = t.inspect(&p).summary;
    assert_eq!(s["file"]["format"], "nc4");
    assert_eq!(s["tree"][1]["dims"], json!(["x", "y"]));
    assert_eq!(s["file"]["global_attrs"]["format"], "NetCDF-4");
}

#[test]
fn netcdf_query_with_coordinates() {
    let t = setup();
    let p = fx("nc4_basic.nc");
    let r = t.query(&p, json!({"var": "data", "slice": "1, 2:5"}));
    assert_eq!(r.summary["columns"], json!(["y", "data"]));
    assert_eq!(
        col(&r.summary["rows"], "y"),
        vec![json!(2.0), json!(3.0), json!(4.0)]
    );
    assert_eq!(
        col(&r.summary["rows"], "data"),
        vec![json!(12.0), json!(13.0), json!(14.0)]
    );
    let r = t.query(
        &fx("multi_var.nc"),
        json!({"vars": ["pressure", "humidity", "flag"], "where": "x == 2"}),
    );
    assert_eq!(r.summary["returned"], 4);
    assert_eq!(
        r.summary["columns"],
        json!(["x", "y", "pressure", "humidity", "flag"])
    );
    let r = t.query(&fx("multi_var.nc"), json!({"stats": true}));
    assert_eq!(r.summary["arrays"]["/pressure"]["max"], 11.0);
    let r = t.query(
        &p,
        json!({"var": "data", "group_by": "x", "agg": ["mean(data)"], "sort": "x"}),
    );
    assert_eq!(r.summary["rows"][4]["mean(data)"], 44.5);
}

#[test]
fn netcdf_render_convert_diff() {
    let t = setup();
    let p = fx("nc4_basic.nc");
    let r = t.render(&p, json!({}));
    assert_eq!(r.summary["kind"], "heatmap");
    assert_png(&r);
    let r = t.render(&p, json!({"var": "data", "slice": ":, 3"}));
    assert_eq!(r.summary["x"], "x");
    assert_png(&r);
    let pq = output(
        &t.convert(
            &fx("multi_var.nc"),
            "parquet",
            json!({"vars": ["pressure", "humidity"]}),
        ),
        "parquet",
    );
    assert_eq!(t.inspect(&pq).summary["rows"], 12);
    let csv = output(&t.convert(&p, "csv", json!({"var": "x"})), "csv");
    assert_eq!(std::fs::read_to_string(csv).unwrap().lines().count(), 6);

    let r = t.diff(&fx("multi_var.nc"), &p, json!({}));
    let removed: Vec<&str> = r.summary["removed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["path"].as_str().unwrap())
        .collect();
    assert_eq!(removed, vec!["/pressure", "/humidity", "/flag"]);
    assert_eq!(r.summary["added"].as_array().unwrap().len(), 3);
    assert_eq!(
        t.diff(&p, &p, json!({"var": "data"})).summary["identical"],
        true
    );
}

// ------------------------------------------------------------------------------------------------------------------
// MATLAB

#[test]
fn mat_inspect_v7_v73_structs_cells_tables_sparse() {
    let t = setup();
    let s7 = t.inspect(&fx("matlab_v7.mat")).summary;
    let s73 = t.inspect(&fx("matlab_v73.mat")).summary;
    assert_eq!(t.fmt(&fx("matlab_v73.mat")).info().id, "mat");
    assert_eq!(s7["file"]["version"], "V7");
    assert_eq!(s73["file"]["version"], "V73");
    assert_eq!(s7["preview"], s73["preview"]);
    assert_eq!(s7["preview"]["/st/nested/x"], json!(["deep"]));
    assert_eq!(s7["preview"]["/utf"], json!(["héllo €"]));
    let st = t.inspect(&fx("teststruct_7.4_GLNX86.mat")).summary;
    assert_eq!(
        st["tree"][1]["attrs"]["fields"],
        json!(["stringfield", "doublefield", "complexfield"])
    );
    assert_eq!(
        st["preview"]["/teststruct/stringfield"],
        json!(["Rats live on no evil star."])
    );
    let c = t.inspect(&fx("testcell_7.4_GLNX86.mat")).summary;
    assert_eq!(c["preview"]["/testcell{4}"], json!([1.0, 2.0, 3.0]));
    let tb = t.inspect(&fx("matlab_table_v7.mat")).summary;
    assert_eq!(tb["tree"][1]["attrs"]["class"], "table");
    assert_eq!(tb["tree"][1]["attrs"]["columns"], json!(["x", "n"]));
    let sp = t.inspect(&fx("matlab_sparse_v6.mat")).summary;
    let real = sp["tree"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["path"] == "/sp_real")
        .unwrap();
    assert_eq!(real["attrs"]["sparse"], true);
}

#[test]
fn mat_query_row_major_slices() {
    let t = setup();
    let p = fx("matlab_v7.mat");
    // m = [1 3 5; 2 4 6] in MATLAB; row 2 is [2 4 6].
    let r = t.query(&p, json!({"var": "/m", "slice": "1, :"}));
    assert_eq!(
        col(&r.summary["rows"], "m"),
        vec![json!(2.0), json!(4.0), json!(6.0)]
    );
    assert_eq!(r.summary["columns"], json!(["col", "m"]));
    let r = t.query(
        &fx("testmatrix_7.4_GLNX86.mat"),
        json!({"var": "testmatrix", "stats": true}),
    );
    assert_eq!(r.summary["columns"]["testmatrix"]["count"], 15);
    let r = t.query(&p, json!({"var": "/c{2}"}));
    assert_eq!(col(&r.summary["rows"], "c{2}"), vec![json!("ergo sum")]);
    let r = t.query(
        &fx("matlab_v73.mat"),
        json!({"var": "/st/fb", "where": "fb >= 2"}),
    );
    assert_eq!(r.summary["matched"], 3);
    let r = t.query(&p, json!({"stats": true}));
    assert_eq!(r.summary["arrays"]["/v"]["max"], 6.0);
}

#[test]
fn mat_render_convert_diff() {
    let t = setup();
    let r = t.render(&fx("testmatrix_7.4_GLNX86.mat"), json!({}));
    assert_eq!(r.summary["kind"], "heatmap");
    assert_png(&r);
    let r = t.render(&fx("matlab_v7.mat"), json!({"var": "/v"}));
    assert_eq!(r.summary["kind"], "line");
    assert_png(&r);
    let csv = output(
        &t.convert(&fx("matlab_v73.mat"), "csv", json!({"var": "/st/fb"})),
        "csv",
    );
    assert_eq!(std::fs::read_to_string(csv).unwrap().lines().count(), 6);
    let js = output(
        &t.convert(&fx("matlab_v7.mat"), "json", json!({"var": "/m"})),
        "json",
    );
    let v: Value = serde_json::from_slice(&std::fs::read(js).unwrap()).unwrap();
    assert_eq!(v[1], json!({"row": 0, "col": 1, "m": 3.0}));

    // v7 and v7.3 hold the same variables and values; only the container differs.
    let r = t.diff(&fx("matlab_v7.mat"), &fx("matlab_v73.mat"), json!({}));
    assert!(r.summary["added"].as_array().unwrap().is_empty());
    assert!(r.summary["removed"].as_array().unwrap().is_empty());
    assert!(
        r.summary["data_changed"].as_array().unwrap().is_empty(),
        "{}",
        r.summary["data_changed"]
    );
    assert_eq!(r.summary["file_metadata"]["after"]["version"], "V73");
    let r = t.diff(
        &fx("matlab_v7.mat"),
        &fx("teststruct_7.4_GLNX86.mat"),
        json!({}),
    );
    assert!(
        r.summary["added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["path"] == "/teststruct")
    );
}

#[test]
fn args_schemas_describe_every_op() {
    let reg = registry();
    for id in ["parquet", "arrow", "csv", "hdf5", "netcdf", "mat", "zarr"] {
        let f = reg.get(id).unwrap();
        for op in f.info().ops {
            let s = f.args_schema(*op);
            assert_eq!(s["type"], "object", "{id} {op:?}");
            if let Some(props) = s["properties"].as_object() {
                for (k, v) in props {
                    assert!(
                        v.get("description").is_some() || v.get("enum").is_some() || k == "title",
                        "{id} {op:?} {k} lacks a description"
                    );
                }
            }
        }
    }
}

#[test]
fn errors_are_specific() {
    let t = setup();
    let p = fx("alltypes_plain.parquet");
    let e = t
        .fmt(&p)
        .query(&t.ctx, &p, &json!({"columns": ["nope"]}))
        .unwrap_err()
        .to_string();
    assert!(e.contains("no column \"nope\""), "{e}");
    let e = t
        .fmt(&p)
        .query(&t.ctx, &p, &json!({"where": "id ~ 3"}))
        .unwrap_err()
        .to_string();
    assert!(e.contains("cannot parse filter"), "{e}");
    let h = fx("shuf.h5");
    let e = t
        .fmt(&h)
        .query(&t.ctx, &h, &json!({"var": "values", "slice": "0:1,0:1,0"}))
        .unwrap_err()
        .to_string();
    assert!(e.contains("3 parts for a 2-d array"), "{e}");
    let e = t
        .fmt(&h)
        .query(&t.ctx, &h, &json!({"var": "nothing"}))
        .unwrap_err()
        .to_string();
    assert!(e.contains("arrays: /values"), "{e}");
}

#[test]
fn parquet_row_group_pruning() {
    let t = setup();
    // 7300 rows in row groups of 500 (written by our converter), id in contiguous-ish blocks.
    let src = fx("alltypes_tiny_pages_plain.parquet");
    let p = output(
        &t.convert(&src, "parquet", json!({"row_group_size": 500})),
        "parquet",
    );
    assert_eq!(t.inspect(&p).summary["row_groups"], 15);
    let cases = [
        json!({"col": "id", "op": "lt", "value": 50}),
        json!({"col": "id", "op": "ge", "value": 7250}),
        json!({"col": "id", "op": "eq", "value": 4000}),
        json!({"col": "id", "op": "between", "value": [100, 120]}),
        json!({"col": "id", "op": "in", "value": [3, 7299]}),
        json!({"col": "string_col", "op": "eq", "value": "zzz"}),
        json!({"all": [{"col": "id", "op": "le", "value": 10}, {"col": "int_col", "op": "gt", "value": 3}]}),
    ];
    for c in cases {
        let pruned = t.query(
            &p,
            json!({"where": c, "columns": ["id"], "count": true, "limit": 100000}),
        );
        // `not(not(c))` matches the same rows but is never pruned.
        let full = t.query(&p, json!({"where": {"not": {"not": c}}, "columns": ["id"], "count": true, "limit": 100000}));
        assert_eq!(pruned.summary["matched"], full.summary["matched"], "{c}");
        assert_eq!(full.summary["row_groups_scanned"], 15);
        assert_eq!(pruned.summary["row_groups_total"], 15);
        assert!(
            pruned.summary["row_groups_scanned"].as_u64().unwrap() < 15,
            "{c} scanned {}",
            pruned.summary["row_groups_scanned"]
        );
    }
    // between matches by value on unpruned data too.
    let r = t.query(&p, json!({"where": {"col": "id", "op": "between", "value": [100, 120]}, "columns": ["id"], "sort": "id"}));
    assert_eq!(r.summary["matched"], 21);
    // Group-by and stats report pruning as well.
    let r = t.query(&p, json!({"where": "id < 50", "group_by": "bool_col"}));
    assert!(r.summary["row_groups_scanned"].as_u64().unwrap() < 15);
    let r = t.query(&p, json!({"where": "id < 50", "stats": ["float_col"]}));
    assert_eq!(r.summary["columns"]["float_col"]["count"], 50);
    // is_null on a column with a null (1 group, kept) and not_null.
    let d = fx("datapage_v2.snappy.parquet");
    let r = t.query(
        &d,
        json!({"where": {"col": "a", "op": "is_null"}, "count": true}),
    );
    assert_eq!(r.summary["matched"], 1);
    assert_eq!(r.summary["row_groups_scanned"], 1);
}

#[test]
fn hdf5_compound_datasets() {
    let t = setup();
    // HDF Group h5dump test file: integer members of every width and signedness.
    let p = fx("tcmpdints.h5");
    let s = t.inspect(&p).summary;
    let node = s["tree"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["path"] == "/CompoundInts")
        .expect("CompoundInts")
        .clone();
    assert!(
        node["note"].as_str().unwrap().starts_with("compound"),
        "{node}"
    );
    assert_eq!(s["preview"]["/CompoundInts"]["DS08BITS"][7], -128.0);
    assert_eq!(s["preview"]["/CompoundInts"]["DU16BITS"][0], 65535.0);

    let r = t.query(&p, json!({"var": "/CompoundInts", "columns": ["DS08BITS", "DU08BITS", "DS64BITS"], "where": "DS08BITS == -128", "count": true}));
    assert!(r.summary["matched"].as_u64().unwrap() >= 1, "{}", r.summary);
    let row = &r.summary["rows"][0];
    assert_eq!(row["DU08BITS"], 128.0);
    assert_eq!(row["DS64BITS"], -128.0);
    let r = t.query(&p, json!({"var": "/CompoundInts", "stats": ["DS32BITS"]}));
    assert!(r.summary["columns"]["DS32BITS"]["min"].as_f64().unwrap() < 0.0);
    let r = t.query(&p, json!({"stats": true}));
    assert!(
        r.summary["arrays"]
            .as_object()
            .unwrap()
            .contains_key("/CompoundInts.DU32BITS"),
        "{}",
        r.summary
    );

    let csv = output(
        &t.convert(&p, "csv", json!({"var": "/CompoundInts"})),
        "csv",
    );
    let text = std::fs::read_to_string(csv).unwrap();
    let header = text.lines().next().unwrap();
    assert!(
        header.contains("DU08BITS") && header.contains("DS64BITS"),
        "{header}"
    );
    assert_eq!(
        text.lines().count() as u64,
        node["shape"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d.as_u64().unwrap())
            .product::<u64>()
            + 1
    );

    // Nested arrays inside the compound flatten to `a[0]`, `a[1]`, ...
    let c = fx("tcompound_complex2.h5");
    let r = t.query(&c, json!({"var": "/CompoundComplex1D", "columns": ["dim0", "a[0]", "a[3]", "b[5]"], "limit": 3}));
    assert_eq!(
        col(&r.summary["rows"], "a[3]"),
        vec![json!(3.0), json!(13.0), json!(23.0)]
    );
    assert_eq!(
        col(&r.summary["rows"], "b[5]"),
        vec![json!(5.0), json!(-5.0), json!(-15.0)]
    );
    assert_png(&t.render(&c, json!({"var": "/CompoundComplex1D"})));

    // Diff: identical with itself; one member value patched in a copy.
    assert_eq!(t.diff(&c, &c, json!({})).summary["identical"], true);
    let mut bytes = std::fs::read(&c).unwrap();
    let pat: Vec<u8> = [70i32, 71, 72, 73]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let at = bytes
        .windows(pat.len())
        .position(|w| w == pat.as_slice())
        .expect("a[] of element 7 as little-endian i32");
    bytes[at..at + 4].copy_from_slice(&99i32.to_le_bytes());
    let edited = t.ctx.out_dir.join("tcompound_complex2-edited.h5");
    std::fs::write(&edited, bytes).unwrap();
    let r = t.diff(&c, &edited, json!({}));
    let d = &r.summary["data_changed"];
    assert_eq!(d.as_array().unwrap().len(), 1, "{d}");
    assert_eq!(d[0]["path"], "/CompoundComplex1D.a[0]");
    assert_eq!(d[0]["elements_changed"], 1);
    assert_eq!(d[0]["first_changed_index"], json!([7]));
    assert_eq!(d[0]["max_abs_diff"], 29.0);
}

// ------------------------------------------------------------------------------------------------------------------
// Zarr (stores written here with zarrs, by hand per the v2 spec, and zipped)

/// v3 hierarchy: /temp float32 [6,8] (gzip, chunks 4x4, dims y,x, units K), coordinates /y and /x, /meta/flags.
fn write_zarr_v3(dir: &Path, bump: Option<(usize, f32)>) {
    use std::sync::Arc;
    use zarrs::array::{ArrayBuilder, codec::GzipCodec, data_type};
    let store = Arc::new(zarrs::filesystem::FilesystemStore::new(dir).unwrap());
    let mut attrs = serde_json::Map::new();
    attrs.insert("title".into(), json!("formats-data test"));
    zarrs::group::GroupBuilder::new()
        .attributes(attrs)
        .build(store.clone(), "/")
        .unwrap()
        .store_metadata()
        .unwrap();
    let mut temp: Vec<f32> = (0..48).map(|i| ((i / 8) * 10 + i % 8) as f32).collect();
    if let Some((i, v)) = bump {
        temp[i] = v;
    }
    let mut a_attrs = serde_json::Map::new();
    a_attrs.insert("units".into(), json!("K"));
    let a = ArrayBuilder::new(vec![6, 8], vec![4, 4], data_type::float32(), 0.0f32)
        .bytes_to_bytes_codecs(vec![Arc::new(GzipCodec::new(5).unwrap())])
        .dimension_names(["y", "x"].into())
        .attributes(a_attrs)
        .build(store.clone(), "/temp")
        .unwrap();
    a.store_metadata().unwrap();
    a.store_array_subset(&[0..6, 0..8], temp).unwrap();
    let y = ArrayBuilder::new(vec![6], vec![6], data_type::float64(), 0.0f64)
        .dimension_names(["y"].into())
        .build(store.clone(), "/y")
        .unwrap();
    y.store_metadata().unwrap();
    y.store_array_subset(
        &y.subset_all(),
        (0..6).map(|i| 100.0 + i as f64).collect::<Vec<f64>>(),
    )
    .unwrap();
    let x = ArrayBuilder::new(vec![8], vec![8], data_type::int32(), 0i32)
        .dimension_names(["x"].into())
        .build(store.clone(), "/x")
        .unwrap();
    x.store_metadata().unwrap();
    x.store_array_subset(&x.subset_all(), (0..8).map(|i| i * 2).collect::<Vec<i32>>())
        .unwrap();
    zarrs::group::GroupBuilder::new()
        .build(store.clone(), "/meta")
        .unwrap()
        .store_metadata()
        .unwrap();
    let f = ArrayBuilder::new(vec![8], vec![3], data_type::uint8(), 0u8)
        .build(store.clone(), "/meta/flags")
        .unwrap();
    f.store_metadata().unwrap();
    f.store_array_subset(&f.subset_all(), vec![1u8, 0, 1, 1, 0, 0, 1, 255])
        .unwrap();
}

/// A v2 store by hand: uncompressed C-order chunks, xarray `_ARRAY_DIMENSIONS`.
fn write_zarr_v2(dir: &Path) {
    std::fs::create_dir_all(dir.join("t")).unwrap();
    std::fs::write(dir.join(".zgroup"), r#"{"zarr_format": 2}"#).unwrap();
    std::fs::write(dir.join(".zattrs"), r#"{"source": "hand-written v2"}"#).unwrap();
    std::fs::write(
        dir.join("t/.zarray"),
        r#"{"chunks": [2, 3], "compressor": null, "dtype": "<i2", "fill_value": 0, "filters": null, "order": "C", "shape": [3, 4], "zarr_format": 2}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("t/.zattrs"),
        r#"{"_ARRAY_DIMENSIONS": ["time", "station"], "units": "mm"}"#,
    )
    .unwrap();
    // Value at (r, c) = r * 100 - c; chunks of 2x3 (edge chunks padded to full size).
    for (ci, cj) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        let mut b = Vec::new();
        for r in 0..2 {
            for c in 0..3 {
                let (gr, gc) = (ci * 2 + r, cj * 3 + c);
                let v: i16 = if gr < 3 && gc < 4 {
                    (gr * 100 - gc) as i16
                } else {
                    0
                };
                b.extend_from_slice(&v.to_le_bytes());
            }
        }
        std::fs::write(dir.join(format!("t/{ci}.{cj}")), b).unwrap();
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            };
        }
    }
    !c
}

/// Zip (STORED) every file under `dir` with paths relative to it, metadata files first.
fn zip_dir(dir: &Path, out: &Path) {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            if e.path().is_dir() {
                stack.push(e.path());
            } else {
                files.push(
                    e.path()
                        .strip_prefix(dir)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    files.sort_by_key(|f| (!f.ends_with("zarr.json"), f.clone()));
    let (mut body, mut central) = (Vec::new(), Vec::new());
    for name in &files {
        let data = std::fs::read(dir.join(name)).unwrap();
        let (crc, len, off) = (crc32(&data), data.len() as u32, body.len() as u32);
        let common = |v: &mut Vec<u8>| {
            v.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            v.extend_from_slice(&crc.to_le_bytes());
            v.extend_from_slice(&len.to_le_bytes());
            v.extend_from_slice(&len.to_le_bytes());
            v.extend_from_slice(&(name.len() as u16).to_le_bytes());
            v.extend_from_slice(&[0, 0]);
        };
        body.extend_from_slice(b"PK\x03\x04");
        common(&mut body);
        body.extend_from_slice(name.as_bytes());
        body.extend_from_slice(&data);
        central.extend_from_slice(b"PK\x01\x02\x14\x00");
        common(&mut central);
        // comment length, disk start, internal and external attributes
        central.extend_from_slice(&[0; 10]);
        central.extend_from_slice(&off.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let (cd_off, cd_len, n) = (body.len() as u32, central.len() as u32, files.len() as u16);
    body.extend_from_slice(&central);
    body.extend_from_slice(b"PK\x05\x06\x00\x00\x00\x00");
    body.extend_from_slice(&n.to_le_bytes());
    body.extend_from_slice(&n.to_le_bytes());
    body.extend_from_slice(&cd_len.to_le_bytes());
    body.extend_from_slice(&cd_off.to_le_bytes());
    body.extend_from_slice(&[0, 0]);
    std::fs::write(out, body).unwrap();
}

#[test]
fn zarr_v3_directory_all_ops() {
    let t = setup();
    let z = t.ctx.out_dir.join("t.zarr");
    write_zarr_v3(&z, None);
    let f = t.reg.get("zarr").unwrap();
    assert_eq!(f.sniff(&z, &[]), 100);
    // Registry::detect on the directory itself (no file head to read).
    assert_eq!(t.fmt(&z).info().id, "zarr");
    let s = f.inspect(&t.ctx, &z, &json!({})).unwrap().summary;
    assert_eq!(s["file"]["zarr_format"], 3);
    assert_eq!(s["file"]["store"], "directory");
    assert_eq!(s["file"]["root_attrs"]["title"], "formats-data test");
    let temp = s["tree"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["path"] == "/temp")
        .unwrap()
        .clone();
    assert_eq!(temp["dtype"], "float32");
    assert_eq!(temp["dims"], json!(["y", "x"]));
    assert_eq!(temp["units"], "K");
    assert_eq!(temp["attrs"]["_chunks"], json!([4, 4]));
    assert!(
        temp["attrs"]["_codecs"].to_string().contains("gzip"),
        "{temp}"
    );
    assert_eq!(
        s["preview"]["/meta/flags"],
        json!([1.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 255.0])
    );

    // Hyperslab across chunk boundaries with coordinate columns.
    let r = f
        .query(&t.ctx, &z, &json!({"var": "temp", "slice": "1, 2:5"}))
        .unwrap();
    assert_eq!(r.summary["columns"], json!(["x", "temp"]));
    assert_eq!(
        col(&r.summary["rows"], "x"),
        vec![json!(4.0), json!(6.0), json!(8.0)]
    );
    assert_eq!(
        col(&r.summary["rows"], "temp"),
        vec![json!(12.0), json!(13.0), json!(14.0)]
    );
    let r = f
        .query(
            &t.ctx,
            &z,
            &json!({"var": "/temp", "slice": "::5, ::3", "where": "y >= 105"}),
        )
        .unwrap();
    assert_eq!(
        col(&r.summary["rows"], "temp"),
        vec![json!(50.0), json!(53.0), json!(56.0)]
    );
    let r = f
        .query(
            &t.ctx,
            &z,
            &json!({"var": "/temp", "group_by": "y", "agg": "max(temp)", "sort": "y"}),
        )
        .unwrap();
    assert_eq!(r.summary["rows"][5]["max(temp)"], 57.0);
    let r = f.query(&t.ctx, &z, &json!({"stats": true})).unwrap();
    assert!((r.summary["arrays"]["/temp"]["mean"].as_f64().unwrap() - 28.5).abs() < 1e-9);

    let r = f.render(&t.ctx, &z, &json!({})).unwrap();
    assert_eq!(r.summary["kind"], "heatmap");
    assert_eq!(r.summary["image_rows"], 6);
    assert_png(&r);
    let r = f
        .render(&t.ctx, &z, &json!({"var": "/meta/flags"}))
        .unwrap();
    assert_eq!(r.summary["kind"], "line");
    assert_png(&r);
    let pq = output(
        &f.convert(&t.ctx, &z, "parquet", &json!({"var": "/temp"}))
            .unwrap(),
        "parquet",
    );
    assert_eq!(t.inspect(&pq).summary["rows"], 48);

    // Diff against a copy with one value changed: values plus before/after heatmaps.
    let z2 = t.ctx.out_dir.join("t2.zarr");
    write_zarr_v3(&z2, Some((13, -7.0)));
    let r = f.diff(&t.ctx, &z, &z2, &json!({"var": "/temp"})).unwrap();
    let d = &r.summary["data_changed"][0];
    assert_eq!(d["path"], "/temp");
    assert_eq!(d["elements_changed"], 1);
    assert_eq!(d["first_changed_index"], json!([1, 5]));
    assert_eq!(d["max_abs_diff"], 22.0);
    let roles: Vec<_> = r.outputs.iter().filter_map(|o| o.role.clone()).collect();
    assert_eq!(roles, vec!["before", "after"]);
    assert_eq!(
        f.diff(&t.ctx, &z, &z, &json!({})).unwrap().summary["identical"],
        true
    );
}

#[test]
fn zarr_v2_and_zip_stores() {
    let t = setup();
    let f = t.reg.get("zarr").unwrap();
    let v2 = t.ctx.out_dir.join("v2.zarr");
    write_zarr_v2(&v2);
    let s = f.inspect(&t.ctx, &v2, &json!({})).unwrap().summary;
    assert_eq!(s["file"]["zarr_format"], 2);
    let n = &s["tree"][1];
    assert_eq!(n["path"], "/t");
    assert_eq!(n["dtype"], "int16");
    assert_eq!(n["dims"], json!(["time", "station"]));
    assert_eq!(n["units"], "mm");
    let r = f
        .query(&t.ctx, &v2, &json!({"var": "t", "slice": "2, :"}))
        .unwrap();
    assert_eq!(
        col(&r.summary["rows"], "t"),
        vec![json!(200.0), json!(199.0), json!(198.0), json!(197.0)]
    );
    assert_eq!(r.summary["columns"], json!(["station", "t"]));
    let csv = output(&f.convert(&t.ctx, &v2, "csv", &json!({})).unwrap(), "csv");
    assert_eq!(
        std::fs::read_to_string(csv)
            .unwrap()
            .lines()
            .next()
            .unwrap(),
        "time,station,t"
    );

    // Zip store: detected from the file head, same content as the directory.
    let dir = t.ctx.out_dir.join("z.zarr");
    write_zarr_v3(&dir, None);
    let zip = t.ctx.out_dir.join("z.zarr.zip");
    zip_dir(&dir, &zip);
    assert_eq!(t.fmt(&zip).info().id, "zarr");
    let s = t.inspect(&zip).summary;
    assert_eq!(s["file"]["store"], "zip");
    let a = t.query(&zip, json!({"var": "/temp", "slice": "3, :"}));
    let b = f
        .query(&t.ctx, &dir, &json!({"var": "/temp", "slice": "3, :"}))
        .unwrap();
    assert_eq!(a.summary["rows"], b.summary["rows"]);
    assert_png(&t.render(&zip, json!({})));
    assert_eq!(
        t.diff(&zip, &dir, json!({})).summary["data_changed"],
        json!([])
    );
    // v2 vs v3: different trees.
    let r = f
        .diff(&t.ctx, &v2, &dir, &json!({"metadata_only": true}))
        .unwrap();
    assert!(
        r.summary["added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["path"] == "/temp")
    );
}

// ------------------------------------------------------------------------------------------------------------------
// Zarr + Blosc (stores written by Python zarr 2.18 / numcodecs 0.15 (C-Blosc 1.21) and zarr 3.4; see
// fixtures/gen_blosc_zarr.py). Every array has an uncompressed twin in raw_v*.zarr.

/// The value formula of gen_blosc_zarr.py for float arrays.
fn blosc_expected_f(i: usize) -> f64 {
    (i as f64 / 7.0).sin() * 100.0 + i as f64 * 0.25
}

#[test]
fn zarr_v2_blosc_all_codecs_match_uncompressed_twin() {
    let t = setup();
    let blosc = fx("blosc_v2.zarr");
    let raw = fx("raw_v2.zarr");
    assert_eq!(t.fmt(&blosc).info().id, "zarr");

    // Every array decodes (diff reads all data of both stores) and equals its uncompressed twin.
    let r = t.diff(&blosc, &raw, json!({}));
    assert_eq!(r.summary["data_changed"], json!([]), "{}", r.summary);
    assert!(
        r.summary["removed"].as_array().unwrap().is_empty()
            && r.summary["added"].as_array().unwrap().is_empty()
    );

    let s = t.inspect(&blosc).summary;
    assert_eq!(s["file"]["zarr_format"], 2);
    let tree = s["tree"].as_array().unwrap();
    let node = tree
        .iter()
        .find(|n| n["path"] == "/zstd_s2")
        .expect("/zstd_s2");
    assert_eq!(node["dtype"], "float64");
    assert_eq!(node["dims"], json!(["zstd_s2_y", "zstd_s2_x"]));
    assert!(node.get("note").is_none(), "{node}");

    // Exact values through query for every inner codec and shuffle mode: row 7 of a [40, 24] float64 array.
    for cname in ["blosclz", "lz4", "lz4hc", "zlib", "zstd"] {
        for shuf in 0..3 {
            let var = format!("{cname}_s{shuf}");
            let r = t.query(&blosc, json!({"var": var, "slice": "7, :"}));
            let got = col(&r.summary["rows"], &var);
            assert_eq!(got.len(), 24, "{var}: {}", r.summary);
            for (j, v) in got.iter().enumerate() {
                let want = blosc_expected_f(7 * 24 + j);
                assert!(
                    (v.as_f64().unwrap() - want).abs() < 1e-9,
                    "{var}[7,{j}] = {v}, want {want}"
                );
            }
        }
    }

    // Multi-block chunks with a short leftover block (256-byte blocks), byte and bit shuffle, int32.
    for var in ["i4_blocks", "i4_blocks_bit"] {
        let r = t.query(&blosc, json!({"var": var, "slice": "49, 25:30"}));
        let want: Vec<Value> = (49 * 30 + 25..49 * 30 + 30)
            .map(|i| json!(((i * 7919) % 100003) as f64 - 50000.0))
            .collect();
        assert_eq!(col(&r.summary["rows"], var), want, "{var}");
    }
    // Bitshuffle with an element count that is not a multiple of 8 (edge chunks), int16.
    let r = t.query(&blosc, json!({"var": "i2_odd_bit", "slice": "12, :"}));
    let want: Vec<Value> = (12 * 7..13 * 7)
        .map(|i| json!((i % 1000) as f64 - 500.0))
        .collect();
    assert_eq!(col(&r.summary["rows"], "i2_odd_bit"), want);
    // Fortran order and big-endian float32.
    let r = t.query(&blosc, json!({"var": "f8_forder", "slice": "29, 19"}));
    assert!(
        (col(&r.summary["rows"], "f8_forder")[0].as_f64().unwrap()
            - blosc_expected_f(29 * 20 + 19))
        .abs()
            < 1e-9
    );
    let r = t.query(&blosc, json!({"var": "f4_big_endian", "slice": "3, 4"}));
    assert!(
        (col(&r.summary["rows"], "f4_big_endian")[0]
            .as_f64()
            .unwrap()
            - blosc_expected_f(3 * 20 + 4))
        .abs()
            < 1e-3
    );
    // Incompressible chunk stored memcpy'd; stats over a blosc array.
    let r = t.query(&blosc, json!({"var": "f4_noise", "stats": ["f4_noise"]}));
    let st = &r.summary["columns"]["f4_noise"];
    let (lo, hi) = (st["min"].as_f64().unwrap(), st["max"].as_f64().unwrap());
    assert!(
        (0.0..0.1).contains(&lo) && (0.9..1.0).contains(&hi),
        "{}",
        r.summary
    );

    assert_png(&t.render(&blosc, json!({"var": "zstd_s2"})));
}

#[test]
fn zarr_v3_blosc_codec_chain() {
    let t = setup();
    let blosc = fx("blosc_v3.zarr");
    let raw = fx("raw_v3.zarr");
    let s = t.inspect(&blosc).summary;
    assert_eq!(s["file"]["zarr_format"], 3);
    let r = t.diff(&blosc, &raw, json!({}));
    assert_eq!(r.summary["data_changed"], json!([]), "{}", r.summary);
    let r = t.query(&blosc, json!({"var": "zstd_bit", "slice": "39, 23"}));
    assert!(
        (col(&r.summary["rows"], "zstd_bit")[0].as_f64().unwrap() - blosc_expected_f(39 * 24 + 23))
            .abs()
            < 1e-9
    );
    let r = t.query(&blosc, json!({"var": "blosclz_none", "slice": "0, 0:4"}));
    assert_eq!(
        col(&r.summary["rows"], "blosclz_none"),
        vec![json!(0.0), json!(31.0), json!(62.0), json!(93.0)]
    );
    let csv = output(&t.convert(&blosc, "csv", json!({"var": "lz4_byte"})), "csv");
    assert_eq!(
        std::fs::read_to_string(csv).unwrap().lines().count(),
        40 * 24 + 1
    );
}
