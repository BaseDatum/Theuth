//! SPICE netlists (`.cir`, `.sp`, `.net`, `.spice`, `.ckt`): structure, connectivity, graph rendering, diffs and
//! copy-on-write edits of values, parameters and net names.

mod graph;
pub(crate) mod parse;

pub(crate) use parse::parse_spice_number;
use parse::{Element, Netlist, canon, kind_name, nets, terminal_names};

use crate::{
    arg_bool, arg_list, arg_str, arg_width, file_stem, rows_json, write_csv, write_json,
    write_svg_png,
};
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

/// SPICE netlist format.
pub struct SpiceNetlistFormat;

static INFO: FormatInfo = FormatInfo {
    id: "spice",
    name: "SPICE netlist (SPICE3 / ngspice / LTspice / HSPICE)",
    family: "electronics",
    extensions: &["cir", "sp", "spice", "spi", "ckt", "net"],
    used_for: "Circuit netlists: element counts, subcircuits, models, nets, floating nodes and missing models; connectivity graph; diff; edit values/.param/net names",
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

const MAX_BYTES: u64 = 64 << 20;

pub(crate) struct Loaded {
    pub text: String,
    pub enc: parse::Encoding,
    pub nl: Netlist,
}

pub(crate) fn load(path: &Path) -> Result<Loaded, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_BYTES {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; netlists over 64 MiB are not loaded"
        )));
    }
    let bytes = std::fs::read(path)?;
    let (text, enc) = parse::decode(&bytes);
    if text.contains('\0') {
        return Err(FmtError::Parse("binary data in a SPICE netlist".into()));
    }
    let nl = parse::parse(&text);
    Ok(Loaded { text, enc, nl })
}

fn sniff_text(head: &str) -> u8 {
    let t = head.trim_start();
    if t.starts_with('(')
        || t.starts_with('<')
        || t.starts_with('{')
        || t.starts_with("Title:")
        || t.starts_with("*PADS")
    {
        return 0;
    }
    let mut dots = 0;
    let mut elems = 0;
    let mut other = 0;
    for (i, line) in head.lines().enumerate().take(200) {
        let l = line.trim();
        if l.is_empty() || l.starts_with('*') || l.starts_with('+') || i == 0 {
            continue;
        }
        let low = l.to_ascii_lowercase();
        let first = low.split_whitespace().next().unwrap_or("");
        if [
            ".subckt",
            ".ends",
            ".model",
            ".tran",
            ".ac",
            ".dc",
            ".op",
            ".end",
            ".param",
            ".include",
            ".inc",
            ".lib",
            ".control",
            ".endc",
            ".options",
            ".option",
            ".global",
            ".title",
            ".backanno",
            ".save",
            ".meas",
            ".measure",
            ".step",
            ".noise",
            ".print",
            ".probe",
            ".temp",
            ".ic",
        ]
        .contains(&first)
        {
            dots += 1;
        } else if low.as_bytes()[0].is_ascii_alphabetic() && low.split_whitespace().count() >= 3 {
            elems += 1;
        } else {
            other += 1;
        }
    }
    if dots > 0 && elems > 0 && other <= (dots + elems) {
        85
    } else if dots > 0 && other <= dots {
        50
    } else if elems >= 2 && other == 0 {
        25
    } else {
        0
    }
}

fn scope_str(s: &Option<String>) -> String {
    s.clone().unwrap_or_default()
}

fn element_row(el: &Element) -> Vec<String> {
    vec![
        scope_str(&el.scope),
        el.name.clone(),
        el.kind.to_string(),
        kind_name(el.kind).into(),
        el.nodes.join(" "),
        el.model.clone().unwrap_or_default(),
        el.value.clone().unwrap_or_default(),
        el.params
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" "),
        el.refs.join(" "),
        el.line.to_string(),
    ]
}

const ELEMENT_HEADERS: [&str; 10] = [
    "subckt", "name", "type", "kind", "nodes", "model", "value", "params", "refs", "line",
];

fn subckt_ports<'a>(nl: &'a Netlist, el: &Element) -> Option<&'a [String]> {
    if el.kind != 'X' {
        return None;
    }
    let m = el.model.as_ref()?.to_ascii_lowercase();
    nl.subckts
        .iter()
        .find(|s| s.name.to_ascii_lowercase() == m)
        .map(|s| s.ports.as_slice())
}

/// Floating nodes, missing models and missing subcircuits.
struct Checks {
    floating: Vec<Value>,
    unused_ports: Vec<Value>,
    missing_models: Vec<Value>,
    missing_subckts: Vec<Value>,
    pin_mismatch: Vec<Value>,
    undefined_refs: Vec<Value>,
}

