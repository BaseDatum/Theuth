//! CPU rasteriser behind `mesh::render_png` / `mesh::render_points_png`: orthographic Z-up cameras, a z-buffer,
//! lambert shading, screen-space edge darkening (silhouettes, part boundaries, creases), 2× supersampling.

use std::path::Path;

use crate::FmtError;
use crate::mesh::{Mesh, cross, dot, normalize, sub};

/// Orthographic camera basis: screen right `r`, screen up `u`, view direction `f` (into the scene).
#[derive(Clone, Copy)]
struct Cam {
    r: [f32; 3],
    u: [f32; 3],
    f: [f32; 3],
}

fn camera(view: &str) -> Result<Cam, FmtError> {
    let c = |r, u, f| Cam { r, u, f };
    Ok(match view.trim().to_ascii_lowercase().as_str() {
        "" | "iso" | "isometric" => {
            let s3 = 1.0 / 3f32.sqrt();
            let s2 = 1.0 / 2f32.sqrt();
            let s6 = 1.0 / 6f32.sqrt();
            c([s2, s2, 0.0], [-s6, s6, 2.0 * s6], [-s3, s3, -s3])
        }
        "top" | "plan" => c([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]),
        "bottom" => c([1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]),
        "front" => c([1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]),
        "back" => c([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, -1.0, 0.0]),
        "right" => c([0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [-1.0, 0.0, 0.0]),
        "left" => c([0.0, -1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]),
        v => {
            return Err(FmtError::Args(format!(
                "view {v:?}: expected iso, top, front, right (or bottom, back, left)"
            )));
        }
    })
}

impl Cam {
    #[inline]
    fn project(&self, p: [f32; 3]) -> [f32; 3] {
        [dot(p, self.r), dot(p, self.u), dot(p, self.f)]
    }
    /// Direction toward the light: from the upper left, slightly in front of the viewer.
    fn light(&self) -> [f32; 3] {
        let (r, u, f) = (self.r, self.u, self.f);
        normalize([
            -0.75 * f[0] + 0.55 * u[0] - 0.35 * r[0],
            -0.75 * f[1] + 0.55 * u[1] - 0.35 * r[1],
            -0.75 * f[2] + 0.55 * u[2] - 0.35 * r[2],
        ])
        .unwrap_or([0.0, 0.0, 1.0])
    }
}

/// Screen fit: maps projected (x, y) to internal pixel coordinates.
struct Fit {
    w: usize,
    h: usize,
    ss: usize,
    scale: f32,
    x0: f32,
    y1: f32,
    off_x: f32,
    off_y: f32,
}

impl Fit {
    fn new(lo: [f32; 2], hi: [f32; 2], width_px: u32) -> Result<Self, FmtError> {
        if !(lo[0].is_finite() && hi[0].is_finite()) {
            return Err(FmtError::Args(
                "nothing to render: no finite geometry".into(),
            ));
        }
        let out_w = width_px.clamp(64, 8192) as f32;
        let mut dx = hi[0] - lo[0];
        let mut dy = hi[1] - lo[1];
        let big = dx.max(dy).max(1e-6);
        dx = dx.max(big * 1e-3);
        dy = dy.max(big * 1e-3);
        let margin = (out_w * 0.05).round();
        let mut scale = (out_w - 2.0 * margin) / dx;
        let out_h = (dy * scale + 2.0 * margin)
            .clamp(out_w * 0.45, out_w * 1.3)
            .round();
        scale = scale.min((out_h - 2.0 * margin) / dy);
        let ss: usize = if out_w <= 2400.0 { 2 } else { 1 };
        let (w, h) = (out_w as usize * ss, out_h as usize * ss);
        let s = scale * ss as f32;
        Ok(Self {
            w,
            h,
            ss,
            scale: s,
            x0: lo[0],
            y1: hi[1],
            off_x: (w as f32 - dx * s) / 2.0,
            off_y: (h as f32 - dy * s) / 2.0,
        })
    }
    #[inline]
    fn px(&self, p: [f32; 3]) -> [f32; 3] {
        [
            (p[0] - self.x0) * self.scale + self.off_x,
            (self.y1 - p[1]) * self.scale + self.off_y,
            p[2],
        ]
    }
}

const BG: [f32; 3] = [1.0, 1.0, 1.0];
const NO_ID: u32 = u32::MAX;
const DEFAULT_COLOR: [f32; 4] = [0.72, 0.75, 0.80, 1.0];

/// One band of rows of the frame buffers.
struct Band<'a> {
    y0: usize,
    w: usize,
    depth: &'a mut [f32],
    color: &'a mut [[f32; 3]],
    id: &'a mut [u32],
    nrm: &'a mut [[i8; 3]],
}

