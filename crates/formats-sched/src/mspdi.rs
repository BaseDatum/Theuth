//! Microsoft Project MSPDI XML ("Save as XML"): reader, writer and surgical editor.

use std::collections::HashMap;
use std::fmt::Write as _;

use chrono::NaiveDate;
use roxmltree::{Document, Node};

use crate::model::*;
use formats::FmtError;

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
}

fn text<'a>(n: Node<'a, '_>, name: &str) -> &'a str {
    child(n, name)
        .and_then(|c| c.text())
        .map(str::trim)
        .unwrap_or("")
}

fn num(n: Node, name: &str) -> Option<f64> {
    text(n, name).parse().ok()
}

/// ISO 8601 duration `PT8H0M0S` / `P1DT2H` → hours.
pub fn iso_hours(s: &str) -> Option<f64> {
    let s = s.trim();
    let rest = s.strip_prefix('-').unwrap_or(s);
    let neg = rest.len() != s.len();
    let rest = rest.strip_prefix('P')?;
    let mut h = 0.0;
    let mut numb = String::new();
    let mut in_time = false;
    for c in rest.chars() {
        match c {
            'T' => in_time = true,
            '0'..='9' | '.' => numb.push(c),
            _ => {
                let v: f64 = numb.parse().unwrap_or(0.0);
                numb.clear();
                h += match (c, in_time) {
                    ('Y', false) => v * 365.0 * 24.0,
                    ('M', false) => v * 30.0 * 24.0,
                    ('W', false) => v * 7.0 * 24.0,
                    ('D', _) => v * 24.0,
                    ('H', true) => v,
                    ('M', true) => v / 60.0,
                    ('S', true) => v / 3600.0,
                    _ => 0.0,
                };
            }
        }
    }
    Some(if neg { -h } else { h })
}

