//! Every format round-trips from a synthetic 64×48 gradient we author here (no third-party fixtures): encoded
//! with `image`'s encoders where it has one, by hand from the format's spec otherwise, then sniffed by content
//! and decoded back.

use std::io::{Cursor, Write as _};

use image::{
    DynamicImage, GenericImageView, ImageBuffer, ImageFormat, Rgb, RgbImage, Rgba, RgbaImage,
};
use imagecodecs::{Kind, decode, detect, frames};

const W: u32 = 64;
const H: u32 = 48;

fn gradient() -> RgbImage {
    RgbImage::from_fn(W, H, |x, y| Rgb([(x * 4) as u8, (y * 5) as u8, 128]))
}

fn encode(img: &DynamicImage, f: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, f).unwrap();
    out.into_inner()
}

/// Sniff, decode, and check size and one pixel (within `tol` per channel).
fn round_trip(bytes: &[u8], ext: Option<&str>, kind: Kind, tol: u8) -> imagecodecs::Decoded {
    assert_eq!(detect(bytes, ext), Some(kind), "{kind:?}");
    let d = decode(bytes, kind).unwrap_or_else(|e| panic!("{kind:?}: {e}"));
    assert_eq!(d.image.dimensions(), (W, H), "{kind:?}");
    let p = d.image.to_rgb8().get_pixel(10, 20).0;
    let want = gradient().get_pixel(10, 20).0;
    for c in 0..3 {
        assert!(p[c].abs_diff(want[c]) <= tol, "{kind:?}: {p:?} vs {want:?}");
    }
    d
}

#[test]
fn image_crate_formats_round_trip() {
    let img = DynamicImage::ImageRgb8(gradient());
    round_trip(&encode(&img, ImageFormat::Bmp), None, Kind::Bmp, 0);
    round_trip(&encode(&img, ImageFormat::Tga), Some("tga"), Kind::Tga, 0);
    round_trip(&encode(&img, ImageFormat::Qoi), None, Kind::Qoi, 0);
    round_trip(&encode(&img, ImageFormat::Pnm), None, Kind::Pnm, 0);
    round_trip(&encode(&img, ImageFormat::Tiff), None, Kind::Tiff, 0);
    let rgba = DynamicImage::ImageRgba16(img.to_rgba16());
    round_trip(
        &encode(&rgba, ImageFormat::Farbfeld),
        None,
        Kind::Farbfeld,
        0,
    );
    // A TGA has no signature: without its extension (or footer) it is not claimed.
    assert_eq!(detect(&encode(&img, ImageFormat::Tga), None), None);
}

#[test]
fn sixteen_bit_tiff_is_reduced_and_reported() {
    let img: ImageBuffer<Rgb<u16>, Vec<u16>> = ImageBuffer::from_fn(W, H, |x, y| {
        Rgb([(x * 4) as u16 * 257, (y * 5) as u16 * 257, 128 * 257])
    });
    let d = round_trip(
        &encode(&DynamicImage::ImageRgb16(img), ImageFormat::Tiff),
        None,
        Kind::Tiff,
        1,
    );
    assert_eq!(d.info.bits_per_channel, 16);
    assert!(
        d.info.summary().contains("16-bit reduced to 8"),
        "{}",
        d.info.summary()
    );
    assert!(matches!(d.image, DynamicImage::ImageRgb8(_)));
}

#[test]
fn multi_page_tiff_counts_pages_and_renders_each() {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut enc = tiff::encoder::TiffEncoder::new(&mut buf).unwrap();
        for shade in [40u8, 200] {
            let data = vec![shade; (W * H * 3) as usize];
            enc.write_image::<tiff::encoder::colortype::RGB8>(W, H, &data)
                .unwrap();
        }
    }
    let bytes = buf.into_inner();
    let d = decode(&bytes, Kind::Tiff).unwrap();
    assert_eq!(d.info.frames, 2);
    assert!(d.info.summary().contains("2 pages (first shown)"));
    let pages = frames(&bytes, Kind::Tiff, 16).unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[1].1.to_rgb8().get_pixel(0, 0).0, [200, 200, 200]);
}

