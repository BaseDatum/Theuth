//! `forma` modeling kernel adapter behind [`Kernel`] (contract §3, design §10).
//!
//! Upstream bugs avoided in this adapter:
//! - forma #57 (`forma-cli` ignores `--out` extension): we never link `forma-cli`;
//!   we write GLB/OBJ/3MF directly from [`Model`] and call `sculta_core::export`
//!   directly for STL/STEP/SVG, naming artifacts ourselves.
//! - forma #58 (`Scene::merged_mesh(None)` returns only the last modified part):
//!   we NEVER call `Scene::merged_mesh(None)`. We extract every part via
//!   `part_names()` + `get_part()`, and for CPU rendering / single-mesh exports we
//!   build the union ourselves with `PolyMesh::new()` + `PolyMesh::append_mesh`.

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
#[cfg(all(feature = "manifold", not(target_os = "ios")))]
use std::time::{Duration, Instant};

use sculta_core::Scene;
use sculta_core::analytic::{
    AnalyticSurface as FormaAnalyticSurface, SurfaceRef as FormaSurfaceRef,
};
use sculta_core::math::Vec3;
use sculta_core::mesh::{Material as FormaMaterial, PolyMesh};
use sculta_core::units::Unit as FormaUnit;
use sculta_lang::Dialect as FormaDialect;

use crate::backend::{
    CpuRenderOpts, CpuView, Dialect, EvalOpts, EvalOutput, Format, Kernel, KernelError,
};
#[cfg(all(feature = "manifold", not(target_os = "ios")))]
use crate::limits::DEFAULT_EVAL_MS;
use crate::limits::{HARD_MAX_PREVIEW_SIZE, MIN_PREVIEW_SIZE};
use crate::scene::{
    AnalyticSurface, BBox, BrepFace, Material, Model, Part, PartBrep, SurfaceRef, Unit,
};

/// Pure-Rust `forma` CSG/export/CPU-render kernel.
#[derive(Clone, Copy, Debug, Default)]
pub struct FormaKernel;

impl FormaKernel {
    /// Construct a new [`FormaKernel`].
    pub const fn new() -> Self {
        Self
    }

    /// Test hook: replay `src` directly through the Manifold CSG fallback path so fallback
    /// semantics remain exercised even after `sculta` solves former fallback cases natively.
    #[cfg(all(feature = "manifold", not(target_os = "ios")))]
    #[doc(hidden)]
    pub fn eval_observed_force_manifold_fallback(
        &self,
        src: &str,
        dialect: Dialect,
        opts: &EvalOpts,
    ) -> Result<EvalOutput, KernelError> {
        let eval_deadline = opts
            .deadline
            .unwrap_or_else(|| Instant::now() + Duration::from_millis(DEFAULT_EVAL_MS));
        let (fb_scene, _) = init_eval_scene(opts)?;
        let fb = super::manifold_fallback::eval_with_manifold_fallback_forced(
            src,
            dialect,
            opts,
            fb_scene,
            eval_deadline,
        )?
        .ok_or_else(|| KernelError::Failed("forced manifold fallback did not trigger".into()))?;
        finish_eval_output(&fb.scene, src, opts, Some(fb.observation), fb.warnings)
    }
}

fn finish_eval_output(
    scene: &Scene,
    src: &str,
    opts: &EvalOpts,
    observation: Option<String>,
    warnings: Vec<String>,
) -> Result<EvalOutput, KernelError> {
    let names = scene.part_names();
    if names.is_empty() {
        return Err(KernelError::Failed(
            "script evaluated cleanly but produced no named parts".into(),
        ));
    }

    let mut parts = Vec::with_capacity(names.len());
    let mut bbox = BBox::EMPTY;
    for name in names {
        let mesh = scene
            .get_part(&name)
            .map_err(|e| KernelError::Failed(format!("read part '{name}': {e}")))?;

        let part = polymesh_to_part(name, mesh);
        let tri_count = part.indices.len() / 3;
        if opts.max_faces_per_part > 0
            && (mesh.faces.len() > opts.max_faces_per_part || tri_count > opts.max_faces_per_part)
        {
            let faces = mesh.faces.len().max(tri_count);
            return Err(KernelError::Refused(format!(
                "part `{}` has {faces} faces; max_faces_per_part is {} — simplify the geometry or raise agent.three_d.max_faces_per_part",
                part.name, opts.max_faces_per_part
            )));
        }
        for &v in &part.verts {
            bbox.include(v);
        }
        parts.push(part);
    }

    if bbox.is_empty() {
        bbox = BBox {
            min: [0.0; 3],
            max: [0.0; 3],
        };
    }

    let model = Model {
        parts,
        unit: from_forma_unit(scene.unit),
        bbox,
        source: (!src.trim().is_empty()).then(|| src.to_owned()),
    };

    Ok(EvalOutput {
        model,
        observation,
        warnings,
    })
}

