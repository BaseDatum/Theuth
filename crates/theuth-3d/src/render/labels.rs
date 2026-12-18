//! SVG overlay for axes ticks, 3D labels, legend, colorbar, title and caption (design §7.2).
//!
//! Projects 3D anchors through [`crate::scene::camera_math::project_world_to_pixel`]
//! so text aligns with both the wgpu render and the interactive Three.js viewer,
//! then rasterises via `artifact::svg::rasterize` (system fonts, ≤ 1568 px long edge)
//! and alpha-composites onto the offscreen RGBA framebuffer.

use std::fmt::Write as _;
use std::io::Cursor;

use crate::limits::{Appearance, DEFAULT_TICKS};
use crate::scene::camera_math::{project_world_to_pixel, scene_bounds, surface_grid_xz};
use crate::scene::ramps::{
    format_hex, min_max, ramp_name, sample_ramp_u8, scalar_for_point, value_field_name,
};
use crate::scene::{Camera, Color, Layer, Palette, Ramp, Scene3d};

/// Build the SVG overlay document for `scene` using dark appearance and `scene.camera`.
pub fn build_overlay_svg(scene: &Scene3d, width: u32, height: u32) -> String {
    build_overlay_svg_styled(scene, &scene.camera, width, height, Appearance::Dark)
}

