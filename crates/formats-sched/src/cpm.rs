//! Critical path method on a working-day calendar, plus DCMA-14 style schedule-quality checks.

use std::collections::{HashMap, HashSet, VecDeque};

use chrono::NaiveDate;
use serde_json::{Value, json};

use crate::model::{CKind, Kind, RelKind, Schedule, WorkIndex, date_window, round2};

const EPS: f64 = 1e-6;

#[derive(Debug, Clone, Default)]
pub struct Node {
    pub tf: Option<f64>,
    pub ff: Option<f64>,
    pub critical: bool,
    pub early_start: Option<NaiveDate>,
    pub early_finish: Option<NaiveDate>,
    pub late_start: Option<NaiveDate>,
    pub late_finish: Option<NaiveDate>,
}

#[derive(Debug, Default)]
pub struct Cpm {
    /// Per activity index; None for activities outside the network (summary, LOE, cycles).
    pub nodes: Vec<Option<Node>>,
    pub data_date: Option<NaiveDate>,
    pub finish: Option<NaiveDate>,
    pub critical: Vec<usize>,
    pub longest_path: Vec<usize>,
    pub cycles: Vec<usize>,
    pub excluded: Vec<usize>,
    pub calendar: String,
    pub crosscheck: Value,
}

impl Cpm {
    pub fn tf(&self, i: usize) -> Option<f64> {
        self.nodes
            .get(i)
            .and_then(|n| n.as_ref())
            .and_then(|n| n.tf)
    }
    pub fn is_critical(&self, i: usize) -> bool {
        self.nodes
            .get(i)
            .and_then(|n| n.as_ref())
            .is_some_and(|n| n.critical)
    }
}

