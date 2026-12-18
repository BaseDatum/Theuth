//! OpenUSD (`.usda` text, `.usdc` crate binary, `.usd` either, `.usdz` package) through the pure-Rust `openusd`
//! composition engine with the `openusd-schemas` registry (so schema fallbacks resolve). The composed stage is
//! walked depth-first, through instance proxies: every `Mesh` (fan-triangulated, split by `materialBind`
//! GeomSubsets) and the implicit gprims `Cube`, `Sphere`, `Cylinder`, `Cone`, `Capsule` (and their `_1` variants)
//! and `Plane` (tessellated) become one world-space part each. Colour is the bound material's
//! `inputs:diffuseColor`, else the `displayColor` primvar (averaged). Invisible prims and `guide` / `proxy`
//! purposes are left out; `upAxis` and `metersPerUnit` map the stage to the Z-up scene unit.

use std::collections::{BTreeMap, HashMap};
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use formats::{Ctx, FmtError};
use openusd::gf::{Mat4d, Vec3d, Vec3f};
use openusd::sdf;
use openusd::tf::Token;
use openusd::usd::{Prim, PrimPredicate, Stage, TimeCode};
use openusd_schemas::geom::{self, Primvar, StageMetadata, XformCache};
use serde_json::{Map, Value, json};

use crate::import::{self, Mat4, Up, apply, det3, fan};
use crate::meshio::MAX_MESH_FILE;
use crate::model::{Part, Scene};

/// Prims walked before the stage is refused as too large.
const MAX_PRIMS: usize = 2_000_000;
/// Triangles across the scene before the stage is refused as too large.
const MAX_TRIANGLES: usize = 50_000_000;
/// Segments around the axis of a tessellated sphere / cylinder / cone / capsule.
const SEGMENTS: usize = 32;
/// Prims searched below a bound material for a shader's `inputs:diffuseColor`.
const MAX_MATERIAL_PRIMS: usize = 256;
/// Composition errors listed in the summary.
const MAX_ERRORS: usize = 50;

/// Prim types that only group, bind or shade: neither geometry nor a skipped feature.
const STRUCTURAL: &[&str] = &[
    "",
    "Xform",
    "Scope",
    "GeomSubset",
    "Material",
    "Shader",
    "NodeGraph",
    "SkelRoot",
];

pub fn sniff(head: &[u8]) -> u8 {
    if head.starts_with(b"PXR-USDC") || head.starts_with(b"#usda") {
        return 100;
    }
    if head.starts_with(b"PK\x03\x04") && head.len() >= 30 {
        let n = u16::from_le_bytes([head[26], head[27]]) as usize;
        if let Some(name) = head.get(30..30 + n) {
            let name = String::from_utf8_lossy(name).to_ascii_lowercase();
            if [".usda", ".usdc", ".usd"].iter().any(|e| name.ends_with(e)) {
                return 95;
            }
        }
    }
    0
}

fn perr(e: impl std::fmt::Display) -> FmtError {
    FmtError::Parse(format!("USD: {e}"))
}

fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

pub fn load(path: &Path, ctx: &Ctx) -> Result<(Scene, Map<String, Value>), FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_MESH_FILE {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; USD files above {MAX_MESH_FILE} bytes are not loaded"
        )));
    }
    let mut head = Vec::with_capacity(8);
    std::fs::File::open(path)?.take(8).read_to_end(&mut head)?;
    let encoding = if head.starts_with(b"PXR-USDC") {
        "usdc (binary crate)"
    } else if head.starts_with(b"#usda") {
        "usda (text)"
    } else if head.starts_with(b"PK") {
        "usdz (package)"
    } else {
        "unknown"
    };
    let abs = std::path::absolute(path)?;
    let root = abs
        .to_str()
        .ok_or_else(|| FmtError::Unsupported("USD: the file path is not valid UTF-8".into()))?;
    let (scene, mut meta) = match catch_unwind(AssertUnwindSafe(|| load_stage(root, ctx))) {
        Ok(r) => r?,
        Err(p) => {
            return Err(FmtError::Parse(format!(
                "USD reader panicked: {}",
                panic_message(p.as_ref())
            )));
        }
    };
    meta.insert("encoding".into(), json!(encoding));
    Ok((scene, meta))
}

/// A prim waiting in the walk, with what it inherits from its ancestors.
struct Visit {
    prim: Prim,
    parent: Option<String>,
    hidden: bool,
    purpose: Option<String>,
    binding: Option<sdf::Path>,
}

