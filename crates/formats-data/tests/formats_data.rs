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
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

struct T {
    _dir: tempfile::TempDir,
    ctx: Ctx,
    reg: Registry,
}

fn setup() -> T {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = Ctx::new(dir.path(), Duration::from_secs(120)).expect("ctx");
    T { _dir: dir, ctx, reg: registry() }
}

impl T {
    fn fmt(&self, p: &Path) -> &dyn Format {
        self.reg.detect(p).unwrap_or_else(|e| panic!("detect {}: {e}", p.display()))
    }
    fn inspect(&self, p: &Path) -> OpResult {
        self.fmt(p).inspect(&self.ctx, p, &json!({})).expect("inspect")
    }
    fn query(&self, p: &Path, a: Value) -> OpResult {
        self.fmt(p).query(&self.ctx, p, &a).unwrap_or_else(|e| panic!("query {a}: {e}"))
    }
    fn render(&self, p: &Path, a: Value) -> OpResult {
        self.fmt(p).render(&self.ctx, p, &a).unwrap_or_else(|e| panic!("render {a}: {e}"))
    }
    fn convert(&self, p: &Path, to: &str, a: Value) -> OpResult {
        self.fmt(p).convert(&self.ctx, p, to, &a).unwrap_or_else(|e| panic!("convert {to} {a}: {e}"))
    }
    fn diff(&self, a: &Path, b: &Path, args: Value) -> OpResult {
        self.fmt(a).diff(&self.ctx, a, b, &args).unwrap_or_else(|e| panic!("diff: {e}"))
    }
}

fn assert_png(r: &OpResult) -> PathBuf {
    let png = r.outputs.iter().find(|o| o.path.extension().is_some_and(|e| e == "png")).expect("png output");
    let bytes = std::fs::read(&png.path).expect("png file");
    assert!(bytes.starts_with(b"\x89PNG"), "not a PNG: {}", png.path.display());
    assert!(bytes.len() > 2000, "suspiciously small PNG");
    png.path.clone()
}

fn col(rows: &Value, name: &str) -> Vec<Value> {
    rows.as_array().expect("rows").iter().map(|r| r[name].clone()).collect()
}

fn output(r: &OpResult, ext: &str) -> PathBuf {
    r.outputs.iter().find(|o| o.path.extension().is_some_and(|e| e == ext)).unwrap_or_else(|| panic!("no .{ext} output")).path.clone()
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
    let names: Vec<&str> = s["schema"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"id") && names.contains(&"timestamp_col"), "{names:?}");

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
    let r = t.query(&p, json!({"where": "id >= 7290", "columns": ["id", "int_col"], "sort": "-id", "limit": 3}));
    assert_eq!(col(&r.summary["rows"], "id"), vec![json!(7299), json!(7298), json!(7297)]);
    assert_eq!(r.summary["matched"], 10);
    assert_eq!(r.summary["columns"], json!(["id", "int_col"]));

    // Structured AND/OR filter.
    let r = t.query(
        &p,
        json!({"where": {"any": [{"col": "id", "op": "lt", "value": 2}, {"all": [{"col": "id", "op": "gt", "value": 7297}, {"col": "bool_col", "op": "eq", "value": true}]}]},
               "columns": ["id"], "sort": "id", "count": true}),
    );
    assert_eq!(col(&r.summary["rows"], "id"), vec![json!(0), json!(1), json!(7298)]);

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
    let mut ids: Vec<i64> = col(&r.summary["rows"], "id").iter().map(|v| v.as_i64().unwrap()).collect();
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

    let r = t.query(&p, json!({"group_by": ["month"], "agg": "sum(int_col)", "limit": 3}));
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
    assert!(r.outputs.iter().any(|o| o.path.extension().is_some_and(|e| e == "svg")));
    let r = t.render(&p, json!({"kind": "scatter", "x": "id", "y": "double_col", "where": "id < 500"}));
    assert_eq!(r.summary["points"], 500);
    assert_png(&r);
    let r = t.render(&p, json!({"kind": "hist", "y": "float_col", "bins": 10}));
    assert_eq!(r.summary["values"]["count"], 7300);
    assert_png(&r);
    let r = t.render(&p, json!({"kind": "bar", "x": "string_col", "y": "int_col"}));
    assert_eq!(r.summary["bars"], 10);
    assert_png(&r);
    // Timestamp x axis.
    let r = t.render(&fx("alltypes_plain.parquet"), json!({"x": "timestamp_col", "y": ["id"]}));
    assert_png(&r);
}

