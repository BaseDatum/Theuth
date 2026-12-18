//! Primavera P6 XER: tab-separated `%T` table / `%F` fields / `%R` rows, ending with `%E`.

use std::collections::HashMap;
use std::fmt::Write as _;

use chrono::{Duration, NaiveDate};
use regex::Regex;

use crate::model::*;
use formats::FmtError;

pub struct Table {
    pub name: String,
    pub fields: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    fn col(&self, f: &str) -> Option<usize> {
        self.fields.iter().position(|x| x == f)
    }
    pub fn get<'a>(&self, row: &'a [String], f: &str) -> &'a str {
        self.col(f)
            .and_then(|i| row.get(i))
            .map(|s| s.as_str())
            .unwrap_or("")
    }
}

/// XER files are usually Windows-1252; fall back to Latin-1 byte mapping when they are not UTF-8.
pub fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

pub fn encode(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| {
            if (c as u32) < 256 {
                c as u32 as u8
            } else {
                b'?'
            }
        })
        .collect()
}

pub fn parse_tables(text: &str) -> Result<(String, Vec<Table>), FmtError> {
    let mut header = String::new();
    let mut tables: Vec<Table> = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("%T\t") {
            tables.push(Table {
                name: rest.trim().to_string(),
                fields: Vec::new(),
                rows: Vec::new(),
            });
        } else if let Some(rest) = line.strip_prefix("%F\t") {
            if let Some(t) = tables.last_mut() {
                t.fields = rest.split('\t').map(|s| s.to_string()).collect();
            }
        } else if let Some(rest) = line.strip_prefix("%R\t") {
            if let Some(t) = tables.last_mut() {
                t.rows
                    .push(rest.split('\t').map(|s| s.to_string()).collect());
            }
        } else if line.starts_with("ERMHDR") {
            header = line.to_string();
        }
    }
    if header.is_empty() && tables.is_empty() {
        return Err(FmtError::Parse(
            "not an XER file: no ERMHDR header or %T tables".into(),
        ));
    }
    Ok((header, tables))
}

fn num(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok()
}

fn excel_date(n: i64) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(1899, 12, 30).map(|d| d + Duration::days(n))
}

/// Parse P6 `clndr_data`: `(0||DaysOfWeek()((0||1()(...))...)(0||Exceptions()((0||0(d|43650)())...))`.
pub fn parse_clndr_data(data: &str) -> ([bool; 7], f64, Vec<CalException>) {
    let mut workdays = [false; 7];
    let mut hours = Vec::new();
    let day_re = Regex::new(r"\(0\|\|([1-7])\(\)").expect("regex");
    let time_re = Regex::new(r"(s|f)\|(\d{1,2}):(\d{2})\|(s|f)\|(\d{1,2}):(\d{2})").expect("regex");
    let exc_pos = data.find("Exceptions()").unwrap_or(data.len());
    let dow = data.find("DaysOfWeek()").unwrap_or(0);
    let week = &data[dow..exc_pos];
    let starts: Vec<(usize, usize)> = day_re
        .captures_iter(week)
        .filter_map(|c| Some((c.get(0)?.start(), c[1].parse::<usize>().ok()?)))
        .collect();
    for (k, &(pos, day)) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map(|x| x.0).unwrap_or(week.len());
        let seg = &week[pos..end];
        let mut h = 0.0;
        for c in time_re.captures_iter(seg) {
            let t1 = c[2].parse::<f64>().unwrap_or(0.0) + c[3].parse::<f64>().unwrap_or(0.0) / 60.0;
            let t2 = c[5].parse::<f64>().unwrap_or(0.0) + c[6].parse::<f64>().unwrap_or(0.0) / 60.0;
            let (s, f) = if &c[1] == "s" { (t1, t2) } else { (t2, t1) };
            let mut d = f - s;
            if d < 0.0 {
                d += 24.0;
            }
            if d == 0.0 {
                d = 24.0;
            }
            h += d;
        }
        // P6: 1 = Sunday … 7 = Saturday.
        let idx = (day + 5) % 7;
        if h > 0.0 {
            workdays[idx] = true;
            hours.push(h);
        }
    }
    let mut exceptions = Vec::new();
    if exc_pos < data.len() {
        let exc = &data[exc_pos..];
        let d_re = Regex::new(r"\(d\|(\d+)\)").expect("regex");
        let marks: Vec<(usize, i64)> = d_re
            .captures_iter(exc)
            .filter_map(|c| Some((c.get(0)?.end(), c[1].parse::<i64>().ok()?)))
            .collect();
        for (k, &(pos, serial)) in marks.iter().enumerate() {
            let end = marks.get(k + 1).map(|x| x.0).unwrap_or(exc.len());
            let seg = &exc[pos..end];
            if let Some(d) = excel_date(serial) {
                exceptions.push(CalException {
                    from: d,
                    to: d,
                    working: time_re.is_match(seg.split("(d|").next().unwrap_or("")),
                });
            }
        }
    }
    let hpd = if hours.is_empty() {
        0.0
    } else {
        hours.iter().sum::<f64>() / hours.len() as f64
    };
    (workdays, hpd, exceptions)
}

