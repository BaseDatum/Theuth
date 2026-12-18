//! IGES geometry: transforms, curve evaluation (100/102/104/106/110/112/126/142), surfaces (128/118/120/122/108/
//! 190/192/196) and trimmed tessellation (144/143/186 faces) via a constrained Delaunay triangulation in UV space.

use std::collections::{BTreeMap, HashMap, HashSet};

use formats::{Ctx, FmtError};
use spade::{ConstrainedDelaunayTriangulation, Point2, Triangulation};

use crate::parse::{Entity, Iges, tok_int, tok_real};

pub type V3 = [f64; 3];
const TAU: f64 = std::f64::consts::TAU;
const MAX_DEPTH: u32 = 24;

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn mul(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn norm(a: V3) -> f64 {
    dot(a, a).sqrt()
}
fn unit(a: V3) -> Option<V3> {
    let l = norm(a);
    (l > 1e-15 && l.is_finite()).then(|| mul(a, 1.0 / l))
}
fn dist(a: V3, b: V3) -> f64 {
    norm(sub(a, b))
}

/// Affine transform `p ↦ m·p + t`.
#[derive(Clone, Copy, Debug)]
pub struct Xf {
    pub m: [[f64; 3]; 3],
    pub t: V3,
}

impl Xf {
    pub const ID: Xf = Xf {
        m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        t: [0.0; 3],
    };
    pub fn apply(&self, p: V3) -> V3 {
        let m = &self.m;
        [
            m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2] + self.t[0],
            m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2] + self.t[1],
            m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2] + self.t[2],
        ]
    }
    /// `self ∘ inner`.
    pub fn then_inner(&self, inner: &Xf) -> Xf {
        let mut m = [[0.0; 3]; 3];
        for (i, row) in m.iter_mut().enumerate() {
            for (j, c) in row.iter_mut().enumerate() {
                *c = (0..3).map(|k| self.m[i][k] * inner.m[k][j]).sum();
            }
        }
        Xf {
            m,
            t: self.apply(inner.t),
        }
    }
    pub fn is_id(&self) -> bool {
        self.m == Xf::ID.m && self.t == [0.0; 3]
    }
}

fn pf(e: &Entity, i: usize) -> f64 {
    e.params.get(i).and_then(|t| tok_real(t)).unwrap_or(0.0)
}
fn pi(e: &Entity, i: usize) -> i64 {
    e.params.get(i).and_then(|t| tok_int(t)).unwrap_or(0)
}
fn pv(e: &Entity, i: usize) -> V3 {
    [pf(e, i), pf(e, i + 1), pf(e, i + 2)]
}

/// The transform of a 124 chain starting at `ptr` (0 = identity).
pub fn xf_of(g: &Iges, ptr: i64, depth: u32) -> Xf {
    if ptr <= 0 || depth > MAX_DEPTH {
        return Xf::ID;
    }
    let Some(e) = g.get(ptr).filter(|e| e.etype == 124) else {
        return Xf::ID;
    };
    let x = Xf {
        m: [
            [pf(e, 0), pf(e, 1), pf(e, 2)],
            [pf(e, 4), pf(e, 5), pf(e, 6)],
            [pf(e, 8), pf(e, 9), pf(e, 10)],
        ],
        t: [pf(e, 3), pf(e, 7), pf(e, 11)],
    };
    xf_of(g, e.transform, depth + 1).then_inner(&x)
}

// ---------------------------------------------------------------- B-splines

fn find_span(n: usize, p: usize, u: f64, k: &[f64]) -> usize {
    if u >= k[n + 1] {
        // Last non-degenerate span.
        let mut s = n;
        while s > p && k[s] >= k[n + 1] {
            s -= 1;
        }
        return s;
    }
    if u <= k[p] {
        let mut s = p;
        while s < n && k[s + 1] <= k[p] {
            s += 1;
        }
        return s;
    }
    let (mut lo, mut hi) = (p, n + 1);
    let mut mid = (lo + hi) / 2;
    while u < k[mid] || u >= k[mid + 1] {
        if u < k[mid] {
            hi = mid
        } else {
            lo = mid
        }
        mid = (lo + hi) / 2;
        if hi - lo <= 1 {
            mid = lo;
            break;
        }
    }
    mid
}

fn basis(span: usize, u: f64, p: usize, k: &[f64], out: &mut Vec<f64>) {
    out.clear();
    out.resize(p + 1, 0.0);
    out[0] = 1.0;
    let mut left = vec![0.0; p + 1];
    let mut right = vec![0.0; p + 1];
    for j in 1..=p {
        left[j] = u - k[span + 1 - j];
        right[j] = k[span + j] - u;
        let mut saved = 0.0;
        for r in 0..j {
            let den = right[r + 1] + left[j - r];
            let tmp = if den.abs() > 1e-300 {
                out[r] / den
            } else {
                0.0
            };
            out[r] = saved + right[r + 1] * tmp;
            saved = left[j - r] * tmp;
        }
        out[j] = saved;
    }
}

/// A (rational) B-spline curve.
pub struct Nurbs {
    p: usize,
    knots: Vec<f64>,
    w: Vec<f64>,
    ctrl: Vec<V3>,
    t0: f64,
    t1: f64,
}

impl Nurbs {
    fn from_126(e: &Entity) -> Option<Nurbs> {
        let k = usize::try_from(pi(e, 0)).ok()?;
        let m = usize::try_from(pi(e, 1)).ok()?;
        if m == 0 || k + 1 < m + 1 || k > 1_000_000 {
            return None;
        }
        let nk = k + m + 2;
        let a = 6;
        let b = a + nk;
        let c = b + k + 1;
        let d = c + 3 * (k + 1);
        if e.params.len() < d + 2 {
            return None;
        }
        let knots: Vec<f64> = (a..b).map(|i| pf(e, i)).collect();
        let w: Vec<f64> = (b..c).map(|i| pf(e, i)).collect();
        let ctrl: Vec<V3> = (0..=k).map(|i| pv(e, c + 3 * i)).collect();
        let (mut t0, mut t1) = (pf(e, d), pf(e, d + 1));
        if t1 <= t0 {
            (t0, t1) = (knots[m], knots[k + 1]);
        }
        Some(Nurbs {
            p: m,
            knots,
            w,
            ctrl,
            t0,
            t1,
        })
    }

    fn eval(&self, t: f64) -> V3 {
        let n = self.ctrl.len() - 1;
        let span = find_span(n, self.p, t, &self.knots);
        let mut nb = Vec::new();
        basis(span, t, self.p, &self.knots, &mut nb);
        let mut acc = [0.0; 3];
        let mut ws = 0.0;
        for (j, b) in nb.iter().enumerate() {
            let i = span - self.p + j;
            let w = self.w.get(i).copied().filter(|w| *w > 0.0).unwrap_or(1.0) * b;
            acc = add(acc, mul(self.ctrl[i], w));
            ws += w;
        }
        if ws.abs() > 1e-300 {
            mul(acc, 1.0 / ws)
        } else {
            self.ctrl[span.min(n)]
        }
    }

    fn sample(&self) -> Vec<V3> {
        let mut br: Vec<f64> = vec![self.t0];
        for &k in &self.knots {
            if k > self.t0 + 1e-12
                && k < self.t1 - 1e-12
                && br.last().is_none_or(|l| k > *l + 1e-12)
            {
                br.push(k);
            }
        }
        br.push(self.t1);
        let spans = br.len() - 1;
        let per = if self.p == 1 {
            1
        } else {
            (160 / spans.max(1)).clamp(4, 32)
        };
        let per = per.min((4000 / spans.max(1)).max(1));
        let mut out = Vec::with_capacity(spans * per + 1);
        for s in 0..spans {
            for j in 0..per {
                let t = br[s] + (br[s + 1] - br[s]) * j as f64 / per as f64;
                out.push(self.eval(t));
            }
        }
        out.push(self.eval(self.t1));
        out
    }
}

/// A (rational) B-spline surface (128).
pub struct NurbsSurf {
    pu: usize,
    pv: usize,
    ku: Vec<f64>,
    kv: Vec<f64>,
    nu: usize,
    nv: usize,
    w: Vec<f64>,
    ctrl: Vec<V3>,
    dom: [f64; 4],
}

