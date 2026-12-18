//! Tessellation (ifc-lite) into world-space meshes, per-element bounding boxes
//! and the class colour palette.

use formats::mesh::Mesh;
use ifc_lite_processing::{ProcessingResult, process_geometry};
use std::collections::HashMap;

/// One tessellated piece of an element, positions in IFC world metres (Z up).
#[derive(Clone)]
pub struct WorldMesh {
    pub express_id: u32,
    pub class: String,
    pub global_id: Option<String>,
    pub name: Option<String>,
    pub style_color: [f32; 4],
    pub positions: Vec<[f64; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
}

pub struct Geometry {
    pub meshes: Vec<WorldMesh>,
}

impl Geometry {
    /// Tessellate STEP with ifc-lite, or take the meshes IFCX carries.
    pub fn for_model(m: &crate::model::Model) -> Result<Self, formats::FmtError> {
        match (&m.meshes, m.source) {
            (Some(meshes), _) => Ok(Self {
                meshes: meshes.clone(),
            }),
            (None, crate::model::Source::Step) => Ok(Self::build(&m.bytes)),
            (None, s) => Err(formats::FmtError::Unsupported(format!(
                "{} carries no tessellated geometry this tool can mesh (render/glb need .ifc or .ifcx); inspect, query, convert to csv/json/ifcjson and data diff work",
                s.label()
            ))),
        }
    }