#[test]
fn hdr_exr_and_pfm_are_tone_mapped() {
    let f = image::Rgb32FImage::from_fn(W, H, |x, _| Rgb([x as f32 / 8.0, 0.5, 0.05]));
    let hdr = encode(&DynamicImage::ImageRgb32F(f.clone()), ImageFormat::Hdr);
    let d = decode(&hdr, detect(&hdr, None).unwrap()).unwrap();
    assert_eq!(d.info.kind, Kind::Hdr);
    assert!(d.info.tone_mapped && d.info.float);
    // Brighter input stays brighter after the curve, and nothing is clipped flat.
    let px = d.image.to_rgb8();
    assert!(px.get_pixel(60, 0)[0] > px.get_pixel(10, 0)[0]);
    assert!(px.get_pixel(60, 0)[0] < 255);

    let exr = encode(&DynamicImage::ImageRgb32F(f.clone()), ImageFormat::OpenExr);
    assert_eq!(detect(&exr, None), Some(Kind::Exr));
    let d = decode(&exr, Kind::Exr).unwrap();
    assert!(d.info.tone_mapped);
    assert_eq!(d.info.layers.len(), 1, "{:?}", d.info.layers);
    assert!(
        d.info.layers[0].contains("64\u{d7}48"),
        "{:?}",
        d.info.layers
    );

    // PFM: little-endian (negative scale), rows bottom-up.
    let mut pfm = format!("PF\n{W} {H}\n-1.0\n").into_bytes();
    for y in (0..H).rev() {
        for x in 0..W {
            for c in f.get_pixel(x, y).0 {
                pfm.extend(c.to_le_bytes());
            }
        }
    }
    assert_eq!(detect(&pfm, None), Some(Kind::Pfm));
    let d = decode(&pfm, Kind::Pfm).unwrap();
    assert_eq!(d.image.dimensions(), (W, H));
    let px = d.image.to_rgb8();
    assert!(px.get_pixel(60, 47)[0] > px.get_pixel(10, 47)[0]);
}

fn ico_bytes(sizes: &[u32]) -> Vec<u8> {
    let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
    for &s in sizes {
        let rgba = RgbaImage::from_fn(s, s, |x, _| Rgba([(x * 4) as u8, 0, 0, 255]));
        let icon = ico::IconImage::from_rgba_data(s, s, rgba.into_raw());
        dir.add_entry(ico::IconDirEntry::encode(&icon).unwrap());
    }
    let mut out = Vec::new();
    dir.write(&mut out).unwrap();
    out
}