impl Kernel for FormaKernel {
    fn name(&self) -> &'static str {
        "forma"
    }

    fn eval(&self, src: &str, dialect: Dialect, opts: &EvalOpts) -> Result<Model, KernelError> {
        self.eval_observed(src, dialect, opts).map(|out| out.model)
    }

    fn eval_observed(
        &self,
        src: &str,
        dialect: Dialect,
        opts: &EvalOpts,
    ) -> Result<EvalOutput, KernelError> {
        #[cfg(all(feature = "manifold", not(target_os = "ios")))]
        let eval_deadline = opts
            .deadline
            .unwrap_or_else(|| Instant::now() + Duration::from_millis(DEFAULT_EVAL_MS));
        let (mut scene, step_summary) = init_eval_scene(opts)?;

        let (observation, warnings) = if let Some((schema, unit)) = step_summary.as_ref()
            && src.trim().is_empty()
        {
            let obs_text = format!(
                "OK STEP import · schema={schema} · unit={unit} · parts={}",
                scene.part_names().len()
            );
            (Some(obs_text), Vec::new())
        } else {
            match sculta_lang::eval_script(&mut scene, to_forma_dialect(dialect), src) {
                Ok(obs) => {
                    #[cfg(all(feature = "manifold", not(target_os = "ios")))]
                    {
                        if !obs.ok && super::manifold_fallback::script_has_boolean(src, dialect) {
                            let (fb_scene, _) = init_eval_scene(opts)?;
                            match super::manifold_fallback::eval_with_manifold_fallback(
                                src,
                                dialect,
                                opts,
                                fb_scene,
                                eval_deadline,
                            )? {
                                Some(fb) => {
                                    scene = fb.scene;
                                    (Some(fb.observation), fb.warnings)
                                }
                                None => (Some(obs.text), obs.warnings),
                            }
                        } else {
                            (Some(obs.text), obs.warnings)
                        }
                    }
                    #[cfg(not(all(feature = "manifold", not(target_os = "ios"))))]
                    {
                        (Some(obs.text), obs.warnings)
                    }
                }
                Err(err) => {
                    let classified = classify_eval_error(&err, opts);
                    #[cfg(all(feature = "manifold", not(target_os = "ios")))]
                    {
                        if !matches!(classified, KernelError::Refused(_))
                            && super::manifold_fallback::script_has_boolean(src, dialect)
                        {
                            let (fb_scene, _) = init_eval_scene(opts)?;
                            match super::manifold_fallback::eval_with_manifold_fallback(
                                src,
                                dialect,
                                opts,
                                fb_scene,
                                eval_deadline,
                            )? {
                                Some(fb) => {
                                    scene = fb.scene;
                                    (Some(fb.observation), fb.warnings)
                                }
                                None => return Err(classified),
                            }
                        } else {
                            return Err(classified);
                        }
                    }
                    #[cfg(not(all(feature = "manifold", not(target_os = "ios"))))]
                    {
                        return Err(classified);
                    }
                }
            }
        };

        finish_eval_output(&scene, src, opts, observation, warnings)
    }

    fn export(&self, model: &Model, format: Format) -> Result<Vec<u8>, KernelError> {
        if model.parts.is_empty() {
            return Err(KernelError::Failed(
                "cannot export a model with no parts".into(),
            ));
        }
        let unit = to_forma_unit(model.unit);
        match format {
            Format::Glb => super::export::write_model_glb(model),
            Format::Obj => super::export::write_model_obj(model),
            Format::ThreeMf => super::export::write_model_3mf(model),
            Format::Step => {
                let built: Vec<(String, PolyMesh)> = model
                    .parts
                    .iter()
                    .map(|p| {
                        let mesh = match &p.brep {
                            Some(brep) => part_to_brep_polymesh(p, brep),
                            None => part_to_polymesh(p),
                        };
                        (p.name.clone(), mesh)
                    })
                    .collect();
                let refs: Vec<(&str, &PolyMesh)> =
                    built.iter().map(|(n, m)| (n.as_str(), m)).collect();
                sculta_core::export::write_scene_step_bytes_with_unit(&refs, unit)
                    .map_err(|e| KernelError::Failed(format!("step export failed: {e}")))
            }
            Format::Stl => {
                let merged = merge_model_mesh(model)?;
                sculta_core::export::export_mesh_bytes_with_unit(&merged, format.ext(), unit)
                    .map_err(|e| KernelError::Failed(format!("{format} export failed: {e}")))
            }
            Format::SvgBlueprint => {
                let merged = merge_model_mesh(model)?;
                let title = if model.parts.len() == 1 {
                    model.parts[0].name.as_str()
                } else {
                    "assembly"
                };
                let svg = sculta_core::render::render_blueprint_svg_string(&merged, title)
                    .map_err(|e| KernelError::Failed(format!("svg blueprint failed: {e}")))?;
                Ok(svg.into_bytes())
            }
        }
    }

    fn render_cpu(&self, model: &Model, opts: &CpuRenderOpts) -> Result<Vec<u8>, KernelError> {
        let merged = merge_model_mesh(model)?;
        let size = opts.size.clamp(MIN_PREVIEW_SIZE, HARD_MAX_PREVIEW_SIZE) as usize;
        match opts.view {
            CpuView::Quad => sculta_core::render::render_quad_png_bytes(&merged, size)
                .map_err(|e| KernelError::Failed(format!("cpu quad render failed: {e}"))),
            other => sculta_core::render::render_view_png_bytes(&merged, size, other.as_str())
                .map_err(|e| {
                    KernelError::Failed(format!("cpu {} render failed: {e}", other.as_str()))
                }),
        }
    }

    fn import(&self, bytes: &[u8], ext: &str) -> Result<Model, KernelError> {
        if ext.eq_ignore_ascii_case("step") || ext.eq_ignore_ascii_case("stp") {
            let imported = import_step_guarded(bytes)?;
            let names = imported.scene.part_names();
            if names.is_empty() {
                return Err(KernelError::Failed(
                    "import .step failed: STEP file contained no importable parts".into(),
                ));
            }
            let mut parts = Vec::with_capacity(names.len());
            let mut bbox = BBox::EMPTY;
            for name in names {
                let mesh = imported.scene.get_part(&name).map_err(|e| {
                    KernelError::Failed(format!("read imported STEP part '{name}': {e}"))
                })?;
                let part = polymesh_to_part(name, mesh);
                for &v in &part.verts {
                    bbox.include(v);
                }
                parts.push(part);
            }
            if bbox.is_empty() {
                bbox = BBox {
                    min: [0.0; 3],
                    max: [0.0; 3],
                };
            }
            return Ok(Model {
                parts,
                unit: from_forma_unit(imported.scene.unit),
                bbox,
                source: None,
            });
        }
        if ext.eq_ignore_ascii_case("glb") {
            let glb_parts = sculta_core::import::read_glb_parts(bytes, None)
                .map_err(|e| KernelError::Failed(format!("import .glb failed: {e}")))?;
            if !glb_parts.is_empty() {
                let mut parts = Vec::with_capacity(glb_parts.len());
                let mut bbox = BBox::EMPTY;
                for (name, mesh) in glb_parts {
                    let part = polymesh_to_part(name, &mesh);
                    for &v in &part.verts {
                        bbox.include(v);
                    }
                    parts.push(part);
                }
                if bbox.is_empty() {
                    bbox = BBox {
                        min: [0.0; 3],
                        max: [0.0; 3],
                    };
                }
                return Ok(Model {
                    parts,
                    unit: Unit::Metre,
                    bbox,
                    source: None,
                });
            }
        }
        let mesh = sculta_core::import::import_mesh_bytes_with_opts(bytes, ext, None)
            .map_err(|e| KernelError::Failed(format!("import .{ext} failed: {e}")))?;
        let part = polymesh_to_part("model".to_owned(), &mesh);
        let bbox = BBox::from_points(part.verts.iter().copied());
        Ok(Model {
            parts: vec![part],
            unit: Unit::Metre,
            bbox,
            source: None,
        })
    }
}