fn checks(nl: &Netlist) -> Checks {
    let ns = nets(nl);
    let mut c = Checks {
        floating: vec![],
        unused_ports: vec![],
        missing_models: vec![],
        missing_subckts: vec![],
        pin_mismatch: vec![],
        undefined_refs: vec![],
    };
    for n in &ns {
        if canon(&n.name) == "0" {
            continue;
        }
        if n.pins.len() == 1 && !n.is_port {
            let (e, t) = n.pins[0];
            let el = &nl.elements[e];
            let tn = terminal_names(el, subckt_ports(nl, el));
            c.floating.push(json!({"subckt": n.scope, "net": n.name, "element": el.name, "terminal": tn.get(t)}));
        }
        if n.is_port && n.pins.is_empty() {
            c.unused_ports
                .push(json!({"subckt": n.scope, "port": n.name}));
        }
    }
    let models: BTreeSet<String> = nl
        .models
        .iter()
        .map(|m| m.name.to_ascii_lowercase())
        .collect();
    let subs: HashMap<String, usize> = nl
        .subckts
        .iter()
        .map(|s| (s.name.to_ascii_lowercase(), s.ports.len()))
        .collect();
    let names: BTreeSet<String> = nl
        .elements
        .iter()
        .map(|e| e.name.to_ascii_lowercase())
        .collect();
    for el in &nl.elements {
        let Some(m) = &el.model else { continue };
        let ml = m.to_ascii_lowercase();
        if m.starts_with('{') || m.starts_with('\'') {
            continue; // parameterised model name
        }
        match el.kind {
            'X' => match subs.get(&ml) {
                None => c.missing_subckts.push(json!({"element": el.name, "subckt": m, "scope": el.scope})),
                Some(&np) if np != el.nodes.len() => c.pin_mismatch.push(
                    json!({"element": el.name, "subckt": m, "instance_nodes": el.nodes.len(), "subckt_ports": np}),
                ),
                _ => {}
            },
            // LTspice resolves Q/M/D with a subckt of that name too.
            'D' | 'Q' | 'M' | 'J' | 'Z' | 'S' | 'W' | 'O' | 'U' | 'N' | 'A' if !models.contains(&ml) && !subs.contains_key(&ml) => {
                c.missing_models.push(json!({"element": el.name, "model": m, "scope": el.scope}));
            }
            _ => {}
        }
    }
    for el in &nl.elements {
        for r in &el.refs {
            if !names.contains(&r.to_ascii_lowercase()) {
                c.undefined_refs
                    .push(json!({"element": el.name, "references": r}));
            }
        }
    }
    c
}

fn cap(v: Vec<Value>, n: usize, truncated: &mut bool) -> Value {
    if v.len() > n {
        *truncated = true;
        Value::Array(v.into_iter().take(n).collect())
    } else {
        Value::Array(v)
    }
}

fn inspect(ctx: &Ctx, path: &Path) -> Result<OpResult, FmtError> {
    let l = load(path)?;
    let nl = &l.nl;
    let mut truncated = false;
    let mut by_type: BTreeMap<String, usize> = BTreeMap::new();
    for e in &nl.elements {
        *by_type
            .entry(format!("{} ({})", e.kind, kind_name(e.kind)))
            .or_default() += 1;
    }
    let ns = nets(nl);
    let top_nets = ns.iter().filter(|n| n.scope.is_none()).count();
    let ck = checks(nl);
    let subckts: Vec<Value> = nl
        .subckts
        .iter()
        .map(|s| {
            let n = nl.elements.iter().filter(|e| e.scope.as_deref() == Some(&s.name)).count();
            let inst = nl.elements.iter().filter(|e| e.kind == 'X' && e.model.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(&s.name))).count();
            json!({"name": s.name, "ports": s.ports, "params": s.params.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
                   "elements": n, "instances": inst, "lines": [s.line, s.end_line]})
        })
        .collect();
    let models: Vec<Value> = nl
        .models
        .iter()
        .map(|m| json!({"name": m.name, "type": m.mtype, "scope": m.scope, "line": m.line}))
        .collect();
    let params: Vec<Value> = nl
        .params
        .iter()
        .map(|p| json!({"name": p.name, "expr": p.expr, "scope": p.scope, "line": p.line}))
        .collect();
    let includes: Vec<Value> = nl
        .includes
        .iter()
        .map(|i| json!({"kind": i.kind, "path": i.path, "section": i.section, "line": i.line}))
        .collect();
    let analyses: Vec<Value> = nl
        .analyses
        .iter()
        .map(|a| json!({"directive": a.name, "args": a.args, "line": a.line}))
        .collect();
    let mut dir_counts: BTreeMap<String, usize> = BTreeMap::new();
    for d in &nl.other_directives {
        *dir_counts.entry(d.name.clone()).or_default() += 1;
    }
    let preview: Vec<Value> = nl
        .elements
        .iter()
        .take(60)
        .map(|e| json!({"name": e.name, "subckt": e.scope, "nodes": e.nodes, "model": e.model, "value": e.value}))
        .collect();
    let m = ctx.max_rows;
    let summary = json!({
        "format": "spice",
        "title": nl.title,
        "encoding": format!("{:?}", l.enc).to_lowercase(),
        "lines": l.text.lines().count(),
        "statements": nl.stmts.len(),
        "elements": nl.elements.len(),
        "top_level_elements": nl.elements.iter().filter(|e| e.scope.is_none()).count(),
        "by_type": by_type,
        "subckts": cap(subckts, m, &mut truncated),
        "models": cap(models, m, &mut truncated),
        "params": cap(params, m, &mut truncated),
        "includes": includes,
        "analyses": analyses,
        "other_directives": dir_counts,
        "globals": nl.globals,
        "control_blocks": nl.control_blocks,
        "nets": {"top_level": top_nets, "total": ns.len()},
        "floating_nodes": cap(ck.floating, m, &mut truncated),
        "unused_subckt_ports": cap(ck.unused_ports, m, &mut truncated),
        "missing_models": cap(ck.missing_models, m, &mut truncated),
        "missing_subckts": cap(ck.missing_subckts, m, &mut truncated),
        "subckt_pin_mismatch": ck.pin_mismatch,
        "undefined_references": ck.undefined_refs,
        "missing_note": if nl.includes.is_empty() { Value::Null } else { json!("models/subckts may come from the .include/.lib files, which are not followed") },
        "warnings": nl.warnings,
        "elements_preview": preview,
    });
    Ok(OpResult {
        summary,
        outputs: vec![],
        truncated,
    })
}

/// Resolve the scope argument: `null`/absent = top level, `"*"` = every scope.
enum Scope {
    Top,
    All,
    Sub(String),
}