/// A world-space box to frame instead of the data's own extent.
pub(crate) type Frame = Option<([f32; 3], [f32; 3])>;

/// The projected 2D extent of `frame`'s eight corners.
fn frame_extent(cam: &Cam, frame: Frame) -> Option<([f32; 2], [f32; 2])> {
    let (a, b) = frame?;
    if !a.iter().chain(b.iter()).all(|c| c.is_finite()) {
        return None;
    }
    let mut lo = [f32::INFINITY; 2];
    let mut hi = [f32::NEG_INFINITY; 2];
    for i in 0..8 {
        let p = [
            if i & 1 == 0 { a[0] } else { b[0] },
            if i & 2 == 0 { a[1] } else { b[1] },
            if i & 4 == 0 { a[2] } else { b[2] },
        ];
        let q = cam.project(p);
        lo = [lo[0].min(q[0]), lo[1].min(q[1])];
        hi = [hi[0].max(q[0]), hi[1].max(q[1])];
    }
    Some((lo, hi))
}

pub(crate) fn render_meshes(
    meshes: &[Mesh],
    out: &Path,
    view: &str,
    width_px: u32,
    frame: Frame,
) -> Result<(), FmtError> {
    let cam = camera(view)?;
    let light = cam.light();

    // Project every vertex once.
    let mut lo = [f32::INFINITY; 2];
    let mut hi = [f32::NEG_INFINITY; 2];
    let proj: Vec<Vec<[f32; 3]>> = meshes
        .iter()
        .map(|m| {
            m.positions
                .iter()
                .map(|&p| {
                    let q = cam.project(p);
                    if q.iter().all(|c| c.is_finite()) {
                        lo = [lo[0].min(q[0]), lo[1].min(q[1])];
                        hi = [hi[0].max(q[0]), hi[1].max(q[1])];
                    }
                    q
                })
                .collect()
        })
        .collect();
    if let Some((a, b)) = frame_extent(&cam, frame) {
        (lo, hi) = (a, b);
    }
    let fit = Fit::new(lo, hi, width_px)?;
    let screen: Vec<Vec<[f32; 3]>> = proj
        .iter()
        .map(|v| v.iter().map(|&q| fit.px(q)).collect())
        .collect();
    drop(proj);

    // Per-vertex lambert terms where the mesh carries normals.
    let vshade: Vec<Option<Vec<f32>>> = meshes
        .iter()
        .map(|m| {
            m.normals
                .as_ref()
                .filter(|n| n.len() == m.positions.len())
                .map(|n| {
                    n.iter()
                        .map(|&v| {
                            let v = normalize(v).unwrap_or([0.0, 0.0, 1.0]);
                            // Two-sided: shade the side facing the viewer.
                            let v = if dot(v, cam.f) > 0.0 {
                                [-v[0], -v[1], -v[2]]
                            } else {
                                v
                            };
                            dot(v, light).abs()
                        })
                        .collect()
                })
        })
        .collect();

    let (w, h) = (fit.w, fit.h);
    let mut depth = vec![f32::INFINITY; w * h];
    let mut color = vec![BG; w * h];
    let mut id = vec![NO_ID; w * h];
    let mut nrm = vec![[0i8; 3]; w * h];

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 12);
    let rows_per = h.div_ceil(threads).max(1);
    let ctx = RasterCtx {
        meshes,
        screen: &screen,
        vshade: &vshade,
        cam,
        light,
    };
    std::thread::scope(|s| {
        let mut rest = (&mut depth[..], &mut color[..], &mut id[..], &mut nrm[..]);
        let mut y0 = 0;
        while y0 < h {
            let rows = rows_per.min(h - y0);
            let (d, d2) = std::mem::take(&mut rest.0).split_at_mut(rows * w);
            let (c, c2) = std::mem::take(&mut rest.1).split_at_mut(rows * w);
            let (i, i2) = std::mem::take(&mut rest.2).split_at_mut(rows * w);
            let (n, n2) = std::mem::take(&mut rest.3).split_at_mut(rows * w);
            rest = (d2, c2, i2, n2);
            let band = Band {
                y0,
                w,
                depth: d,
                color: c,
                id: i,
                nrm: n,
            };
            let ctx = &ctx;
            s.spawn(move || {
                let mut band = band;
                ctx.raster(&mut band, false);
                ctx.raster(&mut band, true);
            });
            y0 += rows;
        }
    });

    // Edge darkening at the internal resolution.
    let (dlo, dhi) = depth
        .iter()
        .filter(|d| d.is_finite())
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), &d| {
            (a.min(d), b.max(d))
        });
    let pixel_world = 1.0 / fit.scale;
    let tol = (pixel_world * 2.5).max((dhi - dlo).abs() * 2e-4);
    let mut shaded = color.clone();
    for y in 0..h {
        for x in 0..w {
            let k = y * w + x;
            if id[k] == NO_ID {
                continue;
            }
            let mut e: f32 = 0.0;
            let nb = |dx: isize, dy: isize| -> Option<usize> {
                let (xx, yy) = (x as isize + dx, y as isize + dy);
                (xx >= 0 && yy >= 0 && (xx as usize) < w && (yy as usize) < h)
                    .then(|| yy as usize * w + xx as usize)
            };
            for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                let Some(j) = nb(dx, dy) else {
                    continue;
                };
                if id[j] == NO_ID {
                    e = e.max(1.0);
                    continue;
                }
                if id[j] != id[k] {
                    e = e.max(0.55);
                }
                let (a, b) = (nrm[k], nrm[j]);
                let nd = (a[0] as f32 * b[0] as f32
                    + a[1] as f32 * b[1] as f32
                    + a[2] as f32 * b[2] as f32)
                    / (127.0 * 127.0);
                if nd < 0.8 {
                    e = e.max(0.4);
                }
                // Depth discontinuity: a second difference, so planar slopes don't count.
                if let Some(j2) = nb(-dx, -dy) {
                    if id[j2] != NO_ID {
                        let lap = (depth[j] - 2.0 * depth[k] + depth[j2]).abs();
                        if lap > tol {
                            e = e.max(0.8);
                        }
                    }
                } else if (depth[j] - depth[k]).abs() > tol * 4.0 {
                    e = e.max(0.8);
                }
            }
            if e > 0.0 {
                let f = 1.0 - 0.6 * e;
                let c = color[k];
                shaded[k] = [
                    c[0] * f + 0.12 * (1.0 - f),
                    c[1] * f + 0.13 * (1.0 - f),
                    c[2] * f + 0.15 * (1.0 - f),
                ];
            }
        }
    }
    write_png(&shaded, w, h, fit.ss, out)
}