fn init_eval_scene(opts: &EvalOpts) -> Result<(Scene, Option<(String, String)>), KernelError> {
    let (mut scene, step_summary) = if let Some(step_bytes) = &opts.base_step {
        let imported = import_step_guarded(step_bytes)?;
        (
            imported.scene,
            Some((imported.summary.schema, imported.summary.unit.to_string())),
        )
    } else {
        (Scene::new(), None)
    };
    // Security boundary (design §3.3, §9.2): forma defaults `allow_fs_import = true`.
    scene.allow_fs_import = false;
    scene.max_statements = opts.max_statements;
    scene.max_faces_per_part = opts.max_faces_per_part;
    scene.strict_manifold = opts.strict_manifold;
    if step_summary.is_none() || opts.unit_explicit {
        scene.unit = to_forma_unit(opts.unit);
    }
    if let Some(base) = &opts.base_glb {
        scene.insert_asset("base.glb", base.clone());
    }
    Ok((scene, step_summary))
}

fn classify_eval_error(err: &str, opts: &EvalOpts) -> KernelError {
    let lower = err.to_ascii_lowercase();
    if lower.contains("filesystem import disabled") || lower.contains("sandboxed mode") {
        return KernelError::Refused(format!(
            "sandbox refused filesystem import: {err} — pass an artifact id via `base` and call load(\"base.glb\")"
        ));
    }
    if lower.contains("exceeding safety budget")
        || lower.contains("exceeded face limit")
        || lower.contains("max_faces")
        || lower.contains("face budget")
        || (lower.contains("array") && lower.contains("exceed"))
    {
        return KernelError::Refused(format!(
            "refused by max_faces_per_part ({}): {err} — simplify the part or raise agent.three_d.max_faces_per_part",
            opts.max_faces_per_part
        ));
    }
    if lower.contains("maximum statement limit") || lower.contains("max_statements") {
        return KernelError::Refused(format!(
            "refused by max_statements ({}): {err} — shorten the script or raise agent.three_d.max_statements",
            opts.max_statements
        ));
    }
    KernelError::Failed(err.to_owned())
}

