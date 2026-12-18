//! Binary .mpp and text .mpx through the pure-Rust MPXJ reader port (`mpxj-rs`).

use std::path::Path;

use chrono::Weekday;
use mpxj::constraint_type::ConstraintType;
use mpxj::day_type::DayType;
use mpxj::duration::Duration as MDuration;
use mpxj::project_entity_with_unique_id::ProjectEntityWithUniqueID;
use mpxj::reader::project_reader::ProjectReader;
use mpxj::relation_type::RelationType;
use mpxj::time_unit::TimeUnit;

use crate::model::*;
use formats::FmtError;

fn hours(d: &MDuration, hpd: f64) -> f64 {
    let v = d.get_duration();
    match d.get_units() {
        TimeUnit::Minutes | TimeUnit::ElapsedMinutes => v / 60.0,
        TimeUnit::Hours | TimeUnit::ElapsedHours => v,
        TimeUnit::Days | TimeUnit::ElapsedDays => v * hpd,
        TimeUnit::Weeks => v * hpd * 5.0,
        TimeUnit::Months => v * hpd * 20.0,
        TimeUnit::Years => v * hpd * 260.0,
        _ => v * hpd,
    }
}

pub fn read(path: &Path, mpp: bool) -> Result<Schedule, FmtError> {
    let file = if mpp {
        mpxj::mpp::mpp_reader::MPPReader::new().read_file(path)
    } else {
        mpxj::mpx::mpx_reader::MPXReader::new().read_file(path)
    }
    .map_err(|e| FmtError::Parse(format!("{}: {e}", if mpp { "MPP" } else { "MPX" })))?;
    let file = file.borrow();
    let mut s = Schedule {
        format: if mpp { "mpp" } else { "mpx" },
        ..Default::default()
    };
    let props = file.get_project_properties();
    let hpd = props
        .get_minutes_per_day()
        .filter(|m| *m > 0)
        .map(|m| m as f64 / 60.0)
        .unwrap_or(8.0);
    s.project.hours_per_day = hpd;
    s.project.name = props
        .get_project_title()
        .or_else(|| props.get_name())
        .unwrap_or_default();
    s.project.start = props.get_start_date();
    s.project.finish = props.get_finish_date();
    s.project.status_date = props.get_status_date();
    s.project.calendar = props
        .get_default_calendar_unique_id()
        .map(|u| u.to_string());

    for c in file.get_calendars().iter() {
        let mut c = c.borrow_mut();
        let days = [
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
            Weekday::Thu,
            Weekday::Fri,
            Weekday::Sat,
            Weekday::Sun,
        ];
        let mut wd = [false; 7];
        for (i, d) in days.iter().enumerate() {
            wd[i] = match c.get_day_type(*d) {
                Some(DayType::Working) => true,
                Some(DayType::NonWorking) => false,
                _ => i < 5,
            };
        }
        let exceptions = c
            .get_calendar_exceptions()
            .iter()
            .filter_map(|e| {
                Some(CalException {
                    from: e.get_from_date()?,
                    to: e.get_to_date().or(e.get_from_date())?,
                    working: e.get_working(),
                })
            })
            .collect();
        s.calendars.push(Calendar {
            id: c.get_unique_id().map(|u| u.to_string()).unwrap_or_default(),
            name: c.get_name().unwrap_or("").to_string(),
            workdays: wd,
            hours_per_day: hpd,
            exceptions,
        });
    }

    let mut stack: Vec<(i32, String)> = Vec::new();
    for t in file.get_tasks().iter() {
        let t = t.borrow();
        let Some(uid) = t.get_unique_id() else {
            continue;
        };
        if t.get_null() {
            continue;
        }
        let level = t.get_outline_level().unwrap_or(1);
        if level == 0 {
            continue;
        }
        let uid = uid.to_string();
        while stack.last().is_some_and(|(l, _)| *l >= level) {
            stack.pop();
        }
        let parent = stack.last().map(|(_, id)| id.clone());
        if t.get_summary() {
            s.wbs.push(Wbs {
                id: uid.clone(),
                parent,
                code: t.get_wbs().unwrap_or_default(),
                name: t.get_name().unwrap_or_default(),
            });
            stack.push((level, uid));
            continue;
        }
        let mut a = Activity::new(uid);
        a.code = t.get_id().map(|i| i.to_string()).unwrap_or_default();
        a.name = t.get_name().unwrap_or_default();
        a.wbs = parent;
        a.kind = if t.get_milestone() {
            Kind::Milestone
        } else {
            Kind::Task
        };
        a.start = t.get_start();
        a.finish = t.get_finish();
        a.actual_start = t.get_actual_start();
        a.actual_finish = t.get_actual_finish();
        a.baseline_start = t.get_baseline_start();
        a.baseline_finish = t.get_baseline_finish();
        a.duration = t
            .get_duration()
            .map(|d| hours(&d, hpd) / hpd)
            .unwrap_or(0.0);
        a.pct = t.get_percentage_complete().unwrap_or(0.0);
        let cd = t.get_constraint_date();
        a.constraint = t.get_constraint_type().and_then(|c| match c {
            ConstraintType::AsLateAsPossible => Some((CKind::Alap, None)),
            ConstraintType::MustStartOn => Some((CKind::Mso, cd)),
            ConstraintType::MustFinishOn => Some((CKind::Mfo, cd)),
            ConstraintType::StartNoEarlierThan => Some((CKind::Snet, cd)),
            ConstraintType::StartNoLaterThan => Some((CKind::Snlt, cd)),
            ConstraintType::FinishNoEarlierThan => Some((CKind::Fnet, cd)),
            ConstraintType::FinishNoLaterThan => Some((CKind::Fnlt, cd)),
            _ => None,
        });
        a.calendar = t.get_calendar_unique_id().map(|u| u.to_string());
        if a.status() != "complete" {
            a.stored_tf = t.get_total_slack().map(|d| hours(&d, hpd) / hpd);
            a.stored_ff = t.get_free_slack().map(|d| hours(&d, hpd) / hpd);
            a.stored_critical = Some(t.get_critical());
        }
        s.activities.push(a);
    }
    let act: std::collections::HashSet<String> =
        s.activities.iter().map(|a| a.uid.clone()).collect();
    let mut summary_links = 0;
    for r in file.get_relations().iter() {
        let r = r.borrow();
        let p = r
            .get_predecessor_task()
            .and_then(|t| t.borrow().get_unique_id())
            .map(|u| u.to_string());
        let q = r
            .get_successor_task()
            .and_then(|t| t.borrow().get_unique_id())
            .map(|u| u.to_string());
        let (Some(p), Some(q)) = (p, q) else { continue };
        if !act.contains(&p) || !act.contains(&q) {
            summary_links += 1;
            continue;
        }
        let kind = match r.get_type() {
            RelationType::FinishFinish => RelKind::Ff,
            RelationType::StartFinish => RelKind::Sf,
            RelationType::StartStart => RelKind::Ss,
            _ => RelKind::Fs,
        };
        let lag = r
            .get_lag()
            .map(|d| {
                if d.get_units() == TimeUnit::Percent {
                    0.0
                } else {
                    hours(&d, hpd) / hpd
                }
            })
            .unwrap_or(0.0);
        s.relations.push(Relation {
            pred: p,
            succ: q,
            kind,
            lag,
        });
    }
    if summary_links > 0 {
        s.warnings.push(format!("{summary_links} relationships attach to summary tasks; they are not used by the CPM pass"));
    }
    for r in file.get_resources().iter() {
        let r = r.borrow();
        let (Some(id), Some(name)) = (r.get_unique_id(), r.get_name()) else {
            continue;
        };
        if id == 0 || name.is_empty() {
            continue;
        }
        s.resources.push(Resource {
            id: id.to_string(),
            name,
            kind: "Work".into(),
        });
    }
    for a in file.get_resource_assignments().iter() {
        let a = a.borrow();
        let (Some(t), Some(r)) = (a.get_task_unique_id(), a.get_resource_unique_id()) else {
            continue;
        };
        if act.contains(&t.to_string()) && s.resources.iter().any(|x| x.id == r.to_string()) {
            s.assignments.push(Assignment {
                activity: t.to_string(),
                resource: r.to_string(),
                units: a.get_units(),
            });
        }
    }
    Ok(s)
}
