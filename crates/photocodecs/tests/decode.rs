//! HEIC fixtures (encoded by macOS `sips` from gradients we drew) and synthetic DNGs (written by `common`).

mod common;

use std::time::{Duration, Instant};

use photocodecs::{Backend, Kind, Mode, RawKind, Request};

const GRADIENT: &[u8] = include_bytes!("fixtures/gradient-64x48.heic");
const GRID: &[u8] = include_bytes!("fixtures/grid-1100x700.heic");
const ROTATED: &[u8] = include_bytes!("fixtures/rotated-48x64.heic");

fn req(backend: Backend, mode: Mode) -> Request {
    Request {
        backend,
        mode,
        ..Request::default()
    }
}

fn px(img: &image::RgbaImage, x: u32, y: u32) -> [u8; 4] {
    img.get_pixel(x, y).0
}

/// Mean absolute difference per channel between two same-size images.
#[cfg(all(feature = "heic-rust", target_vendor = "apple"))]
fn mad(a: &image::RgbaImage, b: &image::RgbaImage) -> f64 {
    assert_eq!(a.dimensions(), b.dimensions());
    let sum: u64 = a
        .as_raw()
        .iter()
        .zip(b.as_raw())
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    sum as f64 / a.as_raw().len() as f64
}

#[test]
fn heic_fixtures_sniff_as_heif() {
    for f in [GRADIENT, GRID, ROTATED] {
        assert_eq!(photocodecs::sniff(f), Some(Kind::Heif));
    }
}

#[test]
fn heic_inspect_reports_container_facts() {
    let v = photocodecs::inspect(GRID, Kind::Heif);
    assert_eq!(v["kind"], "HEIC");
    assert_eq!(v["width"], 1100);
    assert_eq!(v["height"], 700);
    assert_eq!(v["bit_depth"], 10, "sips writes 10-bit HEIC");
    assert_eq!(v["has_alpha"], false);
}

#[cfg(feature = "heic-rust")]
#[test]
fn heifer_decodes_gradient_left_red_right_blue() {
    let pic = photocodecs::decode(GRADIENT, Kind::Heif, &req(Backend::Rust, Mode::Auto)).unwrap();
    assert_eq!(pic.decoder, "heifer");
    assert_eq!(pic.image.dimensions(), (64, 48));
    // magick's gradient runs top (#ff4000) to bottom (#0040ff).
    let top = px(&pic.image, 32, 1);
    let bottom = px(&pic.image, 32, 46);
    assert!(top[0] > 200 && top[2] < 60, "top {top:?}");
    assert!(bottom[2] > 200 && bottom[0] < 60, "bottom {bottom:?}");
}

#[cfg(feature = "heic-rust")]
#[test]
fn heifer_decodes_grid_and_scales() {
    let mut r = req(Backend::Rust, Mode::Auto);
    r.max_edge = Some(550);
    let pic = photocodecs::decode(GRID, Kind::Heif, &r).unwrap();
    assert_eq!(pic.image.dimensions(), (550, 350));
    assert_eq!(pic.source, (1100, 700));
}

#[cfg(all(feature = "heic-rust", target_vendor = "apple"))]
#[test]
fn imageio_and_heifer_agree_on_the_grid() {
    let os = photocodecs::decode(GRID, Kind::Heif, &req(Backend::Os, Mode::Auto)).unwrap();
    assert_eq!(os.decoder, "imageio");
    let rust = photocodecs::decode(GRID, Kind::Heif, &req(Backend::Rust, Mode::Auto)).unwrap();
    let d = mad(&os.image, &rust.image);
    assert!(d < 3.0, "mean abs diff {d}");
}

#[cfg(target_vendor = "apple")]
#[test]
fn auto_uses_imageio_first_on_apple() {
    let pic = photocodecs::decode(ROTATED, Kind::Heif, &Request::default()).unwrap();
    assert_eq!(pic.decoder, "imageio");
    assert_eq!(pic.image.dimensions(), (48, 64));
}

#[test]
fn pixel_limit_and_deadline_are_enforced() {
    let mut r = Request {
        max_pixels: 1000,
        ..Request::default()
    };
    assert!(matches!(
        photocodecs::decode(GRID, Kind::Heif, &r),
        Err(photocodecs::Error::TooLarge(_))
    ));
    r.max_pixels = photocodecs::DEFAULT_MAX_PIXELS;
    r.deadline = Some(Instant::now() - Duration::from_millis(1));
    assert!(matches!(
        photocodecs::decode(GRID, Kind::Heif, &r),
        Err(photocodecs::Error::Timeout)
    ));
}

#[test]
fn garbage_after_a_heif_brand_is_an_error_not_a_panic() {
    let mut b = GRADIENT[..64].to_vec();
    b.extend_from_slice(&[0xAB; 200]);
    assert!(photocodecs::decode(&b, Kind::Heif, &Request::default()).is_err());
}

#[test]
fn synthetic_dng_sniffs_and_inspects() {
    let f = common::dng(64, 48, Some((320, 240)), 1);
    assert_eq!(photocodecs::sniff(&f), Some(Kind::Raw(RawKind::Dng)));
    let v = photocodecs::inspect(&f, Kind::Raw(RawKind::Dng));
    assert_eq!(v["kind"], "DNG");
    if cfg!(feature = "raw-rust") {
        assert_eq!(v["make"], "Theuth");
        assert_eq!(v["model"], "Synthetic DNG");
        assert_eq!(v["dng_version"], "1.4.0.0");
        assert_eq!(v["bits_per_sample"], 16);
        let previews = v["previews"].as_array().unwrap();
        assert!(
            previews
                .iter()
                .any(|p| p["width"] == 320 && p["encoding"] == "jpeg"),
            "{previews:?}"
        );
        assert!(
            v["cfa"]
                .as_str()
                .unwrap_or("")
                .to_ascii_uppercase()
                .contains("RGGB"),
            "cfa {}",
            v["cfa"]
        );
    }
}

