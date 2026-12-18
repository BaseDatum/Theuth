//! STEP presentation colours (STYLED_ITEM → … → COLOUR_RGB / DRAUGHTING_PRE_DEFINED_COLOUR), solid placement,
//! and FACETED_BREP meshing (POLY_LOOP faces triangulated here; stepmesh does not read faceted solids).

use std::collections::{HashMap, HashSet};

use spade::{ConstrainedDelaunayTriangulation, Point2, Triangulation};
use stepmesh::internals::{Model, Transform, Units, decode_model};
use stepmesh::p21::{Exchange, Value as PV};

pub type Rgba = [f32; 4];

fn refs(v: &PV, out: &mut Vec<u64>) {
    match v {
        PV::Ref(r) => out.push(*r),
        PV::List(l) => l.iter().for_each(|x| refs(x, out)),
        PV::Typed(_, b) => refs(b, out),
        _ => {}
    }
}

fn real(v: Option<&PV>) -> Option<f64> {
    match v? {
        PV::Real(f) => Some(*f),
        PV::Int(i) => Some(*i as f64),
        PV::Typed(_, b) => real(Some(b)),
        _ => None,
    }
}

fn predefined(name: &str) -> Option<Rgba> {
    Some(match name.to_ascii_lowercase().as_str() {
        "red" => [1.0, 0.0, 0.0, 1.0],
        "green" => [0.0, 1.0, 0.0, 1.0],
        "blue" => [0.0, 0.0, 1.0, 1.0],
        "yellow" => [1.0, 1.0, 0.0, 1.0],
        "magenta" => [1.0, 0.0, 1.0, 1.0],
        "cyan" => [0.0, 1.0, 1.0, 1.0],
        "black" => [0.0, 0.0, 0.0, 1.0],
        "white" => [1.0, 1.0, 1.0, 1.0],
        _ => return None,
    })
}

/// The surface colour a presentation style leads to (curve styles are skipped: they colour edges).
fn style_colour(x: &Exchange, id: u64, depth: usize, seen: &mut HashSet<u64>) -> Option<Rgba> {
    if depth > 12 || !seen.insert(id) {
        return None;
    }
    let e = x.entities.get(&id)?;
    for r in &e.records {
        match r.name.as_str() {
            "COLOUR_RGB" => {
                let c = [
                    real(r.params.get(1))?,
                    real(r.params.get(2))?,
                    real(r.params.get(3))?,
                ];
                return Some([c[0] as f32, c[1] as f32, c[2] as f32, 1.0]);
            }
            "DRAUGHTING_PRE_DEFINED_COLOUR" => {
                if let Some(PV::Str(n)) = r.params.first() {
                    return predefined(n);
                }
            }
            "CURVE_STYLE" | "POINT_STYLE" | "TEXT_STYLE" => return None,
            _ => {}
        }
    }
    let mut next = Vec::new();
    for r in &e.records {
        r.params.iter().for_each(|p| refs(p, &mut next));
    }
    next.into_iter()
        .find_map(|n| style_colour(x, n, depth + 1, seen))
}

