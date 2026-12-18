//! Every op of every format on real files (Beremiz PLCopen projects, RuSTy ST sources, AutomationML examples).

use formats::{Ctx, Format, Op, OutputKind, Registry};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn out_dir(tag: &str) -> (tempfile::TempDir, Ctx) {
    let d = tempfile::tempdir().unwrap();
    let base = match std::env::var_os("FORMATS_TEST_OUT") {
        Some(o) => PathBuf::from(o).join(tag),
        None => d.path().join("out"),
    };
    let ctx = Ctx::new(base, Duration::from_secs(60)).unwrap();
    (d, ctx)
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_plc::register(&mut r);
    r
}

fn png_ok(p: &Path) {
    let b = std::fs::read(p).unwrap();
    assert!(b.starts_with(b"\x89PNG"), "{} is not a PNG", p.display());
    assert!(b.len() > 4000, "{} looks empty", p.display());
}

fn copy_tmp(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::copy(fx(name), &p).unwrap();
    p
}

#[test]
fn detection_and_schemas() {
    let r = reg();
    assert_eq!(
        r.detect(&fx("beremiz_first_steps.xml")).unwrap().info().id,
        "plcopen"
    );
    assert_eq!(r.detect(&fx("timer_fb.st")).unwrap().info().id, "iec-st");
    assert_eq!(r.detect(&fx("CandyFactory.aml")).unwrap().info().id, "aml");
    for f in r.iter() {
        for op in f.info().ops {
            let s = f.args_schema(*op);
            assert_eq!(s["type"], "object", "{} {op:?}", f.info().id);
            if *op != Op::Convert {
                assert!(
                    s["properties"].as_object().is_some_and(|p| !p.is_empty()),
                    "{} {op:?} schema has no properties",
                    f.info().id
                );
            }
        }
    }
}

// ---------------- PLCopen ----------------

