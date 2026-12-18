//! Artifact/app grouping, transcript cards and asynchronous source-file effects.
use super::*;
use crate::model::{
    Entry, Grouped, grouped_first, grouped_step, markdown_rows, output_markdown, project_heading,
    project_order, result_line, short,
};
use agent::{HistoryEntry, SessionSummary};
use rpc_compose::api::clients::{AgentSessionsApiClient, ArtifactArtifactsApiClient};
use std::{collections::HashMap, path::PathBuf};

/// Owner-local artifact card, including async expansion state.
pub struct Card {
    /// Authoritative artifact receipt joined to this call.
    pub artifact: artifact::Artifact,
    /// Current expanded file/source or failed raw tool result.
    pub expanded: Option<Box<markdown::Text>>,
    opening: bool,
    read_epoch: u64,
}
/// Grouped artifact/app picker.
pub struct Picker {
    /// Effective project, session and name/version rows.
    pub items: Vec<Grouped<artifact::Artifact>>,
    /// Highlighted row.
    pub cursor: usize,
    /// This picker lists only app sources.
    pub apps: bool,
}
/// Artifact capability and per-transcript projections.
#[derive(Default)]
pub(crate) struct ArtifactsApps {
    /// The boot-time app plugin capability; sources stay readable when false.
    pub enabled: bool,
    /// Joined cards keyed by stable call identity.
    pub cards: HashMap<String, Card>,
    /// Streamed argument summaries keyed by pending call identity.
    pub progress: HashMap<String, Progress>,
    /// Current grouped picker, separate from core modal state.
    pub menu: Option<Picker>,
    /// Fullscreen hydration/grouping read due on the next tick.
    pub refresh: bool,
    /// Replaced transcripts cannot accept old hydration/body replies.
    pub generation: u64,
}
/// Existing owner operation, retained as typed effect metadata for bindings.
#[derive(Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "Requests move into an already boxed effect; do not double-box artifacts."
)]
pub(crate) enum Request {
    /// List the selected tree; optionally open a filtered picker.
    ListArtifacts {
        session: SessionId,
        pick: bool,
        apps: bool,
    },
    /// Export a blob for its authorized private/durable owner.
    ExportArtifact {
        id: String,
        name: String,
        session: Option<SessionId>,
    },
    /// Open a harness-local path through the detached OS handler.
    OpenPath(PathBuf),
    /// Read inline source bytes off the UI thread.
    Read {
        artifact: artifact::Artifact,
        call: Option<String>,
        generation: u64,
        epoch: u64,
    },
}
/// Typed artifact completion or borrowed-core projection.
pub(crate) enum Msg {
    /// Live authoritative receipt.
    Shown(artifact::ArtifactShown),
    /// Owner list and grouping metadata; the transcript generation fences hydration.
    Listed {
        session: SessionId,
        generation: u64,
        pick: bool,
        apps: bool,
        result: Result<(Vec<artifact::Artifact>, Vec<SessionSummary>), String>,
    },
    /// File/sidecar bytes, including inline read errors rather than generic command failure.
    Body {
        artifact: artifact::Artifact,
        call: Option<String>,
        generation: u64,
        epoch: u64,
        bytes: Result<Vec<u8>, String>,
    },
    /// Open/export completion; only exports return a display line.
    Done(Result<Option<String>, String>),
    /// Latest arguments of a current pending core call.
    Progress(String, Progress),
    /// A core tool start/result replaces its pending-argument summary.
    Settled(String),
    /// Reconcile an open picker's project grouping.
    Metadata,
}
impl ArtifactsApps {
    /// Construct the owner from the boot-time capability, before registration.
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }
    fn request(&self, request: Request, cx: &mut Cx<'_, '_, Msg>) {
        let generation = self.generation;
        cx.spawn_request(Lane::Concurrent, request, move |api, request| async move {
            match request {
                Request::ListArtifacts {
                    session,
                    pick,
                    apps,
                } => {
                    let result = async {
                        let mut items = api
                            .list_artifacts(Some(session), Some(true), None, None, None)
                            .await
                            .map_err(crate::reason)?;
                        if apps {
                            items.retain(|a| a.kind == artifact::Kind::App);
                        }
                        let sessions = if pick && !items.is_empty() {
                            api.list_sessions().await.map_err(crate::reason)?
                        } else {
                            Vec::new()
                        };
                        Ok((items, sessions))
                    }
                    .await;
                    Msg::Listed {
                        session,
                        generation,
                        pick,
                        apps,
                        result,
                    }
                }
                Request::ExportArtifact { id, name, session } => {
                    Msg::Done(export_artifact(&api, id, name, session).await.map(Some))
                }
                Request::OpenPath(path) => Msg::Done(open_path(&path).map(|_| None)),
                Request::Read {
                    artifact,
                    call,
                    generation,
                    epoch,
                } => {
                    let bytes = match artifact_read_path(&artifact) {
                        Some(path) => tokio::fs::read(path).await.map_err(|e| e.to_string()),
                        None => Ok(Vec::new()),
                    };
                    Msg::Body {
                        artifact,
                        call,
                        generation,
                        epoch,
                        bytes,
                    }
                }
            }
        });
    }
    fn attach(&mut self, artifact: artifact::Artifact, core: &CoreView<'_>) {
        if !core.entries.iter().any(
            |entry| matches!(entry, Entry::Tool { call_id, .. } if *call_id == artifact.call_id),
        ) {
            return;
        }
        match self.cards.get_mut(&artifact.call_id) {
            Some(card) => card.artifact = artifact,
            None => {
                self.cards.insert(
                    artifact.call_id.clone(),
                    Card {
                        artifact,
                        expanded: None,
                        opening: false,
                        read_epoch: 0,
                    },
                );
            }
        }
    }
    /// The newest joined artifact in the current exchange, for the existing open shortcut.
    #[cfg(test)]
    pub fn artifact_path<'a>(&'a self, entries: &[Entry]) -> Option<&'a std::path::Path> {
        entries
            .iter()
            .rev()
            .take_while(|entry| !matches!(entry, Entry::User { .. }))
            .find_map(|entry| {
                entry
                    .key()
                    .and_then(|key| self.cards.get(key))
                    .map(|card| card.artifact.path.as_path())
            })
    }
    fn owner(core: &CoreView<'_>, sessions: &[SessionSummary], id: SessionId) -> Option<Owner> {
        if let Some(session) = sessions.iter().find(|session| session.id == id) {
            return Some(Owner {
                project: session.project.clone(),
                label: format!(
                    "{}  {}",
                    short(id),
                    session.title.chars().take(40).collect::<String>()
                ),
            });
        }
        if core.session == Some(id) {
            return Some(Owner {
                project: core.project.map(str::to_owned),
                label: format!(
                    "{}  {}",
                    short(id),
                    core.session_name.unwrap_or("this session")
                ),
            });
        }
        core.members.member(id).map(|member| Owner {
            project: member.project.or(core.project).map(str::to_owned),
            label: format!("{}  {}", short(id), member.name),
        })
    }
    fn fence(cx: &mut Cx<'_, '_, Msg>) {
        if cx.core.reasoning {
            cx.plain(Plain::Text("\x1b[0m\n".into()));
        }
    }
}
impl Component for ArtifactsApps {
    type Msg = Msg;
    fn declaration(&self) -> Declaration {
        Declaration {
            id: "artifacts-apps",
            bindings: &[],
            slash: &[
                (
                    "/artifacts",
                    "",
                    "files the agent showed (picker: ⏎ opens, s shows inline, e exports to ~/Downloads)",
                ),
                (
                    "/apps",
                    "",
                    "interactive apps the agent built, run on desktop/web (picker: ⏎ opens, s shows source, e exports to ~/Downloads)",
                ),
            ],
            interests: &[
                Interest {
                    topic: "artifact.shown",
                    version: 1,
                    variants: &["ArtifactShown"],
                },
                Interest {
                    topic: "agent.events",
                    version: 1,
                    variants: &[
                        "ToolCallProgress",
                        "ToolCallStarted",
                        "ToolCallFinished",
                        "SessionMetadataChanged",
                    ],
                },
            ],
        }
    }
    fn slash_visible(&self, name: &str) -> bool {
        name != "/apps" || self.enabled
    }
    fn decode(&self, event: &TopicEvent, core: &CoreView<'_>) -> Option<Msg> {
        if ((event.topic() == Some("artifact.shown") && event.version() == Some(1))
            || event.topic().is_none())
            && event.event()["type"] == "ArtifactShown"
        {
            return serde::Deserialize::deserialize(event.event())
                .ok()
                .map(Msg::Shown);
        }
        match core.agent? {
            agent::AgentEvent::SessionMetadataChanged { .. } => Some(Msg::Metadata),
            agent::AgentEvent::ToolCallProgress { session, call_id, args, .. } if core.session == Some(*session) && core.entries.iter().any(|entry| matches!(entry, Entry::Pending { call_id: current, .. } if current == call_id)) => Some(Msg::Progress(call_id.clone(), Progress { show: surface::partial_show(args), bytes: args.len() })),
            agent::AgentEvent::ToolCallStarted { session, call_id, .. } | agent::AgentEvent::ToolCallFinished { session, call_id, .. } if core.session == Some(*session) => Some(Msg::Settled(call_id.clone())),
            _ => None,
        }
    }
    fn update(&mut self, input: Input<'_, Msg>, cx: &mut Cx<'_, '_, Msg>) {
        match input {
            Input::Slash { name: "/apps", .. } if !self.enabled => cx.core(CoreAction::Notice("apps are off (app.enabled); /artifacts lists their sources".into())),
            Input::Slash { name, .. } => match cx.core.session {
                None => cx.core(CoreAction::Notice("no session".into())),
                Some(session) => self.request(Request::ListArtifacts { session, pick: true, apps: name == "/apps" }, cx),
            },
            Input::Message(Msg::Shown(event)) => {
                Self::fence(cx);
                let a = &event.artifact;
                let line = match (a.kind, &a.preview) {
                    (artifact::Kind::App, _) => format!("[app: {} · {APP_WHERE} → source {}]", a.name, a.path.display()),
                    (artifact::Kind::Model | artifact::Kind::Scene, Some(preview)) => format!("[artifact: {} · {} → {} (preview: {})]", a.name, artifact_size(a), a.path.display(), preview.display()),
                    _ => format!("[artifact: {} → {}]", a.name, a.path.display()),
                };
                cx.plain(Plain::Line(line));
                if cx.core.session == Some(event.session) { self.attach(event.artifact, cx.core); }
            }
            Input::Message(Msg::Listed { session, generation, pick, apps, result }) => match result {
                Err(error) => cx.error(error),
                Ok((items, sessions)) => {
                    Self::fence(cx);
                    if items.is_empty() { cx.plain(Plain::Line(if apps { "no apps" } else { "no artifacts" }.into())); }
                    else { for item in &items { cx.plain(Plain::Line(artifact_row(item))); } }
                    if generation != self.generation || cx.core.session != Some(session) { return; }
                    if !pick { for item in items { self.attach(item, cx.core); } }
                    else if items.is_empty() { cx.core(CoreAction::Notice(if apps { "no apps" } else { "no artifacts" }.into())); }
                    else {
                        let items = artifact_rows(items, |id| Self::owner(cx.core, &sessions, id));
                        let cursor = self.menu.as_ref().map_or_else(|| grouped_first(&items), |menu| menu.cursor);
                        self.menu = Some(Picker { items, cursor, apps }); cx.focus(FocusClass::Modal);
                    }
                }
            },
            Input::Message(Msg::Body { artifact, call, generation, epoch, bytes }) => {
                if generation != self.generation { return; }
                if let Some(call) = call {
                    if let Some(card) = self.cards.get_mut(&call) && card.read_epoch == epoch && card.opening && card.artifact.id == artifact.id {
                        card.expanded = Some(Box::new(artifact_text(&artifact, bytes.as_deref().map_err(String::as_str), &cx.core.markdown_options()))); card.opening = false;
                    }
                } else {
                    let text = artifact_text(&artifact, bytes.as_deref().map_err(String::as_str), &cx.core.markdown_options());
                    cx.core(CoreAction::AppendCard(TranscriptCard { entry_key: None, group: "artifacts-inline", key: uuid::Uuid::new_v4(), glyph: "▣", color: crate::ui::TOOL, title: artifact.name, body: text, expanded: true, plain: false }));
                }
            }
            Input::Message(Msg::Done(result)) => match result {
                Ok(Some(text)) => { Self::fence(cx); cx.plain(Plain::Line(text.clone())); cx.core(CoreAction::Notice(text)); }
                Ok(None) => {}, Err(error) => cx.error(error),
            },
            Input::Message(Msg::Progress(call, progress)) => { self.progress.insert(call, progress); }
            Input::Message(Msg::Settled(call)) => { self.progress.remove(&call); }
            Input::Message(Msg::Metadata) => self.refresh |= self.menu.is_some(),
            Input::Lifecycle(Lifecycle::SessionReset | Lifecycle::TranscriptReplaced) => { self.generation = self.generation.wrapping_add(1); self.cards.clear(); self.progress.clear(); self.refresh = false; if matches!(input, Input::Lifecycle(Lifecycle::SessionReset)) { self.menu = None; } }
            Input::Lifecycle(Lifecycle::FocusLost) => self.menu = None,
            Input::Lifecycle(Lifecycle::History(loaded)) => self.refresh |= loaded.history.iter().any(|entry| matches!(entry, HistoryEntry::Tool { name, .. } if matches!(name.as_str(), "show" | "app" | "model_eval" | "model_render" | "model_export" | "scene3d_build"))),
            Input::Lifecycle(Lifecycle::Resync) => self.refresh = cx.core.session.is_some(),
            Input::Tick { .. } if std::mem::take(&mut self.refresh) => {
                if cx.core.interactive && let Some(session) = cx.core.session { self.request(Request::ListArtifacts { session, pick: self.menu.is_some(), apps: self.menu.as_ref().is_some_and(|menu| menu.apps) }, cx); }
            }
            Input::EntryAction { key, operation } if self.cards.contains_key(key) => {
                match operation {
                    EntryOperation::Open => self.request(Request::OpenPath(artifact_open_path(&self.cards[key].artifact)), cx),
                    EntryOperation::Toggle => {
                        let result = cx.core.entries.iter().find_map(|entry| match entry { Entry::Tool { call_id, result: Some(result), .. } if call_id == key => Some(result), _ => None });
                        let Some((output, error)) = result else { return };
                        let card = self.cards.get_mut(key).unwrap(); card.read_epoch = card.read_epoch.wrapping_add(1);
                        let request = if card.expanded.take().is_some() || card.opening { card.opening = false; None }
                        else if *error { card.expanded = Some(Box::new(markdown::Text::complete(&output_markdown(output)))); None }
                        else { card.opening = true; Some(Request::Read { artifact: card.artifact.clone(), call: Some(key.to_owned()), generation: self.generation, epoch: card.read_epoch }) };
                        if let Some(request) = request { self.request(request, cx); }
                    }
                }
                cx.consume_key();
            }
            Input::Key(key) if self.menu.is_some() => {
                let menu = self.menu.as_mut().unwrap();
                match key.code {
                    KeyCode::Up => menu.cursor = grouped_step(&menu.items, menu.cursor, -1),
                    KeyCode::Down => menu.cursor = grouped_step(&menu.items, menu.cursor, 1),
                    KeyCode::Esc => { self.menu = None; cx.close(); }
                    KeyCode::Enter | KeyCode::Char('e' | 's') => {
                        let picked = menu.items.get(menu.cursor).and_then(Grouped::item).cloned(); self.menu = None; cx.close();
                        if let Some(a) = picked { let request = match key.code {
                            KeyCode::Enter => Request::OpenPath(artifact_open_path(&a)),
                            KeyCode::Char('e') => Request::ExportArtifact { id: a.id, name: a.name, session: cx.core.private_member(a.session).then_some(a.session) },
                            _ => Request::Read { artifact: a, call: None, generation: self.generation, epoch: 0 },
                        }; self.request(request, cx); }
                    }
                    _ => {}
                }
                cx.consume_key();
            }
            _ => {}
        }
    }
    fn entry_openable(&self, key: &str) -> bool {
        self.cards.contains_key(key)
    }
    fn entry_height(&self, key: &str, width: usize) -> Option<usize> {
        let card = self.cards.get(key)?;
        Some(
            6 + usize::from(card.artifact.title != card.artifact.name)
                + card
                    .expanded
                    .as_ref()
                    .map_or(0, |text| markdown_rows(text, width.saturating_sub(4))),
        )
    }
    fn wake(&self) -> Option<u64> {
        self.refresh.then_some(0)
    }
    fn view(&self, at: Surface<'_>, cx: &ViewCx<'_>) -> Option<View> {
        match at {
            Surface::EntrySummary { key } => {
                let progress = self.progress.get(key)?;
                let name = cx.core.entries.iter().find_map(|entry| match entry {
                    Entry::Pending { call_id, name, .. } if call_id == key => Some(name.as_str()),
                    _ => None,
                })?;
                Some(View::Text(progress_line(name, progress)))
            }
            Surface::Modal => {
                let menu = self.menu.as_ref()?;
                let title = if menu.apps {
                    format!(
                        "apps · {APP_WHERE}  ⏎ open  s show source  e export to ~/Downloads  esc close"
                    )
                } else {
                    "artifacts  ⏎ open  s show inline  e export to ~/Downloads  esc close".into()
                };
                let rows: Vec<String> = menu
                    .items
                    .iter()
                    .map(|row| match row {
                        Grouped::Heading(heading) => heading.clone(),
                        Grouped::Item(a) => format!("    {}", artifact_row(a)),
                    })
                    .collect();
                Some(View::IntrinsicElement {
                    rows: rows.len().min(10) + 3,
                    replace: true,
                    element: crate::ui::menu_view(
                        title,
                        rows,
                        menu.cursor,
                        cx.width as u16,
                        cx.height as u16,
                        false,
                    ),
                })
            }
            Surface::Entry { key, .. } => {
                use iocraft::prelude::{View as BoxView, *};
                let card = self.cards.get(key)?;
                let a = &card.artifact;
                let expanded = &card.expanded;
                let result = cx.core.entries.iter().find_map(|entry| match entry {
                    Entry::Tool {
                        call_id, result, ..
                    } if call_id == key => Some(result),
                    _ => None,
                })?;
                let header = artifact_card_header(a, result.as_ref());
                let error = match result {
                    Some((output, true)) => Some(format!("✗ {}", result_line(output))),
                    _ => None,
                };
                let hint = if expanded.is_some() || card.opening {
                    "ctrl+o collapses"
                } else {
                    "o open · ctrl+o"
                };
                let path = a.path.display().to_string();
                let link = vec![
                    MixedTextContent::new(&path)
                        .color(crate::ui::SAND)
                        .decoration(TextDecoration::Underline)
                        .hyperlink(format!("file://{path}")),
                    MixedTextContent::new(format!("   {hint}")).color(crate::ui::SAND),
                ];
                Some(super::View::Element { rows: self.entry_height(key, cx.width).unwrap(), replace: true, element: element! {
                    BoxView(flex_direction: FlexDirection::Column, border_style: BorderStyle::Round, border_color: crate::ui::TOOL, padding_left: 1, padding_right: 1, margin_top: 1, margin_bottom: 1) {
                        Text(content: header, color: crate::ui::TOOL, weight: Weight::Bold)
                        #((a.title != a.name).then(|| element!(Text(content: a.title.clone(), wrap: TextWrap::Wrap))))
                        #(error.map(|error| element!(Text(content: error, color: crate::ui::CARNELIAN, wrap: TextWrap::Wrap))))
                        MixedText(contents: link, wrap: TextWrap::Wrap)
                        #(expanded.as_ref().map(|text| element!(BoxView(flex_direction: FlexDirection::Column, margin_top: 1) { #(text.view().lines().map(crate::ui::line)) })))
                    }
                }.into_any() })
            }
            _ => None,
        }
    }
}

