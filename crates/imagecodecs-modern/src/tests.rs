use super::*;

macro_rules! fx {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/",
            $name
        ))
        .as_slice()
    };
}

fn reference(alpha: bool) -> RgbaImage {
    let png = if alpha {
        fx!("grad-alpha.png")
    } else {
        fx!("grad.png")
    };
    image::load_from_memory(png).unwrap().to_rgba8()
}

/// Mean absolute per-channel difference (RGB, and alpha when `alpha`).
fn mean_diff(a: &RgbaImage, b: &RgbaImage, alpha: bool) -> f64 {
    assert_eq!(a.dimensions(), b.dimensions());
    let ch = if alpha { 4 } else { 3 };
    let mut sum = 0u64;
    for (p, q) in a.pixels().zip(b.pixels()) {
        for c in 0..ch {
            sum += u64::from(p.0[c].abs_diff(q.0[c]));
        }
    }
    sum as f64 / (a.width() * a.height() * ch as u32) as f64
}

fn check(bytes: &[u8], kind: Kind, alpha: bool, tolerance: f64) -> Decoded {
    assert_eq!(sniff(bytes), Some(kind));
    let d = decode(bytes, kind).unwrap_or_else(|e| panic!("{kind:?}: {e}"));
    let diff = mean_diff(&d.image, &reference(alpha), alpha);
    assert!(
        diff <= tolerance,
        "{kind:?}: mean diff {diff} > {tolerance}"
    );
    let v = inspect(bytes, kind).unwrap();
    assert_eq!(v["codec"], kind.name());
    d
}

#[test]
fn jpeg_xl_lossless_is_exact_and_lossy_alpha_is_close() {
    check(fx!("grad.jxl"), Kind::Jxl, false, 0.0);
    check(fx!("grad-lossy-alpha.jxl"), Kind::Jxl, true, 4.0);
    let v = inspect(fx!("grad-lossy-alpha.jxl"), Kind::Jxl).unwrap();
    assert_eq!(
        (
            v["width"].as_u64(),
            v["height"].as_u64(),
            v["alpha"].as_bool()
        ),
        (Some(64), Some(48), Some(true))
    );
}

#[test]
fn jpeg_2000_container_and_codestream_decode() {
    check(fx!("grad.jp2"), Kind::Jpeg2000, false, 0.0);
    check(fx!("grad.j2k"), Kind::Jpeg2000, false, 0.0);
    assert_eq!(
        inspect(fx!("grad.j2k"), Kind::Jpeg2000).unwrap()["container"],
        "codestream (j2k/j2c)"
    );
}

#[test]
fn avif_8_bit_with_alpha_and_10_bit_refused() {
    check(fx!("grad.avif"), Kind::Avif, false, 6.0);
    check(fx!("grad-alpha.avif"), Kind::Avif, true, 6.0);
    let ten = fx!("grad-10bit.avif");
    assert!(matches!(decode(ten, Kind::Avif), Err(Error::Unsupported(m)) if m.contains("10-bit")));
    assert_eq!(inspect(ten, Kind::Avif).unwrap()["bit_depth"], 10);
}

#[test]
fn dds_bc1_bc3_and_uncompressed() {
    check(fx!("grad-dxt1.dds"), Kind::Dds, false, 8.0);
    check(fx!("grad-dxt5.dds"), Kind::Dds, true, 8.0);
    check(fx!("grad-rgba.dds"), Kind::Dds, true, 0.0);
    let v = inspect(fx!("grad-dxt5.dds"), Kind::Dds).unwrap();
    assert_eq!(v["format"], "BC3 (DXT5)");
}

#[test]
fn basis_and_ktx2_transcode_and_list_levels() {
    check(fx!("grad.basis"), Kind::Basis, false, 12.0);
    check(fx!("grad-etc1s.ktx2"), Kind::Ktx2, true, 12.0);
    check(fx!("grad-uastc.ktx2"), Kind::Ktx2, false, 6.0);
    let v = inspect(fx!("grad-uastc.ktx2"), Kind::Ktx2).unwrap();
    assert_eq!(v["format"], "Basis UASTC");
    let levels = v["mip_levels"].as_u64().unwrap();
    assert!(levels > 1, "{v}");
    let s = surfaces(fx!("grad-uastc.ktx2"), Kind::Ktx2, 16).unwrap();
    assert_eq!(s.len() as u64, levels);
    assert_eq!((s[1].width, s[1].height), (32, 24));
}

/// A KTX 1 file holding `levels` of RGBA8 or one BC1 level.
fn ktx1(internal: u32, format: u32, ty: u32, w: u32, h: u32, levels: &[Vec<u8>]) -> Vec<u8> {
    let mut b = b"\xABKTX 11\xBB\r\n\x1A\n".to_vec();
    for v in [
        0x0403_0201,
        ty,
        1,
        format,
        internal,
        format,
        w,
        h,
        0,
        0,
        1,
        levels.len() as u32,
        0,
    ] {
        b.extend_from_slice(&u32::to_le_bytes(v));
    }
    for l in levels {
        b.extend_from_slice(&(l.len() as u32).to_le_bytes());
        b.extend_from_slice(l);
    }
    b
}

#[test]
fn ktx1_rgba8_and_bc1() {
    let px = [
        255u8, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128,
    ];
    let f = ktx1(
        0x8058,
        0x1908,
        0x1401,
        2,
        2,
        &[px.to_vec(), vec![10, 20, 30, 40]],
    );
    assert_eq!(sniff(&f), Some(Kind::Ktx));
    let d = decode(&f, Kind::Ktx).unwrap();
    assert_eq!(d.image.as_raw().as_slice(), &px);
    assert_eq!(inspect(&f, Kind::Ktx).unwrap()["mip_levels"], 2);
    // One BC1 block: colour0 = pure red (0xF800), colour1 = black, every index 0.
    let bc1 = ktx1(0x83F0, 0, 0, 4, 4, &[vec![0x00, 0xF8, 0, 0, 0, 0, 0, 0]]);
    let d = decode(&bc1, Kind::Ktx).unwrap();
    assert!(
        d.image.pixels().all(|p| p.0 == [255, 0, 0, 255]),
        "{:?}",
        d.image.get_pixel(0, 0)
    );
}

