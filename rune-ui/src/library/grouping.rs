//! Skill grouping, ACP harness command splitting, and unified Library row grouping.
//!
//! Ports `crates/desktop/ui/src/components/library/grouping.ts` plus date/project row grouping
//! buckets for `UnifiedLibrary`.
//!
//! Owned by lane `library-core`.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::library::sources_registry::LibraryRow;
use crate::wire::types::{HarnessCommand, SkillMeta};

pub const LOCAL_GROUP: &str = "Local";
pub const NO_PROJECT_GROUP: &str = "No project";

#[derive(Clone, Debug)]
pub struct SkillGroup {
    pub source: String,
    pub skills: Vec<SkillMeta>,
}

#[derive(Clone, Debug, Default)]
pub struct HarnessSplit {
    pub skills: Vec<(String, String)>,
    pub commands: Vec<HarnessCommand>,
}

/// Case-insensitive comparison with exact-string tie-breaker (matches JS `localeCompare`).
fn cmp_ci(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
}

/// Group `/skills` entries whose `name` or `description` contains `query` (case-insensitive)
/// by source — `Local` first, then each cloned repo alphabetically — with skills inside each
/// group sorted by name.
pub fn group_skills(skills: &[SkillMeta], query: &str) -> Vec<SkillGroup> {
    let q = query.trim().to_lowercase();
    let mut by_source: BTreeMap<String, Vec<SkillMeta>> = BTreeMap::new();

    for skill in skills {
        if !q.is_empty()
            && !skill.name.to_lowercase().contains(&q)
            && !skill.description.to_lowercase().contains(&q)
        {
            continue;
        }
        let source = skill
            .repo
            .clone()
            .unwrap_or_else(|| LOCAL_GROUP.to_string());
        by_source.entry(source).or_default().push(skill.clone());
    }

    let mut groups: Vec<SkillGroup> = by_source
        .into_iter()
        .map(|(source, mut list)| {
            list.sort_by(|a, b| cmp_ci(&a.name, &b.name));
            SkillGroup {
                source,
                skills: list,
            }
        })
        .collect();

    groups.sort_by(|a, b| match (a.source == LOCAL_GROUP, b.source == LOCAL_GROUP) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => cmp_ci(&a.source, &b.source),
    });

    groups
}

/// Split an ACP child harness manifest into `skill:<name>` entries (shown by bare name) and
/// regular harness commands, filtering both by `query` (case-insensitive) across name/description.
pub fn split_harness_commands(cmds: &[HarnessCommand], query: &str) -> HarnessSplit {
    let q = query.trim().to_lowercase();
    let mut skills = Vec::new();
    let mut commands = Vec::new();

    for cmd in cmds {
        if !q.is_empty()
            && !cmd.name.to_lowercase().contains(&q)
            && !cmd.description.to_lowercase().contains(&q)
        {
            continue;
        }
        if let Some(bare) = cmd.name.strip_prefix("skill:") {
            skills.push((bare.to_string(), cmd.description.clone()));
        } else {
            commands.push(cmd.clone());
        }
    }

    HarnessSplit { skills, commands }
}

/// True for a local `<name>.md` skill: the only kind `add_skill` may rewrite
/// (repo skills and `SKILL.md` directories are read-only).
pub fn is_editable(skill: &SkillMeta) -> bool {
    if skill.repo.is_some() {
        return false;
    }
    let lower = skill.path.to_ascii_lowercase();
    !(lower.ends_with("/skill.md") || lower.ends_with("\\skill.md"))
}

/// Resolve the clone directory of a repo skill (`…/skills/<repo>/…` → `…/skills/<repo>`),
/// or `None` for local skills.
pub fn repo_dir(skill: &SkillMeta) -> Option<String> {
    let repo = skill.repo.as_deref()?;
    let needle = format!("/{repo}/");
    let at = skill.path.rfind(&needle)?;
    Some(skill.path[..at + 1 + repo.len()].to_string())
}