/// A `Pending` call's streamed arguments so far.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    /// For `show`: the file and whether `content` is being written.
    pub show: Option<surface::PartialShow>,
    /// Cumulative argument bytes.
    pub bytes: usize,
}

/// The spinner row of a `Pending` call with progress: `writing report.pdf… 3.2 KB`
/// when `show` carries `content`, `showing report.pdf…` when it names a path,
/// `building <name>… 3.2 KB` for `app` (its `name` streams first),
/// `preparing <tool>… 3.2 KB` for every other tool.
pub fn progress_line(tool: &str, p: &Progress) -> String {
    let size = platform::fmt::bytes(p.bytes as u64);
    match (tool, &p.show) {
        ("show", Some(s)) => match (&s.name, s.writing) {
            (Some(n), true) => format!("writing {n}… {size}"),
            (Some(n), false) => format!("showing {n}…"),
            (None, true) => format!("writing… {size}"),
            (None, false) => "preparing show…".to_owned(),
        },
        ("app", Some(s)) => match &s.name {
            Some(n) => format!("building {n}… {size}"),
            None => format!("building app… {size}"),
        },
        _ => format!("preparing {tool}… {size}"),
    }
}

/// What `/artifacts` knows about an owner: its effective project and a label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    /// Effective project of the owner's root.
    pub project: Option<String>,
    /// Heading text: `short-id  title`, a peer name, or `Unavailable session`.
    pub label: String,
}

