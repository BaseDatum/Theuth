//! Format-neutral scene of triangle-mesh parts, with the measurements every format shares.

use std::collections::HashMap;

use serde_json::{Value, json};

/// One placed part (a STEP solid instance, a glTF primitive in world space, an OBJ object, ...).
#[derive(Debug, Clone, Default)]
pub struct Part {
    pub name: String,
    pub positions: Vec<[f64; 3]>,
    pub triangles: Vec<[u32; 3]>,
    /// Colour the file gives the part (material base colour), RGBA in 0..1.
    pub color: Option<[f32; 4]>,
    pub material: Option<String>,
}

/// Every part of one file, in the file's length unit (`units`).
#[derive(Debug, Default)]
pub struct Scene {
    pub parts: Vec<Part>,
    /// Length unit of the coordinates: "mm", "m", "inch", or "unitless".
    pub units: &'static str,
}

/// Measurements of one part (or of a set of parts).
#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub vertices: usize,
    pub triangles: usize,
    pub bbox: Option<([f64; 3], [f64; 3])>,
    pub area: f64,
    /// Enclosed volume when the mesh is closed and consistently oriented.
    pub volume: Option<f64>,
    pub centroid: Option<[f64; 3]>,
    pub topology: Topology,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Topology {
    /// Edges used by exactly one triangle.
    pub boundary_edges: usize,
    /// Edges used by three or more triangles.
    pub non_manifold_edges: usize,
    /// Two-triangle edges whose triangles run the edge the same way (flipped normals).
    pub misoriented_edges: usize,
    pub degenerate_triangles: usize,
}

