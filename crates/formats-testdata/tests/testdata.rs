use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, Format, Op, OutputKind, Registry};
use serde_json::{Value, json};

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_testdata::register(&mut r);
    r
}

fn ctx() -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let out = match std::env::var_os("FORMATS_TEST_OUT") {
        Some(d) => PathBuf::from(d),
        None => dir.path().join("out"),
    };
    let ctx = Ctx::new(out, Duration::from_secs(60)).unwrap();
    (dir, ctx)
}

fn fmt<'a>(r: &'a Registry, p: &Path) -> &'a dyn Format {
    r.detect(p).unwrap()
}

fn group<'a>(s: &'a Value, name: &str) -> &'a Value {
    s["groups"].as_array().unwrap().iter().find(|g| g["name"] == name).unwrap_or_else(|| panic!("group {name} in {s}"))
}

fn chan<'a>(g: &'a Value, name: &str) -> &'a Value {
    g["channels"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap_or_else(|| panic!("channel {name}"))
}

fn png_ok(p: &Path) {
    let b = std::fs::read(p).unwrap();
    assert!(b.starts_with(b"\x89PNG") && b.len() > 5000, "{} is not a real PNG", p.display());
}

// ---------------- MDF ----------------

#[test]
fn mdf4_inspect_reports_groups_units_conversions_attachments() {
    let r = reg();
    let p = fx("engine_a.mf4");
    let f = fmt(&r, &p);
    assert_eq!(f.info().id, "mdf");
    let (_d, ctx) = ctx();
    let s = f.inspect(&ctx, &p, &Value::Null).unwrap().summary;
    assert_eq!(s["format"], "mdf4");
    assert_eq!(s["version"], "4.10");
    assert_eq!(s["sorted"], true);
    assert!(s["header"]["comment"].as_str().unwrap().contains("Test-bench run a"));
    assert!(s["header"]["start_time"].as_str().unwrap().starts_with("2026-12-01T09:30"));
    let eng = group(&s, "Engine");
    assert_eq!(eng["samples"], 1000);
    assert!((eng["rate_hz"].as_f64().unwrap() - 100.0).abs() < 0.01);
    let rpm = chan(eng, "EngineSpeed");
    assert_eq!(rpm["unit"], "rpm");
    assert_eq!(rpm["conversion"]["kind"], "linear");
    assert_eq!(rpm["conversion"]["factor"], 0.25);
    let gear = chan(eng, "Gear");
    assert_eq!(gear["conversion"]["kind"], "value_to_text");
    assert_eq!(gear["conversion"]["map"]["1"], "1st");
    let veh = group(&s, "Vehicle");
    assert!((veh["rate_hz"].as_f64().unwrap() - 10.0).abs() < 0.01);
    assert_eq!(s["attachments"][0]["file_name"], "calibration.txt");
    assert_eq!(s["attachments"][0]["embedded"], true);
    assert!((s["time_span"]["duration_s"].as_f64().unwrap() - 9.99).abs() < 1e-6);
}

#[test]
fn mdf3_inspect_and_query() {
    let r = reg();
    let p = fx("engine_a.mdf");
    let f = fmt(&r, &p);
    assert_eq!(f.info().id, "mdf");
    let (_d, ctx) = ctx();
    let s = f.inspect(&ctx, &p, &Value::Null).unwrap().summary;
    assert_eq!(s["format"], "mdf3");
    assert!(s["version"].as_str().unwrap().starts_with("3.30"));
    assert_eq!(s["counts"]["groups"], 2);
    let names: Vec<&str> =
        s["groups"].as_array().unwrap().iter().flat_map(|g| g["channels"].as_array().unwrap()).filter_map(|c| c["name"].as_str()).collect();
    assert!(names.contains(&"EngineSpeed") && names.contains(&"VehicleSpeed"), "{names:?}");
    // Physical values: the linear conversion is applied (raw u16 counts × 0.25).
    let q = f.query(&ctx, &p, &json!({"channels": ["EngineSpeed"], "stats_only": true})).unwrap().summary;
    let st = &q["channels"][0]["stats"];
    assert_eq!(st["count"], 1000);
    assert!((st["min"].as_f64().unwrap() - 900.0).abs() < 0.5, "{st}");
    assert!(st["max"].as_f64().unwrap() > 3000.0);
}