/// Run a forward and backward pass. Durations and lags are in working days on the project default calendar.
pub fn run(s: &Schedule) -> Cpm {
    let cal = s.default_calendar();
    let (lo, hi) = date_window(s);
    let wi = WorkIndex::new(&cal, lo, hi);
    let n = s.activities.len();
    let idx = s.activity_index();
    let mut out = Cpm {
        nodes: vec![None; n],
        calendar: cal.name.clone(),
        ..Default::default()
    };

    let in_net: Vec<bool> = s
        .activities
        .iter()
        .map(|a| matches!(a.kind, Kind::Task | Kind::Milestone))
        .collect();
    out.excluded = (0..n).filter(|&i| !in_net[i]).collect();

    // Adjacency (only relations between network activities).
    let mut preds: Vec<Vec<(usize, RelKind, f64)>> = vec![Vec::new(); n];
    let mut succs: Vec<Vec<(usize, RelKind, f64)>> = vec![Vec::new(); n];
    for r in &s.relations {
        if let (Some(&p), Some(&q)) = (idx.get(r.pred.as_str()), idx.get(r.succ.as_str()))
            && in_net[p]
            && in_net[q]
            && p != q
        {
            preds[q].push((p, r.kind, r.lag));
            succs[p].push((q, r.kind, r.lag));
        }
    }

    // Kahn topological order.
    let mut indeg: Vec<usize> = (0..n).map(|i| preds[i].len()).collect();
    let mut queue: VecDeque<usize> = (0..n).filter(|&i| in_net[i] && indeg[i] == 0).collect();
    let mut order = Vec::with_capacity(n);
    while let Some(i) = queue.pop_front() {
        order.push(i);
        for &(q, _, _) in &succs[i] {
            indeg[q] -= 1;
            if indeg[q] == 0 {
                queue.push_back(q);
            }
        }
    }
    let ordered: HashSet<usize> = order.iter().copied().collect();
    out.cycles = (0..n)
        .filter(|&i| in_net[i] && !ordered.contains(&i))
        .collect();

    let data_date = s.project.status_date.or(s.project.start).or_else(|| {
        s.activities
            .iter()
            .filter_map(|a| a.actual_start.or(a.start))
            .min()
    });
    out.data_date = data_date.map(|d| d.date());
    let dd = data_date.map(|d| wi.start_idx(d)).unwrap_or(0.0);

    let dur: Vec<f64> = s
        .activities
        .iter()
        .map(|a| {
            let full = if a.kind == Kind::Milestone {
                0.0
            } else {
                a.duration.max(0.0)
            };
            match a.status() {
                "complete" => full,
                "in_progress" => a.remaining.unwrap_or(full * (1.0 - a.pct / 100.0)).max(0.0),
                _ => a.remaining.filter(|_| full == 0.0).unwrap_or(full),
            }
        })
        .collect();

    let mut es = vec![0.0f64; n];
    let mut ef = vec![0.0f64; n];
    for &i in &order {
        let a = &s.activities[i];
        let d = dur[i];
        match a.status() {
            "complete" => {
                let st = a
                    .actual_start
                    .or(a.start)
                    .map(|x| wi.start_idx(x))
                    .unwrap_or(dd);
                let fi = a
                    .actual_finish
                    .or(a.finish)
                    .map(|x| wi.finish_idx(x))
                    .unwrap_or(st + d);
                es[i] = st;
                ef[i] = fi.max(st);
                continue;
            }
            _ => {
                let mut start = dd;
                for &(p, k, lag) in &preds[i] {
                    let v = match k {
                        RelKind::Fs => ef[p] + lag,
                        RelKind::Ss => es[p] + lag,
                        RelKind::Ff => ef[p] + lag - d,
                        RelKind::Sf => es[p] + lag - d,
                    };
                    start = start.max(v);
                }
                if let Some((k, Some(c))) = a.constraint {
                    match k {
                        CKind::Snet => start = start.max(wi.start_idx(c)),
                        CKind::Mso => start = wi.start_idx(c),
                        CKind::Fnet => start = start.max(wi.finish_idx(c) - d),
                        CKind::Mfo => start = wi.finish_idx(c) - d,
                        _ => {}
                    }
                }
                if a.status() == "in_progress" {
                    // Remaining work starts at the data date or later; the started portion is history.
                    let act = a
                        .actual_start
                        .or(a.start)
                        .map(|x| wi.start_idx(x))
                        .unwrap_or(dd);
                    es[i] = act;
                    ef[i] = start.max(dd) + d;
                } else {
                    es[i] = start;
                    ef[i] = start + d;
                }
            }
        }
    }
    let pf = order
        .iter()
        .map(|&i| ef[i])
        .fold(f64::NEG_INFINITY, f64::max);
    if order.is_empty() {
        return out;
    }

    let mut ls = vec![0.0f64; n];
    let mut lf = vec![0.0f64; n];
    for &i in order.iter().rev() {
        let a = &s.activities[i];
        let d = dur[i];
        let mut late = pf;
        for &(q, k, lag) in &succs[i] {
            let v = match k {
                RelKind::Fs => ls[q] - lag,
                RelKind::Ss => ls[q] - lag + d,
                RelKind::Ff => lf[q] - lag,
                RelKind::Sf => lf[q] - lag + d,
            };
            late = late.min(v);
        }
        if let Some((k, Some(c))) = a.constraint {
            match k {
                CKind::Fnlt | CKind::Mfo => late = late.min(wi.finish_idx(c)),
                CKind::Snlt | CKind::Mso => late = late.min(wi.start_idx(c) + d),
                _ => {}
            }
        }
        lf[i] = late;
        // For in-progress work `d` is the remaining duration, so float is measured on the remaining part.
        ls[i] = late - d;
    }

    for &i in &order {
        let a = &s.activities[i];
        let complete = a.status() == "complete";
        let tf = if complete { None } else { Some(lf[i] - ef[i]) };
        let ff = if complete {
            None
        } else {
            let mut f = pf - ef[i];
            for &(q, k, lag) in &succs[i] {
                let v = match k {
                    RelKind::Fs => es_for_succ(s, q, &es, &ef, &dur) - lag - ef[i],
                    RelKind::Ss => es_for_succ(s, q, &es, &ef, &dur) - lag - es[i],
                    RelKind::Ff => ef[q] - lag - ef[i],
                    RelKind::Sf => ef[q] - lag - es[i],
                };
                f = f.min(v);
            }
            Some(f.max(0.0).min(tf.unwrap_or(f64::INFINITY).max(0.0)))
        };
        let critical = tf.is_some_and(|t| t <= EPS);
        let ms = a.kind == Kind::Milestone || dur[i] == 0.0;
        out.nodes[i] = Some(Node {
            tf: tf.map(round2),
            ff: ff.map(round2),
            critical,
            early_start: Some(wi.date_at_start(es[i])),
            early_finish: Some(if ms {
                wi.date_at_start(ef[i])
            } else {
                wi.date_at_finish(ef[i])
            }),
            late_start: Some(wi.date_at_start(ls[i])),
            late_finish: Some(if ms {
                wi.date_at_start(lf[i])
            } else {
                wi.date_at_finish(lf[i])
            }),
        });
        if critical {
            out.critical.push(i);
        }
    }
    out.finish = Some(wi.date_at_finish(pf));

    // Longest path: walk back from the activities that finish last through driving predecessors.
    let mut lp: HashSet<usize> = HashSet::new();
    let mut stack: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&i| (ef[i] - pf).abs() <= EPS)
        .collect();
    while let Some(i) = stack.pop() {
        if !lp.insert(i) {
            continue;
        }
        for &(p, k, lag) in &preds[i] {
            let drives = match k {
                RelKind::Fs => (ef[p] + lag - es[i]).abs() <= EPS,
                RelKind::Ss => (es[p] + lag - es[i]).abs() <= EPS,
                RelKind::Ff => (ef[p] + lag - ef[i]).abs() <= EPS,
                RelKind::Sf => (es[p] + lag - ef[i]).abs() <= EPS,
            };
            if drives {
                stack.push(p);
            }
        }
    }
    let mut lpv: Vec<usize> = lp.into_iter().collect();
    lpv.sort_by(|a, b| es[*a].total_cmp(&es[*b]).then(ef[*a].total_cmp(&ef[*b])));
    out.longest_path = lpv;
    out.critical
        .sort_by(|a, b| es[*a].total_cmp(&es[*b]).then(ef[*a].total_cmp(&ef[*b])));
    out.crosscheck = crosscheck(s, &out, 1.0);
    out
}

