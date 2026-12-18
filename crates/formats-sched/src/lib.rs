//! Project schedule formats: Microsoft Project MSPDI XML, MPX and MPP, Primavera P6 XER and PMXML.
//!
//! Every format parses into one schedule model (calendars, WBS, activities, relationships, resources),
//! runs its own CPM pass (total/free float, critical and longest path) and DCMA-14 style checks, renders
//! Gantt charts, converts to CSV / JSON / MSPDI / XER, diffs two versions and edits MSPDI and XER copies.

mod cpm;
mod gantt;
mod model;
mod mpxjr;
mod mspdi;
mod pmxml;
mod xer;

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::NaiveDate;
use formats::{Ctx, FmtError, Format, FormatInfo, Op, OpResult, Output, Registry};
use regex::Regex;
use serde_json::{Value, json};

use model::{Kind, RelKind, Schedule, fmt_date, jdate, round2};

const FAMILY: &str = "schedule";
const CONVERT: &[&str] = &["csv", "json", "mspdi", "xer", "svg", "png"];
const ALL_OPS: &[Op] = &[
    Op::Inspect,
    Op::Query,
    Op::Render,
    Op::Convert,
    Op::Diff,
    Op::Edit,
];
const READ_OPS: &[Op] = &[Op::Inspect, Op::Query, Op::Render, Op::Convert, Op::Diff];

static MSPDI: FormatInfo = FormatInfo {
    id: "mspdi",
    name: "Microsoft Project XML (MSPDI)",
    family: FAMILY,
    extensions: &["xml"],
    used_for: "MS Project schedules saved as XML: tasks, WBS, links, calendars, baselines; CPM float, DCMA checks, Gantt, diff, edit",
    ops: ALL_OPS,
    convert_to: CONVERT,
};
static MPX: FormatInfo = FormatInfo {
    id: "mpx",
    name: "Microsoft Project Exchange (MPX)",
    family: FAMILY,
    extensions: &["mpx"],
    used_for: "legacy MS Project / third-party schedule exchange text; read, CPM, Gantt, convert to MSPDI/XER",
    ops: READ_OPS,
    convert_to: CONVERT,
};
static MPP: FormatInfo = FormatInfo {
    id: "mpp",
    name: "Microsoft Project binary (MPP)",
    family: FAMILY,
    extensions: &["mpp"],
    used_for: "native MS Project 98-365 files (read-only); CPM, DCMA checks, Gantt, convert to MSPDI/XER for editing",
    ops: READ_OPS,
    convert_to: CONVERT,
};
static XER: FormatInfo = FormatInfo {
    id: "xer",
    name: "Primavera P6 XER",
    family: FAMILY,
    extensions: &["xer"],
    used_for: "Oracle Primavera P6 exports: activities, WBS, logic, calendars, resources; CPM float, DCMA checks, Gantt, diff, edit",
    ops: ALL_OPS,
    convert_to: CONVERT,
};
static PMXML: FormatInfo = FormatInfo {
    id: "pmxml",
    name: "Primavera P6 XML (PMXML)",
    family: FAMILY,
    extensions: &["xml", "pmxml"],
    used_for: "Oracle Primavera P6 XML exports (APIBusinessObjects); CPM float, DCMA checks, Gantt, diff, convert to XER/MSPDI",
    ops: READ_OPS,
    convert_to: CONVERT,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Src {
    Mspdi,
    Mpx,
    Mpp,
    Xer,
    Pmxml,
}

struct Sched {
    src: Src,
}

/// Register the schedule formats (MSPDI, MPX, MPP, XER, PMXML).
pub fn register(reg: &mut Registry) {
    for src in [Src::Mspdi, Src::Mpx, Src::Mpp, Src::Xer, Src::Pmxml] {
        reg.add(Box::new(Sched { src }));
    }
}

const MAX_BYTES: u64 = 1 << 30;

fn load_any(path: &Path, args: &Value) -> Result<Schedule, FmtError> {
    let head = formats::read_head(path)?;
    let src = sniff_src(path, &head).ok_or_else(|| {
        FmtError::Unsupported(format!(
            "{} is not a recognised schedule file",
            path.display()
        ))
    })?;
    load(src, path, args)
}

fn sniff_src(path: &Path, head: &[u8]) -> Option<Src> {
    [Src::Xer, Src::Mpx, Src::Mspdi, Src::Pmxml, Src::Mpp]
        .into_iter()
        .max_by_key(|s| Sched { src: *s }.sniff(path, head))
        .filter(|s| Sched { src: *s }.sniff(path, head) > 0)
}

fn load(src: Src, path: &Path, args: &Value) -> Result<Schedule, FmtError> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_BYTES {
        return Err(FmtError::TooLarge(format!(
            "{len} bytes; schedule files above 1 GiB are not loaded"
        )));
    }
    let project = args.get("project").and_then(Value::as_str);
    let mut s = match src {
        Src::Mspdi => mspdi::read(&String::from_utf8_lossy(&std::fs::read(path)?)),
        Src::Pmxml => pmxml::read(&String::from_utf8_lossy(&std::fs::read(path)?), project),
        Src::Xer => xer::read(&std::fs::read(path)?, project),
        Src::Mpx => mpxjr::read(path, false),
        Src::Mpp => mpxjr::read(path, true),
    }?;
    s.index_resources();
    Ok(s)
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("schedule")
        .to_string()
}

fn arg_f64(a: &Value, k: &str) -> Option<f64> {
    a.get(k).and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })
}

fn arg_str<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn arg_date(a: &Value, k: &str) -> Result<Option<NaiveDate>, FmtError> {
    match arg_str(a, k) {
        None => Ok(None),
        Some(s) => model::parse_dt(s)
            .map(|d| Some(d.date()))
            .ok_or_else(|| FmtError::Args(format!("{k}: expected YYYY-MM-DD, got {s:?}"))),
    }
}

fn today(a: &Value) -> Result<Option<NaiveDate>, FmtError> {
    if a.get("today") == Some(&Value::Bool(false)) {
        return Ok(None);
    }
    Ok(Some(
        arg_date(a, "today")?.unwrap_or_else(|| chrono::Local::now().date_naive()),
    ))
}

// ---------------- inspect ----------------

fn wbs_tree(s: &Schedule, c: &cpm::Cpm, budget: &mut usize) -> Value {
    let ids: HashSet<&str> = s.wbs.iter().map(|w| w.id.as_str()).collect();
    let mut count: HashMap<&str, usize> = HashMap::new();
    let mut crit: HashMap<&str, usize> = HashMap::new();
    for (i, a) in s.activities.iter().enumerate() {
        if let Some(w) = a.wbs.as_deref() {
            *count.entry(w).or_default() += 1;
            if c.is_critical(i) {
                *crit.entry(w).or_default() += 1;
            }
        }
    }
    fn node(
        s: &Schedule,
        parent: Option<&str>,
        ids: &HashSet<&str>,
        count: &HashMap<&str, usize>,
        crit: &HashMap<&str, usize>,
        budget: &mut usize,
        depth: usize,
    ) -> Vec<Value> {
        let mut out = Vec::new();
        for w in s
            .wbs
            .iter()
            .filter(|w| w.parent.as_deref().filter(|p| ids.contains(p)) == parent)
        {
            if *budget == 0 {
                out.push(json!({"truncated": true}));
                break;
            }
            *budget -= 1;
            let kids = if depth < 30 {
                node(s, Some(w.id.as_str()), ids, count, crit, budget, depth + 1)
            } else {
                Vec::new()
            };
            let mut v = json!({"code": w.code, "name": w.name, "activities": count.get(w.id.as_str()).copied().unwrap_or(0)});
            if let Some(n) = crit.get(w.id.as_str()) {
                v["critical"] = json!(n);
            }
            if !kids.is_empty() {
                v["children"] = Value::Array(kids);
            }
            out.push(v);
        }
        out
    }
    Value::Array(node(s, None, &ids, &count, &crit, budget, 0))
}

fn act_ids(s: &Schedule, v: &[usize], cap: usize) -> Value {
    Value::Array(
        v.iter()
            .take(cap)
            .map(|&i| Value::String(cpm::label(s, i)))
            .collect(),
    )
}

