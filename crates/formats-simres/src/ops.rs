//! Format-neutral ops over a [`Sim`]: inspect, query, render, convert, diff.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use base64::Engine as _;
use formats::{Ctx, FmtError, OpResult, Output};
use serde_json::{Value, json};

use crate::model::{Field, Loc, Sim, Stats, fmt_num, num, scalarize, scalarize_raw};

fn arg_str<'a>(args: &'a Value, k: &str) -> Option<&'a str> {
    args.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn bounds_json(sim: &Sim) -> Value {
    let (lo, hi) = sim.mesh.bounds();
    json!({"min": lo.map(num), "max": hi.map(num), "size": [num(hi[0]-lo[0]), num(hi[1]-lo[1]), num(hi[2]-lo[2])]})
}

/// Compact structural summary (no field reads).
pub fn overview(sim: &Sim, ctx: &Ctx) -> (Value, bool) {
    let m = &sim.mesh;
    let mut truncated = false;
    let cap = ctx.max_rows;
    let blocks: Vec<Value> = m
        .blocks
        .iter()
        .take(cap)
        .map(|b| {
            let mut v = json!({"name": b.name, "id": b.id, "element_type": b.etype, "cells": b.end - b.start});
            if !b.zone.is_empty() {
                v["zone"] = json!(b.zone);
            }
            v
        })
        .collect();
    truncated |= m.blocks.len() > cap;
    let sets: Vec<Value> = m
        .sets
        .iter()
        .take(cap)
        .map(|s| {
            let mut v = json!({"name": s.name, "kind": s.kind, "id": s.id, "nodes": s.nodes.len()});
            if s.faces > 0 {
                v["faces"] = json!(s.faces);
            }
            if !s.stype.is_empty() {
                v["type"] = json!(s.stype);
            }
            v
        })
        .collect();
    truncated |= m.sets.len() > cap;
    let nt = sim.times.len();
    let shown: Vec<Value> = if nt <= 50 {
        sim.times.iter().map(|&t| num(t)).collect()
    } else {
        truncated = true;
        sim.times
            .iter()
            .take(25)
            .chain(sim.times.iter().skip(nt - 25))
            .map(|&t| num(t))
            .collect()
    };
    let mut time = json!({"steps": nt, "values": shown});
    if nt > 0 {
        time["first"] = num(sim.times[0]);
        time["last"] = num(sim.times[nt - 1]);
    }
    if sim
        .step_labels
        .iter()
        .zip(&sim.times)
        .any(|(l, t)| *l != format!("t={t}"))
    {
        time["labels"] = json!(sim.step_labels.iter().take(50).collect::<Vec<_>>());
    }
    let v = json!({
        "format": sim.format,
        "meta": sim.meta,
        "mesh": {
            "nodes": m.points.len(), "cells": m.ncells(), "spatial_dim": m.dim,
            "cell_types": m.shape_counts(), "bounds": bounds_json(sim),
        },
        "blocks": blocks,
        "sets": sets,
        "time": time,
    });
    (v, truncated)
}

pub fn inspect(sim: &Sim, ctx: &Ctx, args: &Value) -> Result<OpResult, FmtError> {
    let (mut v, mut truncated) = overview(sim, ctx);
    let ranges = args.get("ranges").and_then(Value::as_bool).unwrap_or(true);
    let mut vars = Vec::new();
    for (i, var) in sim.vars.iter().enumerate() {
        let mut e = json!({"name": var.name, "location": var.loc.as_str(), "components": var.ncomp, "steps": var.steps.len()});
        if let Some(c) = &var.class {
            e["class"] = json!(c);
        }
        if let Some(u) = &var.units {
            e["units"] = json!(u);
        }
        if var.steps.len() < sim.times.len() {
            e["step_indices"] = json!(var.steps.iter().take(50).collect::<Vec<_>>());
        }
        if ranges && i < 64 && std::time::Instant::now() < ctx.deadline {
            let step = sim.step_arg(&json!({}), Some(i))?;
            match sim.read(i, step, ctx) {
                Ok(f) => {
                    let (vals, label) = scalarize(&f, None)?;
                    let s = Stats::of(vals.iter().enumerate());
                    e["range_at_step"] = json!({"step": step, "of": format!("value{label}"), "min": num(s.min), "max": num(s.max), "mean": num(s.mean)});
                }
                Err(err) => e["error"] = json!(err.to_string()),
            }
        }
        vars.push(e);
    }
    truncated |= vars.len() > ctx.max_rows;
    vars.truncate(ctx.max_rows);
    v["variables"] = Value::Array(vars);
    if !sim.set_vars.is_empty() {
        v["set_variables"] = Value::Array(
            sim.set_vars
                .iter()
                .take(ctx.max_rows)
                .map(|sv| json!({"name": sv.name, "kind": sv.kind, "sets": sv.sets.iter().filter_map(|&i| sim.mesh.sets.get(i).map(|s| s.name.clone())).collect::<Vec<_>>()}))
                .collect(),
        );
    }
    if !sim.globals.is_empty() {
        v["global_variables"] = Value::Array(
            sim.globals
                .iter()
                .take(ctx.max_rows)
                .map(|(n, s)| {
                    let st = Stats::of(s.iter().enumerate());
                    json!({"name": n, "last": s.last().copied().map(num), "min": num(st.min), "max": num(st.max)})
                })
                .collect(),
        );
    }
    Ok(OpResult {
        summary: v,
        outputs: vec![],
        truncated,
    })
}

pub fn inspect_schema() -> Value {
    json!({"type": "object", "properties": {
        "ranges": {"type": "boolean", "default": true, "description": "Read every variable at its last step to report min/max/mean (first 64 variables). Set false for a fast structural overview."}
    }})
}

fn sel_schema() -> serde_json::Map<String, Value> {
    let v = json!({
        "var": {"type": "string", "description": "Variable name (see inspect.variables). Exodus nodal/element variables, CGNS FlowSolution arrays, OpenFOAM volFields (U, p, ...)."},
        "step": {"type": "integer", "description": "Time-step index (0-based; negative counts from the end). Default: last step where the variable exists."},
        "time": {"type": "number", "description": "Pick the step whose time is nearest to this value (ignored when step is given)."},
        "component": {"description": "For vector/tensor fields: \"magnitude\" (default), \"x\", \"y\", \"z\" or a component index.", "oneOf": [{"type": "string"}, {"type": "integer"}]},
    });
    v.as_object().cloned().unwrap_or_default()
}

pub fn query_schema() -> Value {
    let mut p = sel_schema();
    p.insert("ids".into(), json!({"type": "array", "items": {"type": "integer"}, "description": "0-based node indices (node variables) or cell indices (cell variables)."}));
    p.insert("set".into(), json!({"type": "string", "description": "Restrict to a named node set, side set, boundary patch or BC (inspect.sets). For OpenFOAM patches with boundary values, the patch face values are returned."}));
    p.insert("block".into(), json!({"type": "string", "description": "Restrict to an element block / zone section by name or id (inspect.blocks)."}));
    p.insert("box".into(), json!({"type": "object", "description": "Axis-aligned box: entities whose node/cell-centre coordinates fall inside.", "properties": {"min": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}, "max": {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3}}, "required": ["min", "max"]}));
    p.insert("where".into(), json!({"type": "object", "description": "Value filter on the (scalarized) variable.", "properties": {"min": {"type": "number"}, "max": {"type": "number"}}}));
    p.insert("all_steps".into(), json!({"type": "boolean", "default": false, "description": "Instead of per-entity rows, return one row of statistics per time step for the selection (a time history). Global variables (Exodus) always return their time series."}));
    p.insert("sort".into(), json!({"type": "string", "enum": ["index", "asc", "desc"], "default": "index", "description": "Row order: by index or by value."}));
    json!({"type": "object", "properties": p, "required": ["var"]})
}