impl NurbsSurf {
    fn from_128(e: &Entity) -> Option<NurbsSurf> {
        let k1 = usize::try_from(pi(e, 0)).ok()?;
        let k2 = usize::try_from(pi(e, 1)).ok()?;
        let m1 = usize::try_from(pi(e, 2)).ok()?;
        let m2 = usize::try_from(pi(e, 3)).ok()?;
        if m1 == 0 || m2 == 0 || k1 < m1 || k2 < m2 || (k1 + 1) * (k2 + 1) > 4_000_000 {
            return None;
        }
        let (nu, nv) = (k1 + 1, k2 + 1);
        let a = 9;
        let b = a + k1 + m1 + 2;
        let c = b + k2 + m2 + 2;
        let d = c + nu * nv;
        let f = d + 3 * nu * nv;
        if e.params.len() < f + 4 {
            return None;
        }
        let ku: Vec<f64> = (a..b).map(|i| pf(e, i)).collect();
        let kv: Vec<f64> = (b..c).map(|i| pf(e, i)).collect();
        let w: Vec<f64> = (c..d).map(|i| pf(e, i)).collect();
        let ctrl: Vec<V3> = (0..nu * nv).map(|i| pv(e, d + 3 * i)).collect();
        let mut dom = [pf(e, f), pf(e, f + 1), pf(e, f + 2), pf(e, f + 3)];
        if dom[1] <= dom[0] {
            dom[0] = ku[m1];
            dom[1] = ku[k1 + 1];
        }
        if dom[3] <= dom[2] {
            dom[2] = kv[m2];
            dom[3] = kv[k2 + 1];
        }
        Some(NurbsSurf {
            pu: m1,
            pv: m2,
            ku,
            kv,
            nu,
            nv,
            w,
            ctrl,
            dom,
        })
    }

    fn eval(&self, u: f64, v: f64) -> V3 {
        let su = find_span(self.nu - 1, self.pu, u, &self.ku);
        let sv = find_span(self.nv - 1, self.pv, v, &self.kv);
        let (mut bu, mut bv) = (Vec::new(), Vec::new());
        basis(su, u, self.pu, &self.ku, &mut bu);
        basis(sv, v, self.pv, &self.kv, &mut bv);
        let mut acc = [0.0; 3];
        let mut ws = 0.0;
        for (jv, b2) in bv.iter().enumerate() {
            let iv = sv - self.pv + jv;
            for (ju, b1) in bu.iter().enumerate() {
                let iu = su - self.pu + ju;
                let idx = iu + iv * self.nu;
                let w = self.w.get(idx).copied().filter(|w| *w > 0.0).unwrap_or(1.0) * b1 * b2;
                acc = add(acc, mul(self.ctrl[idx], w));
                ws += w;
            }
        }
        if ws.abs() > 1e-300 {
            mul(acc, 1.0 / ws)
        } else {
            self.ctrl[0]
        }
    }

    fn spans(k: &[f64], lo: f64, hi: f64) -> usize {
        let mut n = 0;
        let mut last = f64::NEG_INFINITY;
        for &x in k {
            if x > lo + 1e-12 && x < hi - 1e-12 && x > last + 1e-12 {
                n += 1;
                last = x;
            }
        }
        n + 1
    }
}

/// A parametric surface in the units of its defining space (before the owning entity's transform).
pub enum Surf {
    Nurbs(NurbsSurf),
    /// Bilinear patch net over [0,1]² (ruled surfaces, revolutions, tabulated cylinders). `map` is the IGES
    /// parameter box [u0, u1, v0, v1] that maps linearly onto it, known when the generating curves are lines or
    /// arcs (whose IGES parameter is proportional to arc length), so 142 parameter-space trims apply directly.
    Grid {
        pts: Vec<V3>,
        nu: usize,
        nv: usize,
        map: Option<[f64; 4]>,
    },
    /// Plane `o + u·e1 + v·e2`; the domain comes from its trimming loops.
    Plane {
        o: V3,
        e1: V3,
        e2: V3,
    },
    /// Cylinder (192): angle u in [0, 2π), height v along the axis.
    Cyl {
        o: V3,
        ax: V3,
        x: V3,
        y: V3,
        r: f64,
    },
    /// Sphere (196): u longitude [0, 2π), v latitude [-π/2, π/2].
    Sphere {
        o: V3,
        ax: V3,
        x: V3,
        y: V3,
        r: f64,
    },
}

impl Surf {
    pub fn eval(&self, u: f64, v: f64) -> V3 {
        match self {
            Surf::Nurbs(s) => s.eval(u, v),
            Surf::Grid { pts, nu, nv, .. } => {
                let fu = (u.clamp(0.0, 1.0) * (*nu - 1) as f64).min((*nu - 1) as f64);
                let fv = (v.clamp(0.0, 1.0) * (*nv - 1) as f64).min((*nv - 1) as f64);
                let (i, j) = ((fu as usize).min(nu - 2), (fv as usize).min(nv - 2));
                let (a, b) = (fu - i as f64, fv - j as f64);
                let p = |i: usize, j: usize| pts[i + j * nu];
                let p0 = add(mul(p(i, j), 1.0 - a), mul(p(i + 1, j), a));
                let p1 = add(mul(p(i, j + 1), 1.0 - a), mul(p(i + 1, j + 1), a));
                add(mul(p0, 1.0 - b), mul(p1, b))
            }
            Surf::Plane { o, e1, e2 } => add(*o, add(mul(*e1, u), mul(*e2, v))),
            Surf::Cyl { o, ax, x, y, r } => add(
                add(*o, mul(*ax, v)),
                add(mul(*x, r * u.cos()), mul(*y, r * u.sin())),
            ),
            Surf::Sphere { o, ax, x, y, r } => {
                let c = v.cos();
                add(
                    *o,
                    add(
                        mul(*ax, r * v.sin()),
                        add(mul(*x, r * c * u.cos()), mul(*y, r * c * u.sin())),
                    ),
                )
            }
        }
    }

    /// IGES parameter-space point → this surface's parameters.
    pub fn iges_uv_to_local(&self, p: [f64; 2]) -> [f64; 2] {
        match self {
            Surf::Grid { map: Some(m), .. } => {
                [(p[0] - m[0]) / (m[1] - m[0]), (p[1] - m[2]) / (m[3] - m[2])]
            }
            _ => p,
        }
    }

    /// Natural parameter domain [u0, u1, v0, v1]; None for unbounded surfaces (planes, cylinder heights).
    fn domain(&self) -> Option<[f64; 4]> {
        match self {
            Surf::Nurbs(s) => Some(s.dom),
            Surf::Grid { .. } => Some([0.0, 1.0, 0.0, 1.0]),
            Surf::Plane { .. } | Surf::Cyl { .. } => None,
            Surf::Sphere { .. } => Some([
                0.0,
                TAU,
                -std::f64::consts::FRAC_PI_2,
                std::f64::consts::FRAC_PI_2,
            ]),
        }
    }

    fn grid_res(&self, dom: &[f64; 4]) -> (usize, usize) {
        match self {
            Surf::Nurbs(s) => {
                let n = |spans: usize, p: usize| {
                    if p > 1 {
                        (spans * 8).clamp(20, 48)
                    } else {
                        spans.clamp(1, 48)
                    }
                };
                let a = n(NurbsSurf::spans(&s.ku, dom[0], dom[1]), s.pu);
                let b = n(NurbsSurf::spans(&s.kv, dom[2], dom[3]), s.pv);
                (a, b)
            }
            Surf::Grid { nu, nv, .. } => ((nu - 1).clamp(1, 48), (nv - 1).clamp(1, 48)),
            Surf::Plane { .. } => (1, 1),
            Surf::Cyl { .. } => (48, 1),
            Surf::Sphere { .. } => (48, 24),
        }
    }