#[test]
fn mdf4_query_slice_regex_resample_stats_csv() {
    let r = reg();
    let p = fx("engine_a.mf4");
    let f = fmt(&r, &p);
    let (_d, ctx) = ctx();
    // Regex across two groups with different rates, resampled onto 11 points of the [2, 4] s slice.
    let res = f
        .query(&ctx, &p, &json!({"pattern": "^(Engine/EngineSpeed|Vehicle/VehicleSpeed)$", "t_start": 2.0, "t_end": 4.0, "resample": 11}))
        .unwrap();
    let s = &res.summary;
    assert_eq!(s["columns"], json!(["time (s)", "EngineSpeed [rpm]", "VehicleSpeed [km/h]"]));
    assert_eq!(s["row_count"], 11);
    let rows = s["rows"].as_array().unwrap();
    assert!((rows[0][0].as_f64().unwrap() - 2.0).abs() < 1e-9);
    assert!((rows[10][0].as_f64().unwrap() - 4.0).abs() < 1e-9);
    // VehicleSpeed = 12 t + 3 sin t at t=3 (a 10 Hz sample).
    let v = rows[5][2].as_f64().unwrap();
    assert!((v - (36.0 + 3.0 * 3f64.sin())).abs() < 1e-6, "{v}");
    assert!(res.outputs.is_empty(), "11 rows stay inline");
    // Stats over the slice.
    let st = &s["channels"][1]["stats"];
    assert_eq!(st["count"], 21);
    // Full rows of one group share the time base and go to CSV; summary rows are capped.
    let mut small = Ctx::new(ctx.out_dir.clone(), Duration::from_secs(60)).unwrap();
    small.max_rows = 50;
    let res = f.query(&small, &p, &json!({"channels": ["CoolantTemp", "Gear"]})).unwrap();
    assert_eq!(res.summary["alignment"], "shared time base");
    assert_eq!(res.summary["row_count"], 1000);
    assert!(res.truncated);
    assert_eq!(res.summary["rows"].as_array().unwrap().len(), 50);
    let csv = std::fs::read_to_string(&res.outputs[0].path).unwrap();
    assert_eq!(csv.lines().count(), 1001);
    assert!(csv.starts_with("time (s),CoolantTemp [degC],Gear\n0,20,0\n"), "{}", &csv[..80]);
    assert!(f.query(&ctx, &p, &json!({"channels": ["Nope"]})).is_err());
}

#[test]
fn mdf4_render_stacks_panels_by_unit() {
    let r = reg();
    let p = fx("engine_a.mf4");
    let f = fmt(&r, &p);
    let (_d, ctx) = ctx();
    let res = f.render(&ctx, &p, &json!({"channels": ["EngineSpeed", "VehicleSpeed", "BrakePressure", "CoolantTemp"]})).unwrap();
    assert_eq!(res.summary["panels"], 4);
    let png = res.outputs.iter().find(|o| o.kind == OutputKind::Image).unwrap();
    png_ok(&png.path);
    let svg = std::fs::read_to_string(&res.outputs.iter().find(|o| o.kind == OutputKind::Svg).unwrap().path).unwrap();
    for label in ["rpm", "km/h", "bar", "degC", "time (s)"] {
        assert!(svg.contains(label), "{label}");
    }
    // Default selection plots numeric channels.
    let res = f.render(&ctx, &p, &json!({"layout": "overlay"})).unwrap();
    assert_eq!(res.summary["panels"], 1);
}