pub fn read(bytes: &[u8], project_sel: Option<&str>) -> Result<Schedule, FmtError> {
    let text = decode(bytes);
    let (_hdr, tables) = parse_tables(&text)?;
    let t = |n: &str| tables.iter().find(|t| t.name == n);
    let mut s = Schedule {
        format: "xer",
        ..Default::default()
    };

    let proj = t("PROJECT").ok_or_else(|| FmtError::Parse("XER has no PROJECT table".into()))?;
    let prow = match project_sel {
        Some(sel) => proj
            .rows
            .iter()
            .find(|r| proj.get(r, "proj_id") == sel || proj.get(r, "proj_short_name") == sel)
            .ok_or_else(|| FmtError::Args(format!("project {sel:?} not in this XER")))?,
        None => proj
            .rows
            .iter()
            .find(|r| proj.get(r, "project_flag") != "N")
            .or(proj.rows.first())
            .ok_or_else(|| FmtError::Parse("PROJECT table is empty".into()))?,
    };
    if proj.rows.len() > 1 {
        s.warnings.push(format!(
            "XER holds {} projects; showing {} (pass args.project to choose)",
            proj.rows.len(),
            proj.get(prow, "proj_short_name")
        ));
    }
    let pid = proj.get(prow, "proj_id").to_string();
    s.project.id = pid.clone();
    s.project.name = proj.get(prow, "proj_short_name").to_string();
    s.project.start = parse_dt(proj.get(prow, "plan_start_date"));
    s.project.finish = parse_dt(proj.get(prow, "scd_end_date"))
        .or_else(|| parse_dt(proj.get(prow, "plan_end_date")));
    s.project.status_date = parse_dt(proj.get(prow, "last_recalc_date"));
    let pcal = proj.get(prow, "clndr_id");
    s.project.calendar = (!pcal.is_empty()).then(|| pcal.to_string());
    if let Some(wbs) = t("PROJWBS") {
        for r in wbs.rows.iter().filter(|r| wbs.get(r, "proj_id") == pid) {
            if wbs.get(r, "proj_node_flag") == "Y" {
                if !wbs.get(r, "wbs_name").is_empty() {
                    s.project.name = format!("{} - {}", s.project.name, wbs.get(r, "wbs_name"));
                }
                continue;
            }
            let parent = wbs.get(r, "parent_wbs_id");
            s.wbs.push(Wbs {
                id: wbs.get(r, "wbs_id").into(),
                parent: (!parent.is_empty()).then(|| parent.to_string()),
                code: wbs.get(r, "wbs_short_name").into(),
                name: wbs.get(r, "wbs_name").into(),
            });
        }
        let ids: std::collections::HashSet<String> = s.wbs.iter().map(|w| w.id.clone()).collect();
        for w in &mut s.wbs {
            if w.parent.as_ref().is_some_and(|p| !ids.contains(p)) {
                w.parent = None;
            }
        }
    }
    let mut cal_hpd: HashMap<String, f64> = HashMap::new();
    if let Some(cal) = t("CALENDAR") {
        for r in &cal.rows {
            let cp = cal.get(r, "proj_id");
            if !cp.is_empty() && cp != pid {
                continue;
            }
            let (workdays, hpd, exceptions) = parse_clndr_data(cal.get(r, "clndr_data"));
            let hpd = num(cal.get(r, "day_hr_cnt"))
                .filter(|h| *h > 0.0)
                .unwrap_or(if hpd > 0.0 { hpd } else { 8.0 });
            let id = cal.get(r, "clndr_id").to_string();
            cal_hpd.insert(id.clone(), hpd);
            s.calendars.push(Calendar {
                id,
                name: cal.get(r, "clndr_name").into(),
                workdays,
                hours_per_day: hpd,
                exceptions,
            });
            if s.project.calendar.is_none() && cal.get(r, "default_flag") == "Y" {
                s.project.calendar = Some(cal.get(r, "clndr_id").into());
            }
        }
    }
    s.project.hours_per_day = s
        .project
        .calendar
        .as_ref()
        .and_then(|c| cal_hpd.get(c).copied())
        .unwrap_or(8.0);
    let phpd = s.project.hours_per_day;
    let hpd_of = |c: &str| cal_hpd.get(c).copied().unwrap_or(phpd);

    let task = t("TASK").ok_or_else(|| FmtError::Parse("XER has no TASK table".into()))?;
    for r in task.rows.iter().filter(|r| task.get(r, "proj_id") == pid) {
        let mut a = Activity::new(task.get(r, "task_id"));
        a.code = task.get(r, "task_code").into();
        a.name = task.get(r, "task_name").into();
        let w = task.get(r, "wbs_id");
        a.wbs = s.wbs.iter().any(|x| x.id == w).then(|| w.to_string());
        let cal = task.get(r, "clndr_id");
        a.calendar = (!cal.is_empty()).then(|| cal.to_string());
        let hpd = hpd_of(cal);
        a.kind = match task.get(r, "task_type") {
            "TT_Mile" | "TT_FinMile" => Kind::Milestone,
            "TT_LOE" => Kind::Loe,
            "TT_WBS" => Kind::Summary,
            _ => Kind::Task,
        };
        a.actual_start = parse_dt(task.get(r, "act_start_date"));
        a.actual_finish = parse_dt(task.get(r, "act_end_date"));
        a.start = a
            .actual_start
            .or_else(|| parse_dt(task.get(r, "restart_date")))
            .or_else(|| parse_dt(task.get(r, "early_start_date")))
            .or_else(|| parse_dt(task.get(r, "target_start_date")));
        a.finish = a
            .actual_finish
            .or_else(|| parse_dt(task.get(r, "reend_date")))
            .or_else(|| parse_dt(task.get(r, "early_end_date")))
            .or_else(|| parse_dt(task.get(r, "target_end_date")));
        a.baseline_start = parse_dt(task.get(r, "target_start_date"));
        a.baseline_finish = parse_dt(task.get(r, "target_end_date"));
        let target = num(task.get(r, "target_drtn_hr_cnt")).unwrap_or(0.0);
        let remain = num(task.get(r, "remain_drtn_hr_cnt"));
        a.duration = target / hpd;
        a.remaining = remain.map(|h| h / hpd);
        a.pct = match task.get(r, "complete_pct_type") {
            "CP_Phys" => num(task.get(r, "phys_complete_pct")).unwrap_or(0.0),
            "CP_Units" => {
                let act = num(task.get(r, "act_work_qty")).unwrap_or(0.0);
                let rem = num(task.get(r, "remain_work_qty")).unwrap_or(0.0);
                if act + rem > 0.0 {
                    100.0 * act / (act + rem)
                } else {
                    0.0
                }
            }
            _ => {
                if target > 0.0 {
                    (100.0 * (target - remain.unwrap_or(target)) / target).clamp(0.0, 100.0)
                } else {
                    0.0
                }
            }
        };
        if task.get(r, "status_code") == "TK_Complete" {
            a.pct = 100.0;
        }
        let ck = match task.get(r, "cstr_type") {
            "CS_MSO" => Some(CKind::Mso),
            "CS_MEO" => Some(CKind::Mfo),
            "CS_MANDSTART" => Some(CKind::Mso),
            "CS_MANDFIN" => Some(CKind::Mfo),
            "CS_MSOA" => Some(CKind::Snet),
            "CS_MSOB" => Some(CKind::Snlt),
            "CS_MEOA" => Some(CKind::Fnet),
            "CS_MEOB" => Some(CKind::Fnlt),
            "CS_ALAP" => Some(CKind::Alap),
            _ => None,
        };
        a.constraint = ck.map(|k| (k, parse_dt(task.get(r, "cstr_date"))));
        a.stored_tf = num(task.get(r, "total_float_hr_cnt")).map(|h| h / hpd);
        a.stored_ff = num(task.get(r, "free_float_hr_cnt")).map(|h| h / hpd);
        if a.status() == "complete" {
            a.stored_tf = None;
            a.stored_ff = None;
        }
        s.activities.push(a);
    }
    let ids: std::collections::HashSet<String> =
        s.activities.iter().map(|a| a.uid.clone()).collect();
    if let Some(p) = t("TASKPRED") {
        for r in &p.rows {
            let (pred, succ) = (p.get(r, "pred_task_id"), p.get(r, "task_id"));
            if !ids.contains(succ) && !ids.contains(pred) {
                continue;
            }
            if !ids.contains(succ) || !ids.contains(pred) {
                s.warnings.push(format!(
                    "relationship {pred}->{succ} crosses to another project; ignored"
                ));
                continue;
            }
            let lag = num(p.get(r, "lag_hr_cnt")).unwrap_or(0.0) / s.project.hours_per_day;
            s.relations.push(Relation {
                pred: pred.into(),
                succ: succ.into(),
                kind: RelKind::parse(p.get(r, "pred_type")).unwrap_or(RelKind::Fs),
                lag,
            });
        }
    }
    if let Some(rs) = t("RSRC") {
        for r in &rs.rows {
            let name = rs.get(r, "rsrc_name");
            s.resources.push(Resource {
                id: rs.get(r, "rsrc_id").into(),
                name: if name.is_empty() {
                    rs.get(r, "rsrc_short_name").into()
                } else {
                    name.into()
                },
                kind: rs.get(r, "rsrc_type").into(),
            });
        }
    }
    if let Some(tr) = t("TASKRSRC") {
        for r in tr
            .rows
            .iter()
            .filter(|r| ids.contains(tr.get(r, "task_id")))
        {
            s.assignments.push(Assignment {
                activity: tr.get(r, "task_id").into(),
                resource: tr.get(r, "rsrc_id").into(),
                units: num(tr.get(r, "target_qty")),
            });
        }
    }
    Ok(s)
}

