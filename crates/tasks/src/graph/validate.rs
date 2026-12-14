//! D2 structural, semantic, template, dominance, back-edge, and closing-rule
//! validation for execution graphs.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::graph::file::{
    DEFAULT_BACK_EDGE_LIMIT, FREEFORM, GraphSpec, MAX_ACTION_TIMEOUT_SECS, Predicate, ROLE_USER,
    StageAction, StageSpec, TARGET_END, TARGET_MANAGER, TreeSpec, validate_name,
};

/// Validate an identifier matching `[a-z][a-z0-9-]{0,31}` (D2: roles, params, locks).
pub fn is_valid_ident(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Validate a stage id matching `[a-z][a-z0-9_-]{0,31}` (allows underscores such
/// as `release_check` and `write_up` in D1/D17; refuses reserved targets).
pub fn is_valid_stage_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    if matches!(s, TARGET_END | TARGET_MANAGER) {
        return false;
    }
    bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Validate and normalize `graph` in place (D2, D4, D5, D10, D11, D12, D16).
///
/// - When `allow_builtin_freeform` is `false`, a graph named `"freeform"` is
///   refused (`freeform` is built-in and not overridable, D7).
/// - On success, back edges from non-`user` stages without an explicit `limit`
///   have `limit: Some(2)` and `over: Some("manager")` filled in (D2, D5).
pub fn validate(graph: &mut GraphSpec, allow_builtin_freeform: bool) -> Result<(), String> {
    validate_with_profiles(graph, allow_builtin_freeform, None)
}

/// Like [`validate`], additionally checking `tools_profile` existence against
/// `known_profiles` when `Some`.
pub fn validate_with_profiles(
    graph: &mut GraphSpec,
    allow_builtin_freeform: bool,
    known_profiles: Option<&HashSet<String>>,
) -> Result<(), String> {
    validate_name(&graph.name)?;

    if graph.name == FREEFORM {
        if !allow_builtin_freeform {
            return Err("freeform is built-in and cannot be overridden".into());
        }
        if !graph.stages.is_empty() || graph.start.is_some() {
            return Err("freeform must have no start and no stages".into());
        }
        return Ok(());
    }

    // Top-level metadata checks.
    if let Some(lock) = &graph.lock
        && !is_valid_ident(lock)
    {
        return Err(format!(
            "lock: invalid lock name '{lock}' (expected [a-z][a-z0-9-]{{0,31}})"
        ));
    }
    for req in &graph.requires {
        if !matches!(req.as_str(), "done_when" | "external" | "attachments") {
            return Err(format!(
                "requires: unknown required field '{req}' (expected done_when, external, or attachments)"
            ));
        }
    }

    // Params validation (names, regex patterns, defaults).
    for (pname, pspec) in &graph.params {
        if !is_valid_ident(pname) {
            return Err(format!(
                "param '{pname}': invalid param name (expected [a-z][a-z0-9-]{{0,31}})"
            ));
        }
        if let Some(pat) = &pspec.pattern {
            let re = regex::Regex::new(pat)
                .map_err(|e| format!("param '{pname}': invalid pattern: {e}"))?;
            if let Some(def) = &pspec.default
                && !re.is_match(def)
            {
                return Err(format!(
                    "param '{pname}': default {def:?} does not match pattern {pat:?}"
                ));
            }
        }
    }

    // Stages & start presence.
    if graph.stages.is_empty() {
        return Err("stages: graph must define at least one stage".into());
    }
    let start = graph
        .start
        .clone()
        .ok_or_else(|| "start: missing start stage".to_owned())?;

    let mut stage_index: HashMap<String, usize> = HashMap::with_capacity(graph.stages.len());
    for (idx, st) in graph.stages.iter().enumerate() {
        if !is_valid_stage_id(&st.id) {
            return Err(format!(
                "stage '{}': invalid stage id (expected [a-z][a-z0-9_-]{{0,31}}, not 'end' or 'manager')",
                st.id
            ));
        }
        if stage_index.insert(st.id.clone(), idx).is_some() {
            return Err(format!("stage '{}': duplicate stage id", st.id));
        }
    }
    if !stage_index.contains_key(&start) {
        return Err(format!("start: unknown stage '{start}'"));
    }

    // Per-stage validation: role/action exclusivity, verdict, tools_profile, actions,
    // transitions, predicates, and template variables.
    for st in &graph.stages {
        validate_stage(st, &stage_index, &graph.params, known_profiles)?;
    }

    // Reachability from start and co-reachability to `end`.
    check_reachability(&start, &graph.stages, &stage_index)?;

    // `tree.same_as` dominance check (must precede on every path from start).
    check_tree_dominance(&start, &graph.stages, &stage_index)?;

    // Back-edge detection (DFS from `start`) and D5 default limit/over population.
    apply_back_edge_limits(&start, &mut graph.stages, &stage_index)?;

    // Closing rule (D2): every path to `end` passes a verdict stage whose role differs
    // from the first role stage, unless `requires: [done_when]`.
    let requires_done_when = graph.requires.iter().any(|r| r == "done_when");
    if !requires_done_when {
        check_closing_rule(&start, &graph.stages, &stage_index)?;
    }

    Ok(())
}

fn validate_stage(
    st: &StageSpec,
    stage_index: &HashMap<String, usize>,
    params: &std::collections::BTreeMap<String, crate::graph::file::ParamSpec>,
    known_profiles: Option<&HashSet<String>>,
) -> Result<(), String> {
    let id = &st.id;
    match (&st.role, &st.action) {
        (None, None) => {
            return Err(format!(
                "stage '{id}': must specify exactly one of role or action"
            ));
        }
        (Some(_), Some(_)) => {
            return Err(format!(
                "stage '{id}': cannot specify both role and action"
            ));
        }
        (Some(role), None) => {
            if !is_valid_ident(role) {
                return Err(format!(
                    "stage '{id}': invalid role name '{role}' (expected [a-z][a-z0-9-]{{0,31}})"
                ));
            }
            if let Some(tp) = &st.tools_profile {
                tools::profiles::validate_profile_name(tp)
                    .map_err(|e| format!("stage '{id}': tools_profile: {e}"))?;
                if let Some(known) = known_profiles
                    && !known.contains(tp)
                {
                    return Err(format!(
                        "stage '{id}': unknown tools_profile '{tp}'"
                    ));
                }
            }
        }
        (None, Some(action)) => {
            if st.verdict {
                return Err(format!("stage '{id}': verdict requires a role"));
            }
            if st.tools_profile.is_some() {
                return Err(format!("stage '{id}': tools_profile requires a role"));
            }
            validate_action(id, action, params)?;
        }
    }

    if let Some(brief) = &st.brief {
        validate_brief_templates(id, brief, params)?;
    }

    if let Some(TreeSpec::SameAs { stage }) = &st.tree {
        let Some(&target_idx) = stage_index.get(stage) else {
            return Err(format!(
                "stage '{id}': tree.same_as references unknown stage '{stage}'"
            ));
        };
        let _ = target_idx;
    }

    for tr in &st.next {
        if tr.when.is_empty() {
            return Err(format!(
                "stage '{id}': transition requires at least one predicate"
            ));
        }
        if tr.to != TARGET_END && tr.to != TARGET_MANAGER && !stage_index.contains_key(&tr.to) {
            return Err(format!(
                "stage '{id}': transition target '{}' is not a stage, 'end' or 'manager'",
                tr.to
            ));
        }
        if let Some(over) = &tr.over
            && over != TARGET_MANAGER
            && over != ROLE_USER
            && !stage_index.contains_key(over)
        {
            return Err(format!(
                "stage '{id}': over target '{over}' is not a stage, 'manager' or 'user'"
            ));
        }
        if tr.limit == Some(0) {
            return Err(format!("stage '{id}': transition limit must be at least 1"));
        }
        for pred in &tr.when {
            validate_predicate(st, pred)?;
        }
    }

    Ok(())
}

fn validate_action(
    stage_id: &str,
    action: &StageAction,
    params: &std::collections::BTreeMap<String, crate::graph::file::ParamSpec>,
) -> Result<(), String> {
    match action {
        StageAction::Run {
            run,
            timeout_secs,
            ..
        } => {
            if run.trim().is_empty() {
                return Err(format!("stage '{stage_id}': action run command is empty"));
            }
            if *timeout_secs == 0 || *timeout_secs > MAX_ACTION_TIMEOUT_SECS {
                return Err(format!(
                    "stage '{stage_id}': action timeout {timeout_secs}s out of range (1s..=2h)"
                ));
            }
            validate_action_templates(stage_id, run, params)?;
        }
        StageAction::Worktree { repo, git_ref } => {
            if repo.trim().is_empty() {
                return Err(format!("stage '{stage_id}': worktree repo is empty"));
            }
            if git_ref.trim().is_empty() {
                return Err(format!("stage '{stage_id}': worktree ref is empty"));
            }
            validate_action_templates(stage_id, repo, params)?;
            validate_action_templates(stage_id, git_ref, params)?;
        }
        StageAction::Cleanup => {}
    }
    Ok(())
}

fn validate_predicate(st: &StageSpec, pred: &Predicate) -> Result<(), String> {
    let id = &st.id;
    let is_action = st.action.is_some();
    let is_role = st.role.is_some();
    let is_user = st.role.as_deref() == Some(ROLE_USER);

    match pred {
        Predicate::ExitOk | Predicate::ExitFail => {
            if !is_action {
                return Err(format!(
                    "stage '{id}': predicate '{}' is only valid on action stages",
                    pred.display_label()
                ));
            }
        }
        Predicate::Exit { codes } => {
            if !is_action {
                return Err(format!(
                    "stage '{id}': predicate 'exit' is only valid on action stages"
                ));
            }
            if codes.is_empty() {
                return Err(format!(
                    "stage '{id}': exit predicate requires at least one code"
                ));
            }
        }
        Predicate::Done => {
            if !is_role || st.verdict {
                return Err(format!(
                    "stage '{id}': predicate 'done' is only valid on non-verdict role stages"
                ));
            }
        }
        Predicate::Accept | Predicate::SendBack => {
            if !is_role || !st.verdict {
                return Err(format!(
                    "stage '{id}': predicate '{}' is only valid on verdict role stages",
                    pred.display_label()
                ));
            }
        }
        Predicate::ChecksDone => {
            if !is_role {
                return Err(format!(
                    "stage '{id}': predicate 'checks_done' is only valid on role stages"
                ));
            }
        }
        Predicate::Approve | Predicate::Refuse => {
            if !is_user {
                return Err(format!(
                    "stage '{id}': predicate '{}' is only valid on role 'user' stages",
                    pred.display_label()
                ));
            }
        }
        Predicate::RoundBelow { n } => {
            if *n == 0 {
                return Err(format!("stage '{id}': round_below must be at least 1"));
            }
        }
        Predicate::Set { .. } | Predicate::Always => {}
    }
    Ok(())
}

/// D10 closed template variable set for `brief:`.
fn validate_brief_templates(
    stage_id: &str,
    text: &str,
    params: &std::collections::BTreeMap<String, crate::graph::file::ParamSpec>,
) -> Result<(), String> {
    let mut rest = text;
    let mut in_prev = false;
    while let Some(open) = rest.find("{{") {
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("}}") else {
            return Err(format!("stage '{stage_id}': unclosed template tag"));
        };
        let raw_tag = after_open[..close].trim();
        match raw_tag {
            "#prev" => {
                if in_prev {
                    return Err(format!(
                        "stage '{stage_id}': nested '{{{{#prev}}}}' section is not allowed"
                    ));
                }
                in_prev = true;
            }
            "/prev" => {
                if !in_prev {
                    return Err(format!(
                        "stage '{stage_id}': unmatched '{{{{/prev}}}}' closing tag"
                    ));
                }
                in_prev = false;
            }
            t if t.starts_with('#') || t.starts_with('/') => {
                return Err(format!(
                    "stage '{stage_id}': unknown template section '{{{{{t}}}}}'"
                ));
            }
            "task.title" | "task.brief" | "task.done_when" | "task.id" | "tree.path"
            | "tree.branch" | "tree.head" | "tree.engine" | "prev.stage" | "prev.note"
            | "prev.output" | "round" | "limit" | "holder" => {}
            t if t.starts_with("params.") => {
                let pname = &t["params.".len()..];
                if !params.contains_key(pname) {
                    return Err(format!(
                        "stage '{stage_id}': unknown template variable '{{{{{t}}}}}'"
                    ));
                }
            }
            other => {
                return Err(format!(
                    "stage '{stage_id}': unknown template variable '{{{{{other}}}}}'"
                ));
            }
        }
        rest = &after_open[close + 2..];
    }
    if in_prev {
        return Err(format!(
            "stage '{stage_id}': unclosed '{{{{#prev}}}}' section"
        ));
    }
    Ok(())
}

/// D11: in action strings (`run`, `worktree.repo`, `worktree.ref`), only `{{params.<name>}}`
/// is interpolated (shell-quoted at runtime).
fn validate_action_templates(
    stage_id: &str,
    text: &str,
    params: &std::collections::BTreeMap<String, crate::graph::file::ParamSpec>,
) -> Result<(), String> {
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("}}") else {
            return Err(format!("stage '{stage_id}': unclosed template tag in action"));
        };
        let raw_tag = after_open[..close].trim();
        let Some(pname) = raw_tag.strip_prefix("params.") else {
            return Err(format!(
                "stage '{stage_id}': unknown template variable '{{{{{raw_tag}}}}}' in action (only params.<name> allowed)"
            ));
        };
        if !params.contains_key(pname) {
            return Err(format!(
                "stage '{stage_id}': unknown template variable '{{{{{raw_tag}}}}}' in action"
            ));
        }
        rest = &after_open[close + 2..];
    }
    Ok(())
}

fn outgoing_stages<'a>(st: &'a StageSpec, stage_index: &HashMap<String, usize>) -> Vec<usize> {
    let mut out = Vec::new();
    for tr in &st.next {
        if let Some(&idx) = stage_index.get(&tr.to) {
            out.push(idx);
        }
        if let Some(over) = &tr.over
            && let Some(&idx) = stage_index.get(over)
        {
            out.push(idx);
        }
    }
    out
}

