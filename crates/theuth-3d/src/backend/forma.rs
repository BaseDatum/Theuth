//! `forma` modeling kernel adapter behind [`Kernel`] (contract §3, design §10).
//!
//! Upstream bugs avoided in this adapter (no fork / no `[patch]` needed):
//! - forma #57 (`forma-cli` ignores `--out` extension): we never link `forma-cli`;
//!   we call `Scene::export_scene_glb_bytes` / `export_mesh_bytes_with_unit` directly
//!   and name artifacts ourselves.
//! - forma #58 (`Scene::merged_mesh(None)` returns only the last modified part):
//!   we NEVER call `Scene::merged_mesh(None)`. We extract every part via
//!   `part_names()` + `get_part()`, and for CPU rendering / single-mesh exports we
//!   build the union ourselves with `PolyMesh::new()` + `PolyMesh::append_mesh`.

use forma_core::math::Vec3;
use forma_core::mesh::{Material as FormaMaterial, PolyMesh};
use forma_core::units::Unit as FormaUnit;
use forma_core::Scene;
use forma_lang::Dialect as FormaDialect;

use crate::backend::{CpuRenderOpts, CpuView, Dialect, EvalOpts, EvalOutput, Format, Kernel, KernelError};
use crate::limits::{HARD_MAX_PREVIEW_SIZE, MIN_PREVIEW_SIZE};
use crate::scene::{BBox, Material, Model, Part, Unit};

/// Pure-Rust `forma` CSG/export/CPU-render kernel.
#[derive(Clone, Copy, Debug, Default)]
pub struct FormaKernel;

impl FormaKernel {
    /// Construct a new [`FormaKernel`].
    pub const fn new() -> Self {
        Self
    }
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
        let mut scene = Scene::new();
        // Security boundary (design §3.3, §9.2): forma defaults `allow_fs_import = true`.
        scene.allow_fs_import = false;
        scene.max_statements = opts.max_statements;
        scene.max_faces_per_part = opts.max_faces_per_part;
        scene.strict_manifold = opts.strict_manifold;
        scene.unit = to_forma_unit(opts.unit);

        if let Some(base) = &opts.base_glb {
            scene.insert_asset("base.glb", base.clone());
        }

        let obs = forma_lang::eval_script(&mut scene, to_forma_dialect(dialect), src)
            .map_err(|err| classify_eval_error(&err, opts))?;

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
            source: Some(src.to_owned()),
        };

        Ok(EvalOutput {
            model,
            observation: Some(obs.text),
            warnings: obs.warnings,
        })
    }

    fn export(&self, model: &Model, format: Format) -> Result<Vec<u8>, KernelError> {
        if model.parts.is_empty() {
            return Err(KernelError::Failed("cannot export a model with no parts".into()));
        }
        let unit = to_forma_unit(model.unit);
        match format {
            Format::Glb => {
                // Multi-node GLB preserving every part name as a separate glTF 2.0 node.
                // Never calls forma-cli (avoids #57) and never calls Scene::merged_mesh (avoids #58).
                let mut scene = Scene::new();
                scene.allow_fs_import = false;
                scene.max_faces_per_part = 0;
                scene.unit = unit;
                for part in &model.parts {
                    scene
                        .set_part(part.name.clone(), part_to_polymesh(part))
                        .map_err(|e| KernelError::Failed(format!("prepare part '{}': {e}", part.name)))?;
                }
                scene
                    .export_scene_glb_bytes(true)
                    .map_err(|e| KernelError::Failed(format!("glb export failed: {e}")))
            }
            Format::Stl | Format::ThreeMf | Format::Step | Format::Obj => {
                let merged = merge_model_mesh(model)?;
                forma_core::export::export_mesh_bytes_with_unit(&merged, format.ext(), unit)
                    .map_err(|e| KernelError::Failed(format!("{format} export failed: {e}")))
            }
            Format::SvgBlueprint => {
                let merged = merge_model_mesh(model)?;
                let title = if model.parts.len() == 1 {
                    model.parts[0].name.as_str()
                } else {
                    "assembly"
                };
                let svg = forma_core::render::render_blueprint_svg_string(&merged, title)
                    .map_err(|e| KernelError::Failed(format!("svg blueprint failed: {e}")))?;
                Ok(svg.into_bytes())
            }
        }
    }

    fn render_cpu(&self, model: &Model, opts: &CpuRenderOpts) -> Result<Vec<u8>, KernelError> {
        let merged = merge_model_mesh(model)?;
        let size = opts.size.clamp(MIN_PREVIEW_SIZE, HARD_MAX_PREVIEW_SIZE) as usize;
        match opts.view {
            CpuView::Quad => forma_core::render::render_quad_png_bytes(&merged, size)
                .map_err(|e| KernelError::Failed(format!("cpu quad render failed: {e}"))),
            other => forma_core::render::render_view_png_bytes(&merged, size, other.as_str())
                .map_err(|e| KernelError::Failed(format!("cpu {} render failed: {e}", other.as_str()))),
        }
    }

    fn import(&self, bytes: &[u8], ext: &str) -> Result<Model, KernelError> {
        let mesh = forma_core::import::import_mesh_bytes_with_opts(bytes, ext, None)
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

fn classify_eval_error(err: &str, opts: &EvalOpts) -> KernelError {
    let lower = err.to_ascii_lowercase();
    if lower.contains("filesystem import disabled") || lower.contains("sandboxed mode") {
        return KernelError::Refused(format!(
            "sandbox refused filesystem import: {err} — pass an artifact id via `base` and call load(\"base.glb\")"
        ));
    }
    if lower.contains("exceeding safety budget")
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

fn polymesh_to_part(name: String, mesh: &PolyMesh) -> Part {
    let verts: Vec<[f32; 3]> = mesh
        .verts
        .iter()
        .map(|v| [v.x as f32, v.y as f32, v.z as f32])
        .collect();
    let mut indices = Vec::with_capacity(mesh.faces.len() * 3);
    for fi in 0..mesh.faces.len() {
        for tri in mesh.triangulate_face(fi) {
            indices.push(tri[0] as u32);
            indices.push(tri[1] as u32);
            indices.push(tri[2] as u32);
        }
    }
    let material = mesh
        .materials
        .first()
        .map(|m| Material {
            name: m.name.clone(),
            base_color: m.color,
            metallic: m.metallic,
            roughness: m.roughness,
        })
        .unwrap_or_default();
    Part {
        name,
        verts,
        indices,
        material,
    }
}

fn part_to_polymesh(part: &Part) -> PolyMesh {
    let mut mesh = PolyMesh::new();
    for &[x, y, z] in &part.verts {
        mesh.add_vert(Vec3::new(f64::from(x), f64::from(y), f64::from(z)));
    }
    for tri in part.indices.as_chunks::<3>().0 {
        mesh.add_face(
            vec![tri[0] as usize, tri[1] as usize, tri[2] as usize],
            1,
            None,
        );
    }
    mesh.assign_material(
        FormaMaterial {
            name: part.material.name.clone(),
            color: part.material.base_color,
            metallic: part.material.metallic,
            roughness: part.material.roughness,
        },
        None,
    );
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
