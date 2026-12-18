//! The `heif` and `raw` formats through the registry, on a HEIC we encoded (see photocodecs' SOURCES.md) and a
//! DNG written here.

use std::path::Path;
use std::time::Duration;

use formats::{Ctx, Op, Registry};
use serde_json::json;

const GRID: &[u8] = include_bytes!("fixtures/grid-1100x700.heic");

fn registry() -> Registry {
    let mut r = Registry::new();
    formats_photo::register(&mut r);
    r
}

fn ctx(dir: &Path) -> Ctx {
    Ctx::new(dir.join("out"), Duration::from_secs(60)).unwrap()
}

/// A minimal DNG: IFD0 = the raw 32×24 RGGB mosaic (uncompressed 16-bit), DNGVersion 1.4, Make "Theuth".
fn tiny_dng() -> Vec<u8> {
    let (w, h) = (32u32, 24u32);
    let mut b = b"II*\0\0\0\0\0".to_vec();
    let raw_at = b.len() as u32;
    for y in 0..h {
        for x in 0..w {
            let v: u16 = 200 + ((x * 100 + y * 50) as u16);
            b.extend_from_slice(&v.to_le_bytes());
        }
    }
    let make_at = b.len() as u32;
    b.extend_from_slice(b"Theuth\0\0");
    let model_at = b.len() as u32;
    b.extend_from_slice(b"Tiny DNG\0\0");
    let ifd = b.len() as u32;
    b[4..8].copy_from_slice(&ifd.to_le_bytes());
    let e = |tag: u16, typ: u16, count: u32, val: u32| {
        let mut v = tag.to_le_bytes().to_vec();
        v.extend_from_slice(&typ.to_le_bytes());
        v.extend_from_slice(&count.to_le_bytes());
        v.extend_from_slice(&val.to_le_bytes());
        v
    };
    let entries = [
        e(0x00FE, 4, 1, 0),
        e(0x0100, 4, 1, w),
        e(0x0101, 4, 1, h),
        e(0x0102, 3, 1, 16),
        e(0x0103, 3, 1, 1),
        e(0x0106, 3, 1, 32803),
        e(0x010F, 2, 7, make_at),
        e(0x0110, 2, 9, model_at),
        e(0x0111, 4, 1, raw_at),
        e(0x0112, 3, 1, 1),
        e(0x0115, 3, 1, 1),
        e(0x0116, 4, 1, h),
        e(0x0117, 4, 1, w * h * 2),
        e(0x011C, 3, 1, 1),
        e(0x828D, 3, 2, 2 | (2 << 16)),
        e(0x828E, 1, 4, u32::from_le_bytes([0, 1, 1, 2])),
        e(0xC612, 1, 4, u32::from_le_bytes([1, 4, 0, 0])),
        e(0xC61D, 3, 1, 4095),
    ];
    b.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for x in entries {
        b.extend_from_slice(&x);
    }
    b.extend_from_slice(&0u32.to_le_bytes());
    b
}

#[test]
fn detect_by_content_even_with_a_wrong_extension() {
    let d = tempfile::tempdir().unwrap();
    let heic = d.path().join("photo.bin");
    std::fs::write(&heic, GRID).unwrap();
    assert_eq!(registry().detect(&heic).unwrap().info().id, "heif");
    let dng = d.path().join("shot.tif");
    std::fs::write(&dng, tiny_dng()).unwrap();
    assert_eq!(registry().detect(&dng).unwrap().info().id, "raw");
}

#[test]
fn heif_inspect_render_convert() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("grid.heic");
    std::fs::write(&p, GRID).unwrap();
    let reg = registry();
    let f = reg.get("heif").unwrap();
    assert!(f.info().ops.contains(&Op::Render));
    let c = ctx(d.path());
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(
        (s["width"].as_u64(), s["height"].as_u64()),
        (Some(1100), Some(700))
    );

    let r = f.render(&c, &p, &json!({"max_edge": 220})).unwrap();
    let img = image::open(&r.outputs[0].path).unwrap();
    assert_eq!((img.width(), img.height()), (220, 140));
    assert_eq!(r.outputs[0].mime, "image/png");

    let r = f.convert(&c, &p, "jpg", &json!({"quality": 70})).unwrap();
    let img = image::open(&r.outputs[0].path).unwrap();
    assert_eq!((img.width(), img.height()), (1100, 700));
    assert!(f.convert(&c, &p, "webp", &json!({})).is_err());
    assert!(f.render(&c, &p, &json!({"mode": "sideways"})).is_err());
}

#[test]
fn raw_inspect_and_exif_query() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("tiny.dng");
    std::fs::write(&p, tiny_dng()).unwrap();
    let reg = registry();
    let f = reg.get("raw").unwrap();
    let c = ctx(d.path());
    let s = f.inspect(&c, &p, &json!({})).unwrap().summary;
    assert_eq!(s["kind"], "DNG");
    assert_eq!(s["make"], "Theuth");
    let q = f
        .query(&c, &p, &json!({"what": "exif", "tag": "model"}))
        .unwrap()
        .summary;
    assert!(
        q["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["value"].as_str().unwrap().contains("Tiny DNG")),
        "{q}"
    );
    assert!(f.query(&c, &p, &json!({"what": "nothing"})).is_err());
}

#[test]
fn raw_develop_to_png() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("tiny.dng");
    std::fs::write(&p, tiny_dng()).unwrap();
    let reg = registry();
    let f = reg.get("raw").unwrap();
    let c = ctx(d.path());
    let r = f
        .convert(&c, &p, "png", &json!({"backend": "rust"}))
        .unwrap();
    assert_eq!(r.summary["decoder"], "flashraw");
    let img = image::open(&r.outputs[0].path).unwrap();
    assert!(
        img.width() >= 24 && img.height() >= 16,
        "{}x{}",
        img.width(),
        img.height()
    );
}

#[test]
fn the_wrong_family_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("grid.heic");
    std::fs::write(&p, GRID).unwrap();
    let reg = registry();
    let c = ctx(d.path());
    assert!(reg.get("raw").unwrap().inspect(&c, &p, &json!({})).is_err());
}