fn check_reachability(
    start: &str,
    stages: &[StageSpec],
    stage_index: &HashMap<String, usize>,
) -> Result<(), String> {
    let n = stages.len();
    let start_idx = stage_index[start];

    // Forward BFS from start.
    let mut from_start = vec![false; n];
    let mut q = VecDeque::new();
    from_start[start_idx] = true;
    q.push_back(start_idx);
    while let Some(u) = q.pop_front() {
        for v in outgoing_stages(&stages[u], stage_index) {
            if !from_start[v] {
                from_start[v] = true;
                q.push_back(v);
            }
        }
    }
    for (i, st) in stages.iter().enumerate() {
        if !from_start[i] {
            return Err(format!("stage '{}': unreachable from start", st.id));
        }
    }

    // Backward BFS from `end`.
    let mut rev: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut can_reach_end = vec![false; n];
    let mut rq = VecDeque::new();
    for (u, st) in stages.iter().enumerate() {
        for tr in &st.next {
            if tr.to == TARGET_END {
                if !can_reach_end[u] {
                    can_reach_end[u] = true;
                    rq.push_back(u);
                }
            } else if let Some(&v) = stage_index.get(&tr.to) {
                rev[v].push(u);
            }
            if let Some(over) = &tr.over
                && let Some(&v) = stage_index.get(over)
            {
                rev[v].push(u);
            }
        }
    }
    while let Some(v) = rq.pop_front() {
        for &u in &rev[v] {
            if !can_reach_end[u] {
                can_reach_end[u] = true;
                rq.push_back(u);
            }
        }
    }
    for (i, st) in stages.iter().enumerate() {
        if !can_reach_end[i] {
            return Err(format!("stage '{}': cannot reach 'end'", st.id));
        }
    }

    Ok(())
}

