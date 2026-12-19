//! Notebook Sources column, Source cards, Add Source menu, and `/sources/$id` reader.
//!
//! Ports `crates/desktop/ui/src/components/sources/*` and `routes/sources_.$id.tsx`.
//!
//! Owned by lane `viewer-sources`.

#![allow(dead_code)]

pub mod add_source_menu;
pub mod origin;
pub mod source_card;
pub mod source_page;
pub mod sources_column;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

use base64::Engine as _;
use rune::{Cx, El, TextEdit, Tx};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::rpc::ConnState;
use crate::status::{NoticeItem, NoticeKind, store as status_store};
use crate::wire;
use crate::wire::methods;
use crate::wire::types::{
    AgentSource, ContextEstimate, ContextLevel, CreateSessionOptions, InsightInstruction, ItemKind,
    MeetingSummary, Notebook, RpcComposeSource, SessionSummary, SourceAddArgs, SourceEvent,
    SourceStatus,
};

/// Active tab inside [`source_page::view`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SourceTab {
    #[default]
    Content,
    Insights,
    Details,
}

/// Modal dialog currently open from [`add_source_menu`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddDialogKind {
    Url,
    Meeting,
    Paste,
    Chat,
    Confluence,
    Jira,
}

/// Sources viewer & notebook sources column state (`State::viewers.sources`).
///
/// All frozen skeleton fields (`details`, `list_by_notebook`, `add_menu_open`, `url_draft`,
/// `text_title_draft`, `text_body_draft`, `adding`, `error`) are preserved verbatim for
/// cross-lane compatibility; the live wire payload (`AgentSource`) lives alongside them.
#[derive(Default)]
pub struct SourcesState {
    // ---- Frozen skeleton fields (kept verbatim; see notes/library/viewer-sources.md) ----
    pub details: BTreeMap<String, RpcComposeSource>,
    pub list_by_notebook: BTreeMap<String, Vec<RpcComposeSource>>,
    pub add_menu_open: bool,
    pub url_draft: String,
    pub text_title_draft: String,
    pub text_body_draft: String,
    pub adding: bool,
    pub error: Option<String>,

    // ---- Live wire data (`AgentSource`, markdown, context estimates) ----
    pub sources: BTreeMap<String, AgentSource>,
    pub sources_by_notebook: BTreeMap<String, Vec<AgentSource>>,
    pub notebook_loading: BTreeSet<String>,
    pub notebook_loaded: BTreeSet<String>,
    pub notebook_errors: BTreeMap<String, String>,

    pub source_loading: BTreeSet<String>,
    pub source_errors: BTreeMap<String, String>,
    pub refresh_inflight: BTreeSet<String>,

    pub markdown_by_source: BTreeMap<String, String>,
    pub markdown_versions: BTreeMap<String, u64>,
    pub markdown_loading: BTreeSet<String>,
    pub markdown_errors: BTreeMap<String, String>,

    /// Active chat session per notebook used for context-dial RPCs.
    pub notebook_session: BTreeMap<String, Option<String>>,
    /// Last `NotebookContextEstimate` per notebook.
    pub estimates: BTreeMap<String, ContextEstimate>,
    /// Device-remembered dial overrides per notebook -> item id (`lib/notebook-context.ts`).
    pub context_defaults: BTreeMap<String, BTreeMap<String, (ItemKind, ContextLevel)>>,

    // ---- Standalone `/sources/$id` UI state ----
    pub active_tab: BTreeMap<String, SourceTab>,
    /// Notebook id recorded when opening a source card from a notebook column (`?nb=`).
    pub return_notebook: BTreeMap<String, String>,
    /// Live notebooks containing each source (`useItemNotebooks`).
    pub item_notebooks: BTreeMap<String, Vec<Notebook>>,
    pub item_notebooks_loading: BTreeSet<String>,
    pub item_notebooks_pending: BTreeMap<String, (usize, Vec<Notebook>)>,

    /// Skills available in the Insights "Run ▾" menu (`InsightSkills`).
    pub insight_skills: Option<Vec<String>>,
    pub insight_skills_loading: bool,
    pub insight_skills_error: Option<String>,
    /// Source ids currently executing `InsightRun`.
    pub insight_running: BTreeSet<String>,
    /// `"{source_id}/{block_id}"` keys currently executing `InsightPromote`.
    pub insight_promoting: BTreeSet<String>,

    /// Source id whose destructive Delete confirmation dialog is currently open.
    pub delete_confirm_source: Option<String>,
    pub deleting: bool,

