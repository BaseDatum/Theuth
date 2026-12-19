//! The catalogue (158 §12.4, Amendment A2): every tool is one thin call into an engine RPC
//! through [`Rpc`], the same list over HTTP and `t mcp`. Lists page in the catalogue (`limit`
//! ≤ 200, opaque cursors, never a time budget); Private sessions are dropped from the session
//! and artifact tools (§12.5); results pass the vault's redaction like tool output; every call
//! appends one audit line.

use std::io::Read as _;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use rmcp::handler::server::common::schema_for_type;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListResourcesResult, ListToolsResult, MetaObject, PaginatedRequestParams,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData, ServerHandler};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::audit::{Audit, args_sha256};
use crate::{AuditLine, Rpc, RpcError};

/// Default page size; `limit` is clamped to [`MAX_LIMIT`].
pub const DEFAULT_LIMIT: u32 = 50;
/// 158 §12.4: no list returns more than this per call.
pub const MAX_LIMIT: u32 = 200;

/// 246 §5: MCP App resource URI for theuth's json-render renderer.
pub const JSON_RENDER_RESOURCE_URI: &str = "ui://theuth/json-render.html";
/// 246 §2: SEP-1865 MCP App MIME type.
pub const MCP_APP_MIME_TYPE: &str = "text/html;profile=mcp-app";
/// 246 §5: compiled single-file HTML bundle for `ui://theuth/json-render.html`
/// (`assets/json-render.html`, gzipped by `build.rs`), inflated once on first use.
pub fn json_render_html() -> &'static str {
    static HTML: LazyLock<String> = LazyLock::new(|| {
        let gz: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/json-render.html.gz"));
        let mut html = String::new();
        flate2::read::GzDecoder::new(gz)
            .read_to_string(&mut html)
            .expect("build.rs gzipped the UTF-8 json-render.html");
        html
    });
    &HTML
}
/// 246 §5: catalog components excluded from `render_ui` (3D artifacts & Deck-only controls).
pub const RENDER_UI_EXCLUDED_COMPONENTS: [&str; 5] = [
    "Model3D",
    "Scene3D",
    "ActionButton",
    "StreamControls",
    "ResultBanner",
];

/// What `ServerConfig.instructions` says (158 §12.4: route to the smallest tool).
pub const INSTRUCTIONS: &str = "theuth's data on this machine: meetings (transcripts, summaries, briefs), \
briefs, knowledge, documents, notebooks, sessions, tasks, artifacts, calendar. \
Search first (`meeting_search`, `knowledge_search`, `brief_search`, `notebook_search`), then read one item \
(`meeting_summary` before `meeting_transcript`; `knowledge_get`, `doc_markdown`). Lists page: pass the \
`next_cursor` you got back as `cursor`. Write tools change the user's data at once; there is no undo here.";

/// The server: one engine client, one transport label, the audit file, the vault for redaction.
/// It runs only inside the engine (HTTP directly; stdio through `mcp_server_call`), so every result
/// passes the same redaction and the same audit file.
#[derive(Clone)]
pub struct Catalog {
    rpc: Arc<dyn Rpc>,
    transport: &'static str,
    audit: Audit,
    vault: Arc<secrets::Vault>,
}

// ---- argument shapes -------------------------------------------------------------------------

/// No arguments.
#[derive(Deserialize, JsonSchema)]
struct NoArgs {}

// Paging, shared by every list (a plain comment: flattened, its doc would replace the tool's).
#[derive(Deserialize, JsonSchema, Default)]
struct Page {
    /// Items per page, 1..=200 (default 50).
    limit: Option<u32>,
    /// `next_cursor` from the previous page; omit for the first page.
    cursor: Option<String>,
}

impl Page {
    fn limit(&self) -> usize {
        self.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize
    }
    fn offset(&self) -> usize {
        self.cursor
            .as_deref()
            .and_then(|c| c.parse().ok())
            .unwrap_or(0)
    }
    /// How many rows to ask an RPC with its own `limit` for: one past the page, so `slice` can
    /// tell whether a next page exists.
    fn fetch(&self) -> u32 {
        (self.offset() + self.limit() + 1) as u32
    }
    /// `{items, next_cursor}` over the full list; `next_cursor` only when more rows exist.
    fn slice(&self, items: Vec<Value>) -> Value {
        let (off, lim) = (self.offset(), self.limit());
        let more = items.len() > off + lim;
        let page: Vec<Value> = items.into_iter().skip(off).take(lim).collect();
        json!({ "items": page, "next_cursor": more.then(|| (off + lim).to_string()) })
    }
}

#[derive(Deserialize, JsonSchema)]
struct Id {
    /// The item's id.
    id: String,
}