fn to_forma_dialect(d: Dialect) -> FormaDialect {
    match d {
        Dialect::Pipe => FormaDialect::Pipe,
        Dialect::Compact => FormaDialect::Compact,
    }
}

fn to_forma_unit(u: Unit) -> FormaUnit {
    match u {
        Unit::Metre => FormaUnit::Meter,
        Unit::Centimetre => FormaUnit::Centimeter,
        Unit::Millimetre => FormaUnit::Millimeter,
        Unit::Micrometre => FormaUnit::Micrometer,
        Unit::Inch => FormaUnit::Inch,
        Unit::Foot => FormaUnit::Foot,
    }
}

fn from_forma_unit(u: FormaUnit) -> Unit {
    match u {
        FormaUnit::Meter => Unit::Metre,
        FormaUnit::Centimeter => Unit::Centimetre,
        FormaUnit::Millimeter => Unit::Millimetre,
        FormaUnit::Micrometer => Unit::Micrometre,
        FormaUnit::Inch => Unit::Inch,
        FormaUnit::Foot => Unit::Foot,
    }
}

fn from_forma_material(m: &FormaMaterial) -> Material {
    Material {
        name: m.name.clone(),
        base_color: m.color,
        metallic: m.metallic,
        roughness: m.roughness,
        emissive: m.emissive,
        emissive_strength: m.emissive_strength,
        transmission: m.transmission,
        ior: m.ior,
        double_sided: m.double_sided,
    }
}