#[test]
fn plcopen_inspect() {
    let (_d, ctx) = out_dir("plcopen-inspect");
    let f = formats_plc::PlcOpenFormat;
    let r = f
        .inspect(&ctx, &fx("beremiz_first_steps.xml"), &json!({}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["name"], "First Steps");
    assert_eq!(s["counts"]["pous"], 7);
    assert_eq!(s["counts"]["pou_kinds"]["function_block"], 5);
    for lang in ["ST", "IL", "FBD", "LD", "SFC"] {
        assert!(
            s["counts"]["body_languages"][lang].as_u64().unwrap() >= 1,
            "{lang}"
        );
    }
    let tasks = s["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0]["interval_ms"], 100.0);
    assert_eq!(tasks[0]["instances"][0], "plc_task_instance : plc_prg");
    assert!(
        s["globals"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["name"] == "ResetCounterValue"
                && g["init"] == "17"
                && g["constant"] == true)
    );
    let prg = s["pous"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "plc_prg")
        .unwrap();
    let calls: Vec<&str> = prg["calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(
        calls.contains(&"CounterST") && calls.contains(&"AverageVal"),
        "{calls:?}"
    );
    assert_eq!(s["diagnostic_count"], 0, "{}", s["diagnostics"]);

    let r = f
        .inspect(
            &ctx,
            &fx("beremiz_first_steps.xml"),
            &json!({"pou": "AverageVal"}),
        )
        .unwrap();
    assert_eq!(r.summary["pou"]["return_type"], "REAL");
    assert!(
        r.summary["vars"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "InputsNumber" && v["init"] == "5.0")
    );
    assert!(r.summary["body"].as_str().unwrap().contains("INT_TO_REAL"));

    // Data types from the second project.
    let r = f
        .inspect(&ctx, &fx("beremiz_python.xml"), &json!({}))
        .unwrap();
    let types = r.summary["data_types"].as_array().unwrap();
    assert!(
        types.iter().any(|t| t["name"] == "StateMachine"
            && t["kind"] == "enum"
            && t["values"][1] == "START")
    );
    assert!(
        types
            .iter()
            .any(|t| t["name"] == "blups" && t["base"] == "ARRAY[0..31] OF CPLX_TYPE")
    );
}

#[test]
fn plcopen_query() {
    let (_d, ctx) = out_dir("plcopen-query");
    let f = formats_plc::PlcOpenFormat;
    let p = fx("beremiz_first_steps.xml");
    let r = f
        .query(
            &ctx,
            &p,
            &json!({"what": "variables", "name": "Cnt*", "section": "output"}),
        )
        .unwrap();
    assert!(r.summary["count"].as_u64().unwrap() >= 5);
    // Cnt in CounterST: written and read.
    let r = f
        .query(
            &ctx,
            &p,
            &json!({"what": "xrefs", "pou": "CounterST", "name": "Cnt"}),
        )
        .unwrap();
    let rows = r.summary["rows"].as_array().unwrap();
    assert!(rows.iter().any(|x| x["access"] == "write"), "{rows:?}");
    assert!(rows.iter().any(|x| x["access"] == "read"));
    // LD coil writes, IL ST writes, SFC action blocks.
    for (pou, var) in [
        ("CounterLD", "Out"),
        ("CounterIL", "Cnt"),
        ("CounterSFC", "OUT"),
    ] {
        let r = f
            .query(
                &ctx,
                &p,
                &json!({"what": "xrefs", "pou": pou, "name": var, "access": "write"}),
            )
            .unwrap();
        assert!(
            r.summary["count"].as_u64().unwrap() >= 1,
            "{pou}.{var} write not found"
        );
    }
    let r = f
        .query(&ctx, &p, &json!({"what": "calls", "callee": "CounterLD"}))
        .unwrap();
    assert_eq!(r.summary["rows"][0]["caller"], "plc_prg");
    assert_eq!(r.summary["rows"][0]["instance"], "CounterLD0");
    let r = f.query(&ctx, &p, &json!({"what": "tasks"})).unwrap();
    assert_eq!(r.summary["rows"][1]["interval"], "T#20ms");
    let r = f
        .query(&ctx, &p, &json!({"what": "pous", "kind": "function_block"}))
        .unwrap();
    assert_eq!(r.summary["count"], 5);
    assert!(f.query(&ctx, &p, &json!({"what": "nope"})).is_err());
}

#[test]
fn plcopen_render() {
    let (_d, ctx) = out_dir("plcopen-render");
    let f = formats_plc::PlcOpenFormat;
    let r = f
        .render(&ctx, &fx("beremiz_first_steps.xml"), &json!({}))
        .unwrap();
    let roles: Vec<String> = r.outputs.iter().filter_map(|o| o.role.clone()).collect();
    assert!(roles.contains(&"callgraph".to_string()));
    for want in [
        "body-plc_prg",
        "body-CounterLD",
        "body-CounterSFC",
        "body-CounterFBD",
    ] {
        assert!(
            roles.iter().any(|r| r == want),
            "missing {want} in {roles:?}"
        );
    }
    for o in r.outputs.iter().filter(|o| o.kind == OutputKind::Image) {
        png_ok(&o.path);
    }
    let svg = std::fs::read_to_string(
        &r.outputs
            .iter()
            .find(|o| o.role.as_deref() == Some("body-CounterSFC-svg"))
            .unwrap()
            .path,
    )
    .unwrap();
    assert!(svg.contains("ResetCounter") && svg.contains("NOT Reset"));
    let r = f.render(
        &ctx,
        &fx("beremiz_first_steps.xml"),
        &json!({"what": "body", "pou": "AverageVal"}),
    );
    assert!(r.is_err(), "ST-only POU has no graphical body");
}

#[test]
fn plcopen_convert() {
    let (_d, ctx) = out_dir("plcopen-convert");
    let f = formats_plc::PlcOpenFormat;
    let p = fx("beremiz_first_steps.xml");
    let r = f.convert(&ctx, &p, "st", &json!({})).unwrap();
    let st = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(st.contains("FUNCTION AverageVal : REAL"));
    assert!(st.contains("TASK plc_task(INTERVAL := T#100ms, PRIORITY := 1);"));
    assert!(st.contains("PROGRAM plc_task_instance WITH plc_task : plc_prg;"));
    // The exported ST parses back to the same POUs and tasks.
    let back = formats_plc::StFormat;
    let stp = r.outputs[0].path.clone();
    let i = back.inspect(&ctx, &stp, &json!({})).unwrap();
    assert_eq!(i.summary["counts"]["pous"], 7);
    assert_eq!(i.summary["counts"]["tasks"], 2);
    assert_eq!(
        i.summary["diagnostic_count"], 0,
        "{}",
        i.summary["diagnostics"]
    );

    let r = f.convert(&ctx, &p, "csv", &json!({})).unwrap();
    let csv = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(csv.starts_with("scope,name,section,type"));
    assert!(csv.contains("AverageVal,InputsNumber,local,REAL,5.0"));
    let r = f.convert(&ctx, &p, "json", &json!({})).unwrap();
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(&r.outputs[0].path).unwrap()).unwrap();
    assert!(v["call_graph"]["edges"].as_array().unwrap().len() >= 6);
    assert!(f.convert(&ctx, &p, "dxf", &json!({})).is_err());
}

#[test]
fn plcopen_edit_and_diff() {
    let (d, ctx) = out_dir("plcopen-edit");
    let f = formats_plc::PlcOpenFormat;
    let src = copy_tmp(d.path(), "beremiz_first_steps.xml");
    let original = std::fs::read(&src).unwrap();
    let out = d.path().join("edited.xml");
    let r = f
        .edit(&ctx, &src, &json!({"out": out, "edits": [
            {"action": "rename_variable", "pou": "CounterST", "from": "Cnt", "to": "Count"},
            {"action": "rename_variable", "pou": "plc_prg", "from": "CounterLD0", "to": "LadderCounter"},
            {"action": "set_initial_value", "pou": "plc_prg", "variable": "AVCnt", "value": "1.5"},
            {"action": "set_initial_value", "variable": "ResetCounterValue", "value": "42"},
            {"action": "set_task_interval", "task": "plc_task", "interval": "T#50ms"},
        ]}))
        .unwrap();
    assert_eq!(
        std::fs::read(&src).unwrap(),
        original,
        "input must not change"
    );
    assert_eq!(r.outputs[0].path, out);
    let i = f.inspect(&ctx, &out, &json!({"pou": "CounterST"})).unwrap();
    assert!(
        i.summary["vars"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "Count")
    );
    assert!(
        i.summary["body"]
            .as_str()
            .unwrap()
            .contains("Count := Count + 1"),
        "{}",
        i.summary["body"]
    );
    let q = f
        .query(&ctx, &out, &json!({"what": "calls", "callee": "CounterLD"}))
        .unwrap();
    assert_eq!(q.summary["rows"][0]["instance"], "LadderCounter");
    let i = f.inspect(&ctx, &out, &json!({})).unwrap();
    assert_eq!(i.summary["tasks"][0]["interval"], "T#50ms");
    assert!(
        i.summary["globals"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["name"] == "ResetCounterValue" && g["init"] == "42")
    );
    assert!(
        f.edit(
            &ctx,
            &src,
            &json!({"action": "rename_variable", "pou": "CounterST", "from": "Nope", "to": "X"})
        )
        .is_err()
    );

    let r = f.diff(&ctx, &src, &out, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["identical"], false);
    let changed = s["pous"]["changed"].as_array().unwrap();
    let cst = changed.iter().find(|c| c["pou"] == "CounterST").unwrap();
    assert!(
        cst["changes"]["variables"]["added"][0]
            .as_str()
            .unwrap()
            .starts_with("Count")
    );
    assert!(cst["changes"]["body"]["lines_added"].as_u64().unwrap() >= 1);
    let prg = changed.iter().find(|c| c["pou"] == "plc_prg").unwrap();
    assert_eq!(
        prg["changes"]["variables"]["changed"][0]["changes"]["init"]["after"],
        "1.5"
    );
    assert_eq!(s["tasks"]["changed"][0]["interval"][1], "T#50ms");
    assert_eq!(s["globals"]["changed"][0]["changes"]["init"]["after"], "42");
    let roles: Vec<&str> = r.outputs.iter().filter_map(|o| o.role.as_deref()).collect();
    assert!(roles.contains(&"before") && roles.contains(&"after"));
    let same = f.diff(&ctx, &src, &src, &json!({"images": false})).unwrap();
    assert_eq!(same.summary["identical"], true);
}

// ---------------- Structured Text ----------------

#[test]
fn st_inspect_and_query() {
    let (_d, ctx) = out_dir("st-inspect");
    let f = formats_plc::StFormat;
    let r = f.inspect(&ctx, &fx("timer_fb.st"), &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["diagnostic_count"], 0, "{}", s["diagnostics"]);
    assert_eq!(s["counts"]["data_types"], 3);
    assert!(
        s["pous"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "fb_Copy" && p["kind"] == "function_block")
    );
    let main = s["pous"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "main")
        .unwrap();
    let calls: Vec<&str> = main["calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(
        calls.contains(&"TON") && calls.contains(&"funcInvert"),
        "{calls:?}"
    );

    let r = f.inspect(&ctx, &fx("counters.st"), &json!({})).unwrap();
    assert_eq!(
        r.summary["diagnostic_count"], 0,
        "{}",
        r.summary["diagnostics"]
    );
    assert!(r.summary["counts"]["pous"].as_u64().unwrap() >= 10);

    // ACTIONS blocks attach to their program.
    let r = f
        .inspect(&ctx, &fx("actions.st"), &json!({"pou": "main"}))
        .unwrap();
    assert_eq!(r.summary["actions"].as_array().unwrap().len(), 2);
    let q = f
        .query(
            &ctx,
            &fx("actions.st"),
            &json!({"what": "xrefs", "name": "b"}),
        )
        .unwrap();
    assert!(
        q.summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["access"] == "write" && x["context"] == "action2")
    );

    let q = f
        .query(
            &ctx,
            &fx("timer_fb.st"),
            &json!({"what": "variables", "type": "TON*"}),
        )
        .unwrap();
    assert!(q.summary["count"].as_u64().unwrap() >= 2);
    let q = f
        .query(
            &ctx,
            &fx("timer_fb.st"),
            &json!({"what": "xrefs", "pou": "main", "name": "myTON", "access": "call"}),
        )
        .unwrap();
    assert!(q.summary["count"].as_u64().unwrap() >= 1);
    let q = f
        .query(&ctx, &fx("timer_fb.st"), &json!({"what": "types"}))
        .unwrap();
    assert!(
        q.summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "MyStruct" && t["kind"] == "struct")
    );
    let q = f
        .query(
            &ctx,
            &fx("timer_fb.st"),
            &json!({"what": "calls", "pou": "main"}),
        )
        .unwrap();
    assert!(
        q.summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["callee"] == "funcInvert" && c["callee_origin"] == "project")
    );
}

