//! Task execution graphs (design doc 243, piece A):
//! - [`file`]: D1 markdown + YAML front-matter parser, renderer, SHA-256, Mermaid picture
//! - [`validate`]: D2 structural, predicate, template, dominance, back-edge, and closing-rule checks
//! - [`builtins`]: D17 eight embedded built-in graph definitions
//! - [`store`]: D3 replicated `graph_versions` and local `graph_proposals` SQLite persistence
//! - [`rpc`]: D15 `GraphsApi` (`graphs.list`, `graphs.get`, `graphs.approve`, `graphs.discard`)
//! - [`tools`]: D14/D15 agent tools (`graph_list`, `graph_get`, `graph_draft`)
//! - [`resolve`]: B role resolution and explicit assignment validation
//! - [`Graphs`]: Kameo actor holding the live-reloaded graph registry with `notify` watcher

pub mod builtins;
pub mod engine;
pub mod file;
pub mod resolve;
pub mod rpc;
pub mod runner;
pub mod store;
pub mod tools;
pub mod validate;

#[cfg(test)]
mod engine_tests;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use kameo::actor::{Actor, ActorRef};
use kameo::message::{Context, Message};
use notify::Watcher as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::graph::builtins::{BUILTINS, builtin_by_name, parse_builtin};
use crate::graph::file::{
    FREEFORM, FileStatus, GraphSpec, StageAction, StageSpec, TreeSpec, graph_path, graphs_dir,
    parse_and_validate, parse_and_validate_builtin, set_key, sha256_hex, to_mermaid, unified_diff,
    validate_name, write_atomic,
};
use crate::graph::store::{GraphStore, GraphVersion};
use crate::types::{Owner, TaskCreate, TaskId, TaskPatch, TaskState};
use crate::{CommentTask, CreateTask, Tasks, UpdateTask};

/// Registry name of the [`Graphs`] actor.
pub const GRAPHS_ACTOR: &str = "graphs";

/// Debounce window for filesystem events in `<data_dir>/graphs/` (243 D2; matches `schedule`).
pub const WATCH_DEBOUNCE: Duration = Duration::from_millis(300);

/// Look up the live [`Graphs`] actor (`None` before `TasksPlugin::start`).
pub fn actor() -> Option<ActorRef<Graphs>> {
    ActorRef::<Graphs>::lookup(GRAPHS_ACTOR).ok().flatten()
}

/// Bus event `graphs.changed@1`: a graph file or approval version changed (243 D15).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct GraphChanged {
    /// Name of the graph that changed.
    pub name: String,
}

impl wire::WireEvent for GraphChanged {
    const TOPIC: &'static str = "graphs.changed";
}

/// Effective status of a graph (243 D2, D3, D17, D18).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum GraphStatus {
    /// Shipped built-in graph with no overriding file on disk.
    Builtin,
    /// File on disk matches the SHA-256 of the latest approved row in `graph_versions`.
    Approved,
    /// New valid file on disk with `status: draft` and no approved row yet.
    Draft,
    /// Valid file on disk whose hash differs from the latest approved row (or claims `status: approved` with no recorded approval).
    Pending,
    /// File on disk failed parsing or validation; any prior approved version remains usable for already-pinned tasks.
    Broken,
}

impl GraphStatus {
    /// Lowercase wire spelling (`builtin`, `approved`, `draft`, `pending`, `broken`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Approved => "approved",
            Self::Draft => "draft",
            Self::Pending => "pending",
            Self::Broken => "broken",
        }
    }
}

/// Summary row returned by `graphs.list` and `graph_list` (243 D15).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct GraphSummary {
    /// Graph name (`[a-z0-9-]{1,32}`).
    pub name: String,
    /// Human-readable title.
    pub title: String,
    /// Short summary description.
    pub description: String,
    /// Free tags describing kinds of work this graph fits (`for:` in YAML).
    #[serde(rename = "for")]
    pub for_tags: Vec<String>,
    /// Effective status derived from disk validation and `graph_versions` hash.
    pub status: GraphStatus,
    /// Latest approved version recorded in `graph_versions` (`None` if never approved in DB).
    pub latest_version: Option<u32>,
    /// `true` when the file on disk has unapproved changes relative to the latest approved version.
    pub pending_edit: bool,
    /// `true` when `name` is one of the eight shipped built-in graphs.
    pub builtin: bool,
    /// User-facing validation/parse error when `status == Broken`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Agent that proposed the current draft/pending edit, if set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_by: Option<String>,
}

/// Metadata of an approved version (without repeating full text).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct GraphVersionMeta {
    /// Approved version number (`>= 1`).
    pub version: u32,
    /// SHA-256 hex digest of the approved text.
    pub sha256: String,
    /// Actor who approved this version.
    pub approved_by: String,
    /// Approval timestamp in Unix epoch milliseconds.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub approved_ms: u64,
}

impl From<&GraphVersion> for GraphVersionMeta {
    fn from(v: &GraphVersion) -> Self {
        Self {
            version: v.version,
            sha256: v.sha256.clone(),
            approved_by: v.approved_by.clone(),
            approved_ms: v.approved_ms,
        }
    }
}