/// A bound material: its display name and the colour found in its shaders.
#[derive(Clone)]
struct Material {
    name: String,
    color: Option<[f32; 4]>,
}

struct Loader<'a> {
    stage: &'a Stage,
    ctx: &'a Ctx,
    time: TimeCode,
    up: Up,
    xf: XformCache,
    parts: Vec<Part>,
    triangles: usize,
    materials: HashMap<String, Material>,
    material_order: Vec<String>,
    notes: Vec<String>,
}

fn load_stage(root: &str, ctx: &Ctx) -> Result<(Scene, Map<String, Value>), FmtError> {
    let stage = Stage::builder()
        .schema_registry(openusd_schemas::schema_registry())
        .open(root)
        .map_err(perr)?;

    let up_token = stage.up_axis().map_err(perr)?;
    let mut notes = Vec::new();
    let (up, up_label) = match up_token.as_ref().map(Token::as_str) {
        Some("Z") => (Up::Z, "Z".to_string()),
        Some("Y") => (Up::Y, "Y (converted to Z-up)".to_string()),
        None => (
            Up::Y,
            "Y (not authored; USD fallback, converted to Z-up)".to_string(),
        ),
        Some(other) => {
            notes.push(format!("upAxis {other:?} is neither Y nor Z; read as Y"));
            (Up::Y, format!("{other} (read as Y, converted to Z-up)"))
        }
    };
    let authored_mpu = stage.meters_per_unit().map_err(perr)?;
    let mpu = authored_mpu.unwrap_or(geom::linear_units::CENTIMETERS);
    let time = if stage.has_authored_time_code_range() {
        TimeCode::new(stage.start_time_code())
    } else {
        TimeCode::EARLIEST
    };

    let mut ld = Loader {
        stage: &stage,
        ctx,
        time,
        up,
        xf: XformCache::new(time),
        parts: Vec::new(),
        triangles: 0,
        materials: HashMap::new(),
        material_order: Vec::new(),
        notes,
    };

    let mut by_type: BTreeMap<String, usize> = BTreeMap::new();
    let mut skipped: BTreeMap<String, usize> = BTreeMap::new();
    let mut hierarchy = Vec::new();
    let (mut prims, mut meshes, mut gprims, mut instances, mut invisible, mut purpose_skipped) =
        (0usize, 0, 0, 0, 0, 0);

    let root_prim = stage.prim(sdf::Path::abs_root()).map_err(perr)?;
    let mut stack: Vec<Visit> = root_prim
        .filtered_children(PrimPredicate::DEFAULT_PROXIES)
        .map_err(perr)?
        .into_iter()
        .rev()
        .map(|prim| Visit {
            prim,
            parent: None,
            hidden: false,
            purpose: None,
            binding: None,
        })
        .collect();

    while let Some(v) = stack.pop() {
        ctx.check_deadline()?;
        prims += 1;
        if prims > MAX_PRIMS {
            return Err(FmtError::TooLarge(format!(
                "USD stage has more than {MAX_PRIMS} prims"
            )));
        }
        let prim = &v.prim;
        let path = prim.path().to_string();
        let ty = prim
            .type_name()
            .map_err(perr)?
            .map(|t| t.as_str().to_string())
            .unwrap_or_default();
        *by_type
            .entry(if ty.is_empty() {
                "(untyped)".into()
            } else {
                ty.clone()
            })
            .or_default() += 1;
        if prim.is_instance().map_err(perr)? {
            instances += 1;
        }
        if hierarchy.len() < ctx.max_rows {
            hierarchy.push(json!({"path": path, "parent": v.parent, "type": ty}));
        }

        let hidden = v.hidden || ld.token(prim, "visibility")?.as_deref() == Some("invisible");
        let purpose = match prim
            .attribute("purpose")
            .has_authored_value()
            .map_err(perr)?
        {
            true => ld.token(prim, "purpose")?,
            false => v.purpose.clone(),
        };
        let binding = binding_of(prim).or_else(|| v.binding.clone());

        let handled = matches!(
            ty.as_str(),
            "Mesh"
                | "Cube"
                | "Sphere"
                | "Cylinder"
                | "Cylinder_1"
                | "Cone"
                | "Capsule"
                | "Capsule_1"
                | "Plane"
        );
        if handled {
            if hidden {
                invisible += 1;
            } else if matches!(purpose.as_deref(), Some("guide" | "proxy")) {
                purpose_skipped += 1;
            } else if ty == "Mesh" {
                meshes += 1;
                ld.mesh(prim, &path, binding.as_ref())?;
            } else {
                gprims += 1;
                ld.gprim(prim, &path, &ty, binding.as_ref())?;
            }
        } else if !STRUCTURAL.contains(&ty.as_str()) {
            *skipped.entry(ty.clone()).or_default() += 1;
        }

        let children = prim
            .filtered_children(PrimPredicate::DEFAULT_PROXIES)
            .map_err(perr)?;
        for child in children.into_iter().rev() {
            stack.push(Visit {
                prim: child,
                parent: Some(path.clone()),
                hidden,
                purpose: purpose.clone(),
                binding: binding.clone(),
            });
        }
    }

    if invisible > 0 {
        ld.notes
            .push(format!("{invisible} invisible gprim(s) left out"));
    }
    if purpose_skipped > 0 {
        ld.notes.push(format!(
            "{purpose_skipped} gprim(s) with purpose guide/proxy left out"
        ));
    }
    if by_type.keys().any(|t| t.starts_with("Skel")) {
        ld.notes.push(
            "skinning and skeletal animation ignored: skinned meshes are read at their rest points"
                .into(),
        );
    }
    if instances > 0 {
        ld.notes.push(format!(
            "{instances} instance(s) expanded through instance proxies"
        ));
    }
    if !skipped.is_empty() {
        ld.notes.push(format!(
            "prim types not converted to geometry (points, curves, NURBS, point instancers, lights, cameras, \
             skeletons, volumes, ...): {}",
            skipped.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    }

    let errors: Vec<String> = stage
        .composition_errors()
        .iter()
        .take(MAX_ERRORS)
        .map(ToString::to_string)
        .collect();
    let materials: Vec<Value> = ld
        .material_order
        .iter()
        .take(ctx.max_rows)
        .filter_map(|k| ld.materials.get(k).map(|m| (k, m)))
        .map(|(k, m)| json!({"path": k, "name": m.name, "color": m.color}))
        .collect();

    let mut meta = Map::new();
    meta.insert("up_axis".into(), json!(up_label));
    meta.insert("meters_per_unit".into(), json!(mpu));
    meta.insert(
        "unit".into(),
        json!({"name": unit_name(mpu), "meters_per_unit": mpu, "authored": authored_mpu.is_some()}),
    );
    meta.insert(
        "default_prim".into(),
        json!(stage.default_prim().map(|t| t.as_str().to_string())),
    );
    if !time.is_earliest() {
        meta.insert("time_code".into(), json!(time.value()));
    }
    meta.insert(
        "counts".into(),
        json!({"prims": prims, "meshes": meshes, "gprims": gprims, "materials": ld.material_order.len(),
               "instances": instances, "by_type": by_type}),
    );
    meta.insert("materials".into(), Value::Array(materials));
    if prims > hierarchy.len() {
        meta.insert("hierarchy_truncated".into(), json!(true));
    }
    meta.insert("hierarchy".into(), Value::Array(hierarchy));
    meta.insert("composition_errors".into(), json!(errors));
    if !skipped.is_empty() {
        meta.insert("skipped".into(), json!(skipped));
    }
    meta.insert("notes".into(), json!(ld.notes));

    let (units, k) = import::scene_unit(mpu);
    let mut scene = Scene {
        parts: ld.parts,
        units,
    };
    import::scale_scene(&mut scene, k);
    Ok((scene, meta))
}

/// The first target of the prim's own `material:binding`.
fn binding_of(prim: &Prim) -> Option<sdf::Path> {
    prim.relationship("material:binding")
        .targets()
        .ok()?
        .into_iter()
        .next()
}

fn to_mat4(m: &Mat4d) -> Mat4 {
    let a = &m.0;
    [
        [a[0], a[1], a[2], a[3]],
        [a[4], a[5], a[6], a[7]],
        [a[8], a[9], a[10], a[11]],
        [a[12], a[13], a[14], a[15]],
    ]
}

fn average(colors: &[Vec3f]) -> Option<[f32; 3]> {
    if colors.is_empty() {
        return None;
    }
    let n = colors.len() as f32;
    let s = colors
        .iter()
        .fold([0.0f32; 3], |a, c| [a[0] + c.x, a[1] + c.y, a[2] + c.z]);
    Some([s[0] / n, s[1] / n, s[2] / n])
}

impl Loader<'_> {
    fn token(&self, prim: &Prim, name: &str) -> Result<Option<String>, FmtError> {
        Ok(prim
            .attribute(name)
            .get_at::<Token>(self.time)
            .map_err(perr)?
            .map(|t| t.as_str().to_string()))
    }

    fn double(&self, prim: &Prim, name: &str, fallback: f64) -> Result<f64, FmtError> {
        let v = prim
            .attribute(name)
            .get_at::<f64>(self.time)
            .map_err(perr)?
            .unwrap_or(fallback);
        Ok(if v.is_finite() { v.abs() } else { fallback })
    }

    fn ints(&self, prim: &Prim, name: &str) -> Result<Vec<i32>, FmtError> {
        Ok(prim
            .attribute(name)
            .get_at::<Vec<i32>>(self.time)
            .map_err(perr)?
            .unwrap_or_default())
    }

    /// `displayColor` (and `displayOpacity`) averaged over its values, indices applied.
    fn display_color(&self, prim: &Prim) -> Option<[f32; 4]> {
        let pv = Primvar::from_attribute(prim.attribute("primvars:displayColor"))?;
        let c = average(&pv.flattened::<Vec<Vec3f>>(self.time).ok()??)?;
        let alpha = Primvar::from_attribute(prim.attribute("primvars:displayOpacity"))
            .and_then(|o| o.flattened::<Vec<f32>>(self.time).ok().flatten())
            .filter(|o| !o.is_empty())
            .map_or(1.0, |o| o.iter().sum::<f32>() / o.len() as f32);
        Some([c[0], c[1], c[2], alpha.clamp(0.0, 1.0)])
    }

    /// The material at `target`, read once: its name and the first shader `inputs:diffuseColor` below it.
    fn material(&mut self, target: &sdf::Path) -> Material {
        let key = target.to_string();
        if let Some(m) = self.materials.get(&key) {
            return m.clone();
        }
        let name = target.name().unwrap_or(&key).to_string();
        let mut color = None;
        if let Ok(m) = self.stage.prim(target.clone()) {
            let mut stack = vec![m];
            let mut seen = 0;
            while let Some(p) = stack.pop() {
                seen += 1;
                if seen > MAX_MATERIAL_PRIMS {
                    break;
                }
                if let Ok(Some(c)) = p
                    .attribute("inputs:diffuseColor")
                    .get_at::<Vec3f>(self.time)
                {
                    let a = p
                        .attribute("inputs:opacity")
                        .get_at::<f32>(self.time)
                        .ok()
                        .flatten()
                        .unwrap_or(1.0);
                    color = Some([c.x, c.y, c.z, a.clamp(0.0, 1.0)]);
                    break;
                }
                if let Ok(children) = p.children() {
                    stack.extend(children.into_iter().rev());
                }
            }
        }
        let m = Material { name, color };
        self.materials.insert(key.clone(), m.clone());
        self.material_order.push(key);
        m
    }

    /// Material name and colour for a gprim: the bound material's colour, else the gprim's `displayColor`.
    fn look(
        &mut self,
        prim: &Prim,
        binding: Option<&sdf::Path>,
    ) -> (Option<String>, Option<[f32; 4]>) {
        let mat = binding.map(|b| self.material(b));
        let color = mat
            .as_ref()
            .and_then(|m| m.color)
            .or_else(|| self.display_color(prim));
        (mat.map(|m| m.name), color)
    }

    /// World transform of `prim` and whether its triangles flip (mirroring xor `leftHanded`).
    fn placement(&mut self, prim: &Prim) -> Result<(Mat4, bool), FmtError> {
        let world = to_mat4(&self.xf.local_to_world_transform(prim).map_err(perr)?);
        let left = self.token(prim, "orientation")?.as_deref() == Some("leftHanded");
        Ok((world, (det3(&world) < 0.0) ^ left))
    }

    fn push(
        &mut self,
        name: String,
        local: &[[f64; 3]],
        mut tris: Vec<[u32; 3]>,
        world: &Mat4,
        flip: bool,
        look: (Option<String>, Option<[f32; 4]>),
    ) -> Result<(), FmtError> {
        self.triangles += tris.len();
        if self.triangles > MAX_TRIANGLES {
            return Err(FmtError::TooLarge(format!(
                "USD stage has more than {MAX_TRIANGLES} triangles"
            )));
        }
        if flip {
            for t in &mut tris {
                t.swap(1, 2);
            }
        }
        let positions = local
            .iter()
            .map(|p| self.up.to_z_up(apply(world, *p)))
            .collect();
        self.parts.push(Part {
            name,
            positions,
            triangles: tris,
            color: look.1,
            material: look.0,
        });
        Ok(())
    }

    fn points(&self, prim: &Prim) -> Result<Vec<[f64; 3]>, FmtError> {
        let attr = prim.attribute("points");
        if let Some(p) = attr.get_at::<Vec<Vec3f>>(self.time).map_err(perr)? {
            return Ok(p
                .iter()
                .map(|v| [v.x as f64, v.y as f64, v.z as f64])
                .collect());
        }
        Ok(attr
            .get_at::<Vec<Vec3d>>(self.time)
            .map_err(perr)?
            .unwrap_or_default()
            .iter()
            .map(|v| [v.x, v.y, v.z])
            .collect())
    }

    fn mesh(
        &mut self,
        prim: &Prim,
        path: &str,
        binding: Option<&sdf::Path>,
    ) -> Result<(), FmtError> {
        let points = self.points(prim)?;
        if points.len() > u32::MAX as usize {
            return Err(FmtError::TooLarge(format!(
                "{path}: {} points",
                points.len()
            )));
        }
        let counts = self.ints(prim, "faceVertexCounts")?;
        let indices = self.ints(prim, "faceVertexIndices")?;

        // Faces bound to their own material through `materialBind` GeomSubsets: group 0 is the mesh's own.
        let mut face_group = vec![0u32; counts.len()];
        let mut groups: Vec<(String, Option<sdf::Path>)> =
            vec![(path.to_string(), binding.cloned())];
        for child in prim.children().map_err(perr)? {
            if child.type_name().map_err(perr)?.as_ref().map(Token::as_str) != Some("GeomSubset") {
                continue;
            }
            let Some(target) = binding_of(&child) else {
                continue;
            };
            let family = self.token(&child, "familyName")?;
            let element = self.token(&child, "elementType")?;
            if family.as_deref().is_some_and(|f| f != "materialBind")
                || element.as_deref().is_some_and(|e| e != "face")
            {
                continue;
            }
            let g = groups.len() as u32;
            for i in self.ints(&child, "indices")? {
                if let Some(slot) = usize::try_from(i).ok().and_then(|i| face_group.get_mut(i)) {
                    *slot = g;
                }
            }
            groups.push((child.path().to_string(), Some(target)));
        }

        let mut tris: Vec<Vec<[u32; 3]>> = vec![Vec::new(); groups.len()];
        let mut face = Vec::new();
        let mut offset = 0usize;
        let mut short = false;
        for (fi, &c) in counts.iter().enumerate() {
            if fi.is_multiple_of(65_536) {
                self.ctx.check_deadline()?;
            }
            let end = usize::try_from(c)
                .ok()
                .and_then(|c| offset.checked_add(c))
                .filter(|&e| e <= indices.len());
            let Some(end) = end else {
                short = true;
                break;
            };
            face.clear();
            face.extend(
                indices[offset..end]
                    .iter()
                    .map(|&i| u32::try_from(i).unwrap_or(u32::MAX)),
            );
            fan(&face, points.len(), &mut tris[face_group[fi] as usize]);
            offset = end;
        }
        if short {
            self.notes.push(format!(
                "{path}: faceVertexCounts run past faceVertexIndices; trailing faces dropped"
            ));
        }

        let (world, flip) = self.placement(prim)?;
        let own_look = self.look(prim, binding);
        let used: Vec<usize> = (0..groups.len()).filter(|&g| !tris[g].is_empty()).collect();
        if used.len() <= 1 {
            let g = used.first().copied().unwrap_or(0);
            let look = if g == 0 {
                own_look
            } else {
                self.subset_look(&groups[g].1, &own_look)
            };
            let name = groups[g].0.clone();
            return self.push(
                name,
                &points,
                std::mem::take(&mut tris[g]),
                &world,
                flip,
                look,
            );
        }
        for g in used {
            let look = if g == 0 {
                own_look.clone()
            } else {
                self.subset_look(&groups[g].1, &own_look)
            };
            let (local, t) = compact(&points, std::mem::take(&mut tris[g]));
            let name = groups[g].0.clone();
            self.push(name, &local, t, &world, flip, look)?;
        }
        Ok(())
    }

    fn subset_look(
        &mut self,
        target: &Option<sdf::Path>,
        own: &(Option<String>, Option<[f32; 4]>),
    ) -> (Option<String>, Option<[f32; 4]>) {
        match target {
            Some(t) => {
                let m = self.material(t);
                (Some(m.name), m.color.or(own.1))
            }
            None => own.clone(),
        }
    }

    fn gprim(
        &mut self,
        prim: &Prim,
        path: &str,
        ty: &str,
        binding: Option<&sdf::Path>,
    ) -> Result<(), FmtError> {
        let axis = self.token(prim, "axis")?;
        let (pts, tris) = match ty {
            "Cube" => cube(self.double(prim, "size", 2.0)?),
            "Sphere" => {
                let r = self.double(prim, "radius", 1.0)?;
                revolve(&sphere_profile(r), SEGMENTS)
            }
            "Cylinder" | "Cylinder_1" | "Cone" | "Capsule" | "Capsule_1" => {
                let capsule = ty.starts_with("Capsule");
                let (r_default, h_default) = if capsule { (0.5, 1.0) } else { (1.0, 2.0) };
                let h = self.double(prim, "height", h_default)? / 2.0;
                let (rb, rt) = if ty.ends_with("_1") {
                    (
                        self.double(prim, "radiusBottom", r_default)?,
                        self.double(prim, "radiusTop", r_default)?,
                    )
                } else {
                    let r = self.double(prim, "radius", r_default)?;
                    (r, if ty == "Cone" { 0.0 } else { r })
                };
                let profile = if capsule {
                    capsule_profile(rb, rt, h)
                } else {
                    vec![(0.0, -h), (rb, -h), (rt, h), (0.0, h)]
                };
                let (p, t) = revolve(&profile, SEGMENTS);
                (
                    p.into_iter().map(|p| along(p, axis.as_deref())).collect(),
                    t,
                )
            }
            "Plane" => {
                let (w, l) = (
                    self.double(prim, "width", 2.0)? / 2.0,
                    self.double(prim, "length", 2.0)? / 2.0,
                );
                let p = [[-w, -l, 0.0], [w, -l, 0.0], [w, l, 0.0], [-w, l, 0.0]];
                (
                    p.into_iter().map(|p| along(p, axis.as_deref())).collect(),
                    vec![[0, 1, 2], [0, 2, 3]],
                )
            }
            _ => return Ok(()),
        };
        let (world, flip) = self.placement(prim)?;
        let look = self.look(prim, binding);
        self.push(path.to_string(), &pts, tris, &world, flip, look)
    }
}

/// Keep only the points `tris` use, renumbered.
fn compact(points: &[[f64; 3]], mut tris: Vec<[u32; 3]>) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let mut map: HashMap<u32, u32> = HashMap::new();
    let mut out = Vec::new();
    for t in &mut tris {
        for i in t.iter_mut() {
            *i = *map.entry(*i).or_insert_with(|| {
                out.push(points[*i as usize]);
                (out.len() - 1) as u32
            });
        }
    }
    (out, tris)
}