    /// Closest-point inversion `p ↦ (u, v)`.
    fn project(&self, p: V3, dom: &[f64; 4], samples: &[(f64, f64, V3)]) -> [f64; 2] {
        match self {
            Surf::Plane { o, e1, e2 } => {
                let d = sub(p, *o);
                return [dot(d, *e1), dot(d, *e2)];
            }
            Surf::Cyl { o, ax, x, y, .. } => {
                let d = sub(p, *o);
                let mut a = dot(d, *y).atan2(dot(d, *x));
                if a < 0.0 {
                    a += TAU;
                }
                return [a, dot(d, *ax)];
            }
            _ => {}
        }
        let mut best = (dom[0], dom[2]);
        let mut bd = f64::INFINITY;
        for &(u, v, q) in samples {
            let d = dist(p, q);
            if d < bd {
                bd = d;
                best = (u, v);
            }
        }
        let (mut u, mut v) = best;
        let hu = (dom[1] - dom[0]) * 1e-4;
        let hv = (dom[3] - dom[2]) * 1e-4;
        for _ in 0..8 {
            let s = self.eval(u, v);
            let f = sub(s, p);
            if norm(f) < 1e-12 {
                break;
            }
            let su = mul(
                sub(
                    self.eval((u + hu).min(dom[1]), v),
                    self.eval((u - hu).max(dom[0]), v),
                ),
                0.5 / hu,
            );
            let sv = mul(
                sub(
                    self.eval(u, (v + hv).min(dom[3])),
                    self.eval(u, (v - hv).max(dom[2])),
                ),
                0.5 / hv,
            );
            let (a, b, c) = (dot(su, su), dot(su, sv), dot(sv, sv));
            let (r1, r2) = (-dot(su, f), -dot(sv, f));
            let det = a * c - b * b;
            if det.abs() < 1e-300 {
                break;
            }
            let du = (r1 * c - r2 * b) / det;
            let dv = (a * r2 - b * r1) / det;
            u = (u + du).clamp(dom[0], dom[1]);
            v = (v + dv).clamp(dom[2], dom[3]);
            if du.abs() < hu * 1e-3 && dv.abs() < hv * 1e-3 {
                break;
            }
        }
        [u, v]
    }
}

// ---------------------------------------------------------------- the evaluator

/// Geometry evaluator over one parsed file.
pub struct Geo<'a> {
    pub g: &'a Iges,
    /// Entities that could not be evaluated, with the reason.
    pub problems: Vec<(u32, String)>,
    /// Faces/trimmed surfaces drawn untrimmed because their boundaries could not be mapped to UV.
    pub untrimmed: usize,
}

impl<'a> Geo<'a> {
    pub fn new(g: &'a Iges) -> Self {
        Geo {
            g,
            problems: Vec::new(),
            untrimmed: 0,
        }
    }

    fn problem(&mut self, de: u32, why: impl Into<String>) {
        if self.problems.len() < 2000 {
            self.problems.push((de, why.into()));
        }
    }

    /// Polyline of curve entity `de` in its parent's space (its own transform applied).
    pub fn curve(&mut self, de: i64, depth: u32) -> Option<Vec<V3>> {
        if depth > MAX_DEPTH {
            return None;
        }
        let g = self.g;
        let e = g.get(de)?;
        let pts = match e.etype {
            100 => {
                let zt = pf(e, 0);
                let c = [pf(e, 1), pf(e, 2)];
                let s = [pf(e, 3), pf(e, 4)];
                let en = [pf(e, 5), pf(e, 6)];
                let r = (s[0] - c[0]).hypot(s[1] - c[1]);
                let a0 = (s[1] - c[1]).atan2(s[0] - c[0]);
                let mut a1 = (en[1] - c[1]).atan2(en[0] - c[0]);
                while a1 <= a0 + 1e-9 {
                    a1 += TAU;
                }
                let n = (((a1 - a0) / TAU * 96.0).ceil() as usize).clamp(4, 200);
                (0..=n)
                    .map(|i| {
                        let a = a0 + (a1 - a0) * i as f64 / n as f64;
                        [c[0] + r * a.cos(), c[1] + r * a.sin(), zt]
                    })
                    .collect()
            }
            102 => {
                let n = pi(e, 0).max(0) as usize;
                let mut out: Vec<V3> = Vec::new();
                for k in 0..n.min(e.params.len()) {
                    if let Some(c) = self.curve(pi(e, 1 + k), depth + 1) {
                        append(&mut out, c);
                    }
                }
                out
            }
            104 => conic(e)?,
            106 => {
                if e.form < 11 {
                    return None;
                }
                copious(e)
            }
            110 => vec![pv(e, 0), pv(e, 3)],
            112 => spline112(e)?,
            126 => match Nurbs::from_126(e) {
                Some(n) => n.sample(),
                None => {
                    self.problem(e.de, "malformed 126 B-spline curve");
                    return None;
                }
            },
            130 => self.curve(pi(e, 0), depth + 1)?,
            142 => {
                let c = pi(e, 3);
                if c > 0
                    && let Some(p) = self.curve(c, depth + 1)
                {
                    p
                } else {
                    let uv = self.curve(pi(e, 2), depth + 1)?;
                    let s = self.surface(pi(e, 1), depth + 1)?;
                    let x = xf_of(g, g.get(pi(e, 1))?.transform, 0);
                    uv.iter()
                        .map(|q| s.iges_uv_to_local([q[0], q[1]]))
                        .map(|q| x.apply(s.eval(q[0], q[1])))
                        .collect()
                }
            }
            _ => return None,
        };
        if pts.len() < 2 {
            return None;
        }
        Some(self.own(e, pts))
    }

    fn own(&self, e: &Entity, pts: Vec<V3>) -> Vec<V3> {
        let x = xf_of(self.g, e.transform, 0);
        if x.is_id() {
            pts
        } else {
            pts.into_iter().map(|p| x.apply(p)).collect()
        }
    }

    /// The parametric surface of `de` in its own defining space (no transform applied).
    pub fn surface(&mut self, de: i64, depth: u32) -> Option<Surf> {
        let g = self.g;
        let e = g.get(de)?;
        Some(match e.etype {
            128 => match NurbsSurf::from_128(e) {
                Some(s) => Surf::Nurbs(s),
                None => {
                    self.problem(e.de, "malformed 128 B-spline surface");
                    return None;
                }
            },
            118 => {
                let a = self.curve(pi(e, 0), depth + 1)?;
                let mut b = self.curve(pi(e, 1), depth + 1)?;
                if pi(e, 2) == 1 {
                    b.reverse();
                }
                let n = a.len().max(b.len()).clamp(2, 200);
                let (a, b) = (resample(&a, n), resample(&b, n));
                let mut pts = a;
                pts.extend(b);
                let lines = [0, 1]
                    .iter()
                    .all(|&i| g.get(pi(e, i)).is_some_and(|c| c.etype == 110));
                Surf::Grid {
                    pts,
                    nu: n,
                    nv: 2,
                    map: (lines && pi(e, 2) == 0).then_some([0.0, 1.0, 0.0, 1.0]),
                }
            }
            120 => {
                let axis = g.get(pi(e, 0)).filter(|l| l.etype == 110)?;
                let ax0 = xf_of(g, axis.transform, 0).apply(pv(axis, 0));
                let ax1 = xf_of(g, axis.transform, 0).apply(pv(axis, 3));
                let dir = unit(sub(ax1, ax0))?;
                let genr = resample(&self.curve(pi(e, 1), depth + 1)?, 0);
                let (sa, ta) = (pf(e, 2), pf(e, 3));
                let m = (((ta - sa).abs() / TAU * 64.0).ceil() as usize).clamp(4, 96);
                let nu = genr.len();
                let mut pts = Vec::with_capacity(nu * (m + 1));
                for j in 0..=m {
                    let ang = sa + (ta - sa) * j as f64 / m as f64;
                    let (s, c) = ang.sin_cos();
                    for &p in &genr {
                        let d = sub(p, ax0);
                        let r = add(
                            add(mul(d, c), mul(cross(dir, d), s)),
                            mul(dir, dot(dir, d) * (1.0 - c)),
                        );
                        pts.push(add(ax0, r));
                    }
                }
                let map = param_range(g, pi(e, 1))
                    .filter(|(a, b)| b > a && ta != sa)
                    .map(|(a, b)| [a, b, sa, ta]);
                Surf::Grid {
                    pts,
                    nu,
                    nv: m + 1,
                    map,
                }
            }
            122 => {
                let d = self.curve(pi(e, 0), depth + 1)?;
                let off = sub(pv(e, 1), d[0]);
                let nu = d.len();
                let mut pts = d.clone();
                pts.extend(d.iter().map(|p| add(*p, off)));
                let map = param_range(g, pi(e, 0))
                    .filter(|(a, b)| b > a)
                    .map(|(a, b)| [a, b, 0.0, 1.0]);
                Surf::Grid {
                    pts,
                    nu,
                    nv: 2,
                    map,
                }
            }
            108 | 190 => {
                let (o, n, refd) = if e.etype == 108 {
                    let n = [pf(e, 0), pf(e, 1), pf(e, 2)];
                    let l2 = dot(n, n);
                    if l2 < 1e-300 {
                        return None;
                    }
                    (mul(n, pf(e, 3) / l2), n, None)
                } else {
                    let p = g.get(pi(e, 0)).filter(|p| p.etype == 116)?;
                    let nd = g.get(pi(e, 1)).filter(|p| p.etype == 123)?;
                    let rd = g.get(pi(e, 2)).filter(|p| p.etype == 123).map(|r| pv(r, 0));
                    (pv(p, 0), pv(nd, 0), rd)
                };
                let n = unit(n)?;
                let (e1, e2) = frame(n, refd);
                Surf::Plane { o, e1, e2 }
            }
            192 | 196 => {
                let p = g.get(pi(e, 0)).filter(|p| p.etype == 116)?;
                let a = g.get(pi(e, 1)).filter(|p| p.etype == 123)?;
                let r = pf(e, 2);
                let rd = g.get(pi(e, 3)).filter(|p| p.etype == 123).map(|r| pv(r, 0));
                let ax = unit(pv(a, 0))?;
                let (x, y) = frame(ax, rd);
                if e.etype == 192 {
                    Surf::Cyl {
                        o: pv(p, 0),
                        ax,
                        x,
                        y,
                        r,
                    }
                } else {
                    Surf::Sphere {
                        o: pv(p, 0),
                        ax,
                        x,
                        y,
                        r,
                    }
                }
            }
            t => {
                self.problem(e.de, format!("surface type {t} not tessellated"));
                return None;
            }
        })
    }