#[test]
fn mdf4_convert_csv_and_parquet() {
    let r = reg();
    let p = fx("engine_a.mf4");
    let f = fmt(&r, &p);
    let (_d, ctx) = ctx();
    let res = f.convert(&ctx, &p, "csv", &Value::Null).unwrap();
    assert_eq!(res.outputs.len(), 2);
    let eng = std::fs::read_to_string(&res.outputs[0].path).unwrap();
    assert_eq!(eng.lines().next().unwrap(), "time (s),EngineSpeed [rpm],CoolantTemp [degC],Gear,ThrottlePos [%]");
    assert_eq!(eng.lines().count(), 1001);
    let res = f.convert(&ctx, &p, "parquet", &json!({"channels": ["EngineSpeed", "VehicleSpeed"]})).unwrap();
    let out = &res.outputs[0].path;
    let b = std::fs::read(out).unwrap();
    assert!(b.starts_with(b"PAR1") && b.ends_with(b"PAR1"));
    assert_eq!(res.summary["tables"][0]["rows"], 1000);
    // Read it back.
    let file = std::fs::File::open(out).unwrap();
    let rdr = parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(file).unwrap().build().unwrap();
    let rows: usize = rdr.map(|b| b.unwrap().num_rows()).sum();
    assert_eq!(rows, 1000);
    assert!(f.convert(&ctx, &p, "xlsx", &Value::Null).is_err());
}

#[test]
fn mdf4_diff_lists_added_removed_changed_with_images() {
    let r = reg();
    let (a, b) = (fx("engine_a.mf4"), fx("engine_b.mf4"));
    let f = fmt(&r, &a);
    let (_d, ctx) = ctx();
    let res = f.diff(&ctx, &a, &b, &Value::Null).unwrap();
    let s = &res.summary;
    assert_eq!(s["added"], json!(["OilPressure"]));
    assert_eq!(s["removed"], json!(["ThrottlePos"]));
    let changed: Vec<&str> = s["changed"].as_array().unwrap().iter().map(|c| c["channel"].as_str().unwrap()).collect();
    assert_eq!(changed, vec!["EngineSpeed"]);
    let d = &s["changed"][0]["changes"];
    assert!((d["max"]["delta"].as_f64().unwrap() - 300.0).abs() < 1.0, "{d}");
    assert_eq!(s["counts"]["unchanged"], 4);
    let roles: Vec<&str> = res.outputs.iter().filter_map(|o| o.role.as_deref()).collect();
    assert_eq!(roles, vec!["before", "after", "overlay"]);
    for o in &res.outputs {
        png_ok(&o.path);
    }
}

#[test]
fn mdf4_vector_sample_if_present() {
    // Vector_EmbeddedCompressed.MF4 (DZ-compressed blocks); not committed, skipped when absent.
    let p = PathBuf::from("/tmp/efprobe/samples/vec.mf4");
    if !p.exists() {
        return;
    }
    let r = reg();
    let f = fmt(&r, &p);
    let (_d, ctx) = ctx();
    let s = f.inspect(&ctx, &p, &Value::Null).unwrap().summary;
    assert!(s["counts"]["channels"].as_u64().unwrap() > 0);
    let q = f.query(&ctx, &p, &json!({"stats_only": true})).unwrap();
    assert!(q.summary["channels"].as_array().unwrap().iter().any(|c| c["stats"]["count"].as_u64().unwrap() > 0));
    png_ok(&f.render(&ctx, &p, &Value::Null).unwrap().outputs[0].path);
}

// ---------------- TDMS ----------------