/// A point built around +Z, turned (by a proper rotation) to run along the gprim's `axis`.
fn along(p: [f64; 3], axis: Option<&str>) -> [f64; 3] {
    match axis {
        Some("X") => [p[2], p[0], p[1]],
        Some("Y") => [p[1], p[2], p[0]],
        _ => p,
    }
}

/// Axis-aligned cube of edge `s` centred on the origin, outward-wound.
fn cube(s: f64) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let h = s / 2.0;
    let pts = (0..8)
        .map(|i| {
            [
                if i & 1 != 0 { h } else { -h },
                if i & 2 != 0 { h } else { -h },
                if i & 4 != 0 { h } else { -h },
            ]
        })
        .collect();
    let quads = [
        [0, 2, 3, 1],
        [4, 5, 7, 6],
        [0, 1, 5, 4],
        [2, 6, 7, 3],
        [0, 4, 6, 2],
        [1, 3, 7, 5],
    ];
    let tris = quads
        .iter()
        .flat_map(|q| [[q[0], q[1], q[2]], [q[0], q[2], q[3]]])
        .collect();
    (pts, tris)
}

fn sphere_profile(r: f64) -> Vec<(f64, f64)> {
    let stacks = SEGMENTS / 2;
    let mut p = vec![(0.0, -r)];
    p.extend((1..stacks).map(|i| {
        let phi = -FRAC_PI_2 + PI * i as f64 / stacks as f64;
        (r * phi.cos(), r * phi.sin())
    }));
    p.push((0.0, r));
    p
}