#[test]
fn parquet_convert_all_targets() {
    let t = setup();
    let p = fx("alltypes_plain.parquet");
    let csv = output(&t.convert(&p, "csv", json!({})), "csv");
    assert_eq!(std::fs::read_to_string(&csv).unwrap().lines().count(), 9);
    let tsv = output(&t.convert(&p, "tsv", json!({"columns": ["id", "string_col"]})), "tsv");
    assert_eq!(std::fs::read_to_string(&tsv).unwrap().lines().next().unwrap(), "id\tstring_col");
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
    let pq = output(&t.convert(&p, "parquet", json!({"compression": "snappy", "columns": ["id", "double_col"]})), "parquet");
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
    let csv = output(&t.convert(&p, "csv", json!({"where": "id < 100", "columns": ["id", "int_col", "string_col"]})), "csv");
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

    let a = output(&t.convert(&p, "parquet", json!({"where": "id < 100", "columns": ["id", "int_col", "string_col"]})), "parquet");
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
    assert!(r.summary["schema_changes"].as_array().unwrap().iter().any(|c| c["column"] == "id" && c["change"] == "type_changed"));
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
    let r = t.query(&f, json!({"stats": ["float64_nullable", "utf8_nonnullable"]}));
    assert!(r.summary["columns"]["float64_nullable"]["nulls"].as_u64().unwrap() > 0);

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
    assert_eq!(s["preview"]["/group1/subgroup/data"], json!([4.0, 5.0, 6.0]));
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
    let r = t.query(&p, json!({"var": "values", "slice": [[0, 100, 50], "::50"]}));
    assert_eq!(r.summary["returned"], 4);
    assert_eq!(col(&r.summary["rows"], "dim1"), vec![json!(0), json!(50), json!(0), json!(50)]);
    let r = t.query(&p, json!({"var": "values", "slice": "-1, 98:"}));
    assert_eq!(r.summary["columns"], json!(["dim1", "values"]));
    assert_eq!(col(&r.summary["rows"], "dim1"), vec![json!(98), json!(99)]);
    // Filter on the values, group-by over a dimension.
    let r = t.query(&p, json!({"var": "values", "where": "values > 3.5", "count": true}));
    assert!(r.summary["matched"].as_u64().unwrap() >= 1);
    let r = t.query(&fx("oldv1.h5"), json!({"var": "data", "group_by": "dim0", "agg": "sum(data)", "sort": "dim0"}));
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
    let pq = output(&t.convert(&fx("shuf.h5"), "parquet", json!({"slice": "0:10"})), "parquet");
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
    let r = t.diff(&fx("nested.h5"), &fx("oldv1.h5"), json!({"metadata_only": true}));
    assert_eq!(r.summary["removed"].as_array().unwrap().len(), 6);
    assert_eq!(r.summary["added"][0]["path"], "/data");
    assert_eq!(t.diff(&fx("shuf.h5"), &fx("shuf.h5"), json!({})).summary["identical"], true);

    // Same layout, one value changed: data diff and before/after heatmaps on one scale.
    let mut vals: Vec<f64> = (0..20).map(f64::from).collect();
    vals[7] = 100.0;
    let mut b = hdf5_pure::FileBuilder::new();
    b.create_dataset("data").with_f64_data(&vals).with_shape(&[4, 5]);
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
    assert_eq!(s["file"]["dimensions"]["/"][1], json!({"name": "y", "size": 4, "unlimited": false}));
    assert_eq!(s["arrays"], 3);
    assert_eq!(s["tree"][2]["dtype"], "float");
    let p = fx("nc4_basic.nc");
    assert_eq!(t.fmt(&p).info().id, "netcdf", "NetCDF-4 (HDF5 inside) must go to netcdf, not hdf5");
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
    assert_eq!(col(&r.summary["rows"], "y"), vec![json!(2.0), json!(3.0), json!(4.0)]);
    assert_eq!(col(&r.summary["rows"], "data"), vec![json!(12.0), json!(13.0), json!(14.0)]);
    let r = t.query(&fx("multi_var.nc"), json!({"vars": ["pressure", "humidity", "flag"], "where": "x == 2"}));
    assert_eq!(r.summary["returned"], 4);
    assert_eq!(r.summary["columns"], json!(["x", "y", "pressure", "humidity", "flag"]));
    let r = t.query(&fx("multi_var.nc"), json!({"stats": true}));
    assert_eq!(r.summary["arrays"]["/pressure"]["max"], 11.0);
    let r = t.query(&p, json!({"var": "data", "group_by": "x", "agg": ["mean(data)"], "sort": "x"}));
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
    let pq = output(&t.convert(&fx("multi_var.nc"), "parquet", json!({"vars": ["pressure", "humidity"]})), "parquet");
    assert_eq!(t.inspect(&pq).summary["rows"], 12);
    let csv = output(&t.convert(&p, "csv", json!({"var": "x"})), "csv");
    assert_eq!(std::fs::read_to_string(csv).unwrap().lines().count(), 6);

    let r = t.diff(&fx("multi_var.nc"), &p, json!({}));
    let removed: Vec<&str> = r.summary["removed"].as_array().unwrap().iter().map(|v| v["path"].as_str().unwrap()).collect();
    assert_eq!(removed, vec!["/pressure", "/humidity", "/flag"]);
    assert_eq!(r.summary["added"].as_array().unwrap().len(), 3);
    assert_eq!(t.diff(&p, &p, json!({"var": "data"})).summary["identical"], true);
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
    assert_eq!(st["tree"][1]["attrs"]["fields"], json!(["stringfield", "doublefield", "complexfield"]));
    assert_eq!(st["preview"]["/teststruct/stringfield"], json!(["Rats live on no evil star."]));
    let c = t.inspect(&fx("testcell_7.4_GLNX86.mat")).summary;
    assert_eq!(c["preview"]["/testcell{4}"], json!([1.0, 2.0, 3.0]));
    let tb = t.inspect(&fx("matlab_table_v7.mat")).summary;
    assert_eq!(tb["tree"][1]["attrs"]["class"], "table");
    assert_eq!(tb["tree"][1]["attrs"]["columns"], json!(["x", "n"]));
    let sp = t.inspect(&fx("matlab_sparse_v6.mat")).summary;
    let real = sp["tree"].as_array().unwrap().iter().find(|n| n["path"] == "/sp_real").unwrap();
    assert_eq!(real["attrs"]["sparse"], true);
}