/// Selected entity indices for `loc` (None = all).
fn selection(sim: &Sim, loc: Loc, args: &Value) -> Result<Option<Vec<u32>>, FmtError> {
    let m = &sim.mesh;
    let n = sim.loc_count(loc);
    let mut sel: Option<Vec<u32>> = None;
    let intersect = |sel: Option<Vec<u32>>, new: Vec<u32>| -> Option<Vec<u32>> {
        Some(match sel {
            None => new,
            Some(old) => {
                let set: std::collections::HashSet<u32> = new.into_iter().collect();
                old.into_iter().filter(|i| set.contains(i)).collect()
            }
        })
    };
    if let Some(ids) = args.get("ids").and_then(Value::as_array) {
        let v: Vec<u32> = ids
            .iter()
            .filter_map(Value::as_u64)
            .filter(|&i| (i as usize) < n)
            .map(|i| i as u32)
            .collect();
        sel = intersect(sel, v);
    }
    if let Some(name) = arg_str(args, "set") {
        let s = m
            .sets
            .iter()
            .find(|s| s.name == name || s.id.to_string() == name)
            .or_else(|| m.sets.iter().find(|s| s.name.eq_ignore_ascii_case(name)))
            .ok_or_else(|| {
                FmtError::Args(format!(
                    "no set {name:?}; sets: {}",
                    m.sets
                        .iter()
                        .map(|s| s.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?;
        let v = match loc {
            Loc::Node => s.nodes.clone(),
            Loc::Cell => {
                let mut c = s.cells.clone();
                if c.is_empty() && !s.nodes.is_empty() {
                    // Node set with a cell variable: cells touching the set.
                    let ns: std::collections::HashSet<u32> = s.nodes.iter().copied().collect();
                    c = (0..m.ncells())
                        .filter(|&i| m.cell(i).iter().any(|x| ns.contains(x)))
                        .map(|i| i as u32)
                        .collect();
                }
                c.sort_unstable();
                c.dedup();
                c
            }
        };
        sel = intersect(sel, v);
    }
    if let Some(name) = args.get("block").filter(|v| !v.is_null()) {
        let name = match name {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let b = m
            .blocks
            .iter()
            .find(|b| b.name == name || b.id.to_string() == name)
            .ok_or_else(|| FmtError::Args(format!("no block {name:?}")))?;
        let v: Vec<u32> = match loc {
            Loc::Cell => (b.start as u32..b.end as u32).collect(),
            Loc::Node => {
                let mut v: Vec<u32> = (b.start..b.end)
                    .flat_map(|c| m.cell(c).iter().copied())
                    .collect();
                v.sort_unstable();
                v.dedup();
                v
            }
        };
        sel = intersect(sel, v);
    }
    if let Some(bx) = args.get("box").filter(|v| !v.is_null()) {
        let get = |k: &str| -> Result<[f64; 3], FmtError> {
            let a = bx
                .get(k)
                .and_then(Value::as_array)
                .ok_or_else(|| FmtError::Args(format!("box.{k} must be [x, y, z]")))?;
            let mut o = [0.0; 3];
            for (i, x) in a.iter().take(3).enumerate() {
                o[i] = x.as_f64().unwrap_or(0.0);
            }
            Ok(o)
        };
        let (lo, hi) = (get("min")?, get("max")?);
        let inside = |p: [f64; 3]| (0..3).all(|k| p[k] >= lo[k] && p[k] <= hi[k]);
        let v: Vec<u32> = match loc {
            Loc::Node => (0..n)
                .filter(|&i| inside(m.points[i]))
                .map(|i| i as u32)
                .collect(),
            Loc::Cell => (0..n)
                .filter(|&i| inside(m.centroid(i)))
                .map(|i| i as u32)
                .collect(),
        };
        sel = intersect(sel, v);
    }
    Ok(sel)
}

fn coords_of(sim: &Sim, loc: Loc, i: usize) -> [f64; 3] {
    match loc {
        Loc::Node => sim.mesh.points[i],
        Loc::Cell => sim.mesh.centroid(i),
    }
}

pub fn query(sim: &Sim, ctx: &Ctx, args: &Value) -> Result<OpResult, FmtError> {
    let name = arg_str(args, "var").ok_or_else(|| FmtError::Args("`var` is required".into()))?;
    // Global variables: time series.
    if let Some((gname, series)) = sim.globals.iter().find(|(n, _)| n == name) {
        let headers = vec!["step".to_string(), "time".into(), gname.clone()];
        let rows: Vec<Vec<String>> = series
            .iter()
            .enumerate()
            .map(|(i, v)| vec![i.to_string(), fmt_num(sim.times[i]), fmt_num(*v)])
            .collect();
        return rows_result(
            ctx,
            json!({"var": gname, "kind": "global", "stats": Stats::of(series.iter().enumerate()).json()}),
            headers,
            rows,
            "global",
        );
    }
    if !sim.vars.iter().any(|v| v.name == name)
        && let Some(svi) = sim.set_vars.iter().position(|v| v.name == name)
    {
        return query_set_var(sim, ctx, args, svi);
    }
    let vi = sim.var_index(name)?;
    let var = &sim.vars[vi];
    let loc = var.loc;
    let sel = selection(sim, loc, args)?;
    let comp = args.get("component");
    let wmin = args
        .get("where")
        .and_then(|w| w.get("min"))
        .and_then(Value::as_f64);
    let wmax = args
        .get("where")
        .and_then(|w| w.get("max"))
        .and_then(Value::as_f64);
    let keep = |v: f64| wmin.is_none_or(|m| v >= m) && wmax.is_none_or(|m| v <= m);

    if args
        .get("all_steps")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let headers: Vec<String> = [
            "step", "time", "count", "min", "max", "mean", "std", "argmin", "argmax",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let mut rows = Vec::new();
        for &s in &var.steps {
            ctx.check_deadline()?;
            let f = sim.read(vi, s, ctx)?;
            let (vals, _) = scalarize(&f, comp)?;
            let st = match &sel {
                Some(ids) => Stats::of(
                    ids.iter()
                        .map(|&i| (i as usize, &vals[i as usize]))
                        .filter(|(_, v)| keep(**v)),
                ),
                None => Stats::of(vals.iter().enumerate().filter(|(_, v)| keep(**v))),
            };
            rows.push(vec![
                s.to_string(),
                fmt_num(sim.times.get(s).copied().unwrap_or(f64::NAN)),
                st.count.to_string(),
                fmt_num(st.min),
                fmt_num(st.max),
                fmt_num(st.mean),
                fmt_num(st.std),
                st.argmin.to_string(),
                st.argmax.to_string(),
            ]);
        }
        return rows_result(
            ctx,
            json!({"var": var.name, "location": loc.as_str(), "mode": "time_history"}),
            headers,
            rows,
            &var.name,
        );
    }

    let step = sim.step_arg(args, Some(vi))?;
    let f = sim.read(vi, step, ctx)?;
    // OpenFOAM patch query: boundary values when the patch has them.
    if let Some(set_name) = arg_str(args, "set")
        && let Some((si, s)) = sim
            .mesh
            .sets
            .iter()
            .enumerate()
            .find(|(_, s)| s.name == set_name)
        && let (Some(pv), Some((a, _)), Some(bf)) = (
            f.patches.get(&(si as u32)),
            s.boundary_range,
            sim.mesh.boundary.as_ref(),
        )
    {
        let vals = scalarize_raw(pv, f.ncomp, comp);
        let mut headers: Vec<String> = ["face", "owner_cell", "x", "y", "z"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        comp_headers(&var.name, f.ncomp, &mut headers);
        let mut rows = Vec::new();
        for (k, &v) in vals.iter().enumerate() {
            if !keep(v) {
                continue;
            }
            let face = &bf[a + k];
            let mut c = [0.0; 3];
            for &n in &face.nodes {
                let p = sim.mesh.points[n as usize];
                c = [c[0] + p[0], c[1] + p[1], c[2] + p[2]];
            }
            let d = face.nodes.len().max(1) as f64;
            let mut row = vec![
                (a + k).to_string(),
                face.cell.to_string(),
                fmt_num(c[0] / d),
                fmt_num(c[1] / d),
                fmt_num(c[2] / d),
            ];
            push_vals(&mut row, &pv[k * f.ncomp..(k + 1) * f.ncomp], v);
            rows.push(row);
        }
        sort_rows(&mut rows, args, headers.len() - 1);
        let st = Stats::of(vals.iter().enumerate());
        let summary = json!({"var": var.name, "location": "patch_face", "set": set_name, "step": step, "time": num(sim.times.get(step).copied().unwrap_or(f64::NAN)), "stats": st.json()});
        return rows_result(ctx, summary, headers, rows, &var.name);
    }
    let (vals, label) = scalarize(&f, comp)?;
    let ids: Vec<usize> = match &sel {
        Some(v) => v
            .iter()
            .map(|&i| i as usize)
            .filter(|&i| i < vals.len())
            .collect(),
        None => (0..vals.len()).collect(),
    };
    let ids: Vec<usize> = ids.into_iter().filter(|&i| keep(vals[i])).collect();
    let st = Stats::of(ids.iter().map(|&i| (i, &vals[i])));
    let mut headers: Vec<String> = vec![
        if loc == Loc::Node {
            "node".into()
        } else {
            "cell".into()
        },
        "x".into(),
        "y".into(),
        "z".into(),
    ];
    if loc == Loc::Cell {
        headers.insert(1, "block".into());
    }
    comp_headers(&var.name, f.ncomp, &mut headers);
    let mut rows = Vec::with_capacity(ids.len());
    for &i in &ids {
        if i % 65536 == 0 {
            ctx.check_deadline()?;
        }
        let p = coords_of(sim, loc, i);
        let mut row = vec![i.to_string(), fmt_num(p[0]), fmt_num(p[1]), fmt_num(p[2])];
        if loc == Loc::Cell {
            row.insert(
                1,
                sim.mesh
                    .blocks
                    .get(sim.mesh.block_of(i))
                    .map(|b| b.name.clone())
                    .unwrap_or_default(),
            );
        }
        push_vals(&mut row, &f.data[i * f.ncomp..(i + 1) * f.ncomp], vals[i]);
        rows.push(row);
    }
    let vcol = headers.len() - 1;
    sort_rows(&mut rows, args, vcol);
    let summary = json!({
        "var": var.name, "location": loc.as_str(), "of": format!("value{label}"),
        "step": step, "time": num(sim.times.get(step).copied().unwrap_or(f64::NAN)),
        "step_label": sim.step_labels.get(step),
        "selected": ids.len(), "stats": st.json(),
    });
    rows_result(ctx, summary, headers, rows, &var.name)
}

/// Node-set / side-set variable values: one row per set entry (node, or element + side), on `set` or every set
/// that stores the variable.
fn query_set_var(sim: &Sim, ctx: &Ctx, args: &Value, svi: usize) -> Result<OpResult, FmtError> {
    let sv = &sim.set_vars[svi];
    let step = sim.step_arg(args, None)?;
    let sets: Vec<usize> = match arg_str(args, "set") {
        Some(n) => {
            let i = sim
                .mesh
                .sets
                .iter()
                .position(|s| s.name == n || s.id.to_string() == n)
                .ok_or_else(|| FmtError::Args(format!("no set {n:?}")))?;
            vec![i]
        }
        None => sv.sets.clone(),
    };
    let headers: Vec<String> = [
        "set",
        "entry",
        if sv.kind == "node_set" {
            "node"
        } else {
            "cell"
        },
        "x",
        "y",
        "z",
        sv.name.as_str(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let mut rows = Vec::new();
    let mut all = Vec::new();
    for si in sets {
        ctx.check_deadline()?;
        let vals = sim.reader.read_set(sim, svi, si, step)?;
        let s = &sim.mesh.sets[si];
        for (k, v) in vals.iter().enumerate() {
            let (ent, p) = if sv.kind == "node_set" {
                let n = s.nodes.get(k).copied().unwrap_or(u32::MAX);
                (
                    n,
                    sim.mesh
                        .points
                        .get(n as usize)
                        .copied()
                        .unwrap_or([f64::NAN; 3]),
                )
            } else {
                let c = s.cells.get(k).copied().unwrap_or(u32::MAX);
                (
                    c,
                    if (c as usize) < sim.mesh.ncells() {
                        sim.mesh.centroid(c as usize)
                    } else {
                        [f64::NAN; 3]
                    },
                )
            };
            rows.push(vec![
                s.name.clone(),
                k.to_string(),
                ent.to_string(),
                fmt_num(p[0]),
                fmt_num(p[1]),
                fmt_num(p[2]),
                fmt_num(*v),
            ]);
            all.push(*v);
        }
    }
    sort_rows(&mut rows, args, 6);
    let summary = json!({
        "var": sv.name, "location": sv.kind, "step": step, "time": num(sim.times.get(step).copied().unwrap_or(f64::NAN)),
        "stats": Stats::of(all.iter().enumerate()).json(),
        "note": "node-set entries follow the sorted node list of the set",
    });
    rows_result(ctx, summary, headers, rows, &sv.name)
}

fn comp_headers(name: &str, nc: usize, h: &mut Vec<String>) {
    if nc == 1 {
        h.push(name.to_string());
    } else {
        for c in 0..nc {
            h.push(if nc == 3 {
                format!("{name}_{}", ["x", "y", "z"][c])
            } else {
                format!("{name}_{c}")
            });
        }
        h.push(format!("{name}_magnitude"));
    }
}

fn push_vals(row: &mut Vec<String>, comps: &[f64], scalar: f64) {
    if comps.len() == 1 {
        row.push(fmt_num(comps[0]));
    } else {
        row.extend(comps.iter().map(|v| fmt_num(*v)));
        row.push(fmt_num(comps.iter().map(|x| x * x).sum::<f64>().sqrt()));
    }
    let _ = scalar;
}

fn sort_rows(rows: &mut [Vec<String>], args: &Value, col: usize) {
    let key = |r: &Vec<String>| {
        r.get(col)
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(f64::NAN)
    };
    match arg_str(args, "sort") {
        Some("asc") => rows.sort_by(|a, b| key(a).total_cmp(&key(b))),
        Some("desc") => rows.sort_by(|a, b| key(b).total_cmp(&key(a))),
        _ => {}
    }
}

fn rows_result(
    ctx: &Ctx,
    mut summary: Value,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    stem: &str,
) -> Result<OpResult, FmtError> {
    let mut outputs = Vec::new();
    let truncated = rows.len() > ctx.max_rows;
    if rows.len() > 50 {
        let p = ctx.out_path(&format!("{stem}-query"), "csv");
        formats::table::write_csv(&headers, &rows, &p)?;
        outputs.push(Output::file(p));
    }
    summary["row_count"] = json!(rows.len());
    summary["columns"] = json!(headers);
    summary["rows"] = Value::Array(
        rows.into_iter()
            .take(ctx.max_rows)
            .map(|r| json!(r))
            .collect(),
    );
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

// ---------------------------------------------------------------- rendering

const NB: usize = 64;

/// Turbo colormap (Google), polynomial approximation; t in [0, 1] → sRGB.
pub fn turbo(t: f64) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    let r = 0.13572138
        + t * (4.6153926
            + t * (-42.66032258 + t * (132.13108234 + t * (-152.94239396 + t * 59.28637943))));
    let g = 0.09140261
        + t * (2.19418839
            + t * (4.84296658 + t * (-14.18503333 + t * (4.27729857 + t * 2.82956604))));
    let b = 0.1066733
        + t * (12.64194608
            + t * (-60.58204836 + t * (110.36276771 + t * (-89.90310912 + t * 27.34824973))));
    [
        r.clamp(0.0, 1.0) as f32,
        g.clamp(0.0, 1.0) as f32,
        b.clamp(0.0, 1.0) as f32,
    ]
}

const PALETTE: [[f32; 3]; 10] = [
    [0.31, 0.47, 0.65],
    [0.95, 0.56, 0.17],
    [0.35, 0.63, 0.31],
    [0.88, 0.34, 0.35],
    [0.46, 0.72, 0.70],
    [0.93, 0.79, 0.28],
    [0.69, 0.48, 0.63],
    [1.00, 0.62, 0.65],
    [0.61, 0.46, 0.37],
    [0.73, 0.69, 0.67],
];

fn hex(c: [f32; 3]) -> String {
    format!(
        "#{:02x}{:02x}{:02x}",
        (c[0] * 255.0) as u8,
        (c[1] * 255.0) as u8,
        (c[2] * 255.0) as u8
    )
}

/// What to colour the surface by.
pub struct Coloring {
    pub title: String,
    /// Per node or per cell scalar.
    pub values: Vec<f64>,
    pub loc: Loc,
    /// OpenFOAM patch values (scalarized) keyed by patch set index.
    pub patches: HashMap<u32, Vec<f64>>,
}

pub struct Scene {
    pub meshes: Vec<formats::mesh::Mesh>,
    pub bounds: ([f32; 3], [f32; 3]),
    pub tris: usize,
}

type Poly = Vec<([f32; 3], f64)>;

fn clip(poly: &Poly, t: f64, keep_above: bool) -> Poly {
    let mut out = Vec::with_capacity(poly.len() + 2);
    let inside = |v: f64| if keep_above { v >= t } else { v <= t };
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
        let (ia, ib) = (inside(a.1), inside(b.1));
        if ia {
            out.push(a);
        }
        if ia != ib {
            let s = ((t - a.1) / (b.1 - a.1)) as f32;
            let p = [
                a.0[0] + s * (b.0[0] - a.0[0]),
                a.0[1] + s * (b.0[1] - a.0[1]),
                a.0[2] + s * (b.0[2] - a.0[2]),
            ];
            out.push((p, t));
        }
    }
    out
}

/// Surface meshes for rendering/GLB: colour bands for a scalar (contour-banded for node data), or by block.
pub fn build_scene(
    sim: &Sim,
    ctx: &Ctx,
    coloring: Option<&Coloring>,
    range: (f64, f64),
    pick: &Pick,
) -> Result<Scene, FmtError> {
    let m = &sim.mesh;
    let surf = m.surface(ctx, &*pick.keep, pick.sets.as_deref())?;
    let p32 = |i: u32| {
        let p = m.points[i as usize];
        [p[0] as f32, p[1] as f32, p[2] as f32]
    };
    let mut tris = 0usize;
    let mut meshes: Vec<formats::mesh::Mesh> = Vec::new();
    match coloring {
        None => {
            let mut per_block: BTreeMap<usize, Vec<[f32; 3]>> = BTreeMap::new();
            for (nodes, cell, _) in &surf {
                let b = m.block_of(*cell as usize);
                let v = per_block.entry(b).or_default();
                for k in 1..nodes.len().saturating_sub(1) {
                    v.extend([p32(nodes[0]), p32(nodes[k]), p32(nodes[k + 1])]);
                    tris += 1;
                }
            }
            for (b, pos) in per_block {
                let c = PALETTE[b % PALETTE.len()];
                meshes.push(formats::mesh::Mesh {
                    name: m.blocks.get(b).map(|x| x.name.clone()).unwrap_or_default(),
                    positions: pos,
                    color: Some([c[0], c[1], c[2], 1.0]),
                    ..Default::default()
                });
            }
        }
        Some(col) => {
            let (lo, hi) = range;
            let span = if hi > lo { hi - lo } else { 1.0 };
            let norm = |v: f64| (v - lo) / span;
            let mut bins: Vec<Vec<[f32; 3]>> = vec![Vec::new(); NB];
            let mut nodata: Vec<[f32; 3]> = Vec::new();
            let bin_of = |t: f64| ((t * NB as f64).floor().max(0.0) as usize).min(NB - 1);
            let banded = col.loc == Loc::Node && surf.len() < 3_000_000;
            for (fi, (nodes, cell, patch)) in surf.iter().enumerate() {
                if fi % 65536 == 0 {
                    ctx.check_deadline()?;
                }
                if nodes.len() < 3 {
                    continue;
                }
                let face_val = || -> f64 {
                    match col.loc {
                        Loc::Cell => {
                            if let (Some(k), Some(b)) = (patch, m.boundary.as_ref())
                                && let Some(bf) = b.get(*k as usize)
                                && let Some(pv) = col.patches.get(&bf.patch)
                                && let Some(s) =
                                    m.sets.get(bf.patch as usize).and_then(|s| s.boundary_range)
                            {
                                let k = *k as usize;
                                if k >= s.0 && k - s.0 < pv.len() && pv[k - s.0].is_finite() {
                                    return pv[k - s.0];
                                }
                            }
                            col.values.get(*cell as usize).copied().unwrap_or(f64::NAN)
                        }
                        Loc::Node => {
                            nodes
                                .iter()
                                .map(|&n| col.values.get(n as usize).copied().unwrap_or(f64::NAN))
                                .sum::<f64>()
                                / nodes.len() as f64
                        }
                    }
                };
                if banded {
                    let vals: Vec<f64> = nodes
                        .iter()
                        .map(|&n| col.values.get(n as usize).copied().unwrap_or(f64::NAN))
                        .collect();
                    if vals.iter().any(|v| !v.is_finite()) {
                        for k in 1..nodes.len() - 1 {
                            nodata.extend([p32(nodes[0]), p32(nodes[k]), p32(nodes[k + 1])]);
                        }
                        continue;
                    }
                    for k in 1..nodes.len() - 1 {
                        let tri: Poly = [0, k, k + 1]
                            .iter()
                            .map(|&j| (p32(nodes[j]), norm(vals[j]).clamp(0.0, 1.0)))
                            .collect();
                        let (tmin, tmax) =
                            tri.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |a, v| {
                                (a.0.min(v.1), a.1.max(v.1))
                            });
                        let (b0, b1) = (bin_of(tmin), bin_of(tmax));
                        if b0 == b1 {
                            bins[b0].extend(tri.iter().map(|v| v.0));
                            tris += 1;
                            continue;
                        }
                        for (b, bin) in bins.iter_mut().enumerate().take(b1 + 1).skip(b0) {
                            let mut poly = tri.clone();
                            if b > b0 {
                                poly = clip(&poly, b as f64 / NB as f64, true);
                            }
                            if b < b1 {
                                poly = clip(&poly, (b + 1) as f64 / NB as f64, false);
                            }
                            for q in 1..poly.len().saturating_sub(1) {
                                bin.extend([poly[0].0, poly[q].0, poly[q + 1].0]);
                                tris += 1;
                            }
                        }
                    }
                } else {
                    let v = face_val();
                    let target = if v.is_finite() {
                        &mut bins[bin_of(norm(v))]
                    } else {
                        &mut nodata
                    };
                    for k in 1..nodes.len() - 1 {
                        target.extend([p32(nodes[0]), p32(nodes[k]), p32(nodes[k + 1])]);
                        tris += 1;
                    }
                }
            }
            for (b, pos) in bins.into_iter().enumerate() {
                if pos.is_empty() {
                    continue;
                }
                let c = turbo((b as f64 + 0.5) / NB as f64);
                let (a, z) = (
                    lo + span * b as f64 / NB as f64,
                    lo + span * (b + 1) as f64 / NB as f64,
                );
                meshes.push(formats::mesh::Mesh {
                    name: format!("{} {}..{}", col.title, fmt_num(a), fmt_num(z)),
                    positions: pos,
                    color: Some([c[0], c[1], c[2], 1.0]),
                    ..Default::default()
                });
            }
            if !nodata.is_empty() {
                meshes.push(formats::mesh::Mesh {
                    name: "no data".into(),
                    positions: nodata,
                    color: Some([0.6, 0.6, 0.6, 1.0]),
                    ..Default::default()
                });
            }
        }
    }
    if meshes.is_empty() {
        return Err(FmtError::Unsupported(
            "the mesh has no renderable faces (only point or line cells in the selection)".into(),
        ));
    }
    let bounds = formats::mesh::bounds(&meshes);
    Ok(Scene {
        meshes,
        bounds,
        tris,
    })
}

/// Pick a default view: look along a very thin axis (2D cases), else iso.
pub fn default_view(b: ([f32; 3], [f32; 3])) -> &'static str {
    let s = [b.1[0] - b.0[0], b.1[1] - b.0[1], b.1[2] - b.0[2]];
    let mx = s.iter().cloned().fold(0.0f32, f32::max);
    if mx <= 0.0 {
        return "iso";
    }
    if s[2] <= 0.12 * mx {
        "top"
    } else if s[1] <= 0.12 * mx {
        "front"
    } else if s[0] <= 0.12 * mx {
        "right"
    } else {
        "iso"
    }
}

fn png_size(bytes: &[u8]) -> (u32, u32) {
    if bytes.len() < 24 {
        return (1, 1);
    }
    let r = |o: usize| u32::from_be_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    (r(16), r(20))
}

fn esc(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub struct Legend<'a> {
    pub title: &'a str,
    pub subtitle: &'a str,
    /// Colour bar (range) or block legend.
    pub range: Option<(f64, f64)>,
    pub blocks: Vec<(String, [f32; 3])>,
}

/// Render `scene` to a PNG with a title and colour bar / block legend.
pub fn render_png(
    scene: &Scene,
    ctx: &Ctx,
    out: &Path,
    view: &str,
    width: u32,
    frame: Option<([f32; 3], [f32; 3])>,
    legend: &Legend,
) -> Result<(), FmtError> {
    let width = width.clamp(400, 8192);
    let side = (width as f64 * 0.17).round() as u32;
    let img_w = width - side;
    let tmp = ctx.out_path("simres-raster", "png");
    formats::mesh::render_png_framed(&scene.meshes, &tmp, view, img_w, frame)?;
    let bytes = std::fs::read(&tmp)?;
    let _ = std::fs::remove_file(&tmp);
    let (iw, ih) = png_size(&bytes);
    let scale = img_w as f64 / iw.max(1) as f64;
    let ih = (ih as f64 * scale).round() as u32;
    let head = 70u32;
    let h = head + ih.max(420) + 16;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let fs = (width as f64 / 1600.0 * 18.0).max(11.0);
    let mut s = String::new();
    let _ = write!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="{width}" height="{h}" viewBox="0 0 {width} {h}"><rect width="100%" height="100%" fill="white"/>"#
    );
    let _ = write!(
        s,
        r##"<text x="20" y="{}" font-family="Helvetica, Arial, sans-serif" font-size="{}" font-weight="bold" fill="#222">{}</text><text x="20" y="{}" font-family="Helvetica, Arial, sans-serif" font-size="{}" fill="#555">{}</text>"##,
        fs * 1.6,
        fs * 1.3,
        esc(legend.title),
        fs * 3.1,
        fs * 0.9,
        esc(legend.subtitle)
    );
    let _ = write!(
        s,
        r#"<image x="0" y="{head}" width="{img_w}" height="{ih}" xlink:href="data:image/png;base64,{b64}"/>"#
    );
    let bx = img_w as f64 + side as f64 * 0.12;
    if let Some((lo, hi)) = legend.range {
        let bh = (ih.max(420) as f64 * 0.8).min(900.0);
        let by = head as f64 + (ih.max(420) as f64 - bh) / 2.0;
        let bw = side as f64 * 0.16;
        for b in 0..NB {
            let c = turbo((b as f64 + 0.5) / NB as f64);
            let y = by + bh - (b + 1) as f64 * bh / NB as f64;
            let _ = write!(
                s,
                r#"<rect x="{bx:.1}" y="{y:.2}" width="{bw:.1}" height="{:.2}" fill="{}"/>"#,
                bh / NB as f64 + 0.6,
                hex(c)
            );
        }
        let _ = write!(
            s,
            r##"<rect x="{bx:.1}" y="{by:.1}" width="{bw:.1}" height="{bh:.1}" fill="none" stroke="#333" stroke-width="1"/>"##
        );
        for k in 0..=6 {
            let t = k as f64 / 6.0;
            let y = by + bh - t * bh;
            let v = lo + (hi - lo) * t;
            let _ = write!(
                s,
                r##"<line x1="{:.1}" y1="{y:.1}" x2="{:.1}" y2="{y:.1}" stroke="#333"/><text x="{:.1}" y="{:.1}" font-family="Helvetica, Arial, sans-serif" font-size="{:.1}" fill="#222">{}</text>"##,
                bx + bw,
                bx + bw + 6.0,
                bx + bw + 10.0,
                y + fs * 0.35,
                fs * 0.85,
                esc(&fmt_num(v))
            );
        }
    } else {
        let mut y = head as f64 + 30.0;
        for (name, c) in legend.blocks.iter().take(30) {
            let _ = write!(
                s,
                r##"<rect x="{bx:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="{}" stroke="#333"/><text x="{:.1}" y="{y:.1}" font-family="Helvetica, Arial, sans-serif" font-size="{:.1}" fill="#222">{}</text>"##,
                y - fs * 0.8,
                fs,
                fs,
                hex(*c),
                bx + fs * 1.5,
                fs * 0.85,
                esc(&name.chars().take(22).collect::<String>())
            );
            y += fs * 1.6;
        }
    }
    s.push_str("</svg>");
    formats::render::svg_to_png(&s, out, width)
}

pub fn render_schema() -> Value {
    let mut p = sel_schema();
    p.insert("var".into(), json!({"type": "string", "description": "Variable to colour the surface by. Omit to colour by block/zone."}));
    p.insert("view".into(), json!({"type": "string", "enum": ["iso", "top", "front", "right", "bottom", "back", "left"], "description": "Camera (Z-up). Default: looks along a very thin axis for 2D cases, else iso."}));
    p.insert("width".into(), json!({"type": "integer", "default": 1600, "minimum": 400, "maximum": 8192, "description": "PNG width in pixels."}));
    p.insert("range".into(), json!({"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2, "description": "Colour-scale [min, max]; default the data range on the rendered surface."}));
    p.insert("blocks".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Only render these blocks/zones (names or ids)."}));
    p.insert("sets".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Draw only the faces of these sets instead of the outer boundary: OpenFOAM patches, Exodus side sets, CGNS boundary element sections or BCs (name, short name after the zone, or type such as BCWall / wall). Use to see walls inside a far-field box."}));
    p.insert("glb".into(), json!({"type": "boolean", "default": true, "description": "Also write the coloured surface as GLB."}));
    json!({"type": "object", "properties": p})
}

/// What part of the mesh surface to draw: blocks (filter) and optionally only named sets' faces.
pub struct Pick {
    pub keep: Box<dyn Fn(usize) -> bool>,
    pub sets: Option<Vec<usize>>,
}

fn pick(sim: &Sim, args: &Value) -> Result<Pick, FmtError> {
    let keep: Box<dyn Fn(usize) -> bool> = match args.get("blocks").and_then(Value::as_array) {
        Some(list) if !list.is_empty() => {
            let want: Vec<String> = list
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string())
                })
                .collect();
            let keep: Vec<bool> = sim
                .mesh
                .blocks
                .iter()
                .map(|b| {
                    want.iter()
                        .any(|w| *w == b.name || *w == b.id.to_string() || *w == b.zone)
                })
                .collect();
            Box::new(move |i| keep.get(i).copied().unwrap_or(false))
        }
        _ => Box::new(|_| true),
    };
    let sets = match args.get("sets").and_then(Value::as_array) {
        Some(list) if !list.is_empty() => {
            let mut idx = Vec::new();
            for w in list.iter().filter_map(Value::as_str) {
                let hits: Vec<usize> = sim
                    .mesh
                    .sets
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| {
                        s.name == w || s.name.rsplit('/').next() == Some(w) || s.stype == w
                    })
                    .map(|(i, _)| i)
                    .collect();
                if hits.is_empty() {
                    return Err(FmtError::Args(format!(
                        "no set {w:?}; sets: {}",
                        sim.mesh
                            .sets
                            .iter()
                            .map(|s| s.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
                if hits.iter().all(|&i| {
                    sim.mesh.sets[i].face_list.is_empty()
                        && sim.mesh.sets[i].boundary_range.is_none()
                }) {
                    return Err(FmtError::Args(format!(
                        "set {w:?} has no faces to draw (node set or point-range BC)"
                    )));
                }
                idx.extend(hits);
            }
            Some(idx)
        }
        _ => None,
    };
    Ok(Pick { keep, sets })
}

/// Resolve the colouring of a render: (coloring, field label, step).
pub fn coloring_for(
    sim: &Sim,
    ctx: &Ctx,
    args: &Value,
) -> Result<Option<(Coloring, usize)>, FmtError> {
    let Some(name) = arg_str(args, "var") else {
        return Ok(None);
    };
    let vi = sim.var_index(name)?;
    let step = sim.step_arg(args, Some(vi))?;
    let f: Field = sim.read(vi, step, ctx)?;
    let (values, label) = scalarize(&f, args.get("component"))?;
    let patches = f
        .patches
        .iter()
        .map(|(k, v)| (*k, scalarize_raw(v, f.ncomp, args.get("component"))))
        .collect();
    Ok(Some((
        Coloring {
            title: format!("{}{}", sim.vars[vi].name, label),
            values,
            loc: sim.vars[vi].loc,
            patches,
        },
        step,
    )))
}

/// Range of the values that end up on the surface.
pub fn surface_range(
    sim: &Sim,
    ctx: &Ctx,
    col: &Coloring,
    pick: &Pick,
) -> Result<(f64, f64), FmtError> {
    let surf = sim.mesh.surface(ctx, &*pick.keep, pick.sets.as_deref())?;
    let mut r = (f64::INFINITY, f64::NEG_INFINITY);
    fn acc(r: &mut (f64, f64), v: f64) {
        if v.is_finite() {
            r.0 = r.0.min(v);
            r.1 = r.1.max(v);
        }
    }
    for (nodes, cell, _) in &surf {
        match col.loc {
            Loc::Node => nodes.iter().for_each(|&n| {
                acc(
                    &mut r,
                    col.values.get(n as usize).copied().unwrap_or(f64::NAN),
                )
            }),
            Loc::Cell => acc(
                &mut r,
                col.values.get(*cell as usize).copied().unwrap_or(f64::NAN),
            ),
        }
    }
    for v in col.patches.values() {
        v.iter().for_each(|&x| acc(&mut r, x));
    }
    if !r.0.is_finite() {
        // Nothing on the surface: fall back to the whole field.
        for &v in &col.values {
            acc(&mut r, v);
        }
    }
    let (lo, hi) = r;
    if !lo.is_finite() {
        return Ok((0.0, 1.0));
    }
    if hi <= lo {
        let d = if lo == 0.0 { 1.0 } else { lo.abs() * 1e-6 };
        return Ok((lo - d, hi + d));
    }
    Ok((lo, hi))
}

fn range_arg(args: &Value) -> Option<(f64, f64)> {
    let a = args.get("range")?.as_array()?;
    Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?))
}

pub fn render(sim: &Sim, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let keep = pick(sim, args)?;
    let col = coloring_for(sim, ctx, args)?;
    let range = match &col {
        Some((c, _)) => range_arg(args)
            .map(Ok)
            .unwrap_or_else(|| surface_range(sim, ctx, c, &keep))?,
        None => (0.0, 1.0),
    };
    let scene = build_scene(sim, ctx, col.as_ref().map(|c| &c.0), range, &keep)?;
    let view = arg_str(args, "view")
        .unwrap_or_else(|| default_view(scene.bounds))
        .to_string();
    let width = args.get("width").and_then(Value::as_u64).unwrap_or(1600) as u32;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("result")
        .to_string();
    let stem = if stem.is_empty() || stem == "controlDict" {
        "case".to_string()
    } else {
        stem
    };
    let (title, subtitle, step) = describe(sim, path, col.as_ref());
    let legend = Legend {
        title: &title,
        subtitle: &format!("{subtitle} · view {view}"),
        range: col.as_ref().map(|_| range),
        blocks: sim
            .mesh
            .blocks
            .iter()
            .enumerate()
            .filter(|(i, _)| (keep.keep)(*i))
            .map(|(i, b)| (b.name.clone(), PALETTE[i % PALETTE.len()]))
            .collect(),
    };
    let png = ctx.out_path(
        &format!(
            "{stem}-{}",
            col.as_ref().map(|c| c.0.title.as_str()).unwrap_or("blocks")
        ),
        "png",
    );
    render_png(&scene, ctx, &png, &view, width, None, &legend)?;
    let mut outputs = vec![Output::file(&png)];
    if args.get("glb").and_then(Value::as_bool).unwrap_or(true) {
        let glb = png.with_extension("glb");
        formats::mesh::write_glb(&scene.meshes, &glb)?;
        outputs.push(Output::file(glb));
    }
    let summary = json!({
        "view": view, "triangles": scene.tris,
        "var": col.as_ref().map(|c| c.0.title.clone()),
        "location": col.as_ref().map(|c| c.0.loc.as_str()),
        "step": step, "time": step.and_then(|s| sim.times.get(s)).map(|t| num(*t)),
        "color_range": col.as_ref().map(|_| [num(range.0), num(range.1)]),
        "colormap": col.as_ref().map(|_| "turbo, 64 bands"),
        "bounds": {"min": scene.bounds.0, "max": scene.bounds.1},
        "face_sets": face_sets(sim),
    });
    Ok(OpResult {
        summary,
        outputs,
        truncated: false,
    })
}

/// Sets that `sets` can draw, with their types (hint for zooming in on walls).
fn face_sets(sim: &Sim) -> Value {
    Value::Array(
        sim.mesh
            .sets
            .iter()
            .filter(|s| !s.face_list.is_empty() || s.boundary_range.is_some())
            .take(60)
            .map(|s| json!({"name": s.name, "type": s.stype, "faces": s.faces}))
            .collect(),
    )
}

fn describe(
    sim: &Sim,
    path: &Path,
    col: Option<&(Coloring, usize)>,
) -> (String, String, Option<usize>) {
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let geo = format!(
        "{} · {} nodes · {} cells",
        fname,
        sim.mesh.points.len(),
        sim.mesh.ncells()
    );
    match col {
        Some((c, step)) => {
            let t = sim.times.get(*step).copied().unwrap_or(f64::NAN);
            let lab = sim.step_labels.get(*step).cloned().unwrap_or_default();
            let when = if lab.starts_with("t=") || lab.is_empty() {
                format!("step {step}, t = {}", fmt_num(t))
            } else {
                format!("step {step} ({lab}), t = {}", fmt_num(t))
            };
            (
                format!("{} ({}) — {when}", c.title, c.loc.as_str()),
                format!("{} {geo}", sim.format),
                Some(*step),
            )
        }
        None => (
            format!("{} mesh — {} blocks", sim.format, sim.mesh.blocks.len()),
            geo,
            None,
        ),
    }
}

// ---------------------------------------------------------------- convert

pub fn convert_schema() -> Value {
    let mut p = sel_schema();
    p.insert("var".into(), json!({"type": "string", "description": "csv/json/glb: the variable to export (csv/json default: every variable at the chosen location; glb default: colour by block). vtu always writes every variable available at the step."}));
    p.insert("location".into(), json!({"type": "string", "enum": ["node", "cell"], "description": "csv/json without var: export node or cell variables (default node when any exist)."}));
    p.insert("sets".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Draw only the faces of these sets (patches, side sets, boundary sections, BCs; name or type such as BCWallInviscid / wall) instead of the outer boundary."}));
    json!({"type": "object", "properties": p})
}

pub fn convert(
    sim: &Sim,
    ctx: &Ctx,
    path: &Path,
    to: &str,
    args: &Value,
) -> Result<OpResult, FmtError> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && *s != "controlDict")
        .unwrap_or("case")
        .to_string();
    match to {
        "csv" | "json" => {
            let (loc, vids): (Loc, Vec<usize>) = match arg_str(args, "var") {
                Some(n) => {
                    let v = sim.var_index(n)?;
                    (sim.vars[v].loc, vec![v])
                }
                None => {
                    let loc = match arg_str(args, "location") {
                        Some("cell") => Loc::Cell,
                        Some("node") => Loc::Node,
                        _ => {
                            if sim.vars.iter().any(|v| v.loc == Loc::Node) {
                                Loc::Node
                            } else {
                                Loc::Cell
                            }
                        }
                    };
                    (
                        loc,
                        sim.vars
                            .iter()
                            .enumerate()
                            .filter(|(_, v)| v.loc == loc)
                            .map(|(i, _)| i)
                            .collect(),
                    )
                }
            };
            let step = sim.step_arg(args, vids.first().copied())?;
            let mut fields = Vec::new();
            let mut skipped = Vec::new();
            for &v in &vids {
                ctx.check_deadline()?;
                match sim.read(v, step, ctx) {
                    Ok(f) => fields.push((v, f)),
                    Err(e) => {
                        skipped.push(json!({"var": sim.vars[v].name, "reason": e.to_string()}))
                    }
                }
            }
            let n = sim.loc_count(loc);
            if to == "csv" {
                let mut headers: Vec<String> =
                    vec![loc.as_str().into(), "x".into(), "y".into(), "z".into()];
                for (v, f) in &fields {
                    comp_headers(&sim.vars[*v].name, f.ncomp, &mut headers);
                }
                let mut rows = Vec::with_capacity(n);
                for i in 0..n {
                    if i % 65536 == 0 {
                        ctx.check_deadline()?;
                    }
                    let p = coords_of(sim, loc, i);
                    let mut row = vec![i.to_string(), fmt_num(p[0]), fmt_num(p[1]), fmt_num(p[2])];
                    for (_, f) in &fields {
                        let c = f.ncomp;
                        push_vals(&mut row, &f.data[i * c..(i + 1) * c], 0.0);
                    }
                    rows.push(row);
                }
                let out = ctx.out_path(&format!("{stem}-step{step}-{}", loc.as_str()), "csv");
                formats::table::write_csv(&headers, &rows, &out)?;
                let summary = json!({"to": "csv", "rows": n, "columns": headers, "step": step, "time": sim.times.get(step).map(|t| num(*t)), "skipped": skipped});
                return Ok(OpResult {
                    summary,
                    outputs: vec![Output::file(out)],
                    truncated: false,
                });
            }
            let m = &sim.mesh;
            let mut fj = serde_json::Map::new();
            for (v, f) in &fields {
                fj.insert(sim.vars[*v].name.clone(), json!({"location": sim.vars[*v].loc.as_str(), "components": f.ncomp, "values": f.data.iter().map(|x| num(*x)).collect::<Vec<_>>()}));
            }
            let (ov, _) = overview(sim, ctx);
            let doc = json!({
                "summary": ov,
                "step": step, "time": sim.times.get(step).map(|t| num(*t)),
                "points": m.points.iter().map(|p| p.map(num)).collect::<Vec<_>>(),
                "cells": {
                    "types": m.shapes.iter().map(|s| format!("{s:?}").to_lowercase()).collect::<Vec<_>>(),
                    "offsets": m.offs, "connectivity": m.conn,
                },
                "fields": fj,
            });
            let out = ctx.out_path(&format!("{stem}-step{step}"), "json");
            std::fs::write(
                &out,
                serde_json::to_vec(&doc).map_err(|e| FmtError::Other(e.to_string()))?,
            )?;
            Ok(OpResult {
                summary: json!({"to": "json", "nodes": m.points.len(), "cells": m.ncells(), "fields": fields.len(), "step": step, "skipped": skipped}),
                outputs: vec![Output::file(out)],
                truncated: false,
            })
        }
        "vtu" => {
            let step = sim.step_arg(args, None)?;
            let out = ctx.out_path(&format!("{stem}-step{step}"), "vtu");
            let written = write_vtu(sim, ctx, step, &out)?;
            Ok(OpResult {
                summary: json!({"to": "vtu", "step": step, "time": sim.times.get(step).map(|t| num(*t)), "nodes": sim.mesh.points.len(), "cells": sim.mesh.ncells(), "arrays": written, "encoding": "ascii", "note": "higher-order cells are written with their corner nodes (linear VTK types)"}),
                outputs: vec![Output::file(out)],
                truncated: false,
            })
        }
        "glb" => {
            let keep = pick(sim, args)?;
            let col = coloring_for(sim, ctx, args)?;
            let range = match &col {
                Some((c, _)) => range_arg(args)
                    .map(Ok)
                    .unwrap_or_else(|| surface_range(sim, ctx, c, &keep))?,
                None => (0.0, 1.0),
            };
            let scene = build_scene(sim, ctx, col.as_ref().map(|c| &c.0), range, &keep)?;
            let out = ctx.out_path(&stem, "glb");
            formats::mesh::write_glb(&scene.meshes, &out)?;
            Ok(OpResult {
                summary: json!({"to": "glb", "triangles": scene.tris, "parts": scene.meshes.len(), "color_range": col.as_ref().map(|_| [num(range.0), num(range.1)])}),
                outputs: vec![Output::file(out)],
                truncated: false,
            })
        }
        other => Err(FmtError::Unsupported(format!(
            "convert to {other:?}: supported csv, json, vtu, glb"
        ))),
    }
}

fn write_vtu(sim: &Sim, ctx: &Ctx, step: usize, out: &Path) -> Result<Vec<String>, FmtError> {
    use std::io::Write;
    let m = &sim.mesh;
    let mut w = std::io::BufWriter::new(std::fs::File::create(out)?);
    let nc = m.ncells();
    writeln!(w, r#"<?xml version="1.0"?>"#)?;
    writeln!(
        w,
        r#"<VTKFile type="UnstructuredGrid" version="1.0" byte_order="LittleEndian" header_type="UInt64">"#
    )?;
    writeln!(
        w,
        r#"<UnstructuredGrid><Piece NumberOfPoints="{}" NumberOfCells="{nc}">"#,
        m.points.len()
    )?;
    let mut written = Vec::new();
    let mut arrays = |w: &mut std::io::BufWriter<std::fs::File>,
                      loc: Loc|
     -> Result<(), FmtError> {
        for (vi, v) in sim.vars.iter().enumerate() {
            if v.loc != loc || (!v.steps.is_empty() && !v.steps.contains(&step)) {
                continue;
            }
            ctx.check_deadline()?;
            let Ok(f) = sim.read(vi, step, ctx) else {
                continue;
            };
            writeln!(
                w,
                r#"<DataArray type="Float64" Name="{}" NumberOfComponents="{}" format="ascii">"#,
                esc(&v.name),
                f.ncomp
            )?;
            for chunk in f.data.chunks(9 * f.ncomp.max(1)) {
                let line: Vec<String> = chunk
                    .iter()
                    .map(|x| {
                        if x.is_finite() {
                            format!("{x}")
                        } else {
                            "nan".into()
                        }
                    })
                    .collect();
                writeln!(w, "{}", line.join(" "))?;
            }
            writeln!(w, "</DataArray>")?;
            written.push(v.name.clone());
        }
        Ok(())
    };
    writeln!(w, "<PointData>")?;
    arrays(&mut w, Loc::Node)?;
    writeln!(w, "</PointData><CellData>")?;
    arrays(&mut w, Loc::Cell)?;
    writeln!(
        w,
        r#"<DataArray type="Int32" Name="block_id" format="ascii">"#
    )?;
    for b in &m.blocks {
        for _ in b.start..b.end {
            write!(w, "{} ", b.id)?;
        }
    }
    writeln!(w, "\n</DataArray></CellData>")?;
    writeln!(
        w,
        r#"<Points><DataArray type="Float64" NumberOfComponents="3" format="ascii">"#
    )?;
    for p in &m.points {
        writeln!(w, "{} {} {}", p[0], p[1], p[2])?;
    }
    writeln!(w, "</DataArray></Points><Cells>")?;
    writeln!(
        w,
        r#"<DataArray type="Int64" Name="connectivity" format="ascii">"#
    )?;
    for c in 0..nc {
        let s: Vec<String> = m.cell(c).iter().map(|x| x.to_string()).collect();
        writeln!(w, "{}", s.join(" "))?;
    }
    writeln!(
        w,
        r#"</DataArray><DataArray type="Int64" Name="offsets" format="ascii">"#
    )?;
    for c in 0..nc {
        write!(w, "{} ", m.offs[c + 1])?;
    }
    writeln!(
        w,
        r#"</DataArray><DataArray type="UInt8" Name="types" format="ascii">"#
    )?;
    for s in &m.shapes {
        write!(w, "{} ", s.vtk())?;
    }
    writeln!(w, "</DataArray>")?;
    if let Some(p) = &m.poly {
        writeln!(w, r#"<DataArray type="Int64" Name="faces" format="ascii">"#)?;
        let mut offs = Vec::with_capacity(nc);
        let mut pos = 0usize;
        for (c, shape) in m.shapes.iter().enumerate().take(nc) {
            if c % 65536 == 0 {
                ctx.check_deadline()?;
            }
            match p.cell_faces.get(&(c as u32)) {
                Some(fs) if *shape == crate::model::Shape::Polyhedron => {
                    let mut line = vec![fs.len().to_string()];
                    for &f in fs {
                        let nodes = p.face(f as usize);
                        line.push(nodes.len().to_string());
                        line.extend(nodes.iter().map(|x| x.to_string()));
                    }
                    pos += line.len();
                    writeln!(w, "{}", line.join(" "))?;
                    offs.push(pos as i64);
                }
                _ => offs.push(-1),
            }
        }
        writeln!(
            w,
            r#"</DataArray><DataArray type="Int64" Name="faceoffsets" format="ascii">"#
        )?;
        for o in offs {
            write!(w, "{o} ")?;
        }
        writeln!(w, "</DataArray>")?;
    }
    writeln!(w, "</Cells></Piece></UnstructuredGrid></VTKFile>")?;
    w.flush()?;
    Ok(written)
}

// ---------------------------------------------------------------- diff

pub fn diff_schema() -> Value {
    let mut p = sel_schema();
    p.insert("var".into(), json!({"type": "string", "description": "Variable for the before/after images (default: the first variable present in both). Statistics cover every common variable."}));
    p.insert("vars".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Limit the statistics to these variables."}));
    p.insert("max_steps".into(), json!({"type": "integer", "default": 12, "description": "Compare at most this many steps per variable (evenly spaced, always including the first and last common step)."}));
    p.insert("tolerance".into(), json!({"type": "number", "default": 0.0, "description": "Absolute difference above which a node/cell counts as changed."}));
    p.insert("view".into(), json!({"type": "string", "enum": ["iso", "top", "front", "right", "bottom", "back", "left"], "description": "Camera for the before/after images."}));
    p.insert(
        "width".into(),
        json!({"type": "integer", "default": 1600, "description": "Image width in pixels."}),
    );
    p.insert("sets".into(), json!({"type": "array", "items": {"type": "string"}, "description": "Draw only the faces of these sets (patches, side sets, boundary sections, BCs; name or type such as BCWallInviscid / wall) instead of the outer boundary."}));
    p.insert("images".into(), json!({"type": "boolean", "default": true, "description": "Write before/after PNGs on a shared colour scale and frame."}));
    json!({"type": "object", "properties": p})
}

pub fn diff(
    a: &Sim,
    b: &Sim,
    ctx: &Ctx,
    pa: &Path,
    pb: &Path,
    args: &Value,
) -> Result<OpResult, FmtError> {
    let (ma, mb) = (&a.mesh, &b.mesh);
    // Mesh.
    let mut mesh = json!({
        "nodes": {"a": ma.points.len(), "b": mb.points.len()},
        "cells": {"a": ma.ncells(), "b": mb.ncells()},
    });
    let names = |bl: &[crate::model::Block]| {
        bl.iter()
            .map(|x| (x.name.clone(), (x.end - x.start, x.etype.clone())))
            .collect::<BTreeMap<_, _>>()
    };
    let (ba, bb) = (names(&ma.blocks), names(&mb.blocks));
    mesh["blocks_added"] = json!(
        bb.keys()
            .filter(|k| !ba.contains_key(*k))
            .collect::<Vec<_>>()
    );
    mesh["blocks_removed"] = json!(
        ba.keys()
            .filter(|k| !bb.contains_key(*k))
            .collect::<Vec<_>>()
    );
    mesh["blocks_changed"] = Value::Array(
        ba.iter()
            .filter_map(|(k, va)| bb.get(k).filter(|vb| *vb != va).map(|vb| json!({"name": k, "a": {"cells": va.0, "type": va.1}, "b": {"cells": vb.0, "type": vb.1}})))
            .collect(),
    );
    let sets = |m: &crate::model::Mesh| {
        m.sets
            .iter()
            .map(|s| (s.name.clone(), (s.nodes.len(), s.faces, s.stype.clone())))
            .collect::<BTreeMap<_, _>>()
    };
    let (sa, sb) = (sets(ma), sets(mb));
    mesh["sets_added"] = json!(
        sb.keys()
            .filter(|k| !sa.contains_key(*k))
            .collect::<Vec<_>>()
    );
    mesh["sets_removed"] = json!(
        sa.keys()
            .filter(|k| !sb.contains_key(*k))
            .collect::<Vec<_>>()
    );
    mesh["sets_changed"] = Value::Array(
        sa.iter()
            .filter_map(|(k, va)| sb.get(k).filter(|vb| *vb != va).map(|vb| json!({"name": k, "a": {"nodes": va.0, "faces": va.1, "type": va.2}, "b": {"nodes": vb.0, "faces": vb.1, "type": vb.2}})))
            .collect(),
    );
    let same_topology =
        ma.points.len() == mb.points.len() && ma.conn == mb.conn && ma.offs == mb.offs;
    mesh["same_topology"] = json!(same_topology);
    if ma.points.len() == mb.points.len() {
        let mut maxd = 0.0f64;
        let mut moved = 0usize;
        let mut arg = 0;
        for (i, (p, q)) in ma.points.iter().zip(&mb.points).enumerate() {
            let d = ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt();
            if d > 0.0 {
                moved += 1;
            }
            if d > maxd {
                maxd = d;
                arg = i;
            }
        }
        mesh["nodes_moved"] = json!(moved);
        mesh["max_node_displacement"] = json!({"value": maxd, "node": arg});
    }
    let times = json!({
        "a": {"steps": a.times.len(), "first": a.times.first().map(|t| num(*t)), "last": a.times.last().map(|t| num(*t))},
        "b": {"steps": b.times.len(), "first": b.times.first().map(|t| num(*t)), "last": b.times.last().map(|t| num(*t))},
    });
    // Variables.
    let only: Option<Vec<String>> = args.get("vars").and_then(Value::as_array).map(|v| {
        v.iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect()
    });
    let an: Vec<&str> = a.vars.iter().map(|v| v.name.as_str()).collect();
    let bn: Vec<&str> = b.vars.iter().map(|v| v.name.as_str()).collect();
    let added: Vec<&str> = bn.iter().filter(|n| !an.contains(n)).copied().collect();
    let removed: Vec<&str> = an.iter().filter(|n| !bn.contains(n)).copied().collect();
    let max_steps = args
        .get("max_steps")
        .and_then(Value::as_u64)
        .unwrap_or(12)
        .max(1) as usize;
    let tol = args.get("tolerance").and_then(Value::as_f64).unwrap_or(0.0);
    let comp = args.get("component");
    let mut per_var = Vec::new();
    let mut truncated = false;
    for (ia, va) in a.vars.iter().enumerate() {
        let Some(ib) = b.vars.iter().position(|v| v.name == va.name) else {
            continue;
        };
        if only.as_ref().is_some_and(|o| !o.contains(&va.name)) {
            continue;
        }
        if std::time::Instant::now() >= ctx.deadline {
            truncated = true;
            break;
        }
        let vb = &b.vars[ib];
        // Common steps by index among steps where both exist.
        let common: Vec<usize> = va
            .steps
            .iter()
            .copied()
            .filter(|s| vb.steps.contains(s))
            .collect();
        let picked = pick_steps(&common, max_steps);
        let mut rows = Vec::new();
        for s in picked {
            let (fa, fb) = match (a.read(ia, s, ctx), b.read(ib, s, ctx)) {
                (Ok(x), Ok(y)) => (x, y),
                (Err(e), _) | (_, Err(e)) => {
                    rows.push(json!({"step": s, "error": e.to_string()}));
                    continue;
                }
            };
            let (xa, _) = scalarize(&fa, comp)?;
            let (xb, _) = scalarize(&fb, comp)?;
            let (sa, sb) = (
                Stats::of(xa.iter().enumerate()),
                Stats::of(xb.iter().enumerate()),
            );
            let mut r = json!({
                "step": s, "time_a": a.times.get(s).map(|t| num(*t)), "time_b": b.times.get(s).map(|t| num(*t)),
                "a": {"min": num(sa.min), "max": num(sa.max), "mean": num(sa.mean)},
                "b": {"min": num(sb.min), "max": num(sb.max), "mean": num(sb.mean)},
                "delta": {"min": num(sb.min - sa.min), "max": num(sb.max - sa.max), "mean": num(sb.mean - sa.mean)},
            });
            if xa.len() == xb.len() {
                let mut maxd = 0.0f64;
                let mut arg = 0usize;
                let mut sq = 0.0;
                let mut changed = 0usize;
                let mut cnt = 0usize;
                for (i, (p, q)) in xa.iter().zip(&xb).enumerate() {
                    if !(p.is_finite() && q.is_finite()) {
                        continue;
                    }
                    let d = (q - p).abs();
                    cnt += 1;
                    sq += d * d;
                    if d > tol {
                        changed += 1;
                    }
                    if d > maxd {
                        maxd = d;
                        arg = i;
                    }
                }
                r["max_abs_diff"] = json!({"value": maxd, "at": arg, "location": va.loc.as_str()});
                r["rms_diff"] = num(if cnt > 0 {
                    (sq / cnt as f64).sqrt()
                } else {
                    f64::NAN
                });
                r["changed"] = json!(changed);
            }
            rows.push(r);
        }
        per_var.push(json!({"var": va.name, "location": va.loc.as_str(), "common_steps": common.len(), "steps": rows}));
    }
    // Globals.
    let mut globals = Vec::new();
    for (n, sa) in &a.globals {
        if let Some((_, sb)) = b.globals.iter().find(|(m, _)| m == n) {
            let (la, lb) = (
                sa.last().copied().unwrap_or(f64::NAN),
                sb.last().copied().unwrap_or(f64::NAN),
            );
            globals.push(
                json!({"name": n, "last_a": num(la), "last_b": num(lb), "delta": num(lb - la)}),
            );
        }
    }
    let mut summary = json!({
        "mesh": mesh, "time": times,
        "variables_added": added, "variables_removed": removed,
        "variables": per_var,
    });
    if !globals.is_empty() {
        summary["global_variables"] = json!(globals);
    }
    let mut outputs = Vec::new();
    if args.get("images").and_then(Value::as_bool).unwrap_or(true) {
        let var = arg_str(args, "var").map(str::to_string).or_else(|| {
            a.vars
                .iter()
                .find(|v| bn.contains(&v.name.as_str()))
                .map(|v| v.name.clone())
        });
        let mut iargs = args.clone();
        if let Some(v) = &var {
            iargs["var"] = json!(v);
        }
        let ca = coloring_for(a, ctx, &iargs)?;
        let cb = coloring_for(b, ctx, &iargs)?;
        let keep_a = pick(a, args)?;
        let keep_b = pick(b, args)?;
        let range = match (&ca, &cb) {
            (Some((x, _)), Some((y, _))) => match range_arg(args) {
                Some(r) => r,
                None => {
                    let (r1, r2) = (
                        surface_range(a, ctx, x, &keep_a)?,
                        surface_range(b, ctx, y, &keep_b)?,
                    );
                    (r1.0.min(r2.0), r1.1.max(r2.1))
                }
            },
            _ => (0.0, 1.0),
        };
        let sa = build_scene(a, ctx, ca.as_ref().map(|c| &c.0), range, &keep_a)?;
        let sb = build_scene(b, ctx, cb.as_ref().map(|c| &c.0), range, &keep_b)?;
        let frame = (
            [
                sa.bounds.0[0].min(sb.bounds.0[0]),
                sa.bounds.0[1].min(sb.bounds.0[1]),
                sa.bounds.0[2].min(sb.bounds.0[2]),
            ],
            [
                sa.bounds.1[0].max(sb.bounds.1[0]),
                sa.bounds.1[1].max(sb.bounds.1[1]),
                sa.bounds.1[2].max(sb.bounds.1[2]),
            ],
        );
        let view = arg_str(args, "view")
            .unwrap_or_else(|| default_view(frame))
            .to_string();
        let width = args.get("width").and_then(Value::as_u64).unwrap_or(1600) as u32;
        for (role, sim, scene, col, p) in [("before", a, &sa, &ca, pa), ("after", b, &sb, &cb, pb)]
        {
            let (title, sub, _) = describe(sim, p, col.as_ref());
            let legend = Legend {
                title: &format!("{role}: {title}"),
                subtitle: &format!("{sub} · shared scale and frame"),
                range: col.as_ref().map(|_| range),
                blocks: sim
                    .mesh
                    .blocks
                    .iter()
                    .enumerate()
                    .map(|(i, b)| (b.name.clone(), PALETTE[i % PALETTE.len()]))
                    .collect(),
            };
            let out = ctx.out_path(&format!("diff-{role}"), "png");
            render_png(scene, ctx, &out, &view, width, Some(frame), &legend)?;
            outputs.push(Output::file(out).with_role(role));
        }
        summary["images"] =
            json!({"var": var, "color_range": [num(range.0), num(range.1)], "view": view});
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

fn pick_steps(common: &[usize], max: usize) -> Vec<usize> {
    if common.len() <= max {
        return common.to_vec();
    }
    let mut v: Vec<usize> = (0..max)
        .map(|k| common[k * (common.len() - 1) / (max - 1).max(1)])
        .collect();
    v.dedup();
    v
}