struct RasterCtx<'a> {
    meshes: &'a [Mesh],
    screen: &'a [Vec<[f32; 3]>],
    vshade: &'a [Option<Vec<f32>>],
    cam: Cam,
    light: [f32; 3],
}

impl RasterCtx<'_> {
    /// Rasterise every triangle overlapping `band`: opaque meshes when `transparent` is false (depth-tested and
    /// written), else the translucent ones (depth-tested, blended, depth not written).
    fn raster(&self, band: &mut Band<'_>, transparent: bool) {
        let rows = band.depth.len() / band.w.max(1);
        let (by0, by1) = (band.y0 as f32, (band.y0 + rows) as f32);
        let w = band.w;
        for (mi, m) in self.meshes.iter().enumerate() {
            let col = m.color.unwrap_or(DEFAULT_COLOR);
            let alpha = col[3].clamp(0.0, 1.0);
            if (alpha < 0.99) != transparent || alpha <= 0.01 {
                continue;
            }
            let base = srgb_to_linear_ish(col);
            let sp = &self.screen[mi];
            let vs = self.vshade[mi].as_deref();
            let nv = sp.len();
            let tri = |t: usize| -> Option<[usize; 3]> {
                let ix = if m.indices.is_empty() {
                    [3 * t, 3 * t + 1, 3 * t + 2]
                } else {
                    [
                        m.indices[3 * t] as usize,
                        m.indices[3 * t + 1] as usize,
                        m.indices[3 * t + 2] as usize,
                    ]
                };
                (ix[0] < nv && ix[1] < nv && ix[2] < nv).then_some(ix)
            };
            let ntri = if m.indices.is_empty() {
                nv / 3
            } else {
                m.indices.len() / 3
            };
            for t in 0..ntri {
                let Some(ix) = tri(t) else { continue };
                let (a, b, c) = (sp[ix[0]], sp[ix[1]], sp[ix[2]]);
                let ymin = a[1].min(b[1]).min(c[1]);
                let ymax = a[1].max(b[1]).max(c[1]);
                if ymax < by0 || ymin >= by1 || !(ymin.is_finite() && ymax.is_finite()) {
                    continue;
                }
                let xmin = a[0].min(b[0]).min(c[0]).max(0.0);
                let xmax = a[0].max(b[0]).max(c[0]).min(w as f32 - 1.0);
                if xmin > xmax {
                    continue;
                }
                let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
                if area.abs() < 1e-9 {
                    continue;
                }
                // Face normal in world space, flipped toward the viewer.
                let (pa, pb, pc) = (m.positions[ix[0]], m.positions[ix[1]], m.positions[ix[2]]);
                let mut n = normalize(cross(sub(pb, pa), sub(pc, pa))).unwrap_or([
                    -self.cam.f[0],
                    -self.cam.f[1],
                    -self.cam.f[2],
                ]);
                if dot(n, self.cam.f) > 0.0 {
                    n = [-n[0], -n[1], -n[2]];
                }
                let qn = [
                    (n[0] * 127.0) as i8,
                    (n[1] * 127.0) as i8,
                    (n[2] * 127.0) as i8,
                ];
                let flat = dot(n, self.light).abs();
                let shade = vs
                    .map(|v| [v[ix[0]], v[ix[1]], v[ix[2]]])
                    .unwrap_or([flat; 3]);
                let inv = 1.0 / area;
                let x0 = xmin.floor() as usize;
                let x1 = xmax.ceil() as usize;
                let y0 = (ymin.max(by0).floor() as usize).max(band.y0);
                let y1 = (ymax.min(by1 - 1.0).ceil() as usize).min(band.y0 + rows - 1);
                for y in y0..=y1 {
                    let py = y as f32 + 0.5;
                    let row = (y - band.y0) * w;
                    for x in x0..=x1.min(w - 1) {
                        let px = x as f32 + 0.5;
                        let w0 = ((b[0] - px) * (c[1] - py) - (b[1] - py) * (c[0] - px)) * inv;
                        let w1 = ((c[0] - px) * (a[1] - py) - (c[1] - py) * (a[0] - px)) * inv;
                        let w2 = 1.0 - w0 - w1;
                        if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                            continue;
                        }
                        let z = w0 * a[2] + w1 * b[2] + w2 * c[2];
                        let k = row + x;
                        if z >= band.depth[k] {
                            continue;
                        }
                        let l = w0 * shade[0] + w1 * shade[1] + w2 * shade[2];
                        let i = 0.34 + 0.66 * l;
                        let rgb = [
                            (base[0] * i).min(1.0),
                            (base[1] * i).min(1.0),
                            (base[2] * i).min(1.0),
                        ];
                        if transparent {
                            let d = band.color[k];
                            band.color[k] = [
                                rgb[0] * alpha + d[0] * (1.0 - alpha),
                                rgb[1] * alpha + d[1] * (1.0 - alpha),
                                rgb[2] * alpha + d[2] * (1.0 - alpha),
                            ];
                            if band.id[k] == NO_ID {
                                band.id[k] = mi as u32;
                                band.nrm[k] = qn;
                                band.depth[k] = z;
                            }
                        } else {
                            band.depth[k] = z;
                            band.color[k] = rgb;
                            band.id[k] = mi as u32;
                            band.nrm[k] = qn;
                        }
                    }
                }
            }
        }
    }
}

