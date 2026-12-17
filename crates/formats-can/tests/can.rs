//! End-to-end tests of the vehicle formats on real fixtures (opendbc, cantools, python-can) and generated logs.

use formats::{Ctx, Format, Op, Registry};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Output dir: `$FORMATS_TEST_OUT/<test>` when set (kept for inspection), else a temp dir.
fn ctx(test: &str) -> (Ctx, Option<tempfile::TempDir>) {
    match std::env::var_os("FORMATS_TEST_OUT") {
        Some(d) => (
            Ctx::new(PathBuf::from(d).join(test), Duration::from_secs(60)).unwrap(),
            None,
        ),
        None => {
            let t = tempfile::tempdir().unwrap();
            (
                Ctx::new(t.path(), Duration::from_secs(60)).unwrap(),
                Some(t),
            )
        }
    }
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_can::register(&mut r);
    r
}

fn png_ok(p: &Path) {
    let b = std::fs::read(p).unwrap();
    assert!(b.starts_with(b"\x89PNG"), "{} is not a PNG", p.display());
    assert!(b.len() > 5000, "{} is suspiciously small", p.display());
}

static REG: std::sync::LazyLock<Registry> = std::sync::LazyLock::new(reg);

fn dbc() -> &'static dyn Format {
    REG.get("dbc").unwrap()
}

#[test]
fn registry_detects_each_format() {
    let r = reg();
    for (f, id) in [
        ("motohawk.dbc", "dbc"),
        ("comma_body.dbc", "dbc"),
        ("canfd.blf", "blf"),
        ("logfile.asc", "asc"),
        ("body_a.asc", "asc"),
        ("body_a.log", "candump"),
    ] {
        assert_eq!(r.detect(&fx(f)).unwrap().info().id, id, "{f}");
    }
    for f in r.list() {
        assert_eq!(f.family, "vehicle");
        for op in f.ops {
            let s = r.get(f.id).unwrap().args_schema(*op);
            assert_eq!(s["type"], "object", "{} {:?}", f.id, op);
        }
    }
}

#[test]
fn dbc_inspect_motohawk() {
    let (c, _t) = ctx("dbc_inspect");
    let r = dbc()
        .inspect(&c, &fx("motohawk.dbc"), &Value::Null)
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["counts"]["messages"], 1);
    assert_eq!(s["counts"]["signals"], 3);
    assert_eq!(s["nodes"][0]["name"], "PCM1");
    let m = &s["messages"][0];
    assert_eq!(m["id"], "0x1F0");
    assert_eq!(m["name"], "ExampleMessage");
    assert_eq!(m["sender"], "PCM1");
    assert_eq!(
        m["comment"],
        "Example message used as template in MotoHawk models."
    );
    let t = &m["signals"][0];
    assert_eq!(t["name"], "Temperature");
    assert_eq!(
        (t["start_bit"].as_u64(), t["length"].as_u64()),
        (Some(0), Some(12))
    );
    assert_eq!(t["byte_order"], "big_endian");
    assert_eq!(t["signed"], true);
    assert_eq!(t["factor"], 0.01);
    assert_eq!(t["offset"], 250);
    assert_eq!(t["unit"], "degK");
    assert_eq!(t["receivers"], json!(["PCM1", "FOO"]));
    assert_eq!(
        m["signals"][2]["values"],
        json!({"0": "Disabled", "1": "Enabled"})
    );
    assert_eq!(s["attribute_definitions"][0]["name"], "GenMsgCycleTime");
}

