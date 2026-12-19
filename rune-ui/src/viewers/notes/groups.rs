//! Note grouping & recency bucketing (`components/notes/groups.ts` + `lib/recency.ts`).
//!
//! Frozen seam: `pub fn group_label(updated_at_ms: i64, now_ms: i64) -> &'static str`.

use std::collections::BTreeMap;

use crate::viewers::notes::stats::calendar_day_ordinal;
use crate::wire::types::DocSummary;

/// Recency bucket label for a document timestamp (local calendar day boundaries),
/// matching `lib/recency.ts`.
pub fn group_label(updated_at_ms: i64, now_ms: i64) -> &'static str {
    let lt = rune::LocalTime::at(updated_at_ms);
    let now = rune::LocalTime::at(now_ms);
    let diff_days = calendar_day_ordinal(now.year, now.month, now.day)
        - calendar_day_ordinal(lt.year, lt.month, lt.day);
    if diff_days <= 0 {
        "Today"
    } else if diff_days == 1 {
        "Yesterday"
    } else if diff_days <= 7 {
        "Previous 7 days"
    } else {
        "Older"
    }
}

/// Ordered recency buckets matching `RECENCY_ORDER` in `lib/recency.ts`.
pub const RECENCY_ORDER: [&str; 4] = ["Today", "Yesterday", "Previous 7 days", "Older"];

/// How the Notes list groups its rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotesGroupBy {
    #[default]
    Project,
    Recency,
}

/// Kind filter pill on the Notes list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotesKindFilter {
    #[default]
    All,
    Notes,
    Boards,
}

/// One grouped section of documents.
#[derive(Clone, Debug)]
pub struct NoteGroup<'a> {
    /// Stable collapsible key (`"project:<name>"`, `"project:__none__"`, `"recency:<bucket>"`).
    pub key: String,
    /// Display heading (`"Project name"`, `"Ungrouped"`, `"Today"`, …).
    pub label: String,
    /// Project name if this group represents a named project (for per-group `+` action & dot).
    pub project: Option<String>,
    /// Documents in this group, sorted newest-first.
    pub docs: Vec<&'a DocSummary>,
}

/// Group `docs` either by project (named projects sorted by latest activity, then `"Ungrouped"`)
/// or by local calendar recency buckets (`Today`, `Yesterday`, `Previous 7 days`, `Older`).
pub fn group_notes<'a>(
    docs: &[&'a DocSummary],
    by: NotesGroupBy,
    now_ms: i64,
) -> Vec<NoteGroup<'a>> {
    match by {
        NotesGroupBy::Recency => {
            let mut buckets: [Vec<&'a DocSummary>; 4] = Default::default();
            for &doc in docs {
                let lbl = group_label(doc.updated_ms, now_ms);
                let idx = match lbl {
                    "Today" => 0,
                    "Yesterday" => 1,
                    "Previous 7 days" => 2,
                    _ => 3,
                };
                buckets[idx].push(doc);
            }
            let mut groups = Vec::new();
            for (idx, mut list) in buckets.into_iter().enumerate() {
                if list.is_empty() {
                    continue;
                }
                list.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
                let label = RECENCY_ORDER[idx];
                groups.push(NoteGroup {
                    key: format!("recency:{label}"),
                    label: label.to_owned(),
                    project: None,
                    docs: list,
                });
            }
            groups
        }
        NotesGroupBy::Project => {
            let mut by_project: BTreeMap<String, Vec<&'a DocSummary>> = BTreeMap::new();
            let mut ungrouped: Vec<&'a DocSummary> = Vec::new();
            for &doc in docs {
                match doc.project.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                    Some(proj) => by_project.entry(proj.to_owned()).or_default().push(doc),
                    None => ungrouped.push(doc),
                }
            }
            let mut named: Vec<(String, i64, Vec<&'a DocSummary>)> = by_project
                .into_iter()
                .map(|(name, mut list)| {
                    list.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
                    let latest = list.first().map(|d| d.updated_ms).unwrap_or(0);
                    (name, latest, list)
                })
                .collect();
            named.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

            let mut groups: Vec<NoteGroup<'a>> = named
                .into_iter()
                .map(|(name, _, list)| NoteGroup {
                    key: format!("project:{name}"),
                    label: name.clone(),
                    project: Some(name),
                    docs: list,
                })
                .collect();

            if !ungrouped.is_empty() {
                ungrouped.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
                groups.push(NoteGroup {
                    key: "project:__none__".to_owned(),
                    label: "Ungrouped".to_owned(),
                    project: None,
                    docs: ungrouped,
                });
            }
            groups
        }
    }
}

/// Resolve the default project for a new note from the active workspace lens & recent project
/// (`components/notes/groups.ts:newNoteProject`).
pub fn new_note_project(s: &crate::app::State) -> Option<String> {
    let lens = crate::sidebar::workspaces::active_lens(s);
    let last = s
        .pickers
        .last_project_by_lens
        .get(&lens.id)
        .and_then(|v| v.as_deref());
    let archived: std::collections::BTreeSet<String> = s
        .pickers
        .projects
        .iter()
        .filter(|p| p.status == "archived")
        .map(|p| p.name.clone())
        .collect();
    crate::new_chat::pickers::defaults::resolve_default_project(&lens, None, last, &archived)
}

/// Context-aware button label (`New note` / `New note in <project>` / `New board`).
pub fn new_note_label(kind: &str, project: Option<&str>) -> String {
    let noun = if kind == "board" { "board" } else { "note" };
    match project.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => format!("New {noun} in {p}"),
        None => format!("New {noun}"),
    }
}