/// A capsule: a cylinder of half-height `h` capped by hemispheres of radius `rb` (bottom) and `rt` (top).
fn capsule_profile(rb: f64, rt: f64, h: f64) -> Vec<(f64, f64)> {
    let q = SEGMENTS / 4;
    let mut p = vec![(0.0, -h - rb)];
    p.extend((1..=q).map(|i| {
        let phi = -FRAC_PI_2 + FRAC_PI_2 * i as f64 / q as f64;
        (rb * phi.cos(), -h + rb * phi.sin())
    }));
    p.extend((0..q).map(|i| {
        let phi = FRAC_PI_2 * i as f64 / q as f64;
        (rt * phi.cos(), h + rt * phi.sin())
    }));
    p.push((0.0, h + rt));
    p
}

/// Surface of revolution about +Z through the `(radius, z)` profile, bottom to top; a zero radius is a pole
/// (one vertex), so a profile that starts and ends on the axis is closed. Triangles face outward.
fn revolve(profile: &[(f64, f64)], n: usize) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let mut pts = Vec::new();
    let mut rings = Vec::with_capacity(profile.len());
    for &(r, z) in profile {
        let start = pts.len() as u32;
        let pole = r <= 0.0;
        if pole {
            pts.push([0.0, 0.0, z]);
        } else {
            pts.extend((0..n).map(|j| {
                let a = TAU * j as f64 / n as f64;
                [r * a.cos(), r * a.sin(), z]
            }));
        }
        rings.push((start, pole));
    }
    let n = n as u32;
    let mut tris = Vec::new();
    for w in rings.windows(2) {
        let ((lo, lo_pole), (hi, hi_pole)) = (w[0], w[1]);
        for j in 0..n {
            let k = (j + 1) % n;
            let (a, b) = if lo_pole { (lo, lo) } else { (lo + j, lo + k) };
            let (c, d) = if hi_pole { (hi, hi) } else { (hi + k, hi + j) };
            if a != b {
                tris.push([a, b, c]);
            }
            if c != d {
                tris.push([a, c, d]);
            }
        }
    }
    (pts, tris)
}