    /// Tessellate a surface entity (untrimmed) into (positions, indices) in its parent's space.
    pub fn plain_surface(&mut self, de: i64) -> Option<(Vec<V3>, Vec<u32>)> {
        let e = self.g.get(de)?;
        if e.etype == 108 {
            if e.form == 0 || pi(e, 4) <= 0 {
                return None;
            }
            let s = self.surface(de, 0)?;
            let bound = self.curve(pi(e, 4), 1)?;
            return self.trimmed(&s, e, vec![UvLoop::Model(bound)], false);
        }
        let s = self.surface(de, 0)?;
        self.trimmed(&s, e, Vec::new(), true)
    }

    /// Tessellate 144 (trimmed), 143 (bounded) or 510 (face) in its parent's space.
    pub fn trimmed_entity(&mut self, de: i64, depth: u32) -> Option<(Vec<V3>, Vec<u32>)> {
        let g = self.g;
        let e = g.get(de)?;
        let (sde, loops, outer_is_domain) = match e.etype {
            144 => {
                let sde = pi(e, 0);
                let n1 = pi(e, 1);
                let n2 = pi(e, 2).max(0) as usize;
                let mut loops = Vec::new();
                if n1 != 0 && pi(e, 3) > 0 {
                    loops.push(self.loop_142(pi(e, 3), sde, depth));
                }
                for k in 0..n2.min(e.params.len()) {
                    loops.push(self.loop_142(pi(e, 4 + k), sde, depth));
                }
                (sde, loops, n1 == 0)
            }
            143 => {
                let sde = pi(e, 1);
                let n = pi(e, 2).max(0) as usize;
                let mut loops = Vec::new();
                for k in 0..n.min(e.params.len()) {
                    if let Some(b) = g.get(pi(e, 3 + k)).filter(|b| b.etype == 141) {
                        loops.push(self.loop_141(b, depth));
                    }
                }
                (sde, loops, false)
            }
            510 => {
                let sde = pi(e, 0);
                let n = pi(e, 1).max(0) as usize;
                let of = pi(e, 2);
                let mut loops = Vec::new();
                for k in 0..n.min(e.params.len()) {
                    if let Some(l) = g.get(pi(e, 3 + k)).filter(|l| l.etype == 508) {
                        loops.push(self.loop_508(l, depth));
                    }
                }
                (sde, loops, of == 0)
            }
            _ => return None,
        };
        let se = g.get(sde)?;
        let surf = self.surface(sde, depth + 1)?;
        let loops: Vec<UvLoop> = loops.into_iter().flatten().collect();
        let (pts, idx) = self.trimmed(&surf, se, loops, outer_is_domain)?;
        Some((self.own(e, pts), idx))
    }

    /// 142 curve-on-surface → loop: the parameter-space curve when the surface is a B-spline, else the model curve.
    fn loop_142(&mut self, de: i64, sde: i64, depth: u32) -> Option<UvLoop> {
        let e = self.g.get(de).filter(|e| e.etype == 142)?;
        let uv_ok = iges_uv_ok(self.g, sde);
        let b = pi(e, 2);
        if uv_ok
            && b > 0
            && pi(e, 4) != 2
            && let Some(uv) = self.curve(b, depth + 1)
        {
            return Some(UvLoop::Param(
                uv.into_iter().map(|p| [p[0], p[1]]).collect(),
            ));
        }
        let c = pi(e, 3);
        let m = if c > 0 {
            self.curve(c, depth + 1)
        } else {
            None
        };
        match m {
            Some(m) => Some(UvLoop::Model(self.own(e, m))),
            None => {
                let uv = self.curve(b, depth + 1)?;
                Some(UvLoop::Param(
                    uv.into_iter().map(|p| [p[0], p[1]]).collect(),
                ))
            }
        }
    }

    fn loop_141(&mut self, b: &Entity, depth: u32) -> Option<UvLoop> {
        let n = pi(b, 3).max(0) as usize;
        let surf_is_nurbs = iges_uv_ok(self.g, pi(b, 2));
        let use_param = pi(b, 0) == 1 && pi(b, 1) != 2 && surf_is_nurbs;
        let mut i = 4;
        let mut model: Vec<V3> = Vec::new();
        let mut param: Vec<V3> = Vec::new();
        for _ in 0..n {
            let crv = pi(b, i);
            let sense = pi(b, i + 1);
            let k = pi(b, i + 2).max(0) as usize;
            if let Some(mut c) = self.curve(crv, depth + 1) {
                if sense == 2 {
                    c.reverse();
                }
                append(&mut model, c);
            }
            for j in 0..k {
                if let Some(mut c) = self.curve(pi(b, i + 3 + j), depth + 1) {
                    if sense == 2 {
                        c.reverse();
                    }
                    append(&mut param, c);
                }
            }
            i += 3 + k;
            if i > b.params.len() {
                break;
            }
        }
        if use_param && param.len() >= 3 {
            Some(UvLoop::Param(
                param.into_iter().map(|p| [p[0], p[1]]).collect(),
            ))
        } else if model.len() >= 3 {
            Some(UvLoop::Model(model))
        } else {
            None
        }
    }

    fn loop_508(&mut self, l: &Entity, depth: u32) -> Option<UvLoop> {
        let g = self.g;
        let n = pi(l, 0).max(0) as usize;
        let mut i = 1;
        let mut model: Vec<V3> = Vec::new();
        for _ in 0..n {
            let typ = pi(l, i);
            let list = pi(l, i + 1);
            let ndx = pi(l, i + 2).max(1) as usize;
            let of = pi(l, i + 3);
            let k = pi(l, i + 4).max(0) as usize;
            i += 5 + 2 * k;
            let Some(le) = g.get(list) else { continue };
            if typ == 0 && le.etype == 504 {
                let base = 1 + 5 * (ndx - 1);
                let crv = pi(le, base);
                if let Some(mut c) = self.curve(crv, depth + 1) {
                    if of == 0 {
                        c.reverse();
                    }
                    append(&mut model, c);
                }
            } else if typ == 1 && le.etype == 502 {
                model.push(pv(le, 1 + 3 * (ndx - 1)));
            }
            if i > l.params.len() {
                break;
            }
        }
        (model.len() >= 2).then_some(UvLoop::Model(model))
    }