impl Topology {
    pub fn watertight(&self) -> bool {
        self.boundary_edges == 0 && self.non_manifold_edges == 0
    }
    pub fn oriented(&self) -> bool {
        self.watertight() && self.misoriented_edges == 0
    }
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn len(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

pub fn bbox_of<'a>(points: impl IntoIterator<Item = &'a [f64; 3]>) -> Option<([f64; 3], [f64; 3])> {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    let mut any = false;
    for p in points {
        any = true;
        for i in 0..3 {
            lo[i] = lo[i].min(p[i]);
            hi[i] = hi[i].max(p[i]);
        }
    }
    any.then_some((lo, hi))
}

/// Edge topology after welding vertices at identical coordinates (STL repeats every vertex).
pub fn topology(positions: &[[f64; 3]], triangles: &[[u32; 3]]) -> Topology {
    let mut weld: HashMap<[u64; 3], u32> = HashMap::with_capacity(positions.len());
    let ids: Vec<u32> = positions
        .iter()
        .map(|p| {
            // -0.0 and 0.0 are the same point.
            let key = p.map(|v| (v + 0.0).to_bits());
            let n = weld.len() as u32;
            *weld.entry(key).or_insert(n)
        })
        .collect();
    // Undirected edge -> (uses, net direction: +1 for a->b with a<b, -1 otherwise).
    let mut edges: HashMap<(u32, u32), (u32, i32)> =
        HashMap::with_capacity(triangles.len() * 3 / 2);
    let mut t = Topology::default();
    for tri in triangles {
        let v = tri.map(|i| ids.get(i as usize).copied().unwrap_or(u32::MAX));
        if v[0] == v[1] || v[1] == v[2] || v[0] == v[2] || v.contains(&u32::MAX) {
            t.degenerate_triangles += 1;
            continue;
        }
        for k in 0..3 {
            let (a, b) = (v[k], v[(k + 1) % 3]);
            let (key, dir) = if a < b { ((a, b), 1) } else { ((b, a), -1) };
            let e = edges.entry(key).or_insert((0, 0));
            e.0 += 1;
            e.1 += dir;
        }
    }
    for (uses, net) in edges.into_values() {
        match uses {
            1 => t.boundary_edges += 1,
            2 if net != 0 => t.misoriented_edges += 1,
            2 => {}
            _ => t.non_manifold_edges += 1,
        }
    }
    t
}

/// Bounding box, area, volume and centroid of a set of parts measured together.
pub fn stats(parts: &[&Part]) -> Stats {
    let mut s = Stats::default();
    let mut vol6 = 0.0;
    let mut vol_c = [0.0; 3];
    let mut area_c = [0.0; 3];
    let mut closed = true;
    for p in parts {
        s.vertices += p.positions.len();
        s.triangles += p.triangles.len();
        let topo = topology(&p.positions, &p.triangles);
        closed &= topo.oriented() && !p.triangles.is_empty();
        s.topology.boundary_edges += topo.boundary_edges;
        s.topology.non_manifold_edges += topo.non_manifold_edges;
        s.topology.misoriented_edges += topo.misoriented_edges;
        s.topology.degenerate_triangles += topo.degenerate_triangles;
        for tri in &p.triangles {
            let Some([a, b, c]) = tri_points(&p.positions, tri) else {
                continue;
            };
            let area = 0.5 * len(cross(sub(b, a), sub(c, a)));
            s.area += area;
            let v = dot(a, cross(b, c));
            vol6 += v;
            for i in 0..3 {
                let m = a[i] + b[i] + c[i];
                vol_c[i] += v * m / 4.0;
                area_c[i] += area * m / 3.0;
            }
        }
    }
    s.bbox = bbox_of(parts.iter().flat_map(|p| p.positions.iter()));
    if closed && !parts.is_empty() && vol6.abs() > 0.0 {
        s.volume = Some(vol6 / 6.0);
        s.centroid = Some(vol_c.map(|c| c / vol6));
    } else if s.area > 0.0 {
        s.centroid = Some(area_c.map(|c| c / s.area));
    }
    s
}

fn tri_points(positions: &[[f64; 3]], tri: &[u32; 3]) -> Option<[[f64; 3]; 3]> {
    Some([
        *positions.get(tri[0] as usize)?,
        *positions.get(tri[1] as usize)?,
        *positions.get(tri[2] as usize)?,
    ])
}

/// Round to a readable precision for JSON (9 significant digits).
pub fn r(v: f64) -> f64 {
    if v == 0.0 || !v.is_finite() {
        return v;
    }
    let mag = v.abs().log10().floor() as i32;
    let scale = 10f64.powi(8 - mag);
    (v * scale).round() / scale
}

pub fn r3(v: [f64; 3]) -> [f64; 3] {
    v.map(r)
}

impl Stats {
    pub fn to_json(&self) -> Value {
        let (min, max, size) = match self.bbox {
            Some((lo, hi)) => (json!(r3(lo)), json!(r3(hi)), json!(r3(sub(hi, lo)))),
            None => (Value::Null, Value::Null, Value::Null),
        };
        json!({
            "vertices": self.vertices,
            "triangles": self.triangles,
            "bbox_min": min,
            "bbox_max": max,
            "size": size,
            "surface_area": r(self.area),
            "volume": self.volume.map(r),
            "centroid": self.centroid.map(r3),
            "watertight": self.topology.watertight() && self.triangles > 0,
            "consistently_oriented": self.topology.oriented() && self.triangles > 0,
            "boundary_edges": self.topology.boundary_edges,
            "non_manifold_edges": self.topology.non_manifold_edges,
            "misoriented_edges": self.topology.misoriented_edges,
            "degenerate_triangles": self.topology.degenerate_triangles,
        })
    }
}

/// Distinct colours for parts (Tableau 10, then a golden-angle hue walk).
pub fn palette(i: usize) -> [f32; 4] {
    const T10: [[u8; 3]; 10] = [
        [78, 121, 167],
        [242, 142, 43],
        [225, 87, 89],
        [118, 183, 178],
        [89, 161, 79],
        [237, 201, 72],
        [176, 122, 161],
        [255, 157, 167],
        [156, 117, 95],
        [186, 176, 172],
    ];
    if i < T10.len() {
        let c = T10[i];
        return [
            c[0] as f32 / 255.0,
            c[1] as f32 / 255.0,
            c[2] as f32 / 255.0,
            1.0,
        ];
    }
    let h = (i as f32 * 137.508).rem_euclid(360.0) / 60.0;
    let (s, v) = (0.55f32, 0.85f32);
    let c = v * s;
    let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    [r + m, g + m, b + m, 1.0]
}

/// Unique keys for parts: the name, with `#2`, `#3`... for repeated names (instances).
pub fn part_keys(parts: &[Part]) -> Vec<String> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    parts
        .iter()
        .map(|p| {
            let n = seen.entry(p.name.as_str()).or_insert(0);
            *n += 1;
            if *n == 1 {
                p.name.clone()
            } else {
                format!("{}#{}", p.name, n)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube(size: f64) -> Part {
        let s = size;
        let positions = vec![
            [0.0, 0.0, 0.0],
            [s, 0.0, 0.0],
            [s, s, 0.0],
            [0.0, s, 0.0],
            [0.0, 0.0, s],
            [s, 0.0, s],
            [s, s, s],
            [0.0, s, s],
        ];
        let triangles = vec![
            [0, 2, 1],
            [0, 3, 2],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [3, 6, 2],
            [3, 7, 6],
            [0, 4, 7],
            [0, 7, 3],
            [1, 2, 6],
            [1, 6, 5],
        ];
        Part {
            name: "cube".into(),
            positions,
            triangles,
            ..Default::default()
        }
    }

    #[test]
    fn cube_measures() {
        let c = cube(2.0);
        let s = stats(&[&c]);
        assert!(s.topology.oriented(), "{:?}", s.topology);
        assert!((s.volume.unwrap() - 8.0).abs() < 1e-9);
        assert!((s.area - 24.0).abs() < 1e-9);
        let cen = s.centroid.unwrap();
        assert!(cen.iter().all(|v| (v - 1.0).abs() < 1e-9));
    }

    #[test]
    fn open_mesh_has_no_volume() {
        let mut c = cube(1.0);
        c.triangles.pop();
        let s = stats(&[&c]);
        assert_eq!(s.topology.boundary_edges, 3);
        assert!(s.volume.is_none());
    }
}