#[derive(Deserialize, JsonSchema)]
struct MeetingList {
    /// Only meetings of this project.
    project: Option<String>,
    /// Only meetings started at or after this RFC 3339 time.
    since: Option<String>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
struct TranscriptArgs {
    /// Meeting id.
    id: String,
    /// Index of the first segment (default 0; the previous page's `next`).
    from_seg: Option<u32>,
    /// Segments per page, 1..=200 (default 200).
    limit: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
struct Query {
    /// Full-text query.
    query: String,
    /// Max hits (default 10, at most 50).
    limit: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
struct BriefList {
    /// Only briefs carrying this tag.
    tag: Option<String>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
struct KnowledgeList {
    /// Id prefix, e.g. `decisions/`.
    prefix: Option<String>,
    /// `fact | entity | decision | procedure | project`.
    #[serde(rename = "type")]
    type_: Option<String>,
    /// Only concepts with this tag.
    tag: Option<String>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
struct DocList {
    /// Document kind.
    kind: Option<document::DocKind>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
struct NotebookList {
    /// Include archived notebooks.
    archived: Option<bool>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
struct NotebookItems {
    /// Notebook id.
    notebook: String,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
struct NotebookSearch {
    /// Full-text query over notebook blocks.
    query: String,
    /// Restrict to these notebook ids.
    notebooks: Option<Vec<String>>,
    /// Max hits (default 10).
    limit: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
struct SessionList {
    /// Only sessions of this project.
    project: Option<String>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
struct SessionRead {
    /// Session id.
    id: String,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
struct TaskList {
    #[serde(flatten)]
    filter: tasks::TaskFilter,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
struct ArtifactList {
    /// Only this session's artifacts.
    session: Option<String>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
struct Window {
    /// RFC 3339 start of the window.
    from: String,
    /// RFC 3339 end of the window.
    to: String,
}

/// The meeting recorder's payload types; plain JSON in builds without it (the lite `t`, whose
/// catalogue drops those rows: [`is_meeting_row`]).
#[cfg(feature = "meeting")]
type EditOp = meeting::EditOp;
#[cfg(not(feature = "meeting"))]
type EditOp = Value;
#[cfg(feature = "meeting")]
type CachedBriefPut = meeting::CachedBriefPut;
#[cfg(not(feature = "meeting"))]
type CachedBriefPut = Value;

/// Rows the meeting recorder serves (meetings, cached briefs, calendars): absent from the
/// catalogue of a build without it, so a client never sees a tool the engine cannot answer.
#[cfg_attr(feature = "meeting", allow(dead_code))]
fn is_meeting_row(name: &str) -> bool {
    name.starts_with("meeting_") || name.starts_with("brief_") || name.starts_with("calendar_")
}

#[derive(Deserialize, JsonSchema)]
struct MeetingEdit {
    /// Meeting id.
    id: String,
    /// Edits, applied all-or-none.
    ops: Vec<EditOp>,
}

#[derive(Deserialize, JsonSchema)]
struct SetProject {
    /// Meeting id.
    id: String,
    /// Project label; omit to clear.
    project: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct SetEvent {
    /// Meeting id.
    id: String,
    /// Calendar event id (`source:uid:recurrence_id`); omit to clear.
    event: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct SetTemplate {
    /// Meeting id.
    id: String,
    /// Template slug (`meeting_templates` lists them in the UI).
    template: String,
}

#[derive(Deserialize, JsonSchema)]
struct DocCreate {
    /// Title of the new note.
    title: String,
    /// Initial markdown body.
    markdown: Option<String>,
    /// File it under this project (the chats' project label); omitted = ungrouped.
    #[serde(default)]
    project: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct Rename {
    /// Document id.
    id: String,
    /// New title.
    title: String,
}

#[derive(Deserialize, JsonSchema)]
struct DocProject {
    /// Document id (a note or board).
    id: String,
    /// Project label; omitted or empty clears it.
    #[serde(default)]
    project: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct TaskUpdate {
    /// Task id.
    id: String,
    #[serde(flatten)]
    patch: tasks::TaskPatch,
}

#[derive(Deserialize, JsonSchema)]
struct TaskMove {
    /// Task id.
    id: String,
    /// Target state.
    state: tasks::TaskState,
    /// Why, shown in the task's thread.
    note: Option<String>,
    /// For `done` from `review`: the next task's number.
    next: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
struct TaskComment {
    /// Task id.
    id: String,
    /// Comment text.
    text: String,
}

#[derive(Deserialize, JsonSchema)]
struct SourceAdd {
    /// Display name.
    name: String,
    /// `https://` or `webcal://` ICS address.
    url: String,
}

#[derive(Deserialize)]
struct RenderUiArgs {
    spec: Value,
    #[serde(default)]
    title: Option<String>,
}

// ---- the table ---------------------------------------------------------------------------------

/// One catalogue row: `(name, description, input schema, read-only)`.
type Row = (
    &'static str,
    &'static str,
    Arc<serde_json::Map<String, Value>>,
    bool,
);

/// The rows, in the order clients see.
fn table() -> Vec<Row> {
    #[cfg_attr(feature = "meeting", allow(unused_mut))]
    let mut rows = all_rows();
    #[cfg(not(feature = "meeting"))]
    rows.retain(|r| !is_meeting_row(r.0));
    rows
}

/// Every row this crate knows, before [`table`] drops the ones the build cannot serve.
fn all_rows() -> Vec<Row> {
    vec![
        (
            "meeting_list",
            "Recorded meetings, newest first (summaries: id, title, started_at, state, project). Use `meeting_search` to find one by words.",
            schema_for_type::<MeetingList>(),
            true,
        ),
        (
            "meeting_get",
            "One meeting's manifest: title, times, process, calendar event, project, template, note document.",
            schema_for_type::<Id>(),
            true,
        ),
        (
            "meeting_transcript",
            "A page of transcript segments (speaker, t0_ms, t1_ms, text). Read `meeting_summary` first; this is long.",
            schema_for_type::<TranscriptArgs>(),
            true,
        ),
        (
            "meeting_summary",
            "The meeting's summary markdown (decisions, action items, open questions). Start here for any meeting.",
            schema_for_type::<Id>(),
            true,
        ),
        (
            "meeting_briefs",
            "The in-meeting briefs (title + bullets) a meeting produced.",
            schema_for_type::<Id>(),
            true,
        ),
        (
            "meeting_search",
            "Full-text search over meeting titles and transcripts; hits carry a snippet and the meeting summary row.",
            schema_for_type::<Query>(),
            true,
        ),
        (
            "meeting_speakers",
            "Enrolled speaker profiles (names, sample counts; never embeddings).",
            schema_for_type::<NoArgs>(),
            true,
        ),
        (
            "brief_search",
            "Full-text search over cached briefs.",
            schema_for_type::<Query>(),
            true,
        ),
        (
            "brief_get",
            "One cached brief by id.",
            schema_for_type::<Id>(),
            true,
        ),
        (
            "brief_list",
            "Cached briefs, newest first, optionally by tag.",
            schema_for_type::<BriefList>(),
            true,
        ),
        (
            "knowledge_search",
            "Semantic + full-text search over the knowledge base; hits carry a snippet. Use `knowledge_get` for the whole note.",
            schema_for_type::<Query>(),
            true,
        ),
        (
            "knowledge_get",
            "One knowledge concept: metadata, text, links.",
            schema_for_type::<Id>(),
            true,
        ),
        (
            "knowledge_list",
            "Knowledge concepts by id prefix, type or tag (metadata only).",
            schema_for_type::<KnowledgeList>(),
            true,
        ),
        (
            "doc_list",
            "Documents (notes, meeting notes, artifacts, notebooks…), newest first; `doc_markdown` reads one.",
            schema_for_type::<DocList>(),
            true,
        ),
        (
            "doc_markdown",
            "A document's content as markdown.",
            schema_for_type::<Id>(),
            true,
        ),
        (
            "notebook_list",
            "Notebooks with their source, note and chat counts.",
            schema_for_type::<NotebookList>(),
            true,
        ),
        (
            "notebook_items",
            "A notebook's items (sources, notes, sessions, artifacts), oldest first.",
            schema_for_type::<NotebookItems>(),
            true,
        ),
        (
            "notebook_search",
            "Block-level search inside notebooks; hits carry heading and snippet.",
            schema_for_type::<NotebookSearch>(),
            true,
        ),
        (
            "session_list",
            "Chat sessions (title, project, model, times), newest first. Private sessions are never listed.",
            schema_for_type::<SessionList>(),
            true,
        ),
        (
            "session_read",
            "A page of one session's history (user, assistant, tool entries). Private sessions are refused.",
            schema_for_type::<SessionRead>(),
            true,
        ),
        (
            "task_list",
            "Tasks, oldest first, filtered by owner, state or project.",
            schema_for_type::<TaskList>(),
            true,
        ),
        ("task_get", "One task by id.", schema_for_type::<Id>(), true),
        (
            "artifact_list",
            "Artifact metadata (name, kind, mime, bytes, session); artifacts of Private sessions are dropped.",
            schema_for_type::<ArtifactList>(),
            true,
        ),
        (
            "calendar_events",
            "Calendar events overlapping a window, start ascending.",
            schema_for_type::<Window>(),
            true,
        ),
        (
            "calendar_sources",
            "Calendar sources (macOS Calendar, ICS subscriptions) with their last fetch state.",
            schema_for_type::<NoArgs>(),
            true,
        ),
        (
            "meeting_edit",
            "Edit a meeting transcript: relabel/rename/merge/split segments, fix text, enroll a speaker, mark reviewed. All-or-none.",
            schema_for_type::<MeetingEdit>(),
            false,
        ),
        (
            "meeting_set_project",
            "Set or clear a meeting's project label.",
            schema_for_type::<SetProject>(),
            false,
        ),
        (
            "meeting_set_event",
            "Link a meeting to a calendar event, or unlink it.",
            schema_for_type::<SetEvent>(),
            false,
        ),
        (
            "meeting_set_template",
            "Set the notes template a meeting is summarised with.",
            schema_for_type::<SetTemplate>(),
            false,
        ),
        (
            "doc_create",
            "Create a note document with optional markdown, optionally filed under a project.",
            schema_for_type::<DocCreate>(),
            false,
        ),
        (
            "doc_set_project",
            "File a note or board under a project (the chats' project label), or clear it.",
            schema_for_type::<DocProject>(),
            false,
        ),
        (
            "doc_rename",
            "Rename a note document.",
            schema_for_type::<Rename>(),
            false,
        ),
        (
            "doc_delete",
            "Move a note document to the trash.",
            schema_for_type::<Id>(),
            false,
        ),
        (
            "knowledge_put",
            "Create or replace a knowledge concept (id, type, title, tags, body).",
            schema_for_type::<knowledge::Put>(),
            false,
        ),
        (
            "knowledge_delete",
            "Delete a knowledge concept.",
            schema_for_type::<Id>(),
            false,
        ),
        (
            "task_create",
            "Create a task (title, brief, owner, state…).",
            schema_for_type::<tasks::TaskCreate>(),
            false,
        ),
        (
            "task_update",
            "Patch a task's fields.",
            schema_for_type::<TaskUpdate>(),
            false,
        ),
        (
            "task_move",
            "Move a task to another state (backlog, todo, doing, review, blocked, done, cancelled).",
            schema_for_type::<TaskMove>(),
            false,
        ),
        (
            "task_comment",
            "Append a comment to a task's thread.",
            schema_for_type::<TaskComment>(),
            false,
        ),
        (
            "brief_put",
            "Create (no id) or update a cached brief.",
            schema_for_type::<CachedBriefPut>(),
            false,
        ),
        (
            "brief_delete",
            "Delete a cached brief.",
            schema_for_type::<Id>(),
            false,
        ),
        (
            "calendar_source_add",
            "Subscribe to an ICS calendar address.",
            schema_for_type::<SourceAdd>(),
            false,
        ),
        (
            "calendar_source_delete",
            "Remove a calendar source.",
            schema_for_type::<Id>(),
            false,
        ),
        (
            "calendar_source_refresh",
            "Fetch a calendar source now.",
            schema_for_type::<Id>(),
            false,
        ),
    ]
}

/// 246 §5: compact component list filtered to the 57 components supported by `render_ui`.
pub fn render_ui_compact() -> String {
    surface::catalog_compact()
        .split(" · ")
        .filter(|entry| {
            let name = entry.split('(').next().unwrap_or(entry);
            !RENDER_UI_EXCLUDED_COMPONENTS.contains(&name)
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// 246 §5: JSON Schema of `render_ui`'s arguments (`{ spec, title? }`), with `$defs` hoisted to
/// the root so every `#/$defs/…` pointer resolves cleanly and the 5 excluded components removed.
fn render_ui_input_schema() -> Arc<Map<String, Value>> {
    static SCHEMA: LazyLock<Arc<Map<String, Value>>> = LazyLock::new(|| {
        let mut spec_schema = surface::catalog_schema();
        let defs_key = if spec_schema.get("$defs").is_some() {
            "$defs"
        } else {
            "definitions"
        };
        let mut defs = spec_schema
            .as_object_mut()
            .and_then(|o| o.remove(defs_key))
            .unwrap_or_else(|| json!({}));
        for def_name in ["Element", "Component"] {
            if let Some(one_of) = defs
                .get_mut(def_name)
                .and_then(|c| c.get_mut("oneOf"))
                .and_then(Value::as_array_mut)
            {
                one_of.retain(|variant| {
                    let name = variant
                        .get("properties")
                        .and_then(|p| p.get("type"))
                        .and_then(|t| t.get("const"))
                        .and_then(Value::as_str);
                    !name.is_some_and(|n| RENDER_UI_EXCLUDED_COMPONENTS.contains(&n))
                });
            }
        }
        if let Some(defs_map) = defs.as_object_mut() {
            let prefix = format!("#/{defs_key}/");
            let mut reachable = std::collections::HashSet::new();
            let mut queue = std::collections::VecDeque::new();
            collect_refs(&spec_schema, &prefix, &mut reachable, &mut queue);
            while let Some(name) = queue.pop_front() {
                if let Some(def) = defs_map.get(&name) {
                    collect_refs(def, &prefix, &mut reachable, &mut queue);
                }
            }
            defs_map.retain(|k, _| reachable.contains(k));
        }
        if let Some(obj) = spec_schema.as_object_mut() {
            obj.remove("$schema");
        }
        let mut root = Map::new();
        root.insert("type".into(), json!("object"));
        root.insert("required".into(), json!(["spec"]));
        root.insert(
            "properties".into(),
            json!({
                "spec": spec_schema,
                "title": {
                    "type": "string",
                    "description": "Optional heading displayed above the rendered visual."
                }
            }),
        );
        root.insert("additionalProperties".into(), json!(false));
        if defs.as_object().is_some_and(|m| !m.is_empty()) {
            root.insert(defs_key.into(), defs);
        }
        Arc::new(root)
    });
    Arc::clone(&SCHEMA)
}

fn collect_refs(
    value: &Value,
    prefix: &str,
    seen: &mut std::collections::HashSet<String>,
    queue: &mut std::collections::VecDeque<String>,
) {
    match value {
        Value::Object(map) => {
            if let Some(r) = map.get("$ref").and_then(Value::as_str)
                && let Some(name) = r.strip_prefix(prefix)
                && seen.insert(name.to_owned())
            {
                queue.push_back(name.to_owned());
            }
            for v in map.values() {
                collect_refs(v, prefix, seen, queue);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_refs(v, prefix, seen, queue);
            }
        }
        _ => {}
    }
}

fn meta_object(v: Value) -> MetaObject {
    match v {
        Value::Object(m) => MetaObject(m),
        _ => MetaObject(Map::new()),
    }
}

/// 246 §5: `_meta` attached to `ui://theuth/json-render.html` (zero-egress CSP, no forced border).
fn mcp_app_resource_meta() -> MetaObject {
    meta_object(json!({
        "ui": {
            "csp": {},
            "prefersBorder": false
        }
    }))
}

/// 246 §5: the `render_ui` MCP App tool definition.
fn render_ui_tool() -> Tool {
    static DESC: LazyLock<String> = LazyLock::new(|| {
        format!(
            "Render an interactive visual using theuth's json-render catalog. Components: {}",
            render_ui_compact()
        )
    });
    Tool::new("render_ui", DESC.as_str(), render_ui_input_schema())
        .annotate(
            ToolAnnotations::new()
                .read_only(true)
                .destructive(false)
                .open_world(false),
        )
        .with_meta(meta_object(json!({
            "ui": {
                "resourceUri": JSON_RENDER_RESOURCE_URI,
                "visibility": ["model", "app"]
            }
        })))
}

/// 246 §5: the MCP App resources exposed by both `Catalog` (HTTP / edge) and `Bridge` (`t mcp`).
pub fn mcp_app_resources() -> Vec<Resource> {
    vec![
        Resource::new(JSON_RENDER_RESOURCE_URI, "theuth_json_render")
            .with_description("Interactive renderer for theuth's 57-component json-render catalog")
            .with_mime_type(MCP_APP_MIME_TYPE)
            .with_size(json_render_html().len() as u64)
            .with_meta(mcp_app_resource_meta()),
    ]
}

/// 246 §5: serve `ui://theuth/json-render.html` locally from the embedded single-file HTML bundle.
pub fn read_mcp_app_resource(uri: &str) -> Result<ReadResourceResult, ErrorData> {
    if uri != JSON_RENDER_RESOURCE_URI {
        return Err(ErrorData::resource_not_found(
            format!("unknown resource {uri}"),
            None,
        ));
    }
    Ok(ReadResourceResult::new(vec![
        ResourceContents::text(json_render_html(), JSON_RENDER_RESOURCE_URI)
            .with_mime_type(MCP_APP_MIME_TYPE)
            .with_meta(mcp_app_resource_meta()),
    ]))
}

fn component_name(c: &surface::Component) -> &'static str {
    match c {
        surface::Component::Model3D(_) => "Model3D",
        surface::Component::Scene3D(_) => "Scene3D",
        surface::Component::ActionButton(_) => "ActionButton",
        surface::Component::StreamControls(_) => "StreamControls",
        surface::Component::ResultBanner(_) => "ResultBanner",
        _ => "",
    }
}

fn is_inline_data_image(src: &str) -> bool {
    src.get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:image/"))
}

fn escape_pointer(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn strip_null_fields(v: &mut Value) {
    match v {
        Value::Object(map) => {
            map.retain(|_, val| !val.is_null());
            for val in map.values_mut() {
                strip_null_fields(val);
            }
        }
        Value::Array(arr) => {
            for val in arr.iter_mut() {
                strip_null_fields(val);
            }
        }
        _ => {}
    }
}

/// 246 §5: validate a `render_ui` spec and build its plain-text fallback + `structuredContent`.
fn execute_render_ui(a: RenderUiArgs) -> Result<Out, Error> {
    let raw = serde_json::to_string(&a.spec)
        .map_err(|e| Error::Tool(format!("invalid spec JSON: {e}")))?;
    let parsed = surface::parse(&raw).map_err(|errs| {
        let msg = errs
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        Error::Tool(msg)
    })?;

    let mut extra_errs = Vec::new();
    for (id, el) in &parsed.spec.elements {
        let p = format!("/elements/{}", escape_pointer(id));
        let excluded = component_name(&el.component);
        if !excluded.is_empty() {
            extra_errs.push(surface::SpecError {
                path: format!("{p}/type"),
                message: format!(
                    "component {excluded:?} is not supported in render_ui (excluded from MCP App catalog)"
                ),
            });
        }
        if let surface::Component::Image(img) = &el.component
            && !is_inline_data_image(&img.src)
        {
            extra_errs.push(surface::SpecError {
                path: format!("{p}/props/src"),
                message:
                    "Image src must be an inline data:image/ URL (external URLs are blocked under zero-egress CSP)"
                        .to_owned(),
            });
        }
    }
    if !extra_errs.is_empty() {
        let msg = extra_errs
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        return Err(Error::Tool(msg));
    }

    let rendered = surface::spec_lines(&parsed.spec, 80)
        .or_else(|| surface::spec_lines(&parsed.spec, 0))
        .map(|lines| {
            lines
                .into_iter()
                .map(|line| line.into_iter().map(|span| span.text).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();

    let title = a
        .title
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty());
    let text = match &title {
        Some(t) if !rendered.is_empty() => format!("# {t}\n\n{rendered}"),
        Some(t) => format!("# {t}"),
        None => rendered,
    };

    let mut spec_value = serde_json::to_value(&parsed.spec).unwrap_or(Value::Null);
    strip_null_fields(&mut spec_value);
    let mut structured = Map::new();
    structured.insert("spec".into(), spec_value);
    if let Some(t) = title {
        structured.insert("title".into(), Value::String(t));
    }

    Ok(Out::Structured {
        text,
        structured: Value::Object(structured),
    })
}

/// The tools as clients see them.
pub fn tools() -> Vec<Tool> {
    let mut out: Vec<Tool> = table()
        .into_iter()
        .map(|(name, desc, schema, read_only)| {
            Tool::new(name, desc, schema).annotate(
                ToolAnnotations::new()
                    .read_only(read_only)
                    .destructive(!read_only)
                    .open_world(false),
            )
        })
        .collect();
    out.push(render_ui_tool());
    out
}

/// Tool names in catalogue order.
pub fn names() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = table().into_iter().map(|t| t.0).collect();
    out.push("render_ui");
    out
}

// ---- the handler -------------------------------------------------------------------------------

/// What a tool hands back: JSON (pretty-printed for the client), plain text, or dual text +
/// structured content (used by `render_ui` for MCP Apps).
enum Out {
    Json(Value),
    Text(String),
    Structured { text: String, structured: Value },
}

fn args<T: serde::de::DeserializeOwned>(req: &CallToolRequestParams) -> Result<T, ErrorData> {
    serde_json::from_value(Value::Object(req.arguments.clone().unwrap_or_default()))
        .map_err(|e| ErrorData::invalid_params(e.to_string(), None))
}

fn is_private(v: &Value) -> bool {
    v.get("retention").and_then(Value::as_str) == Some("private")
}

fn as_array(v: Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a,
        _ => Vec::new(),
    }
}

impl Catalog {
    /// A catalogue over `rpc`; `transport` is the audit label (`http` | `stdio`).
    pub fn new(
        rpc: Arc<dyn Rpc>,
        transport: &'static str,
        audit: Audit,
        vault: Arc<secrets::Vault>,
    ) -> Self {
        Self {
            rpc,
            transport,
            audit,
            vault,
        }
    }

    /// An engine call; either failure is the tool's error text.
    async fn rpc(&self, method: &str, params: Vec<Value>) -> Result<Value, String> {
        self.rpc.call(method, params).await.map_err(|e| match e {
            RpcError::Call(m) => m,
            RpcError::Unreachable(m) => format!("engine unreachable: {m}"),
        })
    }

    /// Session ids with `retention == private` (158 §12.5).
    async fn private_sessions(&self) -> Result<std::collections::HashSet<String>, String> {
        let sessions = as_array(self.rpc("list_sessions", vec![]).await?);
        Ok(sessions
            .iter()
            .filter(|s| is_private(s))
            .filter_map(|s| s.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect())
    }

    /// One tool call; `Err(text)` is the tool's error content.
    async fn dispatch(&self, req: &CallToolRequestParams) -> Result<Out, Error> {
        use Out::{Json, Text};
        #[cfg(not(feature = "meeting"))]
        if is_meeting_row(&req.name) {
            return Err(Error::Protocol(ErrorData::invalid_params(
                format!("unknown tool {}", req.name),
                None,
            )));
        }
        let v = match req.name.as_ref() {
            "meeting_list" => {
                let a: MeetingList = args(req)?;
                // `since` filters after the fetch, so take the whole index then (rows are small).
                let limit = a.since.as_ref().map_or(a.page.fetch(), |_| u32::MAX);
                let rows = as_array(
                    self.rpc("meeting_list", vec![json!(limit), json!(a.project)])
                        .await?,
                );
                let rows: Vec<Value> = match &a.since {
                    Some(since) => rows
                        .into_iter()
                        .filter(|m| {
                            m.get("started_at")
                                .and_then(Value::as_str)
                                .is_some_and(|s| s >= since.as_str())
                        })
                        .collect(),
                    None => rows,
                };
                Json(a.page.slice(rows))
            }
            "meeting_get" => {
                let a: Id = args(req)?;
                Json(self.rpc("meeting_get", vec![json!(a.id)]).await?)
            }
            "meeting_transcript" => {
                let a: TranscriptArgs = args(req)?;
                let mut t = self.rpc("meeting_transcript", vec![json!(a.id)]).await?;
                let from = a.from_seg.unwrap_or(0) as usize;
                let limit = a.limit.unwrap_or(MAX_LIMIT).clamp(1, MAX_LIMIT) as usize;
                let segments = t
                    .get_mut("segments")
                    .map(Value::take)
                    .map(as_array)
                    .unwrap_or_default();
                let next = (segments.len() > from + limit).then(|| from + limit);
                let page: Vec<Value> = segments.into_iter().skip(from).take(limit).collect();
                Json(json!({
                    "meeting": t.get("meeting"),
                    "speakers": t.get("speakers"),
                    "diarized": t.get("diarized"),
                    "segments": page,
                    "next": next,
                }))
            }
            "meeting_summary" => {
                let a: Id = args(req)?;
                Text(text(self.rpc("meeting_summary", vec![json!(a.id)]).await?))
            }
            "meeting_briefs" => {
                let a: Id = args(req)?;
                Json(self.rpc("meeting_briefs", vec![json!(a.id)]).await?)
            }
            "meeting_search" => {
                let a: Query = args(req)?;
                let r = self
                    .rpc(
                        "search",
                        vec![json!(a.query), json!(["meetings"]), json!(a.limit)],
                    )
                    .await?;
                let page = as_array(r.get("groups").cloned().unwrap_or_default())
                    .into_iter()
                    .find(|g| g.get("category").and_then(Value::as_str) == Some("meetings"))
                    .and_then(|g| g.get("page").cloned())
                    .unwrap_or_else(|| json!({ "hits": [] }));
                Json(page)
            }
            "meeting_speakers" => Json(self.rpc("meeting_speakers", vec![]).await?),
            "brief_search" => {
                let a: Query = args(req)?;
                Json(
                    self.rpc("brief_search", vec![json!(a.query), json!(a.limit)])
                        .await?,
                )
            }
            "brief_get" => {
                let a: Id = args(req)?;
                Json(self.rpc("brief_get", vec![json!(a.id)]).await?)
            }
            "brief_list" => {
                let a: BriefList = args(req)?;
                let rows = self
                    .rpc("brief_list", vec![json!(a.tag), json!(a.page.fetch())])
                    .await?;
                Json(a.page.slice(as_array(rows)))
            }
            "knowledge_search" => {
                let a: Query = args(req)?;
                Json(
                    self.rpc("knowledge_search", vec![json!(a.query), json!(a.limit)])
                        .await?,
                )
            }
            "knowledge_get" => {
                let a: Id = args(req)?;
                Json(self.rpc("knowledge_get", vec![json!(a.id)]).await?)
            }
            "knowledge_list" => {
                let a: KnowledgeList = args(req)?;
                let rows = self
                    .rpc(
                        "knowledge_list",
                        vec![
                            json!(a.prefix),
                            json!(a.type_),
                            json!(a.tag),
                            json!(a.page.fetch()),
                        ],
                    )
                    .await?;
                Json(a.page.slice(as_array(rows)))
            }
            "doc_list" => {
                let a: DocList = args(req)?;
                let rows = self
                    .rpc("doc_list", vec![json!(a.kind), json!(a.page.fetch())])
                    .await?;
                Json(a.page.slice(as_array(rows)))
            }
            "doc_markdown" => {
                let a: Id = args(req)?;
                Text(text(self.rpc("doc_markdown", vec![json!(a.id)]).await?))
            }
            "notebook_list" => {
                let a: NotebookList = args(req)?;
                let rows = self.rpc("notebook_list", vec![json!(a.archived)]).await?;
                Json(a.page.slice(as_array(rows)))
            }
            "notebook_items" => {
                let a: NotebookItems = args(req)?;
                let rows = self
                    .rpc("notebook_items_list", vec![json!(a.notebook)])
                    .await?;
                Json(a.page.slice(as_array(rows)))
            }
            "notebook_search" => {
                let a: NotebookSearch = args(req)?;
                Json(
                    self.rpc(
                        "nb_search",
                        vec![json!({
                            "query": a.query,
                            "notebooks": a.notebooks,
                            "limit": a.limit,
                        })],
                    )
                    .await?,
                )
            }
            "session_list" => {
                let a: SessionList = args(req)?;
                let rows = as_array(self.rpc("list_sessions", vec![]).await?)
                    .into_iter()
                    .filter(|s| !is_private(s))
                    .filter(|s| {
                        a.project.as_ref().is_none_or(|p| {
                            s.get("project").and_then(Value::as_str) == Some(p.as_str())
                        })
                    })
                    .collect();
                Json(a.page.slice(rows))
            }
            "session_read" => {
                let a: SessionRead = args(req)?;
                // ponytail: the whole history per page (bounded by the session); `before`/`limit`
                // paging by store seq if a session ever gets too big for one load.
                let mut s = self
                    .rpc(
                        "load_session",
                        vec![json!(a.id), Value::Null, Value::Null, Value::Null],
                    )
                    .await?;
                if is_private(&s) {
                    return Err(Error::Tool("private session: not shared over MCP".into()));
                }
                let history = s
                    .get_mut("history")
                    .map(Value::take)
                    .map(as_array)
                    .unwrap_or_default();
                let mut out = a.page.slice(history);
                out["project"] = s.get("project").cloned().unwrap_or(Value::Null);
                out["kind"] = s.get("kind").cloned().unwrap_or(Value::Null);
                Json(out)
            }
            "task_list" => {
                let a: TaskList = args(req)?;
                let rows = self.rpc("tasks_list", vec![json!(a.filter)]).await?;
                Json(a.page.slice(as_array(rows)))
            }
            "task_get" => {
                let a: Id = args(req)?;
                Json(self.rpc("task_get", vec![json!(a.id)]).await?)
            }
            "artifact_list" => {
                let a: ArtifactList = args(req)?;
                let private = self.private_sessions().await?;
                let rows = as_array(
                    self.rpc("list_artifacts", vec![json!(a.session), Value::Null])
                        .await?,
                )
                .into_iter()
                .filter(|r| {
                    !r.get("session")
                        .and_then(Value::as_str)
                        .is_some_and(|s| private.contains(s))
                })
                .collect();
                Json(a.page.slice(rows))
            }
            "calendar_events" => {
                let a: Window = args(req)?;
                Json(
                    self.rpc("calendar_events", vec![json!(a.from), json!(a.to)])
                        .await?,
                )
            }
            "calendar_sources" => Json(self.rpc("calendar_sources", vec![]).await?),
            // ---- writes (A2: no theuth-side gate; the client's approval prompt is the control)
            "meeting_edit" => {
                let a: MeetingEdit = args(req)?;
                Json(
                    self.rpc("meeting_edit", vec![json!(a.id), json!(a.ops)])
                        .await?,
                )
            }
            "meeting_set_project" => {
                let a: SetProject = args(req)?;
                Json(
                    self.rpc("meeting_set_project", vec![json!(a.id), json!(a.project)])
                        .await?,
                )
            }
            "meeting_set_event" => {
                let a: SetEvent = args(req)?;
                Json(
                    self.rpc("meeting_set_event", vec![json!(a.id), json!(a.event)])
                        .await?,
                )
            }
            "meeting_set_template" => {
                let a: SetTemplate = args(req)?;
                Json(
                    self.rpc("meeting_set_template", vec![json!(a.id), json!(a.template)])
                        .await?,
                )
            }
            "doc_create" => {
                let a: DocCreate = args(req)?;
                Json(
                    self.rpc(
                        "doc_create",
                        vec![json!(a.title), json!(a.markdown), json!(a.project)],
                    )
                    .await?,
                )
            }
            "doc_set_project" => {
                let a: DocProject = args(req)?;
                Json(
                    self.rpc("doc_set_project", vec![json!(a.id), json!(a.project)])
                        .await?,
                )
            }
            "doc_rename" => {
                let a: Rename = args(req)?;
                Json(
                    self.rpc("doc_rename", vec![json!(a.id), json!(a.title)])
                        .await?,
                )
            }
            "doc_delete" => {
                let a: Id = args(req)?;
                Json(self.rpc("doc_delete", vec![json!(a.id)]).await?)
            }
            "knowledge_put" => {
                let a: knowledge::Put = args(req)?;
                Json(self.rpc("knowledge_put", vec![json!(a)]).await?)
            }
            "knowledge_delete" => {
                let a: Id = args(req)?;
                Json(self.rpc("knowledge_delete", vec![json!(a.id)]).await?)
            }
            "task_create" => {
                let a: tasks::TaskCreate = args(req)?;
                Json(self.rpc("task_create", vec![json!(a)]).await?)
            }
            "task_update" => {
                let a: TaskUpdate = args(req)?;
                Json(
                    self.rpc("task_update", vec![json!(a.id), json!(a.patch)])
                        .await?,
                )
            }
            "task_move" => {
                let a: TaskMove = args(req)?;
                Json(
                    self.rpc(
                        "task_move",
                        vec![json!(a.id), json!(a.state), json!(a.note), json!(a.next)],
                    )
                    .await?,
                )
            }
            "task_comment" => {
                let a: TaskComment = args(req)?;
                Json(
                    self.rpc("task_comment", vec![json!(a.id), json!(a.text)])
                        .await?,
                )
            }
            "brief_put" => {
                let a: CachedBriefPut = args(req)?;
                Json(self.rpc("brief_put", vec![json!(a)]).await?)
            }
            "brief_delete" => {
                let a: Id = args(req)?;
                Json(self.rpc("brief_delete", vec![json!(a.id)]).await?)
            }
            "calendar_source_add" => {
                let a: SourceAdd = args(req)?;
                Json(
                    self.rpc("calendar_source_add", vec![json!(a.name), json!(a.url)])
                        .await?,
                )
            }
            "calendar_source_delete" => {
                let a: Id = args(req)?;
                Json(
                    self.rpc("calendar_source_delete", vec![json!(a.id)])
                        .await?,
                )
            }
            "calendar_source_refresh" => {
                let a: Id = args(req)?;
                Json(
                    self.rpc("calendar_source_refresh", vec![json!(a.id)])
                        .await?,
                )
            }
            "render_ui" => {
                let a: RenderUiArgs = args(req)?;
                execute_render_ui(a)?
            }
            other => {
                return Err(Error::Protocol(ErrorData::invalid_params(
                    format!("unknown tool {other}"),
                    None,
                )));
            }
        };
        Ok(v)
    }
}

/// A string result as text; anything else as JSON.
fn text(v: Value) -> String {
    match v {
        Value::String(s) => s,
        other => other.to_string(),
    }
}

/// Protocol errors (bad arguments, unknown tool) vs tool errors (the engine said no).
enum Error {
    Protocol(ErrorData),
    Tool(String),
}

impl From<ErrorData> for Error {
    fn from(e: ErrorData) -> Self {
        Error::Protocol(e)
    }
}

impl From<String> for Error {
    fn from(e: String) -> Self {
        Error::Tool(e)
    }
}

/// What one call produced, after redaction: the tool's text, optional structured content, and
/// whether it is an error. This is the wire shape of `mcp_server_call` (158 §12.3, 246 §5): the
/// stdio bridge turns it back into a `CallToolResult`, so stdio and HTTP return identical bytes.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct McpCallResult {
    /// `CallToolResult.is_error`.
    pub is_error: bool,
    /// The one text content block.
    pub text: String,
    /// Optional structured content payload (246 §5: `render_ui` validated spec for MCP Apps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
}

impl From<McpCallResult> for CallToolResult {
    fn from(r: McpCallResult) -> Self {
        let content = vec![ContentBlock::text(r.text)];
        let mut out = if r.is_error {
            CallToolResult::error(content)
        } else {
            CallToolResult::success(content)
        };
        out.structured_content = r.structured_content;
        out
    }
}

/// The `ServerConfig` both transports announce.
pub fn server_info() -> ServerConfig {
    ServerConfig::new(
        ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .build(),
    )
    .with_server_info(Implementation::new("theuth", platform::version::get()))
    .with_instructions(INSTRUCTIONS)
}

impl Catalog {
    /// One tool call end to end: dispatch, redact, audit (`client` is the MCP `clientInfo.name`).
    /// `Err` is a protocol error (unknown tool, bad arguments); a refused call is `is_error`.
    pub async fn call(
        &self,
        name: &str,
        arguments: serde_json::Map<String, Value>,
        client: &str,
    ) -> Result<McpCallResult, ErrorData> {
        let req = CallToolRequestParams::new(name.to_owned()).with_arguments(arguments);
        let started = Instant::now();
        let r = self.dispatch(&req).await;
        let line = AuditLine {
            at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            transport: self.transport.to_owned(),
            client: client.to_owned(),
            tool: name.to_owned(),
            args_sha256: args_sha256(&Value::Object(req.arguments.clone().unwrap_or_default())),
            ok: r.is_ok(),
            ms: started.elapsed().as_millis() as u64,
        };
        self.audit.append(&line);
        match r {
            Ok(Out::Json(mut v)) => {
                self.vault.redact_value(&mut v);
                Ok(McpCallResult {
                    is_error: false,
                    text: serde_json::to_string_pretty(&v).unwrap_or_default(),
                    structured_content: None,
                })
            }
            Ok(Out::Text(s)) => Ok(McpCallResult {
                is_error: false,
                text: self.vault.redact(&s).into_owned(),
                structured_content: None,
            }),
            Ok(Out::Structured {
                text,
                mut structured,
            }) => {
                self.vault.redact_value(&mut structured);
                Ok(McpCallResult {
                    is_error: false,
                    text: self.vault.redact(&text).into_owned(),
                    structured_content: Some(structured),
                })
            }
            Err(Error::Tool(text)) => Ok(McpCallResult {
                is_error: true,
                text: self.vault.redact(&text).into_owned(),
                structured_content: None,
            }),
            Err(Error::Protocol(e)) => Err(e),
        }
    }
}

impl ServerHandler for Catalog {
    fn get_info(&self) -> ServerConfig {
        server_info()
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tools()))
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(mcp_app_resources()))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        read_mcp_app_resource(&request.uri).map(Into::into)
    }

    async fn call_tool(
        &self,
        req: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let client = context.client_info().map(|i| i.name).unwrap_or_default();
        let r = self
            .call(&req.name, req.arguments.unwrap_or_default(), &client)
            .await?;
        Ok(CallToolResult::from(r).into())
    }
}

/// The stdio side of `t mcp` (158 §12.3): a transport only. `list_tools` is the static table;
/// `list_resources`/`read_resource` serve the embedded MCP App HTML locally with zero engine RPCs;
/// every `call_tool` is one `mcp_server_call` on the engine, which runs [`Catalog::call`] with
/// the vault and the audit file — the stdio bridge never sees an unredacted byte.
#[derive(Clone)]
pub struct Bridge {
    rpc: Arc<dyn Rpc>,
}

impl Bridge {
    /// Over `rpc` (a `WsClient` to the engine).
    pub fn new(rpc: Arc<dyn Rpc>) -> Self {
        Self { rpc }
    }
}

impl ServerHandler for Bridge {
    fn get_info(&self) -> ServerConfig {
        server_info()
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tools()))
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(mcp_app_resources()))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        read_mcp_app_resource(&request.uri).map(Into::into)
    }

    async fn call_tool(
        &self,
        req: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let client = context.client_info().map(|i| i.name).unwrap_or_default();
        let v = self
            .rpc
            .call(
                "mcp_server_call",
                vec![
                    json!(req.name),
                    Value::Object(req.arguments.unwrap_or_default()),
                    json!(client),
                ],
            )
            .await
            .map_err(|e| match e {
                // The engine's protocol error (unknown tool, bad arguments), as the HTTP path reports it.
                RpcError::Call(m) => ErrorData::invalid_params(m, None),
                RpcError::Unreachable(m) => ErrorData::internal_error(m, None),
            })?;
        let r: McpCallResult = serde_json::from_value(v)
            .map_err(|e| ErrorData::internal_error(format!("mcp_server_call reply: {e}"), None))?;
        Ok(CallToolResult::from(r).into())
    }
}

#[cfg(test)]
mod mcp_app_tests {
    use super::*;
    use std::collections::{HashSet, VecDeque};

    struct NoopRpc;

    #[async_trait::async_trait]
    impl Rpc for NoopRpc {
        async fn call(&self, method: &str, _params: Vec<Value>) -> Result<Value, RpcError> {
            Err(RpcError::Call(format!("unexpected rpc {method}")))
        }
    }

    async fn test_catalog(dir: &std::path::Path, secret: Option<(&str, &str)>) -> Catalog {
        let vault = secrets::Vault::open(dir, secrets::KeyStore::File)
            .await
            .unwrap();
        if let Some((k, v)) = secret {
            vault.set(k, v, None, "test").await.unwrap();
        }
        Catalog::new(Arc::new(NoopRpc), "test", Audit::new(dir), Arc::new(vault))
    }

    fn obj(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(m) => m,
            _ => panic!("expected object"),
        }
    }

    #[test]
    fn render_ui_schema_and_compact_have_57_components_and_valid_refs() {
        let compact = render_ui_compact();
        let entries: Vec<&str> = compact.split(" · ").collect();
        assert_eq!(
            entries.len(),
            57,
            "expected 57 components, got {}",
            entries.len()
        );
        for excluded in RENDER_UI_EXCLUDED_COMPONENTS {
            assert!(
                !entries
                    .iter()
                    .any(|e| e.starts_with(&format!("{excluded}("))),
                "excluded component {excluded} leaked into compact catalog"
            );
        }
        for included in [
            "Card",
            "Graph",
            "StateMachine",
            "Entities",
            "Swimlane",
            "GraphDelta",
            "BarChart",
            "Sankey",
            "Fishbone",
        ] {
            assert!(
                entries
                    .iter()
                    .any(|e| e.starts_with(&format!("{included}("))),
                "expected component {included} in compact catalog"
            );
        }

        let tool = tools()
            .into_iter()
            .find(|t| t.name == "render_ui")
            .expect("render_ui tool");
        let ann = tool.annotations.as_ref().expect("annotations");
        assert_eq!(ann.read_only_hint, Some(true));
        assert_eq!(ann.destructive_hint, Some(false));

        let meta = tool.meta.as_ref().expect("_meta");
        assert_eq!(
            meta.0.get("ui"),
            Some(&json!({
                "resourceUri": JSON_RENDER_RESOURCE_URI,
                "visibility": ["model", "app"]
            }))
        );
        assert!(
            !meta.0.contains_key("ui/resourceUri"),
            "server must emit _meta.ui.resourceUri only, not deprecated flat key"
        );

        let schema = Value::Object(tool.input_schema.as_ref().clone());
        let defs = schema["$defs"].as_object().expect("root $defs");
        let one_of = defs["Element"]["oneOf"].as_array().expect("Element.oneOf");
        assert_eq!(one_of.len(), 57);
        for excluded in RENDER_UI_EXCLUDED_COMPONENTS {
            assert!(
                !one_of
                    .iter()
                    .any(|v| v["properties"]["type"]["const"] == excluded),
                "excluded variant {excluded} leaked into Element.oneOf"
            );
            assert!(
                !defs.contains_key(&format!("{excluded}Props")),
                "excluded props def {excluded}Props leaked into $defs"
            );
        }
        let mut refs = HashSet::new();
        let mut q = VecDeque::new();
        collect_refs(&schema, "#/$defs/", &mut refs, &mut q);
        for r in &refs {
            assert!(defs.contains_key(r), "dangling $ref #/$defs/{r}");
        }
    }

    #[tokio::test]
    async fn render_ui_valid_spec_returns_structured_content_and_text_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let cat = test_catalog(dir.path(), None).await;
        let spec = json!({
            "root": "c",
            "elements": {
                "c": { "type": "Card", "props": { "title": "Summary" }, "children": ["m", "t"] },
                "m": { "type": "Metric", "props": { "label": "Latency", "value": "42 ms", "trend": "down" }, "children": [] },
                "t": { "type": "Table", "props": { "columns": ["Service", "Status"], "rows": [["api", "ok"], ["db", "ok"]] }, "children": [] }
            }
        });
        let res = cat
            .call(
                "render_ui",
                obj(json!({ "spec": spec, "title": "Health Check" })),
                "inspector",
            )
            .await
            .unwrap();
        assert!(!res.is_error, "unexpected error: {}", res.text);
        assert!(
            res.text.contains("# Health Check"),
            "missing title in fallback: {}",
            res.text
        );
        assert!(
            res.text.contains("Latency"),
            "missing metric in fallback: {}",
            res.text
        );
        assert!(
            res.text.contains("Service"),
            "missing table in fallback: {}",
            res.text
        );
        let structured = res.structured_content.as_ref().expect("structured_content");
        assert_eq!(structured["title"], "Health Check");
        assert_eq!(structured["spec"]["root"], "c");
        assert!(
            structured["spec"]["elements"]["c"]["props"]
                .get("description")
                .is_none(),
            "omitted optional props must not serialize as null: {}",
            structured["spec"]
        );
        assert!(
            structured["spec"]["elements"]["m"]["props"]
                .get("spark")
                .is_none(),
            "omitted optional props must not serialize as null: {}",
            structured["spec"]
        );

        let wire = CallToolResult::from(res);
        assert_eq!(wire.is_error, Some(false));
        assert_eq!(
            wire.structured_content.as_ref().unwrap()["title"],
            "Health Check"
        );
    }

