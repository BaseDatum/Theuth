use std::path::PathBuf;
use std::time::Duration;

use super::*;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../imagecodecs-modern/tests/fixtures")
        .join(name)
}

fn reg() -> Registry {
    let mut r = Registry::new();
    register(&mut r);
    r
}

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::new(dir.path(), Duration::from_secs(60)).unwrap()
}

/// Copy a fixture under a misleading name, so detection must come from the bytes.
fn renamed(dir: &tempfile::TempDir, name: &str, as_name: &str) -> PathBuf {
    let p = dir.path().join(as_name);
    std::fs::copy(fixture(name), &p).unwrap();
    p
}

#[test]
fn detection_is_by_content() {
    let r = reg();
    let dir = tempfile::tempdir().unwrap();
    for (name, id) in [
        ("grad.jxl", "jxl"),
        ("grad.j2k", "jpeg2000"),
        ("grad.avif", "avif"),
        ("grad-layers.psb", "psd"),
        ("grad-dxt1.dds", "gpu_texture"),
        ("grad.basis", "gpu_texture"),
        ("grad-uastc.ktx2", "gpu_texture"),
    ] {
        let p = renamed(&dir, name, &format!("{name}.bin"));
        assert_eq!(r.detect(&p).unwrap().info().id, id, "{name}");
    }
    assert!(r.detect(&fixture("grad.png")).is_err());
}

#[test]
fn inspect_psd_lists_layers() {
    let r = reg();
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let p = fixture("grad-layers.psd");
    let res = r.detect(&p).unwrap().inspect(&c, &p, &json!({})).unwrap();
    assert_eq!(res.summary["layers"][1]["name"], "Green Square");
    assert_eq!(res.summary["color_mode"], "rgb");
}

#[test]
fn inspect_texture_lists_levels_and_supercompression() {
    let r = reg();
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let p = fixture("grad-uastc.ktx2");
    let res = r.detect(&p).unwrap().inspect(&c, &p, &json!({})).unwrap();
    assert_eq!(res.summary["supercompression"], "Zstandard");
    assert_eq!(res.summary["levels"][0]["width"], 64);
}

#[test]
fn render_writes_pngs_for_composite_layers_and_mips() {
    let r = reg();
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let p = fixture("grad-layers.psd");
    let res = r
        .detect(&p)
        .unwrap()
        .render(&c, &p, &json!({"layers": true}))
        .unwrap();
    assert_eq!(res.outputs.len(), 2);
    for o in &res.outputs {
        assert!(image::open(&o.path).unwrap().width() > 0);
    }
    assert_eq!(res.summary["layer_tiles"].as_array().unwrap().len(), 2);
    let p = fixture("grad-uastc.ktx2");
    let res = r
        .detect(&p)
        .unwrap()
        .render(&c, &p, &json!({"mips": true}))
        .unwrap();
    assert!(res.summary["tiles"].as_array().unwrap().len() > 1);
}

#[test]
fn convert_to_png_and_jpeg() {
    let r = reg();
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    for name in [
        "grad.jxl",
        "grad.jp2",
        "grad-alpha.avif",
        "grad-dxt5.dds",
        "grad.basis",
        "grad-16.psd",
    ] {
        let p = fixture(name);
        let f = r.detect(&p).unwrap();
        for to in ["png", "jpg"] {
            let res = f.convert(&c, &p, to, &json!({})).unwrap();
            let img = image::open(&res.outputs[0].path).unwrap();
            assert_eq!((img.width(), img.height()), (64, 48), "{name} → {to}");
        }
    }
    // One PSD layer, one texture level.
    let p = fixture("grad-layers.psd");
    let res = r
        .detect(&p)
        .unwrap()
        .convert(&c, &p, "png", &json!({"layer": 1}))
        .unwrap();
    assert_eq!(res.summary["width"], 20);
    let p = fixture("grad-uastc.ktx2");
    let res = r
        .detect(&p)
        .unwrap()
        .convert(&c, &p, "png", &json!({"level": 2}))
        .unwrap();
    assert_eq!(res.summary["width"], 16);
}

#[test]
fn bad_args_and_wrong_files_are_errors() {
    let r = reg();
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let f = r.get("psd").unwrap();
    let p = fixture("grad-layers.psd");
    assert!(matches!(
        f.convert(&c, &p, "png", &json!({"layer": -1})),
        Err(FmtError::Args(_))
    ));
    assert!(matches!(
        f.convert(&c, &p, "tiff", &json!({})),
        Err(FmtError::Unsupported(_))
    ));
    assert!(matches!(
        f.inspect(&c, &fixture("grad.jxl"), &json!({})),
        Err(FmtError::Parse(_))
    ));
}
