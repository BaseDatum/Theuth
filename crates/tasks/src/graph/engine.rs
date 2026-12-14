//! 243 (C) Pure deterministic execution-graph engine:
//! - D4 predicate evaluation (closed set)
//! - D5 back-edge loop limits and `over` escalation
//! - D7 parameter defaulting / regex validation and `requires:` enforcement
//! - D10 stage brief template rendering and `<stage>` wake block formatting
//! - D11 shell-quoted param substitution for mechanical actions
//! - D16 per-stage `tools_profile` meet (`holder_loadout ∩ stage_profile`)

use std::collections::BTreeMap;
use std::path::Path;

use crate::graph::file::{
    GraphSpec, Predicate, SetField, StageSpec, TARGET_END, TARGET_MANAGER,
};
use crate::types::{Owner, StageVerdict, Task, UserDecision};

/// Reserved `Task.stage` value while a task is sent back to a manager (243 D7, D9).
pub const STAGE_MANAGER: &str = "@manager";

/// Reserved `Task.stage` value once a graph task reaches `end` (243 §0.2, D8).
pub const STAGE_END: &str = TARGET_END;

/// Context carried across a transition into the next stage's `<stage>` brief (243 D10).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrevStage {
    /// Stage id transitioned from.
    pub stage: String,
    /// Optional note from a verdict, route, or transition.
    pub note: Option<String>,
    /// Output tail (≤ 2 KiB) of the last mechanical action, if any.
    pub output: Option<String>,
}

/// Inputs to deterministic D4/D5 transition evaluation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransitionInput {
    /// Process exit status of an action stage (`Some(0)` = ok).
    pub exit_code: Option<i32>,
    /// `true` on action timeout, spawn failure, or missing tree cwd (counts as `exit_fail`).
    pub action_failed: bool,
    /// `true` when a non-verdict role stage holder disposed `done`.
    pub disposed_done: bool,
    /// Verdict submitted by a `verdict: true` role stage holder (`accept` | `send_back`).
    pub verdict: Option<StageVerdict>,
    /// User decision on a `role: user` stage's decision packet (`approve` | `refuse`).
    pub user_decision: Option<UserDecision>,
    /// `true` when the stage packet has non-empty `checks` and every check has `done: true`.
    pub checks_done: bool,
    /// Number of times the current stage has been entered so far (for `round_below: N`).
    pub stage_entries: u32,
}

/// Result of evaluating a stage's outgoing transitions in file order (243 D4, D5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransitionOutcome {
    /// First matching transition won.
    Matched {
        /// Effective target (`<stage>`, `"end"`, `"manager"`, or `"user"` when `over: user` triggers).
        target: String,
        /// Edge key `"<from>><to>"` tracked in `Task.rounds` (D7).
        edge_key: String,
        /// Human-readable summary of the matching `when:` predicate(s).
        matched_label: String,
        /// `(round_number, limit)` when the transition has a D5 loop limit.
        round: Option<(u32, u32)>,
        /// `true` when traversal `limit + 1` redirected to `over`.
        exceeded_limit: bool,
        /// Original `to:` target of the matched transition (used in the limit-reached message).
        original_to: String,
    },
    /// No transition matched → escalate to `manager` with reason `no transition matched` (D4).
    NoMatch,
}

/// Evaluate one D4 predicate against `task` and `input`.
#[must_use]
pub fn eval_predicate(pred: &Predicate, task: &Task, input: &TransitionInput) -> bool {
    match pred {
        Predicate::ExitOk => !input.action_failed && input.exit_code == Some(0),
        Predicate::ExitFail => input.action_failed || input.exit_code != Some(0),
        Predicate::Exit { codes } => {
            !input.action_failed && input.exit_code.is_some_and(|c| codes.contains(&c))
        }
        Predicate::Done => input.disposed_done,
        Predicate::Accept => input.verdict == Some(StageVerdict::Accept),
        Predicate::SendBack => input.verdict == Some(StageVerdict::SendBack),
        Predicate::ChecksDone => input.checks_done,
        Predicate::Set { field } => match field {
            SetField::DoneWhen => task
                .done_when
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            SetField::External => !task.external.is_empty(),
            SetField::Attachments => !task.attachments.is_empty(),
            SetField::Tree => task.tree.is_some(),
        },
        Predicate::RoundBelow { n } => input.stage_entries < *n,
        Predicate::Approve => input.user_decision == Some(UserDecision::Approve),
        Predicate::Refuse => input.user_decision == Some(UserDecision::Refuse),
        Predicate::Always => true,
    }
}