    // ---- AddSourceMenu dialog state ----
    /// Active Add dialog: `(notebook_id, kind)`.
    pub add_dialog: Option<(String, AddDialogKind)>,
    pub url_input: TextEdit,
    pub paste_title_input: TextEdit,
    pub paste_body_input: TextEdit,
    pub mcp_input: TextEdit,

    pub meetings: Option<Vec<MeetingSummary>>,
    pub meetings_loading: bool,
    pub sessions: Option<Vec<SessionSummary>>,
    pub sessions_loading: bool,
}

pub fn start(_s: &mut State) {}

/// Load a standalone source (`/sources/$id`): metadata, markdown, insight skills, and notebook membership.
pub fn ensure_loaded(s: &mut State, source_id: &str) {
    if rune::is_headless() || s.conn != ConnState::Open || source_id.is_empty() {
        return;
    }
    fetch_source(s, source_id);
    fetch_source_markdown(s, source_id);
    ensure_insight_skills(s);
    fetch_item_notebooks(s, source_id);
}

/// Load a notebook's Sources column (`SourceList`, active chat, and `NotebookContextEstimate`).
pub fn ensure_notebook_loaded(s: &mut State, notebook_id: &str) {
    if rune::is_headless() || s.conn != ConnState::Open || notebook_id.is_empty() {
        return;
    }
    if !s.viewers.sources.notebook_loading.contains(notebook_id)
        && !s.viewers.sources.notebook_loaded.contains(notebook_id)
    {
        fetch_notebook_sources(s, notebook_id);
    }
    if !s.viewers.sources.estimates.contains_key(notebook_id) {
        fetch_notebook_chats_and_estimate(s, notebook_id);
    }
}

/// Handle `Event::DocumentSources(SourceEvent)` updates in place and trigger reloads on state transitions.
pub fn on_event(s: &mut State, ev: &wire::Event, _tx: &mut Tx) {
    let wire::Event::DocumentSources(se) = ev else {
        return;
    };
    match se {
        SourceEvent::Changed { source, status } => {
            let status = *status;
            let clear_progress =
                matches!(status, SourceStatus::Completed | SourceStatus::Failed);
            if let Some(item) = s.viewers.sources.sources.get_mut(source) {
                item.status = status;
                if clear_progress {
                    item.progress = None;
                }
            }
            let mut affected_notebooks: Vec<String> = Vec::new();
            for (nb_id, list) in &mut s.viewers.sources.sources_by_notebook {
                let mut hit = false;
                for item in list.iter_mut() {
                    if item.doc.id == *source {
                        item.status = status;
                        if clear_progress {
                            item.progress = None;
                        }
                        hit = true;
                    }
                }
                if hit {
                    affected_notebooks.push(nb_id.clone());
                }
            }
            if !rune::is_headless() && s.conn == ConnState::Open {
                for nb_id in affected_notebooks {
                    fetch_notebook_sources(s, &nb_id);
                    fetch_context_estimate(s, &nb_id);
                }
                if s.viewers.sources.sources.contains_key(source)
                    || s.viewers.sources.markdown_by_source.contains_key(source)
                {
                    fetch_source(s, source);
                    if status == SourceStatus::Completed {
                        fetch_source_markdown(s, source);
                    }
                }
            }
        }
        SourceEvent::Progress { percent, source } => {
            if let Some(item) = s.viewers.sources.sources.get_mut(source) {
                item.status = SourceStatus::Running;
                item.progress = Some(*percent);
            }
            for list in s.viewers.sources.sources_by_notebook.values_mut() {
                for item in list.iter_mut() {
                    if item.doc.id == *source {
                        item.status = SourceStatus::Running;
                        item.progress = Some(*percent);
                    }
                }
            }
        }
    }
}

pub fn view_detail(s: &State, cx: &mut Cx<State>, source_id: &str, host: &ViewHost) -> El {
    source_page::view(s, cx, source_id, host)
}

/// Embedded sources column called by `viewers::notebooks::notebook_page`.
pub fn view_column(s: &State, cx: &mut Cx<State>, notebook_id: &str, host: &ViewHost) -> El {
    sources_column::view(s, cx, notebook_id, host)
}

// ---------------------------------------------------------------------------
// Internal & cross-module RPC actions
// ---------------------------------------------------------------------------

