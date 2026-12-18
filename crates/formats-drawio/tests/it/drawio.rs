use formats::{Ctx, Format, OpResult, Registry};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_drawio::register(&mut r);
    r
}

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::new(dir.path(), Duration::from_secs(120)).unwrap()
}

fn drawio() -> formats_drawio::drawio::Drawio {
    formats_drawio::drawio::Drawio
}

fn labels(r: &OpResult) -> Vec<String> {
    r.summary["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["label"].as_str().unwrap_or("").to_string())
        .collect()
}

fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    assert_eq!(
        &b[..8],
        b"\x89PNG\r\n\x1a\n",
        "{} is not a PNG",
        p.display()
    );
    (
        u32::from_be_bytes(b[16..20].try_into().unwrap()),
        u32::from_be_bytes(b[20..24].try_into().unwrap()),
    )
}

#[test]
fn detects_every_container() {
    let r = reg();
    for f in [
        "cross_functional_flowchart_1.xml",
        "flowchart.drawio.svg",
        "from-ochre-to-online.drawio.png",
        "sequence.xml",
    ] {
        assert_eq!(r.detect(&fixture(f)).unwrap().info().id, "drawio", "{f}");
    }
    for f in ["test.vsdx", "SimpleMacro.vsdm"] {
        assert_eq!(r.detect(&fixture(f)).unwrap().info().id, "vsdx", "{f}");
    }
}

#[test]
fn inspect_compressed_swimlanes() {
    let d = tempfile::tempdir().unwrap();
    let r = drawio()
        .inspect(
            &ctx(&d),
            &fixture("cross_functional_flowchart_1.xml"),
            &json!({}),
        )
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["compressed_pages"], 1);
    assert_eq!(s["container"], "xml");
    let page = &s["pages"][0];
    assert_eq!(page["shapes"]["swimlane"], 7, "{page}");
    assert!(page["edges"].as_u64().unwrap() >= 8);
    let ls: Vec<&str> = s["labels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["label"].as_str().unwrap())
        .collect();
    assert!(ls.contains(&"Pool") && ls.contains(&"Lane 6"), "{ls:?}");
    // Lanes are containers holding their shapes.
    assert!(
        page["containers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["label"] == "Lane 1")
    );
}

#[test]
fn inspect_svg_and_png_embedded_models() {
    let d = tempfile::tempdir().unwrap();
    let r = drawio()
        .inspect(&ctx(&d), &fixture("flowchart.drawio.svg"), &json!({}))
        .unwrap();
    assert_eq!(r.summary["container"], "svg");
    let p = &r.summary["pages"][0];
    assert_eq!(p["vertices"], 6);
    assert_eq!(p["edges"], 5);
    assert_eq!(p["shapes"]["rhombus"], 2);
    let r = drawio()
        .inspect(
            &ctx(&d),
            &fixture("from-ochre-to-online.drawio.png"),
            &json!({}),
        )
        .unwrap();
    assert_eq!(r.summary["container"], "png");
    assert_eq!(r.summary["pages"][0]["name"], "From Ochre to Online");
    assert!(r.summary["totals"]["vertices"].as_u64().unwrap() > 10);
}

#[test]
fn placeholders_and_user_objects() {
    let d = tempfile::tempdir().unwrap();
    let r = drawio()
        .inspect(&ctx(&d), &fixture("metadata.xml"), &json!({}))
        .unwrap();
    let all = r.summary["labels"].to_string();
    assert!(
        all.contains("This diagram was created by John Doe"),
        "{all}"
    );
    assert!(r.summary["data_fields"]["author"].as_u64().is_some());
    let q = drawio()
        .query(
            &ctx(&d),
            &fixture("metadata.xml"),
            &json!({"data": {"placeholder": "author"}}),
        )
        .unwrap();
    assert_eq!(q.summary["count"], 2);
    assert!(
        q.summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["label"] == "John Doe")
    );
}

