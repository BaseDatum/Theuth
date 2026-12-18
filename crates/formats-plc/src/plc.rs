//! The two IEC 61131-3 formats (PLCopen TC6 XML and Structured Text) and the ops they share over `model::Project`.

use crate::graph::{GNode, Mark, layered_svg};
use crate::model::{Access, Pou, Project, Var, is_std};
use crate::{arg_str, rows_result, write_svg_png};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

const MAX_BYTES: u64 = 256 * 1024 * 1024;

fn read_src(path: &Path) -> Result<String, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_BYTES {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; PLC sources above 256 MiB are not loaded"
        )));
    }
    let bytes = std::fs::read(path)?;
    let s = String::from_utf8_lossy(&bytes).into_owned();
    Ok(s.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(s))
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("plc")
        .to_string()
}

/// Which of the two text forms a format reads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    PlcOpen,
    St,
}

fn load(kind: Kind, path: &Path) -> Result<(String, Project), FmtError> {
    let src = read_src(path)?;
    let p = match kind {
        Kind::PlcOpen => crate::plcopen::parse_project(&src, &stem(path))?,
        Kind::St => crate::stparse::parse_file(&src, &stem(path)),
    };
    Ok((src, p))
}

// ---------------- inspect ----------------

fn pou_brief(p: &Pou) -> Value {
    let mut callees: Vec<&str> = p.calls.iter().map(|c| c.callee.as_str()).collect();
    callees.sort_unstable();
    callees.dedup();
    let sec = |s: &str| {
        p.vars
            .iter()
            .filter(|v| v.section == s)
            .map(|v| v.name.as_str())
            .collect::<Vec<_>>()
    };
    let mut o = json!({
        "name": p.name, "kind": p.kind, "lang": p.lang,
        "inputs": sec("input"), "outputs": sec("output"),
        "variables": p.vars.len(), "calls": callees,
    });
    if let Some(r) = &p.return_type {
        o["return_type"] = json!(r);
    }
    if !sec("in_out").is_empty() {
        o["in_outs"] = json!(sec("in_out"));
    }
    if !p.actions.is_empty() {
        o["actions"] = json!(
            p.actions
                .iter()
                .map(|a| format!("{} ({})", a.name, a.lang))
                .collect::<Vec<_>>()
        );
    }
    if !p.transitions.is_empty() {
        o["transitions"] = json!(
            p.transitions
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
        );
    }
    if let Some(l) = p.line {
        o["line"] = json!(l);
    }
    if let Some(n) = &p.network {
        o["elements"] = json!(n.nodes.len());
    }
    o
}

fn tasks_json(proj: &Project) -> Vec<Value> {
    let mut out = Vec::new();
    for c in &proj.configurations {
        for r in &c.resources {
            for t in &r.tasks {
                let inst: Vec<String> = r
                    .instances
                    .iter()
                    .filter(|i| {
                        i.task
                            .as_deref()
                            .is_some_and(|x| x.eq_ignore_ascii_case(&t.name))
                    })
                    .map(|i| format!("{} : {}", i.name, i.type_name))
                    .collect();
                out.push(json!({"configuration": c.name, "resource": r.name, "task": t.name, "interval": t.interval, "interval_ms": t.interval_ms, "priority": t.priority, "single": t.single, "instances": inst}));
            }
            for i in r.instances.iter().filter(|i| i.task.is_none()) {
                out.push(json!({"configuration": c.name, "resource": r.name, "task": null, "instances": [format!("{} : {}", i.name, i.type_name)], "note": "unscheduled (free-running / default task)"}));
            }
        }
    }
    out
}