pub(crate) fn fetch_notebook_sources(s: &mut State, notebook_id: &str) {
    if rune::is_headless() || s.conn != ConnState::Open || notebook_id.is_empty() {
        return;
    }
    let nb = notebook_id.to_owned();
    s.viewers.sources.notebook_loading.insert(nb.clone());
    s.viewers.sources.notebook_errors.remove(&nb);
    s.rpc
        .call::<methods::SourceList>((Some(nb.clone()),), move |s, res, _tx| {
            s.viewers.sources.notebook_loading.remove(&nb);
            match res {
                Ok(list) => {
                    for src in &list {
                        s.viewers.sources.sources.insert(src.doc.id.clone(), src.clone());
                    }
                    s.viewers.sources.sources_by_notebook.insert(nb.clone(), list);
                    s.viewers.sources.notebook_loaded.insert(nb.clone());
                    s.viewers.sources.notebook_errors.remove(&nb);
                    s.viewers.sources.error = None;
                }
                Err(err) => {
                    let msg = err.to_string();
                    s.viewers.sources.notebook_errors.insert(nb, msg.clone());
                    s.viewers.sources.error = Some(msg);
                }
            }
        });
}

pub(crate) fn fetch_notebook_chats_and_estimate(s: &mut State, notebook_id: &str) {
    if rune::is_headless() || s.conn != ConnState::Open || notebook_id.is_empty() {
        return;
    }
    let nb = notebook_id.to_owned();
    s.rpc
        .call::<methods::NotebookChats>((nb.clone(),), move |s, res, _tx| {
            if let Ok(chats) = res {
                let current = s
                    .viewers
                    .sources
                    .notebook_session
                    .get(&nb)
                    .and_then(|v| v.clone());
                let valid = current
                    .as_ref()
                    .is_some_and(|cid| chats.iter().any(|c| &c.id == cid));
                if !valid {
                    let newest = chats.first().map(|c| c.id.clone());
                    s.viewers.sources.notebook_session.insert(nb.clone(), newest);
                }
            }
            fetch_context_estimate(s, &nb);
        });
}

pub(crate) fn fetch_context_estimate(s: &mut State, notebook_id: &str) {
    if rune::is_headless() || s.conn != ConnState::Open || notebook_id.is_empty() {
        return;
    }
    let nb = notebook_id.to_owned();
    let sid = s
        .viewers
        .sources
        .notebook_session
        .get(&nb)
        .and_then(|v| v.clone());
    s.rpc.call::<methods::NotebookContextEstimate>(
        (nb.clone(), sid),
        move |s, res, _tx| {
            if let Ok(est) = res {
                s.viewers.sources.estimates.insert(nb, est);
            }
        },
    );
}

pub(crate) fn fetch_source(s: &mut State, source_id: &str) {
    if rune::is_headless() || s.conn != ConnState::Open || source_id.is_empty() {
        return;
    }
    let id = source_id.to_owned();
    if s.viewers.sources.source_loading.contains(&id) {
        return;
    }
    s.viewers.sources.source_loading.insert(id.clone());
    s.rpc
        .call::<methods::SourceGet>((id.clone(),), move |s, res, _tx| {
            s.viewers.sources.source_loading.remove(&id);
            match res {
                Ok(src) => {
                    upsert_source(s, src);
                    s.viewers.sources.source_errors.remove(&id);
                }
                Err(err) => {
                    s.viewers.sources.source_errors.insert(id, err.to_string());
                }
            }
        });
}

pub(crate) fn fetch_source_markdown(s: &mut State, source_id: &str) {
    if rune::is_headless() || s.conn != ConnState::Open || source_id.is_empty() {
        return;
    }
    let id = source_id.to_owned();
    if s.viewers.sources.markdown_loading.contains(&id) {
        return;
    }
    s.viewers.sources.markdown_loading.insert(id.clone());
    s.rpc
        .call::<methods::DocMarkdown>((id.clone(),), move |s, res, _tx| {
            s.viewers.sources.markdown_loading.remove(&id);
            match res {
                Ok(md) => {
                    s.viewers.sources.markdown_by_source.insert(id.clone(), md);
                    let ver = s.viewers.sources.markdown_versions.entry(id.clone()).or_insert(0);
                    *ver = ver.saturating_add(1);
                    s.viewers.sources.markdown_errors.remove(&id);
                }
                Err(err) => {
                    s.viewers.sources.markdown_errors.insert(id, err.to_string());
                }
            }
        });
}

pub(crate) fn ensure_insight_skills(s: &mut State) {
    if rune::is_headless()
        || s.conn != ConnState::Open
        || s.viewers.sources.insight_skills.is_some()
        || s.viewers.sources.insight_skills_loading
    {
        return;
    }
    s.viewers.sources.insight_skills_loading = true;
    s.rpc.call::<methods::InsightSkills>((), |s, res, _tx| {
        s.viewers.sources.insight_skills_loading = false;
        match res {
            Ok(skills) => {
                s.viewers.sources.insight_skills = Some(skills);
                s.viewers.sources.insight_skills_error = None;
            }
            Err(err) => {
                s.viewers.sources.insight_skills = Some(Vec::new());
                s.viewers.sources.insight_skills_error = Some(err.to_string());
            }
        }
    });
}