#[test]
fn st_render_convert() {
    let (_d, ctx) = out_dir("st-render");
    let f = formats_plc::StFormat;
    let r = f.render(&ctx, &fx("timer_fb.st"), &json!({})).unwrap();
    png_ok(&r.outputs[0].path);
    let r = f
        .convert(&ctx, &fx("timer_fb.st"), "csv", &json!({}))
        .unwrap();
    let csv = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(csv.contains("GLOBAL,gl_BOOL,global,BOOL"));
    let r = f
        .convert(&ctx, &fx("timer_fb.st"), "json", &json!({}))
        .unwrap();
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(&r.outputs[0].path).unwrap()).unwrap();
    assert!(
        v["pous"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["xrefs"].as_array().is_some_and(|x| !x.is_empty()))
    );
}

#[test]
fn st_edit_and_diff() {
    let (d, ctx) = out_dir("st-edit");
    let f = formats_plc::StFormat;
    let src = d.path().join("plant.st");
    std::fs::write(
        &src,
        "FUNCTION_BLOCK Pump\nVAR_INPUT run : BOOL; END_VAR\nVAR_OUTPUT speed : REAL; END_VAR\nVAR ramp : REAL := 0.5; t : TON; END_VAR\nt(IN := run, PT := T#2s);\nIF t.Q THEN speed := speed + ramp; ELSE speed := 0.0; END_IF;\nEND_FUNCTION_BLOCK\n\nPROGRAM Main\nVAR p1 : Pump; speed : REAL; END_VAR\np1(run := TRUE);\nspeed := p1.speed;\nEND_PROGRAM\n\nCONFIGURATION Cell\n  RESOURCE R1 ON PLC\n    TASK cyclic(INTERVAL := T#10ms, PRIORITY := 1);\n    PROGRAM main1 WITH cyclic : Main;\n  END_RESOURCE\nEND_CONFIGURATION\n",
    )
    .unwrap();
    let r = f
        .edit(
            &ctx,
            &src,
            &json!({"edits": [
                {"action": "rename_variable", "pou": "Pump", "from": "speed", "to": "rpm"},
                {"action": "set_initial_value", "pou": "Pump", "variable": "ramp", "value": "0.25"},
                {"action": "set_initial_value", "pou": "Main", "variable": "speed", "value": "1.0"},
                {"action": "set_task_interval", "task": "cyclic", "interval": "T#5ms"},
            ]}),
        )
        .unwrap();
    let out = r.outputs[0].path.clone();
    assert!(out.ends_with("plant.edited.st"));
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("rpm := rpm + ramp"), "{text}");
    assert!(text.contains("VAR_OUTPUT rpm : REAL;"));
    // Main is untouched by the scoped rename (its own `speed` and the member access p1.speed stay).
    assert!(text.contains("speed := p1.speed;"));
    assert!(text.contains("ramp : REAL := 0.25;"));
    assert!(text.contains("speed : REAL := 1.0;"));
    assert!(text.contains("TASK cyclic(INTERVAL := T#5ms, PRIORITY := 1);"));
    let d2 = f.diff(&ctx, &src, &out, &json!({})).unwrap();
    let ch = d2.summary["pous"]["changed"].as_array().unwrap();
    assert_eq!(ch.len(), 2);
    assert_eq!(d2.summary["tasks"]["changed"][0]["interval"][1], "T#5ms");
    assert!(
        d2.outputs
            .iter()
            .any(|o| o.role.as_deref() == Some("after"))
    );
}