/// Check D2: `tree.same_as` must name a stage that creates/holds a tree AND strictly
/// dominates this stage (precedes it on every path from `start`).
fn check_tree_dominance(
    start: &str,
    stages: &[StageSpec],
    stage_index: &HashMap<String, usize>,
) -> Result<(), String> {
    let start_idx = stage_index[start];
    let n = stages.len();

    for (u, st) in stages.iter().enumerate() {
        let Some(TreeSpec::SameAs { stage: target }) = &st.tree else {
            continue;
        };
        let target_idx = stage_index[target];
        if target_idx == u {
            return Err(format!(
                "stage '{}': tree.same_as stage '{target}' does not precede it on every path",
                st.id
            ));
        }
        let target_stage = &stages[target_idx];
        let target_has_tree = target_stage.tree.is_some()
            || matches!(target_stage.action, Some(StageAction::Worktree { .. }));
        if !target_has_tree {
            return Err(format!(
                "stage '{}': tree.same_as stage '{target}' does not create a tree",
                st.id
            ));
        }
        // Standard dominator test: if we remove `target_idx`, can `start_idx` still reach `u`?
        if start_idx != target_idx {
            let mut visited = vec![false; n];
            let mut q = VecDeque::new();
            visited[start_idx] = true;
            q.push_back(start_idx);
            while let Some(cur) = q.pop_front() {
                if cur == u {
                    return Err(format!(
                        "stage '{}': tree.same_as stage '{target}' does not precede it on every path",
                        st.id
                    ));
                }
                for next in outgoing_stages(&stages[cur], stage_index) {
                    if next != target_idx && !visited[next] {
                        visited[next] = true;
                        q.push_back(next);
                    }
                }
            }
        }
    }
    Ok(())
}