pub(crate) fn fetch_item_notebooks(s: &mut State, source_id: &str) {
    if rune::is_headless() || s.conn != ConnState::Open || source_id.is_empty() {
        return;
    }
    let id = source_id.to_owned();
    if s.viewers.sources.item_notebooks_loading.contains(&id) {
        return;
    }
    s.viewers.sources.item_notebooks_loading.insert(id.clone());
    s.rpc
        .call::<methods::NotebookList>((Some(false),), move |s, res, _tx| {
            let Ok(notebooks) = res else {
                s.viewers.sources.item_notebooks_loading.remove(&id);
                s.viewers.sources.item_notebooks.entry(id).or_default();
                return;
            };
            if notebooks.is_empty() {
                s.viewers.sources.item_notebooks_loading.remove(&id);
                s.viewers.sources.item_notebooks.insert(id, Vec::new());
                return;
            }
            let total = notebooks.len();
            s.viewers
                .sources
                .item_notebooks_pending
                .insert(id.clone(), (total, Vec::new()));
            for nb in notebooks {
                let nb_id = nb.doc.id.clone();
                let source_id_inner = id.clone();
                s.rpc
                    .call::<methods::NotebookItemsList>((nb_id,), move |s, items_res, _tx| {
                        let holds = items_res.is_ok_and(|items| {
                            items.iter().any(|it| {
                                it.removed_ms.is_none()
                                    && it.kind == ItemKind::Source
                                    && it.item == source_id_inner
                            })
                        });
                        if let Some((remaining, acc)) = s
                            .viewers
                            .sources
                            .item_notebooks_pending
                            .get_mut(&source_id_inner)
                        {
                            if holds {
                                acc.push(nb);
                            }
                            *remaining = remaining.saturating_sub(1);
                            if *remaining == 0 {
                                if let Some((_, mut found)) = s
                                    .viewers
                                    .sources
                                    .item_notebooks_pending
                                    .remove(&source_id_inner)
                                {
                                    found.sort_by(|a, b| a.doc.title.cmp(&b.doc.title));
                                    s.viewers
                                        .sources
                                        .item_notebooks
                                        .insert(source_id_inner.clone(), found);
                                }
                                s.viewers
                                    .sources
                                    .item_notebooks_loading
                                    .remove(&source_id_inner);
                            }
                        }
                    });
            }
        });
}

pub(crate) fn refresh_source(s: &mut State, source_id: &str) {
    if rune::is_headless() || s.conn != ConnState::Open || source_id.is_empty() {
        return;
    }
    let id = source_id.to_owned();
    s.viewers.sources.refresh_inflight.insert(id.clone());
    s.rpc
        .call::<methods::SourceRefresh>((id.clone(),), move |s, res, _tx| {
            s.viewers.sources.refresh_inflight.remove(&id);
            match res {
                Ok(src) => {
                    upsert_source(s, src);
                    fetch_source_markdown(s, &id);
                    let nbs: Vec<String> = s
                        .viewers
                        .sources
                        .sources_by_notebook
                        .iter()
                        .filter_map(|(nb, list)| {
                            list.iter().any(|x| x.doc.id == id).then(|| nb.clone())
                        })
                        .collect();
                    for nb in nbs {
                        fetch_context_estimate(s, &nb);
                    }
                    notify(s, NoticeKind::Info, "Refreshing source\u{2026}", None);
                }
                Err(err) => {
                    notify(
                        s,
                        NoticeKind::Error,
                        "Couldn\u{2019}t refresh source",
                        Some(err.to_string()),
                    );
                }
            }
        });
}

pub(crate) fn add_source(
    s: &mut State,
    notebook_id: &str,
    args: SourceAddArgs,
    lead: impl Into<String>,
    as_kind: &'static str,
) {
    if rune::is_headless() || s.conn != ConnState::Open {
        return;
    }
    let nb = notebook_id.to_owned();
    let lead_str = lead.into();
    s.viewers.sources.adding = true;
    s.viewers.sources.error = None;
    notify(s, NoticeKind::Progress, &lead_str, None);
    s.rpc
        .call::<methods::SourceAdd>((args,), move |s, res, _tx| {
            s.viewers.sources.adding = false;
            match res {
                Ok(src) => {
                    let title = origin::source_title(&src);
                    upsert_source_in_notebook(s, &nb, src);
                    fetch_notebook_sources(s, &nb);
                    fetch_context_estimate(s, &nb);
                    notify(
                        s,
                        NoticeKind::Done,
                        &format!("Added {title} as {as_kind}"),
                        None,
                    );
                }
                Err(err) => {
                    let msg = err.to_string();
                    s.viewers.sources.error = Some(msg.clone());
                    notify(s, NoticeKind::Error, "Couldn\u{2019}t add source", Some(msg));
                }
            }
        });
}

