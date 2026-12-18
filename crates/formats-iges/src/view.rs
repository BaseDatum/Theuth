//! Outputs built from a `Scene`: projected wireframe SVG, formats meshes, STL and OBJ.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use formats::FmtError;
use formats::mesh::Mesh;

use crate::geom::{Scene, V3};

/// Orthographic camera (screen right, screen up) matching `formats::mesh::render_png` views.
pub fn camera(view: &str) -> Result<(V3, V3), FmtError> {
    let s2 = std::f64::consts::FRAC_1_SQRT_2;
    let s6 = 1.0 / 6f64.sqrt();
    Ok(match view.trim().to_ascii_lowercase().as_str() {
        "" | "iso" | "isometric" => ([s2, s2, 0.0], [-s6, s6, 2.0 * s6]),
        "top" | "plan" => ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        "bottom" => ([1.0, 0.0, 0.0], [0.0, -1.0, 0.0]),
        "front" => ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
        "back" => ([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
        "right" => ([0.0, 1.0, 0.0], [0.0, 0.0, 1.0]),
        "left" => ([0.0, -1.0, 0.0], [0.0, 0.0, 1.0]),
        v => {
            return Err(FmtError::Args(format!(
                "view {v:?}: expected iso, top, front, right, bottom, back or left"
            )));
        }
    })
}

fn d(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn hex(c: Option<[u8; 3]>) -> String {
    match c {
        // Absent, white or near-white entities draw dark on the white page.
        None => "#1f2933".into(),
        Some([r, g, b]) if u32::from(r) + u32::from(g) + u32::from(b) > 690 => "#1f2933".into(),
        Some([r, g, b]) => format!("#{r:02x}{g:02x}{b:02x}"),
    }
}

type EdgeKey = ([i64; 3], [i64; 3]);

/// Boundary edges (used by one triangle) of each surface: face outlines for the wireframe.
fn outline_edges(pos: &[V3], idx: &[u32]) -> Vec<[V3; 2]> {
    let key = |p: V3| {
        [
            (p[0] * 1e6).round() as i64,
            (p[1] * 1e6).round() as i64,
            (p[2] * 1e6).round() as i64,
        ]
    };
    let mut count: HashMap<EdgeKey, (usize, [V3; 2])> = HashMap::new();
    for t in idx.as_chunks::<3>().0 {
        for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
            let (pa, pb) = (pos[a as usize], pos[b as usize]);
            let (ka, kb) = (key(pa), key(pb));
            let k = if ka <= kb { (ka, kb) } else { (kb, ka) };
            count.entry(k).or_insert((0, [pa, pb])).0 += 1;
        }
    }
    count
        .into_values()
        .filter(|(n, _)| *n == 1)
        .map(|(_, e)| e)
        .collect()
}

/// Projected wireframe: curves, points, and surface outlines when `outlines`. `frame` fixes the 3D box (shared
/// extent for diff pairs).
pub fn wire_svg(
    sc: &Scene,
    view: &str,
    width: u32,
    frame: Option<(V3, V3)>,
    title: &str,
    outlines: bool,
) -> Result<String, FmtError> {
    let (r, u) = camera(view)?;
    let proj = |p: V3| [d(p, r), -d(p, u)];
    let mut polys: Vec<(String, Vec<[f64; 2]>)> = Vec::new();
    for (_, _, c, pts) in &sc.curves {
        polys.push((hex(*c), pts.iter().map(|p| proj(*p)).collect()));
    }
    if outlines {
        for (_, _, c, pos, idx) in &sc.surfaces {
            for e in outline_edges(pos, idx) {
                polys.push((hex(*c), vec![proj(e[0]), proj(e[1])]));
            }
        }
    }
    let dots: Vec<[f64; 2]> = sc.points.iter().map(|p| proj(*p)).collect();
    let (lo, hi) = match frame.or_else(|| sc.bounds()) {
        Some((a, b)) => {
            let mut lo = [f64::INFINITY; 2];
            let mut hi = [f64::NEG_INFINITY; 2];
            for i in 0..8 {
                let c = [
                    if i & 1 == 0 { a[0] } else { b[0] },
                    if i & 2 == 0 { a[1] } else { b[1] },
                    if i & 4 == 0 { a[2] } else { b[2] },
                ];
                let q = proj(c);
                for k in 0..2 {
                    lo[k] = lo[k].min(q[k]);
                    hi[k] = hi[k].max(q[k]);
                }
            }
            (lo, hi)
        }
        None => {
            return Err(FmtError::Args(
                "nothing to draw: no curves, points or surfaces".into(),
            ));
        }
    };
    let w = f64::from(width.clamp(200, 8000));
    let margin = 40.0;
    let head = 36.0;
    let (sx, sy) = ((hi[0] - lo[0]).max(1e-12), (hi[1] - lo[1]).max(1e-12));
    let mut scale = (w - 2.0 * margin) / sx;
    let mut h = sy * scale + 2.0 * margin + head;
    if h > 2.0 * w {
        scale = (2.0 * w - 2.0 * margin - head) / sy;
        h = 2.0 * w;
    }
    let h = h.max(200.0);
    let ox = (w - sx * scale) / 2.0;
    let oy = head + margin + ((h - head - 2.0 * margin) - sy * scale) / 2.0;
    let tx = |q: [f64; 2]| [ox + (q[0] - lo[0]) * scale, oy + (q[1] - lo[1]) * scale];
    let mut s = String::with_capacity(64 * 1024);
    let _ = write!(
        s,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h:.0}" viewBox="0 0 {w} {h:.0}"><rect width="100%" height="100%" fill="#ffffff"/>"##
    );
    let _ = write!(
        s,
        r##"<text x="{margin}" y="26" font-family="Helvetica, Arial, sans-serif" font-size="16" fill="#334155">{}</text>"##,
        xml_escape(title)
    );
    let _ = write!(
        s,
        r#"<g fill="none" stroke-width="1.4" stroke-linejoin="round" stroke-linecap="round">"#
    );
    for (col, pts) in &polys {
        if pts.len() < 2 {
            continue;
        }
        let _ = write!(s, r#"<polyline stroke="{col}" points=""#);
        for p in pts {
            let q = tx(*p);
            let _ = write!(s, "{:.2},{:.2} ", q[0], q[1]);
        }
        s.push_str("\"/>");
    }
    s.push_str("</g>");
    if !dots.is_empty() {
        s.push_str(r##"<g fill="#c2410c">"##);
        for p in dots.iter().take(200_000) {
            let q = tx(*p);
            let _ = write!(s, r#"<circle cx="{:.2}" cy="{:.2}" r="2.5"/>"#, q[0], q[1]);
        }
        s.push_str("</g>");
    }
    s.push_str("</svg>");
    Ok(s)
}

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn lin(c: u8) -> f32 {
    (f32::from(c) / 255.0).powf(2.2)
}

/// Scene surfaces → formats meshes (entity colour unless black/white/unset).
pub fn meshes(sc: &Scene) -> Vec<Mesh> {
    sc.surfaces
        .iter()
        .map(|(de, t, c, pos, idx)| Mesh {
            name: format!("{} #{de}", crate::parse::type_name(*t)),
            positions: pos
                .iter()
                .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
                .collect(),
            normals: None,
            indices: idx.clone(),
            color: c
                .filter(|[r, g, b]| {
                    let s = u32::from(*r) + u32::from(*g) + u32::from(*b);
                    s > 30 && s < 720
                })
                .map(|[r, g, b]| [lin(r), lin(g), lin(b), 1.0]),
        })
        .collect()
}

/// Binary STL of every surface triangle.
pub fn write_stl(sc: &Scene, out: &Path) -> Result<usize, FmtError> {
    let n: usize = sc.surfaces.iter().map(|s| s.4.len() / 3).sum();
    let mut buf = Vec::with_capacity(84 + n * 50);
    let mut header = [0u8; 80];
    let h = b"theuth formats-iges STL export";
    header[..h.len()].copy_from_slice(h);
    buf.extend_from_slice(&header);
    buf.extend_from_slice(
        &u32::try_from(n)
            .map_err(|_| FmtError::TooLarge("triangle count".into()))?
            .to_le_bytes(),
    );
    for (_, _, _, pos, idx) in &sc.surfaces {
        for t in idx.as_chunks::<3>().0 {
            let (a, b, c) = (pos[t[0] as usize], pos[t[1] as usize], pos[t[2] as usize]);
            let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
            let nrm = [
                u[1] * v[2] - u[2] * v[1],
                u[2] * v[0] - u[0] * v[2],
                u[0] * v[1] - u[1] * v[0],
            ];
            let l = d(nrm, nrm).sqrt();
            let nrm = if l > 0.0 {
                [nrm[0] / l, nrm[1] / l, nrm[2] / l]
            } else {
                [0.0; 3]
            };
            for p in [nrm, a, b, c] {
                for k in p {
                    buf.extend_from_slice(&(k as f32).to_le_bytes());
                }
            }
            buf.extend_from_slice(&[0, 0]);
        }
    }
    std::fs::write(out, buf)?;
    Ok(n)
}

/// Wavefront OBJ: one object per surface (faces) and per curve (polyline `l`).
pub fn write_obj(sc: &Scene, out: &Path) -> Result<(), FmtError> {
    use std::io::Write;
    let mut w = std::io::BufWriter::new(std::fs::File::create(out)?);
    writeln!(w, "# theuth formats-iges OBJ export")?;
    let mut base = 1usize;
    for (de, t, _, pos, idx) in &sc.surfaces {
        writeln!(
            w,
            "o {}_{de}",
            crate::parse::type_name(*t).replace(' ', "_")
        )?;
        for p in pos {
            writeln!(w, "v {} {} {}", p[0], p[1], p[2])?;
        }
        for f in idx.as_chunks::<3>().0 {
            writeln!(
                w,
                "f {} {} {}",
                f[0] as usize + base,
                f[1] as usize + base,
                f[2] as usize + base
            )?;
        }
        base += pos.len();
    }
    for (de, t, _, pts) in &sc.curves {
        writeln!(
            w,
            "o {}_{de}",
            crate::parse::type_name(*t).replace(' ', "_")
        )?;
        for p in pts {
            writeln!(w, "v {} {} {}", p[0], p[1], p[2])?;
        }
        write!(w, "l")?;
        for k in 0..pts.len() {
            write!(w, " {}", base + k)?;
        }
        writeln!(w)?;
        base += pts.len();
    }
    if !sc.points.is_empty() {
        writeln!(w, "o points")?;
        for p in &sc.points {
            writeln!(w, "v {} {} {}", p[0], p[1], p[2])?;
        }
        write!(w, "p")?;
        for k in 0..sc.points.len() {
            write!(w, " {}", base + k)?;
        }
        writeln!(w)?;
    }
    w.flush()?;
    Ok(())
}
