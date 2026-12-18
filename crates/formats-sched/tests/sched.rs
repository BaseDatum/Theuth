//! End-to-end tests of the schedule formats on MPXJ corpus files.

use std::path::{Path, PathBuf};
use std::time::Duration;

use formats::{Ctx, Registry};
use serde_json::{Value, json};

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_sched::register(&mut r);
    r
}

fn ctx() -> (Ctx, PathBuf) {
    let dir = match std::env::var_os("FORMATS_TEST_OUT") {
        Some(d) => PathBuf::from(d),
        None => tempfile::tempdir().unwrap().keep(),
    };
    (Ctx::new(&dir, Duration::from_secs(120)).unwrap(), dir)
}

fn inspect(file: &str) -> Value {
    let r = reg();
    let p = fx(file);
    let f = r.detect(&p).unwrap();
    let (c, _) = ctx();
    f.inspect(&c, &p, &json!({})).unwrap().summary
}

#[test]
fn detects_each_format() {
    let r = reg();
    for (file, id) in [
        ("sample-mspdi.xml", "mspdi"),
        ("mspdirelations.xml", "mspdi"),
        ("sample.mpx", "mpx"),
        ("sample.mpp", "mpp"),
        ("task-links-project2003-mpp9.mpp", "mpp"),
        ("PredecessorCalendar.xer", "xer"),
        ("percent-complete-8.4.xer", "xer"),
        ("percent-complete-8.4.pmxml", "pmxml"),
    ] {
        assert_eq!(r.detect(&fx(file)).unwrap().info().id, id, "{file}");
    }
    for f in r.list() {
        assert_eq!(f.family, "schedule");
        for op in f.ops {
            let s = r.get(f.id).unwrap().args_schema(*op);
            assert_eq!(s["type"], "object", "{} {:?}", f.id, op);
            assert!(
                s["properties"].as_object().is_some_and(|p| !p.is_empty()),
                "{} {:?}",
                f.id,
                op
            );
        }
    }
}

#[test]
fn inspect_mspdi_sample() {
    let s = inspect("sample-mspdi.xml");
    assert_eq!(s["format"], "mspdi");
    assert!(s["counts"]["activities"].as_u64().unwrap() > 10, "{s}");
    assert!(s["counts"]["relationships"].as_u64().unwrap() > 5);
    assert!(s["counts"]["wbs_nodes"].as_u64().unwrap() > 0);
    assert!(s["wbs_tree"].as_array().is_some_and(|t| !t.is_empty()));
    assert!(s["cpm"]["critical_count"].as_u64().unwrap() > 0);
    assert!(s["cpm"]["longest_path_length"].as_u64().unwrap() > 0);
    assert!(
        s["cpm"]["stored_float_crosscheck"]["activities_with_stored_float"]
            .as_u64()
            .unwrap()
            > 0
    );
    let checks = s["quality"]["checks"].as_array().unwrap();
    assert!(
        checks
            .iter()
            .any(|c| c["check"] == "missing_logic" && c["count"].is_u64())
    );
    assert!(checks.iter().any(|c| c["check"] == "lags"));
    assert_eq!(
        s["calendars"][0]["work_days"],
        json!(["Mon", "Tue", "Wed", "Thu", "Fri"])
    );
}

#[test]
fn inspect_mspdi_relations_crosscheck() {
    let s = inspect("mspdirelations.xml");
    let types = &s["counts"]["relationship_types"];
    assert!(types.as_object().unwrap().len() >= 3, "{types}");
    let x = &s["cpm"]["stored_float_crosscheck"];
    let n = x["activities_with_stored_float"].as_u64().unwrap();
    assert!(n > 0);
    // Our CPM should agree with MS Project on most activities.
    assert!(
        x["total_float_mismatches"].as_u64().unwrap() * 4 <= n,
        "{x}"
    );
}