#[test]
fn psd_layers_and_composite() {
    let b = fx!("grad-layers.psd");
    assert_eq!(sniff(b), Some(Kind::Psd));
    let d = decode(b, Kind::Psd).unwrap();
    assert_eq!(d.image.dimensions(), (64, 48));
    assert_eq!(
        d.image.get_pixel(35, 25).0,
        [0, 192, 0, 255],
        "the green square is in the composite"
    );
    let ls = layers(b).unwrap();
    let names: Vec<&str> = ls.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["Background", "Green Square"]);
    assert_eq!(ls[1].bounds, [20, 30, 36, 50]);
    let sq = layer_image(b, ls[1].index).unwrap().unwrap();
    assert_eq!(sq.dimensions(), (20, 16));
    let v = inspect(b, Kind::Psd).unwrap();
    assert_eq!(v["layer_count"], 2);
    assert_eq!(v["layers"][1]["bbox"]["left"], 30);
}

#[test]
fn psb_has_the_same_layers_and_composite() {
    let b = fx!("grad-layers.psb");
    assert_eq!(sniff(b), Some(Kind::Psb));
    let d = decode(b, Kind::Psb).unwrap();
    assert_eq!(d.image.get_pixel(35, 25).0, [0, 192, 0, 255]);
    assert_eq!(layers(b).unwrap().len(), 2);
}

#[test]
fn psd_16_bit_and_cmyk_composites_are_close() {
    let d = decode(fx!("grad-16.psd"), Kind::Psd).unwrap();
    assert!(mean_diff(&d.image, &reference(false), false) <= 1.0);
    let d = decode(fx!("grad-cmyk.psd"), Kind::Psd).unwrap();
    assert!(mean_diff(&d.image, &reference(false), false) <= 12.0);
    assert!(d.notes.iter().any(|n| n.contains("CMYK")));
}

#[test]
fn photoshop_files_with_rle_layers_and_unicode_names() {
    let ls = layers(fx!("rle-3-layer-8x8.psd")).unwrap();
    assert_eq!(ls.len(), 3);
    for l in &ls {
        layer_image(fx!("rle-3-layer-8x8.psd"), l.index).unwrap();
    }
    decode(fx!("rle-3-layer-8x8.psd"), Kind::Psd).unwrap();
    let ls = layers(fx!("luni.psd")).unwrap();
    assert!(
        ls.iter().any(|l| !l.name.is_ascii()),
        "{:?}",
        ls.iter().map(|l| &l.name).collect::<Vec<_>>()
    );
}

#[test]
fn oversized_declared_sizes_are_refused_before_allocating() {
    let mut psd = fx!("grad-layers.psd").to_vec();
    psd[14..18].copy_from_slice(&300_000u32.to_be_bytes());
    psd[18..22].copy_from_slice(&300_000u32.to_be_bytes());
    assert!(matches!(decode(&psd, Kind::Psd), Err(Error::TooLarge(_))));
    let huge = ktx1(0x8058, 0x1908, 0x1401, 30_000, 30_000, &[vec![0; 16]]);
    assert!(matches!(decode(&huge, Kind::Ktx), Err(Error::TooLarge(_))));
}

#[test]
fn truncated_and_corrupted_files_are_errors_not_panics() {
    let all: [(&[u8], Kind); 12] = [
        (fx!("grad.jxl"), Kind::Jxl),
        (fx!("grad-lossy-alpha.jxl"), Kind::Jxl),
        (fx!("grad.jp2"), Kind::Jpeg2000),
        (fx!("grad.j2k"), Kind::Jpeg2000),
        (fx!("grad.avif"), Kind::Avif),
        (fx!("grad-dxt5.dds"), Kind::Dds),
        (fx!("grad.basis"), Kind::Basis),
        (fx!("grad-uastc.ktx2"), Kind::Ktx2),
        (fx!("grad-layers.psd"), Kind::Psd),
        (fx!("grad-layers.psb"), Kind::Psb),
        (fx!("grad-cmyk.psd"), Kind::Psd),
        (fx!("rle-3-layer-8x8.psd"), Kind::Psd),
    ];
    for (bytes, kind) in all {
        for cut in [bytes.len() / 4, bytes.len() / 2, bytes.len() - 7] {
            let _ = decode(&bytes[..cut], kind);
            let _ = inspect(&bytes[..cut], kind);
        }
        // Flip bytes through the body.
        let mut bad = bytes.to_vec();
        for i in (40..bad.len()).step_by(17) {
            bad[i] ^= 0x5A;
        }
        let _ = decode(&bad, kind);
        let _ = inspect(&bad, kind);
    }
}

#[test]
fn sniff_ignores_lookalikes() {
    assert_eq!(sniff(b"8BPS but text"), None);
    assert_eq!(sniff(b"DDS is a word"), None);
    assert_eq!(sniff(b"\0\0\0\x18ftypheic\0\0\0\0mif1heic"), None);
    assert_eq!(sniff(b"sB this is text"), None);
    assert_eq!(sniff(fx!("grad.png")), None);
}

#[test]
fn png_output_round_trips() {
    let (png, d) = to_png(fx!("grad.jxl"), Kind::Jxl).unwrap();
    let back = image::load_from_memory(&png).unwrap().to_rgba8();
    assert_eq!(back, d.image);
}