pub fn read(src: &str) -> Result<Schedule, FmtError> {
    let doc = Document::parse(src).map_err(|e| FmtError::Parse(format!("MSPDI XML: {e}")))?;
    let root = doc.root_element();
    if root.tag_name().name() != "Project" {
        return Err(FmtError::Parse(
            "MSPDI root element must be <Project>".into(),
        ));
    }
    let mut s = Schedule {
        format: "mspdi",
        ..Default::default()
    };
    let mpd = num(root, "MinutesPerDay")
        .filter(|m| *m > 0.0)
        .unwrap_or(480.0);
    s.project.hours_per_day = mpd / 60.0;
    let title = text(root, "Title");
    s.project.name = if title.is_empty() {
        text(root, "Name").to_string()
    } else {
        title.to_string()
    };
    s.project.start = parse_dt(text(root, "StartDate"));
    s.project.finish = parse_dt(text(root, "FinishDate"));
    s.project.status_date = parse_dt(text(root, "StatusDate"));
    let cal = text(root, "CalendarUID");
    s.project.calendar = (!cal.is_empty()).then(|| cal.to_string());
    // Hours per working day: minutes-per-day drives durations, links and slack.
    let hpd = s.project.hours_per_day;

    if let Some(cals) = child(root, "Calendars") {
        let mut raw: Vec<(Calendar, Option<String>, [Option<bool>; 7])> = Vec::new();
        for c in cals
            .children()
            .filter(|c| c.tag_name().name() == "Calendar")
        {
            let mut cal = Calendar {
                id: text(c, "UID").into(),
                name: text(c, "Name").into(),
                workdays: [false; 7],
                hours_per_day: hpd,
                exceptions: Vec::new(),
            };
            let mut days: [Option<bool>; 7] = [None; 7];
            if let Some(wd) = child(c, "WeekDays") {
                for d in wd.children().filter(|d| d.tag_name().name() == "WeekDay") {
                    let ty: usize = text(d, "DayType").parse().unwrap_or(99);
                    let working = text(d, "DayWorking") == "1";
                    if (1..=7).contains(&ty) {
                        days[(ty + 5) % 7] = Some(working);
                    } else if ty == 0 {
                        // Project 2003-era exceptions live in WeekDays with DayType 0.
                        if let Some(tp) = child(d, "TimePeriod")
                            && let (Some(f), Some(t)) =
                                (parse_dt(text(tp, "FromDate")), parse_dt(text(tp, "ToDate")))
                        {
                            cal.exceptions.push(CalException {
                                from: f.date(),
                                to: end_date(t),
                                working,
                            });
                        }
                    }
                }
            }
            if let Some(ex) = child(c, "Exceptions") {
                for e in ex.children().filter(|d| d.tag_name().name() == "Exception") {
                    if let Some(tp) = child(e, "TimePeriod")
                        && let (Some(f), Some(t)) =
                            (parse_dt(text(tp, "FromDate")), parse_dt(text(tp, "ToDate")))
                    {
                        cal.exceptions.push(CalException {
                            from: f.date(),
                            to: end_date(t),
                            working: text(e, "DayWorking") == "1",
                        });
                    }
                }
            }
            let base = text(c, "BaseCalendarUID");
            let base = (!base.is_empty() && base != "-1" && text(c, "IsBaseCalendar") != "1")
                .then(|| base.to_string());
            raw.push((cal, base, days));
        }
        // Resolve inherited weekdays from base calendars.
        let snapshot: HashMap<String, [Option<bool>; 7]> =
            raw.iter().map(|(c, _, d)| (c.id.clone(), *d)).collect();
        let bases: HashMap<String, Option<String>> = raw
            .iter()
            .map(|(c, b, _)| (c.id.clone(), b.clone()))
            .collect();
        for (cal, base, days) in raw {
            let mut wd = [true, true, true, true, true, false, false];
            for i in 0..7 {
                let mut v = days[i];
                let mut b = base.clone();
                let mut guard = 0;
                while v.is_none() && guard < 8 {
                    let Some(id) = b.clone() else { break };
                    v = snapshot.get(&id).and_then(|d| d[i]);
                    b = bases.get(&id).cloned().flatten();
                    guard += 1;
                }
                if let Some(v) = v {
                    wd[i] = v;
                }
            }
            s.calendars.push(Calendar {
                workdays: wd,
                ..cal
            });
        }
        // Only keep base calendars plus the project calendar (resource calendars clutter the overview).
    }

    let mut resources: HashMap<String, String> = HashMap::new();
    if let Some(rs) = child(root, "Resources") {
        for r in rs.children().filter(|c| c.tag_name().name() == "Resource") {
            let uid = text(r, "UID");
            let name = text(r, "Name");
            if uid == "0" || name.is_empty() {
                continue;
            }
            resources.insert(uid.into(), name.into());
            let kind = match text(r, "Type") {
                "0" => "Material",
                "2" => "Cost",
                _ => "Work",
            };
            s.resources.push(Resource {
                id: uid.into(),
                name: name.into(),
                kind: kind.into(),
            });
        }
    }

    // Tasks: summaries become WBS nodes, the rest activities.
    let mut stack: Vec<(i64, String)> = Vec::new();
    if let Some(ts) = child(root, "Tasks") {
        for t in ts.children().filter(|c| c.tag_name().name() == "Task") {
            let uid = text(t, "UID").to_string();
            if uid.is_empty() || text(t, "IsNull") == "1" {
                continue;
            }
            let level: i64 = text(t, "OutlineLevel").parse().unwrap_or(1);
            if level == 0 || uid == "0" && text(t, "Summary") == "1" && level == 0 {
                continue;
            }
            while stack.last().is_some_and(|(l, _)| *l >= level) {
                stack.pop();
            }
            let parent = stack.last().map(|(_, id)| id.clone());
            let wbs_code = {
                let w = text(t, "WBS");
                if w.is_empty() {
                    text(t, "OutlineNumber").to_string()
                } else {
                    w.to_string()
                }
            };
            if text(t, "Summary") == "1" {
                s.wbs.push(Wbs {
                    id: uid.clone(),
                    parent,
                    code: wbs_code,
                    name: text(t, "Name").into(),
                });
                stack.push((level, uid));
                continue;
            }
            let mut a = Activity::new(uid.clone());
            a.code = text(t, "ID").into();
            a.name = text(t, "Name").into();
            a.wbs = parent;
            a.kind = if text(t, "Milestone") == "1" {
                Kind::Milestone
            } else {
                Kind::Task
            };
            a.start = parse_dt(text(t, "Start"));
            a.finish = parse_dt(text(t, "Finish"));
            a.actual_start = parse_dt(text(t, "ActualStart"));
            a.actual_finish = parse_dt(text(t, "ActualFinish"));
            a.duration = iso_hours(text(t, "Duration")).unwrap_or(0.0) / hpd;
            if let Some(r) = iso_hours(text(t, "RemainingDuration")) {
                a.remaining = Some(r / hpd);
            }
            a.pct = num(t, "PercentComplete").unwrap_or(0.0);
            let cd = parse_dt(text(t, "ConstraintDate"));
            a.constraint = match text(t, "ConstraintType") {
                "1" => Some((CKind::Alap, None)),
                "2" => Some((CKind::Mso, cd)),
                "3" => Some((CKind::Mfo, cd)),
                "4" => Some((CKind::Snet, cd)),
                "5" => Some((CKind::Snlt, cd)),
                "6" => Some((CKind::Fnet, cd)),
                "7" => Some((CKind::Fnlt, cd)),
                _ => None,
            };
            let c = text(t, "CalendarUID");
            a.calendar = (!c.is_empty() && c != "-1").then(|| c.to_string());
            // Slack is stored in tenths of a minute.
            a.stored_tf = num(t, "TotalSlack").map(|v| v / 10.0 / 60.0 / hpd);
            a.stored_ff = num(t, "FreeSlack").map(|v| v / 10.0 / 60.0 / hpd);
            a.stored_critical = match text(t, "Critical") {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            };
            if a.status() == "complete" {
                a.stored_tf = None;
                a.stored_ff = None;
                a.stored_critical = None;
            }
            for b in t.children().filter(|c| c.tag_name().name() == "Baseline") {
                if text(b, "Number") == "0" || text(b, "Number").is_empty() {
                    a.baseline_start = parse_dt(text(b, "Start"));
                    a.baseline_finish = parse_dt(text(b, "Finish"));
                }
            }
            for l in t
                .children()
                .filter(|c| c.tag_name().name() == "PredecessorLink")
            {
                let kind = match text(l, "Type") {
                    "0" => RelKind::Ff,
                    "2" => RelKind::Sf,
                    "3" => RelKind::Ss,
                    _ => RelKind::Fs,
                };
                // LinkLag: tenths of minutes; LagFormat 19/20 (and elapsed variants) mean percent.
                let lag_raw = num(l, "LinkLag").unwrap_or(0.0);
                let lag = match text(l, "LagFormat") {
                    "19" | "20" => 0.0,
                    _ => lag_raw / 10.0 / 60.0 / hpd,
                };
                s.relations.push(Relation {
                    pred: text(l, "PredecessorUID").into(),
                    succ: uid.clone(),
                    kind,
                    lag,
                });
            }
            s.activities.push(a);
        }
    }
    // Relationships to summary tasks are recorded but kept out of CPM.
    let act: std::collections::HashSet<&str> =
        s.activities.iter().map(|a| a.uid.as_str()).collect();
    let summary_links = s
        .relations
        .iter()
        .filter(|r| !act.contains(r.pred.as_str()) || !act.contains(r.succ.as_str()))
        .count();
    if summary_links > 0 {
        s.warnings.push(format!("{summary_links} relationships attach to summary tasks; they are not used by the CPM pass"));
    }
    s.relations
        .retain(|r| act.contains(r.pred.as_str()) && act.contains(r.succ.as_str()));
    if let Some(asg) = child(root, "Assignments") {
        for a in asg
            .children()
            .filter(|c| c.tag_name().name() == "Assignment")
        {
            let r = text(a, "ResourceUID");
            if !resources.contains_key(r) {
                continue;
            }
            s.assignments.push(Assignment {
                activity: text(a, "TaskUID").into(),
                resource: r.into(),
                units: num(a, "Units"),
            });
        }
    }
    Ok(s)
}