fn to_forma_material(m: &Material) -> FormaMaterial {
    FormaMaterial {
        name: m.name.clone(),
        color: m.base_color,
        metallic: m.metallic,
        roughness: m.roughness,
        emissive: m.emissive,
        emissive_strength: m.emissive_strength,
        transmission: m.transmission,
        ior: m.ior,
        double_sided: m.double_sided,
        // sculta 0.4.7 glTF textures; theuth's `Material` carries none.
        base_color_tex: None,
        emissive_tex: None,
    }
}

#[inline]
fn f32_bits_canon(x: f32) -> u32 {
    if !x.is_finite() || x == 0.0 {
        0
    } else {
        x.to_bits()
    }
}

#[inline]
fn normalize_vec3_f32(v: Vec3, fallback: Vec3) -> [f32; 3] {
    for cand in [v, fallback] {
        let l2 = cand.len_sq();
        if l2.is_finite() && l2 > 1e-18 {
            let inv = 1.0 / l2.sqrt();
            return [
                (cand.x * inv) as f32,
                (cand.y * inv) as f32,
                (cand.z * inv) as f32,
            ];
        }
    }
    [0.0, 0.0, 1.0]
}

#[inline]
fn triplanar_uv(p: Vec3, n: Vec3) -> [f32; 2] {
    let ax = n.x.abs();
    let ay = n.y.abs();
    let az = n.z.abs();
    if az >= ax && az >= ay {
        [p.x as f32, p.y as f32]
    } else if ax >= ay {
        [p.y as f32, p.z as f32]
    } else {
        [p.x as f32, p.z as f32]
    }
}

fn polymesh_to_part(name: String, mesh: &PolyMesh) -> Part {
    let has_uvs = mesh
        .faces
        .iter()
        .any(|f| !f.uvs.is_empty() && f.uvs.len() == f.verts.len());
    let corner_normals = mesh.compute_corner_normals();

    let all_materials: Vec<Material> = mesh.materials.iter().map(from_forma_material).collect();
    let primary_material = all_materials.first().cloned().unwrap_or_default();
    let multi_material = all_materials.len() > 1;
    let max_mat_id = all_materials.len().saturating_sub(1);

    // Split vertices only at UV seams or sharp normal creases so smooth surfaces remain welded.
    type CornerKey = (usize, [i32; 3], [u32; 2]);
    let mut cache: HashMap<CornerKey, u32> = HashMap::with_capacity(mesh.verts.len());
    let mut verts: Vec<[f32; 3]> = Vec::with_capacity(mesh.verts.len());
    let mut normals: Vec<[f32; 3]> = Vec::with_capacity(mesh.verts.len());
    let mut uvs: Vec<[f32; 2]> = if has_uvs {
        Vec::with_capacity(mesh.verts.len())
    } else {
        Vec::new()
    };
    let mut indices: Vec<u32> = Vec::with_capacity(mesh.faces.len() * 3);
    let mut face_materials: Vec<u16> = if multi_material {
        Vec::with_capacity(mesh.faces.len())
    } else {
        Vec::new()
    };

    for (fi, face) in mesh.faces.iter().enumerate() {
        let raw_n = mesh.face_normal(fi);
        let cn = &corner_normals[fi];
        let has_face_uvs = face.uvs.len() == face.verts.len();
        let mat_id = (face.mat_id as usize).min(max_mat_id) as u16;

        for [ca, cb, cc] in mesh.triangulate_face_corners(fi) {
            let va = mesh.verts[face.verts[ca]];
            let vb = mesh.verts[face.verts[cb]];
            let vc = mesh.verts[face.verts[cc]];
            let tri_n = (vb - va).cross(vc - va);
            let fallback_n = if tri_n.len_sq() > 1e-18 { tri_n } else { raw_n };
            let proj_n = if raw_n.len_sq() > 1e-18 {
                raw_n
            } else if tri_n.len_sq() > 1e-18 {
                tri_n
            } else {
                cn[ca]
            };

            let mut out_tri = [0u32; 3];
            for (slot, ci) in [ca, cb, cc].into_iter().enumerate() {
                let vi = face.verts[ci];
                let v = mesh.verts[vi];
                let n = normalize_vec3_f32(cn[ci], fallback_n);
                let uv_opt = if has_uvs {
                    let uv = if has_face_uvs {
                        let u = face.uvs[ci];
                        [
                            if u[0].is_finite() { u[0] } else { 0.0 },
                            if u[1].is_finite() { u[1] } else { 0.0 },
                        ]
                    } else {
                        triplanar_uv(v, proj_n)
                    };
                    Some(uv)
                } else {
                    None
                };
                let uv_key = match uv_opt {
                    Some(uv) => [f32_bits_canon(uv[0]), f32_bits_canon(uv[1])],
                    None => [0, 0],
                };
                let key: CornerKey = (
                    vi,
                    [
                        (f64::from(n[0]) * 1e4).round() as i32,
                        (f64::from(n[1]) * 1e4).round() as i32,
                        (f64::from(n[2]) * 1e4).round() as i32,
                    ],
                    uv_key,
                );
                let out_idx = *cache.entry(key).or_insert_with(|| {
                    let id = verts.len() as u32;
                    verts.push([v.x as f32, v.y as f32, v.z as f32]);
                    normals.push(n);
                    if let Some(uv) = uv_opt {
                        uvs.push(uv);
                    }
                    id
                });
                out_tri[slot] = out_idx;
            }
            if out_tri[0] != out_tri[1] && out_tri[1] != out_tri[2] && out_tri[2] != out_tri[0] {
                indices.extend_from_slice(&out_tri);
                if multi_material {
                    face_materials.push(mat_id);
                }
            }
        }
    }

    Part {
        name,
        verts,
        indices,
        uvs: has_uvs.then_some(uvs),
        normals: (!normals.is_empty()).then_some(normals),
        material: primary_material,
        materials: if multi_material {
            all_materials
        } else {
            Vec::new()
        },
        face_materials: multi_material.then_some(face_materials),
        brep: extract_part_brep(mesh),
    }
}