/// Read a picked local file off the UI thread, upload via `PutAttachment`, and call `SourceAdd`.
pub(crate) fn add_file_from_path(s: &mut State, notebook_id: &str, path: PathBuf) {
    if rune::is_headless() || s.conn != ConnState::Open {
        return;
    }
    let nb = notebook_id.to_owned();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_string();
    let ext = origin::ext_of(&name);
    let kind = origin::detect_file(&name);
    let as_kind = match kind {
        "audio" => "audio (transcribing)",
        "video" => "video (transcribing)",
        _ => "file",
    };
    let lead = format!("Adding {name}\u{2026}");
    s.viewers.sources.adding = true;
    notify(s, NoticeKind::Progress, &lead, None);
    crate::bg::spawn_then(
        "sources-read-upload",
        move || {
            let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            Ok::<String, String>(b64)
        },
        move |s, res, _tx| match res {
            Ok(b64) => {
                s.rpc
                    .call::<methods::PutAttachment>((b64, ext), move |s, put_res, _tx| {
                        match put_res {
                            Ok(engine_path) => {
                                let args = SourceAddArgs {
                                    notebook: nb.clone(),
                                    path: Some(engine_path),
                                    title: Some(name.clone()),
                                    ..Default::default()
                                };
                                add_source(s, &nb, args, format!("Adding {name}\u{2026}"), as_kind);
                            }
                            Err(err) => {
                                s.viewers.sources.adding = false;
                                notify(
                                    s,
                                    NoticeKind::Error,
                                    "Couldn\u{2019}t upload file",
                                    Some(err.to_string()),
                                );
                            }
                        }
                    });
            }
            Err(err) => {
                s.viewers.sources.adding = false;
                notify(s, NoticeKind::Error, "Couldn\u{2019}t read file", Some(err));
            }
        },
    );
}

/// Set a single item's context dial level (`useNotebook.ts:setDial`).
pub(crate) fn set_dial(
    s: &mut State,
    notebook_id: &str,
    item: &str,
    kind: ItemKind,
    level: ContextLevel,
) {
    if rune::is_headless() || s.conn != ConnState::Open {
        return;
    }
    let nb = notebook_id.to_owned();
    let item_id = item.to_owned();
    s.viewers
        .sources
        .context_defaults
        .entry(nb.clone())
        .or_default()
        .insert(item_id.clone(), (kind, level));

    // Optimistic update on cached estimate for instant visual response.
    if let Some(est) = s.viewers.sources.estimates.get_mut(&nb) {
        if let Some(ci) = est.items.iter_mut().find(|i| i.id == item_id) {
            ci.level = level;
            ci.pinned = true;
        }
    }

    if let Some(sid) = s
        .viewers
        .sources
        .notebook_session
        .get(&nb)
        .and_then(|v| v.clone())
    {
        s.rpc.call::<methods::NotebookContextSet>(
            (sid, item_id, kind, level),
            move |s, res, _tx| {
                if let Err(err) = res {
                    notify(
                        s,
                        NoticeKind::Error,
                        "Couldn\u{2019}t update context level",
                        Some(err.to_string()),
                    );
                }
                fetch_context_estimate(s, &nb);
            },
        );
        return;
    }

    // No session yet — create a notebook-bound session, replay defaults, and set the dial.
    let opts = CreateSessionOptions {
        notebook: Some(nb.clone()),
        ..Default::default()
    };
    s.rpc
        .call::<methods::CreateSession>((opts,), move |s, res, _tx| match res {
            Ok(open) => {
                let sid = open.session;
                s.viewers
                    .sources
                    .notebook_session
                    .insert(nb.clone(), Some(sid.clone()));
                let defaults: Vec<(String, ItemKind, ContextLevel)> = s
                    .viewers
                    .sources
                    .context_defaults
                    .get(&nb)
                    .map(|m| {
                        m.iter()
                            .filter(|(k, _)| *k != &item_id)
                            .map(|(k, &(kd, lv))| (k.clone(), kd, lv))
                            .collect()
                    })
                    .unwrap_or_default();
                for (k, kd, lv) in defaults {
                    s.rpc
                        .call::<methods::NotebookContextSet>((sid.clone(), k, kd, lv), |_, _, _| {});
                }
                let nb_inner = nb.clone();
                s.rpc.call::<methods::NotebookContextSet>(
                    (sid, item_id, kind, level),
                    move |s, _, _tx| {
                        fetch_context_estimate(s, &nb_inner);
                    },
                );
            }
            Err(err) => {
                notify(
                    s,
                    NoticeKind::Error,
                    "Couldn\u{2019}t start notebook chat",
                    Some(err.to_string()),
                );
            }
        });
}