/// Full view returned by `graphs.get`, `graph_get`, and `graphs.approve` (243 D15).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct GraphDetail {
    /// Summary status and metadata.
    pub summary: GraphSummary,
    /// Pinned version when explicitly requested (or latest approved version when status is `Approved`).
    pub version: Option<u32>,
    /// Parsed graph specification (`None` when viewing a broken file without specifying a prior version).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<GraphSpec>,
    /// Stage list in YAML file order.
    #[serde(default)]
    pub stages: Vec<StageSpec>,
    /// Exact markdown + YAML front-matter text.
    pub text: String,
    /// SHA-256 hex digest of `text`.
    pub sha256: String,
    /// Mermaid `stateDiagram-v2` rendering (`None` when broken).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mermaid: Option<String>,
    /// Unified diff between latest approved text and pending edit on disk (243 D18).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_diff: Option<String>,
    /// Metadata of the latest approved version in `graph_versions`, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_approved: Option<GraphVersionMeta>,
}

/// Result of `graph_draft` (243 D14).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct GraphDraftResult {
    /// Drafted graph name.
    pub name: String,
    /// Resulting graph status (`Draft` or `Pending`).
    pub status: GraphStatus,
    /// SHA-256 hex digest of the written file.
    pub sha256: String,
    /// Path written on disk.
    pub path: String,
    /// Id of the `Approve graph <name>` task filed for the user, if `Tasks` is running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Mermaid `stateDiagram-v2` picture of the drafted graph.
    pub mermaid: String,
}

/// Result of `graphs.discard` (243 D14).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct GraphDiscardResult {
    /// Graph name discarded or reverted.
    pub name: String,
    /// `"deleted"` when a draft file was removed; `"reverted"` when a pending edit was reverted to the latest approved version.
    pub action: String,
    /// Id of the linked `Approve graph <name>` task that was cancelled, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled_task_id: Option<String>,
}

/// A resolved usable graph for filing or executing a pinned task (243 D2, D3, D7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedGraph {
    /// Pin written to `Task.graph` (`"freeform"`, `"<name>@0"` for un-overridden built-in, or `"<name>@<v>"`).
    pub pin: String,
    /// Parsed and validated graph specification for this pin.
    pub spec: GraphSpec,
    /// `None` for `freeform`, `Some(0)` for built-in, `Some(v)` for approved version `v >= 1`.
    pub version: Option<u32>,
}

/// Cached entry for one graph name in [`Graphs`].
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    summary: GraphSummary,
    /// Current parsed spec from disk (or built-in when no file). `None` if broken.
    current_spec: Option<GraphSpec>,
    /// Raw text on disk (or built-in text when no file).
    current_text: String,
    /// SHA-256 of `current_text`.
    current_sha256: String,
    /// Whether a file currently exists in `<data_dir>/graphs/<name>.md`.
    has_file: bool,
    /// Latest approved DB row, if any.
    latest_approved: Option<GraphVersion>,
}

impl Entry {
    fn fingerprint(&self) -> (&GraphSummary, &str, Option<&str>) {
        (
            &self.summary,
            self.current_sha256.as_str(),
            self.latest_approved.as_ref().map(|v| v.sha256.as_str()),
        )
    }

    fn to_detail(&self) -> GraphDetail {
        let pending_diff = if self.summary.pending_edit {
            self.latest_approved
                .as_ref()
                .map(|v| unified_diff(&self.summary.name, &v.text, &self.current_text))
                .or_else(|| {
                    builtin_by_name(&self.summary.name)
                        .map(|b| unified_diff(&self.summary.name, b.text, &self.current_text))
                })
        } else {
            None
        };
        let version = match self.summary.status {
            GraphStatus::Approved => self.latest_approved.as_ref().map(|v| v.version),
            GraphStatus::Builtin => {
                if self.summary.name == FREEFORM {
                    None
                } else {
                    Some(0)
                }
            }
            _ => None,
        };
        let stages = self
            .current_spec
            .as_ref()
            .map(|g| g.stages.clone())
            .unwrap_or_default();
        let mermaid = self.current_spec.as_ref().map(to_mermaid);
        GraphDetail {
            summary: self.summary.clone(),
            version,
            graph: self.current_spec.clone(),
            stages,
            text: self.current_text.clone(),
            sha256: self.current_sha256.clone(),
            mermaid,
            pending_diff,
            latest_approved: self.latest_approved.as_ref().map(GraphVersionMeta::from),
        }
    }
}