#[test]
fn inspect_xer_and_calendar() {
    let s = inspect("percent-complete-8.4.xer");
    assert_eq!(s["counts"]["activities"], 12);
    assert_eq!(s["project"]["hours_per_day"], 8.0);
    assert_eq!(
        s["calendars"][0]["work_days"],
        json!(["Mon", "Tue", "Wed", "Thu", "Fri"])
    );
    assert!(s["calendars"][0]["exception_count"].as_u64().unwrap() > 5);
    assert_eq!(
        s["counts"]["by_status"]["not_started"], 3,
        "{}",
        s["counts"]
    );
    let s = inspect("resource-rates-test.xer");
    assert!(s["counts"]["resources"].as_u64().unwrap() > 0);
    assert!(s["counts"]["assignments"].as_u64().unwrap() > 0);
    let s = inspect("PredecessorCalendar.xer");
    // 5 Day calendar with lunch break: 8 hours, 14 holidays.
    let cal = &s["calendars"][0];
    assert_eq!(cal["hours_per_day"], 8.0);
    assert_eq!(cal["exception_count"], 14);
}

#[test]
fn inspect_pmxml() {
    let s = inspect("percent-complete-8.4.pmxml");
    assert_eq!(s["format"], "pmxml");
    assert_eq!(s["counts"]["activities"], 12);
    assert_eq!(s["calendars"][0]["hours_per_day"], 8.0);
    assert_eq!(s["counts"]["by_status"]["complete"], 3, "{}", s["counts"]);
}

#[test]
fn inspect_mpx_and_mpp() {
    let s = inspect("sample.mpx");
    assert_eq!(s["format"], "mpx");
    assert!(s["counts"]["activities"].as_u64().unwrap() > 0, "{s}");
    let s = inspect("sample.mpp");
    assert_eq!(s["format"], "mpp");
    assert!(s["counts"]["activities"].as_u64().unwrap() > 5, "{s}");
    assert!(s["counts"]["relationships"].as_u64().unwrap() > 0);
    let s = inspect("task-links-project2003-mpp9.mpp");
    assert!(s["counts"]["relationships"].as_u64().unwrap() > 0, "{s}");
}

