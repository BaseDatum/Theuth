//! IFC5 / IFCX (alpha JSON): compose the layered `data` entries per path,
//! walk the tree from the project, and produce the same `DataModel` the STEP
//! path uses plus world-space meshes from `usd::usdgeom::mesh`.

use crate::geom::WorldMesh;
use formats::FmtError;
use ifc_lite_processing::data_model::{
    DataModel, EntityMetadata, Property, PropertySet, Relationship, SpatialHierarchyData,
    SpatialNode,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

const CLASS: &str = "bsi::ifc::class";
const MESH: &str = "usd::usdgeom::mesh";
const XFORM: &str = "usd::xformop";
const VISIBILITY: &str = "usd::usdgeom::visibility";
const COLOR: &str = "bsi::ifc::presentation::diffuseColor";
const OPACITY: &str = "bsi::ifc::presentation::opacity";
const STEP_ORIGIN: &str = "customdata";

#[derive(Default, Clone)]
struct Composed {
    children: BTreeMap<String, String>,
    inherits: BTreeMap<String, String>,
    attrs: Map<String, Value>,
}

pub struct Ifcx {
    pub model: DataModel,
    pub meshes: Vec<WorldMesh>,
    pub author: Option<String>,
    pub time_stamp: Option<String>,
    pub id: Option<String>,
}

/// Compose entries: later entries win; a `null` child removes it.
fn compose(data: &[Value]) -> HashMap<String, Composed> {
    let mut out: HashMap<String, Composed> = HashMap::new();
    for e in data {
        let Some(path) = e.get("path").and_then(Value::as_str) else {
            continue;
        };
        let c = out.entry(path.to_string()).or_default();
        for (field, target) in [("children", &mut c.children), ("inherits", &mut c.inherits)] {
            if let Some(m) = e.get(field).and_then(Value::as_object) {
                for (k, v) in m {
                    match v.as_str() {
                        Some(p) => {
                            target.insert(k.clone(), p.to_string());
                        }
                        None => {
                            target.remove(k);
                        }
                    }
                }
            }
        }
        if let Some(m) = e.get("attributes").and_then(Value::as_object) {
            for (k, v) in m {
                c.attrs.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

/// Attributes and children with `inherits` resolved (own values win).
fn resolve(
    nodes: &HashMap<String, Composed>,
    path: &str,
    depth: usize,
    memo: &mut HashMap<String, Composed>,
) -> Composed {
    if let Some(c) = memo.get(path) {
        return c.clone();
    }
    let own = nodes.get(path).cloned().unwrap_or_default();
    if depth > 32 {
        return own;
    }
    let mut r = Composed::default();
    for target in own.inherits.values() {
        let base = resolve(nodes, target, depth + 1, memo);
        r.children.extend(base.children);
        r.attrs.extend(base.attrs);
    }
    r.children.extend(own.children);
    r.attrs.extend(own.attrs);
    memo.insert(path.to_string(), r.clone());
    r
}

/// Row-vector 4x4 (USD): p' = p · M.
type M4 = [[f64; 4]; 4];
const IDENTITY: M4 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut r = [[0.0; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            r[i][j] = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    r
}

fn xform(attrs: &Map<String, Value>) -> M4 {
    let Some(rows) = attrs
        .get(XFORM)
        .and_then(|x| x.get("transform"))
        .and_then(Value::as_array)
    else {
        return IDENTITY;
    };
    let mut m = IDENTITY;
    for (i, row) in rows.iter().take(4).enumerate() {
        if let Some(r) = row.as_array() {
            for (j, v) in r.iter().take(4).enumerate() {
                m[i][j] = v.as_f64().unwrap_or(m[i][j]);
            }
        }
    }
    m
}

fn apply(m: &M4, p: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|j| p[0] * m[0][j] + p[1] * m[1][j] + p[2] * m[2][j] + m[3][j])
}

/// `#12=IfcWall('2JUHr...',$,'Wall',...)` -> (GlobalId, Name).
fn step_origin(attrs: &Map<String, Value>) -> (Option<String>, Option<String>) {
    let Some(s) = attrs
        .get(STEP_ORIGIN)
        .and_then(|c| c.get("originalStepInstance"))
        .and_then(Value::as_str)
    else {
        return (None, None);
    };
    let Some(open) = s.find('(') else {
        return (None, None);
    };
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = open + 1;
    let mut depth = 0;
    let mut start = i;
    while i < b.len() && out.len() < 3 {
        match b[i] {
            b'\'' => {
                i += 1;
                while i < b.len() && !(b[i] == b'\'' && b.get(i + 1) != Some(&b'\'')) {
                    i += if b[i] == b'\'' { 2 } else { 1 };
                }
            }
            b'(' => depth += 1,
            b')' if depth == 0 => {
                out.push(s[start..i].trim().to_string());
                break;
            }
            b')' => depth -= 1,
            b',' if depth == 0 => {
                out.push(s[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let unq = |t: Option<&String>| {
        t.and_then(|t| {
            t.strip_prefix('\'')?
                .strip_suffix('\'')
                .map(|x| ifc_lite_core::decode_ifc_string(&x.replace("''", "'")).into_owned())
        })
        .filter(|x| !x.is_empty())
    };
    (unq(out.first()), unq(out.get(2)))
}

fn class_of(attrs: &Map<String, Value>) -> Option<String> {
    attrs
        .get(CLASS)
        .and_then(|c| c.get("code"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn value_text(v: &Value) -> (String, &'static str) {
    match v {
        Value::Bool(b) => (b.to_string(), "boolean"),
        Value::Number(n) => (n.to_string(), "number"),
        Value::String(s) => (s.clone(), "string"),
        Value::Object(o) if o.contains_key("code") => (
            o.get("code")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            "string",
        ),
        other => (other.to_string(), "string"),
    }
}

/// `bsi::ifc::prop::IsExternal` -> ("bsi::ifc::prop", "IsExternal").
fn prop_key(k: &str) -> Option<(String, String)> {
    if let Some(p) = k.find("::prop::") {
        return Some((k[..p + 6].to_string(), k[p + 8..].to_string()));
    }
    // Classification-like attributes (nlsfb::class, bsi::ifc::material) become properties too.
    if k == CLASS
        || k.starts_with("usd::")
        || k.starts_with("bsi::ifc::presentation")
        || k == STEP_ORIGIN
        || k == "bsi::ifc::spaceBoundary"
    {
        return None;
    }
    let (ns, name) = k.rsplit_once("::")?;
    Some((ns.to_string(), name.to_string()))
}

pub fn read(doc: &Value) -> Result<Ifcx, FmtError> {
    let data = doc
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| FmtError::Parse("IFCX: no data array".into()))?;
    let header = doc.get("header");
    let hs = |k: &str| {
        header
            .and_then(|h| h.get(k))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let nodes = compose(data);
    let mut memo = HashMap::new();

    // Roots: paths nobody lists as a child. Start from the project if there is one.
    let mut child_paths = HashSet::new();
    for c in nodes.values() {
        child_paths.extend(c.children.values().cloned());
    }
    let mut roots: Vec<&String> = nodes.keys().filter(|p| !child_paths.contains(*p)).collect();
    roots.sort();
    let project_root = roots.iter().find(|p| {
        let r = resolve(&nodes, p, 0, &mut memo);
        r.children.values().any(|c| {
            class_of(&resolve(&nodes, c, 0, &mut memo).attrs).as_deref() == Some("IfcProject")
        }) || class_of(&r.attrs).as_deref() == Some("IfcProject")
    });
    let starts: Vec<String> = match project_root {
        Some(p) => vec![(*p).clone()],
        None => roots.iter().map(|p| (*p).clone()).collect(),
    };

    let mut b = Builder::default();
    for s in starts {
        let attrs = resolve(&nodes, &s, 0, &mut memo).attrs;
        b.walk(&nodes, &mut memo, &s, None, 0, IDENTITY, None, &attrs);
    }
    Ok(Ifcx {
        model: b.finish(),
        meshes: b.meshes,
        author: hs("author"),
        time_stamp: hs("timestamp"),
        id: hs("id"),
    })
}

#[derive(Default)]
struct Builder {
    entities: Vec<EntityMetadata>,
    psets: Vec<PropertySet>,
    rels: Vec<Relationship>,
    spatial: Vec<SpatialNode>,
    element_to_storey: Vec<(u32, u32)>,
    element_to_space: Vec<(u32, u32)>,
    meshes: Vec<WorldMesh>,
    seen: HashSet<String>,
    next_id: u32,
}

const SPATIAL: &[&str] = &[
    "IfcProject",
    "IfcSite",
    "IfcBuilding",
    "IfcBuildingStorey",
    "IfcSpace",
    "IfcFacility",
    "IfcFacilityPart",
    "IfcBridge",
    "IfcBridgePart",
    "IfcRoad",
    "IfcRoadPart",
    "IfcRailway",
    "IfcRailwayPart",
    "IfcMarineFacility",
    "IfcSpatialZone",
    "IfcExternalSpatialElement",
];

impl Builder {
    fn id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id
    }

    /// `owner`: (express id, class) of the nearest element above, which meshes attach to.
    /// `storey` / `space`: nearest containing storey / space ids.
    #[allow(clippy::too_many_arguments)]
    fn walk(
        &mut self,
        nodes: &HashMap<String, Composed>,
        memo: &mut HashMap<String, Composed>,
        path: &str,
        key: Option<&str>,
        depth: usize,
        parent_m: M4,
        ctx: Option<Ctx>,
        attrs: &Map<String, Value>,
    ) {
        if depth > 64 {
            return;
        }
        let r = resolve(nodes, path, 0, memo);
        let m = mul(&xform(attrs), &parent_m);
        let mut ctx = ctx;
        if let Some(class) = class_of(attrs)
            && self.seen.insert(path.to_string())
        {
            let id = self.id();
            let (gid, step_name) = step_origin(attrs);
            let name = step_name.or_else(|| key.map(|k| k.replace('_', " ")));
            self.entities.push(EntityMetadata {
                entity_id: id,
                type_name: class.to_ascii_uppercase(),
                global_id: Some(gid.unwrap_or_else(|| path.to_string())),
                name: name.clone(),
                description: None,
                object_type: None,
                tag: None,
                predefined_type: None,
                has_geometry: false,
            });
            // Properties, one set per namespace.
            let mut sets: BTreeMap<String, Vec<Property>> = BTreeMap::new();
            for (k, v) in attrs {
                if let Some((ns, prop)) = prop_key(k) {
                    let (value, ty) = value_text(v);
                    sets.entry(ns).or_default().push(Property {
                        property_name: prop,
                        property_value: value,
                        property_type: ty.into(),
                        data_type: None,
                        data_type_mixed: false,
                        values: None,
                    });
                }
            }
            for (ns, props) in sets {
                let pid = self.id();
                self.psets.push(PropertySet {
                    pset_id: pid,
                    pset_name: ns,
                    properties: props,
                });
                self.rels.push(Relationship {
                    rel_type: "IFCRELDEFINESBYPROPERTIES".into(),
                    rel_id: 0,
                    relating_id: pid,
                    related_id: id,
                });
            }
            let spatial = SPATIAL.contains(&class.as_str());
            let parent_spatial = ctx.as_ref().and_then(|c| c.spatial);
            if spatial {
                let level = 0; // set from the parent chain in `finish`
                if let Some(p) = parent_spatial
                    && let Some(pn) = self.spatial.iter_mut().find(|n| n.entity_id == p)
                {
                    pn.children_ids.push(id);
                }
                self.spatial.push(SpatialNode {
                    entity_id: id,
                    parent_id: parent_spatial.unwrap_or(0),
                    level,
                    path: name.clone().unwrap_or_default(),
                    type_name: class.to_ascii_uppercase(),
                    name,
                    elevation: None,
                    children_ids: Vec::new(),
                    element_ids: Vec::new(),
                });
            } else if let Some(p) = parent_spatial {
                if let Some(pn) = self.spatial.iter_mut().find(|n| n.entity_id == p) {
                    pn.element_ids.push(id);
                }
                if let Some(c) = &ctx {
                    if let Some(s) = c.storey {
                        self.element_to_storey.push((id, s));
                    }
                    if let Some(s) = c.space {
                        self.element_to_space.push((id, s));
                    }
                }
            } else if let Some(c) = &ctx {
                // A part nested in an element (window frame etc.): aggregate.
                self.rels.push(Relationship {
                    rel_type: "IFCRELAGGREGATES".into(),
                    rel_id: 0,
                    relating_id: c.owner.0,
                    related_id: id,
                });
            }
            let prev = ctx.clone().unwrap_or_default();
            ctx = Some(Ctx {
                owner: (id, class.clone()),
                spatial: if spatial { Some(id) } else { None },
                storey: if class == "IfcBuildingStorey" {
                    Some(id)
                } else {
                    prev.storey
                },
                space: if class == "IfcSpace" {
                    Some(id)
                } else {
                    prev.space
                },
            });
        }
        // Geometry on this node belongs to the nearest element.
        if let (Some(mesh), Some(c)) = (attrs.get(MESH), &ctx) {
            let invisible = attrs
                .get(VISIBILITY)
                .and_then(|v| v.get("visibility"))
                .and_then(Value::as_str)
                == Some("invisible");
            if !invisible && let Some(wm) = mesh_of(mesh, &m, c, attrs) {
                if let Some(e) = self.entities.iter_mut().find(|e| e.entity_id == c.owner.0) {
                    e.has_geometry = true;
                }
                self.meshes.push(wm);
            }
        }
        for (k, child) in &r.children {
            let cattrs = resolve(nodes, child, 0, memo).attrs;
            self.walk(
                nodes,
                memo,
                child,
                Some(k),
                depth + 1,
                m,
                ctx.clone(),
                &cattrs,
            );
        }
    }

    fn finish(&mut self) -> DataModel {
        let project_id = self
            .spatial
            .iter()
            .find(|n| n.type_name == "IFCPROJECT")
            .map(|n| n.entity_id)
            .unwrap_or(0);
        // Paths in the tree: parent path + name.
        let by_id: HashMap<u32, usize> = self
            .spatial
            .iter()
            .enumerate()
            .map(|(i, n)| (n.entity_id, i))
            .collect();
        let paths: Vec<(u16, String)> = (0..self.spatial.len())
            .map(|i| {
                let mut parts = Vec::new();
                let mut cur = Some(i);
                while let Some(c) = cur {
                    parts.push(self.spatial[c].name.clone().unwrap_or_default());
                    cur = by_id.get(&self.spatial[c].parent_id).copied();
                    if parts.len() > 32 {
                        break;
                    }
                }
                parts.reverse();
                (parts.len().saturating_sub(1) as u16, parts.join("/"))
            })
            .collect();
        for (n, (level, p)) in self.spatial.iter_mut().zip(paths) {
            n.level = level;
            n.path = p;
        }
        DataModel {
            entities: std::mem::take(&mut self.entities),
            property_sets: std::mem::take(&mut self.psets),
            quantity_sets: Vec::new(),
            relationships: std::mem::take(&mut self.rels),
            classifications: Vec::new(),
            materials: Vec::new(),
            documents: Vec::new(),
            spatial_hierarchy: SpatialHierarchyData {
                nodes: std::mem::take(&mut self.spatial),
                project_id,
                element_to_storey: std::mem::take(&mut self.element_to_storey),
                element_to_building: Vec::new(),
                element_to_site: Vec::new(),
                element_to_space: std::mem::take(&mut self.element_to_space),
            },
            refused: None,
        }
    }
}

#[derive(Clone, Default)]
struct Ctx {
    owner: (u32, String),
    spatial: Option<u32>,
    storey: Option<u32>,
    space: Option<u32>,
}

fn mesh_of(mesh: &Value, m: &M4, c: &Ctx, attrs: &Map<String, Value>) -> Option<WorldMesh> {
    let points = mesh.get("points")?.as_array()?;
    let positions: Vec<[f64; 3]> = points
        .iter()
        .filter_map(|p| {
            let a = p.as_array()?;
            Some(apply(
                m,
                [
                    a.first()?.as_f64()?,
                    a.get(1)?.as_f64()?,
                    a.get(2).and_then(Value::as_f64).unwrap_or(0.0),
                ],
            ))
        })
        .collect();
    let idx: Vec<u32> = mesh
        .get("faceVertexIndices")?
        .as_array()?
        .iter()
        .filter_map(|v| v.as_u64().map(|x| x as u32))
        .collect();
    let counts: Option<Vec<usize>> =
        mesh.get("faceVertexCounts")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_u64().map(|x| x as usize))
                    .collect()
            });
    let mut indices = Vec::with_capacity(idx.len());
    match counts {
        Some(counts) if counts.iter().any(|c| *c != 3) => {
            let mut at = 0;
            for n in counts {
                for k in 1..n.saturating_sub(1) {
                    if at + k + 1 < idx.len() {
                        indices.extend_from_slice(&[idx[at], idx[at + k], idx[at + k + 1]]);
                    }
                }
                at += n;
            }
        }
        _ => indices = idx[..idx.len() / 3 * 3].to_vec(),
    }
    let n = positions.len() as u32;
    if indices.is_empty() || indices.iter().any(|i| *i >= n) {
        return None;
    }
    let rgb = attrs
        .get(COLOR)
        .and_then(Value::as_array)
        .map(|a| [0, 1, 2].map(|i| a.get(i).and_then(Value::as_f64).unwrap_or(0.8) as f32));
    let alpha = attrs.get(OPACITY).and_then(Value::as_f64).unwrap_or(1.0) as f32;
    let style_color = rgb
        .map(|c| [c[0], c[1], c[2], alpha])
        .unwrap_or([0.8, 0.8, 0.8, alpha]);
    Some(WorldMesh {
        express_id: c.owner.0,
        class: c.owner.1.clone(),
        global_id: None,
        name: None,
        style_color,
        positions,
        normals: Vec::new(),
        indices,
    })
}