#[test]
fn tdms_labview_file_structure_and_values() {
    // LabVIEW-written file from the tedium crate: ch1..ch3 hold 10000 values (ch_k = k*10000 + i), ch4..ch6 hold 5000,
    // written over 10 segments mixing interleaved and contiguous layouts.
    let r = reg();
    let p = fx("labview_structure.tdms");
    let f = fmt(&r, &p);
    assert_eq!(f.info().id, "tdms");
    let (_d, ctx) = ctx();
    let s = f.inspect(&ctx, &p, &Value::Null).unwrap().summary;
    assert_eq!(s["format"], "tdms");
    let g = group(&s, "structure");
    for (i, n) in ["ch1", "ch2", "ch3", "ch4", "ch5", "ch6"].iter().enumerate() {
        assert_eq!(chan(g, n)["samples"], if i < 3 { 10000 } else { 5000 }, "{n}");
    }
    assert!(s["interleaved_segments"].as_u64().unwrap() > 0);
    // Property segment with every scalar type, including LabVIEW's 80-bit extended float.
    assert_eq!(s["properties"]["i8"], -5);
    assert_eq!(s["properties"]["u64"], 30);
    assert_eq!(s["properties"]["f64"], 40.0);
    assert_eq!(s["properties"]["extended"], -50.0);
    assert_eq!(s["properties"]["bool_true"], true);
    let dt = group(&s, "datatypes");
    assert_eq!(chan(dt, "extended")["type"], "extended");
    let q = f.query(&ctx, &p, &json!({"group": "datatypes", "channels": ["extended", "i16", "u64"], "stats_only": true})).unwrap().summary;
    for c in q["channels"].as_array().unwrap() {
        assert!(c["stats"]["count"].as_u64().unwrap() > 0 && c["stats"]["max"].is_number(), "{c}");
    }
    for (n, k, len) in [("ch1", 0.0, 10000.0), ("ch3", 2.0, 10000.0), ("ch5", 4.0, 5000.0)] {
        let q = f.query(&ctx, &p, &json!({"group": "structure", "channels": [n], "stats_only": true})).unwrap().summary;
        let st = &q["channels"][0]["stats"];
        assert_eq!(st["count"].as_f64().unwrap(), len, "{n}");
        assert_eq!(st["min"].as_f64().unwrap(), k * 10000.0, "{n}");
        assert_eq!(st["max"].as_f64().unwrap(), k * 10000.0 + len - 1.0, "{n}");
        assert_eq!(st["mean"].as_f64().unwrap(), k * 10000.0 + (len - 1.0) / 2.0, "{n}");
    }
    // Every sample in order: ch5 row i must be 40000 + i.
    let q = f.query(&ctx, &p, &json!({"group": "structure", "channels": ["ch5"], "csv": true})).unwrap();
    let csv = std::fs::read_to_string(&q.outputs[0].path).unwrap();
    for (i, line) in csv.lines().skip(1).enumerate() {
        let (_, v) = line.split_once(',').unwrap();
        assert_eq!(v.parse::<f64>().unwrap(), 40000.0 + i as f64, "row {i}");
    }
    let sb = f.query(&ctx, &p, &json!({"group": "subblock", "channels": ["ch1"], "stats_only": true})).unwrap().summary;
    assert_eq!(sb["channels"][0]["stats"]["min"], 0.0);
}

#[test]
fn tdms_inspect_properties_waveforms_strings() {
    let r = reg();
    let p = fx("bench_a.tdms");
    let f = fmt(&r, &p);
    let (_d, ctx) = ctx();
    let s = f.inspect(&ctx, &p, &Value::Null).unwrap().summary;
    assert_eq!(s["properties"]["author"], "theuth fixtures");
    assert_eq!(s["segments"], 3);
    let th = group(&s, "Thermal");
    assert_eq!(th["properties"]["location"], "cell 3");
    let inlet = chan(th, "inlet");
    assert_eq!(inlet["samples"], 240, "two segments of 120");
    assert_eq!(inlet["unit"], "degC");
    assert_eq!(inlet["time"]["rate_hz"], 2.0);
    assert!(inlet["time"]["start_time"].as_str().unwrap().starts_with("2026-12-01T09:30:00"));
    let log = group(&s, "Log");
    assert_eq!(chan(log, "Status")["preview"], json!(["idle", "idle", "idle", "idle", "idle"]));
    assert_eq!(chan(log, "Pressure")["time"]["channel"], "Time");
    assert_eq!(chan(log, "Count")["type"], "i32");
}

