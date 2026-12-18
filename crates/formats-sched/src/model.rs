//! Common schedule model shared by every reader and writer.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime};
use serde_json::{Value, json};

pub type Dt = NaiveDateTime;

#[derive(Debug, Clone, Default)]
pub struct Schedule {
    pub format: &'static str,
    pub project: Project,
    pub calendars: Vec<Calendar>,
    pub wbs: Vec<Wbs>,
    pub activities: Vec<Activity>,
    pub relations: Vec<Relation>,
    pub resources: Vec<Resource>,
    pub assignments: Vec<Assignment>,
    pub warnings: Vec<String>,
    /// Activity uid → assigned resource names (built by `index_resources`).
    pub res_by_activity: std::collections::HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub start: Option<Dt>,
    pub finish: Option<Dt>,
    pub status_date: Option<Dt>,
    pub calendar: Option<String>,
    pub hours_per_day: f64,
}

#[derive(Debug, Clone)]
pub struct Calendar {
    pub id: String,
    pub name: String,
    /// Monday = 0 … Sunday = 6.
    pub workdays: [bool; 7],
    pub hours_per_day: f64,
    pub exceptions: Vec<CalException>,
}

#[derive(Debug, Clone)]
pub struct CalException {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub working: bool,
}

impl Calendar {
    pub fn standard(id: &str) -> Self {
        Calendar {
            id: id.into(),
            name: "Standard".into(),
            workdays: [true, true, true, true, true, false, false],
            hours_per_day: 8.0,
            exceptions: Vec::new(),
        }
    }

    pub fn is_work(&self, d: NaiveDate) -> bool {
        // Later exceptions win, matching how the tools layer them.
        for e in self.exceptions.iter().rev() {
            if d >= e.from && d <= e.to {
                return e.working;
            }
        }
        self.workdays[d.weekday().num_days_from_monday() as usize]
    }

    pub fn to_json(&self) -> Value {
        const NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
        let days: Vec<&str> = (0..7)
            .filter(|&i| self.workdays[i])
            .map(|i| NAMES[i])
            .collect();
        let holidays: Vec<Value> = self
            .exceptions
            .iter()
            .take(40)
            .map(|e| {
                if e.from == e.to {
                    json!({"date": e.from.to_string(), "working": e.working})
                } else {
                    json!({"from": e.from.to_string(), "to": e.to.to_string(), "working": e.working})
                }
            })
            .collect();
        json!({"id": self.id, "name": self.name, "work_days": days, "hours_per_day": self.hours_per_day,
               "exception_count": self.exceptions.len(), "exceptions": holidays})
    }
}