    /// Tessellate `surf` (owned by `se`, whose transform is applied) trimmed by `loops`.
    fn trimmed(
        &mut self,
        surf: &Surf,
        se: &Entity,
        loops: Vec<UvLoop>,
        outer_is_domain: bool,
    ) -> Option<(Vec<V3>, Vec<u32>)> {
        let sx = xf_of(self.g, se.transform, 0);
        let inv = invert(&sx);
        // Natural domain, or the loops' UV extent for unbounded surfaces.
        let nat = surf.domain();
        let probe_dom = nat.unwrap_or([-1e300, 1e300, -1e300, 1e300]);
        let samples: Vec<(f64, f64, V3)> = match nat {
            Some(d) => {
                let n = 24;
                let mut s = Vec::with_capacity((n + 1) * (n + 1));
                for j in 0..=n {
                    for i in 0..=n {
                        let u = d[0] + (d[1] - d[0]) * i as f64 / n as f64;
                        let v = d[2] + (d[3] - d[2]) * j as f64 / n as f64;
                        s.push((u, v, surf.eval(u, v)));
                    }
                }
                s
            }
            None => Vec::new(),
        };
        let mut uv_loops: Vec<Vec<[f64; 2]>> = Vec::new();
        for l in loops {
            let mut uv = match l {
                UvLoop::Param(p) => p.into_iter().map(|q| surf.iges_uv_to_local(q)).collect(),
                UvLoop::Model(m) => {
                    let m: Vec<V3> = match &inv {
                        Some(iv) => m.into_iter().map(|p| iv.apply(p)).collect(),
                        None => m,
                    };
                    let uv: Vec<[f64; 2]> = m
                        .iter()
                        .map(|p| surf.project(*p, &probe_dom, &samples))
                        .collect();
                    if let Some(d) = nat {
                        unwrap_seams(surf, uv, &d)
                    } else if matches!(surf, Surf::Cyl { .. }) {
                        unwrap_angle(uv)
                    } else {
                        uv
                    }
                }
            };
            uv.dedup_by(|a, b| (a[0] - b[0]).abs() < 1e-12 && (a[1] - b[1]).abs() < 1e-12);
            if uv.len() >= 3 {
                uv_loops.push(uv);
            }
        }
        let mut dom = match nat {
            Some(d) => d,
            None => {
                let mut d = [
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                ];
                for p in uv_loops.iter().flatten() {
                    d[0] = d[0].min(p[0]);
                    d[1] = d[1].max(p[0]);
                    d[2] = d[2].min(p[1]);
                    d[3] = d[3].max(p[1]);
                }
                if !d[0].is_finite() {
                    self.problem(se.de, "unbounded surface without usable trimming loops");
                    return None;
                }
                d
            }
        };
        if matches!(surf, Surf::Cyl { .. }) && outer_is_domain {
            dom[0] = 0.0;
            dom[1] = TAU;
        }
        let want_outer = outer_is_domain || uv_loops.is_empty();
        let res = surf.grid_res(&dom);
        let tri = triangulate(surf, &dom, &uv_loops, want_outer, res);
        let (pts, idx) = match tri {
            Some(t) if !t.1.is_empty() => t,
            _ => {
                if nat.is_none() {
                    self.problem(se.de, "trimming loops did not triangulate");
                    return None;
                }
                self.untrimmed += 1;
                triangulate(surf, &dom, &[], true, res)?
            }
        };
        let pts = if sx.is_id() {
            pts
        } else {
            pts.into_iter().map(|p| sx.apply(p)).collect()
        };
        Some((pts, idx))
    }

    /// Bounding sample points of a surface-like entity without tessellating (control nets, vertices, loops).
    pub fn cheap_points(&mut self, de: i64, depth: u32) -> Vec<V3> {
        let g = self.g;
        let Some(e) = g.get(de) else {
            return Vec::new();
        };
        if depth > MAX_DEPTH {
            return Vec::new();
        }
        let pts: Vec<V3> = match e.etype {
            128 => match NurbsSurf::from_128(e) {
                Some(s) => s.ctrl,
                None => Vec::new(),
            },
            118 | 120 | 122 | 192 | 196 => match self.surface(de, depth) {
                Some(Surf::Grid { pts, .. }) => pts,
                Some(s @ Surf::Sphere { .. }) => (0..8)
                    .flat_map(|i| (0..5).map(move |j| (i, j)))
                    .map(|(i, j)| {
                        s.eval(
                            i as f64 / 8.0 * TAU,
                            (j as f64 / 4.0 - 0.5) * std::f64::consts::PI,
                        )
                    })
                    .collect(),
                _ => Vec::new(),
            },
            144 => {
                let mut v = self.cheap_points(pi(e, 0), depth + 1);
                if pi(e, 1) != 0
                    && let Some(UvLoop::Model(m)) = self.loop_142(pi(e, 3), pi(e, 0), depth)
                {
                    v = m;
                }
                v
            }
            143 => self.cheap_points(pi(e, 1), depth + 1),
            108 => self.curve(pi(e, 4), depth + 1).unwrap_or_default(),
            186 => {
                let mut v = Vec::new();
                for s in shell_ptrs(e) {
                    v.extend(self.cheap_points(s, depth + 1));
                }
                v
            }
            514 => {
                let n = pi(e, 0).max(0) as usize;
                let mut v = Vec::new();
                for k in 0..n.min(e.params.len()) {
                    v.extend(self.cheap_points(pi(e, 1 + 2 * k), depth + 1));
                }
                v
            }
            510 => {
                let mut v = Vec::new();
                if let Some(l) = g.get(pi(e, 3)).filter(|l| l.etype == 508)
                    && let Some(UvLoop::Model(m)) = self.loop_508(l, depth)
                {
                    v = m;
                }
                if v.is_empty() {
                    v = self.cheap_points(pi(e, 0), depth + 1);
                }
                v
            }
            _ => Vec::new(),
        };
        self.own(e, pts)
    }
}

/// IGES parameter range of a line (0..1) or circular arc (start..end angle); other curves are not
/// parameterised proportionally to arc length.
fn param_range(g: &Iges, de: i64) -> Option<(f64, f64)> {
    let e = g.get(de)?;
    match e.etype {
        110 => Some((0.0, 1.0)),
        100 => {
            let a0 = (pf(e, 4) - pf(e, 2)).atan2(pf(e, 3) - pf(e, 1));
            let mut a1 = (pf(e, 6) - pf(e, 2)).atan2(pf(e, 5) - pf(e, 1));
            while a1 <= a0 + 1e-9 {
                a1 += TAU;
            }
            Some((a0, a1))
        }
        _ => None,
    }
}

/// Whether parameter-space (BPTR) trimming curves on surface `sde` can be used directly.
fn iges_uv_ok(g: &Iges, sde: i64) -> bool {
    let Some(s) = g.get(sde) else { return false };
    match s.etype {
        128 => true,
        120 => param_range(g, pi(s, 1)).is_some(),
        122 => param_range(g, pi(s, 0)).is_some(),
        118 => {
            pi(s, 2) == 0
                && [0, 1]
                    .iter()
                    .all(|&i| g.get(pi(s, i)).is_some_and(|c| c.etype == 110))
        }
        _ => false,
    }
}

/// Shell DE pointers of a 186 (outer shell and voids).
pub fn shell_ptrs(e: &Entity) -> Vec<i64> {
    let mut v = vec![pi(e, 0)];
    let n = pi(e, 2).max(0) as usize;
    for k in 0..n.min(e.params.len()) {
        v.push(pi(e, 3 + 2 * k));
    }
    v
}

/// Face pointers of a 514 shell.
pub fn face_ptrs(e: &Entity) -> Vec<i64> {
    let n = pi(e, 0).max(0) as usize;
    (0..n.min(e.params.len()))
        .map(|k| pi(e, 1 + 2 * k))
        .collect()
}

/// Trimming boundary: parameter-space polygon, or model-space polyline to be projected.
pub enum UvLoop {
    Param(Vec<[f64; 2]>),
    Model(Vec<V3>),
}