fn import_step_guarded(bytes: &[u8]) -> Result<sculta_cad::StepImportedScene, KernelError> {
    match catch_unwind(AssertUnwindSafe(|| sculta_cad::import_step_bytes(bytes))) {
        Ok(Ok(imported)) => Ok(imported),
        Ok(Err(err)) => Err(KernelError::Failed(format!("import .step failed: {err}"))),
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic payload".to_owned()
            };
            Err(KernelError::Panic(format!("import .step panicked: {msg}")))
        }
    }
}

fn from_forma_analytic_surface(s: FormaAnalyticSurface) -> AnalyticSurface {
    match s {
        FormaAnalyticSurface::Plane {
            origin,
            normal,
            ref_dir,
        } => AnalyticSurface::Plane {
            origin: [origin.x, origin.y, origin.z],
            normal: [normal.x, normal.y, normal.z],
            ref_dir: [ref_dir.x, ref_dir.y, ref_dir.z],
        },
        FormaAnalyticSurface::Cylinder {
            origin,
            axis,
            ref_dir,
            radius,
        } => AnalyticSurface::Cylinder {
            origin: [origin.x, origin.y, origin.z],
            axis: [axis.x, axis.y, axis.z],
            ref_dir: [ref_dir.x, ref_dir.y, ref_dir.z],
            radius,
        },
        FormaAnalyticSurface::Cone {
            origin,
            axis,
            ref_dir,
            base_radius,
            semi_angle,
        } => AnalyticSurface::Cone {
            origin: [origin.x, origin.y, origin.z],
            axis: [axis.x, axis.y, axis.z],
            ref_dir: [ref_dir.x, ref_dir.y, ref_dir.z],
            base_radius,
            semi_angle,
        },
        FormaAnalyticSurface::Sphere {
            center,
            axis,
            ref_dir,
            radius,
        } => AnalyticSurface::Sphere {
            center: [center.x, center.y, center.z],
            axis: [axis.x, axis.y, axis.z],
            ref_dir: [ref_dir.x, ref_dir.y, ref_dir.z],
            radius,
        },
        FormaAnalyticSurface::Torus {
            center,
            axis,
            ref_dir,
            major_radius,
            minor_radius,
        } => AnalyticSurface::Torus {
            center: [center.x, center.y, center.z],
            axis: [axis.x, axis.y, axis.z],
            ref_dir: [ref_dir.x, ref_dir.y, ref_dir.z],
            major_radius,
            minor_radius,
        },
    }
}