/// Build the `Approve graph <name>` task owned by the user (243 D14, mirroring `roster::proposals::hire_task`).
pub fn approval_task(
    spec: &GraphSpec,
    proposed_by: &str,
    existing_version: Option<u32>,
) -> TaskCreate {
    let name = &spec.name;
    let header = match existing_version {
        Some(v) => format!(
            "{proposed_by} proposes updating graph **{}** (`{name}`, currently approved at v{v}).",
            spec.title
        ),
        None => format!(
            "{proposed_by} proposes new graph **{}** (`{name}`).",
            spec.title
        ),
    };
    let mut facts = Vec::new();
    if !spec.description.is_empty() {
        facts.push(format!("- description: {}", spec.description));
    }
    if !spec.for_tags.is_empty() {
        facts.push(format!("- for: {}", spec.for_tags.join(", ")));
    }
    if !spec.params.is_empty() {
        let plist: Vec<String> = spec
            .params
            .iter()
            .map(|(k, p)| {
                if p.required {
                    format!("{k} (required)")
                } else if let Some(d) = &p.default {
                    format!("{k} (default: `{d}`)")
                } else {
                    k.clone()
                }
            })
            .collect();
        facts.push(format!("- params: {}", plist.join(", ")));
    }
    if !spec.requires.is_empty() {
        facts.push(format!("- requires: {}", spec.requires.join(", ")));
    }
    if let Some(lock) = &spec.lock {
        facts.push(format!("- lock: {lock}"));
    }
    facts.push(format!("- cleanup: {}", spec.cleanup));

    let mut stage_lines = Vec::new();
    for st in &spec.stages {
        let kind = if let Some(role) = &st.role {
            if st.verdict {
                format!("role `{role}` (verdict)")
            } else {
                format!("role `{role}`")
            }
        } else if let Some(action) = &st.action {
            match action {
                StageAction::Run { run, .. } => format!("action `run: {run}`"),
                StageAction::Worktree { repo, git_ref } => {
                    format!("action `worktree: {repo} @ {git_ref}`")
                }
                StageAction::Cleanup => "action `cleanup`".to_owned(),
            }
        } else {
            "unknown".to_owned()
        };
        let mut extras = Vec::new();
        if let Some(tp) = &st.tools_profile {
            extras.push(format!("tools_profile={tp}"));
        }
        if let Some(tree) = &st.tree {
            match tree {
                TreeSpec::New => extras.push("tree=new".into()),
                TreeSpec::SameAs { stage } => extras.push(format!("tree=same_as:{stage}")),
            }
        }
        if extras.is_empty() {
            stage_lines.push(format!("- `{}`: {kind}", st.id));
        } else {
            stage_lines.push(format!("- `{}`: {kind} ({})", st.id, extras.join(", ")));
        }
    }

    let mermaid = to_mermaid(spec);
    let mut brief = format!("{header}\n\n{}\n", facts.join("\n"));
    if !stage_lines.is_empty() {
        brief.push_str(&format!("\n## Stages\n\n{}\n", stage_lines.join("\n")));
    }
    if !spec.body.is_empty() {
        brief.push_str(&format!("\n## When to use\n\n{}\n", spec.body.trim()));
    }
    brief.push_str(&format!(
        "\n## Graph\n\n```mermaid\n{mermaid}```\n\n\
         Inspect in Graphs view (`/graphs/{name}`). Approve with `graphs.approve` (Graphs view / RPC); discard with `graphs.discard`."
    ));

    TaskCreate {
        state: TaskState::Todo,
        title: format!("Approve graph {name} ({})", spec.title),
        brief,
        owner: Owner::User,
        reviewer: None,
        parent: None,
        project: None,
        where_: None,
        harness: None,
        external: vec![],
        done_when: None,
        attachments: vec![],
        priority: None,
        blockers: vec![],
        accent: None,
        why: None,
        item: None,
        graph: None,
        params: Default::default(),
        assign: Default::default(),
    }
}

/// Live-reloaded graph registry actor (243 D2, D3, D14, D15).
pub struct Graphs {
    data_dir: PathBuf,
    store: GraphStore,
    entries: BTreeMap<String, Entry>,
    changed: Option<mpsc::UnboundedSender<GraphChanged>>,
    tasks_actor: Option<ActorRef<Tasks>>,
}

impl Actor for Graphs {
    type Args = Self;
    type Error = std::convert::Infallible;

    async fn on_start(state: Self::Args, _actor_ref: ActorRef<Self>) -> Result<Self, Self::Error> {
        Ok(state)
    }
}

impl Graphs {
    /// Create a new `Graphs` actor state and perform the initial reconcile from disk + DB.
    pub async fn load(
        data_dir: PathBuf,
        store: GraphStore,
        changed: Option<mpsc::UnboundedSender<GraphChanged>>,
        tasks_actor: Option<ActorRef<Tasks>>,
    ) -> anyhow::Result<Self> {
        let mut g = Self {
            data_dir,
            store,
            entries: BTreeMap::new(),
            changed,
            tasks_actor,
        };
        g.reconcile(false).await?;
        Ok(g)
    }

    fn emit_changed(&self, name: &str) {
        if let Some(tx) = &self.changed {
            let _ = tx.send(GraphChanged {
                name: name.to_owned(),
            });
        }
    }

    fn tasks_ref(&self) -> Option<ActorRef<Tasks>> {
        self.tasks_actor.clone().or_else(crate::actor)
    }

    /// Re-read `<data_dir>/graphs/*.md` and `graph_versions`, updating the in-memory
    /// map and emitting `GraphChanged` for every changed graph when `notify` is true.
    pub async fn reconcile(&mut self, notify: bool) -> anyhow::Result<Vec<String>> {
        let dir = graphs_dir(&self.data_dir);
        let mut disk_files: BTreeMap<String, String> = BTreeMap::new();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for ent in rd.flatten() {
                let path = ent.path();
                if !path.is_file() {
                    continue;
                }
                if path.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if validate_name(stem).is_err() {
                    continue;
                }
                match std::fs::read_to_string(&path) {
                    Ok(text) => {
                        disk_files.insert(stem.to_owned(), text);
                    }
                    Err(e) => {
                        tracing::warn!("graphs: failed to read {}: {e}", path.display());
                    }
                }
            }
        }

        let mut latest_by_name: BTreeMap<String, GraphVersion> = BTreeMap::new();
        for v in self.store.all_latest_versions().await? {
            latest_by_name.insert(v.name.clone(), v);
        }