/// `/artifacts` rows grouped effective project → session → name/version
/// (51 §3). `owner` resolves an artifact's session; `None` is a missing
/// durable owner, shown as `Unavailable session` under Ungrouped.
pub fn artifact_rows(
    items: Vec<artifact::Artifact>,
    owner: impl Fn(SessionId) -> Option<Owner>,
) -> Vec<Grouped<artifact::Artifact>> {
    // Sessions in first-seen order (the list is newest first), each with its rows.
    let mut sessions: Vec<(SessionId, Owner, Vec<artifact::Artifact>)> = Vec::new();
    for a in items {
        match sessions.iter_mut().find(|(s, ..)| *s == a.session) {
            Some((_, _, rows)) => rows.push(a),
            None => {
                let o = owner(a.session).unwrap_or(Owner {
                    project: None,
                    label: "Unavailable session".to_owned(),
                });
                sessions.push((a.session, o, vec![a]));
            }
        }
    }
    for (_, _, rows) in &mut sessions {
        rows.sort_by(|a, b| a.name.cmp(&b.name).then(a.version.cmp(&b.version)));
    }
    let order = project_order(sessions.iter().map(|(_, o, _)| o.project.as_deref()));
    let mut out = Vec::new();
    for project in order {
        out.push(Grouped::Heading(project_heading(project)));
        for (_, o, rows) in sessions
            .iter()
            .filter(|(_, o, _)| o.project.as_deref() == project)
        {
            out.push(Grouped::Heading(format!("  {}", o.label)));
            out.extend(rows.iter().cloned().map(Grouped::Item));
        }
    }
    out
}

