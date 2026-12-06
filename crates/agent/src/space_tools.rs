//! Agent runtime tools for Spaces (`space_list`, `session_move`, design 233).
//!
//! A Space ("workspace" in code/RPCs) is a saved lens over a set of project labels.
//! Each chat session carries at most one project label (or `None` = Unfiled, shown in Main).
//! Moving a session to a Space sets its root project via the same `set_session_project`
//! routing (`rpc_forward::route` + `SetSessionProject` on `Agents`) used by the desktop UI.

use std::fmt;

use jsonrpsee::Extensions;
use kameo::actor::ActorRef;
use kameo::error::SendError;
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use crate::attach;
use crate::peers::supervisor;
use crate::project;
use crate::rpc_forward as forward;
use crate::store::Store;
use crate::store::workspaces::MAIN_WORKSPACE_ID;
use crate::workspaces::{STATUS_ARCHIVED, Workspace};
use crate::{Agents, DurableStore, SessionKind, SetSessionProject};

/// Tool name for listing Spaces.
pub const SPACE_LIST_NAME: &str = "space_list";
/// Tool name for moving sessions between Spaces / projects.
pub const SESSION_MOVE_NAME: &str = "session_move";

/// Display name of the synthesized built-in Main lens.
pub const MAIN_SPACE_NAME: &str = "Main";

/// How a Space selects projects: `"all"` for Main, or a sorted list of project names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpaceProjects {
    /// Built-in Main lens: shows every active project plus Unfiled.
    All,
    /// Explicit set of project labels belonging to this Space.
    List(Vec<String>),
}

impl Serialize for SpaceProjects {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            SpaceProjects::All => serializer.serialize_str("all"),
            SpaceProjects::List(projects) => projects.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for SpaceProjects {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = SpaceProjects;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("\"all\" or a list of project names")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                if v == "all" {
                    Ok(SpaceProjects::All)
                } else {
                    Err(E::custom(format!("expected \"all\", got {v:?}")))
                }
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<String>()? {
                    out.push(item);
                }
                Ok(SpaceProjects::List(out))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// One Space entry returned by [`SpaceListTool`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceEntry {
    /// Stable Space id (`"main"` for the built-in Main lens).
    pub id: String,
    /// Display name (`"Main"` for Main).
    pub name: String,
    /// Whether the Space is archived (`false` for Main).
    pub archived: bool,
    /// `"all"` for Main, or the sorted list of project names in this Space.
    pub projects: SpaceProjects,
    /// Whether Unfiled chats (no project) appear in this Space (`true` only for Main).
    pub includes_unfiled: bool,
}

/// Arguments for [`SpaceListTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct SpaceListArgs {
    /// Include archived Spaces (default `false`).
    #[serde(default)]
    pub include_archived: bool,
}

/// `space_list`: list Main first, then every saved Space and its projects.
pub struct SpaceListTool;

#[async_trait::async_trait]
impl Tool for SpaceListTool {
    const NAME: &'static str = SPACE_LIST_NAME;
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "list[dict]";
    const CONSUMES_SECRETS: bool = false;
    type Args = SpaceListArgs;

    fn description(&self) -> String {
        "List every Space (saved lens over a set of projects). Returns a list of dicts with Main \
         first (`{id: \"main\", name: \"Main\", archived: false, projects: \"all\", includes_unfiled: true}`), \
         followed by each saved Space (`{id, name, archived, projects: [...], includes_unfiled: false}`). \
         Archived Spaces are hidden unless `include_archived=true`. Pass a Space's id or name (and a \
         project from `projects` when the Space has multiple) to `session_move`."
            .into()
    }

    async fn call(&self, a: SpaceListArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        let agents = match supervisor() {
            Ok(a) => a,
            Err(out) => return Ok(ToolOutput::err(out)),
        };
        let store = match agents.ask(DurableStore).await {
            Ok(s) => s,
            Err(e) => anyhow::bail!("agent supervisor: {e}"),
        };
        let entries = match list_spaces(&store, a.include_archived).await {
            Ok(e) => e,
            Err(e) => return Ok(ToolOutput::err(format!("{e:#}"))),
        };
        let text = serde_json::to_string_pretty(&entries)?;
        Ok(ToolOutput {
            structured: serde_json::to_value(&entries).ok(),
            ..ToolOutput::ok(text)
        })
    }
}

