//! The `image` format end to end on files we author here: detection against the registry (a GeoTIFF stays with
//! `geotiff`), inspect facts, a contact sheet for an icon set, conversion of an HDR to PNG and JPEG.

use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use formats::{Ctx, Format, Registry};
use imagecodecs::image::{
    DynamicImage, ImageBuffer, ImageFormat, Rgb, Rgb32FImage, Rgba, RgbaImage,
};
use serde_json::json;

fn ctx(dir: &Path) -> Ctx {
    Ctx::new(dir.join("out"), Duration::from_secs(30)).unwrap()
}

fn encode(img: &DynamicImage, f: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, f).unwrap();
    out.into_inner()
}

fn registry() -> Registry {
    let mut reg = Registry::new();
    formats_image::register(&mut reg);
    reg
}

#[test]
fn inspect_reports_layout_depth_and_source() {
    let dir = tempfile::tempdir().unwrap();
    let img: ImageBuffer<Rgb<u16>, Vec<u16>> =
        ImageBuffer::from_fn(64, 48, |x, y| Rgb([x as u16 * 900, y as u16 * 900, 1]));
    let p = dir.path().join("scan.tiff");
    std::fs::write(
        &p,
        encode(&DynamicImage::ImageRgb16(img), ImageFormat::Tiff),
    )
    .unwrap();
    let reg = registry();
    let f = reg.detect(&p).unwrap();
    assert_eq!(f.info().id, "image");
    let r = f.inspect(&ctx(dir.path()), &p, &json!({})).unwrap();
    let s = &r.summary;
    assert_eq!(s["format"], "tiff");
    assert_eq!(
        (s["width"].as_u64(), s["height"].as_u64()),
        (Some(64), Some(48))
    );
    assert_eq!(s["bits_per_channel"], 16);
    assert_eq!(s["channels"], 3);
    assert_eq!(s["frames"], 1);
    assert_eq!(s["alpha"], false);
}

#[test]
fn geotiff_head_scores_below_plain_tiff() {
    let f = formats_image::RasterImage;
    let plain = b"II*\0\x08\0\0\0\x01\0\0\x01\x03\0";
    let geo = b"II*\0\x08\0\0\0\x01\0\xaf\x87\x03\0";
    assert!(f.sniff(Path::new("a.tif"), plain) > f.sniff(Path::new("a.tif"), geo));
    assert_eq!(f.sniff(Path::new("a.txt"), b"hello"), 0);
    // A TGA is claimed by extension plus a sane header only.
    let tga = encode(
        &DynamicImage::ImageRgb8(imagecodecs::image::RgbImage::new(4, 4)),
        ImageFormat::Tga,
    );
    assert_eq!(f.sniff(Path::new("a.tga"), &tga), 90);
    assert_eq!(f.sniff(Path::new("a.bin"), &tga), 0);
}

#[test]
fn render_draws_an_icon_set_as_a_contact_sheet() {
    let dir = tempfile::tempdir().unwrap();
    let mut icons = ico::IconDir::new(ico::ResourceType::Icon);
    for s in [16u32, 32, 64] {
        let rgba = RgbaImage::from_pixel(s, s, Rgba([0, 90, 200, 255]));
        icons.add_entry(
            ico::IconDirEntry::encode(&ico::IconImage::from_rgba_data(s, s, rgba.into_raw()))
                .unwrap(),
        );
    }
    let p = dir.path().join("app.ico");
    let mut bytes = Vec::new();
    icons.write(&mut bytes).unwrap();
    std::fs::write(&p, bytes).unwrap();
    let r = formats_image::RasterImage
        .render(&ctx(dir.path()), &p, &json!({"cell": 64}))
        .unwrap();
    assert_eq!(r.summary["contact_sheet"], true);
    assert_eq!(r.summary["tiles"].as_array().unwrap().len(), 3);
    assert_eq!(r.outputs.len(), 1);
    assert_eq!(r.outputs[0].role.as_deref(), Some("contact-sheet"));
    let sheet = imagecodecs::image::open(&r.outputs[0].path).unwrap();
    // 2 columns × 2 rows of 64 px cells with 8 px gaps.
    assert_eq!((sheet.width(), sheet.height()), (2 * 72 + 8, 2 * 72 + 8));
}

#[test]
fn convert_hdr_to_png_and_jpeg() {
    let dir = tempfile::tempdir().unwrap();
    let f = Rgb32FImage::from_fn(40, 30, |x, _| Rgb([x as f32 / 4.0, 1.0, 0.25]));
    let p = dir.path().join("sky.hdr");
    std::fs::write(&p, encode(&DynamicImage::ImageRgb32F(f), ImageFormat::Hdr)).unwrap();
    let c = ctx(dir.path());
    let r = formats_image::RasterImage
        .convert(&c, &p, "png", &json!({}))
        .unwrap();
    assert_eq!(
        imagecodecs::image::image_dimensions(&r.outputs[0].path).unwrap(),
        (40, 30)
    );
    let r = formats_image::RasterImage
        .convert(&c, &p, "jpeg", &json!({"max_edge": 20}))
        .unwrap();
    assert_eq!(r.outputs[0].mime, "image/jpeg");
    assert_eq!(
        imagecodecs::image::image_dimensions(&r.outputs[0].path).unwrap(),
        (20, 15)
    );
    assert!(
        formats_image::RasterImage
            .convert(&c, &p, "gif", &json!({}))
            .is_err()
    );
    let e = formats_image::RasterImage
        .convert(&c, &p, "png", &json!({"frame": 3}))
        .unwrap_err();
    assert!(e.to_string().contains("frame 3"), "{e}");
}