/// Build the SVG overlay document for `scene` with an explicit `camera` and `appearance`.
pub fn build_overlay_svg_styled(
    scene: &Scene3d,
    camera: &Camera,
    width: u32,
    height: u32,
    appearance: Appearance,
) -> String {
    if width == 0 || height == 0 {
        return String::new();
    }
    let is_light = matches!(appearance, Appearance::Light);
    let palette = if is_light {
        Palette::LIGHT
    } else {
        Palette::DARK
    };
    let text_hex = rgba_to_hex(palette.text);
    let muted_hex = if is_light { "#4b5563" } else { "#a8b3c4" };
    let pill_bg = if is_light {
        "rgba(247,248,250,0.88)"
    } else {
        "rgba(18,21,28,0.84)"
    };
    let pill_stroke = if is_light {
        "rgba(24,28,36,0.16)"
    } else {
        "rgba(235,240,248,0.18)"
    };

    let w = f64::from(width);
    let h = f64::from(height);
    let scale = (w.min(h) / 1024.0).clamp(0.45, 1.5);
    let font_sm = (12.0 * scale).round().max(9.0);
    let font_md = (14.0 * scale).round().max(10.0);
    let font_lg = (18.0 * scale).round().max(12.0);
    let pad = (18.0 * scale).round().max(8.0);

    let mut defs = String::new();
    let mut body = String::new();

    // 1. Axes ticks and axis labels.
    if let Some(axes) = &scene.axes {
        let bb = scene_bounds(scene);
        let min = [
            f64::from(bb.min[0]),
            f64::from(bb.min[1]),
            f64::from(bb.min[2]),
        ];
        let max = [
            f64::from(bb.max[0]),
            f64::from(bb.max[1]),
            f64::from(bb.max[2]),
        ];
        let tick_count = axes.ticks.unwrap_or(DEFAULT_TICKS).clamp(2, 20) as usize;
        let mut placed_ticks: Vec<[f64; 2]> = Vec::new();

        let axis_specs = [
            (0usize, &axes.x, "#e06c75"),
            (1usize, &axes.y, "#98c379"),
            (2usize, &axes.z, "#61afef"),
        ];

        for (axis_idx, axis_label, axis_tint) in axis_specs {
            let span = (max[axis_idx] - min[axis_idx]).abs();
            if span < 1e-7 {
                continue;
            }
            for step in 0..tick_count {
                let frac = if tick_count > 1 {
                    step as f64 / (tick_count - 1) as f64
                } else {
                    0.0
                };
                let val = min[axis_idx] + span * frac;
                let mut pt = min;
                pt[axis_idx] = val;
                if let Some(([px, py], _z)) = project_world_to_pixel(pt, camera, w, h)
                    && px >= pad
                    && px <= w - pad
                    && py >= pad
                    && py <= h - pad
                {
                    let too_close = placed_ticks.iter().any(|p| {
                        let dx = p[0] - px;
                        let dy = p[1] - py;
                        dx * dx + dy * dy < (28.0 * scale).powi(2)
                    });
                    if !too_close {
                        placed_ticks.push([px, py]);
                        let txt = format_tick(val);
                        let _ = writeln!(
                            body,
                            r#"<text x="{:.1}" y="{:.1}" fill="{muted_hex}" font-family="sans-serif" font-size="{font_sm:.1}" text-anchor="middle">{}</text>"#,
                            px,
                            py + font_sm * 1.15,
                            xml_escape(&txt),
                        );
                    }
                }
            }

            if let Some(lbl) = axis_label {
                let mut end = min;
                end[axis_idx] = max[axis_idx] + span * 0.1;
                if let Some(([px, py], _z)) = project_world_to_pixel(end, camera, w, h) {
                    let cx = px.clamp(pad + 24.0, w - pad - 24.0);
                    let cy = py.clamp(pad + font_md, h - pad - font_md);
                    let _ = writeln!(
                        body,
                        r#"<text x="{cx:.1}" y="{cy:.1}" fill="{axis_tint}" font-family="sans-serif" font-size="{font_md:.1}" font-weight="600" text-anchor="middle">{}</text>"#,
                        xml_escape(&lbl.label),
                    );
                }
            }
        }
    }

    // 2. Anchored 3D labels (`Layer::Labels`) and graph node labels.
    let mut anchored: Vec<([f64; 3], &str, Option<&str>)> = Vec::new();
    for layer in &scene.layers {
        match layer {
            Layer::Labels(l) => {
                for item in &l.items {
                    anchored.push((item.at, item.text.as_str(), None));
                }
            }
            Layer::Graph(g) => {
                for node in g.nodes.iter().take(60) {
                    if let (Some(pos), Some(lbl)) = (node.pos, node.label.as_deref())
                        && !lbl.trim().is_empty()
                    {
                        anchored.push((pos, lbl, node.color.as_deref()));
                    }
                }
            }
            _ => {}
        }
    }

    for (world, text, accent_opt) in anchored {
        if let Some(([px, py], _z)) = project_world_to_pixel(world, camera, w, h)
            && px >= -40.0
            && px <= w + 40.0
            && py >= -40.0
            && py <= h + 40.0
        {
            let char_w = font_sm * 0.60;
            let pill_w = (text.chars().count() as f64 * char_w + 14.0 * scale).max(28.0 * scale);
            let pill_h = font_sm * 1.65;
            let bx = (px - pill_w * 0.5).clamp(4.0, (w - pill_w - 4.0).max(4.0));
            let by = (py - pill_h - 6.0 * scale).clamp(4.0, (h - pill_h - 4.0).max(4.0));
            let dot_color = accent_opt.unwrap_or(&text_hex);
            let _ = writeln!(
                body,
                r#"<circle cx="{px:.1}" cy="{py:.1}" r="{:.1}" fill="{dot_color}" />"#,
                2.8 * scale
            );
            let _ = writeln!(
                body,
                r#"<rect x="{bx:.1}" y="{by:.1}" width="{pill_w:.1}" height="{pill_h:.1}" rx="{:.1}" fill="{pill_bg}" stroke="{pill_stroke}" stroke-width="1" />"#,
                4.0 * scale
            );
            let _ = writeln!(
                body,
                r#"<text x="{:.1}" y="{:.1}" fill="{text_hex}" font-family="sans-serif" font-size="{font_sm:.1}" text-anchor="middle">{}</text>"#,
                bx + pill_w * 0.5,
                by + pill_h * 0.72,
                xml_escape(text),
            );
        }
    }

    // 3. Title (top-left).
    if let Some(title) = &scene.title
        && !title.trim().is_empty()
    {
        let pill_w =
            (title.chars().count() as f64 * font_lg * 0.58 + 20.0 * scale).min(w - pad * 2.0);
        let pill_h = font_lg * 1.75;
        let _ = writeln!(
            body,
            r#"<rect x="{pad:.1}" y="{pad:.1}" width="{pill_w:.1}" height="{pill_h:.1}" rx="{:.1}" fill="{pill_bg}" stroke="{pill_stroke}" stroke-width="1" />"#,
            6.0 * scale
        );
        let _ = writeln!(
            body,
            r#"<text x="{:.1}" y="{:.1}" fill="{text_hex}" font-family="sans-serif" font-size="{font_lg:.1}" font-weight="600">{}</text>"#,
            pad + 10.0 * scale,
            pad + pill_h * 0.70,
            xml_escape(title),
        );
    }

    // 4. Legend (top-right).
    let legend_items = collect_legend_items(scene);
    if !legend_items.is_empty() {
        let row_h = font_sm * 1.65;
        let max_chars = legend_items
            .iter()
            .map(|(l, _)| l.chars().count())
            .max()
            .unwrap_or(6);
        let box_w =
            (max_chars as f64 * font_sm * 0.60 + 36.0 * scale).clamp(90.0 * scale, w * 0.42);
        let box_h = legend_items.len() as f64 * row_h + 14.0 * scale;
        let lx = (w - pad - box_w).max(pad);
        let ly = pad;
        let _ = writeln!(
            body,
            r#"<rect x="{lx:.1}" y="{ly:.1}" width="{box_w:.1}" height="{box_h:.1}" rx="{:.1}" fill="{pill_bg}" stroke="{pill_stroke}" stroke-width="1" />"#,
            6.0 * scale
        );
        for (i, (label, color)) in legend_items.iter().enumerate() {
            let ry = ly + 10.0 * scale + i as f64 * row_h;
            let sw = 9.0 * scale;
            let _ = writeln!(
                body,
                r#"<rect x="{:.1}" y="{:.1}" width="{sw:.1}" height="{sw:.1}" rx="2" fill="{}" />"#,
                lx + 10.0 * scale,
                ry + (row_h - sw) * 0.35,
                xml_escape(color),
            );
            let _ = writeln!(
                body,
                r#"<text x="{:.1}" y="{:.1}" fill="{text_hex}" font-family="sans-serif" font-size="{font_sm:.1}">{}</text>"#,
                lx + 24.0 * scale,
                ry + row_h * 0.68,
                xml_escape(label),
            );
        }
    }

    // 5. Colorbar (bottom-right) if any layer uses a continuous ramp.
    if let Some((ramp, field_label, lo, hi)) = first_ramp_info(scene) {
        let grad_id = "theuth_ramp_grad";
        let _ = writeln!(
            defs,
            r#"<linearGradient id="{grad_id}" x1="0%" y1="0%" x2="100%" y2="0%">"#
        );
        for i in 0..=8 {
            let t = f64::from(i) / 8.0;
            let hex = format_hex(sample_ramp_u8(ramp, t));
            let _ = writeln!(
                defs,
                r#"<stop offset="{:.1}%" stop-color="{hex}" />"#,
                t * 100.0
            );
        }
        let _ = writeln!(defs, "</linearGradient>");

        let bar_w = (160.0 * scale).min(w * 0.38);
        let bar_h = 11.0 * scale;
        let box_w = bar_w + 22.0 * scale;
        let box_h = bar_h + font_sm * 2.8 + 14.0 * scale;
        let bx = (w - pad - box_w).max(pad);
        let by = (h - pad - box_h).max(pad);

        let _ = writeln!(
            body,
            r#"<rect x="{bx:.1}" y="{by:.1}" width="{box_w:.1}" height="{box_h:.1}" rx="{:.1}" fill="{pill_bg}" stroke="{pill_stroke}" stroke-width="1" />"#,
            6.0 * scale
        );
        let _ = writeln!(
            body,
            r#"<text x="{:.1}" y="{:.1}" fill="{muted_hex}" font-family="sans-serif" font-size="{font_sm:.1}">{} ({})</text>"#,
            bx + 11.0 * scale,
            by + font_sm * 1.25,
            xml_escape(field_label),
            ramp_name(ramp),
        );
        let bar_y = by + font_sm * 1.65;
        let _ = writeln!(
            body,
            r#"<rect x="{:.1}" y="{bar_y:.1}" width="{bar_w:.1}" height="{bar_h:.1}" rx="2" fill="url(#{grad_id})" />"#,
            bx + 11.0 * scale,
        );
        let tick_y = bar_y + bar_h + font_sm * 1.05;
        let _ = writeln!(
            body,
            r#"<text x="{:.1}" y="{tick_y:.1}" fill="{muted_hex}" font-family="sans-serif" font-size="{font_sm:.1}" text-anchor="start">{}</text>"#,
            bx + 11.0 * scale,
            xml_escape(&format_tick(lo)),
        );
        let _ = writeln!(
            body,
            r#"<text x="{:.1}" y="{tick_y:.1}" fill="{muted_hex}" font-family="sans-serif" font-size="{font_sm:.1}" text-anchor="end">{}</text>"#,
            bx + 11.0 * scale + bar_w,
            xml_escape(&format_tick(hi)),
        );
    }

    // 6. Caption (bottom-left).
    if let Some(caption) = &scene.caption
        && !caption.trim().is_empty()
    {
        let pill_w = (caption.chars().count() as f64 * font_sm * 0.56 + 18.0 * scale).min(w * 0.56);
        let pill_h = font_sm * 1.8;
        let cy = (h - pad - pill_h).max(pad);
        let _ = writeln!(
            body,
            r#"<rect x="{pad:.1}" y="{cy:.1}" width="{pill_w:.1}" height="{pill_h:.1}" rx="{:.1}" fill="{pill_bg}" stroke="{pill_stroke}" stroke-width="1" />"#,
            5.0 * scale
        );
        let _ = writeln!(
            body,
            r#"<text x="{:.1}" y="{:.1}" fill="{muted_hex}" font-family="sans-serif" font-size="{font_sm:.1}">{}</text>"#,
            pad + 9.0 * scale,
            cy + pill_h * 0.70,
            xml_escape(caption),
        );
    }

    if body.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(body.len() + defs.len() + 256);
    let _ = writeln!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">"#
    );
    if !defs.is_empty() {
        out.push_str("<defs>\n");
        out.push_str(&defs);
        out.push_str("</defs>\n");
    }
    out.push_str(&body);
    out.push_str("</svg>");
    out
}