fn es_for_succ(_s: &Schedule, q: usize, es: &[f64], ef: &[f64], dur: &[f64]) -> f64 {
    // For an in-progress successor, the logic-driven point is where its remaining work begins.
    (ef[q] - dur[q]).max(es[q])
}

/// Compare computed total float / criticality against what the file stores.
pub fn crosscheck(s: &Schedule, c: &Cpm, tol_days: f64) -> Value {
    let mut compared = 0;
    let mut tf_mismatch = Vec::new();
    let mut crit_mismatch = Vec::new();
    for (i, a) in s.activities.iter().enumerate() {
        let Some(tf) = c.tf(i) else { continue };
        if let Some(stored) = a.stored_tf {
            compared += 1;
            if (stored - tf).abs() > tol_days {
                tf_mismatch.push(json!({"id": a.code, "uid": a.uid, "name": a.name, "stored_tf_days": round2(stored), "computed_tf_days": tf}));
            }
        }
        if let Some(sc) = a.stored_critical
            && sc != c.is_critical(i)
        {
            crit_mismatch.push(json!({"id": a.code, "uid": a.uid, "name": a.name, "stored_critical": sc, "computed_critical": c.is_critical(i)}));
        }
    }
    let n_tf = tf_mismatch.len();
    let n_cr = crit_mismatch.len();
    tf_mismatch.truncate(50);
    crit_mismatch.truncate(50);
    json!({
        "activities_with_stored_float": compared,
        "tolerance_days": tol_days,
        "total_float_mismatches": n_tf,
        "critical_flag_mismatches": n_cr,
        "float_examples": tf_mismatch,
        "critical_examples": crit_mismatch,
        "note": "computed on the project default calendar at day granularity; per-activity calendars, resource levelling and P6 scheduling options (e.g. progress override) can explain small differences",
    })
}

fn ids(s: &Schedule, v: &[usize], cap: usize) -> Value {
    Value::Array(
        v.iter()
            .take(cap)
            .map(|&i| Value::String(label(s, i)))
            .collect(),
    )
}

pub fn label(s: &Schedule, i: usize) -> String {
    let a = &s.activities[i];
    if a.code.is_empty() {
        a.uid.clone()
    } else {
        a.code.clone()
    }
}