#[test]
fn ico_cur_and_ani_list_their_images() {
    let ico = ico_bytes(&[16, 32, 48]);
    assert_eq!(detect(&ico, None), Some(Kind::Ico));
    let d = decode(&ico, Kind::Ico).unwrap();
    assert_eq!(d.image.dimensions(), (48, 48), "largest shown");
    assert_eq!(d.info.subimages.len(), 3);
    assert!(d.info.summary().contains("3 sizes (largest shown)"));
    assert_eq!(frames(&ico, Kind::Ico, 16).unwrap().len(), 3);

    // CUR: type 2, the planes/bpp fields hold the hotspot.
    let mut cur = ico_bytes(&[32]);
    cur[2] = 2;
    cur[10..14].copy_from_slice(&[3, 0, 5, 0]);
    assert_eq!(detect(&cur, None), Some(Kind::Cur));
    let d = decode(&cur, Kind::Cur).unwrap();
    assert_eq!(d.image.dimensions(), (32, 32));
    assert!(
        d.info.subimages[0].label.contains("hotspot 3,5"),
        "{:?}",
        d.info.subimages
    );

    // ANI: RIFF ACON with an anih header and two icon frames.
    let f1 = ico_bytes(&[32]);
    let f2 = ico_bytes(&[32]);
    let mut fram = b"fram".to_vec();
    for f in [&f1, &f2] {
        fram.extend(b"icon");
        fram.extend((f.len() as u32).to_le_bytes());
        fram.extend(f.iter());
        if f.len() % 2 == 1 {
            fram.push(0);
        }
    }
    let mut anih = vec![0u8; 36];
    anih[0..4].copy_from_slice(&36u32.to_le_bytes());
    anih[4..8].copy_from_slice(&2u32.to_le_bytes());
    anih[8..12].copy_from_slice(&2u32.to_le_bytes());
    anih[28..32].copy_from_slice(&6u32.to_le_bytes());
    anih[32..36].copy_from_slice(&1u32.to_le_bytes());
    let mut body = b"ACON".to_vec();
    body.extend(b"anih");
    body.extend(36u32.to_le_bytes());
    body.extend(&anih);
    body.extend(b"LIST");
    body.extend((fram.len() as u32).to_le_bytes());
    body.extend(&fram);
    let mut ani = b"RIFF".to_vec();
    ani.extend((body.len() as u32).to_le_bytes());
    ani.extend(body);
    assert_eq!(detect(&ani, None), Some(Kind::Ani));
    let d = decode(&ani, Kind::Ani).unwrap();
    assert_eq!(d.info.frames, 2);
    assert!(
        d.info
            .notes
            .iter()
            .any(|n| n == "default frame time 100 ms"),
        "{:?}",
        d.info.notes
    );
    assert_eq!(frames(&ani, Kind::Ani, 16).unwrap().len(), 2);
}

#[test]
fn icns_shows_the_largest_icon() {
    let mut fam = icns::IconFamily::new();
    for s in [16u32, 32] {
        let data: Vec<u8> = (0..s * s).flat_map(|_| [200, 10, 10, 255]).collect();
        let img = icns::Image::from_data(icns::PixelFormat::RGBA, s, s, data).unwrap();
        fam.add_icon(&img).unwrap();
    }
    let mut out = Vec::new();
    fam.write(&mut out).unwrap();
    assert_eq!(detect(&out, None), Some(Kind::Icns));
    let d = decode(&out, Kind::Icns).unwrap();
    assert_eq!(d.image.dimensions(), (32, 32));
    assert_eq!(d.info.subimages.len(), 2);
    assert_eq!(d.image.to_rgba8().get_pixel(3, 3).0, [200, 10, 10, 255]);
}

#[test]
fn sun_raster_rle_and_palette() {
    // 24-bit, byte-RLE (type 2), BGR order, rows padded to 16 bits (64*3 is even).
    let g = gradient();
    let mut raw = Vec::new();
    for p in g.pixels() {
        raw.extend([p[2], p[1], p[0]]);
    }
    let mut rle = Vec::new();
    for &b in &raw {
        if b == 0x80 {
            rle.extend([0x80, 0]);
        } else {
            rle.push(b);
        }
    }
    let mut ras = Vec::new();
    for v in [0x59a6_6a95u32, W, H, 24, rle.len() as u32, 2, 0, 0] {
        ras.extend(v.to_be_bytes());
    }
    ras.extend(&rle);
    round_trip(&ras, None, Kind::Sun, 0);

    // 8-bit with a 2-entry palette (red, green planes...) and a run `0x80 n v`.
    let mut ras = Vec::new();
    for v in [0x59a6_6a95u32, 4, 1, 8, 4, 2, 1, 6] {
        ras.extend(v.to_be_bytes());
    }
    ras.extend([255, 0, 0, 255, 0, 0]); // R plane, G plane, B plane: [255,0,0] and [0,255,0]
    ras.extend([0x80, 3, 1]); // four × index 1
    let d = decode(&ras, Kind::Sun).unwrap();
    assert_eq!(d.image.to_rgb8().get_pixel(3, 0).0, [0, 255, 0]);
}