/// Evaluate `stage.next` in file order; the first transition whose predicates all hold wins (D4, D5).
#[must_use]
pub fn evaluate_transitions(
    stage: &StageSpec,
    task: &Task,
    input: &TransitionInput,
) -> TransitionOutcome {
    for tr in &stage.next {
        if !tr.when.iter().all(|p| eval_predicate(p, task, input)) {
            continue;
        }
        let matched_label = tr
            .when
            .iter()
            .map(Predicate::display_label)
            .collect::<Vec<_>>()
            .join(" + ");
        let edge_key = format!("{}>{}", stage.id, tr.to);
        if let Some(limit) = tr.limit {
            let next_count = task.rounds.get(&edge_key).copied().unwrap_or(0) + 1;
            if next_count > limit {
                let over = tr
                    .over
                    .clone()
                    .unwrap_or_else(|| TARGET_MANAGER.to_owned());
                return TransitionOutcome::Matched {
                    target: over,
                    edge_key,
                    matched_label,
                    round: Some((limit, limit)),
                    exceeded_limit: true,
                    original_to: tr.to.clone(),
                };
            }
            return TransitionOutcome::Matched {
                target: tr.to.clone(),
                edge_key,
                matched_label,
                round: Some((next_count, limit)),
                exceeded_limit: false,
                original_to: tr.to.clone(),
            };
        }
        return TransitionOutcome::Matched {
            target: tr.to.clone(),
            edge_key,
            matched_label,
            round: None,
            exceeded_limit: false,
            original_to: tr.to.clone(),
        };
    }
    TransitionOutcome::NoMatch
}

/// Validate and fill defaults for filing parameters against `spec.params` (D1, D2, D7).
pub fn resolve_params(
    spec: &GraphSpec,
    provided: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    for key in provided.keys() {
        if !spec.params.contains_key(key) {
            return Err(format!(
                "graph '{}': unknown param '{key}'",
                spec.name
            ));
        }
    }
    let mut out = BTreeMap::new();
    for (name, pspec) in &spec.params {
        let val = provided
            .get(name)
            .cloned()
            .or_else(|| pspec.default.clone());
        match val {
            None => {
                if pspec.required {
                    return Err(format!(
                        "graph '{}': missing required param '{name}'",
                        spec.name
                    ));
                }
            }
            Some(v) => {
                if pspec.required && v.trim().is_empty() {
                    return Err(format!(
                        "graph '{}': required param '{name}' is empty",
                        spec.name
                    ));
                }
                if let Some(pat) = &pspec.pattern {
                    let re = regex::Regex::new(pat)
                        .map_err(|e| format!("graph '{}': param '{name}' bad pattern: {e}", spec.name))?;
                    if !re.is_match(&v) {
                        return Err(format!(
                            "graph '{}': param '{name}' value {v:?} does not match pattern {pat:?}",
                            spec.name
                        ));
                    }
                }
                out.insert(name.clone(), v);
            }
        }
    }
    Ok(out)
}

/// Enforce `spec.requires` at filing time (D2 closing rule: e.g. `requires: [done_when]`).
pub fn check_requires(
    spec: &GraphSpec,
    done_when: Option<&str>,
    external: &[String],
    attachments: &[agent::attach::AttachRef],
) -> Result<(), String> {
    for req in &spec.requires {
        match req.as_str() {
            "done_when" => {
                if done_when.map(str::trim).unwrap_or("").is_empty() {
                    return Err(format!(
                        "graph '{}' requires `done_when` to be set",
                        spec.name
                    ));
                }
            }
            "external" => {
                if external.is_empty() {
                    return Err(format!(
                        "graph '{}' requires `external` to be non-empty",
                        spec.name
                    ));
                }
            }
            "attachments" => {
                if attachments.is_empty() {
                    return Err(format!(
                        "graph '{}' requires `attachments` to be non-empty",
                        spec.name
                    ));
                }
            }
            other => {
                return Err(format!(
                    "graph '{}': unsupported requires field '{other}'",
                    spec.name
                ));
            }
        }
    }
    Ok(())
}

/// POSIX single-quote shell escaping (`'` → `'\''`) for D11 `run` param substitution.
#[must_use]
pub fn shell_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Substitute `{{params.<name>}}` in a D11 `run:` command template with shell-quoted values.
/// Nothing else is interpolated.
#[must_use]
pub fn render_action_command(template: &str, params: &BTreeMap<String, String>) -> String {
    substitute_params(template, params, true)
}

/// Substitute `{{params.<name>}}` verbatim (unquoted) for direct argv execution (`git worktree`).
#[must_use]
pub fn render_raw_params(template: &str, params: &BTreeMap<String, String>) -> String {
    substitute_params(template, params, false)
}