/// D2 / D5: DFS from `start` finds back edges (an edge `u -> v` where `v` is an
/// ancestor on the current DFS stack). For back edges from non-`user` stages,
/// default `limit` to 2 and `over` to `"manager"` when absent.
fn apply_back_edge_limits(
    start: &str,
    stages: &mut [StageSpec],
    stage_index: &HashMap<String, usize>,
) -> Result<(), String> {
    let n = stages.len();
    let start_idx = stage_index[start];

    // 0 = unvisited, 1 = on stack (visiting), 2 = finished
    let mut color = vec![0u8; n];
    let mut back_edges: BTreeSet<(usize, usize)> = BTreeSet::new();

    fn dfs(
        u: usize,
        stages: &[StageSpec],
        stage_index: &HashMap<String, usize>,
        color: &mut [u8],
        back_edges: &mut BTreeSet<(usize, usize)>,
    ) {
        color[u] = 1;
        for (edge_idx, tr) in stages[u].next.iter().enumerate() {
            if let Some(&v) = stage_index.get(&tr.to) {
                if color[v] == 1 {
                    back_edges.insert((u, edge_idx));
                } else if color[v] == 0 {
                    dfs(v, stages, stage_index, color, back_edges);
                }
            }
        }
        color[u] = 2;
    }

    dfs(start_idx, stages, stage_index, &mut color, &mut back_edges);

    for (u, edge_idx) in back_edges {
        let is_user = stages[u].role.as_deref() == Some(ROLE_USER);
        if !is_user {
            let tr = &mut stages[u].next[edge_idx];
            if tr.limit.is_none() {
                tr.limit = Some(DEFAULT_BACK_EDGE_LIMIT);
            }
            if tr.over.is_none() {
                tr.over = Some(TARGET_MANAGER.to_owned());
            }
        }
    }
    Ok(())
}