/// List Main first, followed by every live Space from `store`.
pub async fn list_spaces(store: &Store, include_archived: bool) -> anyhow::Result<Vec<SpaceEntry>> {
    let mut out = vec![SpaceEntry {
        id: MAIN_WORKSPACE_ID.to_owned(),
        name: MAIN_SPACE_NAME.to_owned(),
        archived: false,
        projects: SpaceProjects::All,
        includes_unfiled: true,
    }];
    for ws in store.workspaces_list(include_archived).await? {
        out.push(SpaceEntry {
            id: ws.id,
            name: ws.name,
            archived: ws.status == STATUS_ARCHIVED,
            projects: SpaceProjects::List(ws.projects),
            includes_unfiled: false,
        });
    }
    Ok(out)
}

/// Active Space names whose project set contains `project` (Main is implied and omitted).
pub(crate) fn active_spaces_for_project(workspaces: &[Workspace], project: &str) -> Vec<String> {
    workspaces
        .iter()
        .filter(|w| w.status != STATUS_ARCHIVED && w.projects.iter().any(|p| p == project))
        .map(|w| w.name.clone())
        .collect()
}

/// Look up the active Space names whose project set contains `project` (`None` -> empty).
pub(crate) async fn spaces_for_project(store: &Store, project: Option<&str>) -> Vec<String> {
    let Some(project) = project else {
        return Vec::new();
    };
    let workspaces = store.workspaces_list(false).await.unwrap_or_default();
    active_spaces_for_project(&workspaces, project)
}

/// Arguments for [`SessionMoveTool`].
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct SessionMoveArgs {
    /// Session ids to move (e.g. from `search()` or `session_read()`).
    pub sessions: Vec<String>,
    /// Target Space id or case-insensitive name (from `space_list()`). If `project` is omitted,
    /// the Space must contain exactly one project; multi-project or empty Spaces are refused.
    #[serde(default)]
    pub space: Option<String>,
    /// Target project name. If `space` is also given, `project` must belong to that Space.
    #[serde(default)]
    pub project: Option<String>,
    /// Remove the project label (make the session Unfiled, visible in Main). Required when
    /// targeting Main or unfiling; pass `true` only when the user explicitly asked to unfile.
    #[serde(default)]
    pub unfile: bool,
}

/// One session whose project changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMovedItem {
    /// Session id.
    pub id: String,
    /// Display title of the session.
    pub title: String,
    /// Previous project label (`null` when previously Unfiled).
    pub old_project: Option<String>,
    /// New project label (`null` when unfiled).
    pub new_project: Option<String>,
}

/// One session already in the target project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionUnchangedItem {
    /// Session id.
    pub id: String,
    /// Display title of the session.
    pub title: String,
    /// Current (unchanged) project label (`null` when Unfiled).
    pub project: Option<String>,
}

/// One session that could not be moved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRefusedItem {
    /// Session id as passed (or canonical UUID string).
    pub id: String,
    /// Why this session was not moved.
    pub reason: String,
}

/// Result of [`SessionMoveTool`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMoveResult {
    /// Resolved target project label (`null` when unfiling).
    pub target_project: Option<String>,
    /// Resolved Space name when `space` was specified.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_space: Option<String>,
    /// Sessions whose project was updated.
    pub moved: Vec<SessionMovedItem>,
    /// Sessions already in the target project.
    pub unchanged: Vec<SessionUnchangedItem>,
    /// Sessions refused (unknown id, archived target project, etc.).
    pub refused: Vec<SessionRefusedItem>,
}

/// `session_move`: move one or more chat sessions to a Space/project (or unfile them).
pub struct SessionMoveTool;

#[async_trait::async_trait]
impl Tool for SessionMoveTool {
    const NAME: &'static str = SESSION_MOVE_NAME;
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = SessionMoveArgs;

    fn description(&self) -> String {
        "Move one or more chat sessions to a Space or project (bulk-capable: pass many session ids \
         from `search()` in one call). A Space is a lens over projects and a chat carries one project \
         (or none = Unfiled in Main), so every move resolves to exactly one project: pass `project` \
         (verified against `space` if both are given), pass a single-project `space` (by id or \
         case-insensitive name — multi-project or empty Spaces are refused so you can ask the user), \
         or pass `unfile=true` (required for Main or removing a project; use only if the user \
         explicitly asked). Refuses moves into archived projects. Target-resolution errors abort the \
         whole call; per-session failures go into `refused` without aborting other ids. Returns \
         `{target_project, target_space?, moved: [{id, title, old_project, new_project}], \
         unchanged: [{id, title, project}], refused: [{id, reason}]}`."
            .into()
    }