/// Where an app runs; the TUI only reads its source (46 §8.2).
pub const APP_WHERE: &str = "interactive on desktop/web";
/// Rows an inline artifact body shows at most (35 §6.1).
const INLINE_LINES: usize = 200;
/// Rows of a CSV artifact shown inline.
const CSV_ROWS: usize = 20;

/// The kind-specific size of an artifact card header (35 §6.1): pages for a
/// compiled PDF, bytes otherwise. Drawn every frame, so nothing here touches
/// the file; the line count shows in the expanded body.
pub fn artifact_size(a: &artifact::Artifact) -> String {
    match (a.kind, a.pages) {
        (artifact::Kind::Pdf, Some(p)) => format!("{p} pages · {}", platform::fmt::bytes(a.bytes)),
        _ => platform::fmt::bytes(a.bytes),
    }
}

/// One `/artifacts` row: `▣ name · kind · size · vN · 2m ago`.
pub fn artifact_row(a: &artifact::Artifact) -> String {
    let age = chrono::DateTime::from_timestamp(a.created_at, 0)
        .map(|t| chrono::Utc::now().signed_duration_since(t))
        .map_or_else(String::new, |d| {
            let secs = d.num_seconds().max(0);
            match secs {
                s if s < 60 => format!("{s}s ago"),
                s if s < 3600 => format!("{}m ago", s / 60),
                s if s < 86400 => format!("{}h ago", s / 3600),
                s => format!("{}d ago", s / 86400),
            }
        });
    format!(
        "▣ {} · {} · {} · v{} · {age}",
        a.name,
        a.kind.as_str(),
        platform::fmt::bytes(a.bytes),
        a.version
    )
}