/// Colour of each B-rep solid: its own STYLED_ITEM, else its shell's, else the most common face colour.
pub fn solid_colours(x: &Exchange) -> HashMap<u64, Rgba> {
    let mut item_colour: HashMap<u64, Rgba> = HashMap::new();
    let mut ids: Vec<u64> = x.entities.keys().copied().collect();
    ids.sort();
    for &id in &ids {
        for r in &x.entities[&id].records {
            if !matches!(r.name.as_str(), "STYLED_ITEM" | "OVER_RIDING_STYLED_ITEM") {
                continue;
            }
            let Some(PV::Ref(item)) = r.params.get(2) else {
                continue;
            };
            let mut styles = Vec::new();
            if let Some(s) = r.params.get(1) {
                refs(s, &mut styles);
            }
            if let Some(c) = styles
                .into_iter()
                .find_map(|s| style_colour(x, s, 0, &mut HashSet::new()))
            {
                // An overriding style wins over a plain one.
                if r.name == "OVER_RIDING_STYLED_ITEM" || !item_colour.contains_key(item) {
                    item_colour.insert(*item, c);
                }
            }
        }
    }
    let mut out = HashMap::new();
    if item_colour.is_empty() {
        return out;
    }
    for &id in &ids {
        let e = &x.entities[&id];
        let Some(r) = e.records.iter().find(|r| {
            matches!(
                r.name.as_str(),
                "MANIFOLD_SOLID_BREP" | "BREP_WITH_VOIDS" | "FACETED_BREP"
            )
        }) else {
            continue;
        };
        if let Some(c) = item_colour.get(&id) {
            out.insert(id, *c);
            continue;
        }
        let Some(PV::Ref(shell)) = r.params.get(1) else {
            continue;
        };
        if let Some(c) = item_colour.get(shell) {
            out.insert(id, *c);
            continue;
        }
        let mut faces = Vec::new();
        if let Some(s) = x
            .entities
            .get(shell)
            .and_then(|e| e.records.first())
            .and_then(|r| r.params.get(1))
        {
            refs(s, &mut faces);
        }
        let mut votes: Vec<(Rgba, usize)> = Vec::new();
        for f in faces {
            if let Some(c) = item_colour.get(&f) {
                match votes.iter_mut().find(|(v, _)| v == c) {
                    Some(v) => v.1 += 1,
                    None => votes.push((*c, 1)),
                }
            }
        }
        if let Some((c, _)) = votes.into_iter().max_by_key(|(_, n)| *n) {
            out.insert(id, c);
        }
    }
    out
}

/// One placed solid, in the order `stepmesh::read_step` returns its solids.
pub struct Placed {
    pub brep: u64,
    pub units: Units,
    pub transform: Transform,
    pub name: Option<String>,
}

fn collect(m: &Model, part: usize, t: &Transform, depth: usize, out: &mut Vec<Placed>) {
    if depth > 64 {
        return;
    }
    let p = &m.parts[part];
    for &(brep, units) in &p.breps {
        out.push(Placed {
            brep,
            units,
            transform: t.clone(),
            name: p.name.clone(),
        });
    }
    for c in &p.children {
        collect(m, c.part, &t.compose(&c.transform), depth + 1, out);
    }
}

/// Placed solids (same traversal as stepmesh 0.2.0's `read_step`).
pub fn placements(x: &Exchange) -> Result<Vec<Placed>, stepmesh::Error> {
    let m = decode_model(x)?;
    let mut out = Vec::new();
    for r in &m.roots {
        collect(&m, r.part, &r.transform, 0, &mut out);
    }
    Ok(out)
}

pub fn faceted_ids(x: &Exchange) -> HashSet<u64> {
    x.entities
        .iter()
        .filter(|(_, e)| e.records.iter().any(|r| r.name == "FACETED_BREP"))
        .map(|(id, _)| *id)
        .collect()
}

/// A copy where FACETED_BREP reads as MANIFOLD_SOLID_BREP, so stepmesh's product structure places it.
pub fn as_manifold(x: &Exchange, faceted: &HashSet<u64>) -> Exchange {
    let mut y = x.clone();
    for id in faceted {
        if let Some(e) = y.entities.get_mut(id) {
            for r in &mut e.records {
                if r.name == "FACETED_BREP" {
                    r.name = "MANIFOLD_SOLID_BREP".into();
                }
            }
        }
    }
    y
}

// ---------------- faceted meshing ----------------