        let mut names: BTreeSet<String> = BTreeSet::new();
        for b in BUILTINS {
            names.insert(b.name.to_owned());
        }
        for name in disk_files.keys() {
            names.insert(name.clone());
        }
        for name in latest_by_name.keys() {
            names.insert(name.clone());
        }

        let mut next: BTreeMap<String, Entry> = BTreeMap::new();
        for name in names {
            let builtin = builtin_by_name(&name);
            let latest_approved = latest_by_name.get(&name).cloned();

            // `freeform` is built-in and never overridable (243 D7).
            if name == FREEFORM {
                let b = builtin.expect("freeform is built-in");
                let spec = parse_builtin(FREEFORM).expect("freeform parses");
                let sha = sha256_hex(b.text);
                let entry = Entry {
                    summary: GraphSummary {
                        name: FREEFORM.to_owned(),
                        title: spec.title.clone(),
                        description: spec.description.clone(),
                        for_tags: spec.for_tags.clone(),
                        status: GraphStatus::Builtin,
                        latest_version: None,
                        pending_edit: false,
                        builtin: true,
                        error: None,
                        proposed_by: None,
                    },
                    current_spec: Some(spec),
                    current_text: b.text.to_owned(),
                    current_sha256: sha,
                    has_file: false,
                    latest_approved: None,
                };
                next.insert(name, entry);
                continue;
            }

            if let Some(raw_text) = disk_files.get(&name) {
                let sha = sha256_hex(raw_text);
                let latest_ver = latest_approved.as_ref().map(|v| v.version);
                match parse_and_validate(&name, raw_text) {
                    Ok(spec) => {
                        let (status, pending_edit) = match &latest_approved {
                            Some(approved) if approved.sha256 == sha => {
                                (GraphStatus::Approved, false)
                            }
                            Some(_) => (GraphStatus::Pending, true),
                            None => {
                                // No approved version in DB yet: writing `status: approved`
                                // by hand never approves anything (243 D3).
                                if spec.status == FileStatus::Approved {
                                    (GraphStatus::Pending, true)
                                } else {
                                    (GraphStatus::Draft, false)
                                }
                            }
                        };
                        let entry = Entry {
                            summary: GraphSummary {
                                name: name.clone(),
                                title: spec.title.clone(),
                                description: spec.description.clone(),
                                for_tags: spec.for_tags.clone(),
                                status,
                                latest_version: latest_ver,
                                pending_edit,
                                builtin: builtin.is_some(),
                                error: None,
                                proposed_by: spec.proposed_by.clone(),
                            },
                            current_spec: Some(spec),
                            current_text: raw_text.clone(),
                            current_sha256: sha,
                            has_file: true,
                            latest_approved,
                        };
                        next.insert(name, entry);
                    }
                    Err(err) => {
                        // Broken file: keep last approved metadata (or built-in metadata)
                        // for display, mark status Broken with exact reason (243 D2).
                        let fallback_spec = latest_approved
                            .as_ref()
                            .and_then(|v| parse_and_validate(&name, &v.text).ok())
                            .or_else(|| builtin.and_then(|b| parse_builtin(b.name)));
                        let (title, description, for_tags) = match &fallback_spec {
                            Some(s) => (s.title.clone(), s.description.clone(), s.for_tags.clone()),
                            None => (name.clone(), String::new(), Vec::new()),
                        };
                        let entry = Entry {
                            summary: GraphSummary {
                                name: name.clone(),
                                title,
                                description,
                                for_tags,
                                status: GraphStatus::Broken,
                                latest_version: latest_ver,
                                pending_edit: false,
                                builtin: builtin.is_some(),
                                error: Some(err),
                                proposed_by: None,
                            },
                            current_spec: None,
                            current_text: raw_text.clone(),
                            current_sha256: sha,
                            has_file: true,
                            latest_approved,
                        };
                        next.insert(name, entry);
                    }
                }
            } else if let Some(approved) = latest_approved {
                // Approved row replicated from a peer (or file removed on disk): keep
                // approved version visible and usable from `graph_versions`.
                let spec = parse_and_validate(&name, &approved.text).ok();
                let (title, description, for_tags) = match &spec {
                    Some(s) => (s.title.clone(), s.description.clone(), s.for_tags.clone()),
                    None => (name.clone(), String::new(), Vec::new()),
                };
                let entry = Entry {
                    summary: GraphSummary {
                        name: name.clone(),
                        title,
                        description,
                        for_tags,
                        status: GraphStatus::Approved,
                        latest_version: Some(approved.version),
                        pending_edit: false,
                        builtin: builtin.is_some(),
                        error: None,
                        proposed_by: None,
                    },
                    current_spec: spec,
                    current_text: approved.text.clone(),
                    current_sha256: approved.sha256.clone(),
                    has_file: false,
                    latest_approved: Some(approved),
                };
                next.insert(name, entry);
            } else if let Some(b) = builtin {
                let spec = parse_builtin(b.name).expect("built-in graph parses");
                let sha = sha256_hex(b.text);
                let entry = Entry {
                    summary: GraphSummary {
                        name: name.clone(),
                        title: spec.title.clone(),
                        description: spec.description.clone(),
                        for_tags: spec.for_tags.clone(),
                        status: GraphStatus::Builtin,
                        latest_version: None,
                        pending_edit: false,
                        builtin: true,
                        error: None,
                        proposed_by: None,
                    },
                    current_spec: Some(spec),
                    current_text: b.text.to_owned(),
                    current_sha256: sha,
                    has_file: false,
                    latest_approved: None,
                };
                next.insert(name, entry);
            }
        }

