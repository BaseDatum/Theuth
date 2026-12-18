//! Manifold CSG fallback for boolean operations that `forma` fails or leaves non-manifold.
//!
//! `forma` remains the primary kernel so analytic B-Rep surfaces, UVs, and materials are
//! preserved on every case `forma` handles cleanly. This module runs **only** when
//! `sculta_lang::eval_script` fails on a boolean or produces a non-manifold / non-watertight /
//! self-intersecting result, converting only the failing boolean's operands to `manifold-csg`
//! (`MeshGL64`, f64 precision), executing the op in Manifold, and converting the result back
//! to `sculta_core::PolyMesh`.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use manifold_csg::{Manifold, MeshGL64, OpType};
use sculta_core::Scene;
use sculta_core::boolean::{
    BoolOp, OverlapCheck, SELF_INTERSECTION_BUDGET, check_overlapping_components,
    check_self_intersections_with_witness,
};
use sculta_core::invariants::MeshInvariants;
use sculta_core::math::Vec3;
use sculta_core::mesh::PolyMesh;
use sculta_lang::Dialect as FormaDialect;

use crate::backend::{Dialect, EvalOpts, KernelError};

/// Diagnostic note emitted whenever a boolean operation falls back to Manifold.
pub(crate) const MANIFOLD_FALLBACK_NOTE: &str = "boolean fell back to manifold";

/// Outcome of a fallback evaluation.
pub(crate) struct FallbackOutcome {
    pub scene: Scene,
    pub observation: String,
    pub warnings: Vec<String>,
}

/// Fast lexical check: does `src` plausibly contain a boolean operation?
pub(crate) fn script_has_boolean(src: &str, dialect: Dialect) -> bool {
    match dialect {
        Dialect::Pipe => {
            for kw in ["add", "union", "cut", "sub", "diff", "intersect"] {
                if contains_call_keyword(src, kw) {
                    return true;
                }
            }
            false
        }
        Dialect::Compact => src.lines().any(|line| {
            let trimmed = line.split('#').next().unwrap_or("").trim();
            if trimmed.is_empty() || trimmed.starts_with("//") {
                return false;
            }
            matches!(
                trimmed.split_whitespace().next(),
                Some("add" | "sub" | "int")
            )
        }),
    }
}