/// DCMA-14 style checks. Each check: count, the population it was measured on, percentage, threshold, pass, ids.
pub fn quality(s: &Schedule, c: &Cpm, high_float_days: f64, high_duration_days: f64) -> Value {
    let idx = s.activity_index();
    let incomplete: Vec<usize> = (0..s.activities.len())
        .filter(|&i| {
            matches!(s.activities[i].kind, Kind::Task | Kind::Milestone)
                && s.activities[i].status() != "complete"
        })
        .collect();
    let pop = incomplete.len().max(1) as f64;
    let mut has_pred: HashSet<usize> = HashSet::new();
    let mut has_succ: HashSet<usize> = HashSet::new();
    for r in &s.relations {
        if let (Some(&p), Some(&q)) = (idx.get(r.pred.as_str()), idx.get(r.succ.as_str())) {
            has_succ.insert(p);
            has_pred.insert(q);
        }
    }
    let no_pred: Vec<usize> = incomplete
        .iter()
        .copied()
        .filter(|i| !has_pred.contains(i))
        .collect();
    let no_succ: Vec<usize> = incomplete
        .iter()
        .copied()
        .filter(|i| !has_succ.contains(i))
        .collect();
    let mut missing: Vec<usize> = no_pred.iter().chain(no_succ.iter()).copied().collect();
    missing.sort_unstable();
    missing.dedup();
    let inc: HashSet<usize> = incomplete.iter().copied().collect();
    let rel_pop: Vec<&crate::model::Relation> = s
        .relations
        .iter()
        .filter(|r| {
            idx.get(r.succ.as_str()).is_some_and(|q| inc.contains(q))
                || idx.get(r.pred.as_str()).is_some_and(|q| inc.contains(q))
        })
        .collect();
    let rp = rel_pop.len().max(1) as f64;
    let rel_ids = |f: &dyn Fn(&crate::model::Relation) -> bool| -> (usize, Value) {
        let v: Vec<Value> = rel_pop
            .iter()
            .filter(|r| f(r))
            .map(|r| {
                let p = idx
                    .get(r.pred.as_str())
                    .map(|&i| label(s, i))
                    .unwrap_or(r.pred.clone());
                let q = idx
                    .get(r.succ.as_str())
                    .map(|&i| label(s, i))
                    .unwrap_or(r.succ.clone());
                Value::String(format!("{p}->{q} {}{:+}d", r.kind.label(), round2(r.lag)))
            })
            .collect();
        let n = v.len();
        (n, Value::Array(v.into_iter().take(50).collect()))
    };
    let (leads_n, leads) = rel_ids(&|r| r.lag < -EPS);
    let (lags_n, lags) = rel_ids(&|r| r.lag > EPS);
    let (nonfs_n, nonfs) = rel_ids(&|r| r.kind != RelKind::Fs);
    let hard: Vec<usize> = incomplete
        .iter()
        .copied()
        .filter(|&i| s.activities[i].constraint.is_some_and(|(k, _)| k.is_hard()))
        .collect();
    let high_float: Vec<usize> = incomplete
        .iter()
        .copied()
        .filter(|&i| c.tf(i).is_some_and(|t| t > high_float_days))
        .collect();
    let neg_float: Vec<usize> = incomplete
        .iter()
        .copied()
        .filter(|&i| c.tf(i).is_some_and(|t| t < -EPS))
        .collect();
    let high_dur: Vec<usize> = incomplete
        .iter()
        .copied()
        .filter(|&i| {
            s.activities[i].kind == Kind::Task && s.activities[i].duration > high_duration_days
        })
        .collect();
    let dd = c.data_date;
    let invalid: Vec<usize> = (0..s.activities.len())
        .filter(|&i| {
            let a = &s.activities[i];
            let Some(dd) = dd else { return false };
            let future_actual = a.actual_start.is_some_and(|d| d.date() > dd)
                || a.actual_finish.is_some_and(|d| d.date() > dd);
            let past_forecast =
                a.status() == "not_started" && a.start.is_some_and(|d| d.date() < dd);
            future_actual || past_forecast
        })
        .collect();
    let has_resources = !s.resources.is_empty();
    let assigned: HashSet<&str> = s.assignments.iter().map(|a| a.activity.as_str()).collect();
    let no_res: Vec<usize> = if has_resources {
        incomplete
            .iter()
            .copied()
            .filter(|&i| {
                s.activities[i].kind == Kind::Task
                    && s.activities[i].duration > 0.0
                    && !assigned.contains(s.activities[i].uid.as_str())
            })
            .collect()
    } else {
        Vec::new()
    };
    let due: Vec<usize> = (0..s.activities.len())
        .filter(|&i| {
            s.activities[i]
                .baseline_finish
                .zip(dd)
                .is_some_and(|(b, d)| b.date() <= d)
        })
        .collect();
    let missed: Vec<usize> = due
        .iter()
        .copied()
        .filter(|&i| s.activities[i].status() != "complete")
        .collect();
    let done_count = s
        .activities
        .iter()
        .filter(|a| a.status() == "complete")
        .count();

    let check = |name: &str, n: usize, base: f64, thresh: f64, ids: Value, desc: &str| {
        let pct = round2(100.0 * n as f64 / base);
        json!({"check": name, "count": n, "percent": pct, "threshold_percent": thresh, "pass": pct <= thresh, "ids": ids, "description": desc})
    };
    let bei = if due.is_empty() {
        Value::Null
    } else {
        json!(round2(done_count as f64 / due.len() as f64))
    };
    json!({
        "population_incomplete_activities": incomplete.len(),
        "population_relationships": rel_pop.len(),
        "checks": [
            check("missing_logic", missing.len(), pop, 5.0, ids(s, &missing, 50), "incomplete activities without a predecessor or a successor"),
            json!({"check": "open_starts", "count": no_pred.len(), "ids": ids(s, &no_pred, 50), "description": "no predecessor"}),
            json!({"check": "open_ends", "count": no_succ.len(), "ids": ids(s, &no_succ, 50), "description": "no successor"}),
            check("leads", leads_n, rp, 0.0, leads, "relationships with negative lag"),
            check("lags", lags_n, rp, 5.0, lags, "relationships with positive lag"),
            check("relationship_types", nonfs_n, rp, 10.0, nonfs, "non finish-to-start relationships (DCMA wants ≥90% FS)"),
            check("hard_constraints", hard.len(), pop, 5.0, ids(s, &hard, 50), "MSO / MFO / SNLT / FNLT constraints"),
            check("high_float", high_float.len(), pop, 5.0, ids(s, &high_float, 50), &format!("total float > {high_float_days} working days")),
            check("negative_float", neg_float.len(), pop, 0.0, ids(s, &neg_float, 50), "total float < 0"),
            check("high_duration", high_dur.len(), pop, 5.0, ids(s, &high_dur, 50), &format!("duration > {high_duration_days} working days")),
            check("invalid_dates", invalid.len(), pop, 0.0, ids(s, &invalid, 50), "actual dates after the data date or forecast dates before it"),
            if has_resources {
                check("resources", no_res.len(), pop, 0.0, ids(s, &no_res, 50), "activities with duration but no resource assignment")
            } else {
                json!({"check": "resources", "skipped": "the file has no resources"})
            },
            check("missed_tasks", missed.len(), due.len().max(1) as f64, 5.0, ids(s, &missed, 50), "baseline finish on/before the data date but not complete"),
            json!({"check": "critical_path_cycles", "count": c.cycles.len(), "ids": ids(s, &c.cycles, 50), "pass": c.cycles.is_empty(), "description": "activities in a logic loop (excluded from CPM)"}),
            json!({"check": "baseline_execution_index", "value": bei, "threshold": 0.95, "pass": bei.as_f64().is_none_or(|b| b >= 0.95), "description": "completed activities / activities with baseline finish by the data date"}),
        ]
    })
}