fn inspect_summary(s: &Schedule, c: &cpm::Cpm, args: &Value) -> (Value, bool) {
    let mut kinds: HashMap<&str, usize> = HashMap::new();
    let mut status: HashMap<&str, usize> = HashMap::new();
    for a in &s.activities {
        *kinds
            .entry(match a.kind {
                Kind::Task => "task",
                Kind::Milestone => "milestone",
                Kind::Loe => "level_of_effort",
                Kind::Summary => "wbs_summary",
            })
            .or_default() += 1;
        *status.entry(a.status()).or_default() += 1;
    }
    let mut rel_types: HashMap<&str, usize> = HashMap::new();
    for r in &s.relations {
        *rel_types.entry(r.kind.label()).or_default() += 1;
    }
    let constraints = s
        .activities
        .iter()
        .filter(|a| a.constraint.is_some_and(|(k, _)| k != model::CKind::Asap))
        .count();
    let mut budget = 300usize;
    let tree = wbs_tree(s, c, &mut budget);
    let hf = arg_f64(args, "high_float_days").unwrap_or(44.0);
    let hd = arg_f64(args, "high_duration_days").unwrap_or(44.0);
    let crit_path: Vec<Value> = c
        .critical
        .iter()
        .take(60)
        .map(|&i| {
            let a = &s.activities[i];
            json!({"id": cpm::label(s, i), "name": a.name, "start": jdate(a.start), "finish": jdate(a.finish), "duration_days": round2(a.duration)})
        })
        .collect();
    let file_finish = s
        .project
        .finish
        .or_else(|| s.activities.iter().filter_map(|a| a.finish).max());
    let cals: Vec<Value> = s.calendars.iter().take(20).map(|c| c.to_json()).collect();
    let summary = json!({
        "format": s.format,
        "project": {
            "id": s.project.id, "name": s.project.name,
            "start": jdate(s.project.start), "finish": jdate(file_finish),
            "data_date": c.data_date.map(|d| d.to_string()),
            "hours_per_day": s.hours_per_day(),
            "default_calendar": s.default_calendar().name,
        },
        "counts": {
            "activities": s.activities.len(), "by_type": kinds, "by_status": status,
            "wbs_nodes": s.wbs.len(), "relationships": s.relations.len(), "relationship_types": rel_types,
            "calendars": s.calendars.len(), "resources": s.resources.len(), "assignments": s.assignments.len(),
            "constrained_activities": constraints,
            "with_baseline": s.activities.iter().filter(|a| a.baseline_start.is_some()).count(),
        },
        "calendars": cals,
        "wbs_tree": tree,
        "cpm": {
            "calendar": c.calendar,
            "computed_finish": c.finish.map(|d| d.to_string()),
            "file_finish": jdate(file_finish),
            "critical_count": c.critical.len(),
            "critical_path": crit_path,
            "longest_path": act_ids(s, &c.longest_path, 100),
            "longest_path_length": c.longest_path.len(),
            "excluded_from_network": c.excluded.len(),
            "logic_loops": act_ids(s, &c.cycles, 50),
            "stored_float_crosscheck": c.crosscheck,
        },
        "quality": cpm::quality(s, c, hf, hd),
        "warnings": s.warnings,
    });
    (summary, budget == 0 || c.critical.len() > 60)
}

// ---------------- query ----------------

const ROW_HEADERS: [&str; 18] = [
    "id",
    "uid",
    "name",
    "wbs",
    "type",
    "status",
    "start",
    "finish",
    "duration_days",
    "percent_complete",
    "total_float_days",
    "free_float_days",
    "critical",
    "baseline_start",
    "baseline_finish",
    "constraint",
    "constraint_date",
    "resources",
];

fn row(s: &Schedule, c: &cpm::Cpm, i: usize) -> Vec<String> {
    let a = &s.activities[i];
    let node = c.nodes.get(i).and_then(|n| n.as_ref());
    vec![
        a.code.clone(),
        a.uid.clone(),
        a.name.clone(),
        a.wbs.as_deref().map(|w| s.wbs_path(w)).unwrap_or_default(),
        match a.kind {
            Kind::Task => "task",
            Kind::Milestone => "milestone",
            Kind::Loe => "level_of_effort",
            Kind::Summary => "wbs_summary",
        }
        .into(),
        a.status().into(),
        model::fmt_dt(a.start),
        model::fmt_dt(a.finish),
        format!("{}", round2(a.duration)),
        format!("{}", round2(a.pct)),
        node.and_then(|n| n.tf)
            .map(|v| v.to_string())
            .unwrap_or_default(),
        node.and_then(|n| n.ff)
            .map(|v| v.to_string())
            .unwrap_or_default(),
        if node.is_some_and(|n| n.critical) {
            "true"
        } else {
            "false"
        }
        .into(),
        fmt_date(a.baseline_start),
        fmt_date(a.baseline_finish),
        a.constraint
            .map(|(k, _)| k.label().to_string())
            .unwrap_or_default(),
        fmt_date(a.constraint.and_then(|(_, d)| d)),
        s.resources_of(&a.uid).join("; "),
    ]
}

fn row_json(headers: &[String], r: &[String]) -> Value {
    let mut m = serde_json::Map::new();
    for (h, v) in headers.iter().zip(r) {
        let val = match h.as_str() {
            "duration_days" | "percent_complete" | "total_float_days" | "free_float_days"
            | "level" => v.parse::<f64>().map(|x| json!(x)).unwrap_or(Value::Null),
            "critical" => json!(v == "true"),
            _ if v.is_empty() => continue,
            _ => json!(v),
        };
        m.insert(h.clone(), val);
    }
    Value::Object(m)
}

fn select(s: &Schedule, c: &cpm::Cpm, a: &Value) -> Result<Vec<usize>, FmtError> {
    let wbs = arg_str(a, "wbs").map(|w| s.wbs_subtree(w));
    if let (Some(w), Some(key)) = (&wbs, arg_str(a, "wbs"))
        && w.is_empty()
    {
        return Err(FmtError::Args(format!(
            "wbs {key:?} matches no WBS node (use an id, code, name or dotted code path)"
        )));
    }
    let name = arg_str(a, "name").map(|n| n.to_lowercase());
    let re = match arg_str(a, "regex") {
        Some(r) => Some(Regex::new(r).map_err(|e| FmtError::Args(format!("regex: {e}")))?),
        None => None,
    };
    let from = arg_date(a, "from")?;
    let to = arg_date(a, "to")?;
    let critical = a.get("critical").and_then(Value::as_bool);
    let float_max = arg_f64(a, "float_max");
    let resource = arg_str(a, "resource").map(|r| r.to_lowercase());
    let status = arg_str(a, "status");
    let milestone = a.get("milestone").and_then(Value::as_bool);
    let mut out = Vec::new();
    for (i, act) in s.activities.iter().enumerate() {
        if let Some(w) = &wbs
            && !act.wbs.as_ref().is_some_and(|x| w.contains(x))
        {
            continue;
        }
        if let Some(n) = &name
            && !act.name.to_lowercase().contains(n)
            && !act.code.to_lowercase().contains(n)
        {
            continue;
        }
        if let Some(r) = &re
            && !r.is_match(&act.name)
            && !r.is_match(&act.code)
        {
            continue;
        }
        if from.is_some() || to.is_some() {
            let Some((st, fi)) = gantt::span(s, c, i) else {
                continue;
            };
            if from.is_some_and(|f| fi < f) || to.is_some_and(|t| st > t) {
                continue;
            }
        }
        if let Some(cr) = critical
            && c.is_critical(i) != cr
        {
            continue;
        }
        if let Some(fm) = float_max
            && !c.tf(i).is_some_and(|t| t <= fm)
        {
            continue;
        }
        if let Some(r) = &resource
            && !s
                .resources_of(&act.uid)
                .iter()
                .any(|x| x.to_lowercase().contains(r))
        {
            continue;
        }
        if let Some(st) = status
            && act.status() != st
        {
            continue;
        }
        if let Some(m) = milestone
            && act.is_milestone() != m
        {
            continue;
        }
        out.push(i);
    }
    Ok(out)
}