#[cfg(feature = "raw-rust")]
#[test]
fn dng_preview_mode_returns_the_embedded_jpeg() {
    let f = common::dng(64, 48, Some((320, 240)), 1);
    let pic = photocodecs::decode(
        &f,
        Kind::Raw(RawKind::Dng),
        &req(Backend::Auto, Mode::Preview),
    )
    .unwrap();
    assert_eq!(pic.decoder, "flashraw-preview");
    assert_eq!(pic.image.dimensions(), (320, 240));
    let (left, right) = (px(&pic.image, 5, 120), px(&pic.image, 314, 120));
    assert!(
        right[0] > left[0] + 80,
        "red rises left→right: {left:?} {right:?}"
    );
    // The preview is honoured as given; with orientation 6 it comes back upright (portrait).
    let f6 = common::dng(64, 48, Some((320, 240)), 6);
    let pic = photocodecs::decode(
        &f6,
        Kind::Raw(RawKind::Dng),
        &req(Backend::Auto, Mode::Preview),
    )
    .unwrap();
    assert_eq!(pic.image.dimensions(), (240, 320));
}

#[cfg(feature = "raw-rust")]
#[test]
fn small_preview_is_skipped_for_a_develop_in_auto() {
    // A 64 px thumbnail does not cover a 1568 edge: auto develops the mosaic instead (pure Rust here).
    let f = common::dng(96, 64, Some((64, 48)), 1);
    let pic = photocodecs::decode(
        &f,
        Kind::Raw(RawKind::Dng),
        &Request {
            max_edge: Some(1568),
            backend: Backend::Rust,
            ..Request::default()
        },
    )
    .unwrap();
    assert_eq!(pic.decoder, "flashraw");
    let (w, h) = pic.image.dimensions();
    assert!((88..=96).contains(&w) && (56..=64).contains(&h), "{w}x{h}");
}

#[cfg(feature = "raw-rust")]
#[test]
fn flashraw_develops_the_mosaic_with_the_scene_gradients() {
    let f = common::dng(96, 64, None, 1);
    let pic = photocodecs::decode(
        &f,
        Kind::Raw(RawKind::Dng),
        &req(Backend::Rust, Mode::Develop),
    )
    .unwrap();
    assert_eq!(pic.decoder, "flashraw");
    let (w, h) = pic.image.dimensions();
    let (l, r) = (px(&pic.image, 4, h / 2), px(&pic.image, w - 5, h / 2));
    let (t, b) = (px(&pic.image, w / 2, 4), px(&pic.image, w / 2, h - 5));
    assert!(r[0] > l[0] + 40, "red rises left→right: {l:?} {r:?}");
    assert!(b[2] > t[2] + 40, "blue rises top→bottom: {t:?} {b:?}");
    // Orientation 6 develops upright (portrait).
    let f6 = common::dng(96, 64, None, 6);
    let pic6 = photocodecs::decode(
        &f6,
        Kind::Raw(RawKind::Dng),
        &req(Backend::Rust, Mode::Develop),
    )
    .unwrap();
    assert_eq!(pic6.image.dimensions(), (h, w));
}

#[test]
fn exif_fields_of_a_dng_include_make() {
    let f = common::dng(64, 48, None, 1);
    let fields = photocodecs::exif_fields(&f, Kind::Raw(RawKind::Dng));
    if cfg!(feature = "raw-rust") {
        assert!(
            fields
                .iter()
                .any(|x| x.tag == "Make" && x.value.contains("Theuth")),
            "{fields:?}"
        );
    }
}

/// Real camera files, when `PHOTOCODECS_SAMPLES` names a directory of them (raw.pixls.us CC0 samples, see
/// tests/fixtures/SOURCES.md): every file sniffs, inspects with a make, and decodes through every backend.
#[test]
fn sample_corpus_when_present() {
    let Some(dir) = std::env::var_os("PHOTOCODECS_SAMPLES") else {
        return;
    };
    let mut failures = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        let bytes = std::fs::read(&p).unwrap();
        let Some(kind) = photocodecs::sniff(&bytes) else {
            failures.push(format!("{}: not sniffed", p.display()));
            continue;
        };
        let v = photocodecs::inspect(&bytes, kind);
        let mut line = format!(
            "{} [{}] {} {}",
            p.display(),
            kind.label(),
            v["make"],
            v["model"]
        );
        for (b, m) in [
            (Backend::Auto, Mode::Auto),
            (Backend::Rust, Mode::Preview),
            (Backend::Rust, Mode::Develop),
            (Backend::Os, Mode::Develop),
        ] {
            let t = Instant::now();
            let r = Request {
                backend: b,
                mode: m,
                max_edge: Some(1568),
                ..Request::default()
            };
            match photocodecs::decode(&bytes, kind, &r) {
                Ok(pic) => line.push_str(&format!(
                    " | {b:?}/{m:?} {} {}x{} {:?}",
                    pic.decoder,
                    pic.image.width(),
                    pic.image.height(),
                    t.elapsed()
                )),
                Err(e) => {
                    line.push_str(&format!(" | {b:?}/{m:?} ERR {e}"));
                    if b == Backend::Auto {
                        failures.push(format!("{}: {e}", p.display()));
                    }
                }
            }
        }
        eprintln!("{line}");
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