/// MSPDI exception ToDate is e.g. `2003-01-07T23:59:00`; a midnight ToDate means the previous day.
fn end_date(t: Dt) -> NaiveDate {
    if t.time() == chrono::NaiveTime::MIN {
        t.date().pred_opt().unwrap_or(t.date())
    } else {
        t.date()
    }
}

// ---------------- writer ----------------

pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' && c != '\r' => {}
            c => o.push(c),
        }
    }
    o
}

fn iso(d: Dt) -> String {
    d.format("%Y-%m-%dT%H:%M:%S").to_string()
}

pub fn dur(hours: f64) -> String {
    let total_min = (hours * 60.0).round() as i64;
    format!("PT{}H{}M0S", total_min / 60, total_min % 60)
}

/// Write MSPDI that Microsoft Project opens. Activities become tasks; WBS nodes become summary tasks.
pub fn write(s: &Schedule) -> String {
    let hpd = s.hours_per_day();
    let mpd = (hpd * 60.0).round() as i64;
    let mut o = String::new();
    let start = s
        .project
        .start
        .or_else(|| s.activities.iter().filter_map(|a| a.start).min());
    let finish = s
        .project
        .finish
        .or_else(|| s.activities.iter().filter_map(|a| a.finish).max());
    o.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Project xmlns=\"http://schemas.microsoft.com/project\">\n");
    let _ = writeln!(
        o,
        "<SaveVersion>14</SaveVersion><Name>{}</Name><Title>{}</Title>",
        esc(&s.project.name),
        esc(&s.project.name)
    );
    let _ = writeln!(o, "<ScheduleFromStart>1</ScheduleFromStart>");
    if let Some(d) = start {
        let _ = writeln!(o, "<StartDate>{}</StartDate>", iso(d));
    }
    if let Some(d) = finish {
        let _ = writeln!(o, "<FinishDate>{}</FinishDate>", iso(d));
    }
    let cals: Vec<Calendar> = if s.calendars.is_empty() {
        vec![s.default_calendar()]
    } else {
        s.calendars.clone()
    };
    let mut cal_uid: HashMap<String, usize> = HashMap::new();
    for (k, c) in cals.iter().enumerate() {
        cal_uid.insert(c.id.clone(), k + 1);
    }
    let pcal = s
        .project
        .calendar
        .as_ref()
        .and_then(|c| cal_uid.get(c))
        .copied()
        .unwrap_or(1);
    let _ = writeln!(
        o,
        "<CalendarUID>{pcal}</CalendarUID><DefaultStartTime>08:00:00</DefaultStartTime><MinutesPerDay>{mpd}</MinutesPerDay><MinutesPerWeek>{}</MinutesPerWeek><DaysPerMonth>20</DaysPerMonth>",
        mpd * 5
    );
    if let Some(d) = s.project.status_date {
        let _ = writeln!(o, "<StatusDate>{}</StatusDate>", iso(d));
    }
    o.push_str("<Calendars>\n");
    for (k, c) in cals.iter().enumerate() {
        let _ = write!(
            o,
            "<Calendar><UID>{}</UID><Name>{}</Name><IsBaseCalendar>1</IsBaseCalendar><BaseCalendarUID>-1</BaseCalendarUID><WeekDays>",
            k + 1,
            esc(&c.name)
        );
        let ch = if c.hours_per_day > 0.0 {
            c.hours_per_day
        } else {
            hpd
        };
        let end_min = 8 * 60 + (ch * 60.0).round() as i64 + if ch > 5.0 { 60 } else { 0 };
        for dt in 1..=7usize {
            let idx = (dt + 5) % 7;
            if c.workdays[idx] {
                let _ = write!(
                    o,
                    "<WeekDay><DayType>{dt}</DayType><DayWorking>1</DayWorking><WorkingTimes>"
                );
                if ch > 5.0 {
                    let _ = write!(
                        o,
                        "<WorkingTime><FromTime>08:00:00</FromTime><ToTime>12:00:00</ToTime></WorkingTime><WorkingTime><FromTime>13:00:00</FromTime><ToTime>{:02}:{:02}:00</ToTime></WorkingTime>",
                        (end_min / 60).min(23),
                        end_min % 60
                    );
                } else {
                    let _ = write!(
                        o,
                        "<WorkingTime><FromTime>08:00:00</FromTime><ToTime>{:02}:{:02}:00</ToTime></WorkingTime>",
                        end_min / 60,
                        end_min % 60
                    );
                }
                o.push_str("</WorkingTimes></WeekDay>");
            } else {
                let _ = write!(
                    o,
                    "<WeekDay><DayType>{dt}</DayType><DayWorking>0</DayWorking></WeekDay>"
                );
            }
        }
        o.push_str("</WeekDays>");
        if !c.exceptions.is_empty() {
            o.push_str("<Exceptions>");
            for e in &c.exceptions {
                let _ = write!(
                    o,
                    "<Exception><EnteredByOccurrences>0</EnteredByOccurrences><TimePeriod><FromDate>{}T00:00:00</FromDate><ToDate>{}T23:59:00</ToDate></TimePeriod><Occurrences>1</Occurrences><Name>{}</Name><Type>1</Type><DayWorking>{}</DayWorking>",
                    e.from,
                    e.to,
                    if e.working { "Working" } else { "Holiday" },
                    u8::from(e.working)
                );
                if e.working {
                    o.push_str("<WorkingTimes><WorkingTime><FromTime>08:00:00</FromTime><ToTime>17:00:00</ToTime></WorkingTime></WorkingTimes>");
                }
                o.push_str("</Exception>");
            }
            o.push_str("</Exceptions>");
        }
        o.push_str("</Calendar>\n");
    }
    o.push_str("</Calendars>\n<Tasks>\n");
    // Order: WBS tree depth-first, activities under their node.
    let mut uid_of: HashMap<String, usize> = HashMap::new();
    let mut next_uid = 1usize;
    let mut rows: Vec<(bool, usize, usize, String)> = Vec::new(); // (is_wbs, index, level, outline number)
    let mut kids: HashMap<Option<String>, Vec<usize>> = HashMap::new();
    for (i, w) in s.wbs.iter().enumerate() {
        kids.entry(w.parent.clone()).or_default().push(i);
    }
    let mut acts: HashMap<Option<String>, Vec<usize>> = HashMap::new();
    let wbs_ids: std::collections::HashSet<&str> = s.wbs.iter().map(|w| w.id.as_str()).collect();
    for (i, a) in s.activities.iter().enumerate() {
        let key = a.wbs.clone().filter(|w| wbs_ids.contains(w.as_str()));
        acts.entry(key).or_default().push(i);
    }
    fn walk(
        node: Option<String>,
        level: usize,
        prefix: &str,
        s: &Schedule,
        kids: &HashMap<Option<String>, Vec<usize>>,
        acts: &HashMap<Option<String>, Vec<usize>>,
        rows: &mut Vec<(bool, usize, usize, String)>,
    ) {
        let mut n = 0;
        for &i in acts.get(&node).map(|v| v.as_slice()).unwrap_or(&[]) {
            n += 1;
            rows.push((false, i, level, format!("{prefix}{n}")));
        }
        for &w in kids.get(&node).map(|v| v.as_slice()).unwrap_or(&[]) {
            n += 1;
            let num = format!("{prefix}{n}");
            rows.push((true, w, level, num.clone()));
            if level < 60 {
                walk(
                    Some(s.wbs[w].id.clone()),
                    level + 1,
                    &format!("{num}."),
                    s,
                    kids,
                    acts,
                    rows,
                );
            }
        }
    }
    walk(None, 1, "", s, &kids, &acts, &mut rows);
    for (is_wbs, i, _, _) in &rows {
        let key = if *is_wbs {
            format!("w:{}", s.wbs[*i].id)
        } else {
            s.activities[*i].uid.clone()
        };
        uid_of.insert(key, next_uid);
        next_uid += 1;
    }
    let mut preds: HashMap<&str, Vec<&Relation>> = HashMap::new();
    for r in &s.relations {
        preds.entry(r.succ.as_str()).or_default().push(r);
    }
    let resources: HashMap<&str, usize> = s
        .resources
        .iter()
        .enumerate()
        .map(|(k, r)| (r.id.as_str(), k + 1))
        .collect();
    // Summary dates span their children.
    let mut wbs_span: HashMap<String, (Option<Dt>, Option<Dt>)> = HashMap::new();
    for a in &s.activities {
        let mut cur = a.wbs.clone();
        let mut guard = 0;
        while let Some(w) = cur {
            let e = wbs_span.entry(w.clone()).or_insert((None, None));
            e.0 = match (e.0, a.start) {
                (Some(x), Some(y)) => Some(x.min(y)),
                (x, y) => x.or(y),
            };
            e.1 = match (e.1, a.finish) {
                (Some(x), Some(y)) => Some(x.max(y)),
                (x, y) => x.or(y),
            };
            cur = s
                .wbs
                .iter()
                .find(|x| x.id == w)
                .and_then(|x| x.parent.clone());
            guard += 1;
            if guard > 64 {
                break;
            }
        }
    }
    for (id, (is_wbs, i, level, outline)) in rows.iter().enumerate() {
        let key = if *is_wbs {
            format!("w:{}", s.wbs[*i].id)
        } else {
            s.activities[*i].uid.clone()
        };
        let uid = uid_of[&key];
        o.push_str("<Task>");
        if *is_wbs {
            let w = &s.wbs[*i];
            let (st, fi) = wbs_span.get(&w.id).copied().unwrap_or((None, None));
            let _ = write!(
                o,
                "<UID>{uid}</UID><ID>{}</ID><Name>{}</Name><Active>1</Active><Manual>0</Manual><Type>1</Type><IsNull>0</IsNull>",
                id + 1,
                esc(&w.name)
            );
            let _ = write!(
                o,
                "<WBS>{}</WBS><OutlineNumber>{outline}</OutlineNumber><OutlineLevel>{level}</OutlineLevel>",
                esc(if w.code.is_empty() { outline } else { &w.code })
            );
            if let (Some(a), Some(b)) = (st, fi) {
                let _ = write!(o, "<Start>{}</Start><Finish>{}</Finish>", iso(a), iso(b));
            }
            o.push_str("<DurationFormat>7</DurationFormat><Estimated>0</Estimated><Milestone>0</Milestone><Summary>1</Summary>");
            o.push_str("</Task>\n");
            continue;
        }
        let a = &s.activities[*i];
        let _ = write!(
            o,
            "<UID>{uid}</UID><ID>{}</ID><Name>{}</Name><Active>1</Active><Manual>0</Manual><Type>1</Type><IsNull>0</IsNull>",
            id + 1,
            esc(&a.name)
        );
        let _ = write!(
            o,
            "<WBS>{outline}</WBS><OutlineNumber>{outline}</OutlineNumber><OutlineLevel>{level}</OutlineLevel>"
        );
        if let Some(d) = a.start {
            let _ = write!(o, "<Start>{}</Start>", iso(d));
        }
        if let Some(d) = a.finish {
            let _ = write!(o, "<Finish>{}</Finish>", iso(d));
        }
        let _ = write!(
            o,
            "<Duration>{}</Duration><DurationFormat>7</DurationFormat>",
            dur(a.duration * hpd)
        );
        let _ = write!(
            o,
            "<Estimated>0</Estimated><Milestone>{}</Milestone><Summary>0</Summary>",
            u8::from(a.is_milestone())
        );
        // MSPDI schema order: PercentComplete precedes the actual dates.
        let _ = write!(
            o,
            "<PercentComplete>{}</PercentComplete>",
            a.pct.round() as i64
        );
        if let Some(d) = a.actual_start {
            let _ = write!(o, "<ActualStart>{}</ActualStart>", iso(d));
        }
        if let Some(d) = a.actual_finish {
            let _ = write!(o, "<ActualFinish>{}</ActualFinish>", iso(d));
        }
        if let Some(r) = a.remaining {
            let _ = write!(o, "<RemainingDuration>{}</RemainingDuration>", dur(r * hpd));
        }
        let (ct, cd) = match a.constraint {
            Some((k, d)) => (
                match k {
                    CKind::Asap => 0,
                    CKind::Alap => 1,
                    CKind::Mso => 2,
                    CKind::Mfo => 3,
                    CKind::Snet => 4,
                    CKind::Snlt => 5,
                    CKind::Fnet => 6,
                    CKind::Fnlt => 7,
                },
                d,
            ),
            None => (0, None),
        };
        let _ = write!(o, "<ConstraintType>{ct}</ConstraintType>");
        if let Some(c) = a.calendar.as_ref().and_then(|c| cal_uid.get(c)) {
            let _ = write!(o, "<CalendarUID>{c}</CalendarUID>");
        }
        if let Some(d) = cd {
            let _ = write!(o, "<ConstraintDate>{}</ConstraintDate>", iso(d));
        }
        for r in preds
            .get(a.uid.as_str())
            .map(|v| v.as_slice())
            .unwrap_or(&[])
        {
            let Some(p) = uid_of.get(&r.pred) else {
                continue;
            };
            let ty = match r.kind {
                RelKind::Ff => 0,
                RelKind::Fs => 1,
                RelKind::Sf => 2,
                RelKind::Ss => 3,
            };
            let lag = (r.lag * hpd * 60.0 * 10.0).round() as i64;
            let _ = write!(
                o,
                "<PredecessorLink><PredecessorUID>{p}</PredecessorUID><Type>{ty}</Type><CrossProject>0</CrossProject><LinkLag>{lag}</LinkLag><LagFormat>7</LagFormat></PredecessorLink>"
            );
        }
        if a.baseline_start.is_some() || a.baseline_finish.is_some() {
            o.push_str("<Baseline><Number>0</Number>");
            if let Some(d) = a.baseline_start {
                let _ = write!(o, "<Start>{}</Start>", iso(d));
            }
            if let Some(d) = a.baseline_finish {
                let _ = write!(o, "<Finish>{}</Finish>", iso(d));
            }
            o.push_str("</Baseline>");
        }
        o.push_str("</Task>\n");
    }
    o.push_str("</Tasks>\n");
    if !s.resources.is_empty() {
        o.push_str("<Resources>\n");
        for (k, r) in s.resources.iter().enumerate() {
            let ty = match r.kind.as_str() {
                "Material" | "RT_Mat" => 0,
                "Cost" => 2,
                _ => 1,
            };
            let _ = writeln!(
                o,
                "<Resource><UID>{}</UID><ID>{}</ID><Name>{}</Name><Type>{ty}</Type></Resource>",
                k + 1,
                k + 1,
                esc(&r.name)
            );
        }
        o.push_str("</Resources>\n<Assignments>\n");
        for (k, a) in s.assignments.iter().enumerate() {
            let (Some(t), Some(r)) = (uid_of.get(&a.activity), resources.get(a.resource.as_str()))
            else {
                continue;
            };
            let _ = writeln!(
                o,
                "<Assignment><UID>{}</UID><TaskUID>{t}</TaskUID><ResourceUID>{r}</ResourceUID><Units>{}</Units></Assignment>",
                k + 1,
                a.units.unwrap_or(1.0)
            );
        }
        o.push_str("</Assignments>\n");
    }
    o.push_str("</Project>\n");
    o
}