        // Compute diff against previous entries to emit `graphs.changed@1`.
        let mut changed_names = Vec::new();
        for (name, new_ent) in &next {
            let differs = match self.entries.get(name) {
                Some(old_ent) => old_ent.fingerprint() != new_ent.fingerprint(),
                None => true,
            };
            if differs {
                changed_names.push(name.clone());
            }
        }
        for name in self.entries.keys() {
            if !next.contains_key(name) {
                changed_names.push(name.clone());
            }
        }
        self.entries = next;
        if notify {
            for name in &changed_names {
                self.emit_changed(name);
            }
        }
        Ok(changed_names)
    }

    /// List summaries, optionally filtered by one `for` tag (case-insensitive).
    pub fn list(&self, for_tag: Option<&str>) -> Vec<GraphSummary> {
        let needle = for_tag.map(|s| s.trim().to_ascii_lowercase());
        let mut out: Vec<GraphSummary> = self
            .entries
            .values()
            .filter(|e| match &needle {
                None => true,
                Some(t) if t.is_empty() => true,
                Some(t) => e
                    .summary
                    .for_tags
                    .iter()
                    .any(|tag| tag.eq_ignore_ascii_case(t)),
            })
            .map(|e| e.summary.clone())
            .collect();
        // Keep built-ins in D17 order first, then user graphs alphabetically.
        out.sort_by(|a, b| {
            let bi = |n: &str| BUILTINS.iter().position(|x| x.name == n);
            match (bi(&a.name), bi(&b.name)) {
                (Some(i), Some(j)) => i.cmp(&j),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a.name.cmp(&b.name),
            }
        });
        out
    }

    /// Read one graph, optionally at a specific approved `version` (`version == 0` = built-in).
    pub async fn get(&self, name: &str, version: Option<u32>) -> Result<GraphDetail, String> {
        validate_name(name)?;
        if let Some(ver) = version {
            if ver == 0 {
                let b = builtin_by_name(name)
                    .ok_or_else(|| format!("graph '{name}' is not a built-in"))?;
                let spec = parse_and_validate_builtin(b.name, b.text)?;
                let sha = sha256_hex(b.text);
                let summary =
                    self.entries
                        .get(name)
                        .map(|e| e.summary.clone())
                        .unwrap_or(GraphSummary {
                            name: name.to_owned(),
                            title: spec.title.clone(),
                            description: spec.description.clone(),
                            for_tags: spec.for_tags.clone(),
                            status: GraphStatus::Builtin,
                            latest_version: None,
                            pending_edit: false,
                            builtin: true,
                            error: None,
                            proposed_by: None,
                        });
                let mermaid = to_mermaid(&spec);
                let stages = spec.stages.clone();
                return Ok(GraphDetail {
                    summary,
                    version: Some(0),
                    graph: Some(spec),
                    stages,
                    text: b.text.to_owned(),
                    sha256: sha,
                    mermaid: Some(mermaid),
                    pending_diff: None,
                    latest_approved: self
                        .entries
                        .get(name)
                        .and_then(|e| e.latest_approved.as_ref().map(GraphVersionMeta::from)),
                });
            }
            let row = self
                .store
                .get_version(name, ver)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("graph '{name}@{ver}' not found"))?;
            let spec = parse_and_validate(name, &row.text)?;
            let summary =
                self.entries
                    .get(name)
                    .map(|e| e.summary.clone())
                    .unwrap_or(GraphSummary {
                        name: name.to_owned(),
                        title: spec.title.clone(),
                        description: spec.description.clone(),
                        for_tags: spec.for_tags.clone(),
                        status: GraphStatus::Approved,
                        latest_version: Some(row.version),
                        pending_edit: false,
                        builtin: builtin_by_name(name).is_some(),
                        error: None,
                        proposed_by: None,
                    });
            let mermaid = to_mermaid(&spec);
            let stages = spec.stages.clone();
            return Ok(GraphDetail {
                summary,
                version: Some(row.version),
                graph: Some(spec),
                stages,
                text: row.text.clone(),
                sha256: row.sha256.clone(),
                mermaid: Some(mermaid),
                pending_diff: None,
                latest_approved: Some(GraphVersionMeta::from(&row)),
            });
        }
        let ent = self
            .entries
            .get(name)
            .ok_or_else(|| format!("unknown graph '{name}'"))?;
        Ok(ent.to_detail())
    }

    /// Resolve a graph name for a **new** task filing (243 D2, D3, D7, D17).
    ///
    /// - `freeform` → built-in freeform.
    /// - Broken file on disk → refused with its exact validation error (even if an
    ///   older approved version exists; existing tasks keep their pin via [`resolve_pinned`]).
    /// - Approved version in `graph_versions` → pins `name@<latest_version>` even when
    ///   there is an unapproved pending edit on disk (243 D3).
    /// - Un-overridden built-in → pins `name@0`.
    /// - Draft / unapproved file → refused.
    pub fn resolve_for_filing(&self, name: &str) -> Result<ResolvedGraph, String> {
        validate_name(name)?;
        if name == FREEFORM {
            let spec = parse_builtin(FREEFORM).expect("freeform parses");
            return Ok(ResolvedGraph {
                pin: FREEFORM.to_owned(),
                spec,
                version: None,
            });
        }
        let ent = self
            .entries
            .get(name)
            .ok_or_else(|| format!("unknown graph '{name}'"))?;
        if ent.summary.status == GraphStatus::Broken {
            let reason = ent.summary.error.as_deref().unwrap_or("broken graph file");
            return Err(format!("graph '{name}' is broken: {reason}"));
        }
        if let Some(approved) = &ent.latest_approved {
            let spec = parse_and_validate(name, &approved.text)?;
            return Ok(ResolvedGraph {
                pin: GraphStore::version_id(name, approved.version),
                spec,
                version: Some(approved.version),
            });
        }
        if ent.summary.builtin {
            let spec = parse_builtin(name).ok_or_else(|| format!("unknown graph '{name}'"))?;
            return Ok(ResolvedGraph {
                pin: GraphStore::version_id(name, 0),
                spec,
                version: Some(0),
            });
        }
        Err(format!(
            "graph '{name}' is not approved (status: {})",
            ent.summary.status.as_str()
        ))
    }

    /// Resolve an already-pinned graph (`"freeform"` or `"<name>@<version>"`) for a
    /// running task (243 D2, D3). Unaffected by later edits or breakage on disk.
    pub async fn resolve_pinned(&self, pin: &str) -> Result<ResolvedGraph, String> {
        if pin == FREEFORM {
            let spec = parse_builtin(FREEFORM).expect("freeform parses");
            return Ok(ResolvedGraph {
                pin: FREEFORM.to_owned(),
                spec,
                version: None,
            });
        }
        let Some((name, ver_str)) = pin.split_once('@') else {
            return Err(format!(
                "invalid graph pin {pin:?}: expected '<name>@<version>'"
            ));
        };
        validate_name(name)?;
        let version: u32 = ver_str
            .parse()
            .map_err(|_| format!("invalid graph pin {pin:?}: bad version {ver_str:?}"))?;
        if version == 0 {
            let spec = parse_builtin(name)
                .ok_or_else(|| format!("graph pin '{pin}' references unknown built-in '{name}'"))?;
            return Ok(ResolvedGraph {
                pin: pin.to_owned(),
                spec,
                version: Some(0),
            });
        }
        let row = self
            .store
            .get_version(name, version)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("graph version '{pin}' not found"))?;
        let spec = parse_and_validate(name, &row.text)?;
        Ok(ResolvedGraph {
            pin: pin.to_owned(),
            spec,
            version: Some(version),
        })
    }

    /// D14 `graph_draft`: validate first (nothing written on error), write
    /// `<data_dir>/graphs/<name>.md` with `status: draft` and `proposed_by`,
    /// refuse an existing approved name unless `replace: true`, and file an
    /// `Approve graph <name>` task owned by the user.
    pub async fn draft(
        &mut self,
        name: &str,
        text: &str,
        replace: bool,
        proposed_by: &str,
    ) -> Result<GraphDraftResult, String> {
        validate_name(name)?;
        if name == FREEFORM {
            return Err("freeform is built-in and cannot be overridden".into());
        }

        // Normalize status & proposed_by before validation so the validated text is
        // byte-identical to what lands on disk.
        let normalized = set_key(text, "status", Some("draft"));
        let normalized = set_key(&normalized, "proposed_by", Some(proposed_by));

        // Validate BEFORE checking/writing anything (243 D14: errors returned, nothing written).
        let spec = parse_and_validate(name, &normalized)?;

        // Refuse an existing approved name (approved file or built-in) unless `replace: true`.
        let existing_approved_version = self
            .entries
            .get(name)
            .and_then(|e| e.latest_approved.as_ref().map(|v| v.version));
        let already_approved = existing_approved_version.is_some()
            || builtin_by_name(name).is_some()
            || self
                .entries
                .get(name)
                .is_some_and(|e| e.summary.status == GraphStatus::Approved);
        if already_approved && !replace {
            return Err(format!(
                "graph '{name}' already exists; pass replace: true to propose an edit"
            ));
        }

        let path = graph_path(&self.data_dir, name);
        write_atomic(&path, &normalized).map_err(|e| format!("write {}: {e}", path.display()))?;
        let sha = sha256_hex(&normalized);
        let mermaid = to_mermaid(&spec);

        self.reconcile(true)
            .await
            .map_err(|e| format!("reconcile after draft: {e}"))?;

        // File the approval task owned by the user (243 D14).
        let mut task_id = None;
        if let Some(tasks) = self.tasks_ref() {
            let input = approval_task(&spec, proposed_by, existing_approved_version);
            match tasks
                .ask(CreateTask {
                    input,
                    created_by: proposed_by.to_owned(),
                    session: None,
                })
                .await
            {
                Ok(task) => {
                    let tid = task.id.0.clone();
                    if let Ok(Some(prev_tid)) = self
                        .store
                        .put_proposal(name, proposed_by, &tid, platform::time::now_ms())
                        .await
                        && prev_tid != tid
                    {
                        let _ = cancel_proposal_task(&tasks, prev_tid, "superseded by newer draft")
                            .await;
                    }
                    task_id = Some(tid);
                }
                Err(e) => {
                    tracing::warn!("graphs: failed to file approval task for '{name}': {e}");
                }
            }
        }

        let status = self
            .entries
            .get(name)
            .map(|e| e.summary.status)
            .unwrap_or(GraphStatus::Draft);

        Ok(GraphDraftResult {
            name: name.to_owned(),
            status,
            sha256: sha,
            path: path.display().to_string(),
            task_id,
            mermaid,
        })
    }

    /// D3 / D14 `graphs.approve`: owner-only approval of the current file on disk.
    ///
    /// Sets `status: approved`, clears `proposed_by`, writes the file, records a new
    /// version row in replicated `graph_versions` with its SHA-256, closes any linked
    /// `Approve graph <name>` task `done`, reconciles, and emits `graphs.changed@1`.
    pub async fn approve(&mut self, name: &str, approved_by: &str) -> Result<GraphDetail, String> {
        validate_name(name)?;
        if name == FREEFORM {
            return Err("freeform is built-in and already approved".into());
        }
        let path = graph_path(&self.data_dir, name);
        let raw_text = std::fs::read_to_string(&path)
            .map_err(|_| format!("graph '{name}' has no file on disk to approve"))?;

        // Rewrite `status: approved` and remove `proposed_by`, then validate the exact text
        // we are about to write and hash.
        let approved_text = set_key(&raw_text, "status", Some("approved"));
        let approved_text = set_key(&approved_text, "proposed_by", None);
        let _spec = parse_and_validate(name, &approved_text)?;
        let sha = sha256_hex(&approved_text);

        // If already approved at the exact same hash, return the current detail idempotently.
        if let Some(latest) = self
            .store
            .latest_version(name)
            .await
            .map_err(|e| e.to_string())?
            && latest.sha256 == sha
        {
            if raw_text != approved_text {
                write_atomic(&path, &approved_text)
                    .map_err(|e| format!("write {}: {e}", path.display()))?;
            }
            let _ = self.reconcile(true).await;
            return self.get(name, None).await;
        }

        write_atomic(&path, &approved_text)
            .map_err(|e| format!("write {}: {e}", path.display()))?;

        let now = platform::time::now_ms();
        self.store
            .record_approval(name, &sha, &approved_text, approved_by, now)
            .await
            .map_err(|e| format!("record graph approval: {e}"))?;

        if let Ok(Some(prop)) = self.store.take_proposal(name).await
            && let Some(tasks) = self.tasks_ref()
        {
            let _ = close_proposal_task(&tasks, prop.task_id, approved_by).await;
        }

        self.reconcile(true)
            .await
            .map_err(|e| format!("reconcile after approve: {e}"))?;

        self.get(name, None).await
    }

    /// D14 `graphs.discard`: owner-only discard of a draft file or pending edit.
    ///
    /// - If `name` has a prior approved version in `graph_versions`, reverts
    ///   `<data_dir>/graphs/<name>.md` to that approved version's text (`action = "reverted"`).
    /// - Otherwise deletes `<data_dir>/graphs/<name>.md` (`action = "deleted"`).
    /// - Cancels any linked `Approve graph <name>` task and emits `graphs.changed@1`.
    pub async fn discard(&mut self, name: &str) -> Result<GraphDiscardResult, String> {
        validate_name(name)?;
        if name == FREEFORM {
            return Err("freeform is built-in and cannot be discarded".into());
        }
        let path = graph_path(&self.data_dir, name);
        if !path.exists() {
            return Err(format!(
                "graph '{name}' has no draft or pending edit on disk"
            ));
        }

        let latest = self
            .store
            .latest_version(name)
            .await
            .map_err(|e| e.to_string())?;

        let action = match latest {
            Some(approved) => {
                let current = std::fs::read_to_string(&path).unwrap_or_default();
                if sha256_hex(&current) == approved.sha256 {
                    return Err(format!(
                        "graph '{name}' has no pending edit to discard (already matches v{})",
                        approved.version
                    ));
                }
                write_atomic(&path, &approved.text)
                    .map_err(|e| format!("restore {}: {e}", path.display()))?;
                "reverted".to_owned()
            }
            None => {
                std::fs::remove_file(&path)
                    .map_err(|e| format!("remove {}: {e}", path.display()))?;
                "deleted".to_owned()
            }
        };

        let mut cancelled_task_id = None;
        if let Ok(Some(prop)) = self.store.take_proposal(name).await {
            if let Some(tasks) = self.tasks_ref() {
                let _ = cancel_proposal_task(&tasks, prop.task_id.clone(), "graph draft discarded")
                    .await;
            }
            cancelled_task_id = Some(prop.task_id);
        }

        self.reconcile(true)
            .await
            .map_err(|e| format!("reconcile after discard: {e}"))?;

        Ok(GraphDiscardResult {
            name: name.to_owned(),
            action,
            cancelled_task_id,
        })
    }
}

