//! 3D mesh of a PCF run: cylinders for pipe, torus segments for elbows and bends, simple solids for
//! fittings. Output is Z-up metres, recentred on the run's bounding-box centre (PCF: X east, Y north, Z up).

use formats::mesh::Mesh;

use crate::model::{Component, P3, Pcf, dist, outside_diameter_mm};

type V = [f64; 3];

fn add(a: V, b: V) -> V {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: V, b: V) -> V {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn mul(a: V, s: f64) -> V {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V, b: V) -> V {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn len(a: V) -> f64 {
    dot(a, a).sqrt()
}
fn norm(a: V) -> V {
    let l = len(a);
    if l > 1e-12 {
        mul(a, 1.0 / l)
    } else {
        [0.0, 0.0, 1.0]
    }
}
/// Two unit vectors perpendicular to `axis` and each other.
fn basis(axis: V) -> (V, V) {
    let a = norm(axis);
    let helper = if a[2].abs() < 0.9 {
        [0.0, 0.0, 1.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let u = norm(cross(a, helper));
    (u, cross(a, u))
}

const SEG: usize = 20;

/// Triangle soup accumulated per colour group.
#[derive(Default)]
pub struct Builder {
    pub pos: Vec<[f32; 3]>,
    pub idx: Vec<u32>,
}

impl Builder {
    fn v(&mut self, p: V) -> u32 {
        self.pos.push([p[0] as f32, p[1] as f32, p[2] as f32]);
        (self.pos.len() - 1) as u32
    }

    fn disc(&mut self, c: V, axis: V, r: f64, facing: f64) {
        let (u, w) = basis(axis);
        let center = self.v(c);
        let first = self.pos.len() as u32;
        for i in 0..SEG {
            let t = i as f64 / SEG as f64 * std::f64::consts::TAU;
            self.v(add(c, add(mul(u, r * t.cos()), mul(w, r * t.sin()))));
        }
        for i in 0..SEG as u32 {
            let (a, b) = (first + i, first + (i + 1) % SEG as u32);
            if facing > 0.0 {
                self.idx.extend([center, a, b])
            } else {
                self.idx.extend([center, b, a])
            }
        }
    }

    /// Closed frustum from `p0` (radius `r0`) to `p1` (radius `r1`).
    pub fn frustum(&mut self, p0: V, p1: V, r0: f64, r1: f64) {
        let axis = sub(p1, p0);
        if len(axis) < 1e-9 {
            return;
        }
        let (u, w) = basis(axis);
        let first = self.pos.len() as u32;
        for i in 0..SEG {
            let t = i as f64 / SEG as f64 * std::f64::consts::TAU;
            let d = add(mul(u, t.cos()), mul(w, t.sin()));
            self.v(add(p0, mul(d, r0)));
            self.v(add(p1, mul(d, r1)));
        }
        for i in 0..SEG as u32 {
            let j = (i + 1) % SEG as u32;
            let (a0, a1, b0, b1) = (
                first + 2 * i,
                first + 2 * i + 1,
                first + 2 * j,
                first + 2 * j + 1,
            );
            self.idx.extend([a0, b0, a1, a1, b0, b1]);
        }
        if r0 > 0.0 {
            self.disc(p0, axis, r0, -1.0);
        }
        if r1 > 0.0 {
            self.disc(p1, axis, r1, 1.0);
        }
    }

    /// Tube swept around `centre` from `a` to `b` (both on a circle of radius |a-centre|), tube radius `r`.
    pub fn torus_segment(&mut self, centre: V, a: V, b: V, r: f64) {
        let ra = sub(a, centre);
        let rb = sub(b, centre);
        let big = (len(ra) + len(rb)) / 2.0;
        let e1 = norm(ra);
        let n = norm(cross(ra, rb));
        let e2 = cross(n, e1);
        let ang = dot(norm(rb), e2).atan2(dot(norm(rb), e1));
        let steps = ((ang.abs() / (std::f64::consts::PI / 24.0)).ceil() as usize).max(2);
        let first = self.pos.len() as u32;
        for s in 0..=steps {
            let t = ang * s as f64 / steps as f64;
            let radial = add(mul(e1, t.cos()), mul(e2, t.sin()));
            let p = add(centre, mul(radial, big));
            for i in 0..SEG {
                let q = i as f64 / SEG as f64 * std::f64::consts::TAU;
                self.v(add(p, add(mul(radial, r * q.cos()), mul(n, r * q.sin()))));
            }
        }
        for s in 0..steps as u32 {
            for i in 0..SEG as u32 {
                let j = (i + 1) % SEG as u32;
                let (a0, a1) = (first + s * SEG as u32 + i, first + s * SEG as u32 + j);
                let (b0, b1) = (a0 + SEG as u32, a1 + SEG as u32);
                self.idx.extend([a0, b0, a1, a1, b0, b1]);
            }
        }
    }

    pub fn sphere(&mut self, c: V, r: f64) {
        let (rings, segs) = (8usize, 12usize);
        let first = self.pos.len() as u32;
        for i in 0..=rings {
            let phi = std::f64::consts::PI * i as f64 / rings as f64;
            for j in 0..segs {
                let th = std::f64::consts::TAU * j as f64 / segs as f64;
                self.v(add(
                    c,
                    [
                        r * phi.sin() * th.cos(),
                        r * phi.sin() * th.sin(),
                        r * phi.cos(),
                    ],
                ));
            }
        }
        for i in 0..rings as u32 {
            for j in 0..segs as u32 {
                let k = (j + 1) % segs as u32;
                let (a0, a1) = (first + i * segs as u32 + j, first + i * segs as u32 + k);
                let (b0, b1) = (a0 + segs as u32, a1 + segs as u32);
                self.idx.extend([a0, a1, b0, a1, b1, b0]);
            }
        }
    }

    pub fn boxed(&mut self, c: V, half: V) {
        let first = self.pos.len() as u32;
        for k in 0..8 {
            let s = |bit: usize, h: f64| if k & bit != 0 { h } else { -h };
            self.v(add(c, [s(1, half[0]), s(2, half[1]), s(4, half[2])]));
        }
        // Each face as two triangles (outward winding).
        const F: [[u32; 4]; 6] = [
            [0, 2, 3, 1],
            [4, 5, 7, 6],
            [0, 1, 5, 4],
            [2, 6, 7, 3],
            [0, 4, 6, 2],
            [1, 3, 7, 5],
        ];
        for f in F {
            self.idx.extend([
                first + f[0],
                first + f[1],
                first + f[2],
                first + f[0],
                first + f[2],
                first + f[3],
            ]);
        }
    }
}

/// Display colour group per component keyword.
pub fn group_of(kind: &str) -> &'static str {
    match kind {
        "PIPE" | "PIPE-FIXED" => "pipe",
        k if k.starts_with("ELBOW") || k.starts_with("BEND") => "elbow",
        k if k.starts_with("TEE") || k == "Y-PIECE-FITTING" || k == "CROSS" || k == "OLET" => "tee",
        k if k.starts_with("REDUCER") => "reducer",
        k if k.starts_with("FLANGE") || k.starts_with("LAPJOINT") => "flange",
        k if k.starts_with("VALVE") => "valve",
        k if k.starts_with("INSTRUMENT") => "instrument",
        "GASKET" => "gasket",
        "WELD" => "weld",
        "SUPPORT" => "support",
        "BOLT" => "bolt",
        k if k.starts_with("FILTER") || k.starts_with("TRAP") => "filter",
        "CAP" | "CLOSURE" | "COUPLING" | "UNION" => "fitting",
        _ => "misc",
    }
}

pub fn group_color(g: &str) -> [f32; 4] {
    match g {
        "pipe" => [0.55, 0.62, 0.70, 1.0],
        "elbow" => [0.30, 0.55, 0.85, 1.0],
        "tee" => [0.20, 0.70, 0.70, 1.0],
        "reducer" => [0.60, 0.45, 0.85, 1.0],
        "flange" => [0.95, 0.75, 0.20, 1.0],
        "valve" => [0.90, 0.25, 0.25, 1.0],
        "instrument" => [0.95, 0.45, 0.70, 1.0],
        "gasket" => [0.15, 0.15, 0.15, 1.0],
        "weld" => [0.20, 0.20, 0.25, 1.0],
        "support" => [0.95, 0.55, 0.15, 1.0],
        "filter" => [0.40, 0.75, 0.35, 1.0],
        "fitting" => [0.45, 0.70, 0.95, 1.0],
        "added" => [0.09, 0.64, 0.29, 1.0],
        "removed" => [0.86, 0.15, 0.15, 1.0],
        "changed" => [0.96, 0.62, 0.04, 1.0],
        "unchanged" => [0.80, 0.82, 0.85, 1.0],
        _ => [0.70, 0.70, 0.70, 1.0],
    }
}

/// The geometry frame: file coordinates → metres, recentred.
pub struct Frame {
    pub scale: f64,
    /// Recentring origin, in metres.
    pub origin_m: V,
    pub bore_inch: bool,
}

/// Bounds of a run in metres (file coordinates scaled, not recentred).
pub fn bounds_m(pcf: &Pcf) -> Option<(V, V)> {
    let s = pcf.units.coord_to_mm() / 1000.0;
    pcf.bounds().map(|(lo, hi)| (mul(lo, s), mul(hi, s)))
}

impl Frame {
    /// Frame recentred on `origin_m` (metres), or on the run's own bounding-box centre.
    pub fn new(pcf: &Pcf, origin_m: Option<V>) -> Frame {
        let origin_m = origin_m.unwrap_or_else(|| {
            let (lo, hi) = bounds_m(pcf).unwrap_or(([0.0; 3], [0.0; 3]));
            mul(add(lo, hi), 0.5)
        });
        Frame {
            scale: pcf.units.coord_to_mm() / 1000.0,
            origin_m,
            bore_inch: pcf.units.bore_is_inch(),
        }
    }
    pub fn p(&self, q: P3) -> V {
        sub(mul(q, self.scale), self.origin_m)
    }
    /// Outside radius in metres for a bore in file bore units.
    pub fn radius(&self, bore: Option<f64>) -> f64 {
        let b = bore.unwrap_or(0.0);
        let od = if b > 0.0 {
            outside_diameter_mm(b, self.bore_inch)
        } else {
            0.0
        };
        if od > 0.0 { od / 2000.0 } else { 0.03 }
    }
}

/// Arc centre of an elbow from its end points and PCF CENTRE-POINT (the tangent intersection).
/// Returns None when the legs are collinear.
pub fn elbow_arc(e1: V, e2: V, corner: V) -> Option<(V, f64)> {
    let l1 = sub(e1, corner);
    let l2 = sub(e2, corner);
    let (a, b) = (len(l1), len(l2));
    if a < 1e-9 || b < 1e-9 {
        return None;
    }
    let cos_t = (dot(l1, l2) / (a * b)).clamp(-1.0, 1.0);
    let theta = cos_t.acos(); // angle between legs at the corner
    if theta < 1e-3 || (std::f64::consts::PI - theta) < 1e-3 {
        return None;
    }
    let leg = (a + b) / 2.0;
    let radius = leg * (theta / 2.0).tan();
    let bis = norm(add(norm(l1), norm(l2)));
    let centre = add(corner, mul(bis, (leg * leg + radius * radius).sqrt()));
    Some((centre, radius))
}

/// Axis direction at a point, taken from any other component with an end point there.
fn axis_near(pcf: &Pcf, at: P3, skip: usize) -> Option<V> {
    let tol = 0.5 / pcf.units.coord_to_mm();
    for c in &pcf.components {
        if c.record == skip || c.end_points.len() < 2 {
            continue;
        }
        let (a, b) = (c.end_points[0].pos, c.end_points[1].pos);
        if dist(a, b) < 1e-6 {
            continue;
        }
        if dist(a, at) < tol || dist(b, at) < tol {
            return Some(norm(sub(b, a)));
        }
    }
    None
}

pub fn component_mesh(pcf: &Pcf, f: &Frame, c: &Component, b: &mut Builder) {
    let r = f.radius(c.main_bore());
    let ep: Vec<V> = c.end_points.iter().map(|e| f.p(e.pos)).collect();
    let g = group_of(&c.kind);
    let has_two = ep.len() >= 2 && len(sub(ep[1], ep[0])) > 1e-6;
    match g {
        "pipe" if has_two => b.frustum(ep[0], ep[1], r, r),
        "elbow" if ep.len() >= 2 => {
            let done = c
                .centre
                .map(|cp| f.p(cp))
                .and_then(|cp| elbow_arc(ep[0], ep[1], cp))
                .map(|(o, _)| b.torus_segment(o, ep[0], ep[1], r));
            if done.is_none() {
                if let Some(cp) = c.centre.map(|cp| f.p(cp)) {
                    b.frustum(ep[0], cp, r, r);
                    b.frustum(cp, ep[1], r, r);
                } else {
                    b.frustum(ep[0], ep[1], r, r);
                }
            }
        }
        "tee" => {
            if has_two {
                b.frustum(ep[0], ep[1], r, r);
            }
            let cp = c
                .centre
                .map(|p| f.p(p))
                .or_else(|| has_two.then(|| mul(add(ep[0], ep[1]), 0.5)));
            for br in [&c.branch1, &c.branch2].into_iter().flatten() {
                if let Some(cp) = cp {
                    let rb = f.radius(br.bore.or(c.main_bore())).min(r.max(1e-4));
                    let bp = f.p(br.pos);
                    if c.kind == "OLET" {
                        b.frustum(cp, bp, rb * 1.5, rb);
                    } else {
                        b.frustum(cp, bp, rb, rb);
                    }
                }
            }
        }
        "reducer" if has_two => {
            let r2 = f.radius(c.end_points[1].bore.or(c.main_bore()));
            b.frustum(ep[0], ep[1], r, r2);
        }
        "flange" if has_two => {
            let axis = norm(sub(ep[1], ep[0]));
            let l = len(sub(ep[1], ep[0]));
            if c.kind == "FLANGE-BLIND" {
                b.frustum(ep[0], ep[1], r * 1.9, r * 1.9);
            } else {
                // Hub towards the pipe end, plate at the flanged (FL) end (EP1 by convention otherwise).
                let fl_at_2 = c.end_points[1]
                    .end_type
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case("FL"))
                    && !c.end_points[0]
                        .end_type
                        .as_deref()
                        .is_some_and(|t| t.eq_ignore_ascii_case("FL"));
                let t = (l * 0.35).min(r * 0.8).max(l * 0.15);
                let (face, back) = if fl_at_2 {
                    (ep[1], ep[0])
                } else {
                    (ep[0], ep[1])
                };
                let dir = if fl_at_2 { mul(axis, -1.0) } else { axis };
                let plate_end = add(face, mul(dir, t));
                b.frustum(face, plate_end, r * 1.9, r * 1.9);
                b.frustum(plate_end, back, r * 1.25, r * 1.02);
            }
        }
        "flange" if ep.len() == 1 || (ep.len() >= 2 && !has_two) => {
            if let Some(axis) = axis_near(pcf, c.end_points[0].pos, c.record) {
                let t = r * 0.4;
                b.frustum(
                    sub(ep[0], mul(axis, t)),
                    add(ep[0], mul(axis, t)),
                    r * 1.9,
                    r * 1.9,
                );
            }
        }
        "valve" | "instrument" | "filter" if ep.len() >= 2 => {
            let cp = c.centre.map(|p| f.p(p));
            let angle = cp.is_some() && c.kind.ends_with("-ANGLE");
            let mid = if angle {
                cp.unwrap()
            } else {
                mul(add(ep[0], ep[1]), 0.5)
            };
            let body = if g == "valve" { 1.6 } else { 1.4 };
            b.frustum(ep[0], mid, r * body, r * 0.45);
            b.frustum(mid, ep[1], r * 0.45, r * body);
            if c.kind == "VALVE-3WAY"
                && let Some(br) = &c.branch1
            {
                b.frustum(f.p(br.pos), mid, r * body, r * 0.45);
            }
            if g == "valve" && has_two {
                // Stem and handwheel, perpendicular to the run (up when the run is horizontal).
                let axis = norm(sub(ep[1], ep[0]));
                let up = if axis[2].abs() < 0.9 {
                    norm(sub([0.0, 0.0, 1.0], mul(axis, axis[2])))
                } else {
                    basis(axis).0
                };
                let stem_len = (len(sub(ep[1], ep[0])) * 0.9).max(r * 3.0);
                let top = add(mid, mul(up, stem_len));
                b.frustum(mid, top, r * 0.15, r * 0.15);
                b.frustum(top, add(top, mul(up, r * 0.25)), r * 1.4, r * 1.4);
            } else if g == "instrument" {
                b.sphere(mid, r * 1.3);
            } else if g == "filter" {
                b.boxed(mid, [r * 1.2; 3]);
            }
        }
        "gasket" if !ep.is_empty() => {
            let axis = if has_two {
                Some(norm(sub(ep[1], ep[0])))
            } else {
                axis_near(pcf, c.end_points[0].pos, c.record)
            };
            if let Some(axis) = axis {
                let c0 = if has_two {
                    mul(add(ep[0], ep[1]), 0.5)
                } else {
                    ep[0]
                };
                let t = r * 0.06;
                b.frustum(
                    sub(c0, mul(axis, t)),
                    add(c0, mul(axis, t)),
                    r * 1.45,
                    r * 1.45,
                );
            }
        }
        "weld" if !ep.is_empty() => b.sphere(ep[0], r * 1.12),
        "support" => {
            if let Some(p) = c.co_ords.as_ref().or(c.end_points.first()) {
                let rp = f.radius(p.bore.or(c.main_bore()));
                let at = f.p(p.pos);
                let foot = add(at, [0.0, 0.0, -rp - rp * 2.5]);
                b.frustum(add(at, [0.0, 0.0, -rp]), foot, rp * 0.25, rp * 0.25);
                b.boxed(
                    add(foot, [0.0, 0.0, -rp * 0.1]),
                    [rp * 0.9, rp * 0.9, rp * 0.1],
                );
            }
        }
        "bolt" => {}
        "fitting" if !ep.is_empty() => {
            if has_two {
                if c.kind == "CAP" || c.kind == "CLOSURE" {
                    b.frustum(ep[0], ep[1], r * 1.02, r * 0.55);
                } else {
                    b.frustum(ep[0], ep[1], r * 1.3, r * 1.3);
                }
            } else if let Some(axis) = axis_near(pcf, c.end_points[0].pos, c.record) {
                b.frustum(ep[0], add(ep[0], mul(axis, r)), r * 1.02, r * 0.5);
            }
        }
        _ => {
            if has_two {
                b.frustum(ep[0], ep[1], r * 1.3, r * 1.3);
            } else if let Some(p) = ep
                .first()
                .copied()
                .or_else(|| c.co_ords.as_ref().map(|p| f.p(p.pos)))
            {
                b.boxed(p, [r; 3]);
            }
            if let (Some(cp), Some(br)) = (c.centre, &c.branch1) {
                b.frustum(f.p(cp), f.p(br.pos), r, r);
            }
        }
    }
}

/// Meshes grouped by display group, in `frame` (default: the run's own). `highlight(record) -> Some(group)`
/// overrides a component's group (diff colouring: "added", "removed", "changed", "unchanged").
pub fn build_meshes(
    pcf: &Pcf,
    frame: Option<&Frame>,
    highlight: &dyn Fn(usize) -> Option<&'static str>,
) -> Vec<Mesh> {
    let own;
    let f = match frame {
        Some(f) => f,
        None => {
            own = Frame::new(pcf, None);
            &own
        }
    };
    let mut groups: Vec<(&'static str, Builder)> = Vec::new();
    for c in &pcf.components {
        let g = highlight(c.record).unwrap_or_else(|| group_of(&c.kind));
        let pos = match groups.iter().position(|(n, _)| *n == g) {
            Some(p) => p,
            None => {
                groups.push((g, Builder::default()));
                groups.len() - 1
            }
        };
        component_mesh(pcf, f, c, &mut groups[pos].1);
    }
    groups
        .into_iter()
        .filter(|(_, b)| !b.idx.is_empty())
        .map(|(g, b)| Mesh {
            name: g.to_string(),
            positions: b.pos,
            normals: None,
            indices: b.idx,
            color: Some(group_color(g)),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elbow_arc_90() {
        let (o, r) =
            elbow_arc([2000.0, 0.0, 0.0], [2300.0, 300.0, 0.0], [2300.0, 0.0, 0.0]).unwrap();
        assert!((r - 300.0).abs() < 1e-6);
        assert!(dist(o, [2000.0, 300.0, 0.0]) < 1e-6);
    }
}
