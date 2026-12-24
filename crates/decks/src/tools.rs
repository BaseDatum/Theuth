//! Agent tools for Decks (design doc 229).
//!
//! Security boundary:
//! - In default reviewed mode, proposed scripts (`deck_script_propose`) enter `pending_review`.
//! - Agents CANNOT self-approve scripts (`deck_script_approve`) or enable/revoke Deck trust
//!   (`deck_trust_set`); both are human-owner-press RPCs only.
//! - Normal session tool risk classes (`Risk::ReadOnly` / `Risk::Mutating`) are preserved.

use std::sync::Arc;

use artifact::layout::{self, LayoutOp, Outcome, PanePlacement};
use document::Principal;
use document::deck::{DeckDocError, SectionKind};
use kameo::actor::ActorRef;
use runtime::Runtime;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tools::{RegisterPrompt, RegisterTool, Risk, Tool, ToolCx, ToolOutput, ToolRegistry};

use crate::article_read::{ArticleReadTool, ArticleReader};
use crate::frontpage::FrontpageSearchQuery;
use crate::model::{
    BindStatus, DeclaredAction, RunOnceToolResult, RuntimeControlOp, ScriptMode, TriggerSpec,
};
use crate::owner::{
    ArchivedPurgeMsg, CreateDeckMsg, DeckSupervisor, FocusSectionMsg, FrontpageGetMsg,
    FrontpageSearchMsg, GetDeck, InteractMsg, ListDecks, ProposeScriptMsg, ReadScriptMsg,
    RuntimeControlMsg, ScriptCheckMsg, SectionAddMsg, SectionArchiveMsg, SectionDeleteMsg,
    SectionHistoryMsg, SectionMoveMsg, SectionPatchMsg,
};

/// Embedded onboarding & authoring guide for Decks (installed into `<data_dir>/skills/decks.md`).
pub const DECKS_SKILL: &str = include_str!("../decks.md");

const PROMPT_REMINDER: &str = "\
Decks are native collaborative live documents (sections: `json_render`, `openui` [64 KiB cap], `note`, strict-CSP `html`; load skill `decks` for the live binding contract & examples). \
Use `deck_list`, `deck_create`, `deck_read` (returns `runtime_summary` + `bind_report`), `deck_render` (renders sections offscreen to PNG images + render/console errors + bind_status + rendered height + `runtime_summary` without borrowing the user's screen), `deck_section_add/patch/move/archive/delete/history`, `deck_archived_purge`, `deck_script_check/propose/read/run`, `deck_runtime`, `deck_interact`, and `show_deck`. \
Happy path: `deck_create` -> add sections with bindings -> `deck_script_check(deck_id, code)` (dry-run type check + 1 step + bind_report, no approval needed) -> `deck_script_propose` -> `deck_read` & `deck_render` (inspect visual PNGs, render errors, bind status, and runtime health). \
In default reviewed mode, `deck_script_propose` enters `pending_review` until the owner approves in the Deck UI (or auto-approves under machine-local Deck trust); agents cannot grant trust or start/resume recurring schedules; never fabricate connected data.";

#[derive(Clone)]
pub struct DecksTools {
    actor: ActorRef<DeckSupervisor>,
    rt: Runtime,
}

/// Register all Deck and Front-page agent tools and concise system prompt note on `ToolRegistry`.
pub async fn register(reg: &ActorRef<ToolRegistry>, actor: ActorRef<DeckSupervisor>, rt: Runtime) {
    register_with_article_reader(reg, actor, rt, None).await;
}

/// Register all Deck and Front-page agent tools (including `article_read` when `article_reader` is present).
pub async fn register_with_article_reader(
    reg: &ActorRef<ToolRegistry>,
    actor: ActorRef<DeckSupervisor>,
    rt: Runtime,
    article_reader: Option<ArticleReader>,
) {
    let t = DecksTools {
        actor: actor.clone(),
        rt,
    };
    let _ = reg
        .ask(RegisterPrompt {
            plugin: "decks",
            text: PROMPT_REMINDER.into(),
        })
        .await;
    let mut tools: Vec<tools::DynTool> = vec![
        Arc::new(DeckListTool(t.clone())),
        Arc::new(DeckCreateTool(t.clone())),
        Arc::new(DeckReadTool(t.clone())),
        Arc::new(DeckSectionAddTool(t.clone())),
        Arc::new(DeckSectionPatchTool(t.clone())),
        Arc::new(DeckSectionMoveTool(t.clone())),
        Arc::new(DeckSectionArchiveTool(t.clone())),
        Arc::new(DeckSectionDeleteTool(t.clone())),
        Arc::new(DeckArchivedPurgeTool(t.clone())),
        Arc::new(DeckSectionHistoryTool(t.clone())),
        Arc::new(DeckFocusTool(t.clone())),
        Arc::new(DeckScriptCheckTool(t.clone())),
        Arc::new(DeckScriptProposeTool(t.clone())),
        Arc::new(DeckScriptReadTool(t.clone())),
        Arc::new(DeckScriptRunTool(t.clone())),
        Arc::new(DeckRuntimeTool(t.clone())),
        Arc::new(DeckInteractTool(t.clone())),
        Arc::new(DeckRenderTool(t.clone())),
        Arc::new(ShowDeckTool(t.clone())),
        Arc::new(FrontpageSearchTool(t.clone())),
        Arc::new(FrontpageGetTool(t)),
    ];
    if let Some(reader) = article_reader {
        tools.push(Arc::new(ArticleReadTool { actor, reader }));
    }
    for tool in tools {
        let _ = reg.ask(RegisterTool(tool)).await;
    }
}

fn agent_principal(cx: &ToolCx) -> Principal {
    Principal::Agent {
        session: cx.session.0,
    }
}

fn structured<T: Serialize>(text: String, data: &T) -> ToolOutput {
    ToolOutput {
        structured: serde_json::to_value(data).ok(),
        ..ToolOutput::ok(text)
    }
}