fn scope_arg(nl: &Netlist, args: &Value) -> Result<Scope, FmtError> {
    match arg_str(args, "subckt") {
        None => Ok(Scope::Top),
        Some("*") => Ok(Scope::All),
        Some(s) => nl
            .subckts
            .iter()
            .find(|x| x.name.eq_ignore_ascii_case(s))
            .map(|x| Scope::Sub(x.name.clone()))
            .ok_or_else(|| {
                FmtError::Args(format!(
                    "no subcircuit {s:?}; have {:?}",
                    nl.subckts.iter().map(|x| &x.name).collect::<Vec<_>>()
                ))
            }),
    }
}

fn in_scope(sc: &Scope, s: &Option<String>) -> bool {
    match sc {
        Scope::All => true,
        Scope::Top => s.is_none(),
        Scope::Sub(n) => s.as_deref() == Some(n.as_str()),
    }
}

fn query(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let l = load(path)?;
    let nl = &l.nl;
    let sc = scope_arg(nl, args)?;
    let ns = nets(nl);
    let mut summary = serde_json::Map::new();
    let headers: Vec<&str>;
    let mut rows: Vec<Vec<String>> = Vec::new();
    if let Some(net) = arg_str(args, "net") {
        // Elements on a net.
        let c = canon(net);
        headers = vec![
            "subckt", "net", "element", "type", "terminal", "nodes", "model", "value",
        ];
        let mut found = false;
        for n in &ns {
            if canon(&n.name) != c {
                continue;
            }
            // Ground/global nets live at top level but match any scope.
            if n.scope.is_some() && !in_scope(&sc, &n.scope) {
                continue;
            }
            found = true;
            if n.is_port {
                summary.insert("is_subckt_port".into(), json!(true));
            }
            for &(e, t) in &n.pins {
                let el = &nl.elements[e];
                if n.scope.is_none() && !in_scope(&sc, &el.scope) {
                    continue;
                }
                let tn = terminal_names(el, subckt_ports(nl, el));
                rows.push(vec![
                    scope_str(&el.scope),
                    n.name.clone(),
                    el.name.clone(),
                    kind_name(el.kind).into(),
                    tn.get(t).cloned().unwrap_or_default(),
                    el.nodes.join(" "),
                    el.model.clone().unwrap_or_default(),
                    el.value.clone().unwrap_or_default(),
                ]);
            }
        }
        if !found {
            return Err(FmtError::Args(format!(
                "no net {net:?} in this scope (pass `subckt` for a subcircuit, \"*\" for all)"
            )));
        }
        summary.insert("pin_count".into(), json!(rows.len()));
    } else if let Some(name) = arg_str(args, "element") {
        // Nets of an element.
        let el = find_element(nl, name, &sc)?;
        let tn = terminal_names(el, subckt_ports(nl, el));
        headers = vec!["terminal", "net", "net_pins"];
        for (i, node) in el.nodes.iter().enumerate() {
            let k = canon(node);
            let pins = ns
                .iter()
                .find(|n| {
                    canon(&n.name) == k
                        && (n.scope.is_none()
                            && (k == "0" || nl.globals.iter().any(|g| canon(g) == k))
                            || n.scope == el.scope)
                })
                .map(|n| n.pins.len())
                .unwrap_or(0);
            rows.push(vec![tn[i].clone(), node.clone(), pins.to_string()]);
        }
        summary.insert(
            "element".into(),
            json!({"name": el.name, "type": kind_name(el.kind), "subckt": el.scope, "model": el.model, "value": el.value,
                   "params": el.params.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(), "refs": el.refs, "line": el.line}),
        );
    } else if args.get("what").and_then(Value::as_str) == Some("nets") {
        headers = vec!["subckt", "net", "pins", "is_port", "connections"];
        for n in &ns {
            if !in_scope(&sc, &n.scope) && !(n.scope.is_none() && matches!(sc, Scope::Top)) {
                continue;
            }
            let conns: Vec<String> = n
                .pins
                .iter()
                .map(|&(e, t)| {
                    let el = &nl.elements[e];
                    format!(
                        "{}.{}",
                        el.name,
                        terminal_names(el, subckt_ports(nl, el))
                            .get(t)
                            .cloned()
                            .unwrap_or_default()
                    )
                })
                .collect();
            rows.push(vec![
                scope_str(&n.scope),
                n.name.clone(),
                n.pins.len().to_string(),
                n.is_port.to_string(),
                conns.join(" "),
            ]);
        }
    } else if args.get("what").and_then(Value::as_str) == Some("models") {
        headers = vec!["name", "type", "subckt", "line", "params"];
        for m in &nl.models {
            rows.push(vec![
                m.name.clone(),
                m.mtype.clone(),
                scope_str(&m.scope),
                m.line.to_string(),
                m.params.clone(),
            ]);
        }
    } else if args.get("what").and_then(Value::as_str) == Some("params") {
        headers = vec!["name", "expr", "subckt", "line"];
        for p in &nl.params {
            rows.push(vec![
                p.name.clone(),
                p.expr.clone(),
                scope_str(&p.scope),
                p.line.to_string(),
            ]);
        }
    } else {
        // Elements, filtered by scope/type/model.
        headers = ELEMENT_HEADERS.to_vec();
        let types: Vec<char> = arg_list(args, "type")
            .iter()
            .filter_map(|t| t.chars().next())
            .map(|c| c.to_ascii_uppercase())
            .collect();
        let model = arg_str(args, "model");
        let sc_eff = if matches!(sc, Scope::Top)
            && args.get("subckt").is_none()
            && arg_bool(args, "all_scopes", false)
        {
            Scope::All
        } else {
            sc
        };
        if let Scope::Sub(s) = &sc_eff {
            let sub = nl
                .subckts
                .iter()
                .find(|x| &x.name == s)
                .ok_or_else(|| FmtError::Args("subckt".into()))?;
            summary.insert(
                "subckt".into(),
                json!({"name": sub.name, "ports": sub.ports, "params": sub.params.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
                       "models": nl.models.iter().filter(|m| m.scope.as_deref() == Some(s)).map(|m| &m.name).collect::<Vec<_>>(),
                       "instances": nl.elements.iter().filter(|e| e.kind == 'X' && e.model.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(s))).map(|e| json!({"name": e.name, "subckt": e.scope})).collect::<Vec<_>>()}),
            );
        }
        for el in &nl.elements {
            if !in_scope(&sc_eff, &el.scope) {
                continue;
            }
            if !types.is_empty() && !types.contains(&el.kind) {
                continue;
            }
            if let Some(m) = model
                && !el
                    .model
                    .as_deref()
                    .is_some_and(|x| x.eq_ignore_ascii_case(m))
            {
                continue;
            }
            rows.push(element_row(el));
        }
    }
    let (rj, truncated) = rows_json(ctx, &headers, &rows);
    summary.insert("count".into(), json!(rows.len()));
    summary.insert("rows".into(), rj);
    let mut outputs = vec![];
    if rows.len() > 50 || truncated {
        outputs.push(write_csv(
            ctx,
            &format!("{}-query", file_stem(path)),
            &headers,
            &rows,
        )?);
    }
    Ok(OpResult {
        summary: Value::Object(summary),
        outputs,
        truncated,
    })
}