/// Clear a pinned context dial override back to the default rule (`useNotebook.ts:clearDial`).
pub(crate) fn clear_dial(s: &mut State, notebook_id: &str, item: &str) {
    if rune::is_headless() || s.conn != ConnState::Open {
        return;
    }
    let nb = notebook_id.to_owned();
    let item_id = item.to_owned();
    if let Some(map) = s.viewers.sources.context_defaults.get_mut(&nb) {
        map.remove(&item_id);
    }
    if let Some(est) = s.viewers.sources.estimates.get_mut(&nb) {
        if let Some(ci) = est.items.iter_mut().find(|i| i.id == item_id) {
            ci.pinned = false;
        }
    }
    if let Some(sid) = s
        .viewers
        .sources
        .notebook_session
        .get(&nb)
        .and_then(|v| v.clone())
    {
        s.rpc
            .call::<methods::NotebookContextClear>((sid, item_id), move |s, res, _tx| {
                if let Err(err) = res {
                    notify(
                        s,
                        NoticeKind::Error,
                        "Couldn\u{2019}t clear context override",
                        Some(err.to_string()),
                    );
                }
                fetch_context_estimate(s, &nb);
            });
    }
}

/// Set every item of `kind` in `notebook_id` to `level` (`useNotebook.ts:setDialAll`).
pub(crate) fn set_dial_all(
    s: &mut State,
    notebook_id: &str,
    item_ids: Vec<String>,
    kind: ItemKind,
    level: ContextLevel,
) {
    if rune::is_headless() || s.conn != ConnState::Open {
        return;
    }
    let nb = notebook_id.to_owned();
    let defaults = s
        .viewers
        .sources
        .context_defaults
        .entry(nb.clone())
        .or_default();
    for id in &item_ids {
        defaults.insert(id.clone(), (kind, level));
    }
    if let Some(est) = s.viewers.sources.estimates.get_mut(&nb) {
        for ci in &mut est.items {
            if ci.kind == kind {
                ci.level = level;
                ci.pinned = true;
            }
        }
    }

    if let Some(sid) = s
        .viewers
        .sources
        .notebook_session
        .get(&nb)
        .and_then(|v| v.clone())
    {
        s.rpc.call::<methods::NotebookContextSetAll>(
            (sid, nb.clone(), Some(kind), level),
            move |s, res, _tx| {
                if let Err(err) = res {
                    notify(
                        s,
                        NoticeKind::Error,
                        "Couldn\u{2019}t update all sources",
                        Some(err.to_string()),
                    );
                }
                fetch_context_estimate(s, &nb);
            },
        );
        return;
    }

    let opts = CreateSessionOptions {
        notebook: Some(nb.clone()),
        ..Default::default()
    };
    s.rpc
        .call::<methods::CreateSession>((opts,), move |s, res, _tx| match res {
            Ok(open) => {
                let sid = open.session;
                s.viewers
                    .sources
                    .notebook_session
                    .insert(nb.clone(), Some(sid.clone()));
                let nb_inner = nb.clone();
                s.rpc.call::<methods::NotebookContextSetAll>(
                    (sid, nb, Some(kind), level),
                    move |s, _, _tx| {
                        fetch_context_estimate(s, &nb_inner);
                    },
                );
            }
            Err(err) => {
                notify(
                    s,
                    NoticeKind::Error,
                    "Couldn\u{2019}t start notebook chat",
                    Some(err.to_string()),
                );
            }
        });
}

/// Run a builtin or skill insight generator on `source_id` (`SourcePage.tsx:runInsight`).
pub(crate) fn run_insight(s: &mut State, source_id: &str, name: &str, is_builtin: bool) {
    if rune::is_headless() || s.conn != ConnState::Open || source_id.is_empty() {
        return;
    }
    let id = source_id.to_owned();
    let label = name.to_owned();
    s.viewers.sources.insight_running.insert(id.clone());
    let instr = if is_builtin {
        InsightInstruction {
            builtin: Some(label.clone()),
            skill: None,
        }
    } else {
        InsightInstruction {
            builtin: None,
            skill: Some(label.clone()),
        }
    };
    s.rpc
        .call::<methods::InsightRun>((id.clone(), instr), move |s, res, _tx| {
            s.viewers.sources.insight_running.remove(&id);
            match res {
                Ok(_) => {
                    fetch_source(s, &id);
                    fetch_source_markdown(s, &id);
                    notify(s, NoticeKind::Done, &format!("Generated {label}"), None);
                }
                Err(err) => {
                    notify(
                        s,
                        NoticeKind::Error,
                        "Couldn\u{2019}t run insight",
                        Some(err.to_string()),
                    );
                }
            }
        });
}

