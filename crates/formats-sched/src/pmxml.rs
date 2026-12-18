//! Primavera P6 PMXML (`<APIBusinessObjects>` export) reader.

use std::collections::HashMap;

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

fn hm(s: &str) -> f64 {
    let mut it = s.split(':');
    let h: f64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
    let m: f64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
    h + m / 60.0
}

fn worktime_hours(n: Node) -> f64 {
    n.children()
        .filter(|c| c.tag_name().name() == "WorkTime")
        .map(|w| {
            let (s, f) = (hm(text(w, "Start")), hm(text(w, "Finish")));
            // P6 writes 15:59 for a 16:00 finish.
            let f = if (f.fract() * 60.0 - 59.0).abs() < 0.01 {
                f + 1.0 / 60.0
            } else {
                f
            };
            if f > s {
                f - s
            } else if child(w, "Start").is_some() {
                24.0 - s + f
            } else {
                0.0
            }
        })
        .sum()
}

pub fn read(text_src: &str, project_sel: Option<&str>) -> Result<Schedule, FmtError> {
    let doc = Document::parse(text_src).map_err(|e| FmtError::Parse(format!("PMXML: {e}")))?;
    let root = doc.root_element();
    if root.tag_name().name() != "APIBusinessObjects" {
        return Err(FmtError::Parse(
            "PMXML root element must be <APIBusinessObjects>".into(),
        ));
    }
    let mut s = Schedule {
        format: "pmxml",
        ..Default::default()
    };
    let projects: Vec<Node> = root
        .children()
        .filter(|c| c.tag_name().name() == "Project")
        .collect();
    let proj = match project_sel {
        Some(sel) => projects
            .iter()
            .find(|p| text(**p, "Id") == sel || text(**p, "ObjectId") == sel)
            .copied()
            .ok_or_else(|| FmtError::Args(format!("project {sel:?} not in this PMXML")))?,
        None => *projects
            .first()
            .ok_or_else(|| FmtError::Parse("PMXML has no <Project>".into()))?,
    };
    if projects.len() > 1 {
        s.warnings.push(format!(
            "PMXML holds {} projects; showing {} (pass args.project to choose)",
            projects.len(),
            text(proj, "Id")
        ));
    }
    s.project.id = text(proj, "ObjectId").into();
    let (id, name) = (text(proj, "Id"), text(proj, "Name"));
    s.project.name = if name.is_empty() {
        id.to_string()
    } else if id.is_empty() {
        name.to_string()
    } else {
        format!("{id} - {name}")
    };
    s.project.start =
        parse_dt(text(proj, "PlannedStartDate")).or_else(|| parse_dt(text(proj, "StartDate")));
    s.project.finish =
        parse_dt(text(proj, "ScheduledFinishDate")).or_else(|| parse_dt(text(proj, "FinishDate")));
    s.project.status_date = parse_dt(text(proj, "DataDate"));
    let pc = text(proj, "ActivityDefaultCalendarObjectId");
    s.project.calendar = (!pc.is_empty()).then(|| pc.to_string());

    // Global calendars sit at the root, project calendars inside <Project>.
    let mut hpd_of: HashMap<String, f64> = HashMap::new();
    for c in root
        .children()
        .chain(proj.children())
        .filter(|c| c.tag_name().name() == "Calendar")
    {
        let mut workdays = [false; 7];
        let mut hours = Vec::new();
        if let Some(ww) = child(c, "StandardWorkWeek") {
            for d in ww
                .children()
                .filter(|d| d.tag_name().name() == "StandardWorkHours")
            {
                let idx = match text(d, "DayOfWeek") {
                    "Monday" => 0,
                    "Tuesday" => 1,
                    "Wednesday" => 2,
                    "Thursday" => 3,
                    "Friday" => 4,
                    "Saturday" => 5,
                    _ => 6,
                };
                let h = worktime_hours(d);
                if h > 0.0 {
                    workdays[idx] = true;
                    hours.push(h);
                }
            }
        }
        let mut exceptions = Vec::new();
        if let Some(ex) = child(c, "HolidayOrExceptions") {
            for e in ex
                .children()
                .filter(|d| d.tag_name().name() == "HolidayOrException")
            {
                if let Some(d) = parse_dt(text(e, "Date")) {
                    exceptions.push(CalException {
                        from: d.date(),
                        to: d.date(),
                        working: worktime_hours(e) > 0.0,
                    });
                }
            }
        }
        let hpd = num(c, "HoursPerDay")
            .filter(|h| *h > 0.0)
            .unwrap_or(if hours.is_empty() {
                8.0
            } else {
                hours.iter().sum::<f64>() / hours.len() as f64
            });
        let id = text(c, "ObjectId").to_string();
        hpd_of.insert(id.clone(), hpd);
        if s.project.calendar.is_none() && text(c, "IsDefault") == "1" {
            s.project.calendar = Some(id.clone());
        }
        s.calendars.push(Calendar {
            id,
            name: text(c, "Name").into(),
            workdays,
            hours_per_day: hpd,
            exceptions,
        });
    }
    s.project.hours_per_day = s
        .project
        .calendar
        .as_ref()
        .and_then(|c| hpd_of.get(c).copied())
        .unwrap_or(8.0);
    let phpd = s.project.hours_per_day;

    for w in proj.children().filter(|c| c.tag_name().name() == "WBS") {
        let parent = text(w, "ParentObjectId");
        s.wbs.push(Wbs {
            id: text(w, "ObjectId").into(),
            parent: (!parent.is_empty()).then(|| parent.to_string()),
            code: text(w, "Code").into(),
            name: text(w, "Name").into(),
        });
    }
    let wids: std::collections::HashSet<String> = s.wbs.iter().map(|w| w.id.clone()).collect();
    for w in &mut s.wbs {
        if w.parent.as_ref().is_some_and(|p| !wids.contains(p)) {
            w.parent = None;
        }
    }
    for n in proj
        .children()
        .filter(|c| c.tag_name().name() == "Activity")
    {
        let mut a = Activity::new(text(n, "ObjectId"));
        a.code = text(n, "Id").into();
        a.name = text(n, "Name").into();
        let w = text(n, "WBSObjectId");
        a.wbs = wids.contains(w).then(|| w.to_string());
        let cal = text(n, "CalendarObjectId");
        a.calendar = (!cal.is_empty()).then(|| cal.to_string());
        let hpd = hpd_of.get(cal).copied().unwrap_or(phpd);
        a.kind = match text(n, "Type") {
            "Start Milestone" | "Finish Milestone" => Kind::Milestone,
            "Level of Effort" => Kind::Loe,
            "WBS Summary" => Kind::Summary,
            _ => Kind::Task,
        };
        a.actual_start = parse_dt(text(n, "ActualStartDate"));
        a.actual_finish = parse_dt(text(n, "ActualFinishDate"));
        a.start = parse_dt(text(n, "StartDate"))
            .or(a.actual_start)
            .or_else(|| parse_dt(text(n, "PlannedStartDate")));
        a.finish = parse_dt(text(n, "FinishDate"))
            .or(a.actual_finish)
            .or_else(|| parse_dt(text(n, "PlannedFinishDate")));
        a.baseline_start = parse_dt(text(n, "BaselineStartDate"))
            .or_else(|| parse_dt(text(n, "PlannedStartDate")));
        a.baseline_finish = parse_dt(text(n, "BaselineFinishDate"))
            .or_else(|| parse_dt(text(n, "PlannedFinishDate")));
        a.duration = num(n, "PlannedDuration")
            .or_else(|| num(n, "AtCompletionDuration"))
            .unwrap_or(0.0)
            / hpd;
        a.remaining = num(n, "RemainingDuration").map(|h| h / hpd);
        // PMXML percentages are fractions 0..1.
        a.pct = num(n, "PercentComplete").map(|p| p * 100.0).unwrap_or(0.0);
        if text(n, "Status") == "Completed" {
            a.pct = 100.0;
        }
        let ck = match text(n, "PrimaryConstraintType") {
            "Start On" | "Mandatory Start" => Some(CKind::Mso),
            "Finish On" | "Mandatory Finish" => Some(CKind::Mfo),
            "Start On or After" => Some(CKind::Snet),
            "Start On or Before" => Some(CKind::Snlt),
            "Finish On or After" => Some(CKind::Fnet),
            "Finish On or Before" => Some(CKind::Fnlt),
            "As Late As Possible" => Some(CKind::Alap),
            _ => None,
        };
        a.constraint = ck.map(|k| (k, parse_dt(text(n, "PrimaryConstraintDate"))));
        a.stored_tf = num(n, "TotalFloat").map(|h| h / hpd);
        a.stored_ff = num(n, "FreeFloat").map(|h| h / hpd);
        if let Some(c) = child(n, "IsCritical").and_then(|c| c.text()) {
            a.stored_critical = Some(c.trim() == "1" || c.trim() == "true");
        }
        if a.status() == "complete" {
            a.stored_tf = None;
            a.stored_ff = None;
            a.stored_critical = None;
        }
        s.activities.push(a);
    }
    let ids: std::collections::HashSet<String> =
        s.activities.iter().map(|a| a.uid.clone()).collect();
    for r in root
        .children()
        .chain(proj.children())
        .filter(|c| c.tag_name().name() == "Relationship")
    {
        let (p, q) = (
            text(r, "PredecessorActivityObjectId"),
            text(r, "SuccessorActivityObjectId"),
        );
        if !ids.contains(p) || !ids.contains(q) {
            continue;
        }
        s.relations.push(Relation {
            pred: p.into(),
            succ: q.into(),
            kind: RelKind::parse(text(r, "Type")).unwrap_or(RelKind::Fs),
            lag: num(r, "Lag").unwrap_or(0.0) / phpd,
        });
    }
    for r in root
        .children()
        .filter(|c| c.tag_name().name() == "Resource")
    {
        s.resources.push(Resource {
            id: text(r, "ObjectId").into(),
            name: text(r, "Name").into(),
            kind: text(r, "ResourceType").into(),
        });
    }
    for a in root
        .children()
        .chain(proj.children())
        .filter(|c| c.tag_name().name() == "ResourceAssignment")
    {
        let act = text(a, "ActivityObjectId");
        if ids.contains(act) {
            s.assignments.push(Assignment {
                activity: act.into(),
                resource: text(a, "ResourceObjectId").into(),
                units: num(a, "PlannedUnits"),
            });
        }
    }
    Ok(s)
}