    async fn call(&self, a: SessionMoveArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        let agents = match supervisor() {
            Ok(a) => a,
            Err(out) => return Ok(ToolOutput::err(out)),
        };
        let store = match agents.ask(DurableStore).await {
            Ok(s) => s,
            Err(e) => anyhow::bail!("agent supervisor: {e}"),
        };
        match move_sessions(&agents, &store, a).await {
            Ok(res) => {
                let text = serde_json::to_string_pretty(&res)?;
                Ok(ToolOutput {
                    structured: serde_json::to_value(&res).ok(),
                    ..ToolOutput::ok(text)
                })
            }
            Err(err) => Ok(ToolOutput::err(err)),
        }
    }
}

enum ResolvedSpace {
    Main,
    Space(Box<Workspace>),
}

struct ResolvedTarget {
    project: Option<String>,
    space_name: Option<String>,
}

/// Resolve a Space argument by `"main"` (case-insensitive), exact/case-insensitive id, or
/// Unicode case-insensitive name (preferring active Spaces when a name matches both an active
/// and an archived Space; refusing ambiguous matches with their ids).
async fn resolve_space(store: &Store, raw: &str) -> Result<ResolvedSpace, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("space must not be empty".into());
    }
    if trimmed.eq_ignore_ascii_case(MAIN_WORKSPACE_ID) {
        return Ok(ResolvedSpace::Main);
    }

    let all = store
        .workspaces_list(true)
        .await
        .map_err(|e| format!("failed to list spaces: {e:#}"))?;

    // 1. Exact id match, then case-insensitive id match.
    if let Some(ws) = all.iter().find(|w| w.id == trimmed) {
        return Ok(ResolvedSpace::Space(Box::new(ws.clone())));
    }
    if let Some(ws) = all.iter().find(|w| w.id.eq_ignore_ascii_case(trimmed)) {
        return Ok(ResolvedSpace::Space(Box::new(ws.clone())));
    }

    // 2. Unicode case-insensitive name match (prefer active Spaces over archived on collision).
    let needle = trimmed.to_lowercase();
    let active_matches: Vec<&Workspace> = all
        .iter()
        .filter(|w| w.status != STATUS_ARCHIVED && w.name.to_lowercase() == needle)
        .collect();
    let matches: Vec<&Workspace> = if !active_matches.is_empty() {
        active_matches
    } else {
        all.iter()
            .filter(|w| w.name.to_lowercase() == needle)
            .collect()
    };

    match matches.as_slice() {
        [] => Err(format!(
            "unknown space {trimmed:?} — call space_list() to see available Spaces"
        )),
        [only] => Ok(ResolvedSpace::Space(Box::new((*only).clone()))),
        many => {
            let desc = many
                .iter()
                .map(|w| format!("{:?} (id: {})", w.name, w.id))
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "ambiguous space name {trimmed:?} matches multiple Spaces: {desc} — pass the Space id instead"
            ))
        }
    }
}

/// Resolve `(space, project, unfile)` into exactly one target project (or `None` when unfiling).
/// Any ambiguity or invalid combination aborts the whole `session_move` call.
async fn resolve_move_target(
    store: &Store,
    space: Option<&str>,
    project_arg: Option<&str>,
    unfile: bool,
) -> Result<ResolvedTarget, String> {
    let resolved_space = match space {
        Some(raw) => Some(resolve_space(store, raw).await?),
        None => None,
    };

    if unfile {
        if project_arg.is_some() {
            return Err("cannot pass both `project` and `unfile=true`".into());
        }
        return match resolved_space {
            None => Ok(ResolvedTarget {
                project: None,
                space_name: None,
            }),
            Some(ResolvedSpace::Main) => Ok(ResolvedTarget {
                project: None,
                space_name: Some(MAIN_SPACE_NAME.to_owned()),
            }),
            Some(ResolvedSpace::Space(ws)) => Err(format!(
                "cannot combine `unfile=true` with Space {:?} — unfiled sessions only appear in Main (omit `space` or pass `space=\"Main\"`)",
                ws.name
            )),
        };
    }

    match (resolved_space, project_arg) {
        (None, None) => Err("specify a target: `space`, `project`, or `unfile=true`".into()),
        (Some(ResolvedSpace::Main), None) => Err(
            "Space \"Main\" shows all projects and Unfiled chats; to remove a session's project \
             (unfile it), pass `unfile=true` if the user explicitly asked, or specify a target `project`"
                .into(),
        ),
        (Some(ResolvedSpace::Main), Some(raw_proj)) => {
            let norm = project::normalize_project(Some(raw_proj))?;
            Ok(ResolvedTarget {
                project: norm,
                space_name: Some(MAIN_SPACE_NAME.to_owned()),
            })
        }
        (None, Some(raw_proj)) => {
            let norm = project::normalize_project(Some(raw_proj))?;
            Ok(ResolvedTarget {
                project: norm,
                space_name: None,
            })
        }
        (Some(ResolvedSpace::Space(ws)), Some(raw_proj)) => {
            let norm = project::normalize_project(Some(raw_proj))?
                .ok_or_else(|| "project must not be empty".to_owned())?;
            if !ws.projects.iter().any(|p| p == &norm) {
                return if ws.projects.is_empty() {
                    Err(format!(
                        "project {norm:?} is not in Space {:?} (which has no projects)",
                        ws.name
                    ))
                } else {
                    Err(format!(
                        "project {norm:?} is not in Space {:?} (its projects are: {})",
                        ws.name,
                        ws.projects.join(", ")
                    ))
                };
            }
            Ok(ResolvedTarget {
                project: Some(norm),
                space_name: Some(ws.name),
            })
        }
        (Some(ResolvedSpace::Space(ws)), None) => match ws.projects.as_slice() {
            [] => Err(format!(
                "Space {:?} has no projects — ask the user which project to move the session(s) to (or add a project to the Space first)",
                ws.name
            )),
            [only] => Ok(ResolvedTarget {
                project: Some(only.clone()),
                space_name: Some(ws.name),
            }),
            many => Err(format!(
                "Space {:?} contains multiple projects ({}) — ask the user which one to move the session(s) to and call session_move with `project`. Never guess.",
                ws.name,
                many.join(", ")
            )),
        },
    }
}