fn to_forma_analytic_surface(s: AnalyticSurface) -> FormaAnalyticSurface {
    match s {
        AnalyticSurface::Plane {
            origin,
            normal,
            ref_dir,
        } => FormaAnalyticSurface::Plane {
            origin: Vec3::new(origin[0], origin[1], origin[2]),
            normal: Vec3::new(normal[0], normal[1], normal[2]),
            ref_dir: Vec3::new(ref_dir[0], ref_dir[1], ref_dir[2]),
        },
        AnalyticSurface::Cylinder {
            origin,
            axis,
            ref_dir,
            radius,
        } => FormaAnalyticSurface::Cylinder {
            origin: Vec3::new(origin[0], origin[1], origin[2]),
            axis: Vec3::new(axis[0], axis[1], axis[2]),
            ref_dir: Vec3::new(ref_dir[0], ref_dir[1], ref_dir[2]),
            radius,
        },
        AnalyticSurface::Cone {
            origin,
            axis,
            ref_dir,
            base_radius,
            semi_angle,
        } => FormaAnalyticSurface::Cone {
            origin: Vec3::new(origin[0], origin[1], origin[2]),
            axis: Vec3::new(axis[0], axis[1], axis[2]),
            ref_dir: Vec3::new(ref_dir[0], ref_dir[1], ref_dir[2]),
            base_radius,
            semi_angle,
        },
        AnalyticSurface::Sphere {
            center,
            axis,
            ref_dir,
            radius,
        } => FormaAnalyticSurface::Sphere {
            center: Vec3::new(center[0], center[1], center[2]),
            axis: Vec3::new(axis[0], axis[1], axis[2]),
            ref_dir: Vec3::new(ref_dir[0], ref_dir[1], ref_dir[2]),
            radius,
        },
        AnalyticSurface::Torus {
            center,
            axis,
            ref_dir,
            major_radius,
            minor_radius,
        } => FormaAnalyticSurface::Torus {
            center: Vec3::new(center[0], center[1], center[2]),
            axis: Vec3::new(axis[0], axis[1], axis[2]),
            ref_dir: Vec3::new(ref_dir[0], ref_dir[1], ref_dir[2]),
            major_radius,
            minor_radius,
        },
    }
}

/// Extract exact double-precision B-Rep witness metadata when `mesh` is a closed,
/// positive-volume manifold solid carrying at least one valid analytic surface
/// (matching the preconditions of `sculta_core::step_brep::append_analytic_step_solid`).
fn extract_part_brep(mesh: &PolyMesh) -> Option<PartBrep> {
    if mesh.verts.is_empty() || mesh.faces.is_empty() || mesh.surfaces.is_empty() {
        return None;
    }
    let has_valid_surface = mesh.faces.iter().any(|f| {
        f.surface.is_some_and(|sr| {
            mesh.surfaces
                .get(sr.id as usize)
                .is_some_and(FormaAnalyticSurface::is_valid)
        })
    });
    if !has_valid_surface {
        return None;
    }

    let mut half_edges: HashSet<(usize, usize)> = HashSet::with_capacity(mesh.faces.len() * 6);
    let mut tri_count = 0usize;
    let mut signed_vol6 = 0.0_f64;
    for fi in 0..mesh.faces.len() {
        for [a, b, c] in mesh.triangulate_face(fi) {
            if a == b || b == c || c == a {
                continue;
            }
            let pa = mesh.verts[a];
            let pb = mesh.verts[b];
            let pc = mesh.verts[c];
            if (pb - pa).cross(pc - pa).len_sq() <= 1e-24 {
                continue;
            }
            for (u, v) in [(a, b), (b, c), (c, a)] {
                if !half_edges.insert((u, v)) {
                    return None;
                }
            }
            signed_vol6 += pa.dot(pb.cross(pc));
            tri_count += 1;
        }
    }
    if tri_count < 4 || signed_vol6 <= 0.0 {
        return None;
    }
    if half_edges
        .iter()
        .any(|&(u, v)| !half_edges.contains(&(v, u)))
    {
        return None;
    }

    let verts = mesh.verts.iter().map(|v| [v.x, v.y, v.z]).collect();
    let surfaces = mesh
        .surfaces
        .iter()
        .copied()
        .map(from_forma_analytic_surface)
        .collect();
    let faces = mesh
        .faces
        .iter()
        .map(|f| BrepFace {
            verts: f.verts.to_vec(),
            mat_id: f.mat_id,
            surface: f.surface.map(|sr| SurfaceRef {
                id: sr.id,
                same_sense: sr.same_sense,
            }),
        })
        .collect();
    Some(PartBrep {
        verts,
        faces,
        surfaces,
    })
}