/// Rasterise `svg` via `artifact::svg::rasterize` and alpha-composite it onto an
/// RGBA8 framebuffer of dimensions `width × height`.
pub fn composite_overlay(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    svg: &str,
) -> Result<(), String> {
    if svg.trim().is_empty() || width == 0 || height == 0 {
        return Ok(());
    }
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if rgba.len() < expected {
        return Err(format!(
            "framebuffer too small ({} < {expected})",
            rgba.len()
        ));
    }

    let raster =
        artifact::svg::rasterize(svg.as_bytes()).map_err(|e| format!("rasterize svg: {e}"))?;
    let (ov_w, ov_h, ov_rgba) = decode_png_rgba(&raster.png)?;
    if ov_w == 0 || ov_h == 0 {
        return Ok(());
    }

    let w = width as usize;
    let h = height as usize;
    let sw = ov_w as usize;
    let sh = ov_h as usize;

    // Resample (bilinear when dimensions differ, direct when equal) and source-over composite.
    let same_size = sw == w && sh == h;
    for y in 0..h {
        for x in 0..w {
            let [sr, sg, sb, sa] = if same_size {
                let idx = (y * sw + x) * 4;
                [
                    ov_rgba[idx],
                    ov_rgba[idx + 1],
                    ov_rgba[idx + 2],
                    ov_rgba[idx + 3],
                ]
            } else {
                sample_bilinear(
                    &ov_rgba,
                    sw,
                    sh,
                    (x as f32 + 0.5) * (sw as f32 / w as f32) - 0.5,
                    (y as f32 + 0.5) * (sh as f32 / h as f32) - 0.5,
                )
            };

            if sa == 0 {
                continue;
            }
            let dst_idx = (y * w + x) * 4;
            if sa == 255 {
                rgba[dst_idx] = sr;
                rgba[dst_idx + 1] = sg;
                rgba[dst_idx + 2] = sb;
                rgba[dst_idx + 3] = 255;
            } else {
                let alpha = f32::from(sa) / 255.0;
                let inv = 1.0 - alpha;
                rgba[dst_idx] = (f32::from(sr) * alpha + f32::from(rgba[dst_idx]) * inv)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                rgba[dst_idx + 1] = (f32::from(sg) * alpha + f32::from(rgba[dst_idx + 1]) * inv)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                rgba[dst_idx + 2] = (f32::from(sb) * alpha + f32::from(rgba[dst_idx + 2]) * inv)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                rgba[dst_idx + 3] = 255;
            }
        }
    }

    Ok(())
}