async fn close_proposal_task(tasks: &ActorRef<Tasks>, task_id: String, actor: &str) {
    let id = TaskId(task_id);
    let _ = tasks
        .ask(CommentTask {
            id: id.clone(),
            text: "graph approved".into(),
            progress: false,
            actor: actor.to_owned(),
            session: None,
        })
        .await;
    let _ = tasks
        .ask(UpdateTask {
            id,
            patch: TaskPatch {
                state: Some(TaskState::Done),
                ..Default::default()
            },
            actor: actor.to_owned(),
            session: None,
        })
        .await;
}

async fn cancel_proposal_task(tasks: &ActorRef<Tasks>, task_id: String, reason: &str) {
    let id = TaskId(task_id);
    let _ = tasks
        .ask(CommentTask {
            id: id.clone(),
            text: reason.to_owned(),
            progress: false,
            actor: "user".into(),
            session: None,
        })
        .await;
    let _ = tasks
        .ask(UpdateTask {
            id,
            patch: TaskPatch {
                state: Some(TaskState::Cancelled),
                ..Default::default()
            },
            actor: "user".into(),
            session: None,
        })
        .await;
}

/// Start the non-recursive `notify` filesystem watcher over `<data_dir>/graphs/`
/// with a 300 ms debounce sending [`Reconcile`] to `actor` (243 D2; schedule idiom).
pub fn spawn_watcher(
    data_dir: &std::path::Path,
    actor: ActorRef<Graphs>,
) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    let dir = graphs_dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.is_ok() {
            let _ = tx.send(());
        }
    })?;
    watcher.watch(&dir, notify::RecursiveMode::NonRecursive)?;
    let handle = tokio::spawn(async move {
        let _watcher = watcher;
        while rx.recv().await.is_some() {
            tokio::time::sleep(WATCH_DEBOUNCE).await;
            while rx.try_recv().is_ok() {}
            if actor.tell(Reconcile).await.is_err() {
                break;
            }
        }
    });
    Ok(handle)
}