/// N-level predecessor/successor trace from one activity.
pub fn trace(s: &Schedule, start: usize, dir: &str, levels: usize) -> Vec<(usize, usize, String)> {
    let idx = s.activity_index();
    // uid → relations touching it on the traced side(s).
    let mut adj: HashMap<&str, Vec<(&str, &'static str, &crate::model::Relation)>> = HashMap::new();
    for r in &s.relations {
        if dir == "predecessors" || dir == "both" {
            adj.entry(r.succ.as_str())
                .or_default()
                .push((r.pred.as_str(), "predecessor", r));
        }
        if dir == "successors" || dir == "both" {
            adj.entry(r.pred.as_str())
                .or_default()
                .push((r.succ.as_str(), "successor", r));
        }
    }
    let mut seen: HashSet<usize> = HashSet::new();
    let mut out = Vec::new();
    let mut frontier = vec![start];
    seen.insert(start);
    for level in 1..=levels {
        let mut next = Vec::new();
        for &i in &frontier {
            for &(other, side, r) in adj
                .get(s.activities[i].uid.as_str())
                .map(|v| v.as_slice())
                .unwrap_or(&[])
            {
                if let Some(&j) = idx.get(other)
                    && seen.insert(j)
                {
                    out.push((
                        j,
                        level,
                        format!("{side} {}{:+}d", r.kind.label(), round2(r.lag)),
                    ));
                    next.push(j);
                }
            }
        }
        frontier = next;
        if frontier.is_empty() {
            break;
        }
    }
    out
}