// ---------------------------------------------------------------------------
// Unified Library row grouping (Date buckets / Project buckets / None)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LibraryGroupBy {
    #[default]
    None,
    Date,
    Project,
}

#[derive(Clone, Debug)]
pub struct RowGroup<'a> {
    pub key: String,
    pub label: String,
    pub rows: Vec<&'a LibraryRow>,
}

const DAY_MS: i64 = 86_400_000;

fn local_day_index(epoch_ms: u64, offset_ms: i64) -> i64 {
    (epoch_ms as i64).saturating_add(offset_ms).div_euclid(DAY_MS)
}

/// Group filtered/sorted [`LibraryRow`] slices by `Date` (`Today`, `Yesterday`, `This week`,
/// `This month`, `Earlier`), by `Project` (alphabetical, `No project` last), or `None`.
pub fn group_rows<'a>(
    rows: &[&'a LibraryRow],
    group_by: LibraryGroupBy,
    now_ms: u64,
) -> Vec<RowGroup<'a>> {
    if rows.is_empty() {
        return Vec::new();
    }

    match group_by {
        LibraryGroupBy::None => vec![RowGroup {
            key: "all".into(),
            label: String::new(),
            rows: rows.to_vec(),
        }],
        LibraryGroupBy::Date => {
            let offset_ms = crate::bg::local_utc_offset_ms(now_ms as i64);
            let today = local_day_index(now_ms, offset_ms);

            let mut today_rows = Vec::new();
            let mut yesterday_rows = Vec::new();
            let mut week_rows = Vec::new();
            let mut month_rows = Vec::new();
            let mut earlier_rows = Vec::new();

            for &row in rows {
                if row.updated_ms == 0 {
                    earlier_rows.push(row);
                    continue;
                }
                let day = local_day_index(row.updated_ms, offset_ms);
                let diff = today - day;
                if diff <= 0 {
                    today_rows.push(row);
                } else if diff == 1 {
                    yesterday_rows.push(row);
                } else if diff < 7 {
                    week_rows.push(row);
                } else if diff < 30 {
                    month_rows.push(row);
                } else {
                    earlier_rows.push(row);
                }
            }

            let buckets = [
                ("date:today", "Today", today_rows),
                ("date:yesterday", "Yesterday", yesterday_rows),
                ("date:this-week", "This week", week_rows),
                ("date:this-month", "This month", month_rows),
                ("date:earlier", "Earlier", earlier_rows),
            ];

            buckets
                .into_iter()
                .filter(|(_, _, list)| !list.is_empty())
                .map(|(key, label, list)| RowGroup {
                    key: key.to_string(),
                    label: label.to_string(),
                    rows: list,
                })
                .collect()
        }
        LibraryGroupBy::Project => {
            let mut named: BTreeMap<String, (String, Vec<&'a LibraryRow>)> = BTreeMap::new();
            let mut unassigned: Vec<&'a LibraryRow> = Vec::new();

            for &row in rows {
                let proj = row.project.as_deref().map(str::trim).filter(|p| !p.is_empty());
                if let Some(name) = proj {
                    let norm_key = name.to_lowercase();
                    let entry = named
                        .entry(norm_key)
                        .or_insert_with(|| (name.to_string(), Vec::new()));
                    entry.1.push(row);
                } else {
                    unassigned.push(row);
                }
            }

            let mut out: Vec<RowGroup<'a>> = named
                .into_values()
                .map(|(label, list)| RowGroup {
                    key: format!("project:{label}"),
                    label,
                    rows: list,
                })
                .collect();

            out.sort_by(|a, b| cmp_ci(&a.label, &b.label));

            if !unassigned.is_empty() {
                out.push(RowGroup {
                    key: "project:__none__".into(),
                    label: NO_PROJECT_GROUP.into(),
                    rows: unassigned,
                });
            }

            out
        }
    }
}