// ---------------- render ----------------

fn render_gantt(
    ctx: &Ctx,
    s: &Schedule,
    c: &cpm::Cpm,
    sel: &HashSet<usize>,
    opts: gantt::Opts,
    name: &str,
    role: Option<&str>,
) -> Result<Vec<Output>, FmtError> {
    let rows = gantt::rows(s, c, sel);
    let svg = gantt::svg(s, c, &rows, &opts);
    let svg_path = ctx.out_path(name, "svg");
    std::fs::write(&svg_path, &svg)?;
    let png_path = ctx.out_path(name, "png");
    formats::render::svg_to_png(&svg, &png_path, opts.width)?;
    let mut png = Output::file(png_path);
    let mut sv = Output::file(svg_path);
    if let Some(r) = role {
        png = png.with_role(r);
        sv = sv.with_role(format!("{r}-svg"));
    }
    Ok(vec![png, sv])
}

fn gantt_opts(s: &Schedule, a: &Value, n: usize) -> Result<gantt::Opts, FmtError> {
    let from = arg_date(a, "from")?;
    let to = arg_date(a, "to")?;
    Ok(gantt::Opts {
        width: arg_f64(a, "width")
            .map(|w| w.clamp(900.0, 6000.0) as u32)
            .unwrap_or(1600),
        title: arg_str(a, "title").map(String::from).unwrap_or_else(|| {
            if s.project.name.is_empty() {
                "Schedule".into()
            } else {
                s.project.name.clone()
            }
        }),
        range: from.zip(to),
        today: today(a)?,
        arrows: a.get("arrows").and_then(Value::as_bool).unwrap_or(n <= 150),
        max_rows: arg_f64(a, "max_rows")
            .map(|m| m.clamp(5.0, 2000.0) as usize)
            .unwrap_or(250),
        highlight: HashMap::new(),
    })
}

// ---------------- convert ----------------

fn csv_outputs(ctx: &Ctx, s: &Schedule, c: &cpm::Cpm, name: &str) -> Result<Vec<Output>, FmtError> {
    let headers: Vec<String> = ROW_HEADERS.iter().map(|h| h.to_string()).collect();
    let rows: Vec<Vec<String>> = (0..s.activities.len()).map(|i| row(s, c, i)).collect();
    let p = ctx.out_path(&format!("{name}.activities"), "csv");
    formats::table::write_csv(&headers, &rows, &p)?;
    let idx = s.activity_index();
    let rh: Vec<String> = [
        "pred_id",
        "pred_uid",
        "pred_name",
        "succ_id",
        "succ_uid",
        "succ_name",
        "type",
        "lag_days",
    ]
    .iter()
    .map(|h| h.to_string())
    .collect();
    let rr: Vec<Vec<String>> = s
        .relations
        .iter()
        .map(|r| {
            let p = idx.get(r.pred.as_str()).map(|&i| &s.activities[i]);
            let q = idx.get(r.succ.as_str()).map(|&i| &s.activities[i]);
            vec![
                p.map(|a| a.code.clone()).unwrap_or_default(),
                r.pred.clone(),
                p.map(|a| a.name.clone()).unwrap_or_default(),
                q.map(|a| a.code.clone()).unwrap_or_default(),
                r.succ.clone(),
                q.map(|a| a.name.clone()).unwrap_or_default(),
                r.kind.label().into(),
                round2(r.lag).to_string(),
            ]
        })
        .collect();
    let p2 = ctx.out_path(&format!("{name}.relationships"), "csv");
    formats::table::write_csv(&rh, &rr, &p2)?;
    Ok(vec![
        Output::file(p).with_role("activities"),
        Output::file(p2).with_role("relationships"),
    ])
}

fn json_dump(s: &Schedule, c: &cpm::Cpm) -> Value {
    let headers: Vec<String> = ROW_HEADERS.iter().map(|h| h.to_string()).collect();
    json!({
        "format": s.format,
        "project": {"id": s.project.id, "name": s.project.name, "start": model::fmt_dt(s.project.start), "finish": model::fmt_dt(s.project.finish),
                    "status_date": model::fmt_dt(s.project.status_date), "hours_per_day": s.hours_per_day(), "calendar": s.project.calendar},
        "calendars": s.calendars.iter().map(|c| c.to_json()).collect::<Vec<_>>(),
        "wbs": s.wbs.iter().map(|w| json!({"id": w.id, "parent": w.parent, "code": w.code, "name": w.name})).collect::<Vec<_>>(),
        "activities": (0..s.activities.len()).map(|i| {
            let mut v = row_json(&headers, &row(s, c, i));
            if let Some(n) = c.nodes[i].as_ref() {
                v["early_start"] = json!(n.early_start.map(|d| d.to_string()));
                v["early_finish"] = json!(n.early_finish.map(|d| d.to_string()));
                v["late_start"] = json!(n.late_start.map(|d| d.to_string()));
                v["late_finish"] = json!(n.late_finish.map(|d| d.to_string()));
            }
            v
        }).collect::<Vec<_>>(),
        "relationships": s.relations.iter().map(|r| json!({"pred": r.pred, "succ": r.succ, "type": r.kind.label(), "lag_days": round2(r.lag)})).collect::<Vec<_>>(),
        "resources": s.resources.iter().map(|r| json!({"id": r.id, "name": r.name, "type": r.kind})).collect::<Vec<_>>(),
        "assignments": s.assignments.iter().map(|a| json!({"activity": a.activity, "resource": a.resource, "units": a.units})).collect::<Vec<_>>(),
    })
}

// ---------------- diff ----------------

fn match_key(a: &model::Activity, mode: &str) -> String {
    match mode {
        "uid" => a.uid.clone(),
        "name" => a.name.clone(),
        _ => {
            if a.code.is_empty() {
                a.uid.clone()
            } else {
                a.code.clone()
            }
        }
    }
}