fn find_element<'a>(nl: &'a Netlist, name: &str, sc: &Scope) -> Result<&'a Element, FmtError> {
    let hits: Vec<&Element> = nl
        .elements
        .iter()
        .filter(|e| e.name.eq_ignore_ascii_case(name))
        .collect();
    let scoped: Vec<&Element> = match sc {
        Scope::Top if hits.iter().any(|e| e.scope.is_none()) => {
            hits.iter().copied().filter(|e| e.scope.is_none()).collect()
        }
        Scope::Top | Scope::All => hits.clone(),
        Scope::Sub(_) => hits
            .iter()
            .copied()
            .filter(|e| in_scope(sc, &e.scope))
            .collect(),
    };
    match scoped.as_slice() {
        [one] => Ok(one),
        [] => Err(FmtError::Args(format!("no element {name:?} in this scope"))),
        many => Err(FmtError::Args(format!(
            "element {name:?} exists in several subcircuits {:?}; pass `subckt`",
            many.iter()
                .map(|e| e.scope.clone().unwrap_or_else(|| "<top>".into()))
                .collect::<Vec<_>>()
        ))),
    }
}

fn render(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let l = load(path)?;
    let scope = match scope_arg(&l.nl, args)? {
        Scope::Sub(s) => Some(s),
        Scope::Top => None,
        Scope::All => {
            return Err(FmtError::Args(
                "render one scope at a time: omit `subckt` or name one".into(),
            ));
        }
    };
    let opts = graph::GraphOpts {
        scope: scope.clone(),
        max_elements: args
            .get("max_elements")
            .and_then(Value::as_u64)
            .unwrap_or(300) as usize,
        rails: arg_list(args, "rails"),
    };
    let (svg, st) = graph::render_svg(&l.nl, &opts, ctx)?;
    let stem = match &scope {
        Some(s) => format!("{}-{}-graph", file_stem(path), s),
        None => format!("{}-graph", file_stem(path)),
    };
    let outputs = write_svg_png(ctx, &stem, &svg, arg_width(args), None)?;
    Ok(OpResult {
        summary: json!({"scope": scope, "elements": st.elements, "nets": st.nets, "rails_as_tags": st.rails,
                        "note": "connectivity graph, not a schematic: boxes are elements, dots are nets, tags are ground/rail connections"}),
        outputs,
        truncated: false,
    })
}

fn full_json(nl: &Netlist) -> Value {
    let ns = nets(nl);
    json!({
        "title": nl.title,
        "elements": nl.elements.iter().map(|e| json!({
            "name": e.name, "type": e.kind.to_string(), "kind": kind_name(e.kind), "subckt": e.scope, "line": e.line,
            "nodes": e.nodes, "terminals": terminal_names(e, subckt_ports(nl, e)), "model": e.model, "value": e.value,
            "params": e.params.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect::<serde_json::Map<_, _>>(),
            "refs": e.refs,
        })).collect::<Vec<_>>(),
        "subckts": nl.subckts.iter().map(|s| json!({"name": s.name, "ports": s.ports, "params": s.params.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect::<serde_json::Map<_, _>>(), "line": s.line})).collect::<Vec<_>>(),
        "models": nl.models.iter().map(|m| json!({"name": m.name, "type": m.mtype, "params": m.params, "subckt": m.scope, "line": m.line})).collect::<Vec<_>>(),
        "params": nl.params.iter().map(|p| json!({"name": p.name, "expr": p.expr, "subckt": p.scope, "line": p.line})).collect::<Vec<_>>(),
        "includes": nl.includes.iter().map(|i| json!({"kind": i.kind, "path": i.path, "section": i.section})).collect::<Vec<_>>(),
        "analyses": nl.analyses.iter().map(|a| json!({"directive": a.name, "args": a.args})).collect::<Vec<_>>(),
        "globals": nl.globals,
        "nets": ns.iter().map(|n| json!({"subckt": n.scope, "name": n.name, "is_port": n.is_port,
            "pins": n.pins.iter().map(|&(e, t)| {
                let el = &nl.elements[e];
                format!("{}.{}", el.name, terminal_names(el, subckt_ports(nl, el)).get(t).cloned().unwrap_or_default())
            }).collect::<Vec<_>>()})).collect::<Vec<_>>(),
    })
}