// ---------------------------------------------------------------------------
// Kameo actor messages
// ---------------------------------------------------------------------------

/// `tell` / `ask`: re-scan `<data_dir>/graphs/` and `graph_versions`, emitting
/// `graphs.changed@1` for any graph whose effective state changed.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reconcile;

impl Message<Reconcile> for Graphs {
    type Reply = Result<Vec<String>, String>;

    async fn handle(&mut self, _: Reconcile, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.reconcile(true).await.map_err(|e| e.to_string())
    }
}

/// `ask` → `Vec<GraphSummary>`: list graphs, optionally filtered by one `for` tag.
#[derive(Clone, Debug, Default)]
pub struct ListGraphs {
    /// Optional `for` tag filter.
    pub for_tag: Option<String>,
}

impl Message<ListGraphs> for Graphs {
    type Reply = Vec<GraphSummary>;

    async fn handle(&mut self, m: ListGraphs, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.list(m.for_tag.as_deref())
    }
}

/// `ask` → `Result<GraphDetail, String>`: read one graph (current view or pinned `version`).
#[derive(Clone, Debug)]
pub struct GetGraph {
    /// Graph name (`[a-z0-9-]{1,32}`).
    pub name: String,
    /// Optional version (`0` for built-in, `>= 1` for approved DB version).
    pub version: Option<u32>,
}