/// The first [`INLINE_LINES`] lines of `s` and how many were cut.
fn cap_lines(s: &str) -> (String, usize) {
    let total = s.lines().count();
    if total <= INLINE_LINES {
        return (s.trim_end().to_owned(), 0);
    }
    let kept: Vec<&str> = s.lines().take(INLINE_LINES).collect();
    (kept.join("\n"), total - INLINE_LINES)
}

/// `body` in a code fence tagged `lang`; the fence grows past any backtick run inside.
fn fenced(lang: &str, body: &str) -> String {
    let longest = body
        .lines()
        .map(|l| l.chars().take_while(|c| *c == '`').count())
        .max()
        .unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{lang}\n{body}\n{fence}")
}

/// A CSV cell as a markdown table cell: pipes escaped, newlines flattened.
fn md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\n', '\r'], " ")
}

/// Build the one-line card header for an artifact (35 §6.1, 236 §7.3–§7.4).
pub(crate) fn artifact_card_header(
    a: &artifact::Artifact,
    result: Option<&(String, bool)>,
) -> String {
    let mut header = format!("▣ {}", a.name);
    if a.version > 1 {
        header.push_str(&format!(" · v{}", a.version));
    }
    if let Some((output, false)) = result {
        let segs = || {
            output
                .split(" · ")
                .map(|part| part.trim_end_matches(')').trim())
        };
        match a.kind {
            artifact::Kind::Archive => {
                if let Some(files) = segs().find(|part| part.ends_with(" files")) {
                    header.push_str(&format!(" · {files}"));
                }
            }
            artifact::Kind::Model => {
                if let Some(parts) =
                    segs().find(|part| part.ends_with(" part") || part.ends_with(" parts"))
                {
                    header.push_str(&format!(" · {parts}"));
                }
                if let Some(faces) = segs().find(|part| part.ends_with(" faces")) {
                    header.push_str(&format!(" · {faces}"));
                }
            }
            artifact::Kind::Scene => {
                if let Some(layers) = segs().find(|part| {
                    part.ends_with(" layer")
                        || part.ends_with(" layers")
                        || part.contains(" layer (")
                        || part.contains(" layers (")
                }) {
                    let count = layers.split(" (").next().unwrap_or(layers);
                    header.push_str(&format!(" · {count}"));
                }
            }
            _ => {}
        }
    }
    header.push_str(&format!(" · {}", artifact_size(a)));
    if matches!(a.kind, artifact::Kind::Model | artifact::Kind::Scene) && a.preview.is_some() {
        header.push_str(" · preview: artifact");
    }
    if a.kind == artifact::Kind::App {
        header.push_str(&format!(" · {APP_WHERE}"));
    }
    header
}