fn part_to_brep_polymesh(part: &Part, brep: &PartBrep) -> PolyMesh {
    let mut mesh = PolyMesh::new();
    for &[x, y, z] in &brep.verts {
        mesh.add_vert(Vec3::new(x, y, z));
    }
    for mat in part.material_palette() {
        mesh.materials.push(to_forma_material(mat));
    }
    for &surf in &brep.surfaces {
        mesh.add_surface(to_forma_analytic_surface(surf));
    }
    for face in &brep.faces {
        if face.verts.len() < 3 {
            continue;
        }
        let fi = mesh.add_face(face.verts.clone(), 1, None);
        mesh.faces[fi].mat_id = face.mat_id;
        mesh.faces[fi].surface = face
            .surface
            .map(|sr| FormaSurfaceRef::new(sr.id, sr.same_sense));
    }
    mesh
}

fn part_to_polymesh(part: &Part) -> PolyMesh {
    let mut mesh = PolyMesh::new();
    // Weld identical vertex positions so seam/crease-split Parts rebuild watertight topology
    // for STL, STEP, SVG blueprint, and CPU rendering while keeping per-face UVs and materials.
    let mut pos_map: HashMap<[u32; 3], usize> = HashMap::with_capacity(part.verts.len());
    let mut remap: Vec<usize> = Vec::with_capacity(part.verts.len());
    for &[x, y, z] in &part.verts {
        let key = [f32_bits_canon(x), f32_bits_canon(y), f32_bits_canon(z)];
        let vi = *pos_map
            .entry(key)
            .or_insert_with(|| mesh.add_vert(Vec3::new(f64::from(x), f64::from(y), f64::from(z))));
        remap.push(vi);
    }

    for mat in part.material_palette() {
        mesh.materials.push(to_forma_material(mat));
    }

    let uvs_slice = part.uvs.as_deref().filter(|u| u.len() == part.verts.len());
    for (tri_idx, tri) in part.indices.as_chunks::<3>().0.iter().enumerate() {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= remap.len() || i1 >= remap.len() || i2 >= remap.len() {
            continue;
        }
        let (v0, v1, v2) = (remap[i0], remap[i1], remap[i2]);
        if v0 == v1 || v1 == v2 || v2 == v0 {
            continue;
        }
        let fi = mesh.add_face(vec![v0, v1, v2], 1, None);
        mesh.faces[fi].mat_id = part.triangle_material_index(tri_idx) as u16;
        if let Some(uvs) = uvs_slice {
            mesh.faces[fi].uvs = vec![uvs[i0], uvs[i1], uvs[i2]];
        }
    }
    mesh
}

/// Build the union of every part in `model` without calling `Scene::merged_mesh(None)` (#58).
fn merge_model_mesh(model: &Model) -> Result<PolyMesh, KernelError> {
    if model.parts.is_empty() {
        return Err(KernelError::Failed("model has no parts".into()));
    }
    let mut out = PolyMesh::new();
    for part in &model.parts {
        let pm = part_to_polymesh(part);
        out.append_mesh(&pm);
    }
    Ok(out)
}