#[test]
fn dbc_inspect_multiplexed_and_large() {
    let (c, _t) = ctx("dbc_inspect_mux");
    let r = dbc()
        .inspect(
            &c,
            &fx("tesla_model3_party.dbc"),
            &json!({"signals": false}),
        )
        .unwrap();
    assert!(
        r.summary["counts"]["multiplexed_messages"]
            .as_u64()
            .unwrap()
            >= 1
    );
    assert_eq!(r.summary["counts"]["messages"], 23);
    let r = dbc()
        .inspect(&c, &fx("multiplex_2.dbc"), &Value::Null)
        .unwrap();
    let ext = r.summary["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|m| m["signals"].as_array().unwrap().iter())
        .filter(|s| s.get("ext_mux").is_some())
        .count();
    assert!(ext >= 2, "extended multiplexing (SG_MUL_VAL_) is reported");
    // max_rows caps the summary.
    let mut small = ctx("dbc_inspect_cap").0;
    small.max_rows = 5;
    let r = dbc()
        .inspect(&small, &fx("toyota_prius_2010_pt.dbc"), &Value::Null)
        .unwrap();
    assert!(r.truncated);
}

#[test]
fn dbc_query_decode_frame() {
    let (c, _t) = ctx("dbc_decode");
    // cantools encodes {Temperature: 250.1, AverageRadius: 3.2, Enable: 1} as c0 01 40 00 00 00 00 00.
    let r = dbc()
        .query(
            &c,
            &fx("motohawk.dbc"),
            &json!({"id": "0x1F0", "data": "C0 01 40 00 00 00 00 00"}),
        )
        .unwrap();
    let sigs = r.summary["decoded"][0]["signals"].as_array().unwrap();
    let get = |n: &str| sigs.iter().find(|s| s["signal"] == n).unwrap().clone();
    assert!((get("Temperature")["value"].as_f64().unwrap() - 250.1).abs() < 1e-9);
    assert!((get("AverageRadius")["value"].as_f64().unwrap() - 3.2).abs() < 1e-9);
    assert_eq!(get("Enable")["label"], "Enabled");
    assert_eq!(get("Temperature")["unit"], "degK");
    // Multiplexed: only the signals of the active multiplexer value decode.
    let tesla = fx("tesla_model3_party.dbc");
    let db = dbc()
        .query(
            &c,
            &tesla,
            &json!({"kind": "signals", "signal": "VCFRONT_uiAudioLVState"}),
        )
        .unwrap();
    let msg = db.summary["rows"][0]["message"]
        .as_str()
        .unwrap()
        .to_string();
    let r0 = dbc()
        .query(
            &c,
            &tesla,
            &json!({"message": msg, "data": "00 00 00 00 00 00 00 00"}),
        )
        .unwrap();
    let r1 = dbc()
        .query(
            &c,
            &tesla,
            &json!({"message": msg, "data": "01 00 00 00 00 00 00 00"}),
        )
        .unwrap();
    let names = |r: &formats::OpResult| {
        r.summary["decoded"][0]["signals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["signal"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert!(names(&r0).contains(&"VCFRONT_uiAudioLVState".to_string()));
    assert!(!names(&r1).contains(&"VCFRONT_uiAudioLVState".to_string()));
}

#[test]
fn dbc_query_search() {
    let (c, _t) = ctx("dbc_search");
    let p = fx("toyota_prius_2010_pt.dbc");
    let r = dbc().query(&c, &p, &json!({"regex": "speed"})).unwrap();
    assert!(r.summary["matched"].as_u64().unwrap() >= 2);
    assert!(r.summary["rows"].as_array().unwrap().iter().all(|row| {
        let s = format!("{}{}{}", row["signal"], row["message"], row["unit"]).to_lowercase();
        s.contains("speed") || !row["comment"].as_str().unwrap_or("").is_empty()
    }));
    let r = dbc()
        .query(
            &c,
            &fx("motohawk.dbc"),
            &json!({"kind": "messages", "node": "FOO"}),
        )
        .unwrap();
    assert_eq!(r.summary["matched"], 1);
    let r = dbc()
        .query(
            &c,
            &fx("motohawk.dbc"),
            &json!({"kind": "messages", "node": "NOBODY"}),
        )
        .unwrap();
    assert_eq!(r.summary["matched"], 0);
    let r = dbc()
        .query(&c, &fx("tesla_model3_party.dbc"), &json!({"regex": "."}))
        .unwrap();
    assert!(
        r.outputs
            .iter()
            .any(|o| o.path.extension().unwrap() == "csv"),
        "large results come with a CSV"
    );
}

#[test]
fn dbc_render_layouts() {
    let (c, _t) = ctx("dbc_render");
    let r = dbc()
        .render(
            &c,
            &fx("motohawk.dbc"),
            &json!({"message": "ExampleMessage"}),
        )
        .unwrap();
    let png = r
        .outputs
        .iter()
        .find(|o| o.path.extension().unwrap() == "png")
        .unwrap();
    png_ok(&png.path);
    let svg = std::fs::read_to_string(
        &r.outputs
            .iter()
            .find(|o| o.path.extension().unwrap() == "svg")
            .unwrap()
            .path,
    )
    .unwrap();
    assert!(svg.contains("Temperature") && svg.contains("MSB") && svg.contains("degK"));
    // Multiplexed: one image per multiplexer value.
    let tesla = fx("tesla_model3_party.dbc");
    let q = dbc()
        .query(
            &c,
            &tesla,
            &json!({"kind": "signals", "signal": "VCFRONT_uiAudioLVState"}),
        )
        .unwrap();
    let msg = q.summary["rows"][0]["message"]
        .as_str()
        .unwrap()
        .to_string();
    let r = dbc().render(&c, &tesla, &json!({"message": msg})).unwrap();
    let pngs: Vec<_> = r
        .outputs
        .iter()
        .filter(|o| o.path.extension().unwrap() == "png")
        .collect();
    assert!(pngs.len() >= 2);
    assert!(pngs
        .iter()
        .any(|o| o.role.as_deref().is_some_and(|r| r.contains("mux-0"))));
    for p in pngs {
        png_ok(&p.path);
    }
    // Default: several messages.
    let r = dbc()
        .render(&c, &fx("comma_body.dbc"), &json!({"limit": 3}))
        .unwrap();
    assert_eq!(
        r.outputs
            .iter()
            .filter(|o| o.path.extension().unwrap() == "png")
            .count(),
        3
    );
    assert!(r.truncated);
}

#[test]
fn dbc_convert_csv_json() {
    let (c, _t) = ctx("dbc_convert");
    let r = dbc()
        .convert(&c, &fx("comma_body.dbc"), "csv", &Value::Null)
        .unwrap();
    let csv = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(csv.starts_with("message,id,extended,dlc,sender,signal,start_bit"));
    assert!(csv.contains(
        "\nMOTORS_DATA,0x201,false,8,XXX,SPEED_L,7,16,big_endian,true,1,0,-1000,1000,,XXX,"
    ));
    let r = dbc()
        .convert(&c, &fx("motohawk.dbc"), "json", &Value::Null)
        .unwrap();
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(&r.outputs[0].path).unwrap()).unwrap();
    assert_eq!(v["messages"][0]["signals"][1]["name"], "AverageRadius");
    assert!(dbc()
        .convert(&c, &fx("motohawk.dbc"), "xlsx", &Value::Null)
        .is_err());
}

#[test]
fn dbc_edit_preserves_bytes_and_diff_reports_it() {
    let (c, t) = ctx("dbc_edit");
    let src = fx("motohawk.dbc");
    let out = c.out_dir.join("motohawk.edited.dbc");
    let r = dbc()
        .edit(
            &c,
            &src,
            &json!({"out": out, "edits": [
                {"op": "rename_signal", "message": "ExampleMessage", "signal": "Enable", "new_name": "EnableSwitch"},
                {"op": "set_signal", "message": "0x1F0", "signal": "Temperature", "factor": 0.02, "unit": "K", "max": 300, "comment": "Coolant temperature"},
                {"op": "add_value", "message": "ExampleMessage", "signal": "EnableSwitch", "value": 2, "label": "Fault"},
                {"op": "add_value", "message": "ExampleMessage", "signal": "EnableSwitch", "value": 1, "label": "On"}
            ]}),
        )
        .unwrap();
    assert_eq!(r.outputs[0].path, out);
    assert_eq!(
        r.summary["edits"][0]["references_updated"], 1,
        "VAL_ reference renamed"
    );
    let before = std::fs::read_to_string(&src).unwrap();
    let after = std::fs::read_to_string(&out).unwrap();
    assert!(
        after.contains("\r\n") && !after.replace("\r\n", "").contains('\n'),
        "CRLF line endings kept"
    );
    assert!(
        after.contains(" SG_ Temperature : 0|12@0- (0.02,250) [229.52|300] \"K\"  PCM1,FOO\r\n")
    );
    assert!(after.contains("VAL_ 496 EnableSwitch 0 \"Disabled\" 1 \"On\" 2 \"Fault\" ;"));
    assert!(after.contains("CM_ SG_ 496 Temperature \"Coolant temperature\";"));
    // Untouched lines are identical.
    let unchanged = before
        .lines()
        .filter(|l| !l.contains("Temperature") && !l.contains("Enable") && !l.starts_with("CM_"))
        .all(|l| after.lines().any(|m| m == l));
    assert!(unchanged);
    // The input is not modified.
    assert!(before.contains("SG_ Enable :"));
    // Edited file re-inspects.
    let i = dbc().inspect(&c, &out, &Value::Null).unwrap();
    assert_eq!(
        i.summary["messages"][0]["signals"][2]["name"],
        "EnableSwitch"
    );

    // Diff original vs edited.
    let d = dbc().diff(&c, &src, &out, &Value::Null).unwrap();
    let s = &d.summary;
    assert_eq!(s["identical"], false);
    let ch = &s["messages_changed"][0];
    assert_eq!(ch["signals_added"], json!(["EnableSwitch"]));
    assert_eq!(ch["signals_removed"], json!(["Enable"]));
    let temp = ch["signals_changed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["signal"] == "Temperature")
        .unwrap();
    assert_eq!(
        temp["fields"]["factor"],
        json!({"before": 0.01, "after": 0.02})
    );
    assert_eq!(
        temp["fields"]["unit"],
        json!({"before": "degK", "after": "K"})
    );
    assert!(temp["fields"].get("comment").is_some());
    let roles: Vec<_> = d
        .outputs
        .iter()
        .filter(|o| o.path.extension().unwrap() == "png")
        .map(|o| o.role.clone().unwrap())
        .collect();
    assert_eq!(roles, vec!["before", "after"]);
    for o in d
        .outputs
        .iter()
        .filter(|o| o.path.extension().unwrap() == "png")
    {
        png_ok(&o.path);
    }
    // Same file: identical.
    let d = dbc().diff(&c, &src, &src, &Value::Null).unwrap();
    assert_eq!(d.summary["identical"], true);
    // Bad edits fail without writing.
    let bad = c.out_dir.join("bad.dbc");
    assert!(dbc().edit(&c, &src, &json!({"out": bad, "op": "rename_signal", "message": "ExampleMessage", "signal": "Nope", "new_name": "X"})).is_err());
    assert!(!bad.exists());
    drop(t);
}

#[test]
fn dbc_edit_inserts_missing_comment_and_value_table() {
    let (c, _t) = ctx("dbc_edit_insert");
    let src = fx("comma_body.dbc");
    let out = c.out_dir.join("body.dbc");
    dbc()
        .edit(
            &c,
            &src,
            &json!({"out": out, "edits": [
                {"op": "set_signal", "message": "BODY_DATA", "signal": "MCU_TEMP", "comment": "MCU die temperature", "unit": "degC"},
                {"op": "add_value", "message": "BODY_DATA", "signal": "CHARGER_CONNECTED", "value": 1, "label": "Connected"}
            ]}),
        )
        .unwrap();
    let r = dbc()
        .query(
            &c,
            &out,
            &json!({"message": "BODY_DATA", "signal": "MCU_TEMP"}),
        )
        .unwrap();
    assert_eq!(r.summary["rows"][0]["comment"], "MCU die temperature");
    assert_eq!(r.summary["rows"][0]["unit"], "degC");
    let r = dbc()
        .query(
            &c,
            &out,
            &json!({"message": "BODY_DATA", "data": "00 00 00 01"}),
        )
        .unwrap();
    let cc = r.summary["decoded"][0]["signals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["signal"] == "CHARGER_CONNECTED")
        .unwrap()
        .clone();
    assert_eq!(cc["label"], "Connected");
}

fn log(kind: &str) -> &'static dyn Format {
    REG.get(kind).unwrap()
}

#[test]
fn logs_inspect_candump_asc_blf() {
    let (c, _t) = ctx("log_inspect");
    let body = fx("comma_body.dbc");
    let a = log("candump")
        .inspect(&c, &fx("body_a.log"), &json!({"dbc": body}))
        .unwrap()
        .summary;
    assert_eq!(a["frames"], 803);
    assert_eq!(a["error_frames"], 1);
    assert_eq!(a["can_fd_frames"], 1);
    assert_eq!(a["extended_id_frames"], 1);
    assert_eq!(a["unique_ids"], 5);
    assert_eq!(a["channels"].as_array().unwrap().len(), 2);
    assert_eq!(a["start_utc"], "2023-11-14T22:13:20.000300Z");
    let motors = a["ids"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "0x201")
        .unwrap()
        .clone();
    assert_eq!(motors["message"], "MOTORS_DATA");
    assert_eq!(motors["count"], 500);
    assert!((motors["rate_hz"].as_f64().unwrap() - 100.0).abs() < 0.01);
    assert_eq!(a["dbc"]["unknown_ids"], json!(["0x123", "0x18FEF100"]));

    // The ASC copy has the same frames (and a Statistic line that is not a frame).
    let s = log("asc")
        .inspect(&c, &fx("body_a.asc"), &Value::Null)
        .unwrap()
        .summary;
    assert_eq!(s["frames"], 803);
    assert_eq!(s["error_frames"], 1);
    assert_eq!(s["can_fd_frames"], 1);
    assert_eq!(s["other_events"].as_u64().unwrap(), 1);
    assert_eq!(s["header_date"], "Tue Nov 14 10:13:20.000 pm 2023");

    // python-can's logfile.asc: CAN FD, error frames, remote frames, statistics and J1939TP lines.
    let s = log("asc")
        .inspect(&c, &fx("logfile.asc"), &Value::Null)
        .unwrap()
        .summary;
    assert_eq!(s["error_frames"], 4);
    assert_eq!(s["remote_frames"], 3);
    assert_eq!(
        s["can_fd_frames"], 3,
        "the fourth CANFD line is an error frame"
    );
    assert!(s["ids"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["id"] == "0x18EBFF00" && i["count"] == 8));

    // python-can BLF fixtures.
    let s = log("blf")
        .inspect(&c, &fx("canfd.blf"), &Value::Null)
        .unwrap()
        .summary;
    assert!(s["frames"].as_u64().unwrap() > 0);
    assert!(s["can_fd_frames"].as_u64().unwrap() > 0);
    let s = log("blf")
        .inspect(&c, &fx("issue.blf"), &Value::Null)
        .unwrap()
        .summary;
    assert!(s["frames"].as_u64().unwrap() > 0);
}

#[test]
fn logs_query_frames_signals_stats() {
    let (c, _t) = ctx("log_query");
    let body = fx("comma_body.dbc");
    let p = fx("body_a.log");
    let r = log("candump")
        .query(
            &c,
            &p,
            &json!({"mode": "frames", "ids": ["0x203"], "t_from": 1.0, "t_to": 2.0}),
        )
        .unwrap();
    assert_eq!(r.summary["matched"], 10);
    assert!(r.summary["rows"]
        .as_array()
        .unwrap()
        .iter()
        .all(|f| f["id"] == "0x203"));
    let r = log("candump")
        .query(&c, &p, &json!({"mode": "frames", "channel": "can1"}))
        .unwrap();
    assert_eq!(r.summary["matched"], 252);
    let r = log("candump")
        .query(
            &c,
            &p,
            &json!({"dbc": body, "signals": ["BODY_DATA.BATT_VOLTAGE"]}),
        )
        .unwrap();
    assert_eq!(r.summary["matched"], 50);
    let first = r.summary["rows"][0]["value"]
        .as_str()
        .unwrap()
        .parse::<f64>()
        .unwrap();
    assert!((first - 41.5).abs() < 0.011);
    // Stats per signal.
    let r = log("candump")
        .query(&c, &p, &json!({"dbc": body, "mode": "stats"}))
        .unwrap();
    let rows = r.summary["rows"].as_array().unwrap();
    let speed = rows
        .iter()
        .find(|x| x["message"] == "MOTORS_DATA" && x["signal"] == "SPEED_L")
        .unwrap();
    assert_eq!(speed["min"], "-400");
    assert_eq!(speed["max"], "400");
    assert_eq!(speed["count"], "500");
    // ASC gives the same decoded values.
    let r2 = log("asc")
        .query(
            &c,
            &fx("body_a.asc"),
            &json!({"dbc": body, "mode": "stats"}),
        )
        .unwrap();
    assert_eq!(r.summary["rows"], r2.summary["rows"]);
    // Decoding needs a DBC.
    assert!(log("candump")
        .query(&c, &p, &json!({"mode": "signals"}))
        .is_err());
}

#[test]
fn logs_render_charts_and_heatmap() {
    let (c, _t) = ctx("log_render");
    let body = fx("comma_body.dbc");
    let r = log("candump")
        .render(
            &c,
            &fx("body_a.log"),
            &json!({"dbc": body, "signals": ["SPEED_L", "SPEED_R", "BODY_DATA.BATT_VOLTAGE"]}),
        )
        .unwrap();
    let roles: Vec<_> = r
        .outputs
        .iter()
        .filter(|o| o.path.extension().unwrap() == "png")
        .map(|o| o.role.clone().unwrap())
        .collect();
    assert_eq!(roles, vec!["signals", "heatmap"]);
    for o in r
        .outputs
        .iter()
        .filter(|o| o.path.extension().unwrap() == "png")
    {
        png_ok(&o.path);
    }
    let svg = std::fs::read_to_string(
        &r.outputs
            .iter()
            .find(|o| o.role.as_deref() == Some("signals-svg"))
            .unwrap()
            .path,
    )
    .unwrap();
    assert!(svg.contains("MOTORS_DATA") && svg.contains("BODY_DATA.BATT_VOLTAGE"));
    assert_eq!(
        r.summary["charts"].as_array().unwrap().len(),
        2,
        "SPEED_L/R share one chart"
    );
    // Default signal choice skips counters and checksums.
    let r = log("asc")
        .render(&c, &fx("body_a.asc"), &json!({"dbc": body}))
        .unwrap();
    let chosen = r.summary["charts"].to_string();
    assert!(!chosen.contains("COUNTER") && !chosen.contains("CHECKSUM"));
    // Without a DBC: heatmap only.
    let r = log("asc")
        .render(&c, &fx("logfile.asc"), &Value::Null)
        .unwrap();
    assert_eq!(
        r.outputs
            .iter()
            .filter(|o| o.path.extension().unwrap() == "png")
            .count(),
        1
    );
    png_ok(&r.outputs[0].path);
    let r = log("blf")
        .render(&c, &fx("canfd.blf"), &Value::Null)
        .unwrap();
    png_ok(&r.outputs[0].path);
}

#[test]
fn logs_convert_roundtrips() {
    let (c, _t) = ctx("log_convert");
    let body = fx("comma_body.dbc");
    let src = fx("body_a.log");
    let stats = |kind: &str, p: &Path| {
        log(kind)
            .query(&c, p, &json!({"dbc": body, "mode": "stats"}))
            .unwrap()
            .summary["rows"]
            .clone()
    };
    let base = stats("candump", &src);
    let inspect = |kind: &str, p: &Path| log(kind).inspect(&c, p, &Value::Null).unwrap().summary;
    let base_i = inspect("candump", &src);
    // candump → ASC → candump, candump → BLF → ASC.
    let asc = log("candump")
        .convert(&c, &src, "asc", &Value::Null)
        .unwrap()
        .outputs[0]
        .path
        .clone();
    let a = inspect("asc", &asc);
    for k in [
        "frames",
        "error_frames",
        "can_fd_frames",
        "extended_id_frames",
        "unique_ids",
    ] {
        assert_eq!(a[k], base_i[k], "asc {k}");
    }
    assert_eq!(stats("asc", &asc), base);
    let back = log("asc")
        .convert(&c, &asc, "log", &Value::Null)
        .unwrap()
        .outputs[0]
        .path
        .clone();
    assert_eq!(stats("candump", &back), base);
    assert_eq!(
        inspect("candump", &back)["channels"],
        json!([{"channel": "can0", "frames": 551}, {"channel": "can1", "frames": 252}])
    );
    let blf = log("candump")
        .convert(&c, &src, "blf", &Value::Null)
        .unwrap()
        .outputs[0]
        .path
        .clone();
    let b = inspect("blf", &blf);
    for k in [
        "frames",
        "error_frames",
        "can_fd_frames",
        "extended_id_frames",
        "unique_ids",
    ] {
        assert_eq!(b[k], base_i[k], "blf {k}");
    }
    assert_eq!(stats("blf", &blf), base);
    let asc2 = log("blf")
        .convert(&c, &blf, "asc", &Value::Null)
        .unwrap()
        .outputs[0]
        .path
        .clone();
    assert_eq!(stats("asc", &asc2), base);
    // CSV raw and decoded, with filters.
    let r = log("candump")
        .convert(
            &c,
            &src,
            "csv",
            &json!({"ids": ["MOTORS_DATA"], "dbc": body, "t_to": 0.995}),
        )
        .unwrap();
    assert_eq!(r.summary["rows"], 100 * 6);
    let r = log("candump")
        .convert(&c, &src, "csv", &Value::Null)
        .unwrap();
    assert_eq!(r.summary["rows"], 803);
    let text = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(text
        .lines()
        .nth(1)
        .unwrap()
        .starts_with("0.000000,can0,0x201,false,Rx,8,,00 00 00 70 00 00 00 B2"));
    // python-can ASC → BLF keeps its CAN FD frames.
    let blf = log("asc")
        .convert(&c, &fx("logfile.asc"), "blf", &Value::Null)
        .unwrap()
        .outputs[0]
        .path
        .clone();
    assert_eq!(
        inspect("blf", &blf)["can_fd_frames"],
        inspect("asc", &fx("logfile.asc"))["can_fd_frames"]
    );
}

#[test]
fn logs_diff_ids_rates_and_signals() {
    let (c, _t) = ctx("log_diff");
    let body = fx("comma_body.dbc");
    let r = log("candump")
        .diff(
            &c,
            &fx("body_a.log"),
            &fx("body_b.log"),
            &json!({"dbc": body}),
        )
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["ids_added"][0]["id"], "0x7DF");
    assert_eq!(s["ids_removed"][0]["id"], "0x250");
    assert_eq!(s["ids_removed"][0]["message"], "TORQUE_CMD");
    let m = s["ids_rate_changed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "0x201")
        .unwrap()
        .clone();
    assert!((m["rate_change_pct"].as_f64().unwrap() + 50.0).abs() < 1.0);
    let v = s["signals_changed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["signal"] == "BODY_DATA.BATT_VOLTAGE")
        .unwrap()
        .clone();
    assert!(v["delta_min"].as_f64().unwrap() < -1.0);
    assert!(s["signals_only_in_a"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x == "TORQUE_CMD.TORQUE_L"));
    let roles: Vec<_> = r
        .outputs
        .iter()
        .filter(|o| o.path.extension().unwrap() == "png")
        .map(|o| o.role.clone().unwrap())
        .collect();
    assert_eq!(roles, vec!["before", "after"]);
    // A candump log against its ASC copy: same ids and rates.
    let r = log("candump")
        .diff(
            &c,
            &fx("body_a.log"),
            &fx("body_a.asc"),
            &json!({"dbc": body}),
        )
        .unwrap();
    assert_eq!(r.summary["ids_added"], json!([]));
    assert_eq!(r.summary["ids_removed"], json!([]));
    assert_eq!(r.summary["ids_rate_changed"], json!([]));
    assert_eq!(r.summary["signals_changed"], json!([]));
}

#[test]
fn ops_lists_match_implementations() {
    let r = reg();
    assert_eq!(r.get("dbc").unwrap().info().ops.len(), 6);
    assert!(!r.get("blf").unwrap().info().ops.contains(&Op::Edit));
}