/// The path opened by `o` / Enter on an artifact (236 §7.3, §13 P5): for 3D models
/// and scenes, opens the rendered preview PNG sidecar when present so the OS viewer
/// shows the picture rather than raw binary/JSON; otherwise opens the artifact blob.
pub(crate) fn artifact_open_path(a: &artifact::Artifact) -> std::path::PathBuf {
    match a.kind {
        artifact::Kind::Model | artifact::Kind::Scene => {
            a.preview.clone().unwrap_or_else(|| a.path.clone())
        }
        _ => a.path.clone(),
    }
}

/// The file an expanded card reads (35 §6.1, 236 §7.4): the blob for text-like kinds
/// and `.scene3d` specs, the preview sidecar for 3D models, the listing sidecar for
/// an archive, nothing for pictures and downloads.
pub(crate) fn artifact_read_path(a: &artifact::Artifact) -> Option<std::path::PathBuf> {
    use artifact::Kind;
    match a.kind {
        Kind::Markdown
        | Kind::Text
        | Kind::Html
        | Kind::Csv
        | Kind::App
        | Kind::Mermaid
        | Kind::Scene
        | Kind::Typst => Some(a.path.clone()),
        Kind::Archive => Some(artifact::archive::sidecar(&a.path)),
        Kind::WebArchive => Some(a.path.clone()),
        Kind::Model => a.preview.clone(),
        Kind::Image | Kind::Video | Kind::Audio | Kind::Svg | Kind::Pdf | Kind::File => None,
    }
}

/// Rows of an expanded archive card.
const ARCHIVE_ROWS: usize = 50;