#[test]
fn text_and_tiny_formats_from_image_extras() {
    let xbm =
        "#define t_width 8\n#define t_height 2\nstatic unsigned char t_bits[] = { 0x01, 0x80 };\n";
    assert_eq!(detect(xbm.as_bytes(), None), Some(Kind::Xbm));
    let d = decode(xbm.as_bytes(), Kind::Xbm).unwrap();
    assert_eq!(d.image.dimensions(), (8, 2));

    let xpm = "/* XPM */\nstatic char *t[] = {\n\"2 1 2 1\",\n\"a c #FF0000\",\n\"b c #0000FF\",\n\"ab\"\n};\n";
    assert_eq!(detect(xpm.as_bytes(), None), Some(Kind::Xpm));
    let d = decode(xpm.as_bytes(), Kind::Xpm).unwrap();
    assert_eq!(d.image.to_rgb8().get_pixel(1, 0).0, [0, 0, 255]);

    // WBMP: type 0, fixed header 0, width 8, height 1, one row of bits.
    let wbmp = [0u8, 0, 8, 1, 0b1010_0000];
    assert_eq!(
        detect(&wbmp, None),
        None,
        "no signature without the extension"
    );
    assert_eq!(detect(&wbmp, Some("wbmp")), Some(Kind::Wbmp));
    assert_eq!(
        decode(&wbmp, Kind::Wbmp).unwrap().image.dimensions(),
        (8, 1)
    );

    // SGI: verbatim, 1 byte per channel, 3 channels, rows bottom-up per channel plane.
    let g = gradient();
    let mut sgi = vec![0u8; 512];
    sgi[0..2].copy_from_slice(&474u16.to_be_bytes());
    sgi[2] = 0;
    sgi[3] = 1;
    sgi[4..6].copy_from_slice(&3u16.to_be_bytes());
    sgi[6..8].copy_from_slice(&(W as u16).to_be_bytes());
    sgi[8..10].copy_from_slice(&(H as u16).to_be_bytes());
    sgi[10..12].copy_from_slice(&3u16.to_be_bytes());
    sgi[16..20].copy_from_slice(&255u32.to_be_bytes());
    for c in 0..3 {
        for y in (0..H).rev() {
            for x in 0..W {
                sgi.push(g.get_pixel(x, y)[c]);
            }
        }
    }
    round_trip(&sgi, Some("rgb"), Kind::Sgi, 0);

    // PCX: version 5, RLE, 8 bits, 3 planes; every byte written as a 1-run so values >= 0xC0 stay literal.
    let mut pcx = vec![0u8; 128];
    pcx[..4].copy_from_slice(&[0x0a, 5, 1, 8]);
    pcx[8..10].copy_from_slice(&((W - 1) as u16).to_le_bytes());
    pcx[10..12].copy_from_slice(&((H - 1) as u16).to_le_bytes());
    pcx[65] = 3;
    pcx[66..68].copy_from_slice(&(W as u16).to_le_bytes());
    pcx[68..70].copy_from_slice(&1u16.to_le_bytes());
    for y in 0..H {
        for c in 0..3 {
            for x in 0..W {
                pcx.extend([0xc1, g.get_pixel(x, y)[c]]);
            }
        }
    }
    round_trip(&pcx, None, Kind::Pcx, 0);
}

#[test]
fn dds_uncompressed_and_bc1() {
    fn header(w: u32, h: u32, fourcc: Option<&[u8; 4]>) -> Vec<u8> {
        let mut d = b"DDS ".to_vec();
        let mut hdr = [0u32; 31];
        hdr[0] = 124;
        hdr[1] = 0x1 | 0x2 | 0x4 | 0x1000;
        hdr[2] = h;
        hdr[3] = w;
        hdr[18] = 32; // pixel format size
        match fourcc {
            Some(cc) => {
                hdr[19] = 0x4;
                hdr[20] = u32::from_le_bytes(*cc);
            }
            None => {
                hdr[19] = 0x40 | 0x1;
                hdr[21] = 32;
                hdr[22] = 0x00ff_0000;
                hdr[23] = 0x0000_ff00;
                hdr[24] = 0x0000_00ff;
                hdr[25] = 0xff00_0000;
            }
        }
        hdr[26] = 0x1000;
        for v in hdr {
            d.extend(v.to_le_bytes());
        }
        d
    }
    let mut dds = header(W, H, None);
    for p in gradient().pixels() {
        dds.extend([p[2], p[1], p[0], 255]);
    }
    round_trip(&dds, None, Kind::Dds, 0);

    // BC1: one solid-red 4×4 block (both endpoints 0xF800, all indices 0).
    let mut bc1 = header(4, 4, Some(b"DXT1"));
    bc1.extend([0x00, 0xf8, 0x00, 0xf8, 0, 0, 0, 0]);
    let d = decode(&bc1, detect(&bc1, None).unwrap()).unwrap();
    assert_eq!(d.image.to_rgb8().get_pixel(2, 2).0, [255, 0, 0]);
}