fn point(x: &Exchange, id: u64) -> Result<[f64; 3], String> {
    let r = x
        .entities
        .get(&id)
        .and_then(|e| e.records.iter().find(|r| r.name == "CARTESIAN_POINT"))
        .ok_or_else(|| format!("#{id} is not a CARTESIAN_POINT"))?;
    let Some(PV::List(c)) = r.params.get(1) else {
        return Err(format!("#{id}: no coordinates"));
    };
    let v: Vec<f64> = c.iter().filter_map(|v| real(Some(v))).collect();
    if v.len() < 2 {
        return Err(format!("#{id}: fewer than two coordinates"));
    }
    Ok([v[0], v[1], v.get(2).copied().unwrap_or(0.0)])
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
fn unit(a: [f64; 3]) -> Option<[f64; 3]> {
    let l = dot(a, a).sqrt();
    (l > 0.0 && l.is_finite()).then(|| a.map(|v| v / l))
}

/// Newell normal of a closed polygon (not normalised).
fn newell(p: &[[f64; 3]]) -> [f64; 3] {
    let mut n = [0.0; 3];
    for i in 0..p.len() {
        let (a, b) = (p[i], p[(i + 1) % p.len()]);
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    n
}

fn inside(poly: &[[f64; 2]], q: [f64; 2]) -> bool {
    let mut c = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a[1] > q[1]) != (b[1] > q[1])
            && q[0] < (b[0] - a[0]) * (q[1] - a[1]) / (b[1] - a[1]) + a[0]
        {
            c = !c;
        }
        j = i;
    }
    c
}

/// Triangles (as point ids) of one planar face given as loops of point ids (first = outer), CCW about the
/// outer loop's normal.
fn triangulate_face(
    pts: &HashMap<u64, [f64; 3]>,
    loops: &[Vec<u64>],
) -> Result<Vec<[u64; 3]>, String> {
    let outer = &loops[0];
    let p3: Vec<[f64; 3]> = outer.iter().map(|i| pts[i]).collect();
    if outer.len() < 3 {
        return Ok(Vec::new());
    }
    if outer.len() == 3 && loops.len() == 1 {
        return Ok(vec![[outer[0], outer[1], outer[2]]]);
    }
    let Some(n) = unit(newell(&p3)) else {
        return Ok(Vec::new());
    };
    // In-plane basis with u × v = n, so counter-clockwise in (u, v) faces along n.
    let helper = if n[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let u = unit(cross(helper, n)).ok_or("degenerate face basis")?;
    let v = cross(n, u);
    let o = p3[0];
    let to2 = |p: [f64; 3]| {
        let d = sub(p, o);
        [dot(d, u), dot(d, v)]
    };
    let rings: Vec<Vec<[f64; 2]>> = loops
        .iter()
        .map(|l| l.iter().map(|i| to2(pts[i])).collect())
        .collect();
    // Convex outer loop without holes: a fan.
    if loops.len() == 1 {
        let r = &rings[0];
        let k = r.len();
        let convex = (0..k).all(|i| {
            let (a, b, c) = (r[i], r[(i + 1) % k], r[(i + 2) % k]);
            (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]) >= -1e-12
        });
        if convex {
            return Ok((1..k - 1)
                .map(|i| [outer[0], outer[i], outer[i + 1]])
                .collect());
        }
    }
    let mut cdt = ConstrainedDelaunayTriangulation::<Point2<f64>>::new();
    let mut id_of: HashMap<usize, u64> = HashMap::new();
    for (ring, ids) in rings.iter().zip(loops) {
        let mut handles = Vec::with_capacity(ring.len());
        for (q, id) in ring.iter().zip(ids) {
            let h = cdt
                .insert(Point2::new(q[0], q[1]))
                .map_err(|e| format!("triangulation: {e:?}"))?;
            id_of.entry(h.index()).or_insert(*id);
            handles.push(h);
        }
        for i in 0..handles.len() {
            let (a, b) = (handles[i], handles[(i + 1) % handles.len()]);
            if a != b && cdt.can_add_constraint(a, b) {
                cdt.add_constraint(a, b);
            }
        }
    }
    let mut out = Vec::new();
    for f in cdt.inner_faces() {
        let vs = f.vertices();
        let c = vs.iter().fold([0.0, 0.0], |s, h| {
            [s[0] + h.position().x / 3.0, s[1] + h.position().y / 3.0]
        });
        if !inside(&rings[0], c) || rings[1..].iter().any(|h| inside(h, c)) {
            continue;
        }
        let ids = vs.map(|h| id_of.get(&h.fix().index()).copied());
        if let [Some(a), Some(b), Some(c)] = ids {
            out.push([a, b, c]);
        }
    }
    Ok(out)
}