/// Render bytes read by the owner effect (also used by search previews).
/// `Err` is why the file could not be read.
pub(crate) fn artifact_text(
    a: &artifact::Artifact,
    bytes: Result<&[u8], &str>,
    opts: &markdown::Options,
) -> markdown::Text {
    use artifact::Kind;
    let ext = a.path.extension().map_or("", |e| e.to_str().unwrap_or(""));
    let path = a.path.display().to_string();
    let unreadable = |e: &dyn std::fmt::Display| format!("cannot read {path}: {e}");
    let md = match a.kind {
        Kind::Markdown | Kind::Text | Kind::Html | Kind::App | Kind::Typst => match bytes {
            Err(e) => unreadable(&e),
            Ok(b) => {
                let s = String::from_utf8_lossy(b);
                let (body, cut) = cap_lines(&s);
                let text = match a.kind {
                    Kind::Markdown => body,
                    Kind::App => format!("[app] {APP_WHERE} · source:\n\n{}", fenced(ext, &body)),
                    _ => fenced(ext, &body),
                };
                match cut {
                    0 => text,
                    n => format!("{text}\n\n… (+{n} lines, o opens)"),
                }
            }
        },
        Kind::Csv => match bytes
            .map_err(str::to_owned)
            .and_then(|b| artifact::kind::csv_table(b, ext == "tsv", CSV_ROWS))
        {
            Err(e) => unreadable(&e),
            Ok((header, rows, total)) => {
                let cols = header.len().max(1);
                let row = |cells: &[String]| {
                    let mut line = String::from("|");
                    for i in 0..cols {
                        line.push(' ');
                        line.push_str(&cells.get(i).map_or_else(String::new, |c| md_cell(c)));
                        line.push_str(" |");
                    }
                    line
                };
                let mut out = row(&header);
                out.push('\n');
                out.push_str(&format!("|{}", " --- |".repeat(cols)));
                for r in &rows {
                    out.push('\n');
                    out.push_str(&row(r));
                }
                if total > rows.len() {
                    out.push_str(&format!("\n\n… (+{} rows)", total - rows.len()));
                }
                out
            }
        },
        // A `mermaid` fence: the assistant's fence hook draws it through
        // `surface::mermaid_lines`, the plain code block when that declines.
        Kind::Mermaid => match bytes {
            Err(e) => unreadable(&e),
            Ok(b) => fenced("mermaid", String::from_utf8_lossy(b).trim_end()),
        },
        Kind::Archive => match bytes.map_err(str::to_owned).and_then(|b| {
            serde_json::from_slice::<artifact::archive::ArchiveListing>(b)
                .map_err(|e| e.to_string())
        }) {
            Err(_) => format!(
                "{} · no listing (archive unreadable) · {path}",
                platform::fmt::bytes(a.bytes)
            ),
            Ok(l) => {
                let mut out = format!(
                    "{} files · {} unpacked · {} · {path}\n",
                    l.total_entries,
                    platform::fmt::bytes(l.total_size),
                    platform::fmt::bytes(a.bytes)
                );
                for e in l.entries.iter().take(ARCHIVE_ROWS) {
                    out.push_str(&format!(
                        "\n    {:>9}  {}",
                        if e.is_dir {
                            String::new()
                        } else {
                            platform::fmt::bytes(e.size)
                        },
                        e.path
                    ));
                }
                if l.total_entries > ARCHIVE_ROWS as u64 {
                    out.push_str(&format!(
                        "\n\n… (+{} entries, o opens)",
                        l.total_entries - ARCHIVE_ROWS as u64
                    ));
                }
                out
            }
        },
        Kind::WebArchive => match bytes
            .map_err(str::to_owned)
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).map_err(|e| e.to_string()))
        {
            Err(e) => unreadable(&e),
            Ok(v) => {
                let title = v["title"].as_str().unwrap_or(&a.title);
                let url = v["final_url"]
                    .as_str()
                    .or_else(|| v["url"].as_str())
                    .unwrap_or("");
                let excerpt = v["excerpt"].as_str().unwrap_or("");
                let mut fmts = Vec::new();
                if let Some(obj) = v["formats"].as_object() {
                    for (k, fv) in obj {
                        if let Some(st) = fv["status"].as_str()
                            && (st == "ok" || st == "partial")
                        {
                            fmts.push(k.as_str());
                        }
                    }
                }
                let mut out = format!("**{title}**\n{url}\nFormats: {}", fmts.join(", "));
                if !excerpt.is_empty() {
                    out.push_str("\n\n");
                    out.push_str(excerpt);
                }
                out
            }
        },
        Kind::Model => match &a.preview {
            Some(preview) => format!(
                "[3d model] {} · preview: {}",
                artifact_size(a),
                preview.display()
            ),
            None => format!("[3d model] {} · {path}", artifact_size(a)),
        },
        Kind::Scene => match bytes {
            Err(e) => unreadable(&e),
            Ok(b) => {
                let s = String::from_utf8_lossy(b);
                let layers = serde_json::from_slice::<serde_json::Value>(b)
                    .ok()
                    .and_then(|v| v.get("layers")?.as_array().map(Vec::len));
                let (body, cut) = cap_lines(&s);
                let preview_note = a
                    .preview
                    .as_ref()
                    .map(|p| format!(" · preview: {}", p.display()))
                    .unwrap_or_default();
                let mut out = match layers {
                    Some(n) => {
                        let noun = if n == 1 { "layer" } else { "layers" };
                        format!(
                            "▦ scene · {n} {noun}{preview_note}\n\n{}",
                            fenced("json", &body)
                        )
                    }
                    None if !preview_note.is_empty() => {
                        format!("▦ scene{preview_note}\n\n{}", fenced("json", &body))
                    }
                    None => fenced("json", &body),
                };
                if cut > 0 {
                    out.push_str(&format!("\n\n… (+{cut} lines, o opens)"));
                }
                out
            }
        },
        Kind::Image => format!("[image] {path}"),
        Kind::Video => format!("[video] {path}"),
        Kind::Audio => format!("[audio] {path}"),
        Kind::Svg => format!("[svg] {path}"),
        Kind::Pdf => format!("{} · {path}", artifact_size(a)),
        Kind::File => path.clone(),
    };
    let mut t = markdown::Text::with(opts.clone());
    t.push(&md);
    t.finish();
    t.reveal_all();
    t
}