/// Route a `set_session_project` write identically to the `set_session_project` RPC and
/// `projects.rs`: forward to the owning engine when mesh hooks are installed, else invoke
/// [`SetSessionProject`] directly on [`Agents`].
async fn set_session_project_routed(
    agents: &ActorRef<Agents>,
    session: SessionId,
    project: Option<String>,
) -> Result<(), String> {
    if forward::hooks_installed() {
        let ext = Extensions::new();
        match forward::route::<()>(&ext, session, "set_session_project", (session, &project)).await
        {
            Ok(Some(())) => return Ok(()),
            Ok(None) => {}
            Err(e) => return Err(e.message().to_owned()),
        }
    }
    agents
        .ask(SetSessionProject { session, project })
        .await
        .map_err(|e| match e {
            SendError::HandlerError(msg) => msg,
            other => format!("agent supervisor: {other}"),
        })
}

/// Core implementation of `session_move`, shared by [`SessionMoveTool`] and tests.
pub async fn move_sessions(
    agents: &ActorRef<Agents>,
    store: &Store,
    args: SessionMoveArgs,
) -> Result<SessionMoveResult, String> {
    if args.sessions.is_empty() {
        return Err("sessions must contain at least one session id".into());
    }

    let target = resolve_move_target(
        store,
        args.space.as_deref(),
        args.project.as_deref(),
        args.unfile,
    )
    .await?;

    let mut result = SessionMoveResult {
        target_project: target.project.clone(),
        target_space: target.space_name,
        moved: Vec::new(),
        unchanged: Vec::new(),
        refused: Vec::new(),
    };

    for raw_id in args.sessions {
        let trimmed = raw_id.trim();
        let Ok(sid) = trimmed.parse::<SessionId>() else {
            let reason = format!("`{trimmed}` is not a session id");
            result
                .refused
                .push(SessionRefusedItem { id: raw_id, reason });
            continue;
        };

        let summary = match store.session(sid).await {
            Ok(Some(s)) => s,
            Ok(None) => {
                result.refused.push(SessionRefusedItem {
                    id: sid.to_string(),
                    reason: format!("session {sid} not found"),
                });
                continue;
            }
            Err(e) => {
                result.refused.push(SessionRefusedItem {
                    id: sid.to_string(),
                    reason: format!("{e:#}"),
                });
                continue;
            }
        };

        if summary.kind == SessionKind::Advisor {
            result.refused.push(SessionRefusedItem {
                id: sid.to_string(),
                reason: format!("session {sid} is an advisor session and cannot be moved"),
            });
            continue;
        }

        // Check archived target project before `unchanged`, so targeting an archived project
        // is always refused via the shared project archive gate (design 233 §6.2).
        if let Err(reason) = tools::project_gate::check_not_archived(target.project.as_deref()) {
            result.refused.push(SessionRefusedItem {
                id: sid.to_string(),
                reason,
            });
            continue;
        }

        let title = attach::session_title(&summary.title, None, Some(summary.created_at));
        if summary.project == target.project {
            result.unchanged.push(SessionUnchangedItem {
                id: sid.to_string(),
                title,
                project: summary.project,
            });
            continue;
        }

        let old_project = summary.project;
        match set_session_project_routed(agents, sid, target.project.clone()).await {
            Ok(()) => result.moved.push(SessionMovedItem {
                id: sid.to_string(),
                title,
                old_project,
                new_project: target.project.clone(),
            }),
            Err(reason) => result.refused.push(SessionRefusedItem {
                id: sid.to_string(),
                reason,
            }),
        }
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{Cache, Index};
    use crate::supervisor::tests::agents_with;
    use crate::{AgentEvent, NewSession, ReadSession, RenameSession};
    use kameo::actor::Spawn as _;

    async fn setup() -> (crate::TestDir, ActorRef<Agents>, Store) {
        let (scratch, a) = agents_with(false).await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        (scratch, agents, store)
    }

    async fn new_chat(
        agents: &ActorRef<Agents>,
        store: &Store,
        title: &str,
        project: Option<&str>,
    ) -> SessionId {
        let sid = agents.ask(NewSession::default()).await.unwrap();
        agents
            .ask(RenameSession {
                session: sid,
                title: title.to_owned(),
            })
            .await
            .unwrap();
        if let Some(p) = project {
            store.set_project(sid, Some(p)).await.unwrap();
        }
        sid
    }

    #[tokio::test]
    async fn space_list_puts_main_first_and_gates_archived() {
        let (_scratch, _agents, store) = setup().await;
        store
            .create_workspace(
                "ws-work",
                "Work",
                &["Beta".into(), "Alpha".into()],
                None,
                None,
                Some("a"),
                10,
            )
            .await
            .unwrap();
        store
            .create_workspace(
                "ws-old",
                "Old Client",
                &["Legacy".into()],
                None,
                None,
                Some("b"),
                20,
            )
            .await
            .unwrap();
        store.archive_workspace("ws-old").await.unwrap();

        let active = list_spaces(&store, false).await.unwrap();
        assert_eq!(active.len(), 2);
        assert_eq!(
            active[0],
            SpaceEntry {
                id: "main".into(),
                name: "Main".into(),
                archived: false,
                projects: SpaceProjects::All,
                includes_unfiled: true,
            }
        );
        assert_eq!(
            active[1],
            SpaceEntry {
                id: "ws-work".into(),
                name: "Work".into(),
                archived: false,
                projects: SpaceProjects::List(vec!["Alpha".into(), "Beta".into()]),
                includes_unfiled: false,
            }
        );
        // Verify Main serializes projects as "all" and regular Space as JSON array.
        let json = serde_json::to_value(&active).unwrap();
        assert_eq!(json[0]["projects"], "all");
        assert_eq!(json[0]["includes_unfiled"], true);
        assert_eq!(json[1]["projects"], serde_json::json!(["Alpha", "Beta"]));
        assert_eq!(json[1]["includes_unfiled"], false);

        let all = list_spaces(&store, true).await.unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].id, "main");
        assert_eq!(all[2].id, "ws-old");
        assert!(all[2].archived);
        assert_eq!(all[2].projects, SpaceProjects::List(vec!["Legacy".into()]));
    }

    #[derive(kameo::Actor)]
    struct EventSink(tokio::sync::mpsc::UnboundedSender<AgentEvent>);

    impl kameo::message::Message<AgentEvent> for EventSink {
        type Reply = ();

        async fn handle(
            &mut self,
            msg: AgentEvent,
            _: &mut kameo::message::Context<Self, Self::Reply>,
        ) {
            let _ = self.0.send(msg);
        }
    }

    #[tokio::test]
    async fn session_move_single_project_space_moves_without_asking() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, a) = agents_with(false).await;
        let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        let sink = EventSink::spawn(EventSink(tx));
        a.rt.subscribe::<EventSink, AgentEvent>(&sink).await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);

        store
            .create_workspace(
                "ws-solo",
                "Solo Space",
                &["Solo".into()],
                None,
                None,
                None,
                1,
            )
            .await
            .unwrap();
        let s1 = new_chat(&agents, &store, "Budget review", Some("OldProj")).await;

        let res = move_sessions(
            &agents,
            &store,
            SessionMoveArgs {
                sessions: vec![s1.to_string()],
                space: Some("solo space".into()),
                project: None,
                unfile: false,
            },
        )
        .await
        .unwrap();

        assert_eq!(res.target_project.as_deref(), Some("Solo"));
        assert_eq!(res.target_space.as_deref(), Some("Solo Space"));
        assert!(res.unchanged.is_empty());
        assert!(res.refused.is_empty());
        assert_eq!(
            res.moved,
            vec![SessionMovedItem {
                id: s1.to_string(),
                title: "Budget review".into(),
                old_project: Some("OldProj".into()),
                new_project: Some("Solo".into()),
            }]
        );
        assert_eq!(
            store.session(s1).await.unwrap().unwrap().project.as_deref(),
            Some("Solo")
        );

        // Verify SessionMetadataChanged was published (same path as set_session_project RPC).
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut saw_event = false;
        while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, events.recv()).await {
            if matches!(
                ev,
                AgentEvent::SessionMetadataChanged { session, ref project }
                    if session == s1 && project.as_deref() == Some("Solo")
            ) {
                saw_event = true;
                break;
            }
        }
        assert!(saw_event, "expected SessionMetadataChanged event on move");
    }

    #[tokio::test]
    async fn session_move_multi_and_zero_project_spaces_are_refused() {
        let (_scratch, agents, store) = setup().await;
        store
            .create_workspace(
                "ws-multi",
                "Agency",
                &["Client A".into(), "Client B".into()],
                None,
                None,
                None,
                1,
            )
            .await
            .unwrap();
        store
            .create_workspace("ws-empty", "Empty Lens", &[], None, None, None, 2)
            .await
            .unwrap();
        let s1 = new_chat(&agents, &store, "Draft", Some("Origin")).await;

        let err_multi = move_sessions(
            &agents,
            &store,
            SessionMoveArgs {
                sessions: vec![s1.to_string()],
                space: Some("Agency".into()),
                project: None,
                unfile: false,
            },
        )
        .await
        .unwrap_err();
        assert!(err_multi.contains("Client A"), "{err_multi}");
        assert!(err_multi.contains("Client B"), "{err_multi}");
        assert!(err_multi.contains("ask the user"), "{err_multi}");
        assert_eq!(
            store.session(s1).await.unwrap().unwrap().project.as_deref(),
            Some("Origin"),
            "multi-project refusal must not move anything"
        );

        let err_empty = move_sessions(
            &agents,
            &store,
            SessionMoveArgs {
                sessions: vec![s1.to_string()],
                space: Some("Empty Lens".into()),
                project: None,
                unfile: false,
            },
        )
        .await
        .unwrap_err();
        assert!(err_empty.contains("no projects"), "{err_empty}");
        assert_eq!(
            store.session(s1).await.unwrap().unwrap().project.as_deref(),
            Some("Origin")
        );
    }

    #[tokio::test]
    async fn session_move_explicit_project_with_and_without_space() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, agents, store) = setup().await;
        store
            .create_workspace(
                "ws-multi",
                "Agency",
                &["Client A".into(), "Client B".into()],
                None,
                None,
                None,
                1,
            )
            .await
            .unwrap();
        let s1 = new_chat(&agents, &store, "Kickoff", None).await;

        // Explicit project without space succeeds.
        let res = move_sessions(
            &agents,
            &store,
            SessionMoveArgs {
                sessions: vec![s1.to_string()],
                space: None,
                project: Some("DirectProj".into()),
                unfile: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(res.moved.len(), 1);
        assert_eq!(res.moved[0].old_project, None);
        assert_eq!(res.moved[0].new_project.as_deref(), Some("DirectProj"));

        // Explicit project belonging to the given space succeeds.
        let res = move_sessions(
            &agents,
            &store,
            SessionMoveArgs {
                sessions: vec![s1.to_string()],
                space: Some("ws-multi".into()),
                project: Some("Client B".into()),
                unfile: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(res.moved.len(), 1);
        assert_eq!(res.moved[0].old_project.as_deref(), Some("DirectProj"));
        assert_eq!(res.moved[0].new_project.as_deref(), Some("Client B"));

        // Explicit project NOT in the given space is refused and nothing moves.
        let err = move_sessions(
            &agents,
            &store,
            SessionMoveArgs {
                sessions: vec![s1.to_string()],
                space: Some("Agency".into()),
                project: Some("NotInAgency".into()),
                unfile: false,
            },
        )
        .await
        .unwrap_err();
        assert!(err.contains("NotInAgency"), "{err}");
        assert!(err.contains("Client A"), "{err}");
        assert!(err.contains("Client B"), "{err}");
        assert_eq!(
            store.session(s1).await.unwrap().unwrap().project.as_deref(),
            Some("Client B")
        );
    }

    #[tokio::test]
    async fn session_move_bulk_handles_moved_unchanged_and_unknown_ids() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, agents, store) = setup().await;
        let s1 = new_chat(&agents, &store, "Chat One", Some("Old")).await;
        let s2 = new_chat(&agents, &store, "Chat Two", Some("Target")).await;
        let s3 = new_chat(&agents, &store, "Chat Three", None).await;
        let unknown = SessionId::new();

        let res = move_sessions(
            &agents,
            &store,
            SessionMoveArgs {
                sessions: vec![
                    s1.to_string(),
                    unknown.to_string(),
                    s2.to_string(),
                    "not-a-uuid".into(),
                    s3.to_string(),
                ],
                space: None,
                project: Some("Target".into()),
                unfile: false,
            },
        )
        .await
        .unwrap();

        assert_eq!(res.moved.len(), 2);
        assert_eq!(res.moved[0].id, s1.to_string());
        assert_eq!(res.moved[0].old_project.as_deref(), Some("Old"));
        assert_eq!(res.moved[0].new_project.as_deref(), Some("Target"));
        assert_eq!(res.moved[1].id, s3.to_string());
        assert_eq!(res.moved[1].old_project, None);
        assert_eq!(res.moved[1].new_project.as_deref(), Some("Target"));

        assert_eq!(
            res.unchanged,
            vec![SessionUnchangedItem {
                id: s2.to_string(),
                title: "Chat Two".into(),
                project: Some("Target".into()),
            }]
        );

        assert_eq!(res.refused.len(), 2);
        assert_eq!(res.refused[0].id, unknown.to_string());
        assert!(res.refused[0].reason.contains("not found"));
        assert_eq!(res.refused[1].id, "not-a-uuid");
        assert!(res.refused[1].reason.contains("not a session id"));
    }

    #[tokio::test]
    async fn session_move_refuses_archived_target_project_and_allows_moving_out() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, agents, store) = setup().await;
        let s1 = new_chat(&agents, &store, "Active Chat", Some("Active")).await;
        let s2 = new_chat(&agents, &store, "Frozen Chat", Some("Frozen")).await;

        tools::project_gate::set_archived_projects(["Frozen".to_owned()]);

        let res = move_sessions(
            &agents,
            &store,
            SessionMoveArgs {
                sessions: vec![s1.to_string()],
                space: None,
                project: Some("Frozen".into()),
                unfile: false,
            },
        )
        .await
        .unwrap();
        assert!(res.moved.is_empty());
        assert_eq!(res.refused.len(), 1);
        assert_eq!(res.refused[0].id, s1.to_string());
        assert!(
            res.refused[0]
                .reason
                .contains(tools::project_gate::PROJECT_ARCHIVED),
            "{}",
            res.refused[0].reason
        );
        assert_eq!(
            store.session(s1).await.unwrap().unwrap().project.as_deref(),
            Some("Active")
        );

        // Moving OUT of an archived project into an active project is always allowed.
        let out = move_sessions(
            &agents,
            &store,
            SessionMoveArgs {
                sessions: vec![s2.to_string()],
                space: None,
                project: Some("Active".into()),
                unfile: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(out.moved.len(), 1);
        assert_eq!(out.moved[0].old_project.as_deref(), Some("Frozen"));
        assert_eq!(out.moved[0].new_project.as_deref(), Some("Active"));

        tools::project_gate::set_archived_projects(Vec::<String>::new());
    }

    #[tokio::test]
    async fn session_move_main_requires_explicit_unfile() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, agents, store) = setup().await;
        let s1 = new_chat(&agents, &store, "Project Chat", Some("Alpha")).await;

        // Main without unfile -> refused.
        let err = move_sessions(
            &agents,
            &store,
            SessionMoveArgs {
                sessions: vec![s1.to_string()],
                space: Some("Main".into()),
                project: None,
                unfile: false,
            },
        )
        .await
        .unwrap_err();
        assert!(err.contains("unfile=true"), "{err}");
        assert_eq!(
            store.session(s1).await.unwrap().unwrap().project.as_deref(),
            Some("Alpha")
        );

        // Main with unfile=true -> project removed.
        let res = move_sessions(
            &agents,
            &store,
            SessionMoveArgs {
                sessions: vec![s1.to_string()],
                space: Some("Main".into()),
                project: None,
                unfile: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(res.target_project, None);
        assert_eq!(res.target_space.as_deref(), Some("Main"));
        assert_eq!(res.moved.len(), 1);
        assert_eq!(res.moved[0].old_project.as_deref(), Some("Alpha"));
        assert_eq!(res.moved[0].new_project, None);
        assert_eq!(store.session(s1).await.unwrap().unwrap().project, None);
    }

    #[tokio::test]
    async fn session_move_resolves_utf8_space_and_project_and_rejects_ambiguous_name() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, agents, store) = setup().await;
        store
            .create_workspace(
                "ws-utf8",
                "4aDay ✓ café",
                &["4aDay ✓ café".into()],
                None,
                None,
                None,
                1,
            )
            .await
            .unwrap();
        store
            .create_workspace("ws-dup-1", "Dup", &["P1".into()], None, None, None, 2)
            .await
            .unwrap();
        store
            .create_workspace("ws-dup-2", "dup", &["P2".into()], None, None, None, 3)
            .await
            .unwrap();

        let s1 = new_chat(&agents, &store, "Espresso notes", None).await;

        // Unicode case-insensitive match on Space name.
        let res = move_sessions(
            &agents,
            &store,
            SessionMoveArgs {
                sessions: vec![s1.to_string()],
                space: Some("4ADAY ✓ CAFÉ".into()),
                project: None,
                unfile: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(res.moved.len(), 1);
        assert_eq!(res.moved[0].new_project.as_deref(), Some("4aDay ✓ café"));
        assert_eq!(res.target_space.as_deref(), Some("4aDay ✓ café"));

        // Ambiguous name lists both matching Spaces and their ids.
        let err = move_sessions(
            &agents,
            &store,
            SessionMoveArgs {
                sessions: vec![s1.to_string()],
                space: Some("DUP".into()),
                project: None,
                unfile: false,
            },
        )
        .await
        .unwrap_err();
        assert!(err.contains("ambiguous"), "{err}");
        assert!(err.contains("ws-dup-1"), "{err}");
        assert!(err.contains("ws-dup-2"), "{err}");
    }

    #[tokio::test]
    async fn session_read_and_search_show_project_and_active_spaces() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, agents, store) = setup().await;
        store
            .create_workspace(
                "ws-a",
                "Work",
                &["4aDay ✓ café".into()],
                None,
                None,
                Some("a"),
                1,
            )
            .await
            .unwrap();
        store
            .create_workspace(
                "ws-b",
                "Focus",
                &["4aDay ✓ café".into()],
                None,
                None,
                Some("b"),
                2,
            )
            .await
            .unwrap();
        store
            .create_workspace(
                "ws-archived",
                "Archived Lens",
                &["4aDay ✓ café".into()],
                None,
                None,
                Some("c"),
                3,
            )
            .await
            .unwrap();
        store.archive_workspace("ws-archived").await.unwrap();

        let s1 = new_chat(&agents, &store, "Launch checklist", Some("4aDay ✓ café")).await;
        let caller = new_chat(&agents, &store, "Caller", None).await;

        // session_read includes project and active Spaces (Main & archived Space omitted).
        let read = agents
            .ask(ReadSession {
                session: s1,
                caller,
            })
            .await
            .unwrap();
        assert_eq!(read.summary.project.as_deref(), Some("4aDay ✓ café"));
        assert_eq!(read.spaces, vec!["Work", "Focus"]);
        let rendered = crate::session_read::render(&read, None, false, false);
        let first_line = rendered.lines().next().unwrap();
        assert!(first_line.contains("4aDay ✓ café"), "{first_line}");
        assert!(first_line.contains("spaces: Work, Focus"), "{first_line}");
        assert!(!first_line.contains("Main"), "{first_line}");
        assert!(!first_line.contains("Archived Lens"), "{first_line}");

        // search Index::build + search_scoped populate project and active Spaces.
        let idx = Index::build(&store).await.unwrap();
        let hits = idx.search("Launch checklist", 10);
        let hit = hits.iter().find(|h| h.session == s1).unwrap();
        assert_eq!(hit.project.as_deref(), Some("4aDay ✓ café"));
        assert_eq!(hit.spaces, vec!["Work", "Focus"]);

        // Cache::page_scoped refreshes spaces dynamically even after index build.
        let cache = std::sync::Arc::new(Cache::default());
        let _ = cache
            .page_scoped(
                &store,
                "Launch".into(),
                Some(10),
                ::search::SearchScope::default(),
            )
            .await
            .unwrap();
        // Wait for async build to complete.
        let mut page = None;
        for _ in 0..50 {
            let p = cache
                .page_scoped(
                    &store,
                    "Launch".into(),
                    Some(10),
                    ::search::SearchScope::default(),
                )
                .await
                .unwrap();
            if p.state == ::search::PageState::Ready {
                page = Some(p);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let page = page.expect("search page ready");
        let cached_hit = page.hits.iter().find(|h| h.session == s1).unwrap();
        assert_eq!(cached_hit.project.as_deref(), Some("4aDay ✓ café"));
        assert_eq!(cached_hit.spaces, vec!["Work", "Focus"]);
    }
}