/// Positions (mm, unplaced) and triangles of one FACETED_BREP (or a bare CLOSED/OPEN_SHELL), outward-oriented.
/// Positions and triangles of a solid.
pub type SolidMesh = (Vec<[f64; 3]>, Vec<[u32; 3]>);

pub fn mesh_faceted(x: &Exchange, brep: u64, length_mm: f64) -> Result<SolidMesh, String> {
    let rec = |id: u64| x.entities.get(&id).and_then(|e| e.records.first());
    let b = rec(brep).ok_or_else(|| format!("#{brep} missing"))?;
    let mut shells = Vec::new();
    if b.name.ends_with("SHELL") {
        shells.push(brep);
    } else {
        b.params.iter().skip(1).for_each(|p| refs(p, &mut shells));
    }
    let mut pts: HashMap<u64, [f64; 3]> = HashMap::new();
    let mut tris: Vec<[u64; 3]> = Vec::new();
    for shell in shells {
        let s = rec(shell).ok_or_else(|| format!("shell #{shell} missing"))?;
        let mut faces = Vec::new();
        if let Some(f) = s.params.get(1) {
            refs(f, &mut faces);
        }
        for face in faces {
            let f = rec(face).ok_or_else(|| format!("face #{face} missing"))?;
            let mut bounds = Vec::new();
            if let Some(bs) = f.params.get(1) {
                refs(bs, &mut bounds);
            }
            let mut loops: Vec<Vec<u64>> = Vec::new();
            let mut has_outer = false;
            for bound in bounds {
                let bd = rec(bound).ok_or_else(|| format!("bound #{bound} missing"))?;
                let Some(PV::Ref(lp)) = bd.params.get(1) else {
                    continue;
                };
                let l = rec(*lp).ok_or_else(|| format!("loop #{lp} missing"))?;
                if l.name != "POLY_LOOP" {
                    return Err(format!(
                        "faceted face #{face} has a {} bound (only POLY_LOOP is planar)",
                        l.name
                    ));
                }
                let mut ids = Vec::new();
                if let Some(p) = l.params.get(1) {
                    refs(p, &mut ids);
                }
                // A repeated closing point is not a new vertex.
                if ids.len() > 1 && ids.first() == ids.last() {
                    ids.pop();
                }
                if matches!(bd.params.get(2), Some(PV::Enum(e)) if e == "F") {
                    ids.reverse();
                }
                for &i in &ids {
                    if let std::collections::hash_map::Entry::Vacant(v) = pts.entry(i) {
                        v.insert(point(x, i)?.map(|c| c * length_mm));
                    }
                }
                if bd.name == "FACE_OUTER_BOUND" && !has_outer {
                    has_outer = true;
                    loops.insert(0, ids);
                } else {
                    loops.push(ids);
                }
            }
            if loops.is_empty() {
                continue;
            }
            if has_outer {
                tris.extend(triangulate_face(&pts, &loops)?);
                continue;
            }
            // Without an explicit outer bound, the largest loop is the outer one.
            let area = |l: &Vec<u64>| {
                let p: Vec<[f64; 3]> = l.iter().map(|i| pts[i]).collect();
                dot(newell(&p), newell(&p))
            };
            let big = (0..loops.len())
                .max_by(|&a, &b| area(&loops[a]).total_cmp(&area(&loops[b])))
                .unwrap_or(0);
            loops.swap(0, big);
            tris.extend(triangulate_face(&pts, &loops)?);
        }
    }
    let mut index: HashMap<u64, u32> = HashMap::new();
    let mut positions = Vec::new();
    let mut triangles: Vec<[u32; 3]> = tris
        .into_iter()
        .map(|t| {
            t.map(|id| {
                *index.entry(id).or_insert_with(|| {
                    positions.push(pts[&id]);
                    positions.len() as u32 - 1
                })
            })
        })
        .collect();
    let vol6: f64 = triangles
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|i| positions[i as usize]);
            dot(a, cross(b, c))
        })
        .sum();
    if vol6 < 0.0 {
        triangles.iter_mut().for_each(|t| t.swap(1, 2));
    }
    Ok((positions, triangles))
}