#[test]
fn query_filters_and_connectivity() {
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fixture("flowchart.drawio.svg");
    let q = drawio()
        .query(&c, &f, &json!({"label": "bulb", "kind": "vertex"}))
        .unwrap();
    assert_eq!(labels(&q), vec!["Bulb\nburned out?", "Replace Bulb"]);
    let q = drawio()
        .query(&c, &f, &json!({"style": {"rhombus": "*"}}))
        .unwrap();
    assert_eq!(q.summary["count"], 2);
    let q = drawio()
        .query(
            &c,
            &f,
            &json!({"kind": "edge", "label_regex": "^(Yes|No)$"}),
        )
        .unwrap();
    assert_eq!(q.summary["count"], 4);
    let q = drawio()
        .query(&c, &f, &json!({"neighbors": "Lamp plugged in?"}))
        .unwrap();
    let mut n: Vec<(String, String)> = q.summary["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["neighbor_label"].as_str().unwrap().to_string(),
                r["direction"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    n.sort();
    assert_eq!(
        n,
        vec![
            ("Bulb\nburned out?".into(), "out".into()),
            ("Lamp doesn't work".into(), "in".into()),
            ("Plug in lamp".into(), "out".into())
        ]
    );
    let q = drawio()
        .query(
            &c,
            &f,
            &json!({"path": {"from": "Lamp doesn't work", "to": "Repair Lamp", "directed": true}}),
        )
        .unwrap();
    assert_eq!(q.summary["connected"], true);
    assert_eq!(q.summary["hops"], 3);
    let q = drawio()
        .query(
            &c,
            &f,
            &json!({"path": {"from": "Repair Lamp", "to": "Lamp doesn't work", "directed": true}}),
        )
        .unwrap();
    assert_eq!(q.summary["connected"], false);
    // CSV output on request.
    let q = drawio()
        .query(&c, &f, &json!({"kind": "vertex", "csv": true}))
        .unwrap();
    let csv = std::fs::read_to_string(&q.outputs[0].path).unwrap();
    assert!(csv.starts_with("page,id,kind,shape,label"));
    // Header plus the 6 vertices (multi-line labels add physical lines).
    assert!(csv.lines().filter(|l| !l.is_empty()).count() >= 7);
    assert!(csv.contains("Replace Bulb"));
}

#[test]
fn query_caps_rows() {
    let d = tempfile::tempdir().unwrap();
    let mut c = ctx(&d);
    c.max_rows = 3;
    let q = drawio()
        .query(&c, &fixture("cross_functional_flowchart_1.xml"), &json!({}))
        .unwrap();
    assert!(q.truncated);
    assert_eq!(q.summary["rows"].as_array().unwrap().len(), 3);
    assert!(q.summary["count"].as_u64().unwrap() > 3);
}

#[test]
fn render_every_fixture_page() {
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    for f in [
        "cross_functional_flowchart_1.xml",
        "data_flow_1.xml",
        "enterprise_1.xml",
        "uml_1.xml",
        "electrical_1.xml",
        "link.xml",
        "metadata.xml",
        "sequence.xml",
        "flowchart.drawio.svg",
        "from-ochre-to-online.drawio.png",
        "notion-template.drawio.svg",
    ] {
        let r = drawio().render(&c, &fixture(f), &json!({})).unwrap();
        let pngs: Vec<_> = r.outputs.iter().filter(|o| o.mime == "image/png").collect();
        assert!(!pngs.is_empty(), "{f}");
        for o in &pngs {
            assert_eq!(o.role.as_deref(), Some("page-1"));
            let (w, h) = png_size(&o.path);
            assert!(w >= 200 && h > 50, "{f}: {w}x{h}");
        }
        assert!(r.outputs.iter().any(|o| o.mime == "image/svg+xml"));
    }
    let r = drawio()
        .render(&c, &fixture("flowchart.drawio.svg"), &json!({"width": 640}))
        .unwrap();
    let svg = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(svg.contains(">Plug in lamp<"));
    assert!(svg.contains("<polygon"), "rhombus / arrowheads");
    assert_eq!(png_size(&r.outputs[1].path).0, 640);
    let r = drawio()
        .render(
            &c,
            &fixture("notion-template.drawio.svg"),
            &json!({"svg": true}),
        )
        .unwrap();
    assert!(
        std::fs::read_to_string(&r.outputs[0].path)
            .unwrap()
            .contains("(empty page)")
    );
}

#[test]
fn convert_targets() {
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fixture("cross_functional_flowchart_1.xml");
    let r = drawio().convert(&c, &f, "drawio", &json!({})).unwrap();
    let xml = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(xml.contains("<mxGraphModel") && xml.contains("compressed=\"false\""));
    let back = formats_drawio::drawio::load(&r.outputs[0].path).unwrap();
    let orig = formats_drawio::drawio::load(&f).unwrap();
    assert_eq!(back.1.pages[0].cells.len(), orig.1.pages[0].cells.len());
    assert_eq!(back.0.compressed, 0);

    let r = drawio().convert(&c, &f, "csv", &json!({})).unwrap();
    let csv = std::fs::read_to_string(&r.outputs[0].path).unwrap();
    assert!(csv.contains("Lane 3"));
    let r = drawio().convert(&c, &f, "json", &json!({})).unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(&r.outputs[0].path).unwrap()).unwrap();
    let edge = v["pages"][0]["cells"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "edge")
        .unwrap();
    assert!(edge["path"].as_array().unwrap().len() >= 2);
    let r = drawio().convert(&c, &f, "png", &json!({})).unwrap();
    assert_eq!(r.outputs[0].mime, "image/png");
    assert!(drawio().convert(&c, &f, "dxf", &json!({})).is_err());
}

#[test]
fn edit_writes_uncompressed_copy_and_keeps_the_rest() {
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let src = fixture("cross_functional_flowchart_1.xml");
    let before = std::fs::read(&src).unwrap();
    let out = d.path().join("edited.drawio");
    let r = drawio()
        .edit(
            &c,
            &src,
            &json!({"out": out, "ops": [
                {"op": "set_label", "match": "Lane 2", "value": "Approvals & <Review>"},
                {"op": "set_style", "match": "Lane 3", "key": "fillColor", "value": "#dae8fc"},
                {"op": "add_vertex", "id": "new-box", "label": "Inserted", "x": 40, "y": 40, "parent": "Lane 6"},
                {"op": "add_edge", "source": "new-box", "target": "Lane 5", "label": "goes"},
                {"op": "set_data", "match": "Pool", "key": "owner", "value": "ops"}
            ]}),
        )
        .unwrap();
    assert_eq!(
        std::fs::read(&src).unwrap(),
        before,
        "input must not change"
    );
    assert_eq!(r.outputs[0].path, out);
    let xml = std::fs::read_to_string(&out).unwrap();
    assert!(xml.contains("<mxGraphModel"), "written uncompressed");
    let (_, dg) = formats_drawio::drawio::load(&out).unwrap();
    let (_, orig) = formats_drawio::drawio::load(&src).unwrap();
    let p = &dg.pages[0];
    let find = |l: &str| {
        p.cells
            .iter()
            .find(|c| c.label == l)
            .unwrap_or_else(|| panic!("no {l}"))
    };
    assert_eq!(
        find("Approvals & <Review>").kind,
        formats_drawio::drawio::model::Kind::Vertex
    );
    assert_eq!(find("Lane 3").st("fillColor"), Some("#dae8fc"));
    let nb = p.get("new-box").unwrap();
    let lane6 = find("Lane 6");
    assert_eq!(nb.parent.as_deref(), Some(lane6.id.as_str()));
    assert_eq!(nb.abs.unwrap().x, lane6.abs.unwrap().x + 40.0);
    assert!(
        p.edges()
            .any(|e| e.source.as_deref() == Some("new-box") && e.label == "goes")
    );
    assert_eq!(
        find("Pool").data.get("owner").map(String::as_str),
        Some("ops")
    );
    // Everything else is untouched.
    let untouched = orig.pages[0]
        .cells
        .iter()
        .filter(|c| !["Lane 2", "Lane 3", "Pool"].contains(&c.label.as_str()))
        .count();
    let same = orig.pages[0]
        .cells
        .iter()
        .filter(|c| {
            p.get(&c.id)
                .is_some_and(|n| n.style_raw == c.style_raw && n.label == c.label && n.abs == c.abs)
        })
        .count();
    assert!(same >= untouched, "{same} < {untouched}");

    // Delete removes the vertex and its connected edges.
    let out2 = d.path().join("deleted.drawio");
    let r = drawio()
        .edit(
            &c,
            &out,
            &json!({"out": out2, "op": "delete", "id": "new-box"}),
        )
        .unwrap();
    let deleted = r.summary["applied"][0]["cells"][0]["deleted"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(deleted, 2);
    let (_, d2) = formats_drawio::drawio::load(&out2).unwrap();
    assert!(d2.pages[0].get("new-box").is_none());
    assert!(!d2.pages[0].edges().any(|e| e.label == "goes"));

    // Ambiguous matches are refused.
    let e = drawio().edit(&c, &src, &json!({"out": d.path().join("x.drawio"), "op": "set_label", "match": "Lane", "value": "x"})).unwrap_err();
    assert!(e.to_string().contains("pass id or all=true"), "{e}");
}

#[test]
fn edit_embedded_svg_writes_drawio() {
    let d = tempfile::tempdir().unwrap();
    let tmp = d.path().join("flow.drawio.svg");
    std::fs::copy(fixture("flowchart.drawio.svg"), &tmp).unwrap();
    let c = ctx(&d);
    assert!(drawio().edit(&c, &tmp, &json!({"in_place": true, "op": "set_label", "match": "Repair", "value": "Call electrician"})).is_err());
    let r = drawio()
        .edit(
            &c,
            &tmp,
            &json!({"op": "set_label", "match": "Repair", "value": "Call electrician"}),
        )
        .unwrap();
    let out = &r.outputs[0].path;
    assert_eq!(out.extension().unwrap(), "drawio");
    let (_, dg) = formats_drawio::drawio::load(out).unwrap();
    assert!(
        dg.pages[0]
            .cells
            .iter()
            .any(|c| c.label == "Call electrician")
    );
}

#[test]
fn diff_reports_ids_and_images() {
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let src = fixture("flowchart.drawio.svg");
    let edited = d.path().join("b.drawio");
    drawio()
        .edit(
            &c,
            &src,
            &json!({"out": edited, "ops": [
                {"op": "set_label", "match": "Plug in lamp", "value": "Plug lamp in"},
                {"op": "set_geometry", "match": "Replace Bulb", "x": 400},
                {"op": "delete", "match": "Repair Lamp"},
                {"op": "add_vertex", "id": "added-1", "label": "Call support", "x": 0, "y": 600}
            ]}),
        )
        .unwrap();
    let r = drawio().diff(&c, &src, &edited, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["identical"], false);
    let page = &s["pages"][0];
    assert_eq!(page["added"].as_array().unwrap().len(), 1);
    assert_eq!(page["added"][0]["id"], "added-1");
    // Repair Lamp plus its incoming edge.
    assert_eq!(page["removed"].as_array().unwrap().len(), 2);
    let changed = page["changed"].as_array().unwrap();
    assert!(
        changed
            .iter()
            .any(|c| c["label"] == "Plug lamp in" && c["changes"][0]["field"] == "label")
    );
    assert!(changed.iter().any(|c| {
        c["label"] == "Replace Bulb"
            && c["changes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["field"] == "bounds")
    }));
    let roles: Vec<_> = r.outputs.iter().map(|o| o.role.clone().unwrap()).collect();
    assert_eq!(roles, vec!["before", "after"]);
    for o in &r.outputs {
        png_size(&o.path);
    }
    let same = drawio().diff(&c, &src, &src, &json!({})).unwrap();
    assert_eq!(same.summary["identical"], true);
    assert!(same.outputs.is_empty());
}

#[test]
fn schemas_describe_every_op() {
    for op in formats::Op::ALL {
        let s = drawio().args_schema(op);
        assert_eq!(s["type"], "object", "{op:?}");
        assert!(s.to_string().contains("description"), "{op:?}");
    }
}