// ---------------- edit (text splices that keep everything else byte-identical) ----------------

/// MSPDI Task child order (xsd sequence), used to place elements the task does not have yet.
const TASK_ORDER: &[&str] = &[
    "UID",
    "GUID",
    "ID",
    "Name",
    "Active",
    "Manual",
    "Type",
    "IsNull",
    "CreateDate",
    "Contact",
    "WBS",
    "WBSLevel",
    "OutlineNumber",
    "OutlineLevel",
    "Priority",
    "Start",
    "Finish",
    "Duration",
    "ManualStart",
    "ManualFinish",
    "ManualDuration",
    "DurationFormat",
    "Work",
    "Stop",
    "Resume",
    "ResumeValid",
    "EffortDriven",
    "Recurring",
    "OverAllocated",
    "Estimated",
    "Milestone",
    "Summary",
    "DisplayAsSummary",
    "Critical",
    "IsSubproject",
    "IsSubprojectReadOnly",
    "SubprojectName",
    "ExternalTask",
    "ExternalTaskProject",
    "EarlyStart",
    "EarlyFinish",
    "LateStart",
    "LateFinish",
    "StartVariance",
    "FinishVariance",
    "WorkVariance",
    "FreeSlack",
    "TotalSlack",
    "StartSlack",
    "FinishSlack",
    "FixedCost",
    "FixedCostAccrual",
    "PercentComplete",
    "PercentWorkComplete",
    "Cost",
    "OvertimeCost",
    "OvertimeWork",
    "ActualStart",
    "ActualFinish",
    "ActualDuration",
    "ActualCost",
    "ActualOvertimeCost",
    "ActualWork",
    "ActualOvertimeWork",
    "RegularWork",
    "RemainingDuration",
    "RemainingCost",
    "RemainingWork",
    "RemainingOvertimeCost",
    "RemainingOvertimeWork",
    "ACWP",
    "CV",
    "ConstraintType",
    "CalendarUID",
    "ConstraintDate",
    "Deadline",
    "LevelAssignments",
    "LevelingCanSplit",
    "LevelingDelay",
    "LevelingDelayFormat",
    "PreLeveledStart",
    "PreLeveledFinish",
    "Hyperlink",
    "HyperlinkAddress",
    "HyperlinkSubAddress",
    "IgnoreResourceCalendar",
    "Notes",
    "HideBar",
    "Rollup",
    "BCWS",
    "BCWP",
    "PhysicalPercentComplete",
    "EarnedValueMethod",
    "PredecessorLink",
    "ActualWorkProtected",
    "ActualOvertimeWorkProtected",
    "ExtendedAttribute",
    "Baseline",
    "OutlineCode",
    "IsPublished",
    "StatusManager",
    "CommitmentStart",
    "CommitmentFinish",
    "CommitmentType",
    "TimephasedData",
];