/// Mesh colours are given as display colours; keep them as-is but lift very dark ones so shading stays visible.
fn srgb_to_linear_ish(c: [f32; 4]) -> [f32; 3] {
    let l = |v: f32| v.clamp(0.0, 1.0) * 0.92 + 0.08;
    [l(c[0]), l(c[1]), l(c[2])]
}

/// Above this many points the renderer keeps every n-th one.
const MAX_POINTS: usize = 4_000_000;

pub(crate) fn render_points(
    points: &[[f32; 3]],
    colors: Option<&[[u8; 3]]>,
    out: &Path,
    view: &str,
    width_px: u32,
    frame: Frame,
) -> Result<(), FmtError> {
    let cam = camera(view)?;
    let colors = colors.filter(|c| c.len() == points.len());
    let stride = points.len().div_ceil(MAX_POINTS).max(1);

    let mut lo = [f32::INFINITY; 2];
    let mut hi = [f32::NEG_INFINITY; 2];
    let mut proj: Vec<([f32; 3], u32)> = Vec::with_capacity(points.len() / stride + 1);
    let mut heights: Vec<f32> = Vec::new();
    let hstride = (points.len() / stride / 200_000).max(1);
    for (i, p) in points.iter().enumerate().step_by(stride) {
        if !p.iter().all(|c| c.is_finite()) {
            continue;
        }
        let q = cam.project(*p);
        lo = [lo[0].min(q[0]), lo[1].min(q[1])];
        hi = [hi[0].max(q[0]), hi[1].max(q[1])];
        if (proj.len()).is_multiple_of(hstride) {
            heights.push(p[2]);
        }
        proj.push((q, i as u32));
    }
    if let Some((a, b)) = frame_extent(&cam, frame) {
        (lo, hi) = (a, b);
    }
    let fit = Fit::new(lo, hi, width_px)?;
    heights.sort_by(f32::total_cmp);
    let pct = |f: f32| {
        heights
            .get(((heights.len() as f32 - 1.0) * f) as usize)
            .copied()
            .unwrap_or(0.0)
    };
    // A shared frame also fixes the height colormap, so framed renders compare like for like.
    let (z0, z1) = match frame {
        Some((a, b)) if a[2].is_finite() && b[2].is_finite() && b[2] > a[2] => (a[2], b[2]),
        _ => (pct(0.01), pct(0.99)),
    };
    let zr = (z1 - z0).max(1e-6);

    let (w, h) = (fit.w, fit.h);
    let n = proj.len().max(1) as f32;
    // Square splats sized so the cloud roughly covers its footprint.
    let side = (((w * h) as f32 / n).sqrt() * 0.75)
        .clamp(fit.ss as f32, 5.0 * fit.ss as f32)
        .round() as isize;
    let half = side / 2;
    let mut depth = vec![f32::INFINITY; w * h];
    let mut color = vec![BG; w * h];
    for (q, i) in &proj {
        let s = fit.px(*q);
        let rgb = match colors {
            Some(c) => {
                let c = c[*i as usize];
                [
                    c[0] as f32 / 255.0,
                    c[1] as f32 / 255.0,
                    c[2] as f32 / 255.0,
                ]
            }
            None => turbo(0.1 + 0.9 * ((points[*i as usize][2] - z0) / zr).clamp(0.0, 1.0)),
        };
        let (cx, cy) = (s[0] as isize, s[1] as isize);
        for y in (cy - half).max(0)..=(cy - half + side - 1).min(h as isize - 1) {
            let row = y as usize * w;
            for x in (cx - half).max(0)..=(cx - half + side - 1).min(w as isize - 1) {
                let k = row + x as usize;
                if s[2] < depth[k] {
                    depth[k] = s[2];
                    color[k] = rgb;
                }
            }
        }
    }

    // Eye-dome style shading: darken a point where a neighbour sits clearly in front of it.
    let (dlo, dhi) = depth
        .iter()
        .filter(|d| d.is_finite())
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), &d| {
            (a.min(d), b.max(d))
        });
    let tol = ((dhi - dlo).abs() * 0.004).max(1.0 / fit.scale * 2.0);
    let r = side.max(2) as usize;
    let mut shaded = color.clone();
    for y in 0..h {
        for x in 0..w {
            let k = y * w + x;
            if !depth[k].is_finite() {
                continue;
            }
            let mut occl = 0.0f32;
            for (dx, dy) in [
                (r as isize, 0),
                (-(r as isize), 0),
                (0, r as isize),
                (0, -(r as isize)),
            ] {
                let (xx, yy) = (x as isize + dx, y as isize + dy);
                if xx < 0 || yy < 0 || xx as usize >= w || yy as usize >= h {
                    continue;
                }
                let d = depth[yy as usize * w + xx as usize];
                if d.is_finite() && depth[k] - d > tol {
                    occl += ((depth[k] - d) / (tol * 6.0)).min(1.0);
                }
            }
            if occl > 0.0 {
                let f = 1.0 - 0.18 * occl.min(3.0);
                let c = color[k];
                shaded[k] = [c[0] * f, c[1] * f, c[2] * f];
            }
        }
    }
    write_png(&shaded, w, h, fit.ss, out)
}