fn substitute_params(template: &str, params: &BTreeMap<String, String>, quoted: bool) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("}}") else {
            out.push_str(&rest[open..]);
            return out;
        };
        let token = after_open[..close].trim();
        if let Some(pname) = token.strip_prefix("params.") {
            let val = params.get(pname).map(String::as_str).unwrap_or("");
            if quoted {
                out.push_str(&shell_quote(val));
            } else {
                out.push_str(val);
            }
        } else {
            out.push_str(&rest[open..open + 2 + close + 2]);
        }
        rest = &after_open[close + 2..];
    }
    out.push_str(rest);
    out
}

/// Expand `{{#prev}}…{{/prev}}` blocks and substitute the D10 closed template variable set.
/// Literal substitution only; no logic.
#[must_use]
pub fn render_brief(
    template: &str,
    task: &Task,
    holder: &Owner,
    prev: Option<&PrevStage>,
    round: Option<(u32, u32)>,
) -> String {
    let section_expanded = expand_prev_sections(template, prev.is_some());
    let holder_str = match holder {
        Owner::Agent(a) => a.as_str(),
        Owner::User => "user",
        Owner::System => "system",
    };
    let mut out = String::with_capacity(section_expanded.len());
    let mut rest = section_expanded.as_str();
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("}}") else {
            out.push_str(&rest[open..]);
            return out;
        };
        let token = after_open[..close].trim();
        let val: Option<String> = match token {
            "task.title" => Some(task.title.clone()),
            "task.brief" => Some(task.brief.clone()),
            "task.done_when" => Some(task.done_when.clone().unwrap_or_default()),
            "task.id" => Some(task.id.0.clone()),
            "tree.path" => Some(
                task.tree
                    .as_ref()
                    .map(|t| t.path.clone())
                    .unwrap_or_default(),
            ),
            "tree.branch" => Some(
                task.tree
                    .as_ref()
                    .and_then(|t| t.branch.clone())
                    .unwrap_or_default(),
            ),
            "tree.head" => Some(
                task.tree
                    .as_ref()
                    .and_then(|t| t.head.clone())
                    .unwrap_or_default(),
            ),
            "tree.engine" => Some(
                task.tree
                    .as_ref()
                    .map(|t| t.engine.clone())
                    .unwrap_or_default(),
            ),
            "prev.stage" => Some(prev.map(|p| p.stage.clone()).unwrap_or_default()),
            "prev.note" => Some(prev.and_then(|p| p.note.clone()).unwrap_or_default()),
            "prev.output" => Some(prev.and_then(|p| p.output.clone()).unwrap_or_default()),
            "round" => Some(round.map(|(r, _)| r.to_string()).unwrap_or_default()),
            "limit" => Some(round.map(|(_, l)| l.to_string()).unwrap_or_default()),
            "holder" => Some(holder_str.to_owned()),
            _ => token
                .strip_prefix("params.")
                .map(|p| task.params.get(p).cloned().unwrap_or_default()),
        };
        match val {
            Some(v) => out.push_str(&v),
            None => out.push_str(&rest[open..open + 2 + close + 2]),
        }
        rest = &after_open[close + 2..];
    }
    out.push_str(rest);
    out.trim().to_owned()
}

fn expand_prev_sections(template: &str, has_prev: bool) -> String {
    const OPEN: &str = "{{#prev}}";
    const CLOSE: &str = "{{/prev}}";
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + OPEN.len()..];
        let Some(end) = after_open.find(CLOSE) else {
            out.push_str(&rest[start..]);
            return out;
        };
        if has_prev {
            out.push_str(&after_open[..end]);
        }
        rest = &after_open[end + CLOSE.len()..];
    }
    out.push_str(rest);
    out
}