/// Promote one insight section to a note (`SourcePage.tsx:promote`).
pub(crate) fn promote_insight(
    s: &mut State,
    source_id: &str,
    block_id: &str,
    notebook_id: Option<String>,
    host: ViewHost,
) {
    if rune::is_headless() || s.conn != ConnState::Open {
        return;
    }
    let key = format!("{source_id}/{block_id}");
    s.viewers.sources.insight_promoting.insert(key.clone());
    let nb_for_nav = notebook_id.clone();
    s.rpc.call::<methods::InsightPromote>(
        (source_id.to_owned(), block_id.to_owned(), notebook_id),
        move |s, res, _tx| {
            s.viewers.sources.insight_promoting.remove(&key);
            match res {
                Ok(note_id) => {
                    let target = match nb_for_nav {
                        Some(nb) => format!("/notes/{note_id}?nb={nb}"),
                        None => format!("/notes/{note_id}"),
                    };
                    let host_cb = host.clone();
                    let notice = NoticeItem {
                        id: String::new(),
                        kind: NoticeKind::Done,
                        text: "Promoted to note".to_string(),
                        detail: None,
                        created_ms: now_ms(),
                        expires_ms: Some(now_ms().saturating_add(6_000)),
                        action_label: Some("Open".to_string()),
                        cancel_label: None,
                    };
                    status_store::push_notice_with_actions(
                        s,
                        notice,
                        Some(Rc::new(move |s, tx| {
                            navigate_in_host(s, &host_cb, &target, tx);
                        })),
                        None,
                    );
                }
                Err(err) => {
                    notify(
                        s,
                        NoticeKind::Error,
                        "Couldn\u{2019}t promote insight",
                        Some(err.to_string()),
                    );
                }
            }
        },
    );
}

/// Soft-remove a source from one notebook (`NotebookItemRemove`).
pub(crate) fn remove_from_notebook(s: &mut State, notebook_id: &str, source_id: &str) {
    if rune::is_headless() || s.conn != ConnState::Open {
        return;
    }
    let nb = notebook_id.to_owned();
    let src = source_id.to_owned();
    s.rpc.call::<methods::NotebookItemRemove>(
        (nb.clone(), ItemKind::Source, src.clone()),
        move |s, res, _tx| match res {
            Ok(removed) => {
                if let Some(list) = s.viewers.sources.sources_by_notebook.get_mut(&nb) {
                    list.retain(|item| item.doc.id != src);
                }
                if let Some(nbs) = s.viewers.sources.item_notebooks.get_mut(&src) {
                    nbs.retain(|n| n.doc.id != nb);
                }
                fetch_context_estimate(s, &nb);
                let detail = if removed.also_in > 0 {
                    let sfx = if removed.also_in == 1 { "" } else { "s" };
                    Some(format!("Still in {} other notebook{sfx}.", removed.also_in))
                } else {
                    None
                };
                notify(s, NoticeKind::Info, "Removed from notebook", detail);
            }
            Err(err) => {
                notify(
                    s,
                    NoticeKind::Error,
                    "Couldn\u{2019}t remove from notebook",
                    Some(err.to_string()),
                );
            }
        },
    );
}

/// Permanently delete a source document (`DocDelete`) and navigate back to its notebook/list.
pub(crate) fn delete_source(
    s: &mut State,
    source_id: &str,
    return_nb: Option<String>,
    host: ViewHost,
) {
    if rune::is_headless() || s.conn != ConnState::Open || source_id.is_empty() {
        return;
    }
    let id = source_id.to_owned();
    s.viewers.sources.deleting = true;
    s.rpc
        .call::<methods::DocDelete>((id.clone(),), move |s, res, tx| {
            s.viewers.sources.deleting = false;
            match res {
                Ok(()) => {
                    s.viewers.sources.delete_confirm_source = None;
                    s.viewers.sources.sources.remove(&id);
                    s.viewers.sources.markdown_by_source.remove(&id);
                    s.viewers.sources.item_notebooks.remove(&id);
                    s.viewers.sources.return_notebook.remove(&id);
                    for list in s.viewers.sources.sources_by_notebook.values_mut() {
                        list.retain(|item| item.doc.id != id);
                    }
                    let back = match return_nb {
                        Some(nb) => format!("/notebooks/{nb}"),
                        None => "/notebooks".to_string(),
                    };
                    navigate_in_host(s, &host, &back, tx);
                    notify(s, NoticeKind::Done, "Deleted source", None);
                }
                Err(err) => {
                    notify(
                        s,
                        NoticeKind::Error,
                        "Couldn\u{2019}t delete source",
                        Some(err.to_string()),
                    );
                }
            }
        });
}

