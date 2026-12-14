//! D1 graph file format: `<data_dir>/graphs/<name>.md`.
//!
//! YAML front matter is the machine-readable graph definition (`deny_unknown_fields`,
//! parsed with `gray_matter` YAML like `schedules/`); the markdown body is prose for
//! humans and filers ("when to pick this graph").

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

/// Subdirectory under `data_dir` holding graph files (`<data_dir>/graphs/<name>.md`).
pub const DIR: &str = "graphs";

/// Built-in non-overridable graph name (243 D7): today's freeform routing.
pub const FREEFORM: &str = "freeform";

/// Reserved stage target that closes the task as `done` (243 D1).
pub const TARGET_END: &str = "end";
/// Reserved stage target that sends the task back to the holder's manager (243 D1, D9).
pub const TARGET_MANAGER: &str = "manager";

/// Reserved role and `over` target (243 D1, D5).
pub const ROLE_USER: &str = "user";

/// Default mechanical action timeout (20m, 243 D11).
pub const DEFAULT_ACTION_TIMEOUT_SECS: u64 = 20 * 60;
/// Maximum mechanical action timeout (2h, 243 D11).
pub const MAX_ACTION_TIMEOUT_SECS: u64 = 2 * 60 * 60;

/// Default loop limit for back edges (243 D5).
pub const DEFAULT_BACK_EDGE_LIMIT: u32 = 2;

/// Status recorded in the file's `status:` front-matter key.
///
/// Note (243 D3): writing `status: approved` by hand or by an agent approves
/// nothing — usability and effective approval state come from the recorded
/// SHA-256 hash in `graph_versions`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    /// Draft (not approved).
    #[default]
    Draft,
    /// Marked approved in the file (must still match `graph_versions` SHA-256 to be usable).
    Approved,
}

impl FileStatus {
    /// Lowercase wire/YAML spelling (`"draft"` or `"approved"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Approved => "approved",
        }
    }
}

/// One filing parameter declared in `params:`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct ParamSpec {
    /// Whether callers must supply this parameter when filing a task.
    #[serde(default)]
    pub required: bool,
    /// Default value used when omitted at filing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Optional regex pattern the parameter value must match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// Optional human-readable description shown to filers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Working directory for a mechanical `run` action (243 D11).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionCwd {
    /// Resolve to the task's current stage tree (`tree.path`).
    Tree,
    /// An explicit absolute path.
    Path {
        /// Absolute filesystem path.
        path: String,
    },
}

fn default_action_timeout_secs() -> u64 {
    DEFAULT_ACTION_TIMEOUT_SECS
}

/// Mechanical action run by the engine without a model (243 D11).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StageAction {
    /// Run a login-shell command with shell-quoted param substitution.
    Run {
        /// Shell command template (only `{{params.<name>}}` is substituted, shell-quoted).
        run: String,
        /// Working directory (`tree` or an absolute path).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<ActionCwd>,
        /// Timeout in seconds (default 1200 = 20m, max 7200 = 2h).
        #[serde(default = "default_action_timeout_secs")]
        timeout_secs: u64,
        /// Optional approved environment names activated for the command (232).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        environments: Vec<String>,
    },
    /// Create a detached git worktree under `<data_dir>/trees/<task-id>`.
    Worktree {
        /// Repository path (may reference `{{params.<name>}}`).
        repo: String,
        /// Git ref to check out detached (may reference `{{params.<name>}}`).
        #[serde(rename = "ref")]
        git_ref: String,
    },
    /// Remove the stage tree.
    Cleanup,
}

/// Stage tree continuity policy (243 D12).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TreeSpec {
    /// This stage creates a new tree.
    New,
    /// This stage reuses the tree established by `stage`.
    SameAs {
        /// Stage id whose tree is reused (must precede this stage on every path).
        stage: String,
    },
}

/// Task field inspected by `when: { set: <field> }` (243 D4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SetField {
    /// Task `done_when` acceptance criteria.
    DoneWhen,
    /// Task `external` reference links.
    External,
    /// Task `attachments` list.
    Attachments,
    /// Task `tree` directory record.
    Tree,
}