#[test]
fn apng_reports_frames_and_renders_them() {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, 8, 8);
        enc.set_color(png::ColorType::Rgba);
        enc.set_animated(3, 0).unwrap();
        let mut w = enc.write_header().unwrap();
        for shade in [10u8, 120, 240] {
            let data: Vec<u8> = (0..64).flat_map(|_| [shade, 0, 0, 255]).collect();
            w.write_image_data(&data).unwrap();
        }
        w.finish().unwrap();
    }
    assert_eq!(detect(&out, None), Some(Kind::Png));
    assert_eq!(imagecodecs::apng_frames(&out), Some(3));
    let d = decode(&out, Kind::Png).unwrap();
    assert_eq!(d.info.frames, 3);
    assert_eq!(
        d.image.to_rgba8().get_pixel(0, 0).0,
        [10, 0, 0, 255],
        "first frame"
    );
    let all = frames(&out, Kind::Png, 16).unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[2].1.to_rgba8().get_pixel(0, 0).0, [240, 0, 0, 255]);
    let sheet = imagecodecs::contact_sheet(&all, 256);
    assert!(sheet.width() > 8 * 2);
}

#[test]
fn svgz_is_detected_and_bounded() {
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"4\"/>";
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(svg).unwrap();
    let z = gz.finish().unwrap();
    assert_eq!(detect(&z, None), Some(Kind::Svgz), "content says svg");
    assert_eq!(imagecodecs::gunzip_svg(&z).unwrap(), svg);

    // A plain gzip of text is not an svgz unless named so, and then the SVG check refuses it.
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(b"hello").unwrap();
    let z = gz.finish().unwrap();
    assert_eq!(detect(&z, None), None);
    assert!(imagecodecs::gunzip_svg(&z).is_err());
}

#[test]
fn hostile_headers_are_refused_before_allocating() {
    // A BMP header claiming 20 000 × 20 000 at 32 bpp: 1.6 GB, over the decode cap.
    let mut bmp = b"BM".to_vec();
    bmp.extend(1000u32.to_le_bytes());
    bmp.extend([0; 4]);
    bmp.extend(54u32.to_le_bytes());
    bmp.extend(40u32.to_le_bytes());
    bmp.extend(20_000i32.to_le_bytes());
    bmp.extend(20_000i32.to_le_bytes());
    bmp.extend(1u16.to_le_bytes());
    bmp.extend(32u16.to_le_bytes());
    bmp.extend([0; 24]);
    assert_eq!(detect(&bmp, None), Some(Kind::Bmp));
    assert!(decode(&bmp, Kind::Bmp).is_err());

    // Sun raster over the side limit.
    let mut ras = Vec::new();
    for v in [0x59a6_6a95u32, 30_000, 2, 8, 0, 1, 0, 0] {
        ras.extend(v.to_be_bytes());
    }
    assert!(decode(&ras, Kind::Sun).unwrap_err().contains("bad size"));

    // Text that merely starts with "BM" or "P1" is not an image.
    assert_eq!(detect(b"BMW cars are fast, everyone says.", None), None);
    assert_eq!(detect(b"P1X is a codename", None), None);
}