/// Detached harness-local open operation, shared by artifact and search effects.
pub(crate) fn open_path(path: &std::path::Path) -> Result<(), String> {
    platform::open::open_path(path)
        .map_err(|error| format!("could not open {}: {error}", path.display()))
}
/// Existing export destination and display line, shared by artifact and search effects.
pub(crate) async fn export_artifact(
    api: &rpc::client::Engine,
    id: String,
    name: String,
    session: Option<runtime::SessionId>,
) -> Result<String, String> {
    use rpc_compose::api::clients::ArtifactArtifactsApiClient;
    let dest = std::env::home_dir()
        .ok_or_else(|| "no home directory".to_owned())?
        .join("Downloads")
        .join(name);
    let path = api
        .export_artifact(id, dest, session)
        .await
        .map_err(crate::reason)?;
    Ok(format!("exported → {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample_artifact(
        kind: artifact::Kind,
        name: &str,
        preview: Option<PathBuf>,
    ) -> artifact::Artifact {
        artifact::Artifact {
            id: "0123456789abcdef".into(),
            session: runtime::SessionId::new(),
            call_id: "c1".into(),
            name: name.into(),
            title: name.into(),
            kind,
            mime: artifact::kind::mime(kind, name),
            bytes: 36_700,
            version: 1,
            path: PathBuf::from(format!("/tmp/{name}")),
            source: None,
            preview,
            pages: None,
            origin: None,
            media: None,
            created_at: 0,
            rowid: None,
            project: None,
        }
    }

    #[test]
    fn model_and_scene_tui_card_and_read_path() {
        let preview = PathBuf::from("/tmp/0123456789abcdef.preview.png");
        let model = sample_artifact(artifact::Kind::Model, "flange.glb", Some(preview.clone()));
        assert_eq!(artifact_read_path(&model), Some(preview));
        let receipt = (
            "model_eval ok · flange.glb · 4 parts · 36.7 kB · 3.4 ms · preview attached".to_owned(),
            false,
        );
        let header = artifact_card_header(&model, Some(&receipt));
        assert!(header.contains("flange.glb"), "{header}");
        assert!(header.contains("4 parts"), "{header}");
        assert!(header.contains("36.7 kB"), "{header}");
        assert!(header.contains("preview: artifact"), "{header}");

        let scene = sample_artifact(artifact::Kind::Scene, "plot.scene3d", None);
        assert_eq!(
            artifact_read_path(&scene),
            Some(PathBuf::from("/tmp/plot.scene3d"))
        );
        assert_eq!(
            artifact_open_path(&scene),
            PathBuf::from("/tmp/plot.scene3d")
        );
    }

    #[test]
    fn scene_with_preview_shows_summary_line_and_opens_preview() {
        let preview = PathBuf::from("/tmp/scene123.preview.png");
        let scene = sample_artifact(artifact::Kind::Scene, "plot.scene3d", Some(preview.clone()));
        assert_eq!(
            artifact_read_path(&scene),
            Some(PathBuf::from("/tmp/plot.scene3d"))
        );
        assert_eq!(artifact_open_path(&scene), preview);

        let receipt = (
            "scene3d_build ok · plot.scene3d · 3 layers (points: 120) · 36.7 kB · 42 ms · preview attached".to_owned(),
            false,
        );
        let header = artifact_card_header(&scene, Some(&receipt));
        assert!(header.contains("plot.scene3d"), "{header}");
        assert!(header.contains("3 layers"), "{header}");
        assert!(header.contains("36.7 kB"), "{header}");
        assert!(header.contains("preview: artifact"), "{header}");

        let model = sample_artifact(artifact::Kind::Model, "flange.glb", Some(preview.clone()));
        assert_eq!(artifact_open_path(&model), preview);
    }
}