fn convert(ctx: &Ctx, path: &Path, to: &str, args: &Value) -> Result<OpResult, FmtError> {
    let l = load(path)?;
    let nl = &l.nl;
    let stem = file_stem(path);
    match to {
        "json" => {
            let out = write_json(ctx, &stem, &full_json(nl))?;
            Ok(OpResult {
                summary: json!({"elements": nl.elements.len(), "written": out.path}),
                outputs: vec![out],
                truncated: false,
            })
        }
        "csv" => {
            let table = arg_str(args, "table").unwrap_or("elements");
            let (headers, rows): (Vec<&str>, Vec<Vec<String>>) = match table {
                "elements" => (
                    ELEMENT_HEADERS.to_vec(),
                    nl.elements.iter().map(element_row).collect(),
                ),
                "nets" => (
                    vec!["subckt", "net", "element", "terminal"],
                    nets(nl)
                        .iter()
                        .flat_map(|n| {
                            n.pins.iter().map(move |&(e, t)| {
                                let el = &nl.elements[e];
                                vec![
                                    scope_str(&n.scope),
                                    n.name.clone(),
                                    el.name.clone(),
                                    terminal_names(el, subckt_ports(nl, el))
                                        .get(t)
                                        .cloned()
                                        .unwrap_or_default(),
                                ]
                            })
                        })
                        .collect(),
                ),
                "models" => (
                    vec!["name", "type", "subckt", "line", "params"],
                    nl.models
                        .iter()
                        .map(|m| {
                            vec![
                                m.name.clone(),
                                m.mtype.clone(),
                                scope_str(&m.scope),
                                m.line.to_string(),
                                m.params.clone(),
                            ]
                        })
                        .collect(),
                ),
                t => {
                    return Err(FmtError::Args(format!(
                        "table {t:?}: use elements, nets or models"
                    )));
                }
            };
            let out = write_csv(ctx, &format!("{stem}-{table}"), &headers, &rows)?;
            Ok(OpResult {
                summary: json!({"table": table, "rows": rows.len(), "written": out.path}),
                outputs: vec![out],
                truncated: false,
            })
        }
        t => Err(FmtError::Unsupported(format!(
            "convert to {t:?}; supported: json, csv"
        ))),
    }
}

type ElKey = (String, String);

fn el_key(e: &Element) -> ElKey {
    (
        e.scope.clone().unwrap_or_default().to_ascii_lowercase(),
        e.name.to_ascii_lowercase(),
    )
}

fn net_map(nl: &Netlist) -> BTreeMap<(String, String), (String, BTreeSet<String>)> {
    let mut m = BTreeMap::new();
    for n in nets(nl) {
        let pins: BTreeSet<String> = n
            .pins
            .iter()
            .map(|&(e, t)| {
                let el = &nl.elements[e];
                format!(
                    "{}.{}",
                    el.name,
                    terminal_names(el, subckt_ports(nl, el))
                        .get(t)
                        .cloned()
                        .unwrap_or_default()
                )
            })
            .collect();
        m.insert(
            (n.scope.clone().unwrap_or_default(), canon(&n.name)),
            (n.name.clone(), pins),
        );
    }
    m
}