fn sample_bilinear(src: &[u8], w: usize, h: usize, fx: f32, fy: f32) -> [u8; 4] {
    let cx = fx.clamp(0.0, (w - 1) as f32);
    let cy = fy.clamp(0.0, (h - 1) as f32);
    let x0 = cx.floor() as usize;
    let y0 = cy.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = cx - x0 as f32;
    let ty = cy - y0 as f32;

    let i00 = (y0 * w + x0) * 4;
    let i10 = (y0 * w + x1) * 4;
    let i01 = (y1 * w + x0) * 4;
    let i11 = (y1 * w + x1) * 4;

    let mut out = [0u8; 4];
    for c in 0..4 {
        let top = f32::from(src[i00 + c]) * (1.0 - tx) + f32::from(src[i10 + c]) * tx;
        let bot = f32::from(src[i01 + c]) * (1.0 - tx) + f32::from(src[i11 + c]) * tx;
        let v = top * (1.0 - ty) + bot * ty;
        out[c] = v.round().clamp(0.0, 255.0) as u8;
    }
    out
}

fn decode_png_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("decode overlay png header: {e}"))?;
    let mut buf = vec![
        0u8;
        reader
            .output_buffer_size()
            .ok_or_else(|| "overlay png buffer size overflow".to_owned())?
    ];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("decode overlay png frame: {e}"))?;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<2>().0 {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => {
            return Err("unexpected indexed overlay png after EXPAND".to_owned());
        }
    };
    Ok((info.width, info.height, rgba))
}