fn contains_call_keyword(src: &str, kw: &str) -> bool {
    let bytes = src.as_bytes();
    let kbytes = kw.as_bytes();
    let klen = kbytes.len();
    let mut i = 0;
    while i + klen <= bytes.len() {
        if bytes[i..].starts_with(kbytes) {
            let before_ok = i == 0 || !is_ident_char(bytes[i - 1]);
            if before_ok {
                let mut j = i + klen;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'(' {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

#[inline]
fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Returns `true` when a `PolyMesh` passes forma's full solid invariants:
/// non-empty, watertight, consistent winding, zero non-manifold edges/verts,
/// non-negligible volume, no overlapping shells, and no self-intersections.
pub(crate) fn is_valid_solid(mesh: &PolyMesh) -> bool {
    if mesh.faces.is_empty() {
        return false;
    }
    let inv = MeshInvariants::compute(mesh);
    if !inv.is_valid_solid() {
        return false;
    }
    if inv.components > 1 && check_overlapping_components(mesh) != OverlapCheck::Clear {
        return false;
    }
    check_self_intersections_with_witness(mesh, SELF_INTERSECTION_BUDGET).0 == OverlapCheck::Clear
}

/// Convert a `sculta_core::PolyMesh` into a `manifold_csg::Manifold` using full f64 precision.
pub(crate) fn polymesh_to_manifold(mesh: &PolyMesh) -> Result<Manifold, String> {
    if mesh.faces.is_empty() || mesh.verts.is_empty() {
        return Ok(Manifold::empty());
    }

    let mut vert_props: Vec<f64> = Vec::with_capacity(mesh.verts.len() * 3);
    for v in &mesh.verts {
        vert_props.push(v.x);
        vert_props.push(v.y);
        vert_props.push(v.z);
    }

    let mut tri_indices: Vec<u64> = Vec::with_capacity(mesh.faces.len() * 3);
    for fi in 0..mesh.faces.len() {
        for [a, b, c] in mesh.triangulate_face(fi) {
            if a == b || b == c || c == a {
                continue;
            }
            tri_indices.push(a as u64);
            tri_indices.push(b as u64);
            tri_indices.push(c as u64);
        }
    }

    if tri_indices.is_empty() {
        return Ok(Manifold::empty());
    }

    if let Ok(meshgl) = MeshGL64::new(&vert_props, 3, &tri_indices)
        && let Ok(m) = Manifold::from_meshgl64(&meshgl)
        && m.status().is_ok()
    {
        return Ok(m);
    }

    // Retry with exact-position vertex welding in case the input PolyMesh had split vertices.
    let mut pos_map: HashMap<[u64; 3], u64> = HashMap::with_capacity(mesh.verts.len());
    let mut welded_props: Vec<f64> = Vec::with_capacity(mesh.verts.len() * 3);
    let mut remap: Vec<u64> = Vec::with_capacity(mesh.verts.len());
    for v in &mesh.verts {
        let key = [
            canon_f64_bits(v.x),
            canon_f64_bits(v.y),
            canon_f64_bits(v.z),
        ];
        let idx = *pos_map.entry(key).or_insert_with(|| {
            let id = (welded_props.len() / 3) as u64;
            welded_props.push(v.x);
            welded_props.push(v.y);
            welded_props.push(v.z);
            id
        });
        remap.push(idx);
    }

    let mut welded_tris: Vec<u64> = Vec::with_capacity(tri_indices.len());
    for tri in tri_indices.as_chunks::<3>().0 {
        let a = remap[tri[0] as usize];
        let b = remap[tri[1] as usize];
        let c = remap[tri[2] as usize];
        if a == b || b == c || c == a {
            continue;
        }
        welded_tris.push(a);
        welded_tris.push(b);
        welded_tris.push(c);
    }

    let meshgl = MeshGL64::new(&welded_props, 3, &welded_tris)
        .map_err(|e| format!("manifold MeshGL64 construction failed: {e}"))?;
    let m = Manifold::from_meshgl64(&meshgl).map_err(|e| format!("manifold ingest failed: {e}"))?;
    m.status()
        .map_err(|e| format!("manifold operand invalid: {e}"))?;
    Ok(m)
}

#[inline]
fn canon_f64_bits(x: f64) -> u64 {
    if !x.is_finite() || x == 0.0 {
        0
    } else {
        x.to_bits()
    }
}

/// Convert a `manifold_csg::Manifold` back into a `sculta_core::PolyMesh`.
///
/// Preserves Manifold's distinct vertex indices (avoiding re-welding pinched vertices so
/// `MeshInvariants::non_manifold_verts` stays zero) and copies material/smoothing metadata
/// from `template`.
pub(crate) fn manifold_to_polymesh(m: &Manifold, template: &PolyMesh) -> Result<PolyMesh, String> {
    m.status()
        .map_err(|e| format!("manifold boolean status error: {e}"))?;

    let mut out = PolyMesh::new();
    out.materials = template.materials.clone();
    out.smooth_angle_deg = template.smooth_angle_deg;

    if m.is_empty() {
        return Ok(out);
    }

    let (vert_props, n_props, tri_indices) = m.to_mesh_f64();
    if n_props < 3 || vert_props.is_empty() || tri_indices.is_empty() {
        return Ok(out);
    }

    let n_verts = vert_props.len() / n_props;
    for i in 0..n_verts {
        let base = i * n_props;
        out.add_vert(Vec3::new(
            vert_props[base],
            vert_props[base + 1],
            vert_props[base + 2],
        ));
    }

    for tri in tri_indices.as_chunks::<3>().0 {
        let a = tri[0] as usize;
        let b = tri[1] as usize;
        let c = tri[2] as usize;
        if a == b || b == c || c == a || a >= n_verts || b >= n_verts || c >= n_verts {
            continue;
        }
        out.add_face(vec![a, b, c], 1, None);
    }

    Ok(out)
}

/// Execute a boolean operation in Manifold over `a` and one or more `tools`.
pub(crate) fn manifold_boolean(
    a: &PolyMesh,
    tools: &[PolyMesh],
    op: BoolOp,
) -> Result<PolyMesh, String> {
    if tools.is_empty() {
        return Ok(a.clone());
    }
    let ma = polymesh_to_manifold(a)?;
    let mut m_tools = Vec::with_capacity(tools.len());
    for t in tools {
        m_tools.push(polymesh_to_manifold(t)?);
    }

    let op_type = match op {
        BoolOp::Union => OpType::Add,
        BoolOp::Difference => OpType::Subtract,
        BoolOp::Intersect => OpType::Intersect,
    };

    let res = if m_tools.len() == 1 {
        ma.boolean(&m_tools[0], op_type)
    } else {
        let mut all = Vec::with_capacity(1 + m_tools.len());
        all.push(ma);
        all.extend(m_tools);
        Manifold::batch_boolean(&all, op_type)
    };

    manifold_to_polymesh(&res, a)
}

/// Replay `src` on a fresh `Scene`, keeping `forma` primary for every statement/stage and
/// falling back to Manifold only for boolean operations that `forma` fails or leaves
/// non-manifold/self-intersecting.
///
/// Returns `Ok(Some(outcome))` when Manifold rescued at least one boolean and the full
/// script succeeded; returns `Ok(None)` when Manifold was not needed or could not rescue
/// the failing operation.
pub(crate) fn eval_with_manifold_fallback(
    src: &str,
    dialect: Dialect,
    opts: &EvalOpts,
    scene: Scene,
    deadline: Instant,
) -> Result<Option<FallbackOutcome>, KernelError> {
    eval_with_manifold_fallback_inner(src, dialect, opts, scene, deadline, false)
}

pub(crate) fn eval_with_manifold_fallback_forced(
    src: &str,
    dialect: Dialect,
    opts: &EvalOpts,
    scene: Scene,
    deadline: Instant,
) -> Result<Option<FallbackOutcome>, KernelError> {
    eval_with_manifold_fallback_inner(src, dialect, opts, scene, deadline, true)
}

fn eval_with_manifold_fallback_inner(
    src: &str,
    dialect: Dialect,
    opts: &EvalOpts,
    scene: Scene,
    deadline: Instant,
    force_manifold: bool,
) -> Result<Option<FallbackOutcome>, KernelError> {
    let t0 = Instant::now();
    let mut ctx = ReplayCtx {
        scene,
        opts,
        deadline,
        defs: Vec::new(),
        local_aliases: HashMap::new(),
        temp_parts: HashSet::new(),
        next_temp_id: 0,
        used_fallback: false,
        force_manifold,
    };

    let ok = match dialect {
        Dialect::Pipe => ctx.replay_pipe(src),
        Dialect::Compact => ctx.replay_compact(src),
    };

    // Always clean up temporary scratch parts before inspecting the final scene.
    let temps: Vec<String> = ctx.temp_parts.drain().collect();
    for name in temps {
        let _ = ctx.scene.remove_part(&name);
    }

    match ok {
        Ok(()) if ctx.used_fallback => {
            ctx.scene.strict_manifold = opts.strict_manifold;
            ctx.scene.push_note(MANIFOLD_FALLBACK_NOTE);
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let obs = ctx.scene.observe(elapsed_ms, None);
            let mut warnings = obs.warnings;
            if !warnings.iter().any(|w| w.contains(MANIFOLD_FALLBACK_NOTE)) {
                warnings.push(MANIFOLD_FALLBACK_NOTE.to_owned());
            }
            Ok(Some(FallbackOutcome {
                scene: ctx.scene,
                observation: obs.text,
                warnings,
            }))
        }
        Ok(()) => Ok(None),
        Err(KernelError::Refused(msg)) => Err(KernelError::Refused(msg)),
        Err(KernelError::Abandoned) => Err(KernelError::Abandoned),
        Err(_) => Ok(None),
    }
}

struct ReplayCtx<'a> {
    scene: Scene,
    opts: &'a EvalOpts,
    deadline: Instant,
    defs: Vec<String>,
    local_aliases: HashMap<String, String>,
    temp_parts: HashSet<String>,
    next_temp_id: usize,
    used_fallback: bool,
    force_manifold: bool,
}

fn mesh_face_count(mesh: &PolyMesh) -> usize {
    let tri_count: usize = mesh
        .faces
        .iter()
        .map(|f| f.verts.len().saturating_sub(2))
        .sum();
    mesh.faces.len().max(tri_count)
}

fn rewrite_local_refs_with(src: &str, local_aliases: &HashMap<String, String>) -> String {
    if local_aliases.is_empty() {
        return src.to_owned();
    }
    let mut out = String::with_capacity(src.len());
    let mut chars = src.char_indices().peekable();
    let mut in_str: Option<char> = None;
    while let Some((idx, ch)) = chars.next() {
        if let Some(q) = in_str {
            out.push(ch);
            if ch == '\\' {
                if let Some((_, escaped)) = chars.next() {
                    out.push(escaped);
                }
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            in_str = Some(ch);
            out.push(ch);
            continue;
        }
        if ch == '_' || ch.is_ascii_alphabetic() {
            let start = idx;
            let mut end = idx + ch.len_utf8();
            while let Some(&(next_idx, next_ch)) = chars.peek() {
                if next_ch.is_ascii_alphanumeric() || next_ch == '_' {
                    end = next_idx + next_ch.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            let ident = &src[start..end];
            if let Some(alias) = local_aliases.get(ident) {
                out.push_str(alias);
            } else {
                out.push_str(ident);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

impl<'a> ReplayCtx<'a> {
    fn check_deadline(&self) -> Result<(), KernelError> {
        if Instant::now() >= self.deadline {
            Err(KernelError::Abandoned)
        } else {
            Ok(())
        }
    }

    fn check_face_budget(&self, faces: usize, ctx: &str) -> Result<(), KernelError> {
        let cap = self.opts.max_faces_per_part;
        if cap > 0 && faces > cap {
            return Err(KernelError::Refused(format!(
                "refused by max_faces_per_part ({cap}): {ctx} has {faces} faces, exceeding safety budget ({cap}) — simplify the part or raise agent.three_d.max_faces_per_part"
            )));
        }
        Ok(())
    }

    fn run_manifold_boolean(
        &self,
        a: &PolyMesh,
        tools: &[PolyMesh],
        op: BoolOp,
    ) -> Result<PolyMesh, KernelError> {
        self.check_deadline()?;
        let combined_faces = tools
            .iter()
            .map(mesh_face_count)
            .fold(mesh_face_count(a), usize::saturating_add);
        self.check_face_budget(combined_faces, "boolean operands")?;
        let res = manifold_boolean(a, tools, op).map_err(KernelError::Failed)?;
        self.check_face_budget(mesh_face_count(&res), "boolean result")?;
        Ok(res)
    }

    fn fresh_temp(&mut self, prefix: &str) -> String {
        let id = self.next_temp_id;
        self.next_temp_id += 1;
        let name = format!("theuth_mf_{prefix}_{id}");
        self.temp_parts.insert(name.clone());
        name
    }

    fn with_defs(&self, stmt: &str) -> String {
        let rewritten = self.rewrite_local_refs(stmt);
        if self.defs.is_empty() {
            rewritten
        } else {
            let mut out = self.defs.join("\n");
            out.push('\n');
            out.push_str(&rewritten);
            out
        }
    }

    fn rewrite_local_refs(&self, src: &str) -> String {
        rewrite_local_refs_with(src, &self.local_aliases)
    }

    fn try_forma_stmt(&mut self, dialect: FormaDialect, code: &str) -> Result<bool, String> {
        // Always probe with strict_manifold = true so non-manifold/self-intersecting results
        // are caught even when the caller passed strict_manifold = false.
        let prev_strict = self.scene.strict_manifold;
        self.scene.strict_manifold = true;
        let res = sculta_lang::eval_script(&mut self.scene, dialect, code);
        self.scene.strict_manifold = prev_strict;
        match res {
            Ok(obs) => Ok(obs.ok),
            Err(err) => Err(err),
        }
    }

    fn replay_pipe(&mut self, src: &str) -> Result<(), KernelError> {
        let stmts = split_pipe_statements(src);
        if self.opts.max_statements > 0 && stmts.len() > self.opts.max_statements {
            return Err(KernelError::Refused(format!(
                "refused by max_statements ({}): script has {} statements",
                self.opts.max_statements,
                stmts.len()
            )));
        }

        for raw_stmt in stmts {
            self.check_deadline()?;
            let trimmed = raw_stmt.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with("def ") || trimmed.starts_with("def\t") {
                // Validate macro definition syntax in forma and retain it in preamble.
                let code = self.with_defs(trimmed);
                let _ = sculta_lang::eval_script(&mut self.scene, FormaDialect::Pipe, &code)
                    .map_err(KernelError::Failed)?;
                self.defs.push(trimmed.to_owned());
                continue;
            }

            if let Some((lhs, rhs)) = split_assignment(trimmed) {
                let target_name = if lhs.starts_with('_') {
                    self.local_aliases
                        .entry(lhs.to_owned())
                        .or_insert_with(|| {
                            let id = self.next_temp_id;
                            self.next_temp_id += 1;
                            let alias = format!("theuth_mf_local_{id}");
                            self.temp_parts.insert(alias.clone());
                            alias
                        })
                        .clone()
                } else {
                    lhs.to_owned()
                };

                let rhs_rewritten = self.rewrite_local_refs(rhs);
                let full_stmt = format!("{target_name} = {rhs_rewritten}");
                let code = self.with_defs(&full_stmt);

                // Primary attempt via forma (skipped when forcing the manifold fallback path).
                if self.force_manifold
                    && self.eval_pipe_assignment_with_fallback(&target_name, &rhs_rewritten)?
                {
                    continue;
                }
                match self.try_forma_stmt(FormaDialect::Pipe, &code) {
                    Ok(true) => continue,
                    Err(ref e) if is_refused_error(e) => {
                        return Err(KernelError::Refused(e.clone()));
                    }
                    Ok(false) | Err(_) => {
                        // Try pipeline stage-by-stage with Manifold fallback on failing booleans.
                        if self.eval_pipe_assignment_with_fallback(&target_name, &rhs_rewritten)? {
                            continue;
                        }
                        // If fallback couldn't rescue (e.g., legitimate empty result or scalar/non-boolean),
                        // replay under caller's strictness.
                        self.scene.strict_manifold = self.opts.strict_manifold;
                        sculta_lang::eval_script(&mut self.scene, FormaDialect::Pipe, &code)
                            .map_err(KernelError::Failed)?;
                    }
                }
            } else {
                let code = self.with_defs(trimmed);
                self.scene.strict_manifold = self.opts.strict_manifold;
                sculta_lang::eval_script(&mut self.scene, FormaDialect::Pipe, &code)
                    .map_err(KernelError::Failed)?;
            }
        }
        Ok(())
    }

    /// Evaluate `target_name = rhs` stage-by-stage, using Manifold only on boolean stages that
    /// forma fails or leaves invalid. Returns `Ok(true)` if the assignment was completed.
    fn eval_pipe_assignment_with_fallback(
        &mut self,
        target_name: &str,
        rhs: &str,
    ) -> Result<bool, KernelError> {
        let stages = split_pipe_stages(rhs);
        if stages.is_empty() {
            return Ok(false);
        }

        // Check if there is any boolean stage in this pipeline (either `| op(...)` or functional `op(a, b)`).
        let stage0_func = parse_functional_boolean(&stages[0]);
        let has_pipe_bool = stages[1..]
            .iter()
            .any(|s| parse_pipe_boolean_stage(s).is_some());
        if stage0_func.is_none() && !has_pipe_bool {
            return Ok(false);
        }

        let acc_name = self.fresh_temp("acc");
        self.check_deadline()?;

        // Evaluate stage 0 into `acc_name`.
        if let Some(fb) = stage0_func {
            let code0 = self.with_defs(&format!("{acc_name} = {}", stages[0]));
            let forma_res = if self.force_manifold {
                Ok(false)
            } else {
                self.try_forma_stmt(FormaDialect::Pipe, &code0)
            };
            match forma_res {
                Ok(true) => {}
                Err(ref e) if is_refused_error(e) => return Err(KernelError::Refused(e.clone())),
                Ok(false) | Err(_) => {
                    let a_mesh = self.eval_expr_to_mesh(&fb.lhs_expr)?;
                    let tools = self.eval_tool_instances(&fb.tool_expr, fb.at_expr.as_deref())?;
                    let res = self.run_manifold_boolean(&a_mesh, &tools, fb.op)?;
                    if !is_valid_solid(&res) {
                        let _ = self.scene.remove_part(&acc_name);
                        return Ok(false);
                    }
                    self.set_part_checked(&acc_name, res)?;
                    self.used_fallback = true;
                }
            }
        } else {
            let code0 = self.with_defs(&format!("{acc_name} = {}", stages[0]));
            match self.try_forma_stmt(FormaDialect::Pipe, &code0) {
                Ok(true) => {}
                Err(ref e) if is_refused_error(e) => return Err(KernelError::Refused(e.clone())),
                Ok(false) | Err(_) => {
                    // Stage 0 may be a parenthesized expression containing a boolean.
                    let stripped = strip_outer_parens(&stages[0]);
                    if stripped != stages[0]
                        && self.eval_pipe_assignment_with_fallback(&acc_name, stripped)?
                    {
                        // Rescued recursively.
                    } else {
                        self.scene.strict_manifold = self.opts.strict_manifold;
                        sculta_lang::eval_script(&mut self.scene, FormaDialect::Pipe, &code0)
                            .map_err(KernelError::Failed)?;
                    }
                }
            }
        }

        // Apply each subsequent pipe stage.
        for stage in &stages[1..] {
            self.check_deadline()?;
            let step_code = self.with_defs(&format!("{acc_name} = {acc_name} | {stage}"));
            let forma_res = if self.force_manifold && parse_pipe_boolean_stage(stage).is_some() {
                Ok(false)
            } else {
                self.try_forma_stmt(FormaDialect::Pipe, &step_code)
            };
            match forma_res {
                Ok(true) => continue,
                Err(ref e) if is_refused_error(e) => return Err(KernelError::Refused(e.clone())),
                Ok(false) | Err(_) => {
                    let Some(bool_stage) = parse_pipe_boolean_stage(stage) else {
                        self.scene.strict_manifold = self.opts.strict_manifold;
                        sculta_lang::eval_script(&mut self.scene, FormaDialect::Pipe, &step_code)
                            .map_err(KernelError::Failed)?;
                        continue;
                    };

                    let a_mesh = (**self
                        .scene
                        .get_part(&acc_name)
                        .map_err(|e| KernelError::Failed(e.to_string()))?)
                    .clone();
                    let tools = self.eval_tool_instances(
                        &bool_stage.tool_expr,
                        bool_stage.at_expr.as_deref(),
                    )?;
                    let res = self.run_manifold_boolean(&a_mesh, &tools, bool_stage.op)?;
                    if !is_valid_solid(&res) {
                        let _ = self.scene.remove_part(&acc_name);
                        return Ok(false);
                    }
                    self.set_part_checked(&acc_name, res)?;
                    self.used_fallback = true;
                }
            }
        }

        let final_mesh = (**self
            .scene
            .get_part(&acc_name)
            .map_err(|e| KernelError::Failed(e.to_string()))?)
        .clone();
        let _ = self.scene.remove_part(&acc_name);
        self.set_part_checked(target_name, final_mesh)?;
        Ok(true)
    }

    fn set_part_checked(&mut self, name: &str, mesh: PolyMesh) -> Result<(), KernelError> {
        let prev_strict = self.scene.strict_manifold;
        self.scene.strict_manifold = self.opts.strict_manifold;
        let res = self.scene.set_part(name, mesh);
        self.scene.strict_manifold = prev_strict;
        res.map(|_| ()).map_err(|e| {
            let msg = e.to_string();
            if is_refused_error(&msg) {
                KernelError::Refused(msg)
            } else {
                KernelError::Failed(msg)
            }
        })
    }

    fn eval_expr_to_mesh(&mut self, expr: &str) -> Result<PolyMesh, KernelError> {
        let tmp = self.fresh_temp("expr");
        let code = self.with_defs(&format!("{tmp} = {expr}"));
        match self.try_forma_stmt(FormaDialect::Pipe, &code) {
            Ok(true) => {}
            Err(ref e) if is_refused_error(e) => return Err(KernelError::Refused(e.clone())),
            Ok(false) | Err(_) => {
                if !self.eval_pipe_assignment_with_fallback(&tmp, strip_outer_parens(expr))? {
                    let prev_strict = self.scene.strict_manifold;
                    self.scene.strict_manifold = false;
                    let res = sculta_lang::eval_script(&mut self.scene, FormaDialect::Pipe, &code);
                    self.scene.strict_manifold = prev_strict;
                    res.map_err(KernelError::Failed)?;
                }
            }
        }
        let mesh = (**self
            .scene
            .get_part(&tmp)
            .map_err(|e| KernelError::Failed(e.to_string()))?)
        .clone();
        let _ = self.scene.remove_part(&tmp);
        Ok(mesh)
    }

    fn eval_tool_instances(
        &mut self,
        tool_expr: &str,
        at_expr: Option<&str>,
    ) -> Result<Vec<PolyMesh>, KernelError> {
        self.check_deadline()?;
        let base_tool = self.eval_expr_to_mesh(tool_expr)?;
        let Some(at_raw) = at_expr else {
            return Ok(vec![base_tool]);
        };
        let offsets = self.eval_at_offsets(at_raw)?;
        let est_tool_faces = mesh_face_count(&base_tool).saturating_mul(offsets.len());
        self.check_face_budget(est_tool_faces, "boolean tool instances")?;
        let mut out = Vec::with_capacity(offsets.len());
        for off in offsets {
            self.check_deadline()?;
            let mut inst = base_tool.clone();
            if off.len_sq() > 1e-24 {
                inst.translate(off);
            }
            out.push(inst);
        }
        Ok(out)
    }

    fn eval_at_offsets(&mut self, at_expr: &str) -> Result<Vec<Vec3>, KernelError> {
        let trimmed = at_expr.trim();
        // If `at=[p0, p1, ...]`, evaluate each point expression individually via forma.
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let inner = &trimmed[1..trimmed.len() - 1];
            let items = split_top_level_commas(inner);
            if !items.is_empty() && !inner.contains(" for ") {
                let mut offsets = Vec::with_capacity(items.len());
                for item in items {
                    self.check_deadline()?;
                    if !item.is_empty() {
                        offsets.push(self.eval_single_point(&item)?);
                    }
                }
                if !offsets.is_empty() {
                    return Ok(offsets);
                }
            }
        }
        self.check_deadline()?;
        Ok(vec![self.eval_single_point(trimmed)?])
    }

    fn eval_single_point(&mut self, pt_expr: &str) -> Result<Vec3, KernelError> {
        let probe = self.fresh_temp("probe");
        let code = self.with_defs(&format!("{probe} = box(1, 1, 1, at={pt_expr})"));
        let prev_strict = self.scene.strict_manifold;
        self.scene.strict_manifold = false;
        let res = sculta_lang::eval_script(&mut self.scene, FormaDialect::Pipe, &code);
        self.scene.strict_manifold = prev_strict;
        res.map_err(KernelError::Failed)?;
        let center = self
            .scene
            .get_part(&probe)
            .map_err(|e| KernelError::Failed(e.to_string()))?
            .aabb()
            .center();
        let _ = self.scene.remove_part(&probe);
        Ok(center)
    }

    fn replay_compact(&mut self, src: &str) -> Result<(), KernelError> {
        for raw_line in src.lines() {
            self.check_deadline()?;
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() || line.starts_with("//") {
                continue;
            }
            if self.force_manifold && self.eval_compact_bool_fallback(line)? {
                continue;
            }
            match self.try_forma_stmt(FormaDialect::Compact, line) {
                Ok(true) => continue,
                Err(ref e) if is_refused_error(e) => return Err(KernelError::Refused(e.clone())),
                Ok(false) | Err(_) => {
                    if self.eval_compact_bool_fallback(line)? {
                        continue;
                    }
                    self.scene.strict_manifold = self.opts.strict_manifold;
                    sculta_lang::eval_script(&mut self.scene, FormaDialect::Compact, line)
                        .map_err(KernelError::Failed)?;
                }
            }
        }
        Ok(())
    }

    fn eval_compact_bool_fallback(&mut self, line: &str) -> Result<bool, KernelError> {
        let Some((cmd, target, rest)) = split_compact_bool_line(line) else {
            return Ok(false);
        };
        let op = match cmd {
            "add" => BoolOp::Union,
            "sub" => BoolOp::Difference,
            "int" => BoolOp::Intersect,
            _ => return Ok(false),
        };

        let a_mesh = (**self
            .scene
            .get_part(target)
            .map_err(|e| KernelError::Failed(e.to_string()))?)
        .clone();

        let (tools, consumed_part) =
            if !rest.contains(char::is_whitespace) && self.scene.get_part(rest).is_ok() {
                let other = (**self
                    .scene
                    .get_part(rest)
                    .map_err(|e| KernelError::Failed(e.to_string()))?)
                .clone();
                (vec![other], Some(rest.to_owned()))
            } else {
                let tmp = self.fresh_temp("ctool");
                let prev_strict = self.scene.strict_manifold;
                self.scene.strict_manifold = false;
                let eval_res = sculta_lang::eval_script(
                    &mut self.scene,
                    FormaDialect::Compact,
                    &format!("new {tmp} {rest}"),
                );
                self.scene.strict_manifold = prev_strict;
                eval_res.map_err(KernelError::Failed)?;
                let b_mesh = (**self
                    .scene
                    .get_part(&tmp)
                    .map_err(|e| KernelError::Failed(e.to_string()))?)
                .clone();
                let _ = self.scene.remove_part(&tmp);
                (vec![b_mesh], None)
            };

        let res = self.run_manifold_boolean(&a_mesh, &tools, op)?;
        if !is_valid_solid(&res) {
            return Ok(false);
        }
        self.set_part_checked(target, res)?;
        if let Some(other) = consumed_part {
            let _ = self.scene.remove_part(&other);
        }
        self.used_fallback = true;
        Ok(true)
    }
}

fn split_compact_bool_line(line: &str) -> Option<(&str, &str, &str)> {
    let trimmed = line.split('#').next().unwrap_or("").trim();
    let cmd_end = trimmed.find(char::is_whitespace)?;
    let cmd = &trimmed[..cmd_end];
    let after_cmd = trimmed[cmd_end..].trim_start();
    let target_end = after_cmd.find(char::is_whitespace)?;
    let target = &after_cmd[..target_end];
    let rest = after_cmd[target_end..].trim();
    if rest.is_empty() {
        return None;
    }
    Some((cmd, target, rest))
}

fn is_refused_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("filesystem import disabled")
        || lower.contains("sandboxed mode")
        || lower.contains("exceeding safety budget")
        || lower.contains("exceeded face limit")
        || lower.contains("max_faces")
        || lower.contains("face budget")
        || lower.contains("maximum statement limit")
        || lower.contains("max_statements")
        || (lower.contains("array") && lower.contains("exceed"))
}

struct PipeBoolStage {
    op: BoolOp,
    tool_expr: String,
    at_expr: Option<String>,
}

struct FunctionalBool {
    op: BoolOp,
    lhs_expr: String,
    tool_expr: String,
    at_expr: Option<String>,
}

fn parse_bool_op_name(name: &str) -> Option<BoolOp> {
    match name {
        "add" | "union" => Some(BoolOp::Union),
        "cut" | "sub" | "diff" => Some(BoolOp::Difference),
        "intersect" => Some(BoolOp::Intersect),
        _ => None,
    }
}

fn split_call(stage: &str) -> Option<(&str, &str)> {
    let s = stage.trim();
    let open = s.find('(')?;
    if !s.ends_with(')') {
        return None;
    }
    let name = s[..open].trim();
    if name.is_empty() || !name.bytes().all(is_ident_char) {
        return None;
    }
    // Verify the opening `(` matches the final `)` (not e.g. `add(a) + b`).
    let mut depth = 0usize;
    let mut in_str: Option<char> = None;
    let mut chars = s[open..].char_indices();
    while let Some((rel_idx, ch)) = chars.next() {
        if let Some(q) = in_str {
            if ch == '\\' {
                let _ = chars.next();
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            in_str = Some(ch);
            continue;
        }
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
            if depth == 0 {
                if open + rel_idx + ch.len_utf8() != s.len() {
                    return None;
                }
                break;
            }
        }
    }
    Some((name, &s[open + 1..s.len() - 1]))
}

fn parse_pipe_boolean_stage(stage: &str) -> Option<PipeBoolStage> {
    let (name, args_str) = split_call(stage)?;
    let op = parse_bool_op_name(name)?;
    let args = split_top_level_commas(args_str);
    let mut tool_expr: Option<String> = None;
    let mut at_expr: Option<String> = None;

    for arg in args {
        if let Some((k, v)) = split_kwarg(&arg) {
            match k {
                "other" => tool_expr = Some(v.to_owned()),
                "at" => at_expr = Some(v.to_owned()),
                _ => return None,
            }
        } else if tool_expr.is_none() {
            tool_expr = Some(arg);
        } else {
            return None;
        }
    }

    Some(PipeBoolStage {
        op,
        tool_expr: tool_expr?,
        at_expr,
    })
}

fn parse_functional_boolean(stage: &str) -> Option<FunctionalBool> {
    let (name, args_str) = split_call(stage)?;
    let op = parse_bool_op_name(name)?;
    let args = split_top_level_commas(args_str);
    let mut pos: Vec<String> = Vec::new();
    let mut other_kw: Option<String> = None;
    let mut at_expr: Option<String> = None;

    for arg in args {
        if let Some((k, v)) = split_kwarg(&arg) {
            match k {
                "other" => other_kw = Some(v.to_owned()),
                "at" => at_expr = Some(v.to_owned()),
                _ => return None,
            }
        } else {
            pos.push(arg);
        }
    }

    let lhs_expr = pos.first()?.clone();
    let tool_expr = pos.get(1).cloned().or(other_kw)?;
    if pos.len() > 2 {
        return None;
    }

    Some(FunctionalBool {
        op,
        lhs_expr,
        tool_expr,
        at_expr,
    })
}

fn split_kwarg(arg: &str) -> Option<(&str, &str)> {
    let bytes = arg.as_bytes();
    let mut depth = 0usize;
    let mut in_str: Option<char> = None;
    let mut chars = arg.char_indices();
    while let Some((i, ch)) = chars.next() {
        if let Some(q) = in_str {
            if ch == '\\' {
                let _ = chars.next();
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_str = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '=' if depth == 0 => {
                let next = bytes.get(i + 1).copied();
                let prev = if i > 0 { Some(bytes[i - 1]) } else { None };
                if matches!(next, Some(b'=')) || matches!(prev, Some(b'=' | b'!' | b'<' | b'>')) {
                    continue;
                }
                let k = arg[..i].trim();
                let v = arg[i + 1..].trim();
                if !k.is_empty() && k.bytes().all(is_ident_char) && !v.is_empty() {
                    return Some((k, v));
                }
                return None;
            }
            _ => {}
        }
    }
    None
}

fn split_assignment(stmt: &str) -> Option<(&str, &str)> {
    let bytes = stmt.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let start = i;
    if i >= bytes.len() || !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        return None;
    }
    while i < bytes.len() && is_ident_char(bytes[i]) {
        i += 1;
    }
    let ident = &stmt[start..i];
    if ident == "def" {
        return None;
    }
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'=' && bytes.get(i + 1) != Some(&b'=') {
        let rhs = stmt[i + 1..].trim();
        if !rhs.is_empty() {
            return Some((ident, rhs));
        }
    }
    None
}

fn strip_outer_parens(s: &str) -> &str {
    let t = s.trim();
    if !(t.starts_with('(') && t.ends_with(')')) {
        return t;
    }
    let mut depth = 0usize;
    let mut in_str: Option<char> = None;
    let mut chars = t.char_indices();
    while let Some((i, ch)) = chars.next() {
        if let Some(q) = in_str {
            if ch == '\\' {
                let _ = chars.next();
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_str = Some(ch),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return if i + ch.len_utf8() == t.len() {
                        t[1..t.len() - 1].trim()
                    } else {
                        t
                    };
                }
            }
            _ => {}
        }
    }
    t
}

fn split_pipe_statements(src: &str) -> Vec<String> {
    let mut raw_stmts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = src.chars().peekable();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut in_str: Option<char> = None;

    while let Some(ch) = chars.next() {
        if let Some(q) = in_str {
            cur.push(ch);
            if ch == '\\' {
                if let Some(escaped) = chars.next() {
                    cur.push(escaped);
                }
            } else if ch == q {
                in_str = None;
            }
            continue;
        }

        // Skip `# ...` and `// ...` comments to end of line.
        if ch == '#' || (ch == '/' && chars.peek() == Some(&'/')) {
            while chars.peek().is_some_and(|&c| c != '\n') {
                chars.next();
            }
            continue;
        }

        match ch {
            '"' | '\'' => {
                in_str = Some(ch);
                cur.push(ch);
            }
            '(' => {
                paren += 1;
                cur.push('(');
            }
            ')' => {
                paren = paren.saturating_sub(1);
                cur.push(')');
            }
            '[' => {
                bracket += 1;
                cur.push('[');
            }
            ']' => {
                bracket = bracket.saturating_sub(1);
                cur.push(']');
            }
            ';' | '\n' if paren == 0 && bracket == 0 => {
                let t = cur.trim();
                if !t.is_empty() {
                    raw_stmts.push(t.to_owned());
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    let tail = cur.trim();
    if !tail.is_empty() {
        raw_stmts.push(tail.to_owned());
    }

    // Join multi-line pipe continuations (`\n  | op(...)`) onto the previous statement.
    let mut merged: Vec<String> = Vec::with_capacity(raw_stmts.len());
    for stmt in raw_stmts {
        if stmt.starts_with('|')
            && let Some(prev) = merged.last_mut()
        {
            prev.push(' ');
            prev.push_str(&stmt);
            continue;
        }
        merged.push(stmt);
    }
    merged
}

fn split_pipe_stages(rhs: &str) -> Vec<String> {
    let mut stages = Vec::new();
    let mut cur = String::new();
    let mut chars = rhs.chars();
    let mut depth = 0usize;
    let mut in_str: Option<char> = None;

    while let Some(ch) = chars.next() {
        if let Some(q) = in_str {
            cur.push(ch);
            if ch == '\\' {
                if let Some(escaped) = chars.next() {
                    cur.push(escaped);
                }
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                in_str = Some(ch);
                cur.push(ch);
            }
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(ch);
            }
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            '|' if depth == 0 => {
                let t = cur.trim();
                if !t.is_empty() {
                    stages.push(t.to_owned());
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    let tail = cur.trim();
    if !tail.is_empty() {
        stages.push(tail.to_owned());
    }
    stages
}

fn split_top_level_commas(s: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars();
    let mut depth = 0usize;
    let mut in_str: Option<char> = None;

    while let Some(ch) = chars.next() {
        if let Some(q) = in_str {
            cur.push(ch);
            if ch == '\\' {
                if let Some(escaped) = chars.next() {
                    cur.push(escaped);
                }
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                in_str = Some(ch);
                cur.push(ch);
            }
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(ch);
            }
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            ',' if depth == 0 => {
                let t = cur.trim();
                if !t.is_empty() {
                    items.push(t.to_owned());
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    let tail = cur.trim();
    if !tail.is_empty() {
        items.push(tail.to_owned());
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_contains_call_keyword_does_not_panic() {
        let src = "// 2×2 — größe — 日本語\nres = box(2, 2, 2) | add(box(2, 2, 2, at=(2, 2, 2)))";
        assert!(contains_call_keyword(src, "add"));
        assert!(!contains_call_keyword(src, "cut"));
        assert!(script_has_boolean(src, Dialect::Pipe));
    }

    #[test]
    fn utf8_split_and_rewrite_helpers_round_trip() {
        let src = "// 2×2 — größe\n_a = box(2, 2, 2) | material(\"grün — 2×2\")\nres = _a | add(box(2, 2, 2, at=(2, 2, 2))) | material(\"größe\")\n";
        let stmts = split_pipe_statements(src);
        assert_eq!(
            stmts,
            vec![
                "_a = box(2, 2, 2) | material(\"grün — 2×2\")",
                "res = _a | add(box(2, 2, 2, at=(2, 2, 2))) | material(\"größe\")",
            ]
        );

        let stages =
            split_pipe_stages("_a | add(box(2, 2, 2, at=(2, 2, 2))) | material(\"größe — 2×2\")");
        assert_eq!(
            stages,
            vec![
                "_a",
                "add(box(2, 2, 2, at=(2, 2, 2)))",
                "material(\"größe — 2×2\")",
            ]
        );

        let args =
            split_top_level_commas("name=\"größe — 2×2\", color=(0.2, 0.5, 0.8), tag=\"日本語\"");
        assert_eq!(
            args,
            vec![
                "name=\"größe — 2×2\"",
                "color=(0.2, 0.5, 0.8)",
                "tag=\"日本語\"",
            ]
        );

        let mut aliases = HashMap::new();
        aliases.insert("_a".to_owned(), "theuth_mf_local_0".to_owned());
        let rewritten = rewrite_local_refs_with(
            "_a | material(\"größe — 2×2 — _a\") | add(box(2, 2, 2))",
            &aliases,
        );
        assert_eq!(
            rewritten,
            "theuth_mf_local_0 | material(\"größe — 2×2 — _a\") | add(box(2, 2, 2))"
        );
    }

    #[test]
    fn compact_split_does_not_match_target_inside_command() {
        assert_eq!(
            split_compact_bool_line("add a box 2 2 2 @ 2 2 2"),
            Some(("add", "a", "box 2 2 2 @ 2 2 2"))
        );
        assert_eq!(
            split_compact_bool_line("add d b # 2×2 — größe"),
            Some(("add", "d", "b"))
        );
        assert_eq!(
            split_compact_bool_line("sub u box 1 1 1"),
            Some(("sub", "u", "box 1 1 1"))
        );
        assert_eq!(
            split_compact_bool_line("add größe box 2 2 2 @ 2 2 2"),
            Some(("add", "größe", "box 2 2 2 @ 2 2 2"))
        );
    }
}