fn inspect(ctx: &Ctx, proj: &Project, args: &Value) -> Result<OpResult, FmtError> {
    if let Some(name) = arg_str(args, "pou") {
        let p = proj.pou(name).ok_or_else(|| {
            FmtError::Args(format!(
                "no POU named `{name}`; POUs: {}",
                proj.pous
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
        let mut body = p.body.clone().unwrap_or_default();
        let cut = ctx.cap_text(&mut body);
        let mut reads: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for r in &p.refs {
            let e = reads.entry(r.var.clone()).or_default();
            match r.access {
                Access::Write => e.1 += 1,
                _ => e.0 += 1,
            }
        }
        let usage: Vec<Value> = reads
            .iter()
            .map(|(k, (r, w))| json!({"var": k, "reads": r, "writes": w}))
            .collect();
        let net = p.network.as_ref().map(|n| {
            let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
            for e in &n.nodes {
                *kinds.entry(e.kind.as_str()).or_default() += 1;
            }
            json!({"lang": n.lang, "elements": kinds, "has_coordinates": n.has_coordinates()})
        });
        let mut s = json!({
            "pou": pou_brief(p), "vars": p.vars, "body": if body.is_empty() { Value::Null } else { json!(body) },
            "network": net, "variable_usage": usage,
            "actions": p.actions, "transitions": p.transitions,
        });
        if let Some(e) = &p.extends {
            s["extends"] = json!(e);
        }
        return Ok(OpResult {
            summary: s,
            outputs: vec![],
            truncated: cut,
        });
    }
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    let mut langs: BTreeMap<&str, usize> = BTreeMap::new();
    for p in &proj.pous {
        *kinds.entry(p.kind.as_str()).or_default() += 1;
        *langs.entry(p.lang.as_str()).or_default() += 1;
    }
    let n_vars = proj.all_vars().len();
    let tasks = tasks_json(proj);
    let pous: Vec<Value> = proj.pous.iter().take(ctx.max_rows).map(pou_brief).collect();
    let (edges, lib) = proj.call_edges();
    let types: Vec<Value> = proj
        .data_types
        .iter()
        .map(|t| {
            let mut o = json!({"name": t.name, "kind": t.kind});
            if !t.base.is_empty() {
                o["base"] = json!(t.base);
            }
            if !t.members.is_empty() {
                o["members"] = json!(
                    t.members
                        .iter()
                        .map(|m| format!("{} : {}", m.name, m.type_name))
                        .collect::<Vec<_>>()
                );
            }
            if !t.values.is_empty() {
                o["values"] = json!(t.values);
            }
            o
        })
        .collect();
    let globals: Vec<Value> = proj
        .all_vars()
        .into_iter()
        .filter(|(_, v)| v.section == "global")
        .map(|(scope, v)| json!({"scope": scope, "name": v.name, "type": v.type_name, "init": v.init, "constant": v.constant}))
        .collect();
    let s = json!({
        "format": proj.format, "name": proj.name, "header": proj.header,
        "counts": {
            "pous": proj.pous.len(), "pou_kinds": kinds, "body_languages": langs,
            "data_types": proj.data_types.len(), "variables": n_vars,
            "configurations": proj.configurations.len(),
            "resources": proj.configurations.iter().map(|c| c.resources.len()).sum::<usize>(),
            "tasks": proj.tasks().len(), "call_edges": edges.len(), "library_calls": lib.len(),
        },
        "pous": pous, "data_types": types, "tasks": tasks, "globals": globals,
        "library_callees": lib,
        "diagnostics": proj.diagnostics.iter().take(30).collect::<Vec<_>>(),
        "diagnostic_count": proj.diagnostics.len(),
    });
    Ok(OpResult {
        summary: s,
        outputs: vec![],
        truncated: proj.pous.len() > ctx.max_rows,
    })
}

// ---------------- query ----------------

/// Case-insensitive glob (`*`, `?`) or plain substring when there is no wildcard.
pub fn matches(pat: Option<&str>, s: &str) -> bool {
    let Some(p) = pat else { return true };
    let (p, s) = (p.to_ascii_lowercase(), s.to_ascii_lowercase());
    if !p.contains('*') && !p.contains('?') {
        return s == p || s.contains(&p);
    }
    fn g(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => g(&p[1..], s) || (!s.is_empty() && g(p, &s[1..])),
            (Some(b'?'), Some(_)) => g(&p[1..], &s[1..]),
            (Some(a), Some(b)) if a == b => g(&p[1..], &s[1..]),
            _ => false,
        }
    }
    g(p.as_bytes(), s.as_bytes())
}

fn exact(pat: Option<&str>, s: &str) -> bool {
    pat.is_none_or(|p| p.eq_ignore_ascii_case(s) || (p.contains('*') && matches(Some(p), s)))
}

fn query(ctx: &Ctx, proj: &Project, args: &Value) -> Result<OpResult, FmtError> {
    let what = arg_str(args, "what").unwrap_or("variables");
    let name = arg_str(args, "name");
    let pou = arg_str(args, "pou");
    let (headers, rows): (Vec<&str>, Vec<Vec<String>>) = match what {
        "variables" => {
            let ty = arg_str(args, "type");
            let section = arg_str(args, "section");
            let scope = arg_str(args, "scope").or(pou);
            let rows = proj
                .all_vars()
                .into_iter()
                .filter(|(sc, v)| {
                    matches(name, &v.name)
                        && matches(ty, &v.type_name)
                        && exact(section, &v.section)
                        && scope.is_none_or(|s| matches(Some(s), sc))
                })
                .map(|(sc, v)| {
                    vec![
                        sc,
                        v.name.clone(),
                        v.section.clone(),
                        v.type_name.clone(),
                        v.init.clone().unwrap_or_default(),
                        v.address.clone().unwrap_or_default(),
                        v.constant.to_string(),
                        v.retain.to_string(),
                        v.doc.clone().unwrap_or_default(),
                        v.line.map(|l| l.to_string()).unwrap_or_default(),
                    ]
                })
                .collect();
            (
                vec![
                    "scope", "name", "section", "type", "init", "address", "constant", "retain",
                    "doc", "line",
                ],
                rows,
            )
        }
        "xrefs" => {
            let access = arg_str(args, "access");
            let mut rows = Vec::new();
            for p in proj.pous.iter().filter(|p| exact(pou, &p.name)) {
                for r in &p.refs {
                    if exact(name, &r.var)
                        && access.is_none_or(|a| a.eq_ignore_ascii_case(r.access.as_str()))
                    {
                        let decl = p
                            .vars
                            .iter()
                            .find(|v| v.name.eq_ignore_ascii_case(&r.var))
                            .map(|v| v.section.clone())
                            .unwrap_or_else(|| "global/undeclared".into());
                        rows.push(vec![
                            p.name.clone(),
                            r.context.clone(),
                            r.var.clone(),
                            r.path.clone(),
                            r.access.as_str().into(),
                            decl,
                            r.line.map(|l| l.to_string()).unwrap_or_default(),
                        ]);
                    }
                }
            }
            (
                vec![
                    "pou",
                    "context",
                    "var",
                    "path",
                    "access",
                    "declared_as",
                    "line",
                ],
                rows,
            )
        }
        "calls" => {
            let callee = arg_str(args, "callee");
            let mut rows = Vec::new();
            for p in proj.pous.iter().filter(|p| exact(pou, &p.name)) {
                for c in &p.calls {
                    if exact(callee.or(name), &c.callee) {
                        let lib = proj.pou(&c.callee).is_none();
                        rows.push(vec![
                            p.name.clone(),
                            c.callee.clone(),
                            c.instance.clone().unwrap_or_default(),
                            c.context.clone(),
                            c.line.map(|l| l.to_string()).unwrap_or_default(),
                            if lib {
                                if is_std(&c.callee) {
                                    "standard"
                                } else {
                                    "external"
                                }
                            } else {
                                "project"
                            }
                            .into(),
                        ]);
                    }
                }
            }
            (
                vec![
                    "caller",
                    "callee",
                    "instance",
                    "context",
                    "line",
                    "callee_origin",
                ],
                rows,
            )
        }
        "pous" => {
            let kind = arg_str(args, "kind");
            let rows = proj
                .pous
                .iter()
                .filter(|p| matches(name, &p.name) && exact(kind, &p.kind))
                .map(|p| {
                    let callers: BTreeSet<&str> = proj
                        .pous
                        .iter()
                        .filter(|q| {
                            q.calls
                                .iter()
                                .any(|c| c.callee.eq_ignore_ascii_case(&p.name))
                        })
                        .map(|q| q.name.as_str())
                        .collect();
                    vec![
                        p.name.clone(),
                        p.kind.clone(),
                        p.lang.clone(),
                        p.return_type.clone().unwrap_or_default(),
                        p.vars.len().to_string(),
                        p.calls.len().to_string(),
                        callers.into_iter().collect::<Vec<_>>().join(" "),
                        p.line.map(|l| l.to_string()).unwrap_or_default(),
                    ]
                })
                .collect();
            (
                vec![
                    "name",
                    "kind",
                    "lang",
                    "return_type",
                    "variables",
                    "call_sites",
                    "called_by",
                    "line",
                ],
                rows,
            )
        }
        "tasks" => {
            let mut rows = Vec::new();
            for c in &proj.configurations {
                for r in &c.resources {
                    for t in r.tasks.iter().filter(|t| matches(name, &t.name)) {
                        let inst: Vec<String> = r
                            .instances
                            .iter()
                            .filter(|i| {
                                i.task
                                    .as_deref()
                                    .is_some_and(|x| x.eq_ignore_ascii_case(&t.name))
                            })
                            .map(|i| format!("{}:{}", i.name, i.type_name))
                            .collect();
                        rows.push(vec![
                            c.name.clone(),
                            r.name.clone(),
                            t.name.clone(),
                            t.interval.clone().unwrap_or_default(),
                            t.interval_ms.map(|v| v.to_string()).unwrap_or_default(),
                            t.priority.clone().unwrap_or_default(),
                            inst.join(" "),
                        ]);
                    }
                }
            }
            (
                vec![
                    "configuration",
                    "resource",
                    "task",
                    "interval",
                    "interval_ms",
                    "priority",
                    "instances",
                ],
                rows,
            )
        }
        "types" => {
            let rows = proj
                .data_types
                .iter()
                .filter(|t| matches(name, &t.name))
                .map(|t| {
                    vec![
                        t.name.clone(),
                        t.kind.clone(),
                        t.base.clone(),
                        t.members
                            .iter()
                            .map(|m| format!("{}:{}", m.name, m.type_name))
                            .collect::<Vec<_>>()
                            .join(" "),
                        t.values.join(" "),
                        t.init.clone().unwrap_or_default(),
                    ]
                })
                .collect();
            (
                vec!["name", "kind", "base", "members", "values", "init"],
                rows,
            )
        }
        "unused" => {
            // Declared but never referenced in their POU (inputs/outputs excluded: the interface uses them).
            let mut rows = Vec::new();
            for p in proj.pous.iter().filter(|p| exact(pou, &p.name)) {
                for v in p
                    .vars
                    .iter()
                    .filter(|v| matches!(v.section.as_str(), "local" | "temp" | "external"))
                {
                    let used = p.refs.iter().any(|r| r.var.eq_ignore_ascii_case(&v.name));
                    if !used {
                        rows.push(vec![
                            p.name.clone(),
                            v.name.clone(),
                            v.section.clone(),
                            v.type_name.clone(),
                        ]);
                    }
                }
            }
            (vec!["pou", "name", "section", "type"], rows)
        }
        other => {
            return Err(FmtError::Args(format!(
                "unknown `what` = {other:?}; use variables | xrefs | calls | pous | tasks | types | unused"
            )));
        }
    };
    let total = rows.len();
    let (rows_json, outputs, truncated) =
        rows_result(ctx, &format!("plc-{what}"), &headers, rows, false)?;
    Ok(OpResult {
        summary: json!({"what": what, "count": total, "rows": rows_json}),
        outputs,
        truncated,
    })
}

// ---------------- render ----------------

fn call_graph(proj: &Project, include_lib: bool) -> (Vec<GNode>, Vec<(String, String, String)>) {
    let mut nodes: Vec<GNode> = proj
        .pous
        .iter()
        .map(|p| GNode {
            id: p.name.clone(),
            title: p.name.clone(),
            subtitle: format!(
                "{} · {}{}",
                p.kind.replace('_', " "),
                p.lang,
                p.return_type
                    .as_ref()
                    .map(|r| format!(" : {r}"))
                    .unwrap_or_default()
            ),
            kind: p.kind.clone(),
        })
        .collect();
    let (edges, lib) = proj.call_edges();
    let mut es: Vec<(String, String, String)> = Vec::new();
    for (a, b, n) in edges {
        if lib.contains(&b) && !include_lib {
            continue;
        }
        es.push((
            a,
            b,
            if n > 1 {
                format!("×{n}")
            } else {
                String::new()
            },
        ));
    }
    if include_lib {
        for l in &lib {
            nodes.push(GNode {
                id: l.clone(),
                title: l.clone(),
                subtitle: if is_std(l) {
                    "IEC standard".into()
                } else {
                    "external".into()
                },
                kind: "library".into(),
            });
        }
    }
    for c in &proj.configurations {
        for r in &c.resources {
            for t in &r.tasks {
                let id = format!("task:{}.{}", r.name, t.name);
                nodes.push(GNode {
                    id: id.clone(),
                    title: format!("task {}", t.name),
                    subtitle: format!(
                        "{} · {}",
                        r.name,
                        t.interval.clone().unwrap_or_else(|| "event".into())
                    ),
                    kind: "task".into(),
                });
                for i in r.instances.iter().filter(|i| {
                    i.task
                        .as_deref()
                        .is_some_and(|x| x.eq_ignore_ascii_case(&t.name))
                }) {
                    if let Some(p) = proj.pou(&i.type_name) {
                        es.push((id.clone(), p.name.clone(), i.name.clone()));
                    }
                }
            }
        }
    }
    (nodes, es)
}

fn render(ctx: &Ctx, proj: &Project, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let width = args
        .get("width")
        .and_then(Value::as_u64)
        .unwrap_or(1600)
        .clamp(200, 8000) as u32;
    let what = arg_str(args, "what").unwrap_or("all");
    let include_lib = args
        .get("include_library")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut outputs = Vec::new();
    let mut rendered = Vec::new();
    let st = stem(path);
    if matches!(what, "all" | "callgraph") {
        let (nodes, edges) = call_graph(proj, include_lib);
        if nodes.is_empty() {
            if what == "callgraph" {
                return Err(FmtError::Unsupported("the file has no POUs to draw".into()));
            }
        } else {
            let svg = layered_svg(
                &format!("{} — POU call graph", proj.name),
                &nodes,
                &edges,
                &HashMap::new(),
            );
            let mut o = write_svg_png(
                ctx,
                &format!("{st}-callgraph"),
                &svg,
                width,
                Some("callgraph"),
            )?;
            outputs.append(&mut o);
            rendered
                .push(json!({"image": "callgraph", "nodes": nodes.len(), "edges": edges.len()}));
        }
    }
    if matches!(what, "all" | "body") {
        let pou_filter = arg_str(args, "pou");
        let limit = args.get("max_bodies").and_then(Value::as_u64).unwrap_or(12) as usize;
        let mut count = 0;
        for p in proj.pous.iter().filter(|p| exact(pou_filter, &p.name)) {
            ctx.check_deadline()?;
            let mut bodies: Vec<(String, &crate::net::Network)> = Vec::new();
            if let Some(n) = &p.network {
                bodies.push((p.name.clone(), n));
            }
            for a in p.actions.iter().chain(p.transitions.iter()) {
                if let Some(n) = &a.network {
                    bodies.push((format!("{}.{}", p.name, a.name), n));
                }
            }
            for (title, n) in bodies {
                if !n.has_coordinates() || count >= limit {
                    continue;
                }
                let svg = crate::net::svg(n, &format!("{title} · {}", p.kind.replace('_', " ")));
                let mut o = write_svg_png(
                    ctx,
                    &format!("{st}-{title}"),
                    &svg,
                    width,
                    Some(&format!("body-{title}")),
                )?;
                outputs.append(&mut o);
                rendered.push(json!({"image": format!("body-{title}"), "lang": n.lang, "elements": n.nodes.len()}));
                count += 1;
            }
        }
        if what == "body" && count == 0 {
            return Err(FmtError::Unsupported(format!(
                "no graphical (FBD/LD/SFC) body with coordinates{}; textual bodies are exported with convert to `st`",
                pou_filter
                    .map(|p| format!(" in POU `{p}`"))
                    .unwrap_or_default()
            )));
        }
    }
    if outputs.is_empty() {
        return Err(FmtError::Args(format!(
            "`what` = {what:?} rendered nothing; use all | callgraph | body"
        )));
    }
    Ok(OpResult {
        summary: json!({"rendered": rendered}),
        outputs,
        truncated: false,
    })
}

// ---------------- convert ----------------

fn var_rows(proj: &Project) -> Vec<Vec<String>> {
    proj.all_vars()
        .into_iter()
        .map(|(sc, v)| {
            vec![
                sc,
                v.name.clone(),
                v.section.clone(),
                v.type_name.clone(),
                v.init.clone().unwrap_or_default(),
                v.address.clone().unwrap_or_default(),
                v.constant.to_string(),
                v.retain.to_string(),
                v.doc.clone().unwrap_or_default(),
            ]
        })
        .collect()
}

fn section_kw(s: &str) -> &'static str {
    match s {
        "input" => "VAR_INPUT",
        "output" => "VAR_OUTPUT",
        "in_out" => "VAR_IN_OUT",
        "temp" => "VAR_TEMP",
        "external" => "VAR_EXTERNAL",
        "global" => "VAR_GLOBAL",
        "stat" => "VAR_STAT",
        _ => "VAR",
    }
}

fn write_vars(out: &mut String, vars: &[Var], indent: &str) {
    let mut i = 0;
    while i < vars.len() {
        let v = &vars[i];
        let group: Vec<&Var> = vars[i..]
            .iter()
            .take_while(|w| {
                w.section == v.section && w.constant == v.constant && w.retain == v.retain
            })
            .collect();
        let mut q = String::new();
        if v.constant {
            q.push_str(" CONSTANT");
        }
        if v.retain {
            q.push_str(" RETAIN");
        }
        out.push_str(&format!("{indent}{}{q}\n", section_kw(&v.section)));
        for w in &group {
            let at = w
                .address
                .as_ref()
                .map(|a| format!(" AT {a}"))
                .unwrap_or_default();
            let init = w
                .init
                .as_ref()
                .map(|x| format!(" := {x}"))
                .unwrap_or_default();
            let doc = w
                .doc
                .as_ref()
                .map(|d| format!(" (* {} *)", d.replace("*)", "* )").replace('\n', " ")))
                .unwrap_or_default();
            out.push_str(&format!(
                "{indent}    {}{at} : {}{init};{doc}\n",
                w.name,
                type_decl(&w.type_name)
            ));
        }
        out.push_str(&format!("{indent}END_VAR\n"));
        i += group.len();
    }
}

fn type_decl(t: &str) -> String {
    if t.is_empty() {
        "BOOL (* type missing *)".into()
    } else {
        t.to_string()
    }
}

fn indent_body(text: &str) -> String {
    text.lines()
        .map(|l| {
            if l.trim().is_empty() {
                String::new()
            } else {
                format!("    {l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// IEC 61131-3 ST text of a project: TYPEs, POUs (ST bodies verbatim; IL and graphical bodies as comments),
/// actions, global variables and configurations.
pub fn to_st(proj: &Project) -> (String, Vec<String>) {
    let mut s = format!(
        "(* Exported from PLCopen XML project '{}' *)\n\n",
        proj.name.replace("*)", "")
    );
    let mut skipped = Vec::new();
    if !proj.data_types.is_empty() {
        s.push_str("TYPE\n");
        for t in &proj.data_types {
            let init = t
                .init
                .as_ref()
                .map(|i| format!(" := {i}"))
                .unwrap_or_default();
            match t.kind.as_str() {
                "struct" => {
                    s.push_str(&format!("    {} : STRUCT\n", t.name));
                    for m in &t.members {
                        let mi = m
                            .init
                            .as_ref()
                            .map(|i| format!(" := {i}"))
                            .unwrap_or_default();
                        s.push_str(&format!("        {} : {}{mi};\n", m.name, m.type_name));
                    }
                    s.push_str("    END_STRUCT;\n");
                }
                "enum" => s.push_str(&format!(
                    "    {} : ({}){}{init};\n",
                    t.name,
                    t.values.join(", "),
                    if t.base.is_empty() {
                        String::new()
                    } else {
                        format!(" {}", t.base)
                    }
                )),
                _ => s.push_str(&format!("    {} : {}{init};\n", t.name, t.base)),
            }
        }
        s.push_str("END_TYPE\n\n");
    }
    for p in &proj.pous {
        let (kw, end) = match p.kind.as_str() {
            "program" => ("PROGRAM", "END_PROGRAM"),
            "function" => ("FUNCTION", "END_FUNCTION"),
            _ => ("FUNCTION_BLOCK", "END_FUNCTION_BLOCK"),
        };
        let ret = p
            .return_type
            .as_ref()
            .map(|r| format!(" : {r}"))
            .unwrap_or_default();
        s.push_str(&format!("{kw} {}{ret}\n", p.name));
        write_vars(&mut s, &p.vars, "");
        match (p.lang.as_str(), &p.body) {
            ("ST", Some(b)) => {
                s.push_str(&indent_body(b));
                s.push('\n');
            }
            (lang, Some(b)) => {
                s.push_str(&format!(
                    "    (* {lang} body, not translated:\n{}\n    *)\n",
                    indent_body(&b.replace("(*", "( *").replace("*)", "* )"))
                ));
                skipped.push(format!("{}: {lang} body kept as a comment", p.name));
            }
            (lang, None) => {
                if let Some(n) = &p.network {
                    let blocks: Vec<String> = n
                        .nodes
                        .iter()
                        .filter(|e| e.kind == "block")
                        .map(|e| {
                            format!(
                                "{}{}",
                                e.sub.as_ref().map(|i| format!("{i}: ")).unwrap_or_default(),
                                e.label
                            )
                        })
                        .collect();
                    s.push_str(&format!(
                        "    (* {lang} body with {} elements, not translated; blocks: {} *)\n",
                        n.nodes.len(),
                        blocks.join(", ")
                    ));
                    skipped.push(format!("{}: graphical {lang} body", p.name));
                }
            }
        }
        s.push_str(&format!("{end}\n\n"));
        let st_actions: Vec<_> = p
            .actions
            .iter()
            .filter(|a| a.lang == "ST" && a.body.is_some())
            .collect();
        if !st_actions.is_empty() {
            s.push_str(&format!("ACTIONS {}\n", p.name));
            for a in st_actions {
                s.push_str(&format!(
                    "    ACTION {}\n{}\n    END_ACTION\n",
                    a.name,
                    indent_body(&indent_body(a.body.as_deref().unwrap_or("")))
                ));
            }
            s.push_str("END_ACTIONS\n\n");
        }
        for a in p.actions.iter().filter(|a| a.lang != "ST") {
            skipped.push(format!("{}.{}: {} action", p.name, a.name, a.lang));
        }
    }
    if !proj.globals.is_empty() {
        write_vars(&mut s, &proj.globals, "");
        s.push('\n');
    }
    for c in &proj.configurations {
        s.push_str(&format!("CONFIGURATION {}\n", c.name));
        write_vars(&mut s, &c.globals, "    ");
        for r in &c.resources {
            let on = r.on.clone().unwrap_or_else(|| "PLC".into());
            s.push_str(&format!(
                "    RESOURCE {} ON {on}\n",
                if r.name.is_empty() {
                    "Resource"
                } else {
                    &r.name
                }
            ));
            write_vars(&mut s, &r.globals, "        ");
            for t in &r.tasks {
                let mut params = Vec::new();
                if let Some(i) = &t.interval {
                    params.push(format!("INTERVAL := {i}"));
                }
                if let Some(sg) = &t.single {
                    params.push(format!("SINGLE := {sg}"));
                }
                params.push(format!(
                    "PRIORITY := {}",
                    t.priority.clone().unwrap_or_else(|| "0".into())
                ));
                s.push_str(&format!(
                    "        TASK {}({});\n",
                    t.name,
                    params.join(", ")
                ));
            }
            for i in &r.instances {
                let with = i
                    .task
                    .as_ref()
                    .map(|t| format!(" WITH {t}"))
                    .unwrap_or_default();
                s.push_str(&format!(
                    "        PROGRAM {}{with} : {};\n",
                    i.name, i.type_name
                ));
            }
            s.push_str("    END_RESOURCE\n");
        }
        s.push_str("END_CONFIGURATION\n");
    }
    (s, skipped)
}

fn project_json(proj: &Project) -> Value {
    let mut v = serde_json::to_value(proj).unwrap_or(Value::Null);
    let (edges, lib) = proj.call_edges();
    v["call_graph"] = json!({"edges": edges.iter().map(|(a, b, n)| json!({"caller": a, "callee": b, "count": n})).collect::<Vec<_>>(), "library": lib});
    if let Some(pous) = v.get_mut("pous").and_then(Value::as_array_mut) {
        for (pj, p) in pous.iter_mut().zip(&proj.pous) {
            pj["xrefs"] = serde_json::to_value(&p.refs).unwrap_or(Value::Null);
            pj["calls"] = serde_json::to_value(&p.calls).unwrap_or(Value::Null);
            if let Some(n) = &p.network {
                pj["network"] = json!(n.nodes.iter().map(|e| json!({"id": e.id, "kind": e.kind, "label": e.label, "sub": e.sub, "x": e.x, "y": e.y, "w": e.w, "h": e.h, "from": e.wires.iter().map(|w| &w.from).collect::<Vec<_>>()})).collect::<Vec<_>>());
            }
        }
    }
    v
}

fn convert(
    ctx: &Ctx,
    kind: Kind,
    proj: &Project,
    path: &Path,
    to: &str,
) -> Result<OpResult, FmtError> {
    let st = stem(path);
    match to {
        "json" => {
            let p = ctx.out_path(&st, "json");
            std::fs::write(
                &p,
                serde_json::to_string_pretty(&project_json(proj))
                    .map_err(|e| FmtError::Other(e.to_string()))?,
            )?;
            Ok(OpResult {
                summary: json!({"to": "json", "pous": proj.pous.len()}),
                outputs: vec![Output::file(p)],
                truncated: false,
            })
        }
        "csv" => {
            let p = ctx.out_path(&format!("{st}-variables"), "csv");
            let rows = var_rows(proj);
            let h: Vec<String> = [
                "scope", "name", "section", "type", "init", "address", "constant", "retain", "doc",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect();
            formats::table::write_csv(&h, &rows, &p)?;
            Ok(OpResult {
                summary: json!({"to": "csv", "variables": rows.len()}),
                outputs: vec![Output::file(p)],
                truncated: false,
            })
        }
        "st" if kind == Kind::PlcOpen => {
            let (text, skipped) = to_st(proj);
            let p = ctx.out_path(&st, "st");
            std::fs::write(&p, &text)?;
            let reparsed = crate::stparse::parse_file(&text, &st);
            Ok(OpResult {
                summary: json!({"to": "st", "pous": proj.pous.len(), "not_translated": skipped, "reparse_diagnostics": reparsed.diagnostics.iter().take(20).collect::<Vec<_>>()}),
                outputs: vec![Output {
                    path: p,
                    kind: formats::OutputKind::Text,
                    mime: "text/plain".into(),
                    role: None,
                }],
                truncated: false,
            })
        }
        other => Err(FmtError::Unsupported(format!("convert to {other:?}"))),
    }
}

// ---------------- diff ----------------

fn line_diff(a: &str, b: &str, max_lines: usize) -> (Vec<String>, usize, usize) {
    let d = similar::TextDiff::from_lines(a, b);
    let mut out = Vec::new();
    let (mut add, mut del) = (0, 0);
    for group in d.grouped_ops(1) {
        for op in group {
            for ch in d.iter_changes(&op) {
                let tag = match ch.tag() {
                    similar::ChangeTag::Delete => {
                        del += 1;
                        "-"
                    }
                    similar::ChangeTag::Insert => {
                        add += 1;
                        "+"
                    }
                    similar::ChangeTag::Equal => " ",
                };
                if out.len() < max_lines {
                    out.push(format!("{tag}{}", ch.value().trim_end_matches('\n')));
                }
            }
        }
    }
    (out, add, del)
}

fn var_key(v: &Var) -> String {
    v.name.to_ascii_lowercase()
}

fn diff_vars(a: &[Var], b: &[Var]) -> Value {
    let am: BTreeMap<String, &Var> = a.iter().map(|v| (var_key(v), v)).collect();
    let bm: BTreeMap<String, &Var> = b.iter().map(|v| (var_key(v), v)).collect();
    let added: Vec<String> = bm
        .iter()
        .filter(|(k, _)| !am.contains_key(*k))
        .map(|(_, v)| format!("{} : {} ({})", v.name, v.type_name, v.section))
        .collect();
    let removed: Vec<String> = am
        .iter()
        .filter(|(k, _)| !bm.contains_key(*k))
        .map(|(_, v)| format!("{} : {} ({})", v.name, v.type_name, v.section))
        .collect();
    let mut changed = Vec::new();
    for (k, va) in &am {
        if let Some(vb) = bm.get(k) {
            let mut c = serde_json::Map::new();
            for (f, x, y) in [
                ("type", va.type_name.clone(), vb.type_name.clone()),
                ("section", va.section.clone(), vb.section.clone()),
                (
                    "init",
                    va.init.clone().unwrap_or_default(),
                    vb.init.clone().unwrap_or_default(),
                ),
                (
                    "address",
                    va.address.clone().unwrap_or_default(),
                    vb.address.clone().unwrap_or_default(),
                ),
                ("constant", va.constant.to_string(), vb.constant.to_string()),
                ("retain", va.retain.to_string(), vb.retain.to_string()),
            ] {
                if x != y {
                    c.insert(f.into(), json!({"before": x, "after": y}));
                }
            }
            if !c.is_empty() {
                changed.push(json!({"name": va.name, "changes": c}));
            }
        }
    }
    json!({"added": added, "removed": removed, "changed": changed})
}

fn empty_diff(v: &Value) -> bool {
    ["added", "removed", "changed"]
        .iter()
        .all(|k| v[k].as_array().is_none_or(Vec::is_empty))
}

fn diff(ctx: &Ctx, a: &Project, b: &Project, args: &Value) -> Result<OpResult, FmtError> {
    let max_lines = args
        .get("max_body_lines")
        .and_then(Value::as_u64)
        .unwrap_or(80) as usize;
    let key = |p: &Pou| p.name.to_ascii_lowercase();
    let am: BTreeMap<String, &Pou> = a.pous.iter().map(|p| (key(p), p)).collect();
    let bm: BTreeMap<String, &Pou> = b.pous.iter().map(|p| (key(p), p)).collect();
    let added: Vec<&Pou> = b
        .pous
        .iter()
        .filter(|p| !am.contains_key(&key(p)))
        .collect();
    let removed: Vec<&Pou> = a
        .pous
        .iter()
        .filter(|p| !bm.contains_key(&key(p)))
        .collect();
    let mut changed = Vec::new();
    let mut marks_b: HashMap<String, Mark> = HashMap::new();
    let mut marks_a: HashMap<String, Mark> = HashMap::new();
    for p in &added {
        marks_b.insert(p.name.clone(), Mark::Added);
    }
    for p in &removed {
        marks_a.insert(p.name.clone(), Mark::Removed);
    }
    for (k, pa) in &am {
        let Some(pb) = bm.get(k) else { continue };
        let mut c = serde_json::Map::new();
        for (f, x, y) in [
            ("kind", pa.kind.clone(), pb.kind.clone()),
            ("lang", pa.lang.clone(), pb.lang.clone()),
            (
                "return_type",
                pa.return_type.clone().unwrap_or_default(),
                pb.return_type.clone().unwrap_or_default(),
            ),
        ] {
            if x != y {
                c.insert(f.into(), json!({"before": x, "after": y}));
            }
        }
        let vd = diff_vars(&pa.vars, &pb.vars);
        if !empty_diff(&vd) {
            c.insert("variables".into(), vd);
        }
        let (ba, bb) = (
            pa.body.clone().unwrap_or_default(),
            pb.body.clone().unwrap_or_default(),
        );
        if ba != bb {
            let (lines, add, del) = line_diff(&ba, &bb, max_lines);
            c.insert(
                "body".into(),
                json!({"lines_added": add, "lines_removed": del, "diff": lines}),
            );
        }
        if let (Some(na), Some(nb)) = (&pa.network, &pb.network) {
            let ids_a: BTreeMap<&str, String> = na
                .nodes
                .iter()
                .map(|e| {
                    (
                        e.id.as_str(),
                        format!(
                            "{} {} {}",
                            e.kind,
                            e.label,
                            e.sub.clone().unwrap_or_default()
                        ),
                    )
                })
                .collect();
            let ids_b: BTreeMap<&str, String> = nb
                .nodes
                .iter()
                .map(|e| {
                    (
                        e.id.as_str(),
                        format!(
                            "{} {} {}",
                            e.kind,
                            e.label,
                            e.sub.clone().unwrap_or_default()
                        ),
                    )
                })
                .collect();
            let ad: Vec<String> = ids_b
                .iter()
                .filter(|(k, _)| !ids_a.contains_key(*k))
                .map(|(k, v)| format!("#{k} {v}"))
                .collect();
            let rm: Vec<String> = ids_a
                .iter()
                .filter(|(k, _)| !ids_b.contains_key(*k))
                .map(|(k, v)| format!("#{k} {v}"))
                .collect();
            let ch: Vec<String> = ids_a
                .iter()
                .filter(|(k, v)| ids_b.get(*k).is_some_and(|w| w != *v))
                .map(|(k, v)| format!("#{k} {v} → {}", ids_b[k]))
                .collect();
            let moved = na
                .nodes
                .iter()
                .filter(|e| {
                    nb.nodes
                        .iter()
                        .any(|f| f.id == e.id && (f.x != e.x || f.y != e.y))
                })
                .count();
            if !ad.is_empty() || !rm.is_empty() || !ch.is_empty() || moved > 0 {
                c.insert(
                    "network".into(),
                    json!({"added": ad, "removed": rm, "changed": ch, "moved": moved}),
                );
            }
        }
        let acts = |p: &Pou| {
            p.actions
                .iter()
                .chain(p.transitions.iter())
                .map(|x| (x.name.clone(), x.body.clone().unwrap_or_default()))
                .collect::<BTreeMap<_, _>>()
        };
        let (aa, ab) = (acts(pa), acts(pb));
        let mut act_changes = Vec::new();
        for (n, t) in &ab {
            match aa.get(n) {
                None => act_changes.push(json!({"name": n, "change": "added"})),
                Some(u) if u != t => act_changes.push(
                    json!({"name": n, "change": "changed", "diff": line_diff(u, t, max_lines).0}),
                ),
                _ => {}
            }
        }
        for n in aa.keys().filter(|n| !ab.contains_key(*n)) {
            act_changes.push(json!({"name": n, "change": "removed"}));
        }
        if !act_changes.is_empty() {
            c.insert("actions".into(), json!(act_changes));
        }
        let calls = |p: &Pou| {
            p.calls
                .iter()
                .map(|c| c.callee.clone())
                .collect::<BTreeSet<_>>()
        };
        let (ca, cb) = (calls(pa), calls(pb));
        let cadd: Vec<&String> = cb.difference(&ca).collect();
        let crm: Vec<&String> = ca.difference(&cb).collect();
        if !cadd.is_empty() || !crm.is_empty() {
            c.insert("calls".into(), json!({"added": cadd, "removed": crm}));
        }
        if !c.is_empty() {
            marks_a.insert(pa.name.clone(), Mark::Changed);
            marks_b.insert(pb.name.clone(), Mark::Changed);
            changed.push(json!({"pou": pb.name, "changes": c}));
        }
    }
    // Data types.
    let ta: BTreeMap<String, &crate::model::DataType> = a
        .data_types
        .iter()
        .map(|t| (t.name.to_ascii_lowercase(), t))
        .collect();
    let tb: BTreeMap<String, &crate::model::DataType> = b
        .data_types
        .iter()
        .map(|t| (t.name.to_ascii_lowercase(), t))
        .collect();
    let types = json!({
        "added": tb.iter().filter(|(k, _)| !ta.contains_key(*k)).map(|(_, t)| &t.name).collect::<Vec<_>>(),
        "removed": ta.iter().filter(|(k, _)| !tb.contains_key(*k)).map(|(_, t)| &t.name).collect::<Vec<_>>(),
        "changed": ta.iter().filter(|(k, t)| tb.get(*k).is_some_and(|u| u != *t)).map(|(_, t)| &t.name).collect::<Vec<_>>(),
    });
    // Tasks.
    let tk = |p: &Project| {
        p.tasks()
            .into_iter()
            .map(|(c, r, t)| (format!("{c}/{r}/{}", t.name), t.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    let (ka, kb) = (tk(a), tk(b));
    let mut task_changed = Vec::new();
    for (k, t) in &ka {
        if let Some(u) = kb.get(k)
            && (t.interval != u.interval || t.priority != u.priority || t.single != u.single)
        {
            task_changed.push(json!({"task": k, "interval": [t.interval, u.interval], "priority": [t.priority, u.priority]}));
            let (_, rest) = k.split_once('/').unwrap_or(("", k));
            let id = format!("task:{}", rest.replacen('/', ".", 1));
            marks_a.insert(id.clone(), Mark::Changed);
            marks_b.insert(id, Mark::Changed);
        }
    }
    let inst = |p: &Project| {
        p.configurations
            .iter()
            .flat_map(|c| {
                c.resources.iter().flat_map(move |r| {
                    r.instances.iter().map(move |i| {
                        format!(
                            "{}/{}/{} : {} @ {}",
                            c.name,
                            r.name,
                            i.name,
                            i.type_name,
                            i.task.clone().unwrap_or_default()
                        )
                    })
                })
            })
            .collect::<BTreeSet<_>>()
    };
    let (ia, ib) = (inst(a), inst(b));
    let tasks = json!({
        "added": kb.keys().filter(|k| !ka.contains_key(*k)).collect::<Vec<_>>(),
        "removed": ka.keys().filter(|k| !kb.contains_key(*k)).collect::<Vec<_>>(),
        "changed": task_changed,
        "instances_added": ib.difference(&ia).collect::<Vec<_>>(),
        "instances_removed": ia.difference(&ib).collect::<Vec<_>>(),
    });
    let ga: Vec<Var> = a
        .all_vars()
        .into_iter()
        .filter(|(s, v)| v.section == "global" && !a.pous.iter().any(|p| &p.name == s))
        .map(|(s, v)| Var {
            name: format!("{s}.{}", v.name),
            ..v.clone()
        })
        .collect();
    let gb: Vec<Var> = b
        .all_vars()
        .into_iter()
        .filter(|(s, v)| v.section == "global" && !b.pous.iter().any(|p| &p.name == s))
        .map(|(s, v)| Var {
            name: format!("{s}.{}", v.name),
            ..v.clone()
        })
        .collect();
    let globals = diff_vars(&ga, &gb);
    let summary = json!({
        "identical": added.is_empty() && removed.is_empty() && changed.is_empty() && empty_diff(&types) && empty_diff(&tasks) && tasks["instances_added"].as_array().is_none_or(Vec::is_empty) && tasks["instances_removed"].as_array().is_none_or(Vec::is_empty) && empty_diff(&globals),
        "pous": {
            "added": added.iter().map(|p| json!({"name": p.name, "kind": p.kind, "lang": p.lang})).collect::<Vec<_>>(),
            "removed": removed.iter().map(|p| json!({"name": p.name, "kind": p.kind, "lang": p.lang})).collect::<Vec<_>>(),
            "changed": changed,
        },
        "data_types": types, "tasks": tasks, "globals": globals,
    });
    let mut outputs = Vec::new();
    if args.get("images").and_then(Value::as_bool).unwrap_or(true)
        && !(a.pous.is_empty() && b.pous.is_empty())
    {
        let width = args
            .get("width")
            .and_then(Value::as_u64)
            .unwrap_or(1600)
            .clamp(200, 8000) as u32;
        // Removed POUs show red in the before image, added ones green in the after image.
        let (na, ea) = call_graph(a, false);
        let svg_a = layered_svg(&format!("{} — before", a.name), &na, &ea, &marks_a);
        let (nb, eb) = call_graph(b, false);
        let svg_b = layered_svg(&format!("{} — after", b.name), &nb, &eb, &marks_b);
        outputs.extend(write_svg_png(
            ctx,
            "plc-diff-before",
            &svg_a,
            width,
            Some("before"),
        )?);
        outputs.extend(write_svg_png(
            ctx,
            "plc-diff-after",
            &svg_b,
            width,
            Some("after"),
        )?);
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated: false,
    })
}

// ---------------- edit ----------------

fn edit(kind: Kind, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let edits: Vec<Value> = match args.get("edits").and_then(Value::as_array) {
        Some(a) => a.clone(),
        None => vec![args.clone()],
    };
    if edits.is_empty() {
        return Err(FmtError::Args("no edits given".into()));
    }
    let (mut src, _) = load(kind, path)?;
    let mut applied = Vec::new();
    for e in &edits {
        let action = arg_str(e, "action").ok_or_else(|| FmtError::Args("each edit needs `action`: rename_variable | set_initial_value | set_task_interval | set_task_priority".into()))?;
        let need = |k: &str| {
            arg_str(e, k).ok_or_else(|| FmtError::Args(format!("`{action}` needs `{k}`")))
        };
        let pou = arg_str(e, "pou");
        match (kind, action) {
            (Kind::PlcOpen, "rename_variable") => {
                let (from, to) = (need("from")?, need("to")?);
                check_ident(to)?;
                let (s, n) = crate::plcopen::rename_var(&src, pou, from, to)?;
                src = s;
                applied.push(json!({"action": action, "from": from, "to": to, "pou": pou, "sites_rewritten": n}));
            }
            (Kind::PlcOpen, "set_initial_value") => {
                let (var, value) = (need("variable")?, need("value")?);
                src = crate::plcopen::set_initial(&src, pou, var, value)?;
                applied
                    .push(json!({"action": action, "variable": var, "value": value, "pou": pou}));
            }
            (Kind::PlcOpen, "set_task_interval") | (Kind::PlcOpen, "set_task_priority") => {
                let task = need("task")?;
                let (attr, value) = if action == "set_task_interval" {
                    ("interval", need("interval")?)
                } else {
                    ("priority", need("priority")?)
                };
                if attr == "interval" && crate::model::duration_ms(value).is_none() {
                    return Err(FmtError::Args(format!(
                        "interval {value:?} is not an IEC duration like T#50ms"
                    )));
                }
                src = crate::plcopen::set_task(&src, task, attr, value)?;
                applied.push(json!({"action": action, "task": task, (attr): value}));
            }
            (Kind::St, "rename_variable") => {
                let (from, to) = (need("from")?, need("to")?);
                check_ident(to)?;
                let proj = crate::stparse::parse_file(&src, "x");
                let (start, end, declared) = match pou {
                    Some(p) => {
                        let q = proj
                            .pou(p)
                            .ok_or_else(|| FmtError::Args(format!("no POU named `{p}`")))?;
                        let (s, e) = q
                            .span
                            .ok_or_else(|| FmtError::Other("POU has no source span".into()))?;
                        (
                            s,
                            e,
                            q.vars.iter().any(|v| v.name.eq_ignore_ascii_case(from)),
                        )
                    }
                    None => (
                        0,
                        src.len(),
                        proj.all_vars()
                            .iter()
                            .any(|(_, v)| v.name.eq_ignore_ascii_case(from)),
                    ),
                };
                if !declared {
                    return Err(FmtError::Args(format!(
                        "variable `{from}` is not declared in {}",
                        pou.unwrap_or("the file")
                    )));
                }
                let (new, n) = crate::stlex::rename_ident(&src[start..end], from, to);
                src = format!("{}{new}{}", &src[..start], &src[end..]);
                applied.push(json!({"action": action, "from": from, "to": to, "pou": pou, "sites_rewritten": n}));
            }
            (Kind::St, "set_initial_value") => {
                let (var, value) = (need("variable")?, need("value")?);
                let proj = crate::stparse::parse_file(&src, "x");
                let v = match pou {
                    Some(p) => proj
                        .pou(p)
                        .ok_or_else(|| FmtError::Args(format!("no POU named `{p}`")))?
                        .vars
                        .iter()
                        .find(|v| v.name.eq_ignore_ascii_case(var))
                        .cloned(),
                    None => proj
                        .all_vars()
                        .into_iter()
                        .find(|(_, v)| v.name.eq_ignore_ascii_case(var))
                        .map(|(_, v)| v.clone()),
                }
                .ok_or_else(|| FmtError::Args(format!("variable `{var}` not found")))?;
                let (s, e) = v
                    .init_span
                    .ok_or_else(|| FmtError::Other("no declaration span".into()))?;
                let text = if s == e {
                    format!(" := {value}")
                } else {
                    value.to_string()
                };
                src = format!("{}{text}{}", &src[..s], &src[e..]);
                applied
                    .push(json!({"action": action, "variable": var, "value": value, "pou": pou}));
            }
            (Kind::St, "set_task_interval") => {
                let (task, value) = (need("task")?, need("interval")?);
                if crate::model::duration_ms(value).is_none() {
                    return Err(FmtError::Args(format!(
                        "interval {value:?} is not an IEC duration like T#50ms"
                    )));
                }
                let proj = crate::stparse::parse_file(&src, "x");
                let t = proj
                    .tasks()
                    .into_iter()
                    .find(|(_, _, t)| t.name.eq_ignore_ascii_case(task))
                    .map(|(_, _, t)| t.clone())
                    .ok_or_else(|| FmtError::Args(format!("no TASK named `{task}`")))?;
                let (s, e) = t.interval_span.ok_or_else(|| {
                    FmtError::Args(format!("TASK {task} has no parameter list to edit"))
                })?;
                let text = if s == e {
                    let before = src[..s].trim_end();
                    if before.ends_with('(') {
                        format!("INTERVAL := {value}")
                    } else {
                        format!(", INTERVAL := {value}")
                    }
                } else {
                    value.to_string()
                };
                src = format!("{}{text}{}", &src[..s], &src[e..]);
                applied.push(json!({"action": action, "task": task, "interval": value}));
            }
            (_, other) => {
                return Err(FmtError::Args(format!(
                    "unknown edit action {other:?} for this format"
                )));
            }
        }
    }
    // Re-parse before writing.
    let check = match kind {
        Kind::PlcOpen => crate::plcopen::parse_project(&src, &stem(path))?,
        Kind::St => crate::stparse::parse_file(&src, &stem(path)),
    };
    let target = formats::edit_target(path, args);
    std::fs::write(&target, &src)?;
    let mut out = Output::file(&target);
    if kind == Kind::St {
        out.kind = formats::OutputKind::Text;
        out.mime = "text/plain".into();
    }
    Ok(OpResult {
        summary: json!({"applied": applied, "written": target, "pous_after": check.pous.len(), "diagnostics_after": check.diagnostics.len()}),
        outputs: vec![out],
        truncated: false,
    })
}

fn check_ident(s: &str) -> Result<(), FmtError> {
    let ok = s
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if ok {
        Ok(())
    } else {
        Err(FmtError::Args(format!(
            "`{s}` is not a valid IEC identifier"
        )))
    }
}

// ---------------- schemas ----------------

fn schema(kind: Kind, op: Op) -> Value {
    match op {
        Op::Inspect => json!({"type": "object", "properties": {
            "pou": {"type": "string", "description": "Name of one POU for a detailed view: every variable with type/init, the body text, per-variable read/write counts, actions and transitions. Omit for the project overview (POUs, data types, tasks with cycle times, globals, counts)."}
        }}),
        Op::Query => json!({"type": "object", "properties": {
            "what": {"type": "string", "enum": ["variables", "xrefs", "calls", "pous", "tasks", "types", "unused"], "default": "variables",
                "description": "variables: declarations; xrefs: where variables are read/written/called; calls: call sites caller→callee (FB instances resolved to their type); pous; tasks; types; unused: locals never referenced."},
            "name": {"type": "string", "description": "Name filter: substring, or glob with * and ? (case-insensitive). For xrefs it is the variable name (exact unless it has a wildcard)."},
            "pou": {"type": "string", "description": "Restrict to one POU (xrefs, calls, unused, variables)."},
            "type": {"type": "string", "description": "variables: type filter (substring/glob), e.g. \"TON\" or \"ARRAY*\"."},
            "section": {"type": "string", "description": "variables: input | output | in_out | local | temp | external | global | member."},
            "scope": {"type": "string", "description": "variables: scope filter (POU name, configuration, `config.resource`, `TYPE <name>`, GLOBAL)."},
            "access": {"type": "string", "enum": ["read", "write", "call"], "description": "xrefs: only this access kind."},
            "callee": {"type": "string", "description": "calls: callee name filter."},
            "kind": {"type": "string", "description": "pous: program | function_block | function | method | action."}
        }}),
        Op::Render => json!({"type": "object", "properties": {
            "what": {"type": "string", "enum": ["all", "callgraph", "body"], "default": "all", "description": "callgraph: POUs as nodes (tasks → programs → FBs/functions → library), edges = calls. body: FBD/LD/SFC bodies drawn at their editor coordinates."},
            "pou": {"type": "string", "description": "body: only this POU's graphical body (and its SFC actions)."},
            "include_library": {"type": "boolean", "default": true, "description": "callgraph: include standard/external callees (TON, ADD, …) as grey nodes."},
            "max_bodies": {"type": "integer", "default": 12, "description": "Cap on body images."},
            "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels."}
        }}),
        Op::Convert => {
            json!({"type": "object", "properties": {}, "description": if kind == Kind::PlcOpen {
            "to: json (full model with xrefs, calls, call graph, graphical elements) | csv (variable table) | st (IEC 61131-3 Structured Text: TYPEs, POUs with VAR blocks and ST bodies, ST actions, CONFIGURATION/RESOURCE/TASK; IL and graphical bodies are kept as comments)"
        } else { "to: json (symbol table, xrefs, calls, call graph) | csv (variable table)" }})
        }
        Op::Diff => json!({"type": "object", "properties": {
            "max_body_lines": {"type": "integer", "default": 80, "description": "Cap on unified-diff lines per changed body."},
            "images": {"type": "boolean", "default": true, "description": "Write before/after call-graph images with added (green), removed (red) and changed (amber) POUs."},
            "width": {"type": "integer", "default": 1600}
        }}),
        Op::Edit => {
            let one = json!({"type": "object", "required": ["action"], "properties": {
                "action": {"type": "string", "enum": if kind == Kind::PlcOpen { json!(["rename_variable", "set_initial_value", "set_task_interval", "set_task_priority"]) } else { json!(["rename_variable", "set_initial_value", "set_task_interval"]) }},
                "pou": {"type": "string", "description": "rename_variable / set_initial_value: the POU. Omit to target globals (rename then runs across every POU)."},
                "from": {"type": "string", "description": "rename_variable: current name."},
                "to": {"type": "string", "description": "rename_variable: new IEC identifier. Declarations, body references (ST/IL text, FBD/LD expressions, contacts/coils, block instance names) are rewritten; member accesses of other objects (`x.from`) and formal parameter names are not."},
                "variable": {"type": "string", "description": "set_initial_value: variable name."},
                "value": {"type": "string", "description": "set_initial_value: IEC literal, e.g. \"17\", \"TRUE\", \"T#250ms\"."},
                "task": {"type": "string", "description": "set_task_interval / set_task_priority: task name."},
                "interval": {"type": "string", "description": "set_task_interval: IEC duration, e.g. \"T#50ms\"."},
                "priority": {"type": "string", "description": "set_task_priority: priority number."}
            }});
            let mut s = one.clone();
            s["properties"]["edits"] = json!({"type": "array", "items": one, "description": "Several edits applied in order (instead of a single top-level edit)."});
            s["properties"]["out"] = json!({"type": "string", "description": "Output path; default <stem>.edited.<ext> next to the input."});
            s["properties"]["in_place"] =
                json!({"type": "boolean", "default": false, "description": "Overwrite the input."});
            s.as_object_mut().expect("object").remove("required");
            s
        }
    }
}

// ---------------- formats ----------------

pub struct PlcOpenFormat;
pub struct StFormat;

static PLCOPEN: FormatInfo = FormatInfo {
    id: "plcopen",
    name: "PLCopen TC6 XML (IEC 61131-3 project exchange)",
    family: "industrial",
    extensions: &["xml", "plcopen", "tc6"],
    used_for: "PLC projects from CODESYS, Beremiz, TwinCAT, Siemens exports: POUs, variables, ST/IL/FBD/LD/SFC bodies, tasks; cross-references, call graphs, ladder/FBD/SFC drawings, ST export, rename/init/task edits",
    ops: &[
        Op::Inspect,
        Op::Query,
        Op::Render,
        Op::Convert,
        Op::Diff,
        Op::Edit,
    ],
    convert_to: &["json", "csv", "st"],
};

static ST: FormatInfo = FormatInfo {
    id: "iec-st",
    name: "IEC 61131-3 Structured Text",
    family: "industrial",
    extensions: &["st", "iecst", "exp", "scl"],
    used_for: "PLC source code: PROGRAM/FUNCTION_BLOCK/FUNCTION/TYPE/VAR/CONFIGURATION parsed to a symbol table, cross-references and call graph; rename/init/task-interval edits",
    ops: &[
        Op::Inspect,
        Op::Query,
        Op::Render,
        Op::Convert,
        Op::Diff,
        Op::Edit,
    ],
    convert_to: &["json", "csv"],
};

impl Format for PlcOpenFormat {
    fn info(&self) -> &'static FormatInfo {
        &PLCOPEN
    }
    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        let s = String::from_utf8_lossy(head);
        if s.contains("plcopen.org/xml/tc6") {
            95
        } else if s.contains("<project")
            && s.contains("<fileHeader")
            && s.contains("<contentHeader")
        {
            70
        } else {
            0
        }
    }
    fn args_schema(&self, op: Op) -> Value {
        schema(Kind::PlcOpen, op)
    }
    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        inspect(ctx, &load(Kind::PlcOpen, path)?.1, args)
    }
    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        query(ctx, &load(Kind::PlcOpen, path)?.1, args)
    }
    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        render(ctx, &load(Kind::PlcOpen, path)?.1, path, args)
    }
    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        _args: &Value,
    ) -> Result<OpResult, FmtError> {
        convert(ctx, Kind::PlcOpen, &load(Kind::PlcOpen, path)?.1, path, to)
    }
    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        diff(
            ctx,
            &load(Kind::PlcOpen, a)?.1,
            &load(Kind::PlcOpen, b)?.1,
            args,
        )
    }
    fn edit(&self, _ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        edit(Kind::PlcOpen, path, args)
    }
}

impl Format for StFormat {
    fn info(&self) -> &'static FormatInfo {
        &ST
    }
    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let s = String::from_utf8_lossy(head).to_ascii_uppercase();
        let kws = [
            "END_PROGRAM",
            "END_FUNCTION_BLOCK",
            "END_FUNCTION",
            "END_VAR",
            "END_TYPE",
            "END_CONFIGURATION",
        ];
        let hits = kws.iter().filter(|k| s.contains(*k)).count();
        if s.trim_start().starts_with('<') || s.contains('\0') {
            return 0;
        }
        let ext = formats::ext_of(path);
        match (hits, ST.extensions.contains(&ext.as_str())) {
            (0, true) => 20,
            (0, false) => 0,
            (n, _) => (50 + 10 * n as u8).min(90),
        }
    }
    fn args_schema(&self, op: Op) -> Value {
        schema(Kind::St, op)
    }
    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        inspect(ctx, &load(Kind::St, path)?.1, args)
    }
    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        query(ctx, &load(Kind::St, path)?.1, args)
    }
    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let mut a = args.clone();
        if a.get("what").is_none() {
            if let Some(m) = a.as_object_mut() {
                m.insert("what".into(), json!("callgraph"));
            } else {
                a = json!({"what": "callgraph"});
            }
        }
        render(ctx, &load(Kind::St, path)?.1, path, &a)
    }
    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        _args: &Value,
    ) -> Result<OpResult, FmtError> {
        convert(ctx, Kind::St, &load(Kind::St, path)?.1, path, to)
    }
    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        diff(ctx, &load(Kind::St, a)?.1, &load(Kind::St, b)?.1, args)
    }
    fn edit(&self, _ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        edit(Kind::St, path, args)
    }
}
