use formats::{Ctx, Format, Registry};
use formats_drawio::vsd::Vsd;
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
fn detects_legacy_binary() {
    let mut r = Registry::new();
    formats_drawio::register(&mut r);
    for f in [
        "Test_Visio-Some_Random_Text.vsd",
        "Visio6TextFieldsWithUnits.vsd",
        "Visio11FormatLine.vsd",
    ] {
        assert_eq!(r.detect(&fixture(f)).unwrap().info().id, "vsd", "{f}");
    }
}

#[test]
fn inspect_v11_and_v6() {
    let d = tempfile::tempdir().unwrap();
    let r = Vsd
        .inspect(
            &ctx(&d),
            &fixture("Test_Visio-Some_Random_Text.vsd"),
            &json!({}),
        )
        .unwrap();
    let s = &r.summary;
    assert_eq!(s["format"], "vsd");
    assert_eq!(s["binary_version"], 11);
    assert_eq!(s["pages"][0]["name"], "Crow's Foot Notation");
    let texts: Vec<&str> = s["texts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        texts,
        vec![
            "Test View",
            "I am a test view",
            "Some random text, on a page"
        ]
    );

    let r = Vsd
        .inspect(
            &ctx(&d),
            &fixture("Visio6TextFieldsWithUnits.vsd"),
            &json!({}),
        )
        .unwrap();
    assert_eq!(r.summary["binary_version"], 6);
    assert_eq!(r.summary["texts"][0]["text"], "Text with [cm] units");
}

#[test]
fn visio5_is_rejected_cleanly() {
    let d = tempfile::tempdir().unwrap();
    let e = Vsd
        .inspect(&ctx(&d), &fixture("v5_Connection_Types.vsd"), &json!({}))
        .unwrap_err();
    assert!(e.to_string().contains("Visio 5"), "{e}");
}

#[test]
fn query_text_and_inferred_connectors() {
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let f = fixture("Visio11FormatLine.vsd");
    let q = Vsd
        .query(&c, &f, &json!({"text": "round corners"}))
        .unwrap();
    assert_eq!(q.summary["count"], 7);
    let q = Vsd.query(&c, &f, &json!({"kind": "connector"})).unwrap();
    assert!(
        q.summary["count"].as_u64().unwrap() >= 40,
        "{}",
        q.summary["count"]
    );
    // Connector 2 runs from shape 59 (text "17") to shape 60 (text "18").
    let q = Vsd.query(&c, &f, &json!({"neighbors": "59"})).unwrap();
    assert!(
        q.summary["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["neighbor_label"] == "18"),
        "{}",
        q.summary
    );
}

#[test]
fn render_and_convert() {
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    for f in [
        "Visio11FormatLine.vsd",
        "Visio11PlanWithDimensions.vsd",
        "Test_Visio-Some_Random_Text.vsd",
    ] {
        let r = Vsd.render(&c, &fixture(f), &json!({})).unwrap();
        let png = r.outputs.iter().find(|o| o.mime == "image/png").unwrap();
        assert_eq!(png_size(&png.path).0, 1600, "{f}");
        let svg = std::fs::read_to_string(
            &r.outputs
                .iter()
                .find(|o| o.mime == "image/svg+xml")
                .unwrap()
                .path,
        )
        .unwrap();
        assert!(svg.contains("<path"), "{f}: geometry drawn");
    }
    let f = fixture("Test_Visio-Some_Random_Text.vsd");
    let r = Vsd.render(&c, &f, &json!({})).unwrap();
    assert!(
        std::fs::read_to_string(&r.outputs[0].path)
            .unwrap()
            .contains(">I am a test view<")
    );

    // vsd -> vsdx: the engine re-opens it and finds the same text.
    let r = Vsd.convert(&c, &f, "vsdx", &json!({})).unwrap();
    let vsdx = &r.outputs[0].path;
    let i = formats_drawio::vsdx::Vsdx
        .inspect(&c, vsdx, &json!({}))
        .unwrap();
    let texts: Vec<&str> = i.summary["texts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["text"].as_str().unwrap())
        .collect();
    for t in [
        "Test View",
        "I am a test view",
        "Some random text, on a page",
    ] {
        assert!(texts.contains(&t), "{texts:?}");
    }
    assert_eq!(i.summary["pages"][0]["name"], "Crow's Foot Notation");

    let r = Vsd
        .convert(&c, &fixture("Visio11FormatLine.vsd"), "drawio", &json!({}))
        .unwrap();
    let (_, dg) = formats_drawio::drawio::load(&r.outputs[0].path).unwrap();
    assert!(dg.pages[0].edges().count() >= 40);
    assert!(dg.pages[0].cells.iter().any(|v| v.label == "Weight 3 pt"));
    for to in ["svg", "png", "json", "csv"] {
        let r = Vsd.convert(&c, &f, to, &json!({})).unwrap();
        assert!(!r.outputs.is_empty(), "{to}");
    }
    let v: Value = serde_json::from_slice(
        &std::fs::read(&Vsd.convert(&c, &f, "json", &json!({})).unwrap().outputs[0].path).unwrap(),
    )
    .unwrap();
    assert_eq!(v["pages"][0]["shapes"].as_array().unwrap().len(), 4);
    assert!(Vsd.convert(&c, &f, "pdf", &json!({})).is_err());
    assert!(
        Vsd.edit(&c, &f, &json!({"op": "set_text", "id": 2, "text": "x"}))
            .is_err()
    );
}

#[test]
fn diff_two_legacy_drawings() {
    let d = tempfile::tempdir().unwrap();
    let c = ctx(&d);
    let a = fixture("Visio11FormatLine.vsd");
    let b = fixture("Visio11PlanWithDimensions.vsd");
    assert_eq!(
        Vsd.diff(&c, &a, &a, &json!({})).unwrap().summary["identical"],
        true
    );
    let r = Vsd.diff(&c, &a, &b, &json!({})).unwrap();
    assert_eq!(r.summary["identical"], false);
    let page = &r.summary["pages"][0];
    let n = page["added"].as_array().unwrap().len()
        + page["removed"].as_array().unwrap().len()
        + page["changed"].as_array().unwrap().len();
    assert!(n > 10);
    let roles: Vec<_> = r.outputs.iter().map(|o| o.role.clone().unwrap()).collect();
    assert_eq!(roles, vec!["before", "after"]);
    // Shared frame: both images have the same size only when the pages match; each is page-framed.
    for o in &r.outputs {
        assert_eq!(png_size(&o.path).0, 1600);
        let svg = std::fs::read_to_string(o.path.with_extension("svg")).unwrap();
        assert!(svg.contains("fill-opacity=\"0.12\""), "highlights drawn");
    }
}