/// D2 closing rule: every path from `start` to `end` passes a `verdict` stage
/// whose role differs from the first role stage encountered on that path.
fn check_closing_rule(
    start: &str,
    stages: &[StageSpec],
    stage_index: &HashMap<String, usize>,
) -> Result<(), String> {
    let start_idx = stage_index[start];
    // State: (stage_idx, first_role_seen_before_entering, passed_other_verdict_before_entering)
    let mut visited: HashSet<(usize, Option<String>, bool)> = HashSet::new();
    let mut q: VecDeque<(usize, Option<String>, bool)> = VecDeque::new();

    let init = (start_idx, None, false);
    visited.insert(init.clone());
    q.push_back(init);

    while let Some((u, first_role, passed)) = q.pop_front() {
        let st = &stages[u];
        let next_first_role = first_role.or_else(|| st.role.clone());
        let next_passed = passed
            || (st.verdict
                && st.role.is_some()
                && next_first_role.as_deref() != st.role.as_deref());

        for tr in &st.next {
            if tr.to == TARGET_END {
                if !next_passed {
                    return Err(
                        "closing rule: a path to 'end' does not pass a verdict stage with a role different from the first role stage (add a verdict stage or declare requires: [done_when])"
                            .into(),
                    );
                }
            } else if let Some(&v) = stage_index.get(&tr.to) {
                let state = (v, next_first_role.clone(), next_passed);
                if visited.insert(state.clone()) {
                    q.push_back(state);
                }
            }
            if let Some(over) = &tr.over
                && let Some(&v) = stage_index.get(over)
            {
                let state = (v, next_first_role.clone(), next_passed);
                if visited.insert(state.clone()) {
                    q.push_back(state);
                }
            }
        }
    }
    Ok(())
}