// ---------------- writer ----------------

fn xdt(d: Option<Dt>) -> String {
    d.map(|d| d.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

fn excel_serial(d: NaiveDate) -> i64 {
    NaiveDate::from_ymd_opt(1899, 12, 30)
        .map(|e| (d - e).num_days())
        .unwrap_or(0)
}

pub fn clndr_data(c: &Calendar) -> String {
    let start = 8.0f64;
    let fin = start + c.hours_per_day.clamp(0.5, 24.0);
    let hm = |h: f64| {
        format!(
            "{:02}:{:02}",
            (h.floor() as u32).min(23),
            ((h.fract() * 60.0).round() as u32).min(59)
        )
    };
    let mut o = String::from("(0||CalendarData()((0||DaysOfWeek()(");
    for p6day in 1..=7usize {
        let idx = (p6day + 5) % 7;
        if c.workdays[idx] {
            let _ = write!(
                o,
                "(0||{p6day}()((0||0(s|{}|f|{})())))",
                hm(start),
                hm(fin.min(23.99))
            );
        } else {
            let _ = write!(o, "(0||{p6day}()())");
        }
    }
    o.push_str("))(0||VIEW(ShowTotal|Y)())(0||Exceptions()(");
    let mut k = 0;
    for e in &c.exceptions {
        let mut d = e.from;
        while d <= e.to && k < 5000 {
            if e.working {
                let _ = write!(
                    o,
                    "(0||{k}(d|{})((0||0(s|{}|f|{})())))",
                    excel_serial(d),
                    hm(start),
                    hm(fin.min(23.99))
                );
            } else {
                let _ = write!(o, "(0||{k}(d|{})())", excel_serial(d));
            }
            k += 1;
            d += Duration::days(1);
        }
    }
    o.push_str(")))");
    o
}

fn table(out: &mut String, name: &str, fields: &[&str], rows: &[Vec<String>]) {
    let _ = writeln!(out, "%T\t{name}");
    let _ = writeln!(out, "%F\t{}", fields.join("\t"));
    for r in rows {
        let _ = writeln!(
            out,
            "%R\t{}",
            r.iter().map(|x| clean(x)).collect::<Vec<_>>().join("\t")
        );
    }
}

/// Write a P6-importable XER (PROJECT, CALENDAR, PROJWBS, TASK, TASKPRED, RSRC, TASKRSRC).
pub fn write(s: &Schedule) -> Vec<u8> {
    let hpd = s.hours_per_day();
    let mut o = String::new();
    let today = chrono::Local::now().date_naive();
    let _ = writeln!(
        o,
        "ERMHDR\t19.12\t{}\tProject\tadmin\ttheuth\tdbxDatabaseNoName\tProject Management\tUSD",
        today.format("%Y-%m-%d")
    );
    // Calendars: numeric ids.
    let mut cal_map: HashMap<String, String> = HashMap::new();
    let mut cal_rows = Vec::new();
    let cals: Vec<Calendar> = if s.calendars.is_empty() {
        vec![s.default_calendar()]
    } else {
        s.calendars.clone()
    };
    let default_cal = s
        .project
        .calendar
        .clone()
        .unwrap_or_else(|| cals[0].id.clone());
    for (k, c) in cals.iter().enumerate() {
        let id = (k + 1).to_string();
        cal_map.insert(c.id.clone(), id.clone());
        let ch = if c.hours_per_day > 0.0 {
            c.hours_per_day
        } else {
            hpd
        };
        let wk = ch * c.workdays.iter().filter(|w| **w).count() as f64;
        cal_rows.push(vec![
            id,
            if c.id == default_cal { "Y" } else { "N" }.into(),
            c.name.clone(),
            String::new(),
            String::new(),
            "CA_Base".into(),
            format!("{ch}"),
            format!("{wk}"),
            format!("{}", (wk * 4.3).round()),
            format!("{}", (wk * 52.0).round()),
            "N".into(),
            clndr_data(c),
        ]);
    }
    let pcal = cal_map
        .get(&default_cal)
        .cloned()
        .unwrap_or_else(|| "1".into());
    let short = {
        let n: String = s
            .project
            .name
            .chars()
            .filter(|c| !c.is_control())
            .take(40)
            .collect();
        if n.trim().is_empty() {
            "THEUTH".to_string()
        } else {
            n
        }
    };
    let proj_fields = [
        "proj_id",
        "fy_start_month_num",
        "proj_short_name",
        "clndr_id",
        "plan_start_date",
        "plan_end_date",
        "scd_end_date",
        "last_recalc_date",
        "def_duration_type",
        "task_code_base",
        "task_code_step",
        "def_task_type",
        "critical_path_type",
        "def_complete_pct_type",
        "project_flag",
        "guid",
    ];
    let start = s
        .project
        .start
        .or_else(|| s.activities.iter().filter_map(|a| a.start).min());
    let finish = s
        .project
        .finish
        .or_else(|| s.activities.iter().filter_map(|a| a.finish).max());
    let prow = vec![
        "1".into(),
        "1".into(),
        short.clone(),
        pcal.clone(),
        xdt(start),
        xdt(finish),
        xdt(finish),
        xdt(s.project.status_date.or(start)),
        "DT_FixedDUR2".into(),
        "1000".into(),
        "10".into(),
        "TT_Task".into(),
        "CT_TotFloat".into(),
        "CP_Drtn".into(),
        "Y".into(),
        String::new(),
    ];
    table(&mut o, "PROJECT", &proj_fields, &[prow]);
    table(
        &mut o,
        "CALENDAR",
        &[
            "clndr_id",
            "default_flag",
            "clndr_name",
            "proj_id",
            "base_clndr_id",
            "clndr_type",
            "day_hr_cnt",
            "week_hr_cnt",
            "month_hr_cnt",
            "year_hr_cnt",
            "rsrc_private",
            "clndr_data",
        ],
        &cal_rows,
    );
    // WBS: root project node 100, then nodes 101..
    let mut wbs_map: HashMap<String, String> = HashMap::new();
    for (k, w) in s.wbs.iter().enumerate() {
        wbs_map.insert(w.id.clone(), (101 + k).to_string());
    }
    let mut wbs_rows = vec![vec![
        "100".into(),
        "1".into(),
        "0".into(),
        "Y".into(),
        short.clone(),
        s.project.name.clone(),
        String::new(),
        "WS_Open".into(),
    ]];
    for (k, w) in s.wbs.iter().enumerate() {
        let parent = w
            .parent
            .as_ref()
            .and_then(|p| wbs_map.get(p))
            .cloned()
            .unwrap_or_else(|| "100".into());
        let code = if w.code.is_empty() {
            format!("W{}", k + 1)
        } else {
            w.code.rsplit('.').next().unwrap_or(&w.code).to_string()
        };
        wbs_rows.push(vec![
            (101 + k).to_string(),
            "1".into(),
            ((k + 1) * 10).to_string(),
            "N".into(),
            code,
            w.name.clone(),
            parent,
            "WS_Open".into(),
        ]);
    }
    table(
        &mut o,
        "PROJWBS",
        &[
            "wbs_id",
            "proj_id",
            "seq_num",
            "proj_node_flag",
            "wbs_short_name",
            "wbs_name",
            "parent_wbs_id",
            "status_code",
        ],
        &wbs_rows,
    );
    // Tasks.
    let mut task_map: HashMap<String, String> = HashMap::new();
    let mut task_rows = Vec::new();
    for (k, a) in s.activities.iter().enumerate() {
        if a.kind == Kind::Summary {
            continue;
        }
        let id = (1000 + k).to_string();
        task_map.insert(a.uid.clone(), id.clone());
        let ahpd = a
            .calendar
            .as_ref()
            .and_then(|c| s.calendars.iter().find(|x| &x.id == c))
            .map(|c| c.hours_per_day)
            .filter(|h| *h > 0.0)
            .unwrap_or(hpd);
        let target = a.duration * ahpd;
        let status = match a.status() {
            "complete" => "TK_Complete",
            "in_progress" => "TK_Active",
            _ => "TK_NotStart",
        };
        let remain = match a.status() {
            "complete" => 0.0,
            _ => a
                .remaining
                .map(|r| r * ahpd)
                .unwrap_or(target * (1.0 - a.pct / 100.0)),
        };
        let ttype = match a.kind {
            Kind::Milestone => {
                if a.constraint
                    .is_some_and(|(k, _)| matches!(k, CKind::Mfo | CKind::Fnet | CKind::Fnlt))
                {
                    "TT_FinMile"
                } else {
                    "TT_Mile"
                }
            }
            Kind::Loe => "TT_LOE",
            _ => "TT_Task",
        };
        let (ctype, cdate) = match a.constraint {
            Some((k, d)) => (
                match k {
                    CKind::Mso => "CS_MSO",
                    CKind::Mfo => "CS_MEO",
                    CKind::Snet => "CS_MSOA",
                    CKind::Snlt => "CS_MSOB",
                    CKind::Fnet => "CS_MEOA",
                    CKind::Fnlt => "CS_MEOB",
                    CKind::Alap => "CS_ALAP",
                    CKind::Asap => "",
                },
                xdt(d),
            ),
            None => ("", String::new()),
        };
        let code = if a.code.is_empty() {
            format!("A{}", 1000 + k * 10)
        } else {
            a.code.clone()
        };
        let cal = a
            .calendar
            .as_ref()
            .and_then(|c| cal_map.get(c))
            .cloned()
            .unwrap_or_else(|| pcal.clone());
        let wbs = a
            .wbs
            .as_ref()
            .and_then(|w| wbs_map.get(w))
            .cloned()
            .unwrap_or_else(|| "100".into());
        let not_started = a.status() == "not_started";
        task_rows.push(vec![
            id,
            "1".into(),
            wbs,
            cal,
            format!("{}", a.pct.round()),
            "CP_Drtn".into(),
            ttype.into(),
            "DT_FixedDUR2".into(),
            status.into(),
            code,
            a.name.clone(),
            a.stored_tf
                .map(|t| format!("{}", (t * ahpd).round()))
                .unwrap_or_default(),
            a.stored_ff
                .map(|t| format!("{}", (t * ahpd).round()))
                .unwrap_or_default(),
            format!("{}", round2(remain)),
            format!("{}", round2(target)),
            cdate,
            xdt(a.actual_start),
            xdt(a.actual_finish),
            xdt(if not_started {
                a.start
            } else {
                a.actual_start.or(a.start)
            }),
            xdt(a.finish),
            xdt(a.baseline_start.or(a.start)),
            xdt(a.baseline_finish.or(a.finish)),
            if a.status() == "complete" {
                String::new()
            } else {
                xdt(if not_started {
                    a.start
                } else {
                    s.project.status_date.or(a.start)
                })
            },
            if a.status() == "complete" {
                String::new()
            } else {
                xdt(a.finish)
            },
            ctype.into(),
            "PT_Normal".into(),
        ]);
    }
    table(
        &mut o,
        "TASK",
        &[
            "task_id",
            "proj_id",
            "wbs_id",
            "clndr_id",
            "phys_complete_pct",
            "complete_pct_type",
            "task_type",
            "duration_type",
            "status_code",
            "task_code",
            "task_name",
            "total_float_hr_cnt",
            "free_float_hr_cnt",
            "remain_drtn_hr_cnt",
            "target_drtn_hr_cnt",
            "cstr_date",
            "act_start_date",
            "act_end_date",
            "early_start_date",
            "early_end_date",
            "target_start_date",
            "target_end_date",
            "restart_date",
            "reend_date",
            "cstr_type",
            "priority_type",
        ],
        &task_rows,
    );
    let mut pred_rows = Vec::new();
    for (k, r) in s.relations.iter().enumerate() {
        let (Some(p), Some(q)) = (task_map.get(&r.pred), task_map.get(&r.succ)) else {
            continue;
        };
        pred_rows.push(vec![
            (5000 + k).to_string(),
            q.clone(),
            p.clone(),
            "1".into(),
            "1".into(),
            format!("PR_{}", r.kind.label()),
            format!("{}", round2(r.lag * hpd)),
        ]);
    }
    table(
        &mut o,
        "TASKPRED",
        &[
            "task_pred_id",
            "task_id",
            "pred_task_id",
            "proj_id",
            "pred_proj_id",
            "pred_type",
            "lag_hr_cnt",
        ],
        &pred_rows,
    );
    if !s.resources.is_empty() {
        let mut rmap = HashMap::new();
        let rows: Vec<Vec<String>> = s
            .resources
            .iter()
            .enumerate()
            .map(|(k, r)| {
                let id = (200 + k).to_string();
                rmap.insert(r.id.clone(), id.clone());
                let short: String = r
                    .name
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .take(20)
                    .collect();
                let rt = if r.kind.contains("Mat") || r.kind == "0" {
                    "RT_Mat"
                } else if r.kind.contains("Equip") {
                    "RT_Equip"
                } else {
                    "RT_Labor"
                };
                vec![
                    id,
                    if short.is_empty() {
                        format!("R{k}")
                    } else {
                        short
                    },
                    r.name.clone(),
                    rt.into(),
                    pcal.clone(),
                ]
            })
            .collect();
        table(
            &mut o,
            "RSRC",
            &[
                "rsrc_id",
                "rsrc_short_name",
                "rsrc_name",
                "rsrc_type",
                "clndr_id",
            ],
            &rows,
        );
        let arows: Vec<Vec<String>> = s
            .assignments
            .iter()
            .enumerate()
            .filter_map(|(k, a)| {
                Some(vec![
                    (7000 + k).to_string(),
                    task_map.get(&a.activity)?.clone(),
                    "1".into(),
                    rmap.get(&a.resource)?.clone(),
                    a.units.map(|u| format!("{u}")).unwrap_or_default(),
                ])
            })
            .collect();
        table(
            &mut o,
            "TASKRSRC",
            &["taskrsrc_id", "task_id", "proj_id", "rsrc_id", "target_qty"],
            &arows,
        );
    }
    o.push_str("%E\n");
    encode(&o)
}

// ---------------- in-place edit (writes a copy) ----------------

pub struct XerDoc {
    pub lines: Vec<String>,
    crlf: bool,
}

impl XerDoc {
    pub fn parse(bytes: &[u8]) -> Self {
        let text = decode(bytes);
        let crlf = text.contains("\r\n");
        XerDoc {
            lines: text
                .lines()
                .map(|l| l.trim_end_matches('\r').to_string())
                .collect(),
            crlf,
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let nl = if self.crlf { "\r\n" } else { "\n" };
        let mut s = self.lines.join(nl);
        s.push_str(nl);
        encode(&s)
    }

    /// (line of %T, fields, row line indices) for a table.
    fn table(&self, name: &str) -> Option<(usize, Vec<String>, Vec<usize>)> {
        let t = self
            .lines
            .iter()
            .position(|l| l.trim_end() == format!("%T\t{name}"))?;
        let mut fields = Vec::new();
        let mut rows = Vec::new();
        for (i, l) in self.lines.iter().enumerate().skip(t + 1) {
            if l.starts_with("%T") || l.starts_with("%E") {
                break;
            }
            if let Some(f) = l.strip_prefix("%F\t") {
                fields = f.split('\t').map(String::from).collect();
            } else if l.starts_with("%R\t") {
                rows.push(i);
            }
        }
        Some((t, fields, rows))
    }

    fn cells(&self, line: usize) -> Vec<String> {
        self.lines[line]
            .strip_prefix("%R\t")
            .unwrap_or("")
            .split('\t')
            .map(String::from)
            .collect()
    }

    fn set_cells(&mut self, line: usize, cells: &[String]) {
        self.lines[line] = format!("%R\t{}", cells.join("\t"));
    }

    /// Set fields of the TASK row whose task_id or task_code equals `key`. Returns the task_id.
    pub fn set_task(&mut self, key: &str, updates: &[(&str, String)]) -> Result<String, FmtError> {
        let (_, fields, rows) = self
            .table("TASK")
            .ok_or_else(|| FmtError::Parse("no TASK table".into()))?;
        let col = |f: &str| fields.iter().position(|x| x == f);
        let (ci, cc) = (col("task_id"), col("task_code"));
        let line = rows
            .iter()
            .copied()
            .find(|&l| {
                let c = self.cells(l);
                ci.and_then(|i| c.get(i)).is_some_and(|v| v == key)
                    || cc.and_then(|i| c.get(i)).is_some_and(|v| v == key)
            })
            .ok_or_else(|| FmtError::Args(format!("activity {key:?} not found in TASK")))?;
        let mut cells = self.cells(line);
        if cells.len() < fields.len() {
            cells.resize(fields.len(), String::new());
        }
        for (f, v) in updates {
            if let Some(i) = col(f) {
                cells[i] = v.clone();
            }
        }
        let id = ci.and_then(|i| cells.get(i)).cloned().unwrap_or_default();
        self.set_cells(line, &cells);
        Ok(id)
    }

    pub fn task_field(&self, task_id: &str, field: &str) -> Option<String> {
        let (_, fields, rows) = self.table("TASK")?;
        let ci = fields.iter().position(|x| x == "task_id")?;
        let fi = fields.iter().position(|x| x == field)?;
        rows.iter()
            .map(|&l| self.cells(l))
            .find(|c| c.get(ci).is_some_and(|v| v == task_id))
            .and_then(|c| c.get(fi).cloned())
    }

    pub fn add_pred(
        &mut self,
        succ: &str,
        pred: &str,
        kind: RelKind,
        lag_hours: f64,
    ) -> Result<(), FmtError> {
        let proj_of = |doc: &XerDoc, id: &str| doc.task_field(id, "proj_id").unwrap_or_default();
        let (sp, pp) = (proj_of(self, succ), proj_of(self, pred));
        match self.table("TASKPRED") {
            Some((_, fields, rows)) => {
                let col = |f: &str| fields.iter().position(|x| x == f);
                let max_id = rows
                    .iter()
                    .filter_map(|&l| {
                        col("task_pred_id")
                            .and_then(|i| self.cells(l).get(i).and_then(|v| v.parse::<i64>().ok()))
                    })
                    .max()
                    .unwrap_or(0);
                let mut cells = vec![String::new(); fields.len()];
                let mut put = |f: &str, v: String| {
                    if let Some(i) = col(f) {
                        cells[i] = v;
                    }
                };
                put("task_pred_id", (max_id + 1).to_string());
                put("task_id", succ.into());
                put("pred_task_id", pred.into());
                put("proj_id", sp);
                put("pred_proj_id", pp);
                put("pred_type", format!("PR_{}", kind.label()));
                put("lag_hr_cnt", format!("{}", round2(lag_hours)));
                let at = rows.last().map(|l| l + 1).unwrap_or_else(|| {
                    self.lines
                        .iter()
                        .position(|l| {
                            l.starts_with("%F\tpred") || l.starts_with("%F\ttask_pred_id")
                        })
                        .map(|x| x + 1)
                        .unwrap_or(self.lines.len())
                });
                self.lines.insert(at, format!("%R\t{}", cells.join("\t")));
            }
            None => {
                let at = self
                    .lines
                    .iter()
                    .position(|l| l.starts_with("%E"))
                    .unwrap_or(self.lines.len());
                let rows = [
                    "%T\tTASKPRED".to_string(),
                    "%F\ttask_pred_id\ttask_id\tpred_task_id\tproj_id\tpred_proj_id\tpred_type\tlag_hr_cnt".to_string(),
                    format!("%R\t1\t{succ}\t{pred}\t{sp}\t{pp}\tPR_{}\t{}", kind.label(), round2(lag_hours)),
                ];
                for (k, r) in rows.into_iter().enumerate() {
                    self.lines.insert(at + k, r);
                }
            }
        }
        Ok(())
    }

    pub fn remove_pred(&mut self, succ: &str, pred: &str) -> usize {
        let Some((_, fields, rows)) = self.table("TASKPRED") else {
            return 0;
        };
        let (Some(ti), Some(pi)) = (
            fields.iter().position(|x| x == "task_id"),
            fields.iter().position(|x| x == "pred_task_id"),
        ) else {
            return 0;
        };
        let kill: Vec<usize> = rows
            .into_iter()
            .filter(|&l| {
                let c = self.cells(l);
                c.get(ti).is_some_and(|v| v == succ) && c.get(pi).is_some_and(|v| v == pred)
            })
            .collect();
        for &l in kill.iter().rev() {
            self.lines.remove(l);
        }
        kill.len()
    }
}