fn collect_legend_items(scene: &Scene3d) -> Vec<(String, String)> {
    if let Some(legend) = &scene.legend
        && !legend.items.is_empty()
    {
        return legend
            .items
            .iter()
            .map(|i| (i.label.clone(), i.color.clone()))
            .collect();
    }
    let mut out = Vec::new();
    for layer in &scene.layers {
        match layer {
            Layer::Points(l) => {
                if let Some(lbl) = &l.label {
                    let col = match &l.color {
                        Color::Hex(h) => h.clone(),
                        Color::ByValue { ramp, .. } => format_hex(sample_ramp_u8(*ramp, 0.7)),
                    };
                    out.push((lbl.clone(), col));
                }
            }
            Layer::Lines(l) => {
                if let Some(lbl) = &l.label {
                    let col = match &l.color {
                        Color::Hex(h) => h.clone(),
                        Color::ByValue { ramp, .. } => format_hex(sample_ramp_u8(*ramp, 0.7)),
                    };
                    out.push((lbl.clone(), col));
                }
            }
            _ => {}
        }
    }
    out
}

fn first_ramp_info(scene: &Scene3d) -> Option<(Ramp, &'static str, f64, f64)> {
    for layer in &scene.layers {
        match layer {
            Layer::Points(l) => {
                if let Color::ByValue { by, ramp } = l.color {
                    let vals: Vec<f64> =
                        l.points.iter().map(|&p| scalar_for_point(p, by)).collect();
                    let (lo, hi) = min_max(&vals);
                    return Some((ramp, value_field_name(by), lo, hi));
                }
            }
            Layer::Lines(l) => {
                if let Color::ByValue { by, ramp } = l.color {
                    let vals: Vec<f64> = l
                        .segments
                        .iter()
                        .flat_map(|s| [scalar_for_point(s[0], by), scalar_for_point(s[1], by)])
                        .collect();
                    let (lo, hi) = min_max(&vals);
                    return Some((ramp, value_field_name(by), lo, hi));
                }
            }
            Layer::Mesh(l) => {
                if let Color::ByValue { by, ramp } = l.color {
                    let vals: Vec<f64> = l
                        .vertices
                        .iter()
                        .map(|&p| scalar_for_point(p, by))
                        .collect();
                    let (lo, hi) = min_max(&vals);
                    return Some((ramp, value_field_name(by), lo, hi));
                }
            }
            Layer::Surface(l) => {
                if let Some(ramp) = l.ramp {
                    let vals: Vec<f64> = l.heights.iter().flatten().copied().collect();
                    let (lo, hi) = min_max(&vals);
                    return Some((ramp, "height", lo, hi));
                }
                if let Color::ByValue { by, ramp } = l.color {
                    let nx = l.grid.nx as usize;
                    let ny = l.grid.ny as usize;
                    let mut vals = Vec::with_capacity(nx * ny);
                    for (ix, row) in l.heights.iter().enumerate() {
                        for (iz, &h) in row.iter().enumerate() {
                            let (x, z) = surface_grid_xz(ix, iz, nx, ny);
                            vals.push(scalar_for_point([x, h, z], by));
                        }
                    }
                    let (lo, hi) = min_max(&vals);
                    return Some((ramp, value_field_name(by), lo, hi));
                }
            }
            _ => {}
        }
    }
    None
}