fn unit_name(mpu: f64) -> &'static str {
    use geom::linear_units::*;
    let names = [
        (NANOMETERS, "nanometers"),
        (MICROMETERS, "micrometers"),
        (MILLIMETERS, "millimeters"),
        (CENTIMETERS, "centimeters"),
        (METERS, "meters"),
        (KILOMETERS, "kilometers"),
        (INCHES, "inches"),
        (FEET, "feet"),
        (YARDS, "yards"),
        (MILES, "miles"),
    ];
    names
        .iter()
        .find(|(v, _)| are(mpu, *v, EPSILON))
        .map_or("custom", |(_, n)| n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::stats;

    #[test]
    fn sniff_magic() {
        assert_eq!(sniff(b"PXR-USDC\0\0"), 100);
        assert_eq!(sniff(b"#usda 1.0\n"), 100);
        let mut zip = b"PK\x03\x04".to_vec();
        zip.resize(26, 0);
        zip.extend_from_slice(&10u16.to_le_bytes());
        zip.extend_from_slice(&[0, 0]);
        zip.extend_from_slice(b"scene.usdc");
        assert_eq!(sniff(&zip), 95);
        assert_eq!(sniff(b"solid x"), 0);
        assert_eq!(sniff(b"PK\x03\x04"), 0);
    }

    #[test]
    fn gprims_are_closed() {
        for (p, t) in [
            cube(2.0),
            revolve(&sphere_profile(1.0), SEGMENTS),
            revolve(&capsule_profile(0.5, 0.5, 0.5), SEGMENTS),
            revolve(
                &[(0.0, -1.0), (1.0, -1.0), (1.0, 1.0), (0.0, 1.0)],
                SEGMENTS,
            ),
            revolve(&[(0.0, -1.0), (1.0, -1.0), (0.0, 1.0)], SEGMENTS),
        ] {
            let part = Part {
                positions: p,
                triangles: t,
                ..Part::default()
            };
            let s = stats(&[&part]);
            assert!(s.topology.oriented(), "{:?}", s.topology);
            assert!(s.volume.unwrap() > 0.0);
        }
    }
}