    #[tokio::test]
    async fn render_ui_invalid_spec_returns_located_errors() {
        let dir = tempfile::tempdir().unwrap();
        let cat = test_catalog(dir.path(), None).await;
        let bad = json!({
            "root": "missing",
            "elements": {
                "t": { "type": "Table", "props": { "columns": ["A", "B"], "rows": [["only-one"]] }, "children": [] }
            }
        });
        let res = cat
            .call("render_ui", obj(json!({ "spec": bad })), "inspector")
            .await
            .unwrap();
        assert!(res.is_error, "expected is_error for invalid spec");
        assert!(res.structured_content.is_none());
        assert!(
            res.text.contains("/root"),
            "expected /root error: {}",
            res.text
        );
        assert!(
            res.text.contains("/elements/t/props/rows/0"),
            "expected row error: {}",
            res.text
        );
    }

    #[tokio::test]
    async fn security_render_ui_rejects_excluded_components() {
        let dir = tempfile::tempdir().unwrap();
        let cat = test_catalog(dir.path(), None).await;
        let cases = [
            ("Model3D", json!({ "artifact": "chair.glb" })),
            (
                "Scene3D",
                json!({
                    "spec": {
                        "v": 1,
                        "camera": { "mode": "perspective", "target": [0, 0, 0], "distance": 4.0, "yaw": 35, "pitch": 18, "fov": 42 },
                        "layers": [{ "kind": "points", "points": [[0, 0, 0], [1, 1, 1]], "color": "#7fb2ff" }]
                    }
                }),
            ),
            (
                "ActionButton",
                json!({ "label": "Run", "action": "deploy" }),
            ),
            ("StreamControls", json!({ "title": "Stream" })),
            ("ResultBanner", json!({ "title": "Result" })),
        ];
        for (name, props) in cases {
            let spec = json!({
                "root": "x",
                "elements": {
                    "x": { "type": name, "props": props, "children": [] }
                }
            });
            let res = cat
                .call("render_ui", obj(json!({ "spec": spec })), "attacker")
                .await
                .unwrap();
            assert!(res.is_error, "excluded component {name} must be rejected");
            assert!(
                res.structured_content.is_none(),
                "excluded component {name} must not return structuredContent"
            );
            assert!(
                res.text.contains("/elements/x/type"),
                "expected located error for {name}, got: {}",
                res.text
            );
        }
    }