impl SetField {
    /// Lowercase YAML/wire field name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DoneWhen => "done_when",
            Self::External => "external",
            Self::Attachments => "attachments",
            Self::Tree => "tree",
        }
    }
}

/// Closed set of deterministic transition predicates (243 D4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Predicate {
    /// Action exited with status 0.
    ExitOk,
    /// Action exited non-zero, timed out, or failed to spawn.
    ExitFail,
    /// Action exited with one of the listed exit codes.
    Exit {
        /// Matching exit codes (non-empty).
        codes: Vec<i32>,
    },
    /// Non-verdict role stage holder disposed `done`.
    Done,
    /// Verdict role stage holder answered `accept`.
    Accept,
    /// Verdict role stage holder answered `send_back`.
    SendBack,
    /// Role stage packet lists checks and all have `done: true`.
    ChecksDone,
    /// Named task field is non-empty.
    Set {
        /// Task field to inspect.
        field: SetField,
    },
    /// This stage has been entered fewer than `n` times.
    RoundBelow {
        /// Exclusive upper bound on stage entries (`>= 1`).
        n: u32,
    },
    /// User answered `approve` on a `role: user` stage's decision packet.
    Approve,
    /// User answered `refuse` on a `role: user` stage's decision packet.
    Refuse,
    /// Unconditional transition.
    Always,
}

impl Predicate {
    /// Short human/mermaid display name.
    pub fn display_label(&self) -> String {
        match self {
            Self::ExitOk => "exit_ok".into(),
            Self::ExitFail => "exit_fail".into(),
            Self::Exit { codes } => {
                let s = codes
                    .iter()
                    .map(i32::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                format!("exit [{s}]")
            }
            Self::Done => "done".into(),
            Self::Accept => "accept".into(),
            Self::SendBack => "send_back".into(),
            Self::ChecksDone => "checks_done".into(),
            Self::Set { field } => format!("set {}", field.as_str()),
            Self::RoundBelow { n } => format!("round<{n}"),
            Self::Approve => "approve".into(),
            Self::Refuse => "refuse".into(),
            Self::Always => "always".into(),
        }
    }

    /// YAML front-matter representation of one predicate.
    fn to_yaml_inline(&self) -> String {
        match self {
            Self::ExitOk => "exit_ok".into(),
            Self::ExitFail => "exit_fail".into(),
            Self::Exit { codes } => {
                let s = codes
                    .iter()
                    .map(i32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{{ exit: [{s}] }}")
            }
            Self::Done => "done".into(),
            Self::Accept => "accept".into(),
            Self::SendBack => "send_back".into(),
            Self::ChecksDone => "checks_done".into(),
            Self::Set { field } => format!("{{ set: {} }}", field.as_str()),
            Self::RoundBelow { n } => format!("{{ round_below: {n} }}"),
            Self::Approve => "approve".into(),
            Self::Refuse => "refuse".into(),
            Self::Always => "always".into(),
        }
    }
}

/// One transition edge out of a stage, evaluated in file order (243 D4, D5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Transition {
    /// All predicates in `when` must hold for this transition to fire.
    pub when: Vec<Predicate>,
    /// Target stage id, `"end"`, or `"manager"`.
    pub to: String,
    /// Optional loop limit; back edges (except from `role: user`) default to 2 during validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Target when `limit` is exceeded (default `"manager"`; or a stage id, or `"user"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over: Option<String>,
}

/// One stage in a graph, in file order (243 D1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct StageSpec {
    /// Stage identifier (key in `stages:`).
    pub id: String,
    /// Role name (`[a-z][a-z0-9-]{0,31}` or `"user"`). Mutually exclusive with `action`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Mechanical action. Mutually exclusive with `role`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<StageAction>,
    /// Whether the stage holder produces a verdict (`accept` | `send_back`).
    #[serde(default)]
    pub verdict: bool,
    /// Stage tree policy (`new` or `same_as: <stage>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<TreeSpec>,
    /// Optional tool profile name for this stage's desk stream (243 D16; never `profile:`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_profile: Option<String>,
    /// Stage brief template rendered into `<stage>` on wake (243 D10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<String>,
    /// Outgoing transitions in file order.
    #[serde(default)]
    pub next: Vec<Transition>,
}