/// Turbo colormap (Google), polynomial approximation; `t` in 0..1.
fn turbo(t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    let (t2, t3, t4, t5) = (t * t, t * t * t, t * t * t * t, t * t * t * t * t);
    let r = 0.135_721_3 + 4.615_392_6 * t - 42.660_323 * t2 + 132.131_08 * t3 - 152.942_39 * t4
        + 59.286_38 * t5;
    let g = 0.091_402_6 + 2.194_188_4 * t + 4.842_966_6 * t2 - 14.185_033 * t3
        + 4.277_298_6 * t4
        + 2.829_566 * t5;
    let b = 0.106_673_3 + 12.641_946 * t - 60.582_05 * t2 + 110.362_77 * t3 - 89.903_11 * t4
        + 27.348_25 * t5;
    [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)]
}

/// Box-downsample by `ss` and write an RGB8 PNG.
fn write_png(buf: &[[f32; 3]], w: usize, h: usize, ss: usize, out: &Path) -> Result<(), FmtError> {
    let (ow, oh) = (w / ss, h / ss);
    let mut px = Vec::with_capacity(ow * oh * 3);
    let norm = 1.0 / (ss * ss) as f32;
    for oy in 0..oh {
        for ox in 0..ow {
            let mut acc = [0f32; 3];
            for sy in 0..ss {
                let row = (oy * ss + sy) * w;
                for sx in 0..ss {
                    let c = buf[row + ox * ss + sx];
                    acc[0] += c[0];
                    acc[1] += c[1];
                    acc[2] += c[2];
                }
            }
            for a in acc {
                px.push((a * norm * 255.0 + 0.5).clamp(0.0, 255.0) as u8);
            }
        }
    }
    let file = std::io::BufWriter::new(std::fs::File::create(out)?);
    let mut enc = png::Encoder::new(file, ow as u32, oh as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut wr = enc
        .write_header()
        .map_err(|e| FmtError::Other(format!("png: {e}")))?;
    wr.write_image_data(&px)
        .map_err(|e| FmtError::Other(format!("png: {e}")))?;
    wr.finish()
        .map_err(|e| FmtError::Other(format!("png: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::{render_png, render_points_png, write_glb};

    /// An axis-aligned box as 12 triangles.
    pub(crate) fn cuboid(name: &str, lo: [f32; 3], hi: [f32; 3], color: [f32; 4]) -> Mesh {
        let p = |i: usize| {
            [
                if i & 1 == 0 { lo[0] } else { hi[0] },
                if i & 2 == 0 { lo[1] } else { hi[1] },
                if i & 4 == 0 { lo[2] } else { hi[2] },
            ]
        };
        let positions = (0..8).map(p).collect();
        let quads = [
            [0, 2, 3, 1],
            [4, 5, 7, 6],
            [0, 1, 5, 4],
            [2, 6, 7, 3],
            [0, 4, 6, 2],
            [1, 3, 7, 5],
        ];
        let indices = quads
            .iter()
            .flat_map(|q| [q[0], q[1], q[2], q[0], q[2], q[3]])
            .collect();
        Mesh {
            name: name.into(),
            positions,
            normals: None,
            indices,
            color: Some(color),
        }
    }

    /// A UV sphere with smooth normals.
    fn sphere(center: [f32; 3], r: f32, seg: u32, color: [f32; 4]) -> Mesh {
        let mut m = Mesh {
            name: "sphere".into(),
            color: Some(color),
            ..Default::default()
        };
        let mut normals = Vec::new();
        for i in 0..=seg {
            let th = std::f32::consts::PI * i as f32 / seg as f32;
            for j in 0..=2 * seg {
                let ph = std::f32::consts::PI * j as f32 / seg as f32;
                let n = [th.sin() * ph.cos(), th.sin() * ph.sin(), th.cos()];
                m.positions.push([
                    center[0] + r * n[0],
                    center[1] + r * n[1],
                    center[2] + r * n[2],
                ]);
                normals.push(n);
            }
        }
        let row = 2 * seg + 1;
        for i in 0..seg {
            for j in 0..2 * seg {
                let (a, b, c, d) = (
                    i * row + j,
                    i * row + j + 1,
                    (i + 1) * row + j,
                    (i + 1) * row + j + 1,
                );
                m.indices.extend([a, c, b, b, c, d]);
            }
        }
        m.normals = Some(normals);
        m
    }

    fn scene() -> Vec<Mesh> {
        vec![
            cuboid(
                "slab",
                [0.0, 0.0, 0.0],
                [10.0, 6.0, 0.4],
                [0.78, 0.78, 0.76, 1.0],
            ),
            cuboid(
                "column",
                [1.0, 1.0, 0.4],
                [1.6, 1.6, 4.0],
                [0.55, 0.62, 0.75, 1.0],
            ),
            cuboid(
                "wall",
                [3.0, 4.5, 0.4],
                [9.0, 4.8, 3.0],
                [0.85, 0.72, 0.55, 1.0],
            ),
            cuboid(
                "glass",
                [3.0, 0.2, 0.4],
                [9.0, 0.3, 3.0],
                [0.5, 0.75, 0.95, 0.35],
            ),
            sphere([6.0, 2.5, 1.6], 1.2, 48, [0.82, 0.35, 0.3, 1.0]),
        ]
    }

    fn png_size(p: &Path) -> (u32, u32) {
        let d = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(p).unwrap()));
        let r = d.read_info().unwrap();
        (r.info().width, r.info().height)
    }

    /// Writes into `FORMATS_TEST_OUT` when set (to look at the pictures), else a temp dir.
    fn out_dir() -> (Option<tempfile::TempDir>, std::path::PathBuf) {
        match std::env::var_os("FORMATS_TEST_OUT") {
            Some(d) => {
                std::fs::create_dir_all(&d).unwrap();
                (None, d.into())
            }
            None => {
                let t = tempfile::tempdir().unwrap();
                let p = t.path().to_path_buf();
                (Some(t), p)
            }
        }
    }

    #[test]
    fn renders_mesh_views() {
        let (_t, dir) = out_dir();
        let meshes = scene();
        for v in ["iso", "top", "front", "right"] {
            let p = dir.join(format!("mesh-{v}.png"));
            render_png(&meshes, &p, v, 800).unwrap();
            let (w, h) = png_size(&p);
            assert_eq!(w, 800);
            assert!((360..=1040).contains(&h), "{v}: {h}");
        }
        assert!(matches!(
            render_png(&meshes, &dir.join("x.png"), "sideways", 800),
            Err(FmtError::Args(_))
        ));
        assert!(matches!(
            render_png(&[], &dir.join("x.png"), "iso", 800),
            Err(FmtError::Args(_))
        ));
        let g = dir.join("scene.glb");
        write_glb(&meshes, &g).unwrap();
        let bytes = std::fs::read(&g).unwrap();
        assert_eq!(&bytes[..4], b"glTF");
        assert_eq!(
            u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize,
            bytes.len()
        );
    }

    #[test]
    fn renders_points() {
        let (_t, dir) = out_dir();
        // A wavy terrain with a box-shaped building on it.
        let mut pts = Vec::new();
        for i in 0..400 {
            for j in 0..400 {
                let (x, y) = (i as f32 * 0.25, j as f32 * 0.25);
                let mut z = (x * 0.15).sin() * 2.0 + (y * 0.1).cos() * 1.5;
                if (40.0..60.0).contains(&x) && (40.0..70.0).contains(&y) {
                    z += 8.0;
                }
                pts.push([x, y, z]);
            }
        }
        for v in ["iso", "top"] {
            let p = dir.join(format!("points-{v}.png"));
            render_points_png(&pts, None, &p, v, 900).unwrap();
            assert_eq!(png_size(&p).0, 900);
        }
        let cols: Vec<[u8; 3]> = pts
            .iter()
            .map(|p| [(p[0] * 2.5) as u8, 120, (p[1] * 2.5) as u8])
            .collect();
        render_points_png(&pts, Some(&cols), &dir.join("points-rgb.png"), "front", 600).unwrap();
    }

    fn pixels(p: &Path) -> Vec<u8> {
        let d = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(p).unwrap()));
        let mut r = d.read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        r.next_frame(&mut buf).unwrap();
        buf
    }

    #[test]
    fn winding_and_normal_direction_do_not_matter() {
        let (_t, dir) = out_dir();
        let ok = cuboid(
            "box",
            [0.0, 0.0, 0.0],
            [2.0, 1.0, 1.5],
            [0.7, 0.7, 0.7, 1.0],
        );
        let mut flipped = ok.clone();
        // Reverse every other triangle, as inconsistent IFC/STEP tessellations do.
        for (i, t) in flipped.indices.chunks_mut(3).enumerate() {
            if i % 2 == 0 {
                t.swap(1, 2);
            }
        }
        let (a, b) = (dir.join("wind-ok.png"), dir.join("wind-mixed.png"));
        render_png(std::slice::from_ref(&ok), &a, "iso", 400).unwrap();
        render_png(&[flipped], &b, "iso", 400).unwrap();
        assert_eq!(pixels(&a), pixels(&b));

        let mut inward = ok.clone();
        inward.normals = Some(
            inward
                .positions
                .iter()
                .map(|p| [1.0 - p[0], 0.5 - p[1], 0.75 - p[2]])
                .collect(),
        );
        let mut outward = ok;
        outward.normals = Some(
            outward
                .positions
                .iter()
                .map(|p| [p[0] - 1.0, p[1] - 0.5, p[2] - 0.75])
                .collect(),
        );
        let (c, d) = (dir.join("nrm-in.png"), dir.join("nrm-out.png"));
        render_png(&[inward], &c, "iso", 400).unwrap();
        render_png(&[outward], &d, "iso", 400).unwrap();
        assert_eq!(pixels(&c), pixels(&d));
    }

    #[test]
    fn framed_renders_share_an_extent() {
        let (_t, dir) = out_dir();
        let small = cuboid("s", [0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [0.6, 0.6, 0.8, 1.0]);
        let big = cuboid("b", [0.0, 0.0, 0.0], [4.0, 4.0, 1.0], [0.6, 0.6, 0.8, 1.0]);
        let frame = Some(([0.0, 0.0, 0.0], [4.0, 4.0, 1.0]));
        let (a, b) = (dir.join("frame-small.png"), dir.join("frame-big.png"));
        crate::mesh::render_png_framed(&[small], &a, "top", 400, frame).unwrap();
        crate::mesh::render_png_framed(&[big], &b, "top", 400, frame).unwrap();
        assert_eq!(png_size(&a), png_size(&b));
        let white = |p: &Path| {
            pixels(p)
                .chunks(3)
                .filter(|c| c.iter().all(|&v| v == 255))
                .count()
        };
        // The small box covers a sixteenth of the shared frame, so most of its picture stays background.
        assert!(white(&a) > white(&b) * 3, "{} vs {}", white(&a), white(&b));

        let pts: Vec<[f32; 3]> = (0..2000)
            .map(|i| [(i % 50) as f32 * 0.02, (i / 50) as f32 * 0.025, 0.5])
            .collect();
        let p = dir.join("frame-points.png");
        crate::mesh::render_points_png_framed(&pts, None, &p, "top", 300, frame).unwrap();
        assert_eq!(png_size(&p).0, 300);
    }

    #[test]
    #[ignore = "perf: cargo test --release -p formats -- --ignored big_mesh"]
    fn big_mesh_perf() {
        let (_t, dir) = out_dir();
        let mut meshes = Vec::new();
        // ~2M triangles: 42 spheres of 160 segments (51k tris each).
        for k in 0..40 {
            let (x, y) = ((k % 8) as f32 * 3.0, (k / 8) as f32 * 3.0);
            meshes.push(sphere(
                [x, y, 1.0],
                1.2,
                160,
                [0.5 + 0.01 * k as f32, 0.6, 0.7, 1.0],
            ));
        }
        let tris: usize = meshes.iter().map(|m| m.indices.len() / 3).sum();
        let t = std::time::Instant::now();
        render_png(&meshes, &dir.join("big-iso.png"), "iso", 1600).unwrap();
        eprintln!("{tris} triangles in {:?}", t.elapsed());
        assert!(t.elapsed().as_secs() < 10);
    }
}