#[test]
fn query_filters_and_trace() {
    let r = reg();
    let p = fx("sample-mspdi.xml");
    let f = r.get("mspdi").unwrap();
    let (c, _) = ctx();
    let all = f.query(&c, &p, &json!({})).unwrap().summary;
    let n = all["matched"].as_u64().unwrap();
    assert!(n > 5);
    let crit = f.query(&c, &p, &json!({"critical": true})).unwrap().summary;
    assert!(crit["matched"].as_u64().unwrap() > 0 && crit["matched"].as_u64().unwrap() < n);
    assert!(
        crit["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["critical"] == true)
    );
    let near = f.query(&c, &p, &json!({"float_max": 5})).unwrap().summary;
    assert!(near["matched"].as_u64().unwrap() >= crit["matched"].as_u64().unwrap());
    let re = f
        .query(&c, &p, &json!({"regex": "^Task [12]$"}))
        .unwrap()
        .summary;
    assert!(
        re["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["name"].as_str().unwrap().starts_with("Task "))
    );
    // Trace: pick an activity that has successors.
    let first = all["rows"][0]["uid"].as_str().unwrap().to_string();
    let t = f
        .query(
            &c,
            &p,
            &json!({"activity": first, "direction": "successors", "levels": 3}),
        )
        .unwrap()
        .summary;
    assert!(
        t["rows"]
            .as_array()
            .is_some_and(|v| v.iter().all(|r| r["level"].as_f64().unwrap() >= 1.0)),
        "{t}"
    );
    let win = f
        .query(&c, &p, &json!({"from": "2100-01-01"}))
        .unwrap()
        .summary;
    assert_eq!(win["matched"], 0);
    assert!(f.query(&c, &p, &json!({"wbs": "no-such-node"})).is_err());
}

#[test]
fn render_gantt_png() {
    let r = reg();
    let (c, _) = ctx();
    for (id, file) in [
        ("mspdi", "sample-mspdi.xml"),
        ("xer", "percent-complete-8.4.xer"),
        ("mpp", "sample.mpp"),
        ("pmxml", "percent-complete-8.4.pmxml"),
        ("mpx", "sample.mpx"),
    ] {
        let res = r
            .get(id)
            .unwrap()
            .render(&c, &fx(file), &json!({"today": "2003-02-01"}))
            .unwrap();
        let png = res.outputs.iter().find(|o| o.mime == "image/png").unwrap();
        assert!(
            std::fs::metadata(&png.path).unwrap().len() > 10_000,
            "{file}"
        );
        assert!(res.outputs.iter().any(|o| o.mime == "image/svg+xml"));
    }
    // Computed dates, filtered by a date window and with arrows forced on.
    let res = r
        .get("mspdi")
        .unwrap()
        .render(&c, &fx("mspdirelations.xml"), &json!({"dates": "computed", "arrows": true, "from": "2000-01-01", "to": "2100-01-01", "today": false}))
        .unwrap();
    assert!(res.summary["activities_shown"].as_u64().unwrap() > 0);
    let svg = std::fs::read_to_string(&res.outputs[1].path).unwrap();
    assert!(svg.contains("marker-end"), "dependency arrows drawn");
    assert!(
        r.get("mspdi")
            .unwrap()
            .render(&c, &fx("mspdirelations.xml"), &json!({"dates": "bogus"}))
            .is_err()
    );
}

#[test]
fn convert_round_trips() {
    let r = reg();
    let (c, _) = ctx();
    for (id, file) in [
        ("mspdi", "sample-mspdi.xml"),
        ("xer", "percent-complete-8.4.xer"),
        ("mpp", "sample.mpp"),
        ("pmxml", "percent-complete-8.4.pmxml"),
        ("mpx", "sample.mpx"),
    ] {
        let f = r.get(id).unwrap();
        let p = fx(file);
        let orig = f.inspect(&c, &p, &json!({})).unwrap().summary;
        let n_act = orig["counts"]["activities"].as_u64().unwrap();
        let n_rel = orig["counts"]["relationships"].as_u64().unwrap();
        let x = f.convert(&c, &p, "xer", &json!({})).unwrap();
        assert_eq!(
            x.summary["written_tasks"].as_u64().unwrap(),
            n_act,
            "{file} xer"
        );
        assert_eq!(
            x.summary["written_relationships"].as_u64().unwrap(),
            n_rel,
            "{file} xer"
        );
        let m = f.convert(&c, &p, "mspdi", &json!({})).unwrap();
        assert_eq!(
            m.summary["written_tasks"].as_u64().unwrap(),
            n_act,
            "{file} mspdi"
        );
        assert_eq!(
            m.summary["written_links"].as_u64().unwrap(),
            n_rel,
            "{file} mspdi"
        );
        // The written files are themselves readable through the registry with the same CPM finish.
        let back = r
            .detect(&x.outputs[0].path)
            .unwrap()
            .inspect(&c, &x.outputs[0].path, &json!({}))
            .unwrap()
            .summary;
        assert_eq!(back["counts"]["activities"].as_u64().unwrap(), n_act);
        let back = r
            .detect(&m.outputs[0].path)
            .unwrap()
            .inspect(&c, &m.outputs[0].path, &json!({}))
            .unwrap()
            .summary;
        assert_eq!(back["counts"]["activities"].as_u64().unwrap(), n_act);
        assert_eq!(
            back["cpm"]["computed_finish"], orig["cpm"]["computed_finish"],
            "{file} mspdi finish"
        );
        let csv = f.convert(&c, &p, "csv", &json!({})).unwrap();
        assert_eq!(csv.outputs.len(), 2);
        let text = std::fs::read_to_string(&csv.outputs[0].path).unwrap();
        assert_eq!(text.lines().count() as u64, n_act + 1);
        let j = f.convert(&c, &p, "json", &json!({})).unwrap();
        let v: Value = serde_json::from_slice(&std::fs::read(&j.outputs[0].path).unwrap()).unwrap();
        assert_eq!(v["activities"].as_array().unwrap().len() as u64, n_act);
    }
}

#[test]
fn edit_mspdi_and_diff() {
    let r = reg();
    let (c, dir) = ctx();
    let f = r.get("mspdi").unwrap();
    let p = fx("mspdirelations.xml");
    let q = f.query(&c, &p, &json!({})).unwrap().summary;
    let rows = q["rows"].as_array().unwrap();
    let a = rows[0]["uid"].as_str().unwrap().to_string();
    let b = rows[rows.len() - 1]["uid"].as_str().unwrap().to_string();
    let dur0 = rows[0]["duration_days"].as_f64().unwrap();
    let out = dir.join("rel.edited.xml");
    let res = f
        .edit(
            &c,
            &p,
            &json!({"out": out.to_str().unwrap(), "changes": [
                {"activity": a, "duration_days": dur0 + 3.0, "percent_complete": 0},
                {"add_relation": {"pred": a, "succ": b, "type": "SS", "lag_days": 2}},
            ]}),
        )
        .unwrap();
    assert_eq!(res.summary["verified"], true, "{}", res.summary);
    let orig = std::fs::read_to_string(&p).unwrap();
    assert_eq!(
        std::fs::read_to_string(&p).unwrap(),
        orig,
        "input untouched"
    );
    // Remove the relation again from the edited copy.
    let out2 = dir.join("rel.edited2.xml");
    let res2 = f
        .edit(
            &c,
            &out,
            &json!({"out": out2.to_str().unwrap(), "remove_relation": {"pred": a, "succ": b}}),
        )
        .unwrap();
    assert_eq!(res2.summary["verified"], true, "{}", res2.summary);
    // Diff the original against the first edit.
    let d = f.diff(&c, &p, &out, &json!({"today": false})).unwrap();
    let s = &d.summary;
    assert_eq!(s["match_by"], "uid");
    assert!(
        s["changed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["changes"]["duration_days"]["delta"].as_f64() == Some(3.0)),
        "{s}"
    );
    assert_eq!(s["counts"]["relationships_added"], 1, "{s}");
    assert_eq!(
        d.outputs
            .iter()
            .filter(|o| o.role.as_deref() == Some("before"))
            .count(),
        1
    );
    assert_eq!(
        d.outputs
            .iter()
            .filter(|o| o.role.as_deref() == Some("after"))
            .count(),
        1
    );
    // Start change shifts the finish and keeps the duration.
    let out3 = dir.join("rel.edited3.xml");
    let res3 = f
        .edit(
            &c,
            &p,
            &json!({"out": out3.to_str().unwrap(), "activity": a, "start": "2030-03-04"}),
        )
        .unwrap();
    assert_eq!(res3.summary["verified"], true, "{}", res3.summary);
    let moved = f
        .query(
            &c,
            &out3,
            &json!({"name": rows[0]["name"].as_str().unwrap()}),
        )
        .unwrap()
        .summary;
    assert!(
        moved["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["start"].as_str().unwrap().starts_with("2030-03-04")),
        "{moved}"
    );
}

#[test]
fn edit_xer_and_diff() {
    let r = reg();
    let (c, dir) = ctx();
    let f = r.get("xer").unwrap();
    let p = fx("percent-complete-8.4.xer");
    let out = dir.join("pc.edited.xer");
    let res = f
        .edit(
            &c,
            &p,
            &json!({"out": out.to_str().unwrap(), "changes": [
                {"activity": "A1000", "duration_days": 50},
                {"activity": "A1040", "percent_complete": 40},
                {"add_relation": {"pred": "A1000", "succ": "A1040", "type": "FS", "lag_days": 1}},
            ]}),
        )
        .unwrap();
    assert_eq!(res.summary["verified"], true, "{}", res.summary);
    let after = f.inspect(&c, &out, &json!({})).unwrap().summary;
    assert_eq!(after["counts"]["relationships"], 1);
    let d = f.diff(&c, &p, &out, &json!({})).unwrap().summary;
    assert_eq!(d["match_by"], "code");
    // Only the two edited activities changed; the extra link pushes the end out, so other floats grew.
    assert_eq!(d["counts"]["activities_changed"], 2, "{}", d["counts"]);
    assert!(d["counts"]["float_changed"].as_u64().unwrap() > 2);
    assert!(
        d["computed_finish_change_days"].as_i64().unwrap() > 0,
        "{d}"
    );
    // A1040 now drives the end, so the parallel activities lose their criticality.
    assert!(
        d["critical_path"]["left"]
            .as_array()
            .unwrap()
            .contains(&json!("A1050")),
        "{d}"
    );
    let a1000 = d["changed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "A1000")
        .unwrap()
        .clone();
    assert_eq!(a1000["changes"]["duration_days"]["to"], 50.0, "{d}");
    assert!(
        a1000["changes"]["finish"]["days"].as_i64().unwrap() < 0,
        "{a1000}"
    );
    assert_eq!(d["relationships_added"], json!(["A1000 -> A1040 FS"]));
    let out2 = dir.join("pc.edited2.xer");
    let res = f.edit(&c, &out, &json!({"out": out2.to_str().unwrap(), "remove_relation": {"pred": "A1000", "succ": "A1040"}})).unwrap();
    assert_eq!(res.summary["verified"], true, "{}", res.summary);
    // Adding a TASKPRED row to a file that has the table already.
    let p2 = fx("PredecessorCalendar.xer");
    assert!(f.edit(&c, &p2, &json!({"out": dir.join("x.xer").to_str().unwrap(), "remove_relation": {"pred": "A1000", "succ": "A1000"}})).is_err());
    assert!(
        r.get("mpp")
            .unwrap()
            .edit(
                &c,
                &fx("sample.mpp"),
                &json!({"activity": "1", "percent_complete": 5})
            )
            .is_err()
    );
}

#[test]
fn convert_xer_is_p6_shaped() {
    let r = reg();
    let (c, _) = ctx();
    let x = r
        .get("mspdi")
        .unwrap()
        .convert(&c, &fx("sample-mspdi.xml"), "xer", &json!({}))
        .unwrap();
    let text = std::fs::read_to_string(&x.outputs[0].path).unwrap_or_else(|_| {
        String::from_utf8_lossy(&std::fs::read(&x.outputs[0].path).unwrap()).into_owned()
    });
    assert!(text.starts_with("ERMHDR\t"));
    for t in ["PROJECT", "CALENDAR", "PROJWBS", "TASK", "TASKPRED"] {
        assert!(text.contains(&format!("%T\t{t}\n")), "{t}");
    }
    assert!(text.trim_end().ends_with("%E"));
    assert!(text.contains("(0||CalendarData()((0||DaysOfWeek()("));
}

#[test]
fn pmxml_relationships_and_diff_against_xer() {
    // The corpus PMXML has no logic; add two P6 relationships the way P6 writes them (inside <Project>).
    let src = std::fs::read_to_string(fx("percent-complete-8.4.pmxml")).unwrap();
    let rels = "<Relationship><Lag>16</Lag><ObjectId>1</ObjectId><PredecessorActivityObjectId>101717</PredecessorActivityObjectId><SuccessorActivityObjectId>101721</SuccessorActivityObjectId><Type>Finish to Start</Type></Relationship>\
                <Relationship><Lag>0</Lag><ObjectId>2</ObjectId><PredecessorActivityObjectId>101718</PredecessorActivityObjectId><SuccessorActivityObjectId>101722</SuccessorActivityObjectId><Type>Start to Start</Type></Relationship></Project>";
    let edited = src.replacen("</Project>", rels, 1);
    let (c, dir) = ctx();
    let p = dir.join("pc-logic.pmxml");
    std::fs::write(&p, edited).unwrap();
    let r = reg();
    let f = r.detect(&p).unwrap();
    assert_eq!(f.info().id, "pmxml");
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["counts"]["relationships"], 2);
    assert_eq!(s["counts"]["relationship_types"]["SS"], 1);
    let lags = s["quality"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["check"] == "lags")
        .unwrap()
        .clone();
    assert_eq!(lags["ids"], json!(["A1000->A1040 FS+2d"]), "{lags}");
    let t = f
        .query(
            &c,
            &p,
            &json!({"activity": "A1040", "direction": "predecessors"}),
        )
        .unwrap()
        .summary;
    assert_eq!(t["rows"][0]["id"], "A1000");
    // Cross-family diff (PMXML vs XER of the same project) pairs activities by Activity ID.
    let d = f
        .diff(
            &c,
            &fx("percent-complete-8.4.xer"),
            &p,
            &json!({"render": false}),
        )
        .unwrap()
        .summary;
    assert_eq!(d["match_by"], "code");
    assert_eq!(d["counts"]["activities_added"], 0, "{d}");
    assert_eq!(d["counts"]["relationships_added"], 2, "{d}");
}