pub fn clean_deck_id(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("theuth://decks/")
        .or_else(|| trimmed.strip_prefix("/decks/"))
        .or_else(|| trimmed.strip_prefix("deck:"))
        .unwrap_or(trimmed)
        .split(['#', '/'])
        .next()
        .unwrap_or(trimmed)
        .to_owned()
}

fn map_doc_send_err<M>(e: kameo::error::SendError<M, DeckDocError>) -> anyhow::Error {
    match e {
        kameo::error::SendError::HandlerError(doc_err) => anyhow::anyhow!("{doc_err}"),
        other => anyhow::anyhow!("{other}"),
    }
}

// ---------------------------------------------------------------------------
// deck_list
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct DeckListArgs {
    /// Maximum number of Decks to return (default 50).
    #[serde(default)]
    pub limit: Option<u32>,
}

pub struct DeckListTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckListTool {
    const NAME: &'static str = "deck_list";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "list";
    type Args = DeckListArgs;

    fn description(&self) -> String {
        "List collaborative Decks with title, section count, runtime state, staleness, and active/pending script revisions.".into()
    }

    async fn call(&self, a: DeckListArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let items = self
            .0
            .actor
            .ask(ListDecks {
                limit: Some(a.limit.unwrap_or(50)),
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let text = if items.is_empty() {
            "No Decks yet. Use deck_create(title=...) or deck_create(example=true) to create one."
                .into()
        } else {
            items
                .iter()
                .map(|d| {
                    format!(
                        "- {} ({}) — {} sections, state={:?}, active_rev={:?}, pending_rev={:?}",
                        d.title, d.id, d.section_count, d.state, d.active_rev, d.pending_rev
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ok(structured(text, &items))
    }
}

// ---------------------------------------------------------------------------
// deck_create
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct DeckCreateArgs {
    /// Deck title (optional when `example` is true or `template` is set).
    #[serde(default)]
    pub title: Option<String>,
    /// Short description of the Deck's purpose.
    #[serde(default)]
    pub description: Option<String>,
    /// When true, scaffold the built-in `Workspace Pulse (Example)` Deck with hybrid sections and review-gated example script.
    #[serde(default)]
    pub example: bool,
    /// Optional built-in template slug (`"front-page"` for RSS front-page, `"network"` for live network monitoring).
    #[serde(default)]
    pub template: Option<String>,
    /// Optional project label; omitted defaults to the calling session's project, `""` opts out (Unfiled).
    #[serde(default)]
    pub project: Option<String>,
}

pub struct DeckCreateTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckCreateTool {
    const NAME: &'static str = "deck_create";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = DeckCreateArgs;

    fn description(&self) -> String {
        "Create a new collaborative Deck (DocKind::Deck) with its own isolated Monty SessionId. Pass template=\"front-page\" for the personal RSS front-page deck, template=\"network\" for the live network monitoring deck, or example=true for Workspace Pulse (Example).".into()
    }

    async fn call(&self, a: DeckCreateArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let project =
            match tools::project_gate::resolve_tool_project(a.project.as_deref(), cx.session).await
            {
                Ok(p) => p,
                Err(e) => return Ok(ToolOutput::err(e)),
            };
        if let Err(e) = tools::project_gate::check_not_archived(project.as_deref()) {
            return Ok(ToolOutput::err(e));
        }
        let detail = self
            .0
            .actor
            .ask(CreateDeckMsg {
                title: a.title,
                description: a.description,
                example: a.example,
                template: a.template,
                project,
                by: agent_principal(&cx),
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let text = format!(
            "Created Deck {:?} ({}) with {} section(s). Open with show_deck(\"{}\").",
            detail.doc.title,
            detail.doc.doc_id,
            detail.doc.sections.len(),
            detail.doc.doc_id
        );
        Ok(structured(text, &detail))
    }
}

// ---------------------------------------------------------------------------
// deck_read
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckReadArgs {
    /// Deck ID (or `/decks/<id>` / `theuth://decks/<id>`).
    pub deck_id: String,
}

pub struct DeckReadTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckReadTool {
    const NAME: &'static str = "deck_read";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = DeckReadArgs;

    fn description(&self) -> String {
        "Read a Deck's sections (stable IDs, aliases, revs, height), runtime_summary (state, cadence, next_run_at, last_frame_at, last_error), per-section bind_report, active/pending scripts, and latest snapshot/frame.".into()
    }

    async fn call(&self, a: DeckReadArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let deck_id = clean_deck_id(&a.deck_id);
        let detail = self
            .0
            .actor
            .ask(GetDeck {
                deck_id,
                by: agent_principal(&cx),
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let bound_n = detail
            .bind_report
            .iter()
            .filter(|b| b.status == BindStatus::Bound)
            .count();
        let issues_n = detail
            .bind_report
            .iter()
            .filter(|b| matches!(b.status, BindStatus::MissingKey | BindStatus::Unsupported))
            .count();
        let text = format!(
            "Deck {:?} ({}): {} active section(s) (bound={}, issues={}), state={:?}, stale={}, active_rev={:?}, pending_rev={:?}",
            detail.doc.title,
            detail.doc.doc_id,
            detail.doc.sections.len(),
            bound_n,
            issues_n,
            detail.runtime_summary.state,
            detail.runtime.stale,
            detail.runtime.active_rev,
            detail.runtime.pending_rev
        );
        Ok(structured(text, &detail))
    }
}

// ---------------------------------------------------------------------------
// deck_section_add
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckSectionAddArgs {
    pub deck_id: String,
    /// Section kind: `json_render`, `note`, `html`, `openui` (restricted OpenUI Lang, 64 KiB cap), or `model_3d` (templated `.scene3d` spec, 256 KiB cap; never evaluates forma).
    pub kind: SectionKind,
    pub title: String,
    /// Section body (`json-render` JSON with optional element `bind`, markdown note with `{{path}}`/fenced `json-render`/`mermaid`, strict-CSP HTML with `window.theuthDeck`, OpenUI Lang using `$deck_data`/`$deck_status`, or templated `.scene3d` JSON with `{{path}}` holes).
    pub content: String,
    /// Grid column span (1..=12).
    #[serde(default)]
    pub col_span: Option<u32>,
    /// Optional height cap in pixels (`80..=2000`; omitted auto-sizes up to 2000 px).
    #[serde(default)]
    pub height: Option<u32>,
    /// Optional dot path into the live frame (`kpis`, `raw.daily`, `rows.0.name`); slices `json_render` (or replaces spec if `{root, elements}`) and `openui` `$deck_data`.
    #[serde(default)]
    pub data_key: Option<String>,
    /// Optional insertion position (0-based among active sections).
    #[serde(default)]
    pub index: Option<usize>,
}

pub struct DeckSectionAddTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckSectionAddTool {
    const NAME: &'static str = "deck_section_add";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = DeckSectionAddArgs;

    fn description(&self) -> String {
        "Add one Deck section (`json_render`: `data_key` + element `bind` paths; `openui`: `$deck_data`/`$deck_status`; `note`: `{{path}}` + fenced `json-render`/`mermaid`; `html`: `window.theuthDeck` + theme vars, auto-sized up to optional `height` 80-2000 px; `model_3d`: templated `.scene3d` JSON with `{{path}}` holes, never evaluates forma).".into()
    }

    async fn call(&self, a: DeckSectionAddArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let sec = self
            .0
            .actor
            .ask(SectionAddMsg {
                deck_id: clean_deck_id(&a.deck_id),
                kind: a.kind,
                title: a.title,
                content: a.content,
                col_span: a.col_span,
                height: a.height,
                data_key: a.data_key,
                index: a.index,
                by: agent_principal(&cx),
            })
            .send()
            .await
            .map_err(map_doc_send_err)?;
        Ok(structured(
            format!("Added section {} ({}, rev {})", sec.id, sec.alias, sec.rev),
            &sec,
        ))
    }
}

// ---------------------------------------------------------------------------
// deck_section_patch
// ---------------------------------------------------------------------------

fn deserialize_optional_nullable<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

fn deserialize_optional_nullable_u32<'de, D>(
    deserializer: D,
) -> Result<Option<Option<u32>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<u32>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckSectionPatchArgs {
    pub deck_id: String,
    /// Section ID or alias (e.g. `s1`).
    pub section_id: String,
    /// Optimistic CAS revision from `deck_read` to prevent overwriting concurrent user edits.
    #[serde(default)]
    pub expected_rev: Option<u64>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub col_span: Option<u32>,
    /// Omit to keep unchanged; pass `80..=2000` to set height cap px; pass `null` or `clear_height: true` to clear.
    #[serde(default, deserialize_with = "deserialize_optional_nullable_u32")]
    pub height: Option<Option<u32>>,
    /// Explicitly clear `height` (cannot be combined with a non-null `height`).
    #[serde(default)]
    pub clear_height: Option<bool>,
    /// Omit to keep unchanged; pass `null` or `""` (or `clear_data_key: true`) to clear; pass a dot bind path to set.
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    pub data_key: Option<Option<String>>,
    /// Explicitly clear `data_key` (cannot be combined with a non-empty `data_key`).
    #[serde(default)]
    pub clear_data_key: Option<bool>,
    #[serde(default)]
    pub summary: Option<String>,
}

pub struct DeckSectionPatchTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckSectionPatchTool {
    const NAME: &'static str = "deck_section_patch";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = DeckSectionPatchArgs;

    fn description(&self) -> String {
        "Patch one Deck section in-place (title, content, col_span, height 80-2000 px, or dot-path data_key) without rewriting other sections. Pass expected_rev for CAS; verify bindings with deck_read or deck_script_check.".into()
    }

    async fn call(&self, a: DeckSectionPatchArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let data_key = if a.clear_data_key == Some(true) {
            if a.data_key
                .as_ref()
                .and_then(|inner| inner.as_deref())
                .is_some_and(|s| !s.trim().is_empty())
            {
                anyhow::bail!("cannot set data_key and clear_data_key=true simultaneously");
            }
            Some(None)
        } else {
            a.data_key
        };
        let height = if a.clear_height == Some(true) {
            if a.height.is_some_and(|inner| inner.is_some()) {
                anyhow::bail!("cannot set height and clear_height=true simultaneously");
            }
            Some(None)
        } else {
            a.height
        };
        let sec = self
            .0
            .actor
            .ask(SectionPatchMsg {
                deck_id: clean_deck_id(&a.deck_id),
                section_id: a.section_id,
                expected_rev: a.expected_rev,
                title: a.title,
                content: a.content,
                col_span: a.col_span,
                height,
                data_key,
                summary: a.summary,
                by: agent_principal(&cx),
            })
            .send()
            .await
            .map_err(map_doc_send_err)?;
        Ok(structured(
            format!(
                "Patched section {} ({}) to rev {}",
                sec.id, sec.alias, sec.rev
            ),
            &sec,
        ))
    }
}

// ---------------------------------------------------------------------------
// deck_section_move
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckSectionMoveArgs {
    pub deck_id: String,
    pub section_id: String,
    pub to_index: usize,
}

pub struct DeckSectionMoveTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckSectionMoveTool {
    const NAME: &'static str = "deck_section_move";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "list";
    type Args = DeckSectionMoveArgs;

    fn description(&self) -> String {
        "Move a Deck section to a new display index using fractional CRDT ordering.".into()
    }

    async fn call(&self, a: DeckSectionMoveArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let order = self
            .0
            .actor
            .ask(SectionMoveMsg {
                deck_id: clean_deck_id(&a.deck_id),
                section_id: a.section_id,
                to_index: a.to_index,
                by: agent_principal(&cx),
            })
            .send()
            .await
            .map_err(map_doc_send_err)?;
        Ok(structured(
            format!("Section order updated ({} active)", order.len()),
            &order,
        ))
    }
}

// ---------------------------------------------------------------------------
// deck_section_archive
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckSectionArchiveArgs {
    pub deck_id: String,
    pub section_id: String,
    #[serde(default = "default_true")]
    pub archived: bool,
    #[serde(default)]
    pub expected_rev: Option<u64>,
}

fn default_true() -> bool {
    true
}

pub struct DeckSectionArchiveTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckSectionArchiveTool {
    const NAME: &'static str = "deck_section_archive";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = DeckSectionArchiveArgs;

    fn description(&self) -> String {
        "Archive or unarchive a Deck section while preserving its revision history.".into()
    }

    async fn call(&self, a: DeckSectionArchiveArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let sec = self
            .0
            .actor
            .ask(SectionArchiveMsg {
                deck_id: clean_deck_id(&a.deck_id),
                section_id: a.section_id,
                archived: a.archived,
                expected_rev: a.expected_rev,
                by: agent_principal(&cx),
            })
            .send()
            .await
            .map_err(map_doc_send_err)?;
        Ok(structured(
            format!(
                "Section {} ({}) archived={} (rev {})",
                sec.id, sec.alias, sec.archived, sec.rev
            ),
            &sec,
        ))
    }
}

// ---------------------------------------------------------------------------
// deck_section_delete
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckSectionDeleteArgs {
    pub deck_id: String,
    /// Archived section ID or alias (must be archived first via `deck_section_archive`).
    pub section_id: String,
}

pub struct DeckSectionDeleteTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckSectionDeleteTool {
    const NAME: &'static str = "deck_section_delete";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = DeckSectionDeleteArgs;

    fn description(&self) -> String {
        "Permanently delete an already-archived Deck section (refuses active sections; archive first with deck_section_archive).".into()
    }

    async fn call(&self, a: DeckSectionDeleteArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let deck_id = clean_deck_id(&a.deck_id);
        let deleted_id = self
            .0
            .actor
            .ask(SectionDeleteMsg {
                deck_id: deck_id.clone(),
                section_id: a.section_id,
                by: agent_principal(&cx),
            })
            .send()
            .await
            .map_err(map_doc_send_err)?;
        Ok(structured(
            format!("Permanently deleted archived section {deleted_id} from deck {deck_id}"),
            &json!({ "deck_id": deck_id, "deleted_section_id": deleted_id }),
        ))
    }
}

// ---------------------------------------------------------------------------
// deck_archived_purge
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckArchivedPurgeArgs {
    pub deck_id: String,
}

pub struct DeckArchivedPurgeTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckArchivedPurgeTool {
    const NAME: &'static str = "deck_archived_purge";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = DeckArchivedPurgeArgs;

    fn description(&self) -> String {
        "Permanently delete all archived sections in a Deck (leaves active sections untouched)."
            .into()
    }

    async fn call(&self, a: DeckArchivedPurgeArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let deck_id = clean_deck_id(&a.deck_id);
        let deleted_ids = self
            .0
            .actor
            .ask(ArchivedPurgeMsg {
                deck_id: deck_id.clone(),
                by: agent_principal(&cx),
            })
            .send()
            .await
            .map_err(map_doc_send_err)?;
        Ok(structured(
            format!(
                "Purged {} archived section(s) from deck {deck_id}",
                deleted_ids.len()
            ),
            &json!({ "deck_id": deck_id, "deleted_section_ids": deleted_ids }),
        ))
    }
}

// ---------------------------------------------------------------------------
// deck_section_history
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckSectionHistoryArgs {
    pub deck_id: String,
    pub section_id: String,
}

pub struct DeckSectionHistoryTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckSectionHistoryTool {
    const NAME: &'static str = "deck_section_history";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "list";
    type Args = DeckSectionHistoryArgs;

    fn description(&self) -> String {
        "Read per-section revision history and author attribution for a Deck section.".into()
    }

    async fn call(&self, a: DeckSectionHistoryArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let hist = self
            .0
            .actor
            .ask(SectionHistoryMsg {
                deck_id: clean_deck_id(&a.deck_id),
                section_id: a.section_id,
                by: agent_principal(&cx),
            })
            .send()
            .await
            .map_err(map_doc_send_err)?;
        Ok(structured(format!("{} revision(s)", hist.len()), &hist))
    }
}

// ---------------------------------------------------------------------------
// deck_focus
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckFocusArgs {
    pub deck_id: String,
    /// Section ID or alias to focus; null clears focus.
    #[serde(default)]
    pub section_id: Option<String>,
}

pub struct DeckFocusTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckFocusTool {
    const NAME: &'static str = "deck_focus";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = DeckFocusArgs;

    fn description(&self) -> String {
        "Highlight/focus a specific section inside a collaborative Deck for the viewer.".into()
    }

    async fn call(&self, a: DeckFocusArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let deck_id = clean_deck_id(&a.deck_id);
        self.0
            .actor
            .ask(FocusSectionMsg {
                deck_id: deck_id.clone(),
                section_id: a.section_id.clone(),
                by: agent_principal(&cx),
            })
            .send()
            .await
            .map_err(map_doc_send_err)?;
        Ok(structured(
            format!("Focused {:?} on deck {}", a.section_id, deck_id),
            &json!({ "deck_id": deck_id, "section_id": a.section_id }),
        ))
    }
}

// ---------------------------------------------------------------------------
// deck_script_check
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckScriptCheckArgs {
    pub deck_id: String,
    /// Candidate Monty Python source to type-check and dry-run one collection step against.
    pub code: String,
}

pub struct DeckScriptCheckTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckScriptCheckTool {
    const NAME: &'static str = "deck_script_check";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = DeckScriptCheckArgs;

    fn description(&self) -> String {
        "Dry-run check candidate Deck script code before deck_script_propose: runs the exact approval-time type check + one collection step with stubbed model calls (no billed invoke calls, no writes, no backoff changes), requires no approval, and returns {ok, type_errors, exception, frame, bind_report}.".into()
    }

    async fn call(&self, a: DeckScriptCheckArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let deck_id = clean_deck_id(&a.deck_id);
        let res = self
            .0
            .actor
            .ask(ScriptCheckMsg {
                deck_id: deck_id.clone(),
                code: a.code,
                by: agent_principal(&cx),
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let bound_n = res
            .bind_report
            .iter()
            .filter(|b| b.status == BindStatus::Bound)
            .count();
        let issues_n = res
            .bind_report
            .iter()
            .filter(|b| matches!(b.status, BindStatus::MissingKey | BindStatus::Unsupported))
            .count();
        let text = if res.ok {
            format!(
                "Script check passed for deck {deck_id}: 0 type errors, 0 exceptions, bind_report(bound={bound_n}, issues={issues_n})."
            )
        } else if !res.type_errors.is_empty() {
            format!(
                "Script check failed for deck {deck_id}: {} type error(s): {}",
                res.type_errors.len(),
                res.type_errors[0].message
            )
        } else {
            format!(
                "Script check failed for deck {deck_id}: {}",
                res.exception.as_deref().unwrap_or("unknown error")
            )
        };
        Ok(structured(text, &res))
    }
}

// ---------------------------------------------------------------------------
// deck_script_propose
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckScriptProposeArgs {
    pub deck_id: String,
    /// Portable Monty Python source defining async `on_start(last_state)`, `on_step()`/`collect()`, and optional `on_action(action, args, ctx)`.
    pub code: String,
    /// Declared interactive actions accepted by `on_action`, each with a JSON Schema for `args`.
    #[serde(default)]
    pub declared_actions: Vec<DeclaredAction>,
    /// Optional owner-reviewed host triggers evaluated on `deck_metric(name, value, meta=None)` samples. Each trigger targets an existing owner-approved routine.
    #[serde(default)]
    pub triggers: Vec<TriggerSpec>,
    /// Execution mode: `oneshot`, `streaming`, or `hybrid`.
    #[serde(default = "default_hybrid")]
    pub mode: ScriptMode,
    /// Optional cadence interval in seconds.
    #[serde(default)]
    pub interval_secs: Option<u64>,
    /// Optional 5-field cron schedule for scheduled collection.
    #[serde(default)]
    pub schedule_cron: Option<String>,
    /// Short summary of what changed in this revision.
    #[serde(default)]
    pub change_summary: Option<String>,
}

fn default_hybrid() -> ScriptMode {
    ScriptMode::Hybrid
}

pub struct DeckScriptProposeTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckScriptProposeTool {
    const NAME: &'static str = "deck_script_propose";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = DeckScriptProposeArgs;

    fn description(&self) -> String {
        "Propose a Monty script revision (validate first with deck_script_check). Omitting interval_secs and schedule_cron preserves the Deck's existing cadence. Use deck_emit(payload, durable=True, section=...) for section-scoped last-good snapshots. Enters pending_review until owner approves (or auto-approves under owner Deck trust).".into()
    }

    async fn call(&self, a: DeckScriptProposeArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let rev = self
            .0
            .actor
            .ask(ProposeScriptMsg {
                deck_id: clean_deck_id(&a.deck_id),
                code: a.code,
                declared_actions: a.declared_actions,
                triggers: a.triggers,
                mode: a.mode,
                interval_secs: a.interval_secs,
                schedule_cron: a.schedule_cron,
                proposed_by: format!("session:{}", cx.session.0),
                change_summary: a
                    .change_summary
                    .unwrap_or_else(|| "proposed by agent".into()),
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let text = if rev.auto_approved {
            format!(
                "Proposed script rev {} for deck {} (status: approved, auto_approved under owner trust, {} trigger(s); digest {}).",
                rev.rev,
                rev.deck_id,
                rev.triggers.len(),
                rev.revision_sha256
            )
        } else {
            format!(
                "Proposed script rev {} for deck {} (status: pending_review, {} trigger(s)). Ask the owner to review and approve it in the Deck UI.",
                rev.rev,
                rev.deck_id,
                rev.triggers.len()
            )
        };
        Ok(structured(text, &rev))
    }
}

// ---------------------------------------------------------------------------
// deck_script_read
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckScriptReadArgs {
    pub deck_id: String,
    /// Specific revision number; omit for pending/active/latest.
    #[serde(default)]
    pub rev: Option<u64>,
}

pub struct DeckScriptReadTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckScriptReadTool {
    const NAME: &'static str = "deck_script_read";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = DeckScriptReadArgs;

    fn description(&self) -> String {
        "Read a Deck's Monty script revision, declared actions, schedule, and review status.".into()
    }

    async fn call(&self, a: DeckScriptReadArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let script = self
            .0
            .actor
            .ask(ReadScriptMsg {
                deck_id: clean_deck_id(&a.deck_id),
                rev: a.rev,
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let text = match &script {
            Some(s) => format!(
                "Deck {} script rev {} (status={:?}, mode={:?}, {} declared action(s))",
                s.deck_id,
                s.rev,
                s.status,
                s.mode,
                s.declared_actions.len()
            ),
            None => "No script revision exists for this Deck yet.".into(),
        };
        Ok(structured(text, &script))
    }
}

// ---------------------------------------------------------------------------
// deck_script_run
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckScriptRunArgs {
    pub deck_id: String,
}

pub struct DeckScriptRunTool(DecksTools);

async fn run_once_with_report(
    tools: &DecksTools,
    deck_id: String,
    by: Principal,
) -> anyhow::Result<ToolOutput> {
    let run_res = tools
        .actor
        .ask(RuntimeControlMsg {
            deck_id: deck_id.clone(),
            op: RuntimeControlOp::RunOnce,
        })
        .send()
        .await;

    let (status_opt, error_opt) = match run_res {
        Ok(st) => (Some(st), None),
        Err(kameo::error::SendError::HandlerError(msg)) => (None, Some(msg)),
        Err(e) => anyhow::bail!("{e}"),
    };

    let detail = match tools
        .actor
        .ask(GetDeck {
            deck_id: deck_id.clone(),
            by,
        })
        .send()
        .await
    {
        Ok(d) => d,
        Err(e) => {
            if let Some(err) = error_opt {
                anyhow::bail!("{err}");
            }
            anyhow::bail!("{e}");
        }
    };

    let status = status_opt.unwrap_or(detail.runtime);
    let frame = match (&detail.live_frame, &detail.last_snapshot) {
        (Some(lf), Some(snap)) => {
            if (lf.run_epoch, lf.seq) >= (snap.run_epoch, snap.seq) {
                Some(lf.data.clone())
            } else {
                Some(snap.data.clone())
            }
        }
        (Some(lf), None) => Some(lf.data.clone()),
        (None, Some(snap)) => Some(snap.data.clone()),
        (None, None) => None,
    };
    let payload = RunOnceToolResult {
        status,
        frame,
        bind_report: detail.bind_report,
        error: error_opt.clone(),
    };
    if let Some(err) = error_opt {
        let text = format!(
            "RunOnce failed on deck {} (stale={}): {}",
            payload.status.deck_id, payload.status.stale, err
        );
        return Ok(ToolOutput {
            structured: serde_json::to_value(&payload).ok(),
            ..ToolOutput::err(text)
        });
    }
    let text = format!(
        "Executed one step on deck {} (state={:?}, step_count={}, stale={}, bound={}/{})",
        payload.status.deck_id,
        payload.status.state,
        payload.status.step_count,
        payload.status.stale,
        payload
            .bind_report
            .iter()
            .filter(|b| b.status == BindStatus::Bound)
            .count(),
        payload.bind_report.len()
    );
    Ok(structured(text, &payload))
}

#[async_trait::async_trait]
impl Tool for DeckScriptRunTool {
    const NAME: &'static str = "deck_script_run";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = DeckScriptRunArgs;

    fn description(&self) -> String {
        "Run one bounded collection step immediately on an APPROVED Deck script (returns status, frame, bind_report, error). Use deck_script_check to test unapproved code.".into()
    }

    async fn call(&self, a: DeckScriptRunArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        run_once_with_report(&self.0, clean_deck_id(&a.deck_id), agent_principal(&cx)).await
    }
}

// ---------------------------------------------------------------------------
// deck_runtime
// ---------------------------------------------------------------------------

/// Subset of runtime lifecycle operations permitted for agent tools (229 B3).
/// Agents may pause, stop, or request a single `run_once` step on an already
/// owner-approved revision, but NEVER `start` or `resume` recurring/streaming execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentRuntimeOp {
    Pause,
    Stop,
    RunOnce,
}

impl From<AgentRuntimeOp> for RuntimeControlOp {
    fn from(op: AgentRuntimeOp) -> Self {
        match op {
            AgentRuntimeOp::Pause => RuntimeControlOp::Pause,
            AgentRuntimeOp::Stop => RuntimeControlOp::Stop,
            AgentRuntimeOp::RunOnce => RuntimeControlOp::RunOnce,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckRuntimeArgs {
    pub deck_id: String,
    /// Lifecycle operation: `pause`, `stop`, or `run_once`. Recurring `start`/`resume` require an explicit human owner action.
    pub op: AgentRuntimeOp,
}

pub struct DeckRuntimeTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckRuntimeTool {
    const NAME: &'static str = "deck_runtime";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = DeckRuntimeArgs;

    fn description(&self) -> String {
        "Control a Deck's runtime (`pause`, `stop`, `run_once`). `run_once` executes an approved script and returns {frame, bind_report, error}; recurring `start`/`resume` require human owner control. Use deck_script_check for unapproved code.".into()
    }

    async fn call(&self, a: DeckRuntimeArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let deck_id = clean_deck_id(&a.deck_id);
        if a.op == AgentRuntimeOp::RunOnce {
            return run_once_with_report(&self.0, deck_id, agent_principal(&cx)).await;
        }
        let op: RuntimeControlOp = a.op.into();
        let status = self
            .0
            .actor
            .ask(RuntimeControlMsg { deck_id, op })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(structured(
            format!(
                "Deck {} runtime op {:?} -> state={:?}, epoch={}, checkout_alive={}",
                status.deck_id, op, status.state, status.run_epoch, status.checkout_alive
            ),
            &status,
        ))
    }
}

// ---------------------------------------------------------------------------
// deck_interact
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckInteractArgs {
    pub deck_id: String,
    /// Declared action name.
    pub action: String,
    /// JSON object matching the action's declared JSON Schema.
    #[serde(default = "default_empty_obj")]
    pub args: Value,
    /// Optional idempotency key (auto-generated if omitted).
    #[serde(default)]
    pub request_id: Option<String>,
    /// Optional active script revision fence.
    #[serde(default)]
    pub expected_rev: Option<u64>,
}

fn default_empty_obj() -> Value {
    json!({})
}

pub struct DeckInteractTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckInteractTool {
    const NAME: &'static str = "deck_interact";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    type Args = DeckInteractArgs;

    fn description(&self) -> String {
        "Invoke a declared interactive action on a Deck's live Monty checkout. Validates args against the declared JSON Schema and returns the private result.".into()
    }

    async fn call(&self, a: DeckInteractArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let resp = self
            .0
            .actor
            .ask(InteractMsg {
                deck_id: clean_deck_id(&a.deck_id),
                request_id: a.request_id.unwrap_or_default(),
                caller_id: format!("agent:{}", cx.session.0),
                action: a.action,
                args: a.args,
                expected_rev: a.expected_rev,
                timeout_ms: None,
                allow_mutating: true,
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let text = if resp.ok {
            format!(
                "Action {:?} succeeded (private={}, cached={})",
                resp.action, resp.private, resp.cached
            )
        } else {
            format!(
                "Action {:?} failed ({:?}): {}",
                resp.action,
                resp.error_code,
                resp.error.as_deref().unwrap_or("unknown error")
            )
        };
        Ok(structured(text, &resp))
    }
}

// ---------------------------------------------------------------------------
// deck_render
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DeckRenderArgs {
    /// Deck ID (or `/decks/<id>` / `theuth://decks/<id>`).
    pub deck_id: String,
    /// Optional section ID or alias (e.g. `s1`) to render only one section. Omit to render all active sections (capped at 12).
    #[serde(default)]
    pub section_id: Option<String>,
    /// Offscreen render width in CSS px (`240..=1600`, default `960`).
    #[serde(default)]
    pub width: Option<u32>,
    /// Appearance palette (`dark` or `light`). Default: the connected client's current appearance.
    #[serde(default)]
    pub appearance: Option<crate::render::Appearance>,
}

pub struct DeckRenderTool(DecksTools);

#[async_trait::async_trait]
impl Tool for DeckRenderTool {
    const NAME: &'static str = "deck_render";
    const RISK: Risk = Risk::ReadOnly;
    const DIRECT: bool = true;
    const RETURNS: &'static str = "dict";
    type Args = DeckRenderArgs;

    fn description(&self) -> String {
        "Render a live Deck's sections offscreen in the connected desktop/web app WITHOUT borrowing the user's screen, and return per-section PNG screenshots (attached as images), console/render errors (json-render validation, OpenUI parse/runtime, HTML `kind:\"error\"`), bind status, rendered height, plus the deck-level `runtime_summary`. Capped at 12 sections per call (pass `section_id` to focus one section); `width` 240–1600 (default 960). Fails fast with \"no renderer connected\" when no desktop or web client is open."
            .into()
    }

    async fn call(&self, a: DeckRenderArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let width = a.width.unwrap_or(crate::render::DEFAULT_WIDTH);
        if !crate::render::WIDTH.contains(&width) {
            return Ok(ToolOutput::err(format!(
                "deck_render: width must be {}–{} (got {width})",
                crate::render::WIDTH.start(),
                crate::render::WIDTH.end()
            )));
        }

        let deck_id = clean_deck_id(&a.deck_id);
        let detail = self
            .0
            .actor
            .ask(GetDeck {
                deck_id: deck_id.clone(),
                by: agent_principal(&cx),
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;

        let (sections, total_matching) =
            match crate::render::select_sections(&detail, a.section_id.as_deref()) {
                Ok(v) => v,
                Err(msg) => return Ok(ToolOutput::err(msg)),
            };

        let image_dir = cx.resources.dir("images").join(cx.session.to_string());
        if sections.is_empty() {
            return Ok(crate::render::build_tool_output(
                &detail,
                &sections,
                total_matching,
                width,
                None,
                Vec::new(),
                &image_dir,
            ));
        }

        let req = crate::render::RenderRequest {
            session: cx.session,
            deck_id: detail.doc.doc_id.clone(),
            title: detail.doc.title.clone(),
            width,
            appearance: a.appearance,
            frame: crate::render::latest_frame(&detail),
            last_frame_at: detail.runtime_summary.last_frame_at.clone(),
            runtime: detail.runtime.clone(),
            active_script: detail.active_script.clone(),
            sections: sections.clone(),
        };

        let out = match crate::render::render(&self.0.rt, req).await {
            crate::render::Outcome::Done {
                sections: rendered,
                client,
            } => crate::render::build_tool_output(
                &detail,
                &sections,
                total_matching,
                width,
                Some(client),
                rendered,
                &image_dir,
            ),
            crate::render::Outcome::NoRenderer => ToolOutput::err(crate::render::NO_RENDERER_MSG),
            crate::render::Outcome::Failed(reason) => {
                ToolOutput::err(format!("deck_render: {reason}"))
            }
            crate::render::Outcome::Cancelled => ToolOutput::err("deck_render: cancelled"),
            crate::render::Outcome::TimedOut => ToolOutput::err(
                "deck_render: render timed out after 20 s waiting for the client to finish capturing sections",
            ),
        };
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// show_deck
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ShowDeckArgs {
    /// Deck ID to open in the desktop UI.
    pub deck_id: String,
    /// Optional pane placement hint (`beside`, `tab`, `replace`, `right`, `left`, `top`, `bottom`).
    #[serde(default)]
    pub placement: Option<PanePlacement>,
}

pub struct ShowDeckTool(DecksTools);

#[async_trait::async_trait]
impl Tool for ShowDeckTool {
    const NAME: &'static str = "show_deck";
    const RISK: Risk = Risk::ReadOnly;
    const DIRECT: bool = true;
    const RETURNS: &'static str = "dict";
    type Args = ShowDeckArgs;

    fn description(&self) -> String {
        "Open a Deck in the desktop workspace UI (`/decks/<id>`).".into()
    }

    async fn call(&self, a: ShowDeckArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let deck_id = clean_deck_id(&a.deck_id);
        let detail = self
            .0
            .actor
            .ask(GetDeck {
                deck_id: deck_id.clone(),
                by: agent_principal(&cx),
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let path = format!("/decks/{deck_id}");
        match layout::call(
            &self.0.rt,
            cx.session,
            LayoutOp::OpenView {
                path: path.clone(),
                title: Some(detail.doc.title.clone()),
                placement: a.placement.or(Some(PanePlacement::Beside)),
                target: None,
                focus: Some(true),
            },
        )
        .await
        {
            Outcome::Done(mut result) => {
                let pane = result["pane"].as_str().unwrap_or("?").to_owned();
                let shown_path = result["path"].as_str().unwrap_or(&path).to_owned();
                let shown_title = result["title"]
                    .as_str()
                    .unwrap_or(&detail.doc.title)
                    .to_owned();
                let reused = result["reused"].as_bool().unwrap_or(false);
                if let Some(obj) = result.as_object_mut() {
                    obj.entry("deck_id".to_owned())
                        .or_insert_with(|| json!(deck_id));
                    obj.entry("title".to_owned())
                        .or_insert_with(|| json!(shown_title));
                    obj.entry("path".to_owned())
                        .or_insert_with(|| json!(shown_path));
                }
                let content = layout::view_receipt(&shown_title, &shown_path, &pane, reused);
                Ok(ToolOutput {
                    structured: Some(result),
                    ..ToolOutput::ok(content)
                })
            }
            Outcome::Failed(reason) => Ok(ToolOutput::err(format!("show_deck: {reason}"))),
            Outcome::NoClient => Ok(ToolOutput::err("show_deck: no desktop app connected")),
            Outcome::TimedOut => Ok(ToolOutput::err(
                "show_deck: timed out waiting for the desktop app to answer",
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// frontpage_search (design doc 249 §9.6)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct FrontpageSearchArgs {
    /// Search words (titles, summaries, headlines, sentences); omit to list newest first.
    #[serde(default)]
    pub query: Option<String>,
    /// Deck id or `theuth://decks/<id>` link; omit to search every readable front-page deck.
    #[serde(default)]
    pub deck: Option<String>,
    /// Filter kind: `"item"`, `"story"`, or `"edition"`; omit for items and stories.
    #[serde(default)]
    pub kind: Option<String>,
    /// Filter by feed display name or URL substring.
    #[serde(default)]
    pub feed: Option<String>,
    /// Lower time bound: RFC 3339 timestamp or shorthand like `"24h"` / `"7d"`.
    #[serde(default)]
    pub since: Option<String>,
    /// Upper time bound: RFC 3339 timestamp or shorthand.
    #[serde(default)]
    pub until: Option<String>,
    /// `true`: only items cited in an edition; `false`: only uncited items ("also in your feeds").
    #[serde(default)]
    pub cited: Option<bool>,
    /// Maximum rows to return (default 20, max 100).
    #[serde(default)]
    pub limit: Option<usize>,
}

pub struct FrontpageSearchTool(DecksTools);

#[async_trait::async_trait]
impl Tool for FrontpageSearchTool {
    const NAME: &'static str = "frontpage_search";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = FrontpageSearchArgs;

    fn description(&self) -> String {
        "Search or list front-page deck stories, items, and editions across readable front-page \
         decks. Returns {rows, total, searched, kept_days}. With no query, lists newest first. \
         Every row's `ref` resolves with frontpage_get()."
            .to_owned()
    }

    async fn call(&self, a: FrontpageSearchArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let res = self
            .0
            .actor
            .ask(FrontpageSearchMsg {
                query: FrontpageSearchQuery {
                    query: a.query,
                    deck: a.deck,
                    kind: a.kind,
                    feed: a.feed,
                    since: a.since,
                    until: a.until,
                    cited: a.cited,
                    limit: a.limit,
                },
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let text = if res.rows.is_empty() {
            format!(
                "No front-page matches across {} deck(s).",
                res.searched.len()
            )
        } else {
            res.rows
                .iter()
                .map(|r| format!("- [{}] {} ({}) — {}", r.kind, r.title, r.deck, r.ref_link))
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ok(ToolOutput {
            is_error: false,
            structured: serde_json::to_value(&res).ok(),
            ..ToolOutput::ok(text)
        })
    }
}

// ---------------------------------------------------------------------------
// frontpage_get (design doc 249 §9.6)
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct FrontpageGetArgs {
    /// Front-page link (`theuth://decks/<deck>/(editions/<n>|stories/<st-id>[@<n>]|items/<it-id>)`),
    /// attachment id (`<deck>/stories/<st-id>@<n>`), or bare `st-`/`it-` id.
    #[serde(rename = "ref")]
    pub ref_link: String,
}

pub struct FrontpageGetTool(DecksTools);

#[async_trait::async_trait]
impl Tool for FrontpageGetTool {
    const NAME: &'static str = "frontpage_get";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    type Args = FrontpageGetArgs;

    fn description(&self) -> String {
        "Read one front-page story, item, or edition with full provenance, feeds, sources, \
         summary, and edition sentences citing it. Accepts a theuth:// link, attachment id, or \
         bare st-/it- id. Never raises for not_found, forbidden, or invalid_ref."
            .to_owned()
    }

    async fn call(&self, a: FrontpageGetArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let res = self
            .0
            .actor
            .ask(FrontpageGetMsg {
                raw_ref: a.ref_link,
            })
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let text = match &res {
            crate::frontpage::FrontpageGetResult::Story {
                headline,
                ref_link,
                items,
                ..
            } => format!("Story: {headline} ({ref_link}, {} items)", items.len()),
            crate::frontpage::FrontpageGetResult::Item {
                title,
                ref_link,
                link,
                ..
            } => format!("Item: {title} ({ref_link} -> {link})"),
            crate::frontpage::FrontpageGetResult::Edition { n, at, stories, .. } => {
                format!("Edition {n} ({at}, {} stories)", stories.len())
            }
            crate::frontpage::FrontpageGetResult::Error {
                status,
                ref_link,
                why,
            } => format!("frontpage_get {status} for {ref_link}: {why}"),
        };
        Ok(ToolOutput {
            is_error: false,
            structured: serde_json::to_value(&res).ok(),
            ..ToolOutput::ok(text)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::clean_deck_id;

    #[test]
    fn clean_deck_id_strips_prefix_fragment_and_frontpage_subpaths() {
        assert_eq!(
            clean_deck_id("fp7cq2mz9x4kd1rw8tbn3e6hya"),
            "fp7cq2mz9x4kd1rw8tbn3e6hya"
        );
        assert_eq!(clean_deck_id("theuth://decks/d-1#sec-overview"), "d-1");
        assert_eq!(clean_deck_id("/decks/d-1#sec-1"), "d-1");
        assert_eq!(clean_deck_id("deck:d-1"), "d-1");
        assert_eq!(
            clean_deck_id("theuth://decks/fp7cq2mz9x4kd1rw8tbn3e6hya/editions/41"),
            "fp7cq2mz9x4kd1rw8tbn3e6hya"
        );
        assert_eq!(
            clean_deck_id("theuth://decks/fp7cq2mz9x4kd1rw8tbn3e6hya/stories/st-8e41c0a2d7@41"),
            "fp7cq2mz9x4kd1rw8tbn3e6hya"
        );
        assert_eq!(
            clean_deck_id("/decks/fp7cq2mz9x4kd1rw8tbn3e6hya/items/it-5f0b9e13c2a47d68"),
            "fp7cq2mz9x4kd1rw8tbn3e6hya"
        );
        assert_eq!(
            clean_deck_id("fp7cq2mz9x4kd1rw8tbn3e6hya/stories/st-8e41c0a2d7"),
            "fp7cq2mz9x4kd1rw8tbn3e6hya"
        );
    }
}