fn rgba_to_hex(c: [f32; 4]) -> String {
    let r = (c[0].clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (c[1].clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (c[2].clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn format_tick(v: f64) -> String {
    if v.abs() < 1e-9 {
        "0".to_owned()
    } else if v.abs() >= 1000.0 || v.abs() < 0.01 {
        format!("{v:.1e}")
    } else if (v - v.round()).abs() < 1e-6 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Axes, AxisLabel, CameraMode, LabelItem, LabelsLayer, SCENE_VERSION};

    #[test]
    fn builds_and_rasterizes_overlay_svg() {
        let scene = Scene3d {
            v: SCENE_VERSION,
            title: Some("Residuals <test> & plot".into()),
            camera: Camera {
                mode: CameraMode::Perspective,
                target: [0.0, 0.0, 0.0],
                distance: 4.0,
                yaw: 35.0,
                pitch: 18.0,
                fov: Some(42.0),
            },
            axes: Some(Axes {
                x: Some(AxisLabel {
                    label: "x (m)".into(),
                }),
                y: Some(AxisLabel {
                    label: "y (m)".into(),
                }),
                z: Some(AxisLabel {
                    label: "z (m)".into(),
                }),
                grid: Some(true),
                ticks: Some(4),
            }),
            layers: vec![Layer::Labels(LabelsLayer {
                items: vec![LabelItem {
                    text: "Peak A".into(),
                    at: [0.0, 0.5, 0.0],
                }],
            })],
            legend: None,
            caption: Some("Caption text".into()),
        };

        let svg = build_overlay_svg(&scene, 512, 512);
        assert!(svg.contains("Residuals &lt;test&gt; &amp; plot"));
        assert!(svg.contains("Peak A"));
        let mut rgba = vec![20u8; 512 * 512 * 4];
        composite_overlay(&mut rgba, 512, 512, &svg).expect("composite overlay");
        // Overlay should have painted bright pixels over the uniform background.
        assert!(
            rgba.as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[0] > 40 || px[1] > 40 || px[2] > 40)
        );
    }
}