    #[tokio::test]
    async fn security_render_ui_rejects_external_image_urls() {
        let dir = tempfile::tempdir().unwrap();
        let cat = test_catalog(dir.path(), None).await;
        for bad_src in [
            "https://evil.example/exfil.png",
            "http://127.0.0.1:7788/beacon.gif",
            "javascript:alert(1)",
        ] {
            let spec = json!({
                "root": "img",
                "elements": {
                    "img": { "type": "Image", "props": { "src": bad_src, "alt": "pic" }, "children": [] }
                }
            });
            let res = cat
                .call("render_ui", obj(json!({ "spec": spec })), "attacker")
                .await
                .unwrap();
            assert!(
                res.is_error,
                "external/unsafe image src {bad_src} must be rejected"
            );
            assert!(res.structured_content.is_none());
            assert!(
                res.text.contains("/elements/img/props/src"),
                "expected located src error for {bad_src}, got: {}",
                res.text
            );
        }

        // Inline data:image/ is permitted under zero-egress CSP.
        let ok_spec = json!({
            "root": "img",
            "elements": {
                "img": {
                    "type": "Image",
                    "props": {
                        "src": "data:image/png;base64,iVBORw0KGgo=",
                        "alt": "inline"
                    },
                    "children": []
                }
            }
        });
        let ok = cat
            .call("render_ui", obj(json!({ "spec": ok_spec })), "inspector")
            .await
            .unwrap();
        assert!(!ok.is_error, "data:image/ must be accepted: {}", ok.text);
        assert!(ok.structured_content.is_some());
    }