    pub fn build(bytes: &[u8]) -> Self {
        let r: ProcessingResult = process_geometry(bytes);
        let to_world = r.frame.world_mapper();
        let dir = r.frame.direction_mapper();
        let meshes = r
            .meshes
            .into_iter()
            .filter(|m| !m.indices.is_empty())
            .map(|m| {
                let o = m.origin;
                let positions = m
                    .positions
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|c| to_world([o[0] + c[0] as f64, o[1] + c[1] as f64, o[2] + c[2] as f64]))
                    .collect();
                let normals = m
                    .normals
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|c| {
                        let d = dir([c[0] as f64, c[1] as f64, c[2] as f64]);
                        [d[0] as f32, d[1] as f32, d[2] as f32]
                    })
                    .collect();
                WorldMesh {
                    express_id: m.express_id,
                    class: m.ifc_type,
                    global_id: m.global_id,
                    name: m.name,
                    style_color: m.color,
                    positions,
                    normals,
                    indices: m.indices,
                }
            })
            .collect();
        Self { meshes }
    }

    /// World bounding box per element express id.
    pub fn element_bounds(&self) -> HashMap<u32, Bbox> {
        let mut out: HashMap<u32, Bbox> = HashMap::new();
        for m in &self.meshes {
            let b = out.entry(m.express_id).or_insert_with(Bbox::empty);
            for p in &m.positions {
                b.add(*p);
            }
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bbox {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

impl Bbox {
    pub fn empty() -> Self {
        Self {
            min: [f64::INFINITY; 3],
            max: [f64::NEG_INFINITY; 3],
        }
    }
    pub fn add(&mut self, p: [f64; 3]) {
        for ((lo, hi), v) in self.min.iter_mut().zip(self.max.iter_mut()).zip(p) {
            *lo = lo.min(v);
            *hi = hi.max(v);
        }
    }
    pub fn union(&self, o: &Bbox) -> Bbox {
        let mut b = *self;
        b.add(o.min);
        b.add(o.max);
        b
    }
    pub fn is_empty(&self) -> bool {
        self.min[0] > self.max[0]
    }
    pub fn center(&self) -> [f64; 3] {
        [0, 1, 2].map(|i| (self.min[i] + self.max[i]) / 2.0)
    }
    pub fn size(&self) -> [f64; 3] {
        [0, 1, 2].map(|i| self.max[i] - self.min[i])
    }
    pub fn json(&self) -> serde_json::Value {
        if self.is_empty() {
            return serde_json::Value::Null;
        }
        serde_json::json!({"min": self.min.map(round3), "max": self.max.map(round3), "size": self.size().map(round3)})
    }
}

pub fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// Convert world meshes to renderable meshes, shifted by `origin` so f32 keeps
/// millimetre precision on georeferenced coordinates.
pub fn to_render_mesh(m: &WorldMesh, origin: [f64; 3], color: [f32; 4]) -> Mesh {
    let positions = m
        .positions
        .iter()
        .map(|p| {
            [
                (p[0] - origin[0]) as f32,
                (p[1] - origin[1]) as f32,
                (p[2] - origin[2]) as f32,
            ]
        })
        .collect();
    let normals =
        (m.normals.len() == m.positions.len() && !m.normals.is_empty()).then(|| m.normals.clone());
    let label = match (&m.global_id, &m.name) {
        (Some(g), Some(n)) => format!("{} {} {}", m.class, g, n),
        (Some(g), None) => format!("{} {}", m.class, g),
        _ => format!("{} #{}", m.class, m.express_id),
    };
    Mesh {
        name: label,
        positions,
        normals,
        indices: m.indices.clone(),
        color: Some(color),
    }
}

/// Fixed palette for the common classes so renders read the same across
/// models; anything else gets a stable hashed hue.
pub fn class_color(class: &str) -> [f32; 4] {
    let c = class.to_ascii_lowercase();
    let c = c.strip_prefix("ifc").unwrap_or(&c);
    let rgb: [f32; 3] = if c.starts_with("wall") || c.starts_with("curtainwall") {
        [0.86, 0.83, 0.76]
    } else if c.starts_with("slab") || c.starts_with("pavement") || c.starts_with("course") {
        [0.66, 0.66, 0.70]
    } else if c.starts_with("roof") {
        [0.72, 0.36, 0.30]
    } else if c.starts_with("window") || c.starts_with("plate") {
        [0.52, 0.74, 0.92]
    } else if c.starts_with("door") {
        [0.62, 0.43, 0.27]
    } else if c.starts_with("column")
        || c.starts_with("beam")
        || c.starts_with("member")
        || c.starts_with("pile")
        || c.starts_with("footing")
        || c.starts_with("bearing")
        || c.starts_with("tendon")
        || c.starts_with("reinforc")
    {
        [0.55, 0.58, 0.66]
    } else if c.starts_with("stair") || c.starts_with("ramp") || c.starts_with("railing") {
        [0.80, 0.66, 0.42]
    } else if c.starts_with("covering") {
        [0.90, 0.88, 0.80]
    } else if c.starts_with("furnish") || c.starts_with("furniture") {
        [0.78, 0.52, 0.32]
    } else if c.starts_with("pipe")
        || c.starts_with("duct")
        || c.starts_with("cable")
        || c.starts_with("flowsegment")
        || c.starts_with("flowfitting")
    {
        [0.30, 0.58, 0.82]
    } else if c.starts_with("flowterminal")
        || c.starts_with("airterminal")
        || c.starts_with("sanitary")
        || c.starts_with("lightfixture")
        || c.starts_with("outlet")
    {
        [0.36, 0.74, 0.58]
    } else if c.starts_with("site")
        || c.starts_with("geographic")
        || c.starts_with("earthworks")
        || c.starts_with("geotechnic")
    {
        [0.56, 0.70, 0.46]
    } else if c.starts_with("space") || c.starts_with("zone") {
        [0.62, 0.82, 0.96]
    } else if c.starts_with("openingelement") {
        [0.95, 0.40, 0.40]
    } else if c.starts_with("buildingelementproxy") {
        [0.80, 0.76, 0.70]
    } else if c.starts_with("alignment") || c.starts_with("annotation") || c.starts_with("grid") {
        [0.25, 0.25, 0.25]
    } else {
        let mut h: u32 = 2166136261;
        for b in c.bytes() {
            h = (h ^ b as u32).wrapping_mul(16777619);
        }
        hsv((h % 360) as f32, 0.32, 0.78)
    };
    [rgb[0], rgb[1], rgb[2], 1.0]
}

fn hsv(h: f32, s: f32, v: f32) -> [f32; 3] {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [r + m, g + m, b + m]
}

pub fn hex(c: [f32; 4]) -> String {
    format!(
        "#{:02x}{:02x}{:02x}",
        (c[0] * 255.0) as u8,
        (c[1] * 255.0) as u8,
        (c[2] * 255.0) as u8
    )
}

/// One element offered to the camera framing.
pub struct FrameItem {
    pub bbox: Bbox,
    /// Annotation-like (IfcAnnotation, IfcGrid, IfcVirtualElement): drawn when
    /// inside the frame but never widens it.
    pub aux: bool,
}

pub struct Framing {
    /// Per item: drawn in the images.
    pub drawn: Vec<bool>,
    /// Items left out of the images, with the distance (m) of their centre to the frame.
    pub off: Vec<(usize, f64)>,
}

/// Outliers sit further than this many median distances from the median centre.
const OUTLIER_MEDIANS: f64 = 4.0;
/// ... and never closer than this (small models keep everything).
const OUTLIER_FLOOR_M: f64 = 5.0;

/// Camera framing: the dense cluster of physical elements. Candidates are the
/// non-aux items (all items when there are none); with 3 or more, those whose
/// bbox centre lies further than max(4 × median distance, 5 m) from the
/// per-axis median centre are outliers. The frame is the union of the
/// remaining bboxes grown by 10 %; every item whose centre falls inside it is
/// drawn, the rest are reported in `off`. `all` draws everything.
pub fn choose_frame(items: &[FrameItem], all: bool) -> Framing {
    if all || items.is_empty() {
        return Framing {
            drawn: vec![true; items.len()],
            off: Vec::new(),
        };
    }
    let mut cand: Vec<usize> = (0..items.len()).filter(|i| !items[*i].aux).collect();
    if cand.is_empty() {
        cand = (0..items.len()).collect();
    }
    if cand.len() >= 3 {
        let centres: Vec<[f64; 3]> = cand.iter().map(|i| items[*i].bbox.center()).collect();
        let med = [0, 1, 2].map(|a| median(centres.iter().map(|c| c[a]).collect()));
        let dist: Vec<f64> = centres
            .iter()
            .map(|c| {
                ((c[0] - med[0]).powi(2) + (c[1] - med[1]).powi(2) + (c[2] - med[2]).powi(2)).sqrt()
            })
            .collect();
        let limit = (OUTLIER_MEDIANS * median(dist.clone())).max(OUTLIER_FLOOR_M);
        cand = cand
            .into_iter()
            .zip(dist)
            .filter(|(_, d)| *d <= limit)
            .map(|(i, _)| i)
            .collect();
    }
    let mut frame = Bbox::empty();
    for i in &cand {
        frame = frame.union(&items[*i].bbox);
    }
    let size = frame.size();
    let pad = [0, 1, 2].map(|a| (size[a] * 0.10).max(0.5));
    let lo = [0, 1, 2].map(|a| frame.min[a] - pad[a]);
    let hi = [0, 1, 2].map(|a| frame.max[a] + pad[a]);
    let mut drawn = vec![false; items.len()];
    let mut off = Vec::new();
    for (i, it) in items.iter().enumerate() {
        let c = it.bbox.center();
        let d = (0..3)
            .map(|a| (lo[a] - c[a]).max(c[a] - hi[a]).max(0.0).powi(2))
            .sum::<f64>()
            .sqrt();
        if d == 0.0 {
            drawn[i] = true;
        } else {
            off.push((i, d));
        }
    }
    Framing { drawn, off }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n == 0 {
        0.0
    } else if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(c: [f64; 3], s: f64) -> FrameItem {
        FrameItem {
            bbox: Bbox {
                min: c.map(|v| v - s),
                max: c.map(|v| v + s),
            },
            aux: false,
        }
    }

    #[test]
    fn far_markers_leave_the_frame() {
        let mut items = vec![
            bx([0.0, 0.0, 0.0], 2.0),
            bx([3.0, 0.0, 0.0], 2.0),
            bx([0.0, 4.0, 1.0], 2.0),
            bx([-40.0, -20.0, 0.0], 0.2),
        ];
        let f = choose_frame(&items, false);
        assert_eq!(f.drawn, [true, true, true, false]);
        assert_eq!(f.off.len(), 1);
        assert!(f.off[0].1 > 30.0);
        assert!(choose_frame(&items, true).drawn.iter().all(|d| *d));
        // an annotation inside the building is drawn, one far away is not
        items.push(FrameItem {
            aux: true,
            ..bx([1.0, 1.0, 0.0], 0.1)
        });
        items.push(FrameItem {
            aux: true,
            ..bx([100.0, 0.0, 0.0], 0.1)
        });
        let f = choose_frame(&items, false);
        assert!(f.drawn[4] && !f.drawn[5]);
    }

    #[test]
    fn two_buildings_stay_framed() {
        let items = vec![
            bx([0.0, 0.0, 0.0], 3.0),
            bx([2.0, 0.0, 0.0], 3.0),
            bx([60.0, 0.0, 0.0], 3.0),
            bx([62.0, 0.0, 0.0], 3.0),
        ];
        assert!(choose_frame(&items, false).drawn.iter().all(|d| *d));
    }
}