fn default_true() -> bool {
    true
}

/// Parsed (and after [`crate::graph::validate::validate`], validated and normalized) graph definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct GraphSpec {
    /// File stem (`[a-z0-9-]{1,32}`).
    pub name: String,
    /// Human-readable title.
    pub title: String,
    /// Short summary shown in lists.
    #[serde(default)]
    pub description: String,
    /// Free tags describing kinds of work this graph fits (`for:` in YAML).
    #[serde(rename = "for", default)]
    pub for_tags: Vec<String>,
    /// Raw `status:` key from front matter (advisory; authority is `graph_versions` hash).
    #[serde(default)]
    pub status: FileStatus,
    /// Agent that drafted this graph (`proposed_by:` in YAML; cleared on approval).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_by: Option<String>,
    /// Parameters filled at filing time.
    #[serde(default)]
    pub params: BTreeMap<String, ParamSpec>,
    /// Task fields required at filing (e.g. `["done_when"]` to satisfy the closing rule).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    /// Optional lock name serializing mechanical actions across tasks on one engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<String>,
    /// Remove the stage tree automatically when the task ends or cancels (default `true`).
    #[serde(default = "default_true")]
    pub cleanup: bool,
    /// Entry stage id (`None` only for built-in `freeform`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// Stages in YAML file order.
    #[serde(default)]
    pub stages: Vec<StageSpec>,
    /// Markdown body prose for humans and filers (ignored by the execution engine).
    #[serde(default)]
    pub body: String,
}

impl GraphSpec {
    /// Look up a stage by id.
    pub fn stage(&self, id: &str) -> Option<&StageSpec> {
        self.stages.iter().find(|s| s.id == id)
    }
}

/// Validate a graph file stem: `[a-z0-9-]{1,32}`.
pub fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 32 {
        return Err(format!(
            "graph name {name:?}: expected 1..=32 lowercase letters, digits or hyphens"
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(format!(
            "graph name {name:?}: expected [a-z0-9-]{{1,32}}"
        ));
    }
    Ok(())
}

/// SHA-256 hex digest of a graph file's exact text (243 D3).
pub fn sha256_hex(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hex::encode(hasher.finalize())
}

/// Path to `<data_dir>/graphs`.
pub fn graphs_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(DIR)
}

/// Path to `<data_dir>/graphs/<name>.md`.
pub fn graph_path(data_dir: &Path, name: &str) -> PathBuf {
    graphs_dir(data_dir).join(format!("{name}.md"))
}

