use formats::{Ctx, Format};
use formats_drawio::vsdx::Vsdx;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::new(dir.path(), Duration::from_secs(120)).unwrap()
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
fn inspect_masters_text_and_shape_data() {
    let d = tempfile::tempdir().unwrap();
    let r = Vsdx
        .inspect(&ctx(&d), &fixture("test_text_extraction.vsdx"), &json!({}))
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["page_count"], 1);
    assert!(s["data_fields"]["IP Address"].as_u64().is_some(), "{s}");
    assert!(
        s["masters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "Router")
    );
    assert_eq!(s["pages"][0]["size_in"], json!([8.5, 11.0]));

    let r = Vsdx
        .inspect(&ctx(&d), &fixture("test.vsdx"), &json!({}))
        .unwrap();
    let texts: Vec<&str> = r.summary["texts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["text"].as_str().unwrap())
        .collect();
    assert!(
        texts.contains(&"This is a test.") && texts.contains(&"Nothing fancy."),
        "{texts:?}"
    );
    assert_eq!(r.summary["pages"][0]["kinds"]["group"], 3);

    let r = Vsdx
        .inspect(&ctx(&d), &fixture("SimpleMacro.vsdm"), &json!({}))
        .unwrap();
    assert_eq!(
        r.summary["texts"][0]["text"],
        "This is a macro vector graphics drawing"
    );
}

#[test]
fn inspect_lists_connections() {
    let d = tempfile::tempdir().unwrap();
    let r = Vsdx
        .inspect(&ctx(&d), &fixture("60489.vsdx"), &json!({}))
        .unwrap();
    let conns = r.summary["pages"][0]["connections"].as_array().unwrap();
    assert!(
        conns
            .iter()
            .any(|c| c["from_label"] == "Content Authors" && c["to_label"] == "Edit webpage"),
        "{conns:?}"
    );
    // Counts every master instance, nested ones included.
    assert_eq!(r.summary["pages"][0]["by_master"]["Ellipse"], 15);
}

#[test]
fn query_filters_and_connectivity() {
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fixture("60489.vsdx");
    let q = Vsdx.query(&c, &f, &json!({"master": "ellipse"})).unwrap();
    assert_eq!(q.summary["count"], 15);
    assert!(
        q.summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["master"] == "Ellipse")
    );
    let q = Vsdx
        .query(&c, &f, &json!({"text": "webpage", "kind": "shape"}))
        .unwrap();
    assert!(q.summary["count"].as_u64().unwrap() >= 3);
    let q = Vsdx
        .query(&c, &f, &json!({"data": {"Department": "*"}, "csv": true}))
        .unwrap();
    assert!(q.summary["count"].as_u64().unwrap() >= 1);
    let csv = std::fs::read_to_string(&q.outputs[0].path).unwrap();
    assert!(csv.starts_with("page,id,kind,name,master,text"));
    let q = Vsdx
        .query(&c, &f, &json!({"neighbors": "Content Authors"}))
        .unwrap();
    let ns: Vec<&str> = q.summary["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["neighbor_label"].as_str().unwrap())
        .collect();
    assert!(ns.contains(&"Edit webpage"), "{ns:?}");
    let q = Vsdx
        .query(
            &c,
            &f,
            &json!({"path": {"from": "Content Authors", "to": "Edit webpage"}}),
        )
        .unwrap();
    assert_eq!(q.summary["connected"], true);
    assert_eq!(q.summary["hops"], 1);
    let q = Vsdx
        .query(
            &ctx(&d),
            &fixture("test_text_extraction.vsdx"),
            &json!({"data": {"Manufacturer": "*"}}),
        )
        .unwrap();
    assert_eq!(q.summary["count"], 1);
}

#[test]
fn render_pages() {
    let d = tempfile::tempdir().unwrap();
    for f in [
        "test.vsdx",
        "60489.vsdx",
        "github260.vsdx",
        "test_text_extraction.vsdx",
        "SimpleMacro.vsdm",
    ] {
        let r = Vsdx.render(&ctx(&d), &fixture(f), &json!({})).unwrap();
        let png = r.outputs.iter().find(|o| o.mime == "image/png").unwrap();
        assert_eq!(png.role.as_deref(), Some("page-1"));
        let (w, h) = png_size(&png.path);
        assert!((1500..=1700).contains(&w) && h > 100, "{f}: {w}x{h}");
        let svg = r
            .outputs
            .iter()
            .find(|o| o.mime == "image/svg+xml")
            .unwrap();
        assert!(std::fs::read_to_string(&svg.path).unwrap().contains("<svg"));
    }
}

#[test]
fn convert_targets_including_drawio() {
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fixture("60489.vsdx");
    let r = Vsdx.convert(&c, &f, "drawio", &json!({})).unwrap();
    let (_, dg) = formats_drawio::drawio::load(&r.outputs[0].path).unwrap();
    let p = &dg.pages[0];
    assert!(p.vertices().any(|v| v.label == "Edit webpage"));
    let auth = p.vertices().find(|v| v.label == "Content Authors").unwrap();
    let edit = p.vertices().find(|v| v.label == "Edit webpage").unwrap();
    assert!(
        p.edges()
            .any(|e| e.source.as_deref() == Some(auth.id.as_str())
                && e.target.as_deref() == Some(edit.id.as_str()))
    );
    assert!(
        p.vertices().any(|v| v.data.contains_key("Department")),
        "shape data carried as UserObject attributes"
    );
    // The converted diagram renders with the draw.io renderer.
    formats_drawio::drawio::Drawio
        .render(&c, &r.outputs[0].path, &json!({}))
        .unwrap();

    let r = Vsdx.convert(&c, &f, "json", &json!({})).unwrap();
    let v: Value = serde_json::from_slice(&std::fs::read(&r.outputs[0].path).unwrap()).unwrap();
    assert!(!v["pages"][0]["connections"].as_array().unwrap().is_empty());
    let r = Vsdx.convert(&c, &f, "csv", &json!({})).unwrap();
    assert!(
        std::fs::read_to_string(&r.outputs[0].path)
            .unwrap()
            .contains("Edit webpage")
    );
    let r = Vsdx.convert(&c, &f, "svg", &json!({})).unwrap();
    assert_eq!(r.outputs[0].mime, "image/svg+xml");
    let r = Vsdx.convert(&c, &f, "pdf", &json!({})).unwrap();
    assert!(
        std::fs::read(&r.outputs[0].path)
            .unwrap()
            .starts_with(b"%PDF")
    );
}

#[test]
fn edit_copy_then_diff() {
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let src = fixture("test_text_extraction.vsdx");
    let before = std::fs::read(&src).unwrap();
    let q = Vsdx
        .query(&c, &src, &json!({"data": {"Manufacturer": "*"}}))
        .unwrap();
    let router = q.summary["rows"][0]["id"].as_u64().unwrap();
    let text_shape = Vsdx
        .query(&c, &src, &json!({"text": "", "kind": "shape"}))
        .unwrap()
        .summary["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| !r["text"].as_str().unwrap().is_empty())
        .unwrap()["id"]
        .as_u64()
        .unwrap();
    let out = d.path().join("edited.vsdx");
    let r = Vsdx
        .edit(
            &c,
            &src,
            &json!({"out": out, "ops": [
                {"op": "set_text", "id": text_shape, "text": "Renamed by theuth"},
                {"op": "set_data", "id": router, "name": "Manufacturer", "value": "Acme"},
                {"op": "set_data", "id": router, "name": "Rack", "value": "R12"}
            ]}),
        )
        .unwrap();
    assert_eq!(
        std::fs::read(&src).unwrap(),
        before,
        "input must not change"
    );
    assert_eq!(r.outputs[0].path, std::path::absolute(&out).unwrap());
    let q = Vsdx.query(&c, &out, &json!({"id": text_shape})).unwrap();
    assert_eq!(q.summary["rows"][0]["text"], "Renamed by theuth");
    let q = Vsdx.query(&c, &out, &json!({"id": router})).unwrap();
    assert_eq!(q.summary["rows"][0]["data"]["Manufacturer"], "Acme");
    assert_eq!(q.summary["rows"][0]["data"]["Rack"], "R12");

    let r = Vsdx.diff(&c, &src, &out, &json!({})).unwrap();
    assert_eq!(r.summary["identical"], false);
    let changed = r.summary["pages"][0]["changed"].as_array().unwrap();
    assert!(
        changed.iter().any(|c| c["id"] == text_shape
            && c["changes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["field"] == "text")),
        "{changed:?}"
    );
    assert!(changed.iter().any(|c| {
        c["id"] == router
            && c["changes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["field"] == "data")
    }));
    let roles: Vec<_> = r.outputs.iter().map(|o| o.role.clone().unwrap()).collect();
    assert_eq!(roles, vec!["before", "after"]);
    // Changed shapes are outlined in amber on both images, which share the page frame.
    for o in &r.outputs {
        let svg = std::fs::read_to_string(o.path.with_extension("svg")).unwrap();
        assert!(
            svg.contains("stroke=\"#ef8f00\""),
            "amber highlight in {}",
            o.path.display()
        );
    }
    assert_eq!(png_size(&r.outputs[0].path), png_size(&r.outputs[1].path));

    // Delete, then diff shows the removal.
    let out2 = d.path().join("deleted.vsdx");
    Vsdx.edit(
        &c,
        &out,
        &json!({"out": out2, "op": "delete", "id": router}),
    )
    .unwrap();
    let r = Vsdx
        .diff(&c, &out, &out2, &json!({"images": false}))
        .unwrap();
    assert!(
        r.summary["pages"][0]["removed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["id"] == router)
    );
    assert!(r.outputs.is_empty());
    assert_eq!(
        Vsdx.diff(&c, &src, &src, &json!({})).unwrap().summary["identical"],
        true
    );
}

#[test]
fn schemas_describe_every_op() {
    for op in formats::Op::ALL {
        let s = Vsdx.args_schema(op);
        assert_eq!(s["type"], "object");
        assert!(s.to_string().contains("description"), "{op:?}");
    }
}