#[test]
fn mat_query_row_major_slices() {
    let t = setup();
    let p = fx("matlab_v7.mat");
    // m = [1 3 5; 2 4 6] in MATLAB; row 2 is [2 4 6].
    let r = t.query(&p, json!({"var": "/m", "slice": "1, :"}));
    assert_eq!(col(&r.summary["rows"], "m"), vec![json!(2.0), json!(4.0), json!(6.0)]);
    assert_eq!(r.summary["columns"], json!(["col", "m"]));
    let r = t.query(&fx("testmatrix_7.4_GLNX86.mat"), json!({"var": "testmatrix", "stats": true}));
    assert_eq!(r.summary["columns"]["testmatrix"]["count"], 15);
    let r = t.query(&p, json!({"var": "/c{2}"}));
    assert_eq!(col(&r.summary["rows"], "c{2}"), vec![json!("ergo sum")]);
    let r = t.query(&fx("matlab_v73.mat"), json!({"var": "/st/fb", "where": "fb >= 2"}));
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
    let csv = output(&t.convert(&fx("matlab_v73.mat"), "csv", json!({"var": "/st/fb"})), "csv");
    assert_eq!(std::fs::read_to_string(csv).unwrap().lines().count(), 6);
    let js = output(&t.convert(&fx("matlab_v7.mat"), "json", json!({"var": "/m"})), "json");
    let v: Value = serde_json::from_slice(&std::fs::read(js).unwrap()).unwrap();
    assert_eq!(v[1], json!({"row": 0, "col": 1, "m": 3.0}));

    // v7 and v7.3 hold the same variables and values; only the container differs.
    let r = t.diff(&fx("matlab_v7.mat"), &fx("matlab_v73.mat"), json!({}));
    assert!(r.summary["added"].as_array().unwrap().is_empty());
    assert!(r.summary["removed"].as_array().unwrap().is_empty());
    assert!(r.summary["data_changed"].as_array().unwrap().is_empty(), "{}", r.summary["data_changed"]);
    assert_eq!(r.summary["file_metadata"]["after"]["version"], "V73");
    let r = t.diff(&fx("matlab_v7.mat"), &fx("teststruct_7.4_GLNX86.mat"), json!({}));
    assert!(r.summary["added"].as_array().unwrap().iter().any(|a| a["path"] == "/teststruct"));
}

#[test]
fn args_schemas_describe_every_op() {
    let reg = registry();
    for id in ["parquet", "arrow", "csv", "hdf5", "netcdf", "mat"] {
        let f = reg.get(id).unwrap();
        for op in f.info().ops {
            let s = f.args_schema(*op);
            assert_eq!(s["type"], "object", "{id} {op:?}");
            if let Some(props) = s["properties"].as_object() {
                for (k, v) in props {
                    assert!(v.get("description").is_some() || v.get("enum").is_some() || k == "title", "{id} {op:?} {k} lacks a description");
                }
            }
        }
    }
}