/// Format the D10 `<stage ...>...</stage>` block carried by a targeted wake.
#[must_use]
pub fn render_stage_block(
    task: &Task,
    spec: &GraphSpec,
    stage: &StageSpec,
    holder: &Owner,
    prev: Option<&PrevStage>,
    round: Option<(u32, u32)>,
) -> String {
    let graph_pin = task.graph.as_deref().unwrap_or(spec.name.as_str());
    let next_summary = stage
        .next
        .iter()
        .map(|tr| {
            let cond = tr
                .when
                .iter()
                .map(Predicate::display_label)
                .collect::<Vec<_>>()
                .join(" + ");
            format!("{cond} → {}", tr.to)
        })
        .collect::<Vec<_>>()
        .join(" · ");

    let mut header = format!(
        "<stage graph=\"{}\" stage=\"{}\"",
        escape_attr(graph_pin),
        escape_attr(&stage.id),
    );
    if let Some((r, l)) = round {
        header.push_str(&format!(" round=\"{r}/{l}\""));
    }
    if stage.verdict {
        header.push_str(" verdict=\"true\"");
    }
    if let Some(tree) = &task.tree {
        header.push_str(&format!(" tree=\"{}\"", escape_attr(&tree.path)));
    }
    if let Some(tp) = &stage.tools_profile {
        header.push_str(&format!(" tools_profile=\"{}\"", escape_attr(tp)));
    }
    if !next_summary.is_empty() {
        header.push_str(&format!(" next=\"{}\"", escape_attr(&next_summary)));
    }
    header.push('>');

    let body = match stage.brief.as_deref() {
        Some(tmpl) if !tmpl.trim().is_empty() => render_brief(tmpl, task, holder, prev, round),
        _ => default_stage_brief(stage, prev, round),
    };

    if body.is_empty() {
        format!("{header}\n</stage>")
    } else {
        format!("{header}\n{body}\n</stage>")
    }
}

fn default_stage_brief(
    stage: &StageSpec,
    prev: Option<&PrevStage>,
    round: Option<(u32, u32)>,
) -> String {
    let mut lines = Vec::new();
    if stage.verdict {
        lines.push(format!(
            "Stage `{}` (verdict): answer with `task_update(verdict: \"accept\" | \"send_back\", note: ...)`.",
            stage.id
        ));
    } else {
        lines.push(format!(
            "Stage `{}`: finish with `task_update(disposition: {{ type: \"done\" }})`.",
            stage.id
        ));
    }
    if let Some(p) = prev {
        let mut s = format!("From stage `{}`", p.stage);
        if let Some((r, l)) = round {
            s.push_str(&format!(" (round {r}/{l})"));
        }
        if let Some(note) = p.note.as_deref().filter(|n| !n.trim().is_empty()) {
            s.push_str(&format!(": {}", note.trim()));
        }
        lines.push(s);
        if let Some(out) = p.output.as_deref().filter(|o| !o.trim().is_empty()) {
            lines.push(format!("Previous action output tail:\n{}", out.trim()));
        }
    }
    lines.join("\n")
}

fn escape_attr(s: &str) -> String {
    s.replace('"', "&quot;")
}

/// Extract `tools_profile="..."` from a `<stage ...>` wake body, if present (243 D16).
#[must_use]
pub fn extract_stage_tools_profile(wake_body: &str) -> Option<String> {
    let trimmed = wake_body.trim_start();
    if !trimmed.starts_with("<stage ") {
        return None;
    }
    let line_end = trimmed.find('>')?;
    let header = &trimmed[..line_end];
    let marker = "tools_profile=\"";
    let start = header.find(marker)? + marker.len();
    let rest = &header[start..];
    let end = rest.find('"')?;
    let val = rest[..end].trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_owned())
    }
}

/// 243 D16: compute the meet (`holder_loadout ∩ stage_profile`) for a graph stage with
/// `tools_profile: <stage_profile>`.
///
/// Per group, takes `min(holder, stage)` (`Off < OnRequest < Included`), intersects skills
/// and MCP servers, and unions `never` restrictions so a stage can only narrow what its
/// holder already may do.
pub fn meet_stage_profile(
    data_dir: &Path,
    holder_loadout: &tools::SessionLoadout,
    stage_profile: &str,
    frozen_at_ms: i64,
) -> Result<tools::SessionLoadout, String> {
    let profile = tools::profiles::load_profile(data_dir, stage_profile)?;
    let stage_loadout =
        tools::profiles::resolve_profiles(&[profile], &[], &[], frozen_at_ms)?;
    Ok(holder_loadout.intersect(&stage_loadout, frozen_at_ms))
}

/// Return the next verdict stage reachable from `stage` on the primary path (used for D8
/// `reviewer` derivation when entering a non-verdict role stage).
#[must_use]
pub fn next_verdict_stage<'a>(spec: &'a GraphSpec, stage: &StageSpec) -> Option<&'a StageSpec> {
    let mut visited = std::collections::HashSet::new();
    let mut cur = stage.id.as_str();
    visited.insert(cur);
    for _ in 0..spec.stages.len() {
        let st = spec.stage(cur)?;
        let next_target = st
            .next
            .iter()
            .map(|t| t.to.as_str())
            .find(|t| *t != TARGET_END && *t != TARGET_MANAGER && !visited.contains(*t))?;
        let target_stage = spec.stage(next_target)?;
        if target_stage.verdict {
            return Some(target_stage);
        }
        visited.insert(next_target);
        cur = next_target;
    }
    None
}