fn invert(x: &Xf) -> Option<Xf> {
    if x.is_id() {
        return None;
    }
    let m = x.m;
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    if det.abs() < 1e-300 {
        return None;
    }
    let i = 1.0 / det;
    let inv = [
        [
            (m[1][1] * m[2][2] - m[1][2] * m[2][1]) * i,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * i,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * i,
        ],
        [
            (m[1][2] * m[2][0] - m[1][0] * m[2][2]) * i,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * i,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * i,
        ],
        [
            (m[1][0] * m[2][1] - m[1][1] * m[2][0]) * i,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * i,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * i,
        ],
    ];
    let r = Xf {
        m: inv,
        t: [0.0; 3],
    };
    let t = r.apply(x.t);
    Some(Xf {
        m: inv,
        t: [-t[0], -t[1], -t[2]],
    })
}

fn frame(n: V3, refd: Option<V3>) -> (V3, V3) {
    let r = refd
        .and_then(|r| unit(sub(r, mul(n, dot(r, n)))))
        .unwrap_or_else(|| {
            let a = if n[0].abs() < 0.9 {
                [1.0, 0.0, 0.0]
            } else {
                [0.0, 1.0, 0.0]
            };
            unit(cross(n, a)).unwrap_or([1.0, 0.0, 0.0])
        });
    (r, cross(n, r))
}

/// On closed surfaces, points projected onto the seam may land on either side; snap them to the side of their
/// neighbours so a loop that walks along the seam stays a simple polygon.
fn unwrap_seams(surf: &Surf, mut uv: Vec<[f64; 2]>, d: &[f64; 4]) -> Vec<[f64; 2]> {
    let mid_v = (d[2] + d[3]) / 2.0;
    let mid_u = (d[0] + d[1]) / 2.0;
    let scale = {
        let a = surf.eval(d[0], mid_v);
        let b = surf.eval(mid_u, mid_v);
        dist(a, b).max(1e-12)
    };
    let closed_u = dist(surf.eval(d[0], mid_v), surf.eval(d[1], mid_v)) < 1e-6 * scale.max(1.0);
    let closed_v = dist(surf.eval(mid_u, d[2]), surf.eval(mid_u, d[3])) < 1e-6 * scale.max(1.0);
    for (axis, closed) in [(0usize, closed_u), (1, closed_v)] {
        if !closed {
            continue;
        }
        let (lo, hi) = (d[2 * axis], d[2 * axis + 1]);
        let tol = (hi - lo) * 0.02;
        let amb = |x: f64| (x - lo).abs() < tol || (hi - x).abs() < tol;
        let n = uv.len();
        // A reference side: the first unambiguous point.
        let Some(first) = (0..n).find(|&i| !amb(uv[i][axis])) else {
            continue;
        };
        let mut prev = uv[first][axis];
        for k in 0..n {
            let i = (first + k) % n;
            let x = uv[i][axis];
            if amb(x) {
                if (prev - lo).abs() < (hi - prev).abs() {
                    uv[i][axis] = lo;
                } else {
                    uv[i][axis] = hi;
                }
            } else {
                prev = x;
            }
        }
    }
    uv
}

fn unwrap_angle(mut uv: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    for i in 1..uv.len() {
        let mut a = uv[i][0];
        let p = uv[i - 1][0];
        while a - p > std::f64::consts::PI {
            a -= TAU;
        }
        while p - a > std::f64::consts::PI {
            a += TAU;
        }
        uv[i][0] = a;
    }
    uv
}

fn inside(loops: &[Vec<[f64; 2]>], p: [f64; 2]) -> bool {
    let mut c = false;
    for l in loops {
        let n = l.len();
        let mut j = n - 1;
        for i in 0..n {
            let (a, b) = (l[i], l[j]);
            if (a[1] > p[1]) != (b[1] > p[1])
                && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]
            {
                c = !c;
            }
            j = i;
        }
    }
    c
}

/// CDT of the trimmed UV region; vertices are evaluated on the surface.
fn triangulate(
    surf: &Surf,
    dom: &[f64; 4],
    loops: &[Vec<[f64; 2]>],
    with_outer: bool,
    res: (usize, usize),
) -> Option<(Vec<V3>, Vec<u32>)> {
    let (du, dv) = ((dom[1] - dom[0]).max(1e-300), (dom[3] - dom[2]).max(1e-300));
    // Scale UV by approximate 3D lengths so triangles are well shaped.
    let lu = polylen(
        &(0..=8)
            .map(|i| surf.eval(dom[0] + du * i as f64 / 8.0, dom[2] + dv * 0.5))
            .collect::<Vec<_>>(),
    );
    let lv = polylen(
        &(0..=8)
            .map(|i| surf.eval(dom[0] + du * 0.5, dom[2] + dv * i as f64 / 8.0))
            .collect::<Vec<_>>(),
    );
    let lm = lu.max(lv).max(1e-300);
    let (sx, sy) = ((lu / lm).max(0.05) / du, (lv / lm).max(0.05) / dv);
    let fwd = |p: [f64; 2]| [(p[0] - dom[0]) * sx, (p[1] - dom[2]) * sy];
    let back = |q: [f64; 2]| [q[0] / sx + dom[0], q[1] / sy + dom[2]];

    let (w, h) = (du * sx, dv * sy);
    let mut all: Vec<Vec<[f64; 2]>> = loops
        .iter()
        .map(|l| l.iter().map(|p| fwd(*p)).collect())
        .collect();
    if with_outer {
        all.insert(0, vec![[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]]);
    }
    // Roughly square cells in 3D (a degree-1 direction spanning a long distance would otherwise give slivers that
    // shade badly), at most ~64 per direction, and boundary segments no longer than a cell.
    let (mut nu, mut nv) = res;
    if res != (1, 1) {
        let (cu, cv) = (w / nu as f64, h / nv as f64);
        if cu > 1.5 * cv {
            nu = ((w / cv).ceil() as usize).max(nu).min(48);
        } else if cv > 1.5 * cu {
            nv = ((h / cu).ceil() as usize).max(nv).min(48);
        }
        let cell = (w / nu as f64).max(h / nv as f64) * 1.2;
        for l in &mut all {
            *l = densify(l, cell);
        }
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut cdt: ConstrainedDelaunayTriangulation<Point2<f64>> =
            ConstrainedDelaunayTriangulation::new();
        for l in &all {
            let mut hs = Vec::with_capacity(l.len());
            for p in l {
                if let Ok(h) = cdt.insert(Point2::new(p[0], p[1]))
                    && hs.last() != Some(&h)
                {
                    hs.push(h);
                }
            }
            if hs.len() >= 2 && hs.first() == hs.last() {
                hs.pop();
            }
            if hs.len() < 3 {
                continue;
            }
            for k in 0..hs.len() {
                let (a, b) = (hs[k], hs[(k + 1) % hs.len()]);
                if a != b {
                    cdt.add_constraint_and_split(a, b, |p| p);
                }
            }
        }
        // Interior grid points.
        for j in 1..nv {
            for i in 1..nu {
                let q = fwd([
                    dom[0] + du * i as f64 / nu as f64,
                    dom[2] + dv * j as f64 / nv as f64,
                ]);
                if inside(&all, q) {
                    let _ = cdt.insert(Point2::new(q[0], q[1]));
                }
            }
        }
        let mut map: HashMap<usize, u32> = HashMap::new();
        let mut pts = Vec::new();
        let mut idx = Vec::new();
        for f in cdt.inner_faces() {
            let ps = f.positions();
            let c = [
                (ps[0].x + ps[1].x + ps[2].x) / 3.0,
                (ps[0].y + ps[1].y + ps[2].y) / 3.0,
            ];
            if !inside(&all, c) {
                continue;
            }
            for v in f.vertices() {
                let k = v.fix().index();
                let id = *map.entry(k).or_insert_with(|| {
                    let p = v.position();
                    let uv = back([p.x, p.y]);
                    pts.push(surf.eval(uv[0], uv[1]));
                    (pts.len() - 1) as u32
                });
                idx.push(id);
            }
        }
        (pts, idx)
    }));
    result.ok()
}