fn diff_impl(ctx: &Ctx, pa: &Path, pb: &Path, args: &Value) -> Result<OpResult, FmtError> {
    let sa = load_any(pa, args)?;
    let sb = load_any(pb, args)?;
    ctx.check_deadline()?;
    let ca = cpm::run(&sa);
    let cb = cpm::run(&sb);
    let ms = |f: &str| matches!(f, "mspdi" | "mpx" | "mpp");
    let mode = match arg_str(args, "match").unwrap_or("auto") {
        "auto" => {
            if ms(sa.format) && ms(sb.format) {
                "uid"
            } else if !ms(sa.format) && !ms(sb.format) {
                "code"
            } else {
                "name"
            }
        }
        m @ ("uid" | "code" | "name") => m,
        m => {
            return Err(FmtError::Args(format!(
                "match must be auto|uid|code|name, got {m:?}"
            )));
        }
    };
    let ka: HashMap<String, usize> = sa
        .activities
        .iter()
        .enumerate()
        .map(|(i, a)| (match_key(a, mode), i))
        .collect();
    let kb: HashMap<String, usize> = sb
        .activities
        .iter()
        .enumerate()
        .map(|(i, a)| (match_key(a, mode), i))
        .collect();
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();
    let mut erosion = Vec::new();
    let mut float_changed = 0usize;
    let mut cp_in = Vec::new();
    let mut cp_out = Vec::new();
    let mut hl_a: HashMap<String, &'static str> = HashMap::new();
    let mut hl_b: HashMap<String, &'static str> = HashMap::new();
    let mut slip_sum = 0i64;
    let thresh = arg_f64(args, "float_erosion_days").unwrap_or(0.5);
    let mut keys_b: Vec<&String> = kb.keys().collect();
    keys_b.sort();
    for k in keys_b {
        let j = kb[k];
        let b = &sb.activities[j];
        let Some(&i) = ka.get(k) else {
            added.push(json!({"id": cpm::label(&sb, j), "name": b.name, "start": jdate(b.start), "finish": jdate(b.finish)}));
            hl_b.insert(b.uid.clone(), "added");
            continue;
        };
        let a = &sa.activities[i];
        let mut ch = serde_json::Map::new();
        let (spa, spb) = (gantt::span(&sa, &ca, i), gantt::span(&sb, &cb, j));
        if let (Some((s1, f1)), Some((s2, f2))) = (spa, spb) {
            let ds = (s2 - s1).num_days();
            let df = (f2 - f1).num_days();
            if ds != 0 {
                ch.insert("start".into(), json!({"from": s1.to_string(), "to": s2.to_string(), "days": ds, "direction": if ds > 0 { "slipped" } else { "advanced" }}));
            }
            if df != 0 {
                ch.insert("finish".into(), json!({"from": f1.to_string(), "to": f2.to_string(), "days": df, "direction": if df > 0 { "slipped" } else { "advanced" }}));
                slip_sum += df;
            }
        }
        if (a.duration - b.duration).abs() > 0.01 {
            ch.insert("duration_days".into(), json!({"from": round2(a.duration), "to": round2(b.duration), "delta": round2(b.duration - a.duration)}));
        }
        if (a.pct - b.pct).abs() > 0.01 {
            ch.insert(
                "percent_complete".into(),
                json!({"from": round2(a.pct), "to": round2(b.pct)}),
            );
        }
        if a.name != b.name && mode != "name" {
            ch.insert("name".into(), json!({"from": a.name, "to": b.name}));
        }
        let wa = a.wbs.as_deref().map(|w| sa.wbs_path(w)).unwrap_or_default();
        let wb = b.wbs.as_deref().map(|w| sb.wbs_path(w)).unwrap_or_default();
        if wa != wb {
            ch.insert("wbs".into(), json!({"from": wa, "to": wb}));
        }
        // Float moves when anything upstream or the project end moves; it is reported with the activity's own
        // changes, but an activity whose only change is float counts under float_changed, not changed.
        let own_change = !ch.is_empty();
        let (ta, tb) = (ca.tf(i), cb.tf(j));
        if let (Some(x), Some(y)) = (ta, tb) {
            if (y - x).abs() > 0.01 {
                ch.insert("total_float_days".into(), json!({"from": x, "to": y}));
                float_changed += 1;
            }
            if x - y > thresh {
                erosion.push((x - y, json!({"id": cpm::label(&sb, j), "name": b.name, "float_from": x, "float_to": y, "eroded_days": round2(x - y)})));
            }
        }
        match (ca.is_critical(i), cb.is_critical(j)) {
            (false, true) => cp_in.push(Value::String(cpm::label(&sb, j))),
            (true, false) => cp_out.push(Value::String(cpm::label(&sb, j))),
            _ => {}
        }
        if own_change {
            hl_a.insert(a.uid.clone(), "changed");
            hl_b.insert(b.uid.clone(), "changed");
            let mut v = json!({"id": cpm::label(&sb, j), "name": b.name});
            v["changes"] = Value::Object(ch);
            changed.push(v);
        }
    }
    let mut keys_a: Vec<&String> = ka.keys().collect();
    keys_a.sort();
    for k in keys_a {
        if !kb.contains_key(k) {
            let i = ka[k];
            let a = &sa.activities[i];
            removed.push(json!({"id": cpm::label(&sa, i), "name": a.name, "start": jdate(a.start), "finish": jdate(a.finish)}));
            hl_a.insert(a.uid.clone(), "removed");
        }
    }
    let rel_set = |s: &Schedule| -> HashMap<(String, String, &'static str), f64> {
        let idx = s.activity_index();
        s.relations
            .iter()
            .filter_map(|r| {
                let p = &s.activities[*idx.get(r.pred.as_str())?];
                let q = &s.activities[*idx.get(r.succ.as_str())?];
                Some((
                    (match_key(p, mode), match_key(q, mode), r.kind.label()),
                    r.lag,
                ))
            })
            .collect()
    };
    let (ra, rb) = (rel_set(&sa), rel_set(&sb));
    let fmt_rel = |k: &(String, String, &str)| format!("{} -> {} {}", k.0, k.1, k.2);
    let mut rel_added: Vec<String> = rb
        .keys()
        .filter(|k| !ra.contains_key(*k))
        .map(fmt_rel)
        .collect();
    let mut rel_removed: Vec<String> = ra
        .keys()
        .filter(|k| !rb.contains_key(*k))
        .map(fmt_rel)
        .collect();
    let mut lag_changed: Vec<Value> = ra
        .iter()
        .filter_map(|(k, la)| rb.get(k).filter(|lb| (*lb - la).abs() > 0.01).map(|lb| json!({"relationship": fmt_rel(k), "lag_from": round2(*la), "lag_to": round2(*lb)})))
        .collect();
    rel_added.sort();
    rel_removed.sort();
    lag_changed.sort_by_key(|v| v["relationship"].as_str().unwrap_or("").to_string());
    erosion.sort_by(|a, b| b.0.total_cmp(&a.0));
    let cap = ctx.max_rows;
    let truncated = added.len() > cap
        || removed.len() > cap
        || changed.len() > cap
        || rel_added.len() > cap
        || rel_removed.len() > cap;
    let counts = json!({
        "activities_added": added.len(), "activities_removed": removed.len(), "activities_changed": changed.len(),
        "relationships_added": rel_added.len(), "relationships_removed": rel_removed.len(), "lags_changed": lag_changed.len(),
        "entered_critical": cp_in.len(), "left_critical": cp_out.len(), "float_eroded": erosion.len(), "float_changed": float_changed,
        "finish_slip_days_total": slip_sum,
    });
    let fa = sa
        .project
        .finish
        .or_else(|| sa.activities.iter().filter_map(|a| a.finish).max())
        .map(|d| d.date());
    let fb = sb
        .project
        .finish
        .or_else(|| sb.activities.iter().filter_map(|a| a.finish).max())
        .map(|d| d.date());
    let mut summary = json!({
        "match_by": mode,
        "before": {"file": pa.display().to_string(), "format": sa.format, "activities": sa.activities.len(), "finish": fa.map(|d| d.to_string()), "computed_finish": ca.finish.map(|d| d.to_string()), "critical": ca.critical.len()},
        "after": {"file": pb.display().to_string(), "format": sb.format, "activities": sb.activities.len(), "finish": fb.map(|d| d.to_string()), "computed_finish": cb.finish.map(|d| d.to_string()), "critical": cb.critical.len()},
        "project_finish_change_days": fa.zip(fb).map(|(a, b)| (b - a).num_days()),
        "computed_finish_change_days": ca.finish.zip(cb.finish).map(|(a, b)| (b - a).num_days()),
        "counts": counts,
        "added": added.into_iter().take(cap).collect::<Vec<_>>(),
        "removed": removed.into_iter().take(cap).collect::<Vec<_>>(),
        "changed": changed.into_iter().take(cap).collect::<Vec<_>>(),
        "relationships_added": rel_added.into_iter().take(cap).collect::<Vec<_>>(),
        "relationships_removed": rel_removed.into_iter().take(cap).collect::<Vec<_>>(),
        "lag_changes": lag_changed.into_iter().take(cap).collect::<Vec<_>>(),
        "critical_path": {"entered": cp_in, "left": cp_out},
        "float_erosion": erosion.into_iter().take(cap).map(|x| x.1).collect::<Vec<_>>(),
    });
    let mut outputs = Vec::new();
    if args.get("render").and_then(Value::as_bool) != Some(false) {
        ctx.check_deadline()?;
        let max_rows = arg_f64(args, "max_rows").map(|m| m as usize).unwrap_or(250);
        let all_a: HashSet<usize> = (0..sa.activities.len()).collect();
        let all_b: HashSet<usize> = (0..sb.activities.len()).collect();
        // Big schedules: show only what changed so the images stay legible.
        let only_changed = sa.activities.len().max(sb.activities.len()) > max_rows;
        let sel_a: HashSet<usize> = if only_changed {
            all_a
                .into_iter()
                .filter(|&i| hl_a.contains_key(&sa.activities[i].uid))
                .collect()
        } else {
            all_a
        };
        let sel_b: HashSet<usize> = if only_changed {
            all_b
                .into_iter()
                .filter(|&i| hl_b.contains_key(&sb.activities[i].uid))
                .collect()
        } else {
            all_b
        };
        let range = match (
            gantt::range_of(&sa, &ca, &sel_a),
            gantt::range_of(&sb, &cb, &sel_b),
        ) {
            (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
            (a, b) => a.or(b),
        };
        let mut oa = gantt_opts(&sa, args, sel_a.len())?;
        oa.range = range;
        oa.title = format!("BEFORE: {}", stem(pa));
        oa.highlight = hl_a;
        let mut ob = gantt_opts(&sb, args, sel_b.len())?;
        ob.range = range;
        ob.title = format!("AFTER: {}", stem(pb));
        ob.highlight = hl_b;
        outputs.extend(render_gantt(
            ctx,
            &sa,
            &ca,
            &sel_a,
            oa,
            &format!("{}.before", stem(pa)),
            Some("before"),
        )?);
        outputs.extend(render_gantt(
            ctx,
            &sb,
            &cb,
            &sel_b,
            ob,
            &format!("{}.after", stem(pb)),
            Some("after"),
        )?);
        summary["images_show"] = json!(if only_changed {
            "changed, added and removed activities only"
        } else {
            "all activities"
        });
    }
    Ok(OpResult {
        summary,
        outputs,
        truncated,
    })
}

// ---------------- edit ----------------

struct Change {
    activity: Option<String>,
    start: Option<model::Dt>,
    finish: Option<model::Dt>,
    duration: Option<f64>,
    pct: Option<f64>,
    add_rel: Option<(String, String, RelKind, f64)>,
    rm_rel: Option<(String, String)>,
}

fn parse_changes(args: &Value) -> Result<Vec<Change>, FmtError> {
    let list: Vec<&Value> = match args.get("changes").and_then(Value::as_array) {
        Some(v) => v.iter().collect(),
        None => vec![args],
    };
    let dt = |v: &Value, k: &str| -> Result<Option<model::Dt>, FmtError> {
        match arg_str(v, k) {
            None => Ok(None),
            Some(s) => model::parse_dt(s).map(Some).ok_or_else(|| {
                FmtError::Args(format!("{k}: expected YYYY-MM-DD[THH:MM], got {s:?}"))
            }),
        }
    };
    let mut out = Vec::new();
    for v in list {
        let add_rel = match v.get("add_relation") {
            Some(r) => Some((
                arg_str(r, "pred")
                    .ok_or_else(|| FmtError::Args("add_relation.pred is required".into()))?
                    .to_string(),
                arg_str(r, "succ")
                    .ok_or_else(|| FmtError::Args("add_relation.succ is required".into()))?
                    .to_string(),
                RelKind::parse(arg_str(r, "type").unwrap_or("FS")).ok_or_else(|| {
                    FmtError::Args("add_relation.type must be FS|SS|FF|SF".into())
                })?,
                arg_f64(r, "lag_days").unwrap_or(0.0),
            )),
            None => None,
        };
        let rm_rel = match v.get("remove_relation") {
            Some(r) => Some((
                arg_str(r, "pred")
                    .ok_or_else(|| FmtError::Args("remove_relation.pred is required".into()))?
                    .to_string(),
                arg_str(r, "succ")
                    .ok_or_else(|| FmtError::Args("remove_relation.succ is required".into()))?
                    .to_string(),
            )),
            None => None,
        };
        let c = Change {
            activity: arg_str(v, "activity").map(String::from),
            start: dt(v, "start")?,
            finish: dt(v, "finish")?,
            duration: arg_f64(v, "duration_days"),
            pct: arg_f64(v, "percent_complete"),
            add_rel,
            rm_rel,
        };
        if let Some(p) = c.pct
            && !(0.0..=100.0).contains(&p)
        {
            return Err(FmtError::Args("percent_complete must be 0..100".into()));
        }
        if c.duration.is_some_and(|d| d < 0.0) {
            return Err(FmtError::Args("duration_days must be ≥ 0".into()));
        }
        let touches =
            c.start.is_some() || c.finish.is_some() || c.duration.is_some() || c.pct.is_some();
        if touches && c.activity.is_none() {
            return Err(FmtError::Args("activity (id, uid or name) is required to change dates, duration or percent_complete".into()));
        }
        if !touches && c.add_rel.is_none() && c.rm_rel.is_none() {
            return Err(FmtError::Args("nothing to change: give start, finish, duration_days, percent_complete, add_relation or remove_relation".into()));
        }
        out.push(c);
    }
    Ok(out)
}

/// New (start, finish, duration_days) for a date/duration change on the activity's calendar.
fn resolve_dates(
    s: &Schedule,
    i: usize,
    c: &Change,
) -> (Option<model::Dt>, Option<model::Dt>, f64) {
    let a = &s.activities[i];
    let cal = a
        .calendar
        .as_ref()
        .and_then(|id| s.calendars.iter().find(|x| &x.id == id))
        .cloned()
        .unwrap_or_else(|| s.default_calendar());
    let (lo, hi) = model::date_window(s);
    let lo = lo.min(
        c.start
            .or(c.finish)
            .map(|d| d.date() - chrono::Duration::days(400))
            .unwrap_or(lo),
    );
    let hi = hi.max(
        c.start
            .or(c.finish)
            .map(|d| d.date() + chrono::Duration::days(4000))
            .unwrap_or(hi),
    );
    let wi = model::WorkIndex::new(&cal, lo, hi);
    let st_time = a
        .start
        .map(|d| d.time())
        .unwrap_or_else(|| chrono::NaiveTime::from_hms_opt(8, 0, 0).unwrap_or_default());
    let fi_time = a
        .finish
        .map(|d| d.time())
        .unwrap_or_else(|| chrono::NaiveTime::from_hms_opt(17, 0, 0).unwrap_or_default());
    let keep_time = |d: model::Dt, t: chrono::NaiveTime| {
        if d.time() == chrono::NaiveTime::MIN {
            d.date().and_time(t)
        } else {
            d
        }
    };
    let start = c.start.map(|d| keep_time(d, st_time)).or(a.start);
    let ms = a.is_milestone();
    match (c.start.is_some(), c.finish, c.duration) {
        (_, Some(f), _) => {
            let f = keep_time(f, fi_time);
            let d = start
                .map(|s| (wi.finish_idx(f) - wi.start_idx(s)).max(0.0))
                .unwrap_or(a.duration);
            (start, Some(f), if ms { 0.0 } else { d })
        }
        (_, None, dur) => {
            let d = dur.unwrap_or(a.duration);
            let f = start.map(|s| {
                if d <= 0.0 {
                    s
                } else {
                    wi.date_at_finish(wi.start_idx(s) + d).and_time(fi_time)
                }
            });
            (start, f.or(a.finish), d)
        }
    }
}

fn edit_mspdi(
    src_path: &Path,
    out_path: &Path,
    s: &Schedule,
    changes: &[Change],
) -> Result<Vec<Value>, FmtError> {
    let text = String::from_utf8(std::fs::read(src_path)?)
        .map_err(|_| FmtError::Parse("MSPDI must be UTF-8".into()))?;
    let doc = roxmltree::Document::parse(&text)
        .map_err(|e| FmtError::Parse(format!("MSPDI XML: {e}")))?;
    let hpd = s.hours_per_day();
    let mut splices = Vec::new();
    let mut applied = Vec::new();
    let uid_of = |key: &str| -> Result<String, FmtError> {
        s.find(key)
            .map(|i| s.activities[i].uid.clone())
            .ok_or_else(|| FmtError::Args(format!("activity {key:?} not found")))
    };
    for c in changes {
        if let Some(key) = &c.activity {
            let i = s
                .find(key)
                .ok_or_else(|| FmtError::Args(format!("activity {key:?} not found")))?;
            let task = mspdi::find_task(&doc, &s.activities[i].uid).ok_or_else(|| {
                FmtError::Args(format!("task UID {} missing", s.activities[i].uid))
            })?;
            let mut v = json!({"activity": cpm::label(s, i), "uid": s.activities[i].uid});
            if c.start.is_some() || c.finish.is_some() || c.duration.is_some() {
                let (st, fi, d) = resolve_dates(s, i, c);
                if let Some(st) = st {
                    splices.push(mspdi::set_child(task, "Start", &mspdi::iso_dt(st)));
                    v["start"] = json!(model::fmt_dt(Some(st)));
                }
                if let Some(fi) = fi {
                    splices.push(mspdi::set_child(task, "Finish", &mspdi::iso_dt(fi)));
                    v["finish"] = json!(model::fmt_dt(Some(fi)));
                }
                splices.push(mspdi::set_child(task, "Duration", &mspdi::dur(d * hpd)));
                v["duration_days"] = json!(round2(d));
                // A moved start would be undone by MS Project's own scheduling without a constraint.
                if c.start.is_some()
                    && let Some(st) = st
                {
                    splices.push(mspdi::set_child(task, "ConstraintType", "4"));
                    splices.push(mspdi::set_child(task, "ConstraintDate", &mspdi::iso_dt(st)));
                    v["constraint"] = json!("SNET set so Project keeps the new start");
                }
            }
            if let Some(p) = c.pct {
                splices.push(mspdi::set_child(
                    task,
                    "PercentComplete",
                    &format!("{}", p.round() as i64),
                ));
                v["percent_complete"] = json!(p.round());
            }
            applied.push(v);
        }
        if let Some((p, q, k, lag)) = &c.add_rel {
            let (pu, qu) = (uid_of(p)?, uid_of(q)?);
            let task = mspdi::find_task(&doc, &qu)
                .ok_or_else(|| FmtError::Args(format!("task UID {qu} missing")))?;
            splices.push(mspdi::add_link(
                task,
                &pu,
                *k,
                (lag * hpd * 600.0).round() as i64,
            ));
            applied.push(json!({"add_relation": format!("{p} -> {q} {}{:+}d", k.label(), lag)}));
        }
        if let Some((p, q)) = &c.rm_rel {
            let (pu, qu) = (uid_of(p)?, uid_of(q)?);
            let task = mspdi::find_task(&doc, &qu)
                .ok_or_else(|| FmtError::Args(format!("task UID {qu} missing")))?;
            let rm = mspdi::remove_links(task, &pu);
            if rm.is_empty() {
                return Err(FmtError::Args(format!(
                    "no relationship {p} -> {q} to remove"
                )));
            }
            splices.extend(rm);
            applied.push(json!({"remove_relation": format!("{p} -> {q}")}));
        }
    }
    std::fs::write(out_path, mspdi::apply(&text, splices))?;
    Ok(applied)
}

fn edit_xer(
    src_path: &Path,
    out_path: &Path,
    s: &Schedule,
    changes: &[Change],
) -> Result<Vec<Value>, FmtError> {
    let mut doc = xer::XerDoc::parse(&std::fs::read(src_path)?);
    let mut applied = Vec::new();
    let x = |d: model::Dt| d.format("%Y-%m-%d %H:%M").to_string();
    let uid_of = |key: &str| -> Result<String, FmtError> {
        s.find(key)
            .map(|i| s.activities[i].uid.clone())
            .ok_or_else(|| FmtError::Args(format!("activity {key:?} not found")))
    };
    for c in changes {
        if let Some(key) = &c.activity {
            let i = s
                .find(key)
                .ok_or_else(|| FmtError::Args(format!("activity {key:?} not found")))?;
            let a = &s.activities[i];
            let hpd = a
                .calendar
                .as_ref()
                .and_then(|id| s.calendars.iter().find(|x| &x.id == id))
                .map(|c| c.hours_per_day)
                .unwrap_or(s.hours_per_day());
            let not_started = a.status() == "not_started";
            let mut up: Vec<(&str, String)> = Vec::new();
            let mut v = json!({"activity": cpm::label(s, i), "task_id": a.uid});
            if c.start.is_some() || c.finish.is_some() || c.duration.is_some() {
                let (st, fi, d) = resolve_dates(s, i, c);
                if let Some(st) = st {
                    up.extend([("target_start_date", x(st)), ("early_start_date", x(st))]);
                    if not_started {
                        up.push(("restart_date", x(st)));
                    }
                    if c.start.is_some() && not_started {
                        up.extend([("cstr_type", "CS_MSOA".to_string()), ("cstr_date", x(st))]);
                        v["constraint"] = json!("Start On or After set so P6 keeps the new start");
                    }
                    v["start"] = json!(x(st));
                }
                if let Some(fi) = fi {
                    up.extend([("target_end_date", x(fi)), ("early_end_date", x(fi))]);
                    if a.status() != "complete" {
                        up.push(("reend_date", x(fi)));
                    }
                    v["finish"] = json!(x(fi));
                }
                up.push(("target_drtn_hr_cnt", format!("{}", round2(d * hpd))));
                if not_started {
                    up.push(("remain_drtn_hr_cnt", format!("{}", round2(d * hpd))));
                }
                v["duration_days"] = json!(round2(d));
            }
            if let Some(p) = c.pct {
                let d = c.duration.unwrap_or(a.duration);
                up.push(("phys_complete_pct", format!("{}", round2(p))));
                up.push(("complete_pct_type", "CP_Phys".into()));
                up.push((
                    "remain_drtn_hr_cnt",
                    format!("{}", round2(d * hpd * (1.0 - p / 100.0))),
                ));
                let st = a.actual_start.or(a.start).map(x).unwrap_or_default();
                if p >= 100.0 {
                    up.extend([
                        ("status_code", "TK_Complete".to_string()),
                        ("act_start_date", st),
                        ("act_end_date", a.finish.map(x).unwrap_or_default()),
                    ]);
                } else if p > 0.0 {
                    up.extend([
                        ("status_code", "TK_Active".to_string()),
                        ("act_start_date", st),
                        ("act_end_date", String::new()),
                    ]);
                } else {
                    up.extend([
                        ("status_code", "TK_NotStart".to_string()),
                        ("act_start_date", String::new()),
                        ("act_end_date", String::new()),
                    ]);
                }
                v["percent_complete"] = json!(round2(p));
            }
            doc.set_task(&a.uid, &up)?;
            applied.push(v);
        }
        if let Some((p, q, k, lag)) = &c.add_rel {
            let (pu, qu) = (uid_of(p)?, uid_of(q)?);
            doc.add_pred(&qu, &pu, *k, lag * s.hours_per_day())?;
            applied.push(json!({"add_relation": format!("{p} -> {q} {}{:+}d", k.label(), lag)}));
        }
        if let Some((p, q)) = &c.rm_rel {
            let (pu, qu) = (uid_of(p)?, uid_of(q)?);
            if doc.remove_pred(&qu, &pu) == 0 {
                return Err(FmtError::Args(format!(
                    "no relationship {p} -> {q} to remove"
                )));
            }
            applied.push(json!({"remove_relation": format!("{p} -> {q}")}));
        }
    }
    std::fs::write(out_path, doc.to_bytes())?;
    Ok(applied)
}

/// Re-parse the written copy and check every requested change landed.
fn verify(before: &Schedule, after: &Schedule, changes: &[Change]) -> (bool, Vec<String>) {
    let mut problems = Vec::new();
    for c in changes {
        if let Some(key) = &c.activity {
            let Some(i) = before.find(key) else { continue };
            let uid = &before.activities[i].uid;
            let Some(j) = after.activities.iter().position(|a| &a.uid == uid) else {
                problems.push(format!("{key}: activity missing after edit"));
                continue;
            };
            let a = &after.activities[j];
            if let Some(st) = c.start
                && a.start.map(|d| d.date()) != Some(st.date())
                && a.actual_start.is_none()
            {
                problems.push(format!(
                    "{key}: start is {:?}, wanted {}",
                    a.start,
                    st.date()
                ));
            }
            if let Some(f) = c.finish
                && a.finish.map(|d| d.date()) != Some(f.date())
            {
                problems.push(format!(
                    "{key}: finish is {:?}, wanted {}",
                    a.finish,
                    f.date()
                ));
            }
            if let Some(d) = c.duration
                && (a.duration - d).abs() > 0.01
            {
                problems.push(format!(
                    "{key}: duration is {}, wanted {d}",
                    round2(a.duration)
                ));
            }
            if let Some(p) = c.pct
                && (a.pct - p).abs() > 0.5
            {
                problems.push(format!(
                    "{key}: percent complete is {}, wanted {p}",
                    round2(a.pct)
                ));
            }
        }
        let has = |s: &Schedule, p: &str, q: &str| -> bool {
            let (Some(pi), Some(qi)) = (before.find(p), before.find(q)) else {
                return false;
            };
            let (pu, qu) = (&before.activities[pi].uid, &before.activities[qi].uid);
            s.relations.iter().any(|r| &r.pred == pu && &r.succ == qu)
        };
        if let Some((p, q, _, _)) = &c.add_rel
            && !has(after, p, q)
        {
            problems.push(format!("relationship {p} -> {q} not present after edit"));
        }
        if let Some((p, q)) = &c.rm_rel
            && has(after, p, q)
        {
            problems.push(format!("relationship {p} -> {q} still present after edit"));
        }
    }
    (problems.is_empty(), problems)
}

// ---------------- the Format impl ----------------

fn schema_common() -> Value {
    json!({
        "project": {"type": "string", "description": "XER/PMXML holding several projects: proj_id / Id / short name of the one to read (default: first)"},
    })
}

fn merge(mut a: Value, b: Value) -> Value {
    if let (Some(x), Some(y)) = (a.as_object_mut(), b.as_object()) {
        for (k, v) in y {
            x.insert(k.clone(), v.clone());
        }
    }
    a
}

fn filter_props() -> Value {
    json!({
        "wbs": {"type": "string", "description": "WBS node (id, code, name or dotted code path); includes its whole subtree"},
        "name": {"type": "string", "description": "case-insensitive substring of activity name or id"},
        "regex": {"type": "string", "description": "regular expression matched against activity name or id"},
        "from": {"type": "string", "format": "date", "description": "window start YYYY-MM-DD: keep activities finishing on/after it"},
        "to": {"type": "string", "format": "date", "description": "window end YYYY-MM-DD: keep activities starting on/before it"},
        "critical": {"type": "boolean", "description": "true = only critical (computed total float ≤ 0); false = only non-critical"},
        "float_max": {"type": "number", "description": "near-critical: computed total float ≤ this many working days"},
        "resource": {"type": "string", "description": "substring of an assigned resource name"},
        "status": {"type": "string", "enum": ["not_started", "in_progress", "complete"]},
        "milestone": {"type": "boolean", "description": "true = only milestones, false = exclude milestones"},
    })
}

impl Format for Sched {
    fn info(&self) -> &'static FormatInfo {
        match self.src {
            Src::Mspdi => &MSPDI,
            Src::Mpx => &MPX,
            Src::Mpp => &MPP,
            Src::Xer => &XER,
            Src::Pmxml => &PMXML,
        }
    }

    fn sniff(&self, path: &Path, head: &[u8]) -> u8 {
        let ext = formats::ext_of(path);
        let text = String::from_utf8_lossy(&head[..head.len().min(4096)]);
        match self.src {
            Src::Xer => {
                if head.starts_with(b"ERMHDR") {
                    100
                } else if ext == "xer" && text.contains("%T\t") {
                    70
                } else {
                    0
                }
            }
            Src::Mpx => {
                if head.starts_with(b"MPX")
                    && head
                        .get(3)
                        .is_some_and(|c| matches!(c, b',' | b';' | b'\t'))
                {
                    95
                } else {
                    0
                }
            }
            Src::Mspdi => {
                if text.contains("schemas.microsoft.com/project") && text.contains("<Project") {
                    95
                } else {
                    0
                }
            }
            Src::Pmxml => {
                if text.contains("<APIBusinessObjects") {
                    95
                } else {
                    0
                }
            }
            Src::Mpp => {
                let ole = head.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
                if ole && ext == "mpp" { 90 } else { 0 }
            }
        }
    }

    fn args_schema(&self, op: Op) -> Value {
        let common = schema_common();
        match op {
            Op::Inspect => json!({"type": "object", "properties": merge(common, json!({
                "high_float_days": {"type": "number", "default": 44, "description": "DCMA high-float threshold in working days"},
                "high_duration_days": {"type": "number", "default": 44, "description": "DCMA high-duration threshold in working days"},
            }))}),
            Op::Query => {
                json!({"type": "object", "properties": merge(merge(common, filter_props()), json!({
                "activity": {"type": "string", "description": "trace mode: id / uid / name of one activity whose logic to follow"},
                "direction": {"type": "string", "enum": ["predecessors", "successors", "both"], "default": "both", "description": "trace direction (with activity)"},
                "levels": {"type": "integer", "minimum": 1, "maximum": 50, "default": 1, "description": "how many relationship levels to follow (with activity)"},
                "csv": {"type": "boolean", "description": "always write the matching rows to CSV (default: only when more than 50 rows)"},
            })), "description": "Filter activities (all filters AND together) or trace one activity's predecessors/successors. Rows carry dates, duration, % complete, computed total/free float, critical flag, baseline, constraint, resources."})
            }
            Op::Render => {
                json!({"type": "object", "properties": merge(merge(common, filter_props()), json!({
                "width": {"type": "integer", "default": 1600, "description": "PNG width in px"},
                "arrows": {"type": "boolean", "description": "draw dependency arrows (default: on when ≤150 activities)"},
                "today": {"description": "date for the 'today' line, YYYY-MM-DD; false hides it (default: the current date)", "type": ["string", "boolean"]},
                "max_rows": {"type": "integer", "default": 250, "description": "row cap; the rest is summarised in a footer"},
                "title": {"type": "string"},
                "dates": {"type": "string", "enum": ["file", "computed"], "default": "file", "description": "file = dates stored in the schedule; computed = this tool's CPM early dates (shows what the logic implies)"},
            })), "description": "Gantt chart: WBS tree and activity table on the left, bars on a time axis (critical red, baseline thin grey, milestones diamonds, % complete dark band, data-date and today lines). Filters select activities; from+to also fix the time axis."})
            }
            Op::Convert => json!({"type": "object", "properties": merge(common, json!({
                "to": {"type": "string", "enum": CONVERT, "description": "csv = activities + relationships tables; json = full model with CPM dates; mspdi = MS Project XML; xer = Primavera P6 XER (PROJECT, CALENDAR, PROJWBS, TASK, TASKPRED, RSRC, TASKRSRC); svg/png = Gantt"},
            }))}),
            Op::Diff => json!({"type": "object", "properties": merge(common, json!({
                "match": {"type": "string", "enum": ["auto", "uid", "code", "name"], "default": "auto", "description": "how activities are paired: auto = UID for MS Project files, Activity ID for P6, name across families"},
                "float_erosion_days": {"type": "number", "default": 0.5, "description": "report activities whose total float dropped by more than this"},
                "render": {"type": "boolean", "default": true, "description": "write before/after Gantt PNGs on one time axis"},
                "max_rows": {"type": "integer", "default": 250, "description": "above this many activities the images show only changed / added / removed ones"},
            })), "description": "Compare two schedule versions: added/removed/changed activities (start and finish slip in days, duration, % complete, name, WBS), relationships added/removed/lag changes, critical-path entries/exits, float erosion, project finish movement."}),
            Op::Edit => {
                let change = json!({
                    "activity": {"type": "string", "description": "id / uid / name of the activity to change"},
                    "start": {"type": "string", "description": "new start YYYY-MM-DD[THH:MM]; finish moves to keep the duration unless finish/duration given (adds a start-no-earlier-than constraint so the tool keeps it)"},
                    "finish": {"type": "string", "description": "new finish YYYY-MM-DD[THH:MM]; duration is recomputed on the calendar"},
                    "duration_days": {"type": "number", "minimum": 0, "description": "new duration in working days; finish is recomputed"},
                    "percent_complete": {"type": "number", "minimum": 0, "maximum": 100},
                    "add_relation": {"type": "object", "properties": {"pred": {"type": "string"}, "succ": {"type": "string"}, "type": {"type": "string", "enum": ["FS", "SS", "FF", "SF"], "default": "FS"}, "lag_days": {"type": "number", "default": 0}}, "required": ["pred", "succ"]},
                    "remove_relation": {"type": "object", "properties": {"pred": {"type": "string"}, "succ": {"type": "string"}}, "required": ["pred", "succ"]},
                });
                json!({"type": "object", "properties": merge(merge(common, change.clone()), json!({
                    "changes": {"type": "array", "items": {"type": "object", "properties": change}, "description": "several changes applied together (instead of the top-level fields)"},
                    "out": {"type": "string", "description": "output path (default <stem>.edited.<ext> next to the input)"},
                    "in_place": {"type": "boolean", "default": false},
                })), "description": "Edit a copy in the same format (MSPDI, XER), then re-parse it and verify every change landed. Other formats: convert to mspdi or xer first."})
            }
        }
    }

    fn inspect(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let s = load(self.src, path, args)?;
        ctx.check_deadline()?;
        let c = cpm::run(&s);
        let (summary, truncated) = inspect_summary(&s, &c, args);
        Ok(OpResult {
            summary,
            outputs: Vec::new(),
            truncated,
        })
    }

    fn query(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let s = load(self.src, path, args)?;
        let c = cpm::run(&s);
        let mut headers: Vec<String> = ROW_HEADERS.iter().map(|h| h.to_string()).collect();
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut summary = json!({});
        if let Some(key) = arg_str(args, "activity") {
            let i = s.find(key).ok_or_else(|| {
                FmtError::Args(format!(
                    "activity {key:?} not found (use id, uid or exact name)"
                ))
            })?;
            let dir = arg_str(args, "direction").unwrap_or("both");
            if !matches!(dir, "predecessors" | "successors" | "both") {
                return Err(FmtError::Args(
                    "direction must be predecessors|successors|both".into(),
                ));
            }
            let levels = arg_f64(args, "levels").unwrap_or(1.0).clamp(1.0, 50.0) as usize;
            headers.insert(0, "relation".into());
            headers.insert(0, "level".into());
            for (j, lvl, rel) in cpm::trace(&s, i, dir, levels) {
                let mut r = row(&s, &c, j);
                r.insert(0, rel);
                r.insert(0, lvl.to_string());
                rows.push(r);
            }
            summary["activity"] = row_json(
                &ROW_HEADERS
                    .iter()
                    .map(|h| h.to_string())
                    .collect::<Vec<_>>(),
                &row(&s, &c, i),
            );
            summary["direction"] = json!(dir);
            summary["levels"] = json!(levels);
        } else {
            for i in select(&s, &c, args)? {
                ctx.check_deadline()?;
                rows.push(row(&s, &c, i));
            }
        }
        let total = rows.len();
        let mut outputs = Vec::new();
        if total > 50 || args.get("csv").and_then(Value::as_bool) == Some(true) {
            let p = ctx.out_path(&format!("{}.query", stem(path)), "csv");
            formats::table::write_csv(&headers, &rows, &p)?;
            outputs.push(Output::file(p));
        }
        let truncated = total > ctx.max_rows;
        summary["matched"] = json!(total);
        summary["rows"] = Value::Array(
            rows.iter()
                .take(ctx.max_rows)
                .map(|r| row_json(&headers, r))
                .collect(),
        );
        Ok(OpResult {
            summary,
            outputs,
            truncated,
        })
    }

    fn render(&self, ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        let mut s = load(self.src, path, args)?;
        let c = cpm::run(&s);
        match arg_str(args, "dates").unwrap_or("file") {
            "file" => {}
            "computed" => {
                // Bars at the CPM early dates; completed work keeps its actual dates.
                for (i, a) in s.activities.iter_mut().enumerate() {
                    if let Some(n) = c.nodes[i].as_ref().filter(|_| a.status() != "complete") {
                        if a.status() == "not_started" {
                            a.start = n.early_start.map(|d| model::at(d, 8));
                        }
                        a.finish = n.early_finish.map(|d| model::at(d, 17));
                    }
                }
            }
            d => {
                return Err(FmtError::Args(format!(
                    "dates must be file|computed, got {d:?}"
                )));
            }
        }
        let sel: HashSet<usize> = select(&s, &c, args)?.into_iter().collect();
        if sel.is_empty() {
            return Err(FmtError::Args("no activities match the filters".into()));
        }
        let opts = gantt_opts(&s, args, sel.len())?;
        let rows_total = gantt::rows(&s, &c, &sel).len();
        let truncated = rows_total > opts.max_rows;
        let outputs = render_gantt(
            ctx,
            &s,
            &c,
            &sel,
            opts,
            &format!("{}.gantt", stem(path)),
            None,
        )?;
        Ok(OpResult {
            summary: json!({"activities_shown": sel.len(), "rows": rows_total, "critical_shown": sel.iter().filter(|&&i| c.is_critical(i)).count(), "data_date": c.data_date.map(|d| d.to_string())}),
            outputs,
            truncated,
        })
    }

    fn convert(
        &self,
        ctx: &Ctx,
        path: &Path,
        to: &str,
        args: &Value,
    ) -> Result<OpResult, FmtError> {
        let s = load(self.src, path, args)?;
        let c = cpm::run(&s);
        let name = stem(path);
        let (outputs, summary) = match to.to_ascii_lowercase().as_str() {
            "csv" => (
                csv_outputs(ctx, &s, &c, &name)?,
                json!({"activities": s.activities.len(), "relationships": s.relations.len()}),
            ),
            "json" => {
                let p = ctx.out_path(&name, "json");
                std::fs::write(
                    &p,
                    serde_json::to_vec_pretty(&json_dump(&s, &c))
                        .map_err(|e| FmtError::Other(e.to_string()))?,
                )?;
                (
                    vec![Output::file(p)],
                    json!({"activities": s.activities.len()}),
                )
            }
            "mspdi" | "xml" => {
                let p = ctx.out_path(&format!("{name}.mspdi"), "xml");
                std::fs::write(&p, mspdi::write(&s))?;
                let back = mspdi::read(&std::fs::read_to_string(&p)?)?;
                (
                    vec![Output::file(p)],
                    json!({"written_tasks": back.activities.len(), "written_summaries": back.wbs.len(), "written_links": back.relations.len(), "reparsed": true}),
                )
            }
            "xer" => {
                let p = ctx.out_path(&name, "xer");
                std::fs::write(&p, xer::write(&s))?;
                let back = xer::read(&std::fs::read(&p)?, None)?;
                (
                    vec![Output::file(p)],
                    json!({"written_tasks": back.activities.len(), "written_wbs": back.wbs.len(), "written_relationships": back.relations.len(), "reparsed": true}),
                )
            }
            "svg" | "png" => {
                let sel: HashSet<usize> = (0..s.activities.len()).collect();
                let opts = gantt_opts(&s, args, sel.len())?;
                (
                    render_gantt(ctx, &s, &c, &sel, opts, &format!("{name}.gantt"), None)?,
                    json!({"activities_shown": sel.len()}),
                )
            }
            other => {
                return Err(FmtError::Unsupported(format!(
                    "convert to {other:?}; supported: {}",
                    CONVERT.join(", ")
                )));
            }
        };
        Ok(OpResult {
            summary,
            outputs,
            truncated: false,
        })
    }

    fn diff(&self, ctx: &Ctx, a: &Path, b: &Path, args: &Value) -> Result<OpResult, FmtError> {
        diff_impl(ctx, a, b, args)
    }

    fn edit(&self, _ctx: &Ctx, path: &Path, args: &Value) -> Result<OpResult, FmtError> {
        if !matches!(self.src, Src::Mspdi | Src::Xer) {
            return Err(FmtError::Unsupported(format!(
                "edit {}: convert to mspdi or xer first, then edit that copy",
                self.info().id
            )));
        }
        let changes = parse_changes(args)?;
        let s = load(self.src, path, args)?;
        let out = formats::edit_target(path, args);
        let applied = match self.src {
            Src::Mspdi => edit_mspdi(path, &out, &s, &changes)?,
            _ => edit_xer(path, &out, &s, &changes)?,
        };
        let after = load(self.src, &out, args)?;
        let (ok, problems) = verify(&s, &after, &changes);
        let ca = cpm::run(&after);
        Ok(OpResult {
            summary: json!({
                "written": out.display().to_string(),
                "applied": applied,
                "verified": ok,
                "problems": problems,
                "computed_finish_after": ca.finish.map(|d| d.to_string()),
                "critical_after": ca.critical.len(),
            }),
            outputs: vec![Output::file(out)],
            truncated: false,
        })
    }
}