// ---------------- AutomationML ----------------

#[test]
fn aml_inspect_query() {
    let (_d, ctx) = out_dir("aml-inspect");
    let f = formats_plc::AmlFormat;
    let r = f
        .inspect(&ctx, &fx("CandyFactory.aml"), &json!({}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["schema_version"], "2.15");
    assert_eq!(s["header"]["WriterName"], "AutomationML Editor");
    assert!(s["counts"]["internal_elements"].as_u64().unwrap() > 10);
    assert!(s["counts"]["internal_links"].as_u64().unwrap() >= 1);
    assert_eq!(s["hierarchy"][0]["name"], "CandyFactory");

    let q = f
        .query(&ctx, &fx("CandyFactory.aml"), &json!({"what": "links"}))
        .unwrap();
    let rows = q.summary["rows"].as_array().unwrap();
    let wire = rows.iter().find(|l| l["name"] == "Switch1 - PLC1").unwrap();
    assert!(
        !wire["a_element"]
            .as_str()
            .unwrap()
            .starts_with("unresolved"),
        "{wire}"
    );
    let q = f
        .query(
            &ctx,
            &fx("CandyFactory.aml"),
            &json!({"what": "elements", "name": "Wire*"}),
        )
        .unwrap();
    assert!(q.summary["count"].as_u64().unwrap() >= 1);
    let q = f
        .query(
            &ctx,
            &fx("CandyFactory.aml"),
            &json!({"what": "attributes"}),
        )
        .unwrap();
    assert!(q.summary["count"].as_u64().unwrap() >= 1);
    let q = f
        .query(&ctx, &fx("MasterDatei.aml"), &json!({"what": "classes"}))
        .unwrap();
    assert!(q.summary["count"].as_u64().unwrap() >= 5);
    let one = rows[0]["owner"].as_str().unwrap().to_string();
    let r = f
        .inspect(&ctx, &fx("CandyFactory.aml"), &json!({"element": one}))
        .unwrap();
    assert!(r.summary["element"]["path"].is_string());
}

#[test]
fn aml_caex3_collada_connectors() {
    let (d, ctx) = out_dir("aml-caex3");
    let f = formats_plc::AmlFormat;
    let r = f.inspect(&ctx, &fx("Robots.aml"), &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["schema_version"], "3.0");
    assert_eq!(s["header"]["SuperiorStandardVersion"], "AutomationML 2.10");
    let conns = s["external_data_connectors"].as_array().unwrap();
    assert_eq!(conns.len(), 2);
    assert_eq!(conns[0]["kind"], "COLLADA");
    assert_eq!(conns[0]["ref_uri"], "kr360.dae");
    assert_eq!(conns[0]["scope"], "library");
    let q = f
        .query(
            &ctx,
            &fx("Robots.aml"),
            &json!({"what": "interfaces", "class": "*COLLADA*"}),
        )
        .unwrap();
    assert_eq!(q.summary["count"], 2);
    assert_eq!(conns[0]["element"], "RobotLib/KR360/Robot");
    // Edit inside the default CAEX 3.0 namespace.
    let src = copy_tmp(d.path(), "Robots.aml");
    let r = f.edit(&ctx, &src, &json!({"element": "6208b2e0-4c1e-4585-8c9c-ca530ea4fc12", "attribute": "Payload", "value": "12", "unit": "kg", "data_type": "xs:double"})).unwrap();
    let i = f
        .inspect(
            &ctx,
            &r.outputs[0].path,
            &json!({"element": "6208b2e0-4c1e-4585-8c9c-ca530ea4fc12"}),
        )
        .unwrap();
    assert!(
        i.summary["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["path"] == "Payload" && a["unit"] == "kg")
    );
}

#[test]
fn aml_render_convert() {
    let (_d, ctx) = out_dir("aml-render");
    let f = formats_plc::AmlFormat;
    let r = f.render(&ctx, &fx("CandyFactory.aml"), &json!({})).unwrap();
    png_ok(&r.outputs[0].path);
    let r = f.render(&ctx, &fx("MasterDatei.aml"), &json!({})).unwrap();
    png_ok(&r.outputs[0].path);
    let r = f
        .convert(&ctx, &fx("CandyFactory.aml"), "json", &json!({}))
        .unwrap();
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(&r.outputs[0].path).unwrap()).unwrap();
    assert_eq!(v["hierarchies"][0]["name"], "CandyFactory");
    let r = f
        .convert(&ctx, &fx("CandyFactory.aml"), "csv", &json!({}))
        .unwrap();
    assert!(
        std::fs::read_to_string(&r.outputs[0].path)
            .unwrap()
            .starts_with("element_id,element,class")
    );
}

#[test]
fn aml_edit_and_diff() {
    let (d, ctx) = out_dir("aml-edit");
    let f = formats_plc::AmlFormat;
    let src = copy_tmp(d.path(), "CandyFactory.aml");
    let original = std::fs::read(&src).unwrap();
    let r = f
        .edit(&ctx, &src, &json!({"edits": [
            {"element": "CandyFactory/PhysicalNetwork/Wire1", "attribute": "Length", "value": 12.5, "unit": "m", "data_type": "xs:double"},
            {"element": "17d9f113-ecd7-4c92-8892-fc9d609e604f", "attribute": "Vendor/Name", "value": "ACME"},
        ]}))
        .unwrap();
    assert_eq!(std::fs::read(&src).unwrap(), original);
    let out = r.outputs[0].path.clone();
    let i = f
        .inspect(
            &ctx,
            &out,
            &json!({"element": "17d9f113-ecd7-4c92-8892-fc9d609e604f"}),
        )
        .unwrap();
    let attrs = i.summary["attributes"].as_array().unwrap();
    assert!(
        attrs
            .iter()
            .any(|a| a["path"] == "Length" && a["value"] == "12.5" && a["unit"] == "m"),
        "{attrs:?}"
    );
    assert!(
        attrs
            .iter()
            .any(|a| a["path"] == "Vendor/Name" && a["value"] == "ACME")
    );
    // Setting it again replaces the value in place.
    let out2 = d.path().join("again.aml");
    f.edit(
        &ctx,
        &out,
        &json!({"element": "Wire1", "attribute": "Length", "value": "3", "out": out2}),
    )
    .unwrap();
    let i = f
        .inspect(&ctx, &out2, &json!({"element": "Wire1"}))
        .unwrap();
    assert!(
        i.summary["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["path"] == "Length" && a["value"] == "3")
    );

    let r = f.diff(&ctx, &src, &out2, &json!({})).unwrap();
    assert_eq!(r.summary["counts"]["changed"], 1);
    let ch = &r.summary["changed"][0];
    assert_eq!(ch["path"], "CandyFactory/PhysicalNetwork/Wire1");
    assert_eq!(ch["changes"]["attributes"].as_array().unwrap().len(), 3);
    assert!(
        r.outputs
            .iter()
            .any(|o| o.role.as_deref() == Some("before"))
    );
    let same = f.diff(&ctx, &src, &src, &json!({"images": false})).unwrap();
    assert_eq!(same.summary["identical"], true);
}

#[test]
fn large_optional_samples() {
    // Bigger public files, used when present (not committed).
    let (_d, ctx) = out_dir("large");
    for p in ["/tmp/plcfx/python.xml", "/tmp/plcfx/modbus.xml"] {
        let p = Path::new(p);
        if p.exists() {
            let r = formats_plc::PlcOpenFormat
                .inspect(&ctx, p, &json!({}))
                .unwrap();
            assert!(r.summary["counts"]["pous"].as_u64().unwrap() >= 1);
        }
    }
}