impl Message<GetGraph> for Graphs {
    type Reply = Result<GraphDetail, String>;

    async fn handle(&mut self, m: GetGraph, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.get(&m.name, m.version).await
    }
}

/// `ask` → `Result<GraphDraftResult, String>`: validate, write draft, and file approval task (D14).
#[derive(Clone, Debug)]
pub struct DraftGraph {
    /// Graph name (`[a-z0-9-]{1,32}`, not `"freeform"`).
    pub name: String,
    /// Full markdown + YAML front-matter graph definition.
    pub text: String,
    /// Allow proposing an edit over an existing approved graph or built-in.
    pub replace: bool,
    /// Actor proposing the draft (e.g. `"agent:eng-lead"`).
    pub proposed_by: String,
}

impl Message<DraftGraph> for Graphs {
    type Reply = Result<GraphDraftResult, String>;

    async fn handle(&mut self, m: DraftGraph, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.draft(&m.name, &m.text, m.replace, &m.proposed_by)
            .await
    }
}

/// `ask` → `Result<GraphDetail, String>`: owner-only approval of the current file on disk (D3, D14).
#[derive(Clone, Debug)]
pub struct ApproveGraph {
    /// Graph name to approve.
    pub name: String,
    /// Owner actor approving the graph.
    pub approved_by: String,
}

impl Message<ApproveGraph> for Graphs {
    type Reply = Result<GraphDetail, String>;

    async fn handle(&mut self, m: ApproveGraph, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.approve(&m.name, &m.approved_by).await
    }
}

/// `ask` → `Result<GraphDiscardResult, String>`: owner-only discard of a draft or pending edit (D14).
#[derive(Clone, Debug)]
pub struct DiscardGraph {
    /// Graph name whose draft or pending edit should be discarded.
    pub name: String,
}

impl Message<DiscardGraph> for Graphs {
    type Reply = Result<GraphDiscardResult, String>;

    async fn handle(&mut self, m: DiscardGraph, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.discard(&m.name).await
    }
}

/// `ask` → `Result<ResolvedGraph, String>`: resolve a graph name for a new task filing (D2, D3).
#[derive(Clone, Debug)]
pub struct ResolveGraphForFiling {
    /// Graph name being filed onto.
    pub name: String,
}

impl Message<ResolveGraphForFiling> for Graphs {
    type Reply = Result<ResolvedGraph, String>;

    async fn handle(
        &mut self,
        m: ResolveGraphForFiling,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.resolve_for_filing(&m.name)
    }
}

/// `ask` → `Result<ResolvedGraph, String>`: resolve an already-pinned `<name>@<version>` (D2, D3).
#[derive(Clone, Debug)]
pub struct ResolvePinnedGraph {
    /// Pinned graph reference (`"freeform"` or `"<name>@<version>"`).
    pub pin: String,
}

impl Message<ResolvePinnedGraph> for Graphs {
    type Reply = Result<ResolvedGraph, String>;

    async fn handle(
        &mut self,
        m: ResolvePinnedGraph,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.resolve_pinned(&m.pin).await
    }
}