#[test]
fn errors_are_specific() {
    let t = setup();
    let p = fx("alltypes_plain.parquet");
    let e = t.fmt(&p).query(&t.ctx, &p, &json!({"columns": ["nope"]})).unwrap_err().to_string();
    assert!(e.contains("no column \"nope\""), "{e}");
    let e = t.fmt(&p).query(&t.ctx, &p, &json!({"where": "id ~ 3"})).unwrap_err().to_string();
    assert!(e.contains("cannot parse filter"), "{e}");
    let h = fx("shuf.h5");
    let e = t.fmt(&h).query(&t.ctx, &h, &json!({"var": "values", "slice": "0:1,0:1,0"})).unwrap_err().to_string();
    assert!(e.contains("3 parts for a 2-d array"), "{e}");
    let e = t.fmt(&h).query(&t.ctx, &h, &json!({"var": "nothing"})).unwrap_err().to_string();
    assert!(e.contains("arrays: /values"), "{e}");
}

#[test]
fn parquet_row_group_pruning() {
    let t = setup();
    // 7300 rows in row groups of 500 (written by our converter), id in contiguous-ish blocks.
    let src = fx("alltypes_tiny_pages_plain.parquet");
    let p = output(&t.convert(&src, "parquet", json!({"row_group_size": 500})), "parquet");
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
        let pruned = t.query(&p, json!({"where": c, "columns": ["id"], "count": true, "limit": 100000}));
        // `not(not(c))` matches the same rows but is never pruned.
        let full = t.query(&p, json!({"where": {"not": {"not": c}}, "columns": ["id"], "count": true, "limit": 100000}));
        assert_eq!(pruned.summary["matched"], full.summary["matched"], "{c}");
        assert_eq!(full.summary["row_groups_scanned"], 15);
        assert_eq!(pruned.summary["row_groups_total"], 15);
        assert!(pruned.summary["row_groups_scanned"].as_u64().unwrap() < 15, "{c} scanned {}", pruned.summary["row_groups_scanned"]);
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
    let r = t.query(&d, json!({"where": {"col": "a", "op": "is_null"}, "count": true}));
    assert_eq!(r.summary["matched"], 1);
    assert_eq!(r.summary["row_groups_scanned"], 1);
}

#[test]
fn hdf5_compound_datasets() {
    let t = setup();
    // HDF Group h5dump test file: integer members of every width and signedness.
    let p = fx("tcmpdints.h5");
    let s = t.inspect(&p).summary;
    let node = s["tree"].as_array().unwrap().iter().find(|n| n["path"] == "/CompoundInts").expect("CompoundInts").clone();
    assert!(node["note"].as_str().unwrap().starts_with("compound"), "{node}");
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
    assert!(r.summary["arrays"].as_object().unwrap().contains_key("/CompoundInts.DU32BITS"), "{}", r.summary);

    let csv = output(&t.convert(&p, "csv", json!({"var": "/CompoundInts"})), "csv");
    let text = std::fs::read_to_string(csv).unwrap();
    let header = text.lines().next().unwrap();
    assert!(header.contains("DU08BITS") && header.contains("DS64BITS"), "{header}");
    assert_eq!(text.lines().count() as u64, node["shape"].as_array().unwrap().iter().map(|d| d.as_u64().unwrap()).product::<u64>() + 1);

    // Nested arrays inside the compound flatten to `a[0]`, `a[1]`, ...
    let c = fx("tcompound_complex2.h5");
    let r = t.query(&c, json!({"var": "/CompoundComplex1D", "columns": ["dim0", "a[0]", "a[3]", "b[5]"], "limit": 3}));
    assert_eq!(col(&r.summary["rows"], "a[3]"), vec![json!(3.0), json!(13.0), json!(23.0)]);
    assert_eq!(col(&r.summary["rows"], "b[5]"), vec![json!(5.0), json!(-5.0), json!(-15.0)]);
    assert_png(&t.render(&c, json!({"var": "/CompoundComplex1D"})));

    // Diff: identical with itself; one member value patched in a copy.
    assert_eq!(t.diff(&c, &c, json!({})).summary["identical"], true);
    let mut bytes = std::fs::read(&c).unwrap();
    let pat: Vec<u8> = [70i32, 71, 72, 73].iter().flat_map(|v| v.to_le_bytes()).collect();
    let at = bytes.windows(pat.len()).position(|w| w == pat.as_slice()).expect("a[] of element 7 as little-endian i32");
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