#[derive(Debug, Clone, Default)]
pub struct Wbs {
    pub id: String,
    pub parent: Option<String>,
    pub code: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CKind {
    Asap,
    Alap,
    /// Must start on (hard).
    Mso,
    /// Must finish on (hard).
    Mfo,
    Snet,
    Snlt,
    Fnet,
    Fnlt,
}

impl CKind {
    pub fn label(self) -> &'static str {
        match self {
            CKind::Asap => "ASAP",
            CKind::Alap => "ALAP",
            CKind::Mso => "MSO",
            CKind::Mfo => "MFO",
            CKind::Snet => "SNET",
            CKind::Snlt => "SNLT",
            CKind::Fnet => "FNET",
            CKind::Fnlt => "FNLT",
        }
    }
    /// DCMA "hard" constraints: they can stop logic from driving the date.
    pub fn is_hard(self) -> bool {
        matches!(self, CKind::Mso | CKind::Mfo | CKind::Snlt | CKind::Fnlt)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Task,
    Milestone,
    /// Level of effort / hammock: spans other work, excluded from CPM.
    Loe,
    /// WBS summary activity (P6 `TT_WBS`): excluded from CPM.
    Summary,
}

#[derive(Debug, Clone)]
pub struct Activity {
    /// Stable unique id (MSPDI UID, P6 task_id/ObjectId).
    pub uid: String,
    /// Display id (MS Project ID, P6 Activity ID / task_code).
    pub code: String,
    pub name: String,
    pub wbs: Option<String>,
    pub kind: Kind,
    pub start: Option<Dt>,
    pub finish: Option<Dt>,
    pub baseline_start: Option<Dt>,
    pub baseline_finish: Option<Dt>,
    pub actual_start: Option<Dt>,
    pub actual_finish: Option<Dt>,
    /// Original / planned duration in working days.
    pub duration: f64,
    /// Remaining duration in working days when the file stores it.
    pub remaining: Option<f64>,
    pub pct: f64,
    pub constraint: Option<(CKind, Option<Dt>)>,
    pub calendar: Option<String>,
    pub stored_tf: Option<f64>,
    pub stored_ff: Option<f64>,
    pub stored_critical: Option<bool>,
}

impl Activity {
    pub fn new(uid: impl Into<String>) -> Self {
        Activity {
            uid: uid.into(),
            code: String::new(),
            name: String::new(),
            wbs: None,
            kind: Kind::Task,
            start: None,
            finish: None,
            baseline_start: None,
            baseline_finish: None,
            actual_start: None,
            actual_finish: None,
            duration: 0.0,
            remaining: None,
            pct: 0.0,
            constraint: None,
            calendar: None,
            stored_tf: None,
            stored_ff: None,
            stored_critical: None,
        }
    }
    pub fn status(&self) -> &'static str {
        if self.actual_finish.is_some() || self.pct >= 100.0 {
            "complete"
        } else if self.actual_start.is_some() || self.pct > 0.0 {
            "in_progress"
        } else {
            "not_started"
        }
    }
    pub fn is_milestone(&self) -> bool {
        self.kind == Kind::Milestone
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelKind {
    Fs,
    Ss,
    Ff,
    Sf,
}

impl RelKind {
    pub fn label(self) -> &'static str {
        match self {
            RelKind::Fs => "FS",
            RelKind::Ss => "SS",
            RelKind::Ff => "FF",
            RelKind::Sf => "SF",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_uppercase().as_str() {
            "FS" | "PR_FS" | "FINISH TO START" | "FINISH_START" => Some(RelKind::Fs),
            "SS" | "PR_SS" | "START TO START" | "START_START" => Some(RelKind::Ss),
            "FF" | "PR_FF" | "FINISH TO FINISH" | "FINISH_FINISH" => Some(RelKind::Ff),
            "SF" | "PR_SF" | "START TO FINISH" | "START_FINISH" => Some(RelKind::Sf),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Relation {
    pub pred: String,
    pub succ: String,
    pub kind: RelKind,
    /// Lag in working days (negative = lead).
    pub lag: f64,
}

#[derive(Debug, Clone)]
pub struct Resource {
    pub id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone)]
pub struct Assignment {
    pub activity: String,
    pub resource: String,
    pub units: Option<f64>,
}

/// `d` at `h`:00.
pub fn at(d: NaiveDate, h: u32) -> Dt {
    d.and_hms_opt(h, 0, 0).unwrap_or_default()
}

impl Schedule {
    pub fn hours_per_day(&self) -> f64 {
        if self.project.hours_per_day > 0.0 {
            self.project.hours_per_day
        } else {
            8.0
        }
    }

    /// The project's default calendar (or a Mon–Fri standard one when the file has none).
    pub fn default_calendar(&self) -> Calendar {
        self.project
            .calendar
            .as_ref()
            .and_then(|id| self.calendars.iter().find(|c| &c.id == id))
            .or_else(|| self.calendars.first())
            .cloned()
            .unwrap_or_else(|| Calendar::standard("standard"))
    }

    pub fn activity_index(&self) -> std::collections::HashMap<&str, usize> {
        self.activities
            .iter()
            .enumerate()
            .map(|(i, a)| (a.uid.as_str(), i))
            .collect()
    }

    /// Find an activity by uid, then display code, then exact name.
    pub fn find(&self, key: &str) -> Option<usize> {
        self.activities
            .iter()
            .position(|a| a.uid == key)
            .or_else(|| self.activities.iter().position(|a| a.code == key))
            .or_else(|| self.activities.iter().position(|a| a.name == key))
    }

    pub fn wbs_by_id(&self) -> std::collections::HashMap<&str, &Wbs> {
        self.wbs.iter().map(|w| (w.id.as_str(), w)).collect()
    }

    /// "A.B.C" path of codes (or names) from the root down to `id`.
    pub fn wbs_path(&self, id: &str) -> String {
        let by = self.wbs_by_id();
        let mut parts = Vec::new();
        let mut cur = by.get(id).copied();
        let mut guard = 0;
        while let Some(w) = cur {
            parts.push(if w.code.is_empty() {
                w.name.clone()
            } else {
                w.code.clone()
            });
            cur = w.parent.as_deref().and_then(|p| by.get(p).copied());
            guard += 1;
            if guard > 64 {
                break;
            }
        }
        parts.reverse();
        parts.join(".")
    }

    /// All WBS ids in the subtree rooted at any node whose id, code, name or path matches `key`.
    pub fn wbs_subtree(&self, key: &str) -> std::collections::HashSet<String> {
        let mut set: std::collections::HashSet<String> = self
            .wbs
            .iter()
            .filter(|w| {
                w.id == key || w.code == key || w.name == key || self.wbs_path(&w.id) == key
            })
            .map(|w| w.id.clone())
            .collect();
        loop {
            let before = set.len();
            for w in &self.wbs {
                if w.parent.as_ref().is_some_and(|p| set.contains(p)) {
                    set.insert(w.id.clone());
                }
            }
            if set.len() == before {
                break;
            }
        }
        set
    }

    pub fn index_resources(&mut self) {
        let names: std::collections::HashMap<&str, &str> = self
            .resources
            .iter()
            .map(|r| (r.id.as_str(), r.name.as_str()))
            .collect();
        let mut m: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        for a in &self.assignments {
            if let Some(n) = names.get(a.resource.as_str()) {
                m.entry(a.activity.clone()).or_default().push(n.to_string());
            }
        }
        self.res_by_activity = m;
    }

    pub fn resources_of(&self, uid: &str) -> &[String] {
        self.res_by_activity
            .get(uid)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }
}

// ---------- date helpers ----------

pub fn parse_dt(s: &str) -> Option<Dt> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    for f in [
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%dT%H:%M:%S%.f",
    ] {
        if let Ok(d) = NaiveDateTime::parse_from_str(s, f) {
            return Some(d);
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(s.get(..10).unwrap_or(s), "%Y-%m-%d") {
        return d.and_hms_opt(0, 0, 0);
    }
    None
}

pub fn fmt_dt(d: Option<Dt>) -> String {
    d.map(|d| d.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

pub fn fmt_date(d: Option<Dt>) -> String {
    d.map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

pub fn jdate(d: Option<Dt>) -> Value {
    d.map(|d| Value::String(d.format("%Y-%m-%d").to_string()))
        .unwrap_or(Value::Null)
}

pub fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Working-day timeline for one calendar: index ↔ date mapping over a bounded window.
pub struct WorkIndex {
    pub days: Vec<NaiveDate>,
}

impl WorkIndex {
    pub fn new(cal: &Calendar, lo: NaiveDate, hi: NaiveDate) -> Self {
        let mut days = Vec::new();
        let mut d = lo;
        let mut guard = 0;
        while d <= hi && guard < 40_000 {
            if cal.is_work(d) {
                days.push(d);
            }
            d += Duration::days(1);
            guard += 1;
        }
        if days.is_empty() {
            // A calendar with no working time at all: fall back to every day so dates still map.
            let mut d = lo;
            while d <= hi && days.len() < 40_000 {
                days.push(d);
                d += Duration::days(1);
            }
        }
        WorkIndex { days }
    }

    /// Working days strictly before `d` (start-of-day position).
    pub fn start_idx(&self, d: Dt) -> f64 {
        let date = d.date();
        let base = self.days.partition_point(|x| *x < date) as f64;
        // A start stamped at the end of a working day really begins on the next one.
        if d.time() >= NaiveTime::from_hms_opt(17, 0, 0).unwrap_or_default()
            && self.days.binary_search(&date).is_ok()
        {
            base + 1.0
        } else {
            base
        }
    }

    /// Working days up to and including `d` (end-of-day position).
    pub fn finish_idx(&self, d: Dt) -> f64 {
        let date = d.date();
        if d.time() <= NaiveTime::from_hms_opt(8, 0, 0).unwrap_or_default() {
            // Midnight / start-of-day finish means "finished by the end of the previous working day".
            self.days.partition_point(|x| *x < date) as f64
        } else {
            self.days.partition_point(|x| *x <= date) as f64
        }
    }

    pub fn date_at_start(&self, idx: f64) -> NaiveDate {
        let i = (idx.floor().max(0.0) as usize).min(self.days.len().saturating_sub(1));
        self.days[i]
    }

    pub fn date_at_finish(&self, idx: f64) -> NaiveDate {
        let i = (idx.ceil() as i64 - 1).max(0) as usize;
        self.days[i.min(self.days.len().saturating_sub(1))]
    }
}

/// Window of dates covering every date in the schedule, padded so CPM indices never fall off the ends.
pub fn date_window(s: &Schedule) -> (NaiveDate, NaiveDate) {
    let mut lo: Option<NaiveDate> = None;
    let mut hi: Option<NaiveDate> = None;
    let mut push = |d: Option<Dt>| {
        if let Some(d) = d {
            let d = d.date();
            lo = Some(lo.map_or(d, |l| l.min(d)));
            hi = Some(hi.map_or(d, |h| h.max(d)));
        }
    };
    push(s.project.start);
    push(s.project.finish);
    push(s.project.status_date);
    let mut total = 0.0;
    for a in &s.activities {
        for d in [
            a.start,
            a.finish,
            a.baseline_start,
            a.baseline_finish,
            a.actual_start,
            a.actual_finish,
        ] {
            push(d);
        }
        if let Some((_, d)) = a.constraint {
            push(d);
        }
        total += a.duration.max(0.0);
    }
    for r in &s.relations {
        total += r.lag.max(0.0);
    }
    let today = chrono::Local::now().date_naive();
    let lo = lo.unwrap_or(today) - Duration::days(400);
    let span = (total * 1.6).min(365.0 * 60.0) as i64;
    let hi = hi.unwrap_or(today) + Duration::days(span + 400);
    (lo, hi.min(lo + Duration::days(365 * 80)))
}