// ---------------------------------------------------------------------------
// Raw YAML front-matter deserialization (strict `deny_unknown_fields`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFrontMatter {
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(rename = "for", default)]
    for_tags: Vec<String>,
    #[serde(default)]
    status: Option<FileStatus>,
    #[serde(default)]
    proposed_by: Option<String>,
    #[serde(default)]
    params: BTreeMap<String, ParamSpec>,
    #[serde(default)]
    requires: Vec<String>,
    #[serde(default)]
    lock: Option<String>,
    #[serde(default = "default_true")]
    cleanup: bool,
    #[serde(default)]
    start: Option<String>,
    #[serde(default, deserialize_with = "deserialize_ordered_stages")]
    stages: Vec<(String, RawStage)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStage {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    action: Option<RawAction>,
    #[serde(default)]
    verdict: bool,
    #[serde(default)]
    tree: Option<RawTree>,
    #[serde(default)]
    tools_profile: Option<String>,
    #[serde(default)]
    brief: Option<String>,
    #[serde(default)]
    next: Vec<RawTransition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorktree {
    repo: String,
    #[serde(rename = "ref")]
    git_ref: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawAction {
    Str(String),
    Map(RawActionMap),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawActionMap {
    #[serde(default)]
    run: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    timeout: Option<String>,
    #[serde(default)]
    environments: Vec<String>,
    #[serde(default)]
    worktree: Option<RawWorktree>,
    #[serde(default)]
    cleanup: Option<bool>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawTree {
    Str(String),
    SameAs(RawTreeSameAs),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTreeSameAs {
    same_as: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTransition {
    when: RawWhen,
    to: String,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    over: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawWhen {
    One(RawPredicate),
    Many(Vec<RawPredicate>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawPredicate {
    Str(String),
    Map(RawPredicateMap),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPredicateMap {
    #[serde(default)]
    exit: Option<Vec<i32>>,
    #[serde(default)]
    set: Option<String>,
    #[serde(default)]
    round_below: Option<u32>,
}

fn deserialize_ordered_stages<'de, D>(de: D) -> Result<Vec<(String, RawStage)>, D::Error>
where
    D: Deserializer<'de>,
{
    struct StagesVisitor;

    impl<'de> serde::de::Visitor<'de> for StagesVisitor {
        type Value = Vec<(String, RawStage)>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a mapping of stage ids to stage definitions")
        }

        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut out: Vec<(String, RawStage)> = Vec::new();
            while let Some((k, v)) = map.next_entry::<String, RawStage>()? {
                if out.iter().any(|(existing, _)| existing == &k) {
                    return Err(serde::de::Error::custom(format!("duplicate stage {k:?}")));
                }
                out.push((k, v));
            }
            Ok(out)
        }
    }

    de.deserialize_any(StagesVisitor)
}

fn convert_action(stage_id: &str, raw: RawAction) -> Result<StageAction, String> {
    match raw {
        RawAction::Str(s) => {
            if s.trim() == "cleanup" {
                Ok(StageAction::Cleanup)
            } else {
                Err(format!(
                    "stage '{stage_id}': unknown action {s:?} (expected 'cleanup', {{ run: ... }}, or {{ worktree: ... }})"
                ))
            }
        }
        RawAction::Map(m) => {
            let kinds = usize::from(m.run.is_some())
                + usize::from(m.worktree.is_some())
                + usize::from(m.cleanup.is_some());
            if kinds != 1 {
                return Err(format!(
                    "stage '{stage_id}': action must specify exactly one of run, worktree, or cleanup"
                ));
            }
            if let Some(run) = m.run {
                let cwd = match m.cwd.as_deref().map(str::trim) {
                    None => None,
                    Some("tree") => Some(ActionCwd::Tree),
                    Some(p) if p.starts_with('/') => Some(ActionCwd::Path { path: p.to_owned() }),
                    Some(other) => {
                        return Err(format!(
                            "stage '{stage_id}': action cwd {other:?} must be 'tree' or an absolute path"
                        ));
                    }
                };
                let timeout_secs = match m.timeout.as_deref().map(str::trim) {
                    None => DEFAULT_ACTION_TIMEOUT_SECS,
                    Some(t) => {
                        let d: Duration = humantime::parse_duration(t).map_err(|e| {
                            format!("stage '{stage_id}': action timeout {t:?}: {e}")
                        })?;
                        let secs = d.as_secs();
                        if secs == 0 || d.subsec_nanos() != 0 && secs == 0 {
                            return Err(format!(
                                "stage '{stage_id}': action timeout must be at least 1s"
                            ));
                        }
                        if secs > MAX_ACTION_TIMEOUT_SECS {
                            return Err(format!(
                                "stage '{stage_id}': action timeout {t:?} exceeds max 2h"
                            ));
                        }
                        secs
                    }
                };
                Ok(StageAction::Run {
                    run,
                    cwd,
                    timeout_secs,
                    environments: m.environments,
                })
            } else if let Some(wt) = m.worktree {
                if m.cwd.is_some() || m.timeout.is_some() || !m.environments.is_empty() {
                    return Err(format!(
                        "stage '{stage_id}': worktree action does not accept cwd, timeout, or environments"
                    ));
                }
                Ok(StageAction::Worktree {
                    repo: wt.repo,
                    git_ref: wt.git_ref,
                })
            } else {
                if m.cwd.is_some() || m.timeout.is_some() || !m.environments.is_empty() {
                    return Err(format!(
                        "stage '{stage_id}': cleanup action does not accept cwd, timeout, or environments"
                    ));
                }
                if m.cleanup != Some(true) {
                    return Err(format!(
                        "stage '{stage_id}': cleanup action must be 'cleanup' or {{ cleanup: true }}"
                    ));
                }
                Ok(StageAction::Cleanup)
            }
        }
    }
}

fn convert_tree(stage_id: &str, raw: RawTree) -> Result<TreeSpec, String> {
    match raw {
        RawTree::Str(s) => {
            if s.trim() == "new" {
                Ok(TreeSpec::New)
            } else {
                Err(format!(
                    "stage '{stage_id}': invalid tree {s:?} (expected 'new' or {{ same_as: <stage> }})"
                ))
            }
        }
        RawTree::SameAs(sa) => Ok(TreeSpec::SameAs {
            stage: sa.same_as.trim().to_owned(),
        }),
    }
}

fn convert_predicate(stage_id: &str, raw: RawPredicate) -> Result<Predicate, String> {
    match raw {
        RawPredicate::Str(s) => match s.trim() {
            "exit_ok" => Ok(Predicate::ExitOk),
            "exit_fail" => Ok(Predicate::ExitFail),
            "done" => Ok(Predicate::Done),
            "accept" => Ok(Predicate::Accept),
            "send_back" => Ok(Predicate::SendBack),
            "checks_done" => Ok(Predicate::ChecksDone),
            "approve" => Ok(Predicate::Approve),
            "refuse" => Ok(Predicate::Refuse),
            "always" => Ok(Predicate::Always),
            other => Err(format!(
                "stage '{stage_id}': unknown predicate {other:?}"
            )),
        },
        RawPredicate::Map(m) => {
            let count = usize::from(m.exit.is_some())
                + usize::from(m.set.is_some())
                + usize::from(m.round_below.is_some());
            if count != 1 {
                return Err(format!(
                    "stage '{stage_id}': predicate map must specify exactly one of exit, set, or round_below"
                ));
            }
            if let Some(codes) = m.exit {
                Ok(Predicate::Exit { codes })
            } else if let Some(field) = m.set {
                let f = match field.trim() {
                    "done_when" => SetField::DoneWhen,
                    "external" => SetField::External,
                    "attachments" => SetField::Attachments,
                    "tree" => SetField::Tree,
                    other => {
                        return Err(format!(
                            "stage '{stage_id}': unknown set field {other:?} (expected done_when, external, attachments, or tree)"
                        ));
                    }
                };
                Ok(Predicate::Set { field: f })
            } else {
                Ok(Predicate::RoundBelow {
                    n: m.round_below.unwrap_or(0),
                })
            }
        }
    }
}

/// Parse one graph file's text (D1). Does NOT run structural validation — call
/// [`crate::graph::validate::validate`] or [`parse_and_validate`] for full D2 checks.
pub fn parse(name: &str, text: &str) -> Result<GraphSpec, String> {
    validate_name(name)?;
    let matter = gray_matter::Matter::<gray_matter::engine::YAML>::new();
    let parsed = matter
        .parse::<serde_yaml::Value>(text)
        .map_err(|e| format!("front matter: {e}"))?;
    if parsed.matter.trim().is_empty() {
        return Err("front matter: missing YAML front matter".to_owned());
    }
    // Deserialize directly from the extracted YAML string with `serde_yaml` so
    // `stages:` mapping order is preserved (gray_matter's `Pod::Hash` uses a HashMap).
    let fm: RawFrontMatter = serde_yaml::from_str(&parsed.matter)
        .map_err(|e| format!("front matter: {e}"))?;
    let body = parsed.content.trim().to_owned();

    let title = match fm.title.as_deref().map(str::trim) {
        Some("") => return Err("title: must not be empty".into()),
        Some(t) => t.to_owned(),
        None => name.to_owned(),
    };
    let description = fm.description.unwrap_or_default().trim().to_owned();
    let for_tags = fm
        .for_tags
        .into_iter()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .collect();
    let proposed_by = fm
        .proposed_by
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let lock = fm
        .lock
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let start = fm
        .start
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let mut stages = Vec::with_capacity(fm.stages.len());
    for (id, raw_stage) in fm.stages {
        let action = raw_stage
            .action
            .map(|a| convert_action(&id, a))
            .transpose()?;
        let tree = raw_stage
            .tree
            .map(|t| convert_tree(&id, t))
            .transpose()?;
        let mut next = Vec::with_capacity(raw_stage.next.len());
        for raw_tr in raw_stage.next {
            let preds = match raw_tr.when {
                RawWhen::One(p) => vec![convert_predicate(&id, p)?],
                RawWhen::Many(ps) => ps
                    .into_iter()
                    .map(|p| convert_predicate(&id, p))
                    .collect::<Result<Vec<_>, _>>()?,
            };
            next.push(Transition {
                when: preds,
                to: raw_tr.to.trim().to_owned(),
                limit: raw_tr.limit,
                over: raw_tr
                    .over
                    .map(|o| o.trim().to_owned())
                    .filter(|o| !o.is_empty()),
            });
        }
        stages.push(StageSpec {
            id,
            role: raw_stage
                .role
                .map(|r| r.trim().to_owned())
                .filter(|r| !r.is_empty()),
            action,
            verdict: raw_stage.verdict,
            tree,
            tools_profile: raw_stage
                .tools_profile
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty()),
            brief: raw_stage
                .brief
                .map(|b| b.trim_end().to_owned())
                .filter(|b| !b.is_empty()),
            next,
        });
    }

    Ok(GraphSpec {
        name: name.to_owned(),
        title,
        description,
        for_tags,
        status: fm.status.unwrap_or_default(),
        proposed_by,
        params: fm.params,
        requires: fm.requires,
        lock,
        cleanup: fm.cleanup,
        start,
        stages,
        body,
    })
}

/// Parse and fully validate a graph file (D1 + D2), normalizing default back-edge limits.
pub fn parse_and_validate(name: &str, text: &str) -> Result<GraphSpec, String> {
    let mut spec = parse(name, text)?;
    crate::graph::validate::validate(&mut spec, false)?;
    Ok(spec)
}

/// Parse and validate a built-in graph definition (allows built-in `freeform`).
pub fn parse_and_validate_builtin(name: &str, text: &str) -> Result<GraphSpec, String> {
    let mut spec = parse(name, text)?;
    crate::graph::validate::validate(&mut spec, true)?;
    Ok(spec)
}

// ---------------------------------------------------------------------------
// Rendering & single-key front-matter rewrite
// ---------------------------------------------------------------------------

fn yaml_scalar(s: &str) -> String {
    serde_json::to_string(s).expect("str serializes to JSON")
}

fn yaml_ident_or_quoted(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !matches!(
            s,
            "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "y" | "n"
        )
    {
        s.to_owned()
    } else {
        yaml_scalar(s)
    }
}

fn format_duration_short(secs: u64) -> String {
    if secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// Render a [`GraphSpec`] back to D1 markdown + YAML front-matter text.
pub fn render(g: &GraphSpec) -> String {
    let mut s = String::from("---\n");
    s.push_str(&format!("title: {}\n", yaml_scalar(&g.title)));
    if !g.description.is_empty() {
        s.push_str(&format!("description: {}\n", yaml_scalar(&g.description)));
    }
    if !g.for_tags.is_empty() {
        let tags: Vec<String> = g.for_tags.iter().map(|t| yaml_ident_or_quoted(t)).collect();
        s.push_str(&format!("for: [{}]\n", tags.join(", ")));
    }
    s.push_str(&format!("status: {}\n", g.status.as_str()));
    if let Some(pb) = &g.proposed_by {
        s.push_str(&format!("proposed_by: {}\n", yaml_scalar(pb)));
    }
    if !g.params.is_empty() {
        s.push_str("params:\n");
        for (pname, p) in &g.params {
            let mut parts = Vec::new();
            if p.required {
                parts.push("required: true".to_owned());
            }
            if let Some(d) = &p.default {
                parts.push(format!("default: {}", yaml_scalar(d)));
            }
            if let Some(pat) = &p.pattern {
                parts.push(format!("pattern: {}", yaml_scalar(pat)));
            }
            if let Some(desc) = &p.description {
                parts.push(format!("description: {}", yaml_scalar(desc)));
            }
            s.push_str(&format!("  {pname}: {{ {} }}\n", parts.join(", ")));
        }
    }
    if !g.requires.is_empty() {
        let items: Vec<String> = g
            .requires
            .iter()
            .map(|r| yaml_ident_or_quoted(r))
            .collect();
        s.push_str(&format!("requires: [{}]\n", items.join(", ")));
    }
    if let Some(lock) = &g.lock {
        s.push_str(&format!("lock: {}\n", yaml_ident_or_quoted(lock)));
    }
    if !g.cleanup {
        s.push_str("cleanup: false\n");
    }
    if let Some(start) = &g.start {
        s.push_str(&format!("start: {}\n", yaml_ident_or_quoted(start)));
    }
    if !g.stages.is_empty() {
        s.push_str("stages:\n");
        for st in &g.stages {
            s.push_str(&format!("  {}:\n", st.id));
            if let Some(role) = &st.role {
                s.push_str(&format!("    role: {}\n", yaml_ident_or_quoted(role)));
            }
            if let Some(action) = &st.action {
                match action {
                    StageAction::Cleanup => {
                        s.push_str("    action: cleanup\n");
                    }
                    StageAction::Worktree { repo, git_ref } => {
                        s.push_str(&format!(
                            "    action: {{ worktree: {{ repo: {}, ref: {} }} }}\n",
                            yaml_scalar(repo),
                            yaml_scalar(git_ref),
                        ));
                    }
                    StageAction::Run {
                        run,
                        cwd,
                        timeout_secs,
                        environments,
                    } => {
                        let mut parts = vec![format!("run: {}", yaml_scalar(run))];
                        if let Some(cwd) = cwd {
                            match cwd {
                                ActionCwd::Tree => parts.push("cwd: tree".to_owned()),
                                ActionCwd::Path { path } => {
                                    parts.push(format!("cwd: {}", yaml_scalar(path)));
                                }
                            }
                        }
                        parts.push(format!("timeout: {}", format_duration_short(*timeout_secs)));
                        if !environments.is_empty() {
                            let envs: Vec<String> = environments
                                .iter()
                                .map(|e| yaml_ident_or_quoted(e))
                                .collect();
                            parts.push(format!("environments: [{}]", envs.join(", ")));
                        }
                        s.push_str(&format!("    action: {{ {} }}\n", parts.join(", ")));
                    }
                }
            }
            if st.verdict {
                s.push_str("    verdict: true\n");
            }
            if let Some(tree) = &st.tree {
                match tree {
                    TreeSpec::New => s.push_str("    tree: new\n"),
                    TreeSpec::SameAs { stage } => {
                        s.push_str(&format!(
                            "    tree: {{ same_as: {} }}\n",
                            yaml_ident_or_quoted(stage)
                        ));
                    }
                }
            }
            if let Some(tp) = &st.tools_profile {
                s.push_str(&format!(
                    "    tools_profile: {}\n",
                    yaml_ident_or_quoted(tp)
                ));
            }
            if let Some(brief) = &st.brief {
                if brief.contains('\n') {
                    s.push_str("    brief: |\n");
                    for line in brief.lines() {
                        if line.is_empty() {
                            s.push('\n');
                        } else {
                            s.push_str(&format!("      {line}\n"));
                        }
                    }
                } else {
                    s.push_str(&format!("    brief: {}\n", yaml_scalar(brief)));
                }
            }
            if !st.next.is_empty() {
                s.push_str("    next:\n");
                for tr in &st.next {
                    let when = if tr.when.len() == 1 {
                        tr.when[0].to_yaml_inline()
                    } else {
                        let ps: Vec<String> =
                            tr.when.iter().map(Predicate::to_yaml_inline).collect();
                        format!("[{}]", ps.join(", "))
                    };
                    let mut parts = vec![
                        format!("when: {when}"),
                        format!("to: {}", yaml_ident_or_quoted(&tr.to)),
                    ];
                    if let Some(limit) = tr.limit {
                        parts.push(format!("limit: {limit}"));
                    }
                    if let Some(over) = &tr.over {
                        parts.push(format!("over: {}", yaml_ident_or_quoted(over)));
                    }
                    s.push_str(&format!("      - {{ {} }}\n", parts.join(", ")));
                }
            }
        }
    }
    s.push_str("---\n");
    if !g.body.is_empty() {
        s.push_str(g.body.trim());
        s.push('\n');
    }
    s
}

/// Rewrite one top-level `key:` line inside YAML front matter, leaving every other
/// byte untouched (same idiom as `roster::file::set_key`).
///
/// - When `value` is `Some(v)`, replaces the existing `key: ...` line or inserts it
///   right after the opening `---`.
/// - When `value` is `None`, removes the `key: ...` line if present.
pub fn set_key(text: &str, key: &str, value: Option<&str>) -> String {
    let line = value.map(|v| format!("{key}: {v}\n"));
    let prefix = format!("{key}:");
    let nl = if text.starts_with("---\r\n") {
        "\r\n"
    } else if text.starts_with("---\n") {
        "\n"
    } else {
        return match line {
            Some(l) => format!("---\n{l}---\n{text}"),
            None => text.to_owned(),
        };
    };
    let head_len = 3 + nl.len();
    let rest = &text[head_len..];
    // Find closing `---` line.
    let mut offset = 0usize;
    let mut close_start = None;
    for seg in rest.split_inclusive('\n') {
        let trimmed = seg.trim_end_matches(['\r', '\n']);
        if trimmed == "---" {
            close_start = Some(offset);
            break;
        }
        offset += seg.len();
    }
    let Some(close_idx) = close_start else {
        return text.to_owned();
    };
    let fm_slice = &rest[..close_idx];
    let after = &rest[close_idx..];

    let mut out = String::with_capacity(text.len() + 64);
    out.push_str(&text[..head_len]);
    let mut found = false;
    for seg in fm_slice.split_inclusive('\n') {
        if !seg.starts_with(' ') && !seg.starts_with('\t') && seg.starts_with(&prefix) {
            found = true;
            if let Some(l) = &line {
                out.push_str(l);
            }
        } else {
            out.push_str(seg);
        }
    }
    if !found && let Some(l) = &line {
        out.push_str(l);
    }
    out.push_str(after);
    out
}

/// Write a graph file atomically (write temp file in same directory + rename).
pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("md.tmp.{}", uuid::Uuid::now_v7()));
    std::fs::write(&tmp, text)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Render a Mermaid `stateDiagram-v2` picture of a graph (243 D15, D17).
pub fn to_mermaid(g: &GraphSpec) -> String {
    let mut out = String::from("stateDiagram-v2\n  direction LR\n");
    if g.stages.is_empty() {
        out.push_str("  [*] --> [*]: freeform\n");
        return out;
    }
    if let Some(start) = &g.start {
        out.push_str(&format!("  [*] --> {start}\n"));
    }
    for st in &g.stages {
        for tr in &st.next {
            let to = if tr.to == TARGET_END {
                "[*]".to_owned()
            } else {
                tr.to.clone()
            };
            let when = tr
                .when
                .iter()
                .map(Predicate::display_label)
                .collect::<Vec<_>>()
                .join(" & ");
            let limit = tr
                .limit
                .map(|n| format!(" ≤{n}"))
                .unwrap_or_default();
            out.push_str(&format!("  {} --> {to}: {when}{limit}\n", st.id));
        }
        if st.role.as_deref() == Some(ROLE_USER) {
            out.push_str(&format!("  note right of {}: role user\n", st.id));
        } else if let Some(TreeSpec::SameAs { stage }) = &st.tree {
            out.push_str(&format!(
                "  note right of {}: same tree as {stage}\n",
                st.id
            ));
        }
    }
    out
}

/// Produce a unified diff between `old` (approved) and `new` (pending edit).
pub fn unified_diff(name: &str, old: &str, new: &str) -> String {
    similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(&format!("{name}.md (approved)"), &format!("{name}.md (pending)"))
        .to_string()
}