/// Fetch meeting list for the Add Source → Meeting dialog.
pub(crate) fn fetch_meetings(s: &mut State) {
    if rune::is_headless() || s.conn != ConnState::Open || s.viewers.sources.meetings_loading {
        return;
    }
    s.viewers.sources.meetings_loading = true;
    s.rpc
        .call::<methods::MeetingList>((Some(50), None), |s, res, _tx| {
            s.viewers.sources.meetings_loading = false;
            match res {
                Ok(list) => s.viewers.sources.meetings = Some(list),
                Err(_) => s.viewers.sources.meetings = Some(Vec::new()),
            }
        });
}

/// Fetch session list for the Add Source → Chat dialog.
pub(crate) fn fetch_sessions(s: &mut State) {
    if rune::is_headless() || s.conn != ConnState::Open || s.viewers.sources.sessions_loading {
        return;
    }
    s.viewers.sources.sessions_loading = true;
    s.rpc.call::<methods::ListSessions>((), |s, res, _tx| {
        s.viewers.sources.sessions_loading = false;
        match res {
            Ok(list) => s.viewers.sources.sessions = Some(list),
            Err(_) => s.viewers.sources.sessions = Some(Vec::new()),
        }
    });
}

pub(crate) fn open_add_dialog(s: &mut State, notebook_id: &str, kind: AddDialogKind) {
    s.viewers.sources.add_dialog = Some((notebook_id.to_owned(), kind));
    match kind {
        AddDialogKind::Url => {
            s.viewers.sources.url_input = TextEdit::default();
            s.viewers.sources.url_draft.clear();
        }
        AddDialogKind::Paste => {
            s.viewers.sources.paste_title_input = TextEdit::default();
            s.viewers.sources.paste_body_input = TextEdit::default();
            s.viewers.sources.text_title_draft.clear();
            s.viewers.sources.text_body_draft.clear();
        }
        AddDialogKind::Confluence | AddDialogKind::Jira => {
            s.viewers.sources.mcp_input = TextEdit::default();
        }
        AddDialogKind::Meeting => {
            s.viewers.sources.meetings = None;
            fetch_meetings(s);
        }
        AddDialogKind::Chat => {
            s.viewers.sources.sessions = None;
            fetch_sessions(s);
        }
    }
}

pub(crate) fn close_add_dialog(s: &mut State) {
    s.viewers.sources.add_dialog = None;
}

/// Look up a notebook's display title from cached `item_notebooks` or `s.viewers.notebooks`.
pub(crate) fn notebook_title(s: &State, notebook_id: &str) -> Option<String> {
    if let Some(detail) = s.viewers.notebooks.details.get(notebook_id) {
        let t = detail.notebook.doc.title.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    if let Some(nb) = s
        .viewers
        .notebooks
        .list
        .iter()
        .find(|n| n.doc.id == notebook_id)
    {
        let t = nb.doc.title.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    for list in s.viewers.sources.item_notebooks.values() {
        if let Some(nb) = list.iter().find(|n| n.doc.id == notebook_id) {
            let t = nb.doc.title.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn upsert_source(s: &mut State, src: AgentSource) {
    let id = src.doc.id.clone();
    s.viewers.sources.sources.insert(id.clone(), src.clone());
    for list in s.viewers.sources.sources_by_notebook.values_mut() {
        if let Some(existing) = list.iter_mut().find(|x| x.doc.id == id) {
            *existing = src.clone();
        }
    }
}

fn upsert_source_in_notebook(s: &mut State, notebook_id: &str, src: AgentSource) {
    let id = src.doc.id.clone();
    s.viewers.sources.sources.insert(id.clone(), src.clone());
    let list = s
        .viewers
        .sources
        .sources_by_notebook
        .entry(notebook_id.to_owned())
        .or_default();
    if let Some(existing) = list.iter_mut().find(|x| x.doc.id == id) {
        *existing = src;
    } else {
        list.insert(0, src);
    }
}

pub(crate) fn notify(s: &mut State, kind: NoticeKind, text: &str, detail: Option<String>) {
    let now = now_ms();
    let expires_ms = match kind {
        NoticeKind::Progress => None,
        NoticeKind::Error => Some(now.saturating_add(6_000)),
        _ => Some(now.saturating_add(4_000)),
    };
    status_store::push_notice(
        s,
        NoticeItem {
            id: String::new(),
            kind,
            text: text.to_string(),
            detail,
            created_ms: now,
            expires_ms,
            action_label: None,
            cancel_label: None,
        },
    );
}