fn diff(ctx: &Ctx, a: &Path, b: &Path) -> Result<OpResult, FmtError> {
    let la = load(a)?;
    let lb = load(b)?;
    let (na, nb) = (&la.nl, &lb.nl);
    let ma: BTreeMap<ElKey, &Element> = na.elements.iter().map(|e| (el_key(e), e)).collect();
    let mb: BTreeMap<ElKey, &Element> = nb.elements.iter().map(|e| (el_key(e), e)).collect();
    let mut added = vec![];
    let mut removed = vec![];
    let mut changed = vec![];
    for (k, e) in &mb {
        if !ma.contains_key(k) {
            added.push(json!({"name": e.name, "subckt": e.scope, "type": kind_name(e.kind), "nodes": e.nodes, "value": e.value, "model": e.model}));
        }
    }
    for (k, ea) in &ma {
        let Some(eb) = mb.get(k) else {
            removed.push(json!({"name": ea.name, "subckt": ea.scope, "type": kind_name(ea.kind), "nodes": ea.nodes, "value": ea.value}));
            continue;
        };
        let mut ch = serde_json::Map::new();
        if ea.value != eb.value {
            ch.insert(
                "value".into(),
                json!({"before": ea.value, "after": eb.value}),
            );
        }
        if ea.model != eb.model {
            ch.insert(
                "model".into(),
                json!({"before": ea.model, "after": eb.model}),
            );
        }
        let lower = |v: &[String]| v.iter().map(|n| canon(n)).collect::<Vec<_>>();
        if lower(&ea.nodes) != lower(&eb.nodes) {
            ch.insert(
                "nodes".into(),
                json!({"before": ea.nodes, "after": eb.nodes}),
            );
        }
        let pa: BTreeMap<String, &String> = ea
            .params
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v))
            .collect();
        let pb: BTreeMap<String, &String> = eb
            .params
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v))
            .collect();
        let mut pch = serde_json::Map::new();
        for k in pa.keys().chain(pb.keys()).collect::<BTreeSet<_>>() {
            if pa.get(k) != pb.get(k) {
                pch.insert(k.clone(), json!({"before": pa.get(k), "after": pb.get(k)}));
            }
        }
        if !pch.is_empty() {
            ch.insert("params".into(), Value::Object(pch));
        }
        if !ch.is_empty() {
            ch.insert("name".into(), json!(ea.name));
            ch.insert("subckt".into(), json!(ea.scope));
            changed.push(Value::Object(ch));
        }
    }
    let nma = net_map(na);
    let nmb = net_map(nb);
    let mut nets_added = vec![];
    let mut nets_removed = vec![];
    let mut nets_changed = vec![];
    for (k, (name, pins)) in &nmb {
        if !nma.contains_key(k) {
            nets_added.push(json!({"net": name, "subckt": if k.0.is_empty() { Value::Null } else { json!(k.0) }, "pins": pins}));
        }
    }
    for (k, (name, pa)) in &nma {
        match nmb.get(k) {
            None => nets_removed.push(json!({"net": name, "subckt": if k.0.is_empty() { Value::Null } else { json!(k.0) }, "pins": pa})),
            Some((_, pb)) if pa != pb => nets_changed.push(json!({
                "net": name, "subckt": if k.0.is_empty() { Value::Null } else { json!(k.0) },
                "pins_added": pb.difference(pa).collect::<Vec<_>>(), "pins_removed": pa.difference(pb).collect::<Vec<_>>()})),
            _ => {}
        }
    }
    let pmap = |nl: &Netlist| -> BTreeMap<(String, String), String> {
        nl.params
            .iter()
            .map(|p| {
                (
                    (
                        p.scope.clone().unwrap_or_default(),
                        p.name.to_ascii_lowercase(),
                    ),
                    p.expr.clone(),
                )
            })
            .collect()
    };
    let (pa, pb) = (pmap(na), pmap(nb));
    let mut params_changed = vec![];
    for k in pa.keys().chain(pb.keys()).collect::<BTreeSet<_>>() {
        if pa.get(k) != pb.get(k) {
            params_changed.push(json!({"param": k.1, "subckt": if k.0.is_empty() { Value::Null } else { json!(k.0) }, "before": pa.get(k), "after": pb.get(k)}));
        }
    }
    let mmap = |nl: &Netlist| -> BTreeMap<String, String> {
        nl.models
            .iter()
            .map(|m| {
                (
                    m.name.to_ascii_lowercase(),
                    format!("{} {}", m.mtype, m.params),
                )
            })
            .collect()
    };
    let (mda, mdb) = (mmap(na), mmap(nb));
    let mut models_changed = vec![];
    for k in mda.keys().chain(mdb.keys()).collect::<BTreeSet<_>>() {
        if mda.get(k) != mdb.get(k) {
            models_changed.push(json!({"model": k, "before": mda.get(k), "after": mdb.get(k)}));
        }
    }
    let ana: Vec<String> = na
        .analyses
        .iter()
        .map(|d| format!("{} {}", d.name, d.args))
        .collect();
    let anb: Vec<String> = nb
        .analyses
        .iter()
        .map(|d| format!("{} {}", d.name, d.args))
        .collect();
    let mut truncated = false;
    let m = ctx.max_rows;
    let identical = added.is_empty()
        && removed.is_empty()
        && changed.is_empty()
        && nets_added.is_empty()
        && nets_removed.is_empty()
        && nets_changed.is_empty()
        && params_changed.is_empty()
        && models_changed.is_empty()
        && ana == anb;
    let summary = json!({
        "identical": identical,
        "counts": {"elements_added": added.len(), "elements_removed": removed.len(), "elements_changed": changed.len(),
                   "nets_added": nets_added.len(), "nets_removed": nets_removed.len(), "nets_changed": nets_changed.len(),
                   "params_changed": params_changed.len(), "models_changed": models_changed.len()},
        "elements_added": cap(added, m, &mut truncated),
        "elements_removed": cap(removed, m, &mut truncated),
        "elements_changed": cap(changed, m, &mut truncated),
        "nets_added": cap(nets_added, m, &mut truncated),
        "nets_removed": cap(nets_removed, m, &mut truncated),
        "nets_changed": cap(nets_changed, m, &mut truncated),
        "params_changed": params_changed,
        "models_changed": cap(models_changed, m, &mut truncated),
        "analyses": if ana == anb { json!("unchanged") } else { json!({"before": ana, "after": anb}) },
    });
    Ok(OpResult {
        summary,
        outputs: vec![],
        truncated,
    })
}

/// One text replacement on a physical line.
struct Repl {
    line: usize,
    start: usize,
    end: usize,
    text: String,
}

fn phys(
    nl: &Netlist,
    stmt: usize,
    span: (usize, usize),
    what: &str,
) -> Result<(usize, usize, usize), FmtError> {
    nl.stmts[stmt].phys(span.0, span.1).ok_or_else(|| {
        FmtError::Unsupported(format!(
            "{what} spans a continuation line; edit the file by hand"
        ))
    })
}