#[test]
fn tdms_query_render_convert() {
    let r = reg();
    let p = fx("bench_a.tdms");
    let f = fmt(&r, &p);
    let (_d, ctx) = ctx();
    // Timestamp channel gives Pressure relative seconds at 0.25 s.
    let q = f.query(&ctx, &p, &json!({"channels": ["Pressure"], "t_start": 1.0, "t_end": 2.0})).unwrap().summary;
    assert_eq!(q["row_count"], 5);
    assert_eq!(q["rows"][0], json!([1.0, 1.2]));
    // Second segment continues the waveform: inlet at t=60 s is 20 + 0.2*60.
    let q = f.query(&ctx, &p, &json!({"channels": ["Thermal/inlet"], "t_start": 60.0, "t_end": 60.0})).unwrap().summary;
    assert_eq!(q["rows"][0], json!([60.0, 32.0]));
    let res = f.render(&ctx, &p, &json!({"pattern": "^Thermal/|accel"})).unwrap();
    assert_eq!(res.summary["panels"], 2, "degC and m/s^2");
    png_ok(&res.outputs[0].path);
    let res = f.convert(&ctx, &p, "csv", &Value::Null).unwrap();
    let names: Vec<&str> = res.summary["tables"].as_array().unwrap().iter().map(|t| t["table"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["Thermal", "Vibration", "Log"]);
    assert_eq!(res.summary["skipped_non_numeric"], json!(["Log/Status"]));
    let th = std::fs::read_to_string(&res.outputs[0].path).unwrap();
    assert_eq!(th.lines().next().unwrap(), "time (s),inlet [degC],outlet [degC]");
    assert_eq!(th.lines().count(), 241);
    let res = f.convert(&ctx, &p, "parquet", &json!({"group": "Vibration", "pattern": "accel"})).unwrap();
    assert_eq!(res.summary["tables"][0]["rows"], 2000);
}

#[test]
fn tdms_diff() {
    let r = reg();
    let (a, b) = (fx("bench_a.tdms"), fx("bench_b.tdms"));
    let f = fmt(&r, &a);
    let (_d, ctx) = ctx();
    let res = f.diff(&ctx, &a, &b, &Value::Null).unwrap();
    let s = &res.summary;
    assert_eq!(s["added"], json!(["accel_z"]));
    assert_eq!(s["removed"], json!(["accel_y"]));
    let changed: Vec<&str> = s["changed"].as_array().unwrap().iter().map(|c| c["channel"].as_str().unwrap()).collect();
    assert_eq!(changed.len(), 2, "{changed:?}");
    assert!(changed.contains(&"inlet") && changed.contains(&"accel_x"));
    let inlet = s["changed"].as_array().unwrap().iter().find(|c| c["channel"] == "inlet").unwrap();
    assert!((inlet["changes"]["mean"]["delta"].as_f64().unwrap() - 1.5).abs() < 1e-9);
    assert_eq!(inlet["changes"]["samples_differing"], 240);
    assert_eq!(res.outputs.iter().filter(|o| o.role.as_deref() == Some("before")).count(), 1);
    assert_eq!(res.outputs.iter().filter(|o| o.role.as_deref() == Some("after")).count(), 1);
    png_ok(&res.outputs[0].path);
}

#[test]
fn sniff_and_schemas() {
    let r = reg();
    let mdf = r.get("mdf").unwrap();
    let tdms = r.get("tdms").unwrap();
    assert_eq!(mdf.sniff(Path::new("x"), b"TDSm...."), 0);
    assert_eq!(tdms.sniff(Path::new("x"), &std::fs::read(fx("bench_a.tdms")).unwrap()[..64]), 100);
    for f in [mdf, tdms] {
        for op in f.info().ops {
            let s = f.args_schema(*op);
            assert_eq!(s["type"], "object");
            assert!(s["description"].is_string(), "{:?}", op);
        }
        assert!(f.info().ops.contains(&Op::Diff));
    }
    // Truncated garbage is an error, not a panic.
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.tdms");
    let mut b = std::fs::read(fx("bench_a.tdms")).unwrap();
    b.truncate(200);
    std::fs::write(&bad, &b).unwrap();
    let (_d, ctx) = ctx();
    let _ = tdms.inspect(&ctx, &bad, &Value::Null);
    let badm = dir.path().join("bad.mf4");
    let mut m = std::fs::read(fx("engine_a.mf4")).unwrap();
    m.truncate(300);
    std::fs::write(&badm, &m).unwrap();
    let _ = mdf.inspect(&ctx, &badm, &Value::Null);
}