/// Closed polygon with extra points so no edge is longer than `max`.
fn densify(l: &[[f64; 2]], max: f64) -> Vec<[f64; 2]> {
    if max.is_nan() || max <= 0.0 || l.len() < 2 {
        return l.to_vec();
    }
    let mut out = Vec::with_capacity(l.len() * 2);
    for i in 0..l.len() {
        let (a, b) = (l[i], l[(i + 1) % l.len()]);
        out.push(a);
        let d = (b[0] - a[0]).hypot(b[1] - a[1]);
        let k = ((d / max).ceil() as usize).min(256);
        for j in 1..k {
            let t = j as f64 / k as f64;
            out.push([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
        }
    }
    out
}

fn polylen(p: &[V3]) -> f64 {
    p.windows(2).map(|w| dist(w[0], w[1])).sum()
}

fn append(out: &mut Vec<V3>, c: Vec<V3>) {
    let skip = match (out.last(), c.first()) {
        (Some(a), Some(b)) if dist(*a, *b) < 1e-9 * (1.0 + norm(*a)) => 1,
        _ => 0,
    };
    out.extend(c.into_iter().skip(skip));
}

/// Resample a polyline to `n` points by arc length (`n == 0` keeps it, capped at 200 points).
fn resample(p: &[V3], n: usize) -> Vec<V3> {
    if n == 0 {
        if p.len() <= 200 {
            return p.to_vec();
        }
        return resample(p, 200);
    }
    let total = polylen(p);
    if total <= 0.0 || p.len() < 2 {
        return vec![p[0]; n];
    }
    let mut out = Vec::with_capacity(n);
    let mut seg = 0;
    let mut acc = 0.0;
    for k in 0..n {
        let target = total * k as f64 / (n - 1) as f64;
        while seg + 1 < p.len() - 1 && acc + dist(p[seg], p[seg + 1]) < target {
            acc += dist(p[seg], p[seg + 1]);
            seg += 1;
        }
        let l = dist(p[seg], p[seg + 1]).max(1e-300);
        let t = ((target - acc) / l).clamp(0.0, 1.0);
        out.push(add(p[seg], mul(sub(p[seg + 1], p[seg]), t)));
    }
    out
}

fn conic(e: &Entity) -> Option<Vec<V3>> {
    let (a, b, c, d, ee, f) = (pf(e, 0), pf(e, 1), pf(e, 2), pf(e, 3), pf(e, 4), pf(e, 5));
    let zt = pf(e, 6);
    let (xs, ys, xe, ye) = (pf(e, 7), pf(e, 8), pf(e, 9), pf(e, 10));
    let n = 96;
    let disc = b * b - 4.0 * a * c;
    let form = if e.form != 0 {
        e.form
    } else if disc < 0.0 {
        1
    } else if disc > 0.0 {
        2
    } else {
        3
    };
    let pts: Vec<[f64; 2]> = match form {
        1 if a * f < 0.0 && c * f < 0.0 => {
            let (ra, rb) = ((-f / a).sqrt(), (-f / c).sqrt());
            let t0 = (ys / rb).atan2(xs / ra);
            let mut t1 = (ye / rb).atan2(xe / ra);
            while t1 <= t0 + 1e-9 {
                t1 += TAU;
            }
            (0..=n)
                .map(|i| t0 + (t1 - t0) * i as f64 / n as f64)
                .map(|t| [ra * t.cos(), rb * t.sin()])
                .collect()
        }
        2 => {
            if -f / a > 0.0 && f / c > 0.0 {
                let (ra, rb) = ((-f / a).sqrt(), (f / c).sqrt());
                let s = if xs < 0.0 { -1.0 } else { 1.0 };
                let (t0, t1) = ((ys / rb).asinh(), (ye / rb).asinh());
                (0..=n)
                    .map(|i| t0 + (t1 - t0) * i as f64 / n as f64)
                    .map(|t| [s * ra * t.cosh(), rb * t.sinh()])
                    .collect()
            } else if f / a > 0.0 && -f / c > 0.0 {
                let (ra, rb) = ((f / a).sqrt(), (-f / c).sqrt());
                let s = if ys < 0.0 { -1.0 } else { 1.0 };
                let (t0, t1) = ((xs / ra).asinh(), (xe / ra).asinh());
                (0..=n)
                    .map(|i| t0 + (t1 - t0) * i as f64 / n as f64)
                    .map(|t| [ra * t.sinh(), s * rb * t.cosh()])
                    .collect()
            } else {
                vec![[xs, ys], [xe, ye]]
            }
        }
        3 if a != 0.0 && ee != 0.0 => (0..=n)
            .map(|i| xs + (xe - xs) * i as f64 / n as f64)
            .map(|x| [x, -(a * x * x + d * x + f) / ee])
            .collect(),
        3 if c != 0.0 && d != 0.0 => (0..=n)
            .map(|i| ys + (ye - ys) * i as f64 / n as f64)
            .map(|y| [-(c * y * y + ee * y + f) / d, y])
            .collect(),
        _ => vec![[xs, ys], [xe, ye]],
    };
    Some(pts.into_iter().map(|p| [p[0], p[1], zt]).collect())
}

fn copious(e: &Entity) -> Vec<V3> {
    let ip = pi(e, 0);
    let n = pi(e, 1).max(0) as usize;
    let n = n.min(e.params.len());
    match ip {
        1 => {
            let zt = pf(e, 2);
            (0..n)
                .map(|i| [pf(e, 3 + 2 * i), pf(e, 4 + 2 * i), zt])
                .collect()
        }
        2 => (0..n).map(|i| pv(e, 2 + 3 * i)).collect(),
        3 => (0..n).map(|i| pv(e, 2 + 6 * i)).collect(),
        _ => Vec::new(),
    }
}

/// Points of 116 / 106 forms 1-3.
pub fn point_set(g: &Iges, e: &Entity) -> Vec<V3> {
    let pts = match e.etype {
        116 => vec![pv(e, 0)],
        106 if e.form < 11 => copious(e),
        _ => return Vec::new(),
    };
    let x = xf_of(g, e.transform, 0);
    pts.into_iter().map(|p| x.apply(p)).collect()
}

fn spline112(e: &Entity) -> Option<Vec<V3>> {
    let n = usize::try_from(pi(e, 3)).ok()?;
    if n == 0 || e.params.len() < 4 + n + 1 + 12 * n {
        return None;
    }
    let t: Vec<f64> = (0..=n).map(|i| pf(e, 4 + i)).collect();
    let base = 5 + n;
    let mut out = Vec::new();
    for s in 0..n {
        let c = base + 12 * s;
        let h = t[s + 1] - t[s];
        let per = 12;
        for j in 0..per + usize::from(s + 1 == n) {
            let x = h * j as f64 / per as f64;
            let ev = |o: usize| {
                pf(e, c + o)
                    + x * (pf(e, c + o + 1) + x * (pf(e, c + o + 2) + x * pf(e, c + o + 3)))
            };
            out.push([ev(0), ev(4), ev(8)]);
        }
    }
    Some(out)
}

// ---------------------------------------------------------------- scene

/// Pointer params of container entities: what they reference is drawn through them, not on its own.
pub fn child_ptrs(e: &Entity) -> Vec<i64> {
    let n_at = |i: usize| pi(e, i).max(0) as usize;
    let lim = e.params.len();
    match e.etype {
        102 => (0..n_at(0).min(lim)).map(|k| pi(e, 1 + k)).collect(),
        108 => vec![pi(e, 4)],
        118 => vec![pi(e, 0), pi(e, 1)],
        120 => vec![pi(e, 0), pi(e, 1)],
        122 | 130 => vec![pi(e, 0)],
        140 => vec![pi(e, 4)],
        141 => {
            let mut v = vec![pi(e, 2)];
            let mut i = 4;
            for _ in 0..n_at(3).min(lim) {
                v.push(pi(e, i));
                let k = pi(e, i + 2).max(0) as usize;
                v.extend((0..k.min(lim)).map(|j| pi(e, i + 3 + j)));
                i += 3 + k;
            }
            v
        }
        142 => vec![pi(e, 1), pi(e, 2), pi(e, 3)],
        143 => {
            let mut v = vec![pi(e, 1)];
            v.extend((0..n_at(2).min(lim)).map(|k| pi(e, 3 + k)));
            v
        }
        144 => {
            let mut v = vec![pi(e, 0), pi(e, 3)];
            v.extend((0..n_at(2).min(lim)).map(|k| pi(e, 4 + k)));
            v
        }
        186 => shell_ptrs(e),
        514 => face_ptrs(e),
        510 => {
            let mut v = vec![pi(e, 0)];
            v.extend((0..n_at(1).min(lim)).map(|k| pi(e, 3 + k)));
            v
        }
        508 => {
            let mut v = Vec::new();
            let mut i = 1;
            for _ in 0..n_at(0).min(lim) {
                v.push(pi(e, i + 1));
                let k = pi(e, i + 4).max(0) as usize;
                v.extend((0..k.min(lim)).map(|j| pi(e, i + 6 + 2 * j)));
                i += 5 + 2 * k;
            }
            v
        }
        504 => (0..n_at(0).min(lim))
            .flat_map(|k| [pi(e, 1 + 5 * k), pi(e, 2 + 5 * k), pi(e, 4 + 5 * k)])
            .collect(),
        190 | 192 | 194 | 196 | 198 => (0..4).map(|i| pi(e, i)).collect(),
        308 => (0..n_at(2).min(lim)).map(|k| pi(e, 3 + k)).collect(),
        408 | 412 | 414 => vec![pi(e, 0)],
        _ => Vec::new(),
    }
}

/// Entities drawn at the top level: not blanked, not physically dependent, not referenced by a container.
pub fn roots(g: &Iges) -> Vec<&Entity> {
    let mut referenced: HashSet<u32> = HashSet::new();
    for e in &g.entities {
        for p in child_ptrs(e) {
            if p > 0 {
                referenced.insert(p as u32);
            }
        }
    }
    g.entities
        .iter()
        .filter(|e| {
            e.status[0] != 1
                && e.status[1] & 1 == 0
                && e.status[2] != 5
                && !referenced.contains(&e.de)
        })
        .collect()
}

pub const SURFACE_TYPES: [i32; 10] = [108, 118, 120, 122, 128, 143, 144, 186, 510, 514];
pub const CURVE_TYPES: [i32; 9] = [100, 102, 104, 106, 110, 112, 126, 130, 142];

/// Colour of an entity: DE colour number or a 314 definition.
pub fn color_rgb(g: &Iges, color: i64) -> Option<[u8; 3]> {
    Some(match color {
        1 => [0, 0, 0],
        2 => [220, 40, 40],
        3 => [40, 160, 60],
        4 => [40, 80, 220],
        5 => [230, 200, 30],
        6 => [200, 40, 200],
        7 => [30, 190, 200],
        8 => [255, 255, 255],
        c if c < 0 => {
            let e = g.get(c).filter(|e| e.etype == 314)?;
            let k = |i| (pf(e, i).clamp(0.0, 100.0) * 2.55).round() as u8;
            [k(0), k(1), k(2)]
        }
        _ => return None,
    })
}

/// (DE, type, colour, positions, triangle indices) of one drawn surface entity.
pub type SurfaceMesh = (u32, i32, Option<[u8; 3]>, Vec<V3>, Vec<u32>);
/// (DE, type, colour, polyline) of one drawn curve entity.
pub type CurvePoly = (u32, i32, Option<[u8; 3]>, Vec<V3>);

#[derive(Default)]
pub struct Scene {
    /// (DE, type, colour, positions, indices)
    pub surfaces: Vec<SurfaceMesh>,
    /// (DE, type, colour, polyline)
    pub curves: Vec<CurvePoly>,
    pub points: Vec<V3>,
    /// Entity types seen at the top level but not drawn.
    pub skipped: BTreeMap<i32, usize>,
    pub problems: Vec<(u32, String)>,
    pub untrimmed: usize,
    pub instances: usize,
}

pub struct SceneOpts {
    pub surfaces: bool,
    pub curves: bool,
    /// Bounds only: surfaces contribute control nets/loops instead of tessellations.
    pub cheap: bool,
    /// Only these DEs (top-level selection).
    pub only: Option<HashSet<u32>>,
}

impl Scene {
    pub fn build(g: &Iges, ctx: &Ctx, o: &SceneOpts) -> Result<Scene, FmtError> {
        let mut geo = Geo::new(g);
        let mut sc = Scene::default();
        for e in roots(g) {
            ctx.check_deadline()?;
            if let Some(only) = &o.only
                && !only.contains(&e.de)
            {
                continue;
            }
            sc.draw(&mut geo, ctx, o, e, &Xf::ID, None, 0)?;
        }
        sc.problems = geo.problems;
        sc.untrimmed = geo.untrimmed;
        Ok(sc)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        geo: &mut Geo,
        ctx: &Ctx,
        o: &SceneOpts,
        e: &Entity,
        outer: &Xf,
        inherit_color: Option<[u8; 3]>,
        depth: u32,
    ) -> Result<(), FmtError> {
        let g = geo.g;
        if depth > 8 {
            return Ok(());
        }
        let color = color_rgb(g, e.color).or(inherit_color);
        let tx = |v: Vec<V3>| -> Vec<V3> {
            if outer.is_id() {
                v
            } else {
                v.into_iter().map(|p| outer.apply(p)).collect()
            }
        };
        match e.etype {
            t if SURFACE_TYPES.contains(&t) => {
                if !o.surfaces {
                    return Ok(());
                }
                if o.cheap {
                    let p = geo.cheap_points(e.de as i64, 0);
                    self.points.extend(tx(p));
                    return Ok(());
                }
                let mut pos = Vec::new();
                let mut idx = Vec::new();
                let mut push = |r: Option<(Vec<V3>, Vec<u32>)>| {
                    if let Some((p, i)) = r {
                        let base = pos.len() as u32;
                        pos.extend(p);
                        idx.extend(i.into_iter().map(|k| k + base));
                    }
                };
                match t {
                    144 | 143 | 510 => push(geo.trimmed_entity(e.de as i64, 0)),
                    186 | 514 => {
                        let shells = if t == 186 {
                            shell_ptrs(e)
                        } else {
                            vec![e.de as i64]
                        };
                        for s in shells {
                            let Some(se) = g.get(s).filter(|s| s.etype == 514) else {
                                continue;
                            };
                            for f in face_ptrs(se) {
                                ctx.check_deadline()?;
                                push(geo.trimmed_entity(f, 1));
                            }
                        }
                        if t == 186 {
                            let x = xf_of(g, e.transform, 0);
                            if !x.is_id() {
                                pos = pos.into_iter().map(|p| x.apply(p)).collect();
                            }
                        }
                    }
                    _ => push(geo.plain_surface(e.de as i64)),
                }
                if !idx.is_empty() {
                    self.surfaces.push((e.de, t, color, tx(pos), idx));
                }
            }
            t if CURVE_TYPES.contains(&t) && !(t == 106 && e.form < 11) => {
                if o.curves
                    && let Some(c) = geo.curve(e.de as i64, 0)
                {
                    self.curves.push((e.de, t, color, tx(c)));
                }
            }
            116 | 106 => {
                if o.curves {
                    self.points.extend(tx(point_set(g, e)));
                }
            }
            408 => {
                let Some(def) = g.get(pi(e, 0)).filter(|d| d.etype == 308) else {
                    return Ok(());
                };
                let s = if e.params.len() > 4 { pf(e, 4) } else { 1.0 };
                let s = if s == 0.0 { 1.0 } else { s };
                let place = Xf {
                    m: [[s, 0.0, 0.0], [0.0, s, 0.0], [0.0, 0.0, s]],
                    t: pv(e, 1),
                };
                let x = outer
                    .then_inner(&xf_of(g, e.transform, 0))
                    .then_inner(&place);
                self.instances += 1;
                for m in child_ptrs(def) {
                    if let Some(me) = g.get(m) {
                        self.draw(geo, ctx, o, me, &x, color, depth + 1)?;
                    }
                }
            }
            t => *self.skipped.entry(t).or_insert(0) += 1,
        }
        Ok(())
    }

    /// Bounds over every drawn vertex, curve point and point.
    pub fn bounds(&self) -> Option<(V3, V3)> {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        let all = self
            .surfaces
            .iter()
            .flat_map(|s| s.3.iter())
            .chain(self.curves.iter().flat_map(|c| c.3.iter()))
            .chain(self.points.iter());
        for p in all {
            if p.iter().all(|c| c.is_finite()) {
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
        }
        lo[0].is_finite().then_some((lo, hi))
    }
}
