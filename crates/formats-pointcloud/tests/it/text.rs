//! XYZ and PTS text point lists: detection, layout, stats, render and LAS conversion (fixtures written here).

use formats::{Ctx, Registry};
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

fn reg() -> Registry {
    let mut r = Registry::new();
    formats_pointcloud::register(&mut r);
    r
}

fn write(dir: &tempfile::TempDir, name: &str, s: &str) -> PathBuf {
    let p = dir.path().join(name);
    std::fs::write(&p, s).unwrap();
    p
}

#[test]
fn xyz_rgb_stats_render_convert() {
    let dir = tempfile::tempdir().unwrap();
    let c = Ctx::new(dir.path().join("out"), Duration::from_secs(60)).unwrap();
    let r = reg();
    let mut s = String::from("# x y z r g b\n");
    for i in 0..100 {
        s += &format!("{} {}.5 {} 255 {} 0\n", i, i % 10, i % 7, i % 2 * 255);
    }
    let p = write(&dir, "cloud.xyz", &s);
    let f = r.detect(&p).unwrap();
    assert_eq!(f.info().id, "xyz");
    let res = f.inspect(&c, &p, &json!({})).unwrap();
    let sum = &res.summary;
    assert_eq!(sum["point_count"], 100, "{sum}");
    assert_eq!(sum["stats"]["points"], 100);
    assert_eq!(sum["stats"]["bounds"]["max"][0], 99.0);
    assert_eq!(sum["stats"]["bounds"]["max"][1], 9.5);
    assert!(sum.to_string().contains("\"red\""), "{sum}");

    let rr = f
        .render(&c, &p, &json!({"views": ["top"], "width": 300}))
        .unwrap();
    assert!(
        std::fs::read(&rr.outputs[0].path)
            .unwrap()
            .starts_with(b"\x89PNG")
    );
    assert_eq!(rr.summary["color_by"], "rgb");

    let cv = f.convert(&c, &p, "las", &json!({})).unwrap();
    let mut lr = las::Reader::from_path(&cv.outputs[0].path).unwrap();
    assert_eq!(lr.read_all().unwrap().len(), 100);

    // Comma-separated with normals (non-byte columns) is still XYZ; colour absent.
    let p = write(&dir, "n.xyz", "0,0,0,0.1,0.2,0.97\n1,1,1,0.3,0.3,0.9\n");
    let res = r.detect(&p).unwrap().inspect(&c, &p, &json!({})).unwrap();
    assert_eq!(res.summary["stats"]["points"], 2);
    assert!(!res.summary.to_string().contains("\"red\""));
}

#[test]
fn pts_scans_intensity_and_rgb() {
    let dir = tempfile::tempdir().unwrap();
    let c = Ctx::new(dir.path().join("out"), Duration::from_secs(60)).unwrap();
    let r = reg();
    let s = "3\n0 0 0 -100 10 20 30\n1 0 0 50 10 20 30\n0 1 0 0 10 20 30\n2\n5 5 5 7 1 2 3\n6 6 6 8 1 2 3\n";
    let p = write(&dir, "scan.pts", s);
    let f = r.detect(&p).unwrap();
    assert_eq!(f.info().id, "pts");
    let sum = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(sum["point_count"], 5, "{sum}");
    let text = sum.to_string();
    assert!(
        text.contains("\"scans\":2") && text.contains("\"declared_points\":5"),
        "{text}"
    );
    assert!(text.contains("intensity") && text.contains("red"), "{text}");
    assert_eq!(sum["stats"]["bounds"]["max"][2], 6.0);
}

#[test]
fn chemistry_xyz_is_not_a_point_cloud() {
    let dir = tempfile::tempdir().unwrap();
    let c = Ctx::new(dir.path().join("out"), Duration::from_secs(60)).unwrap();
    let p = write(&dir, "water.xyz", "3\nwater\nO 0 0 0\nH 1 0 0\nH 0 1 0\n");
    // Only the extension matches: the reader reports a parse error instead of inventing points.
    let r = reg();
    let f = r.detect(&p).unwrap();
    assert!(f.inspect(&c, &p, &json!({})).is_err());
}
