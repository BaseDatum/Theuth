//! Real exports without a redistribution licence, read from `$PCF_SAMPLES` (default /tmp/pcf-samples).
//! Each test skips when the directory or file is absent.

use std::path::PathBuf;
use std::time::Duration;

use formats::{Ctx, Format};
use serde_json::json;

fn sample(name: &str) -> Option<PathBuf> {
    let dir = std::env::var("PCF_SAMPLES").unwrap_or_else(|_| "/tmp/pcf-samples".into());
    let p = PathBuf::from(dir).join(name);
    if p.exists() {
        Some(p)
    } else {
        eprintln!("skipping: {} not present", p.display());
        None
    }
}

fn ctx(tag: &str) -> Ctx {
    let dir =
        std::env::temp_dir().join(format!("formats-pcf-samples-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Ctx::new(dir, Duration::from_secs(120)).unwrap()
}

#[test]
fn all_samples_round_trip_and_inspect() {
    let names = [
        "plant3d_sampleiso.pcf",
        "carbonstress.pcf",
        "ect_0001.pcf",
        "finseifert.pcf",
        "opps_teste2.pcf",
        "eht_ls0051.pcf",
        "pcf2iso_flanged_valve.pcf",
    ];
    let c = ctx("all");
    for n in names {
        let Some(p) = sample(n) else { continue };
        let bytes = std::fs::read(&p).unwrap();
        assert_eq!(
            formats_pcf::Document::parse_bytes(&bytes).to_bytes(),
            bytes,
            "{n} round-trip"
        );
        let s = formats_pcf::PcfFormat
            .inspect(&c, &p, &json!({}))
            .unwrap()
            .summary;
        assert!(s["components"].as_u64().unwrap() > 0, "{n}: {s}");
        let r = formats_pcf::PcfFormat
            .convert(&c, &p, "png", &json!({}))
            .unwrap();
        assert!(std::fs::metadata(&r.outputs[0].path).unwrap().len() > 1000);
        let r = formats_pcf::PcfFormat
            .render(&c, &p, &json!({"views": ["iso"], "schematic": false}))
            .unwrap();
        let view = r
            .outputs
            .iter()
            .find(|o| o.role.as_deref() == Some("iso"))
            .expect("3D iso view");
        assert!(std::fs::metadata(&view.path).unwrap().len() > 1000, "{n}");
    }
}

#[test]
fn plant3d_sample_bom_and_units() {
    let Some(p) = sample("plant3d_sampleiso.pcf") else {
        return;
    };
    let c = ctx("p3d");
    let s = formats_pcf::PcfFormat
        .inspect(&c, &p, &json!({}))
        .unwrap()
        .summary;
    assert_eq!(s["units"]["bore"], "INCH");
    assert_eq!(s["pipelines"][0]["reference"], "SAMPLE");
    assert_eq!(s["pipelines"][0]["attributes"]["PIPING-SPEC"], "CS300");
    let bom = formats_pcf::PcfFormat
        .query(&c, &p, &json!({"select": "bom"}))
        .unwrap()
        .summary;
    let rows = bom["rows"].as_array().unwrap();
    let elbow = rows.iter().find(|r| r["item_code"] == "CS300-280").unwrap();
    assert_eq!(elbow["size"], "4\"");
    assert!(
        elbow["description"]
            .as_str()
            .unwrap()
            .starts_with("ELL 90 LR")
    );
    // Inch co-ordinates: pipe quantity in feet.
    assert!(rows[0]["qty"].as_str().unwrap().ends_with(" ft"));
}

#[test]
fn stress_sample_render_and_self_diff() {
    let Some(p) = sample("carbonstress.pcf") else {
        return;
    };
    let c = ctx("stress");
    let r = formats_pcf::PcfFormat
        .render(&c, &p, &json!({"views": ["iso"]}))
        .unwrap();
    assert!(r.outputs.iter().any(|o| o.role.as_deref() == Some("model")));
    let d = formats_pcf::PcfFormat
        .diff(&c, &p, &p, &json!({"images": false}))
        .unwrap();
    assert_eq!(d.summary["identical"], true, "{}", d.summary);
}