fn edit(ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let _ = ctx;
    let l = load(path)?;
    let nl = &l.nl;
    let edits: Vec<Value> = match args.get("edits") {
        Some(Value::Array(a)) => a.clone(),
        _ if args.get("op").is_some() => vec![args.clone()],
        _ => {
            return Err(FmtError::Args(
                "pass `edits`: [{op: set_value|set_param|rename_net, ...}]".into(),
            ));
        }
    };
    if edits.is_empty() {
        return Err(FmtError::Args("`edits` is empty".into()));
    }
    let mut repls: Vec<Repl> = Vec::new();
    let mut applied: Vec<Value> = Vec::new();
    let mut checks_after: Vec<(String, Option<String>, Option<String>, String)> = Vec::new(); // (element, scope, param, value)
    for e in &edits {
        let op = e.get("op").and_then(Value::as_str).unwrap_or("");
        let sc = scope_arg(nl, e)?;
        match op {
            "set_value" => {
                let name = arg_str(e, "element")
                    .ok_or_else(|| FmtError::Args("set_value needs `element`".into()))?;
                let value = arg_str(e, "value")
                    .ok_or_else(|| FmtError::Args("set_value needs `value`".into()))?;
                if value.chars().any(char::is_whitespace)
                    && !value.starts_with(['{', '\'', '"'])
                    && !value.contains('(')
                {
                    return Err(FmtError::Args(
                        "a value with spaces must be wrapped in {…} or quotes".into(),
                    ));
                }
                let el = find_element(nl, name, &sc)?;
                let param = arg_str(e, "param");
                let before;
                match param {
                    Some(p) => {
                        if let Some(i) = el
                            .params
                            .iter()
                            .position(|(k, _)| k.eq_ignore_ascii_case(p))
                        {
                            let (line, s, en) =
                                phys(nl, el.stmt, el.param_spans[i], "the parameter")?;
                            before = Some(el.params[i].1.clone());
                            repls.push(Repl {
                                line,
                                start: s,
                                end: en,
                                text: value.into(),
                            });
                        } else {
                            // Append `p=value` after the last token of the statement.
                            let st = &nl.stmts[el.stmt];
                            let end = st.text.trim_end().len();
                            let (line, _, en) = phys(nl, el.stmt, (end, end), "the element")?;
                            before = None;
                            repls.push(Repl {
                                line,
                                start: en,
                                end: en,
                                text: format!(" {p}={value}"),
                            });
                        }
                    }
                    None => {
                        let span = el.value_span.ok_or_else(|| {
                            FmtError::Args(format!(
                                "{} has no value field; pass `param` to set a named parameter",
                                el.name
                            ))
                        })?;
                        let (line, s, en) = phys(nl, el.stmt, span, "the value")?;
                        before = el.value.clone();
                        repls.push(Repl {
                            line,
                            start: s,
                            end: en,
                            text: value.into(),
                        });
                    }
                }
                checks_after.push((
                    el.name.clone(),
                    el.scope.clone(),
                    param.map(str::to_string),
                    value.to_string(),
                ));
                applied.push(json!({"op": op, "element": el.name, "subckt": el.scope, "param": param, "before": before, "after": value, "line": el.line}));
            }
            "set_param" => {
                let name = arg_str(e, "name")
                    .ok_or_else(|| FmtError::Args("set_param needs `name`".into()))?;
                let value = arg_str(e, "value")
                    .ok_or_else(|| FmtError::Args("set_param needs `value`".into()))?;
                let hits: Vec<&parse::Param> = nl
                    .params
                    .iter()
                    .filter(|p| {
                        p.name.eq_ignore_ascii_case(name)
                            && (matches!(sc, Scope::All) || in_scope(&sc, &p.scope))
                    })
                    .collect();
                let p = match hits.as_slice() {
                    [] => {
                        return Err(FmtError::Args(format!(
                            ".param {name:?} not found in this scope"
                        )));
                    }
                    [p] => *p,
                    _ => *hits.last().expect("non-empty"), // SPICE: the last definition wins
                };
                let (line, s, en) = phys(nl, p.stmt, p.span, "the .param value")?;
                repls.push(Repl {
                    line,
                    start: s,
                    end: en,
                    text: value.into(),
                });
                applied.push(json!({"op": op, "param": p.name, "subckt": p.scope, "before": p.expr, "after": value, "line": p.line}));
            }
            "rename_net" => {
                let from = arg_str(e, "from")
                    .ok_or_else(|| FmtError::Args("rename_net needs `from`".into()))?;
                let to = arg_str(e, "to")
                    .ok_or_else(|| FmtError::Args("rename_net needs `to`".into()))?;
                if to
                    .chars()
                    .any(|c| c.is_whitespace() || "(){}=,;'\"".contains(c))
                {
                    return Err(FmtError::Args(format!("invalid net name {to:?}")));
                }
                let cf = canon(from);
                if cf == "0" {
                    return Err(FmtError::Args("ground (0/gnd) cannot be renamed".into()));
                }
                let global = nl.globals.iter().any(|g| canon(g) == cf);
                let sc_eff = if global { Scope::All } else { sc };
                let mut count = 0;
                for el in &nl.elements {
                    if !in_scope(&sc_eff, &el.scope) {
                        continue;
                    }
                    for (i, n) in el.nodes.iter().enumerate() {
                        if canon(n) == cf {
                            let (line, s, en) = phys(nl, el.stmt, el.node_spans[i], "a node")?;
                            repls.push(Repl {
                                line,
                                start: s,
                                end: en,
                                text: to.into(),
                            });
                            count += 1;
                        }
                    }
                }
                for sub in &nl.subckts {
                    if !in_scope(&sc_eff, &Some(sub.name.clone())) {
                        continue;
                    }
                    for (i, p) in sub.ports.iter().enumerate() {
                        if canon(p) == cf {
                            let (line, s, en) =
                                phys(nl, sub.stmt, sub.port_spans[i], "a subckt port")?;
                            repls.push(Repl {
                                line,
                                start: s,
                                end: en,
                                text: to.into(),
                            });
                            count += 1;
                        }
                    }
                }
                if count == 0 {
                    return Err(FmtError::Args(format!(
                        "net {from:?} not found in this scope"
                    )));
                }
                let merged = nl
                    .elements
                    .iter()
                    .filter(|el| in_scope(&sc_eff, &el.scope))
                    .any(|el| el.nodes.iter().any(|n| canon(n) == canon(to)));
                let mentions: Vec<usize> = nl
                    .analyses
                    .iter()
                    .chain(&nl.other_directives)
                    .filter(|d| d.args.to_ascii_lowercase().contains(&format!("({cf})")))
                    .map(|d| d.line)
                    .collect();
                applied.push(json!({"op": op, "from": from, "to": to, "pins_renamed": count, "merged_into_existing_net": merged,
                                    "directive_lines_still_using_old_name": mentions}));
            }
            o => {
                return Err(FmtError::Args(format!(
                    "unknown edit op {o:?}: use set_value, set_param or rename_net"
                )));
            }
        }
    }
    // Apply on physical lines, right to left.
    let mut lines: Vec<String> = l.text.split_inclusive('\n').map(str::to_string).collect();
    repls.sort_by_key(|r| std::cmp::Reverse((r.line, r.start)));
    for w in repls.windows(2) {
        if w[0].line == w[1].line && w[1].end > w[0].start {
            return Err(FmtError::Args("two edits overlap the same text".into()));
        }
    }
    for r in &repls {
        let ln = &mut lines[r.line];
        ln.replace_range(r.start..r.end, &r.text);
    }
    let text: String = lines.concat();
    let target = formats::edit_target(path, args);
    let bytes = parse::encode(&text, l.enc).map_err(FmtError::Args)?;
    // Re-parse before writing to confirm the edits landed.
    let after = parse::parse(&text);
    for (name, scope, param, value) in &checks_after {
        let el = after
            .elements
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(name) && &e.scope == scope)
            .ok_or_else(|| FmtError::Other(format!("{name} vanished after the edit")))?;
        let got = match param {
            Some(p) => el
                .params
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(p))
                .map(|(_, v)| v.clone()),
            None => el.value.clone(),
        };
        if got.as_deref() != Some(value.as_str()) {
            return Err(FmtError::Other(format!(
                "edit of {name} did not re-parse as {value:?} (got {got:?}); file not written"
            )));
        }
    }
    std::fs::write(&target, bytes)?;
    Ok(OpResult {
        summary: json!({"written": target, "edits": applied, "elements_after": after.elements.len(), "warnings_after": after.warnings}),
        outputs: vec![Output::file(&target)],
        truncated: false,
    })
}