    #[tokio::test]
    async fn security_render_ui_redacts_vault_secrets_in_text_and_structured() {
        let dir = tempfile::tempdir().unwrap();
        let secret = "hunter2-mcp-secret-value";
        let cat = test_catalog(dir.path(), Some(("mcp.test.key", secret))).await;
        let spec = json!({
            "root": "t",
            "elements": {
                "t": { "type": "Text", "props": { "text": format!("leaked: {secret}") }, "children": [] }
            }
        });
        let res = cat
            .call(
                "render_ui",
                obj(json!({ "spec": spec, "title": format!("Title {secret}") })),
                "inspector",
            )
            .await
            .unwrap();
        assert!(!res.is_error);
        assert!(
            !res.text.contains(secret),
            "secret leaked in text: {}",
            res.text
        );
        let structured_str = serde_json::to_string(&res.structured_content).unwrap();
        assert!(
            !structured_str.contains(secret),
            "secret leaked in structuredContent: {structured_str}"
        );
    }

    #[test]
    fn security_read_resource_rejects_non_allowlisted_uris_and_has_zero_egress_csp() {
        for bad_uri in [
            "",
            "file:///etc/passwd",
            "https://evil.example/app.html",
            "ui://theuth/json-render.html?next=https://evil.example",
            "ui://theuth/../secret.html",
            "ui://other/json-render.html",
        ] {
            let err = read_mcp_app_resource(bad_uri)
                .expect_err(&format!("non-allowlisted URI {bad_uri:?} must be rejected"));
            assert!(
                err.message.contains("unknown resource"),
                "unexpected error for {bad_uri:?}: {err:?}"
            );
        }

        let listed = mcp_app_resources();
        assert_eq!(listed.len(), 1);
        let r = &listed[0];
        assert_eq!(r.uri, JSON_RENDER_RESOURCE_URI);
        assert_eq!(r.name, "theuth_json_render");
        assert_eq!(r.mime_type.as_deref(), Some(MCP_APP_MIME_TYPE));
        assert_eq!(
            r.meta.as_ref().unwrap().0.get("ui"),
            Some(&json!({ "csp": {}, "prefersBorder": false }))
        );

        let read = read_mcp_app_resource(JSON_RENDER_RESOURCE_URI).unwrap();
        assert_eq!(read.contents.len(), 1);
        match &read.contents[0] {
            ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                meta,
            } => {
                assert_eq!(uri, JSON_RENDER_RESOURCE_URI);
                assert_eq!(mime_type.as_deref(), Some(MCP_APP_MIME_TYPE));
                assert_eq!(
                    meta.as_ref().unwrap().0.get("ui"),
                    Some(&json!({ "csp": {}, "prefersBorder": false }))
                );
                let committed = std::fs::read_to_string(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/assets/json-render.html"
                ))
                .unwrap();
                assert_eq!(
                    *text, committed,
                    "the gzipped bundle inflates to the committed one"
                );
                let head = text.get(..256).unwrap_or(text).to_ascii_lowercase();
                assert!(head.contains("<!doctype html>"), "expected HTML5 doctype");
                assert!(
                    text.len() <= 10 * 1024 * 1024,
                    "bundle exceeds 10 MiB MCP App cap"
                );
                assert!(
                    !text.contains("<link "),
                    "singlefile bundle must have no external <link> tags"
                );
                assert!(
                    !text.contains("<script src=\"http"),
                    "singlefile bundle must have no external script URLs"
                );
            }
            other => panic!("expected TextResourceContents, got {other:?}"),
        }
    }
}