pub struct Splice {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

pub fn find_task<'a, 'i>(doc: &'a Document<'i>, key: &str) -> Option<Node<'a, 'i>> {
    let tasks: Vec<Node> = doc
        .root_element()
        .children()
        .find(|c| c.tag_name().name() == "Tasks")?
        .children()
        .filter(|c| c.tag_name().name() == "Task")
        .collect();
    tasks
        .iter()
        .find(|t| text(**t, "UID") == key)
        .or_else(|| tasks.iter().find(|t| text(**t, "ID") == key))
        .or_else(|| tasks.iter().find(|t| text(**t, "Name") == key))
        .copied()
}

/// Splice that sets `<name>value</name>` inside `task`, replacing or inserting at the schema position.
pub fn set_child(task: Node, name: &str, value: &str) -> Splice {
    if let Some(c) = child(task, name) {
        let r = c.range();
        return Splice {
            start: r.start,
            end: r.end,
            text: format!("<{name}>{}</{name}>", esc(value)),
        };
    }
    let pos = TASK_ORDER
        .iter()
        .position(|x| *x == name)
        .unwrap_or(TASK_ORDER.len());
    let after = task.children().filter(|c| c.is_element()).rfind(|c| {
        TASK_ORDER
            .iter()
            .position(|x| *x == c.tag_name().name())
            .is_some_and(|p| p < pos)
    });
    let at = match after {
        Some(n) => n.range().end,
        None => task.range().start + "<Task>".len(),
    };
    Splice {
        start: at,
        end: at,
        text: format!("<{name}>{}</{name}>", esc(value)),
    }
}

pub fn add_link(task: Node, pred_uid: &str, kind: RelKind, lag_tenth_min: i64) -> Splice {
    let ty = match kind {
        RelKind::Ff => 0,
        RelKind::Fs => 1,
        RelKind::Sf => 2,
        RelKind::Ss => 3,
    };
    let xml = format!(
        "<PredecessorLink><PredecessorUID>{pred_uid}</PredecessorUID><Type>{ty}</Type><CrossProject>0</CrossProject><LinkLag>{lag_tenth_min}</LinkLag><LagFormat>7</LagFormat></PredecessorLink>"
    );
    let pos = TASK_ORDER
        .iter()
        .position(|x| *x == "PredecessorLink")
        .unwrap_or(0);
    let after = task.children().filter(|c| c.is_element()).rfind(|c| {
        TASK_ORDER
            .iter()
            .position(|x| *x == c.tag_name().name())
            .is_some_and(|p| p <= pos)
    });
    let at = match after {
        Some(n) => n.range().end,
        None => task.range().start + "<Task>".len(),
    };
    Splice {
        start: at,
        end: at,
        text: xml,
    }
}

pub fn remove_links(task: Node, pred_uid: &str) -> Vec<Splice> {
    task.children()
        .filter(|c| {
            c.tag_name().name() == "PredecessorLink" && text(*c, "PredecessorUID") == pred_uid
        })
        .map(|c| {
            let r = c.range();
            Splice {
                start: r.start,
                end: r.end,
                text: String::new(),
            }
        })
        .collect()
}

pub fn apply(src: &str, mut splices: Vec<Splice>) -> String {
    splices.sort_by(|a, b| b.start.cmp(&a.start).then(b.end.cmp(&a.end)));
    let mut out = src.to_string();
    for s in splices {
        out.replace_range(s.start..s.end, &s.text);
    }
    out
}

pub fn iso_dt(d: Dt) -> String {
    iso(d)
}