fn schema(op: Op) -> Value {
    match op {
        Op::Inspect => {
            json!({"type": "object", "properties": {}, "description": "No arguments. Returns element counts by type, subcircuits, models, .param, includes, analyses, nets, floating nodes, missing models/subcircuits."})
        }
        Op::Query => json!({"type": "object", "properties": {
            "net": {"type": "string", "description": "List the element pins on this net (case-insensitive; gnd = 0)."},
            "element": {"type": "string", "description": "List the nets on each terminal of this element."},
            "subckt": {"type": "string", "description": "Scope: a subcircuit name; omit for the top level; \"*\" for every scope. With no net/element it lists the subcircuit's contents."},
            "what": {"type": "string", "enum": ["elements", "nets", "models", "params"], "description": "Table to list when neither net nor element is given (default elements)."},
            "type": {"type": ["string", "array"], "items": {"type": "string"}, "description": "Filter elements by type letter(s): R, C, L, D, Q, M, V, I, X, …"},
            "model": {"type": "string", "description": "Filter elements by model or subcircuit name."},
            "all_scopes": {"type": "boolean", "description": "List elements of every scope (same as subckt: \"*\")."}
        }}),
        Op::Render => json!({"type": "object", "properties": {
            "subckt": {"type": "string", "description": "Draw this subcircuit's internal graph instead of the top level."},
            "rails": {"type": "array", "items": {"type": "string"}, "description": "Extra nets to draw as per-pin tags instead of hubs (ground and nets with many pins are tags already)."},
            "max_elements": {"type": "integer", "default": 300, "description": "Refuse to lay out more elements than this."},
            "width": {"type": "integer", "default": 1600, "description": "PNG width in pixels."}
        }}),
        Op::Convert => json!({"type": "object", "properties": {
            "table": {"type": "string", "enum": ["elements", "nets", "models"], "default": "elements", "description": "For csv: which table to write."}
        }}),
        Op::Diff => {
            json!({"type": "object", "properties": {}, "description": "Compares elements (by subckt + name: value, model, nodes, params), nets (pin membership), .param values, models and analyses."})
        }
        Op::Edit => json!({"type": "object", "required": ["edits"], "properties": {
            "edits": {"type": "array", "description": "Applied together to a copy; the result is re-parsed and checked before writing.", "items": {"type": "object", "required": ["op"], "properties": {
                "op": {"type": "string", "enum": ["set_value", "set_param", "rename_net"]},
                "element": {"type": "string", "description": "set_value: element name (R1, XU1, M3)."},
                "param": {"type": "string", "description": "set_value: change this named instance parameter (W, L, m, Rser) instead of the main value; added if absent."},
                "value": {"type": "string", "description": "set_value/set_param: new text, e.g. \"4.7k\", \"{2*rval}\", \"PULSE(0 5 0 1n 1n 5u 10u)\"."},
                "name": {"type": "string", "description": "set_param: the .param name."},
                "from": {"type": "string", "description": "rename_net: current net name."},
                "to": {"type": "string", "description": "rename_net: new net name (renaming onto an existing net merges them; reported)."},
                "subckt": {"type": "string", "description": "Scope of the edit; omit for the top level."}
            }}},
            "out": {"type": "string", "description": "Output path; default <stem>.edited.<ext> next to the input."},
            "in_place": {"type": "boolean", "description": "Overwrite the input instead (default false)."}
        }}),
    }
}

impl Format for SpiceNetlistFormat {
    fn info(&self) -> &'static FormatInfo {
        &INFO
    }
    fn sniff(&self, _path: &Path, head: &[u8]) -> u8 {
        let (text, _) = parse::decode(head);
        sniff_text(&text)
    }
    fn args_schema(&self, op: Op) -> Value {
        schema(op)
    }
    fn inspect(&self, ctx: &Ctx, path: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        inspect(ctx, path)
    }
    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        query(ctx, path, args)
    }
    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        render(ctx, path, args)
    }
    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        convert(ctx, path, to, args)
    }
    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, _args: &Value) -> Result<OpResult, FmtError> {
        diff(ctx, a, b)
    }
    fn edit(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        edit(ctx, path, args)
    }
}
