//! The `m365_file*` tools (CONTRACT.md §3): OneDrive and SharePoint files through Microsoft
//! Graph. Search builds the same KQL as opencalendarcompanion's `FilesSource` (`isDocument=true`,
//! file-name words as `FileName:<word>*`, extension filters as `filetype:`), sorted newest first.
//!
//! Microsoft retired `/me/drive/recent` and `/me/drive/sharedWithMe` (degraded, then no data
//! after November 2026). Both tools still try them first and fall back to the Search API when
//! they answer nothing or fail: files the user created or edited (the companion's "mine"
//! filter), and files shared with the user explicitly (`SharedWithUsersOWSUSER`).
//!
//! `m365_file_download` writes to `<data dir>/m365/downloads/<session>/` (100 MB cap, files older
//! than a day pruned). It prefers the item's pre-authenticated `@microsoft.graph.downloadUrl`,
//! fetched without any token; that URL is never logged or returned.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt;
use tools::{Risk, Tool, ToolCx, ToolOutput};

use super::{ToolSpec, enc, finish, local_time};
use crate::client::{GraphClient, GraphError};
use crate::token::Resource;

/// Largest file `m365_file_download` fetches.
pub const MAX_DOWNLOAD_BYTES: u64 = 100 * 1024 * 1024;
/// Search results per call by default.
pub const SEARCH_DEFAULT: usize = 25;
/// Most search results per call.
pub const SEARCH_MAX: usize = 100;
/// Furthest search position Microsoft Search pages to (the companion's limit).
pub const SEARCH_MAX_FROM: usize = 10_000;
/// Files `m365_files_recent` / `m365_files_shared_with_me` list by default.
pub const LIST_DEFAULT: usize = 50;
/// Most files those tools list.
pub const LIST_MAX: usize = 200;
/// Children listed for a folder by `m365_file_info`.
pub const MAX_CHILDREN: usize = 200;
/// Downloads older than this are deleted when the next download starts.
pub const DOWNLOAD_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
/// Most file extensions one search filters on.
pub const MAX_EXTENSIONS: usize = 32;

/// The companion's search fields plus size and last editor.
const SEARCH_FIELDS: &[&str] = &[
    "id",
    "name",
    "webUrl",
    "size",
    "createdBy",
    "lastModifiedBy",
    "lastModifiedDateTime",
    "createdDateTime",
    "parentReference",
];

const ITEM_SELECT: &str = "id,name,size,webUrl,file,folder,package,remoteItem,createdBy,\
lastModifiedBy,createdDateTime,lastModifiedDateTime,parentReference,shared,description";

const CHILD_SELECT: &str =
    "id,name,size,webUrl,file,folder,package,lastModifiedBy,lastModifiedDateTime,parentReference";

/// File-kind names `kinds` accepts besides bare extensions.
const KINDS: &[(&[&str], &[&str])] = &[
    (
        &["word", "document", "documents"],
        &["doc", "docx", "docm", "dotx", "rtf", "odt"],
    ),
    (
        &["excel", "spreadsheet", "spreadsheets", "sheet", "sheets"],
        &["xls", "xlsx", "xlsm", "xlsb", "csv", "ods"],
    ),
    (
        &[
            "powerpoint",
            "presentation",
            "presentations",
            "slides",
            "deck",
        ],
        &["ppt", "pptx", "pptm", "odp"],
    ),
    (&["onenote", "notebook"], &["one"]),
    (&["text", "markdown"], &["txt", "md"]),
    (
        &["image", "images", "picture", "pictures", "photo", "photos"],
        &[
            "png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "heic", "webp", "svg",
        ],
    ),
    (
        &["video", "videos"],
        &["mp4", "mov", "avi", "wmv", "mkv", "webm"],
    ),
    (&["audio"], &["mp3", "wav", "m4a", "wma", "aac", "flac"]),
    (
        &["archive", "archives", "zip"],
        &["zip", "7z", "rar", "tar", "gz"],
    ),
    (&["visio", "diagram"], &["vsd", "vsdx"]),
];

/// This family's tools.
#[must_use]
pub fn tools() -> Vec<ToolSpec> {
    vec![
        Arc::new(FilesSearchTool),
        Arc::new(FilesRecentTool),
        Arc::new(FileInfoTool),
        Arc::new(FileDownloadTool),
        Arc::new(FilesSharedWithMeTool),
    ]
}

/// What `m365_files_search` matches `query` against.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchScope {
    /// File names and contents; `query` is free text or KQL (`author:"Ada" budget`); best
    /// matches first.
    #[default]
    All,
    /// File names only: every word of `query` must start a word of the name; newest first.
    Filename,
}

/// Arguments of `m365_files_search`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct FilesSearchArgs {
    /// What to look for. Empty (with `kinds`) lists matching files newest first.
    #[serde(default)]
    pub query: String,
    /// Restrict to file kinds: `word`, `excel`, `powerpoint`, `pdf`, `onenote`, `text`, `image`,
    /// `video`, `audio`, `archive`, `visio`, or bare extensions (`docx`, `csv`).
    #[serde(default)]
    pub kinds: Option<Vec<String>>,
    /// `all` (default): names and contents, best matches first. `filename`: names only,
    /// newest first.
    #[serde(default)]
    pub scope: Option<SearchScope>,
    /// Results to return (default 25, at most 100).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Position to start at, for the next page: pass the previous result's `next_from`.
    #[serde(default)]
    pub from: Option<usize>,
}

/// Arguments of `m365_files_recent` and `m365_files_shared_with_me`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct FilesListArgs {
    /// Files to return (default 50, at most 200).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Arguments of `m365_file_info` and `m365_file_download`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct FileRefArgs {
    /// The file's `drive_id` from another m365_files_* result.
    pub drive_id: String,
    /// The file's `item_id` from the same result.
    pub item_id: String,
}

/// `m365_files_search`.
pub struct FilesSearchTool;
/// `m365_files_recent`.
pub struct FilesRecentTool;
/// `m365_file_info`.
pub struct FileInfoTool;
/// `m365_file_download`.
pub struct FileDownloadTool;
/// `m365_files_shared_with_me`.
pub struct FilesSharedWithMeTool;

async fn with_client<F, Fut>(f: F) -> ToolOutput
where
    F: FnOnce(Arc<GraphClient>) -> Fut,
    Fut: Future<Output = Result<Value, GraphError>>,
{
    match super::client() {
        Ok(c) => {
            let kind = c.kind();
            super::finish_on(kind, f(c).await)
        }
        Err(e) => finish(Err(e)),
    }
}

#[async_trait::async_trait]
impl Tool for FilesSearchTool {
    const NAME: &'static str = "m365_files_search";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = FilesSearchArgs;

    fn description(&self) -> String {
        "Search the user's Microsoft 365 files (OneDrive and every SharePoint site they can open). \
         `scope: all` (default) matches names and contents, best matches first, and accepts KQL \
         (`author:\"Ada Lovelace\" budget`); `scope: filename` matches the start of words in file \
         names, newest first. `kinds` narrows to word/excel/powerpoint/pdf/onenote/text/image/\
         video/audio/archive/visio or bare extensions. Returns name, drive_id + item_id (for \
         m365_file_info / m365_file_download), web_url, size, modified/created (local time) and \
         by whom, location (site and folder) and a snippet. `truncated: true` means more matched: \
         narrow the query or kinds, or pass `from: next_from`."
            .into()
    }

    async fn call(&self, args: FilesSearchArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(with_client(|c| async move { files_search(&c, args).await }).await)
    }
}

#[async_trait::async_trait]
impl Tool for FilesRecentTool {
    const NAME: &'static str = "m365_files_recent";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = FilesListArgs;

    fn description(&self) -> String {
        "List the user's recent Microsoft 365 files (OneDrive / SharePoint), newest first: name, \
         drive_id + item_id, web_url, size, modified time and editor, location. Microsoft retired \
         its recent-files list in November 2026; when it answers nothing this lists files the user \
         created or edited (`source: search`), so files they only opened are missing — use \
         m365_files_search for those."
            .into()
    }

    async fn call(&self, args: FilesListArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(with_client(|c| async move { files_recent(&c, args).await }).await)
    }
}

#[async_trait::async_trait]
impl Tool for FilesSharedWithMeTool {
    const NAME: &'static str = "m365_files_shared_with_me";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = FilesListArgs;

    fn description(&self) -> String {
        "List Microsoft 365 files and folders other people shared with the user: name, drive_id + \
         item_id, web_url, size, modified time, who shared it and when (when Microsoft says). \
         Microsoft retired its shared-with-me list in November 2026; when it answers nothing this \
         lists files shared with the user by name inside their organization, newest first \
         (`source: search`; items shared from other organizations are missing)."
            .into()
    }

    async fn call(&self, args: FilesListArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(with_client(|c| async move { files_shared_with_me(&c, args).await }).await)
    }
}

#[async_trait::async_trait]
impl Tool for FileInfoTool {
    const NAME: &'static str = "m365_file_info";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = FileRefArgs;

    fn description(&self) -> String {
        "Details of one Microsoft 365 file or folder by `drive_id` + `item_id` (from another \
         m365_files_* result): name, size, type, web_url, folder path, created/modified and by \
         whom, sharing, and whether m365_file_download can fetch it. For a folder, its first 200 \
         children with their ids."
            .into()
    }

    async fn call(&self, args: FileRefArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(with_client(|c| async move { file_info(&c, args).await }).await)
    }
}

#[async_trait::async_trait]
impl Tool for FileDownloadTool {
    const NAME: &'static str = "m365_file_download";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = FileRefArgs;

    fn description(&self) -> String {
        "Download one Microsoft 365 file by `drive_id` + `item_id` (from another m365_files_* \
         result) to a local temporary file (up to 100 MB, kept about a day) and return its `path`; \
         then read it with read_file (PDF, Word, Excel, PowerPoint and other documents render as \
         Markdown). Folders cannot be downloaded: use m365_file_info to list their files."
            .into()
    }

    async fn call(&self, args: FileRefArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let root = cx.resources.dir("m365").join("downloads");
        let dir = root.join(cx.session.to_string());
        prune_downloads(&root).await;
        Ok(tokio::select! {
            out = with_client(|c| async move { file_download(&c, args, &dir).await }) => out,
            () = cx.cancel.cancelled() => ToolOutput::err("m365_file_download was cancelled; nothing was saved"),
        })
    }
}

fn bad_arg(msg: impl Into<String>) -> GraphError {
    GraphError::Other(msg.into())
}

/// A 403 means the Microsoft 365 sign-in theuth uses does not carry permission for `what` in
/// this tenant (or the item is not shared with the user), not that the user is signed out: say
/// so, keeping Microsoft's code, message and request id. The client never retries a 403.
fn not_permitted(what: &'static str) -> impl FnOnce(GraphError) -> GraphError {
    move |e| match e {
        GraphError::Http {
            status: 403,
            code,
            message,
            request_id,
        } => GraphError::Http {
            status: 403,
            code,
            message: format!(
                "{what} is not permitted with the Microsoft 365 sign-in theuth uses (the client \
                 names it below; the tenant may not grant it Files.Read.All / Sites.Read.All, or the file is not \
                 shared with you). Microsoft said: {message}"
            ),
            request_id,
        },
        e => e,
    }
}

/// Drop repeats (same drive and item) that paging can return.
fn dedupe(files: Vec<Value>) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    files
        .into_iter()
        .filter(|f| {
            seen.insert((
                f["drive_id"].as_str().unwrap_or("").to_owned(),
                f["item_id"].as_str().unwrap_or("").to_owned(),
            ))
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Query building (FilesSource.BuildSearch)

/// The KQL `m365_files_search` sends, or why the arguments are unusable.
pub fn build_query(query: &str, kinds: &[String], scope: SearchScope) -> Result<String, String> {
    if query.chars().count() > 1000 {
        return Err("keep `query` under 1,000 characters".into());
    }
    let exts = extensions(kinds)?;
    let mut text = query.trim().to_owned();
    if text.is_empty() {
        text = "*".into();
    }
    if scope == SearchScope::Filename && text != "*" {
        // File-name input is words, never KQL operators or properties.
        let mut words: Vec<String> = Vec::new();
        for w in text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
        {
            if !words.iter().any(|x| x.to_lowercase() == w.to_lowercase()) {
                words.push(w.to_owned());
            }
        }
        if words.is_empty() {
            return Err("enter letters or numbers to search file names".into());
        }
        text = words
            .iter()
            .map(|w| format!("FileName:{w}*"))
            .collect::<Vec<_>>()
            .join(" AND ");
    }
    let mut q = format!("isDocument=true AND ({text})");
    if !exts.is_empty() {
        let any = exts
            .iter()
            .map(|e| format!("filetype:{e}"))
            .collect::<Vec<_>>()
            .join(" OR ");
        q.push_str(&format!(" AND ({any})"));
    }
    Ok(q)
}

/// `kinds` as distinct lower-case extensions.
fn extensions(kinds: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for k in kinds {
        let k = k.trim().trim_start_matches('.').to_lowercase();
        if k.is_empty() {
            continue;
        }
        let expanded: Vec<String> = match KINDS
            .iter()
            .find(|(names, _)| names.contains(&k.as_str()))
        {
            Some((_, exts)) => exts.iter().map(|e| (*e).to_owned()).collect(),
            None if k.len() <= 12 && k.chars().all(|c| c.is_ascii_alphanumeric()) => vec![k],
            None => {
                return Err(format!(
                    "unknown kind `{k}`: use word, excel, powerpoint, pdf, onenote, text, image, \
                     video, audio, archive, visio or a file extension like docx"
                ));
            }
        };
        for e in expanded {
            if !out.contains(&e) {
                out.push(e);
            }
        }
    }
    if out.len() > MAX_EXTENSIONS {
        return Err(format!(
            "`kinds` names {} extensions; use at most {MAX_EXTENSIONS}",
            out.len()
        ));
    }
    Ok(out)
}

/// A KQL phrase literal.
fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The signed-in user, for the companion's "mine" filter.
struct Me {
    id: String,
    addresses: Vec<String>,
}

async fn me(c: &GraphClient) -> Result<Me, GraphError> {
    let v = c
        .get_json(Resource::Graph, "/me?$select=id,userPrincipalName,mail")
        .await?;
    let id = str_at(&v, &["id"]).unwrap_or_default().trim().to_owned();
    let mut addresses: Vec<String> = Vec::new();
    for k in ["userPrincipalName", "mail"] {
        if let Some(a) = str_at(&v, &[k]).map(str::trim).filter(|s| !s.is_empty()) {
            let a = a.to_lowercase();
            if !addresses.contains(&a) {
                addresses.push(a);
            }
        }
    }
    if id.is_empty() || addresses.is_empty() {
        return Err(GraphError::Other(
            "Microsoft did not return your account id and sign-in address; sign out and back in \
             to Microsoft 365 in the theuth desktop app"
                .into(),
        ));
    }
    Ok(Me { id, addresses })
}

fn claims(me: &Me) -> String {
    me.addresses
        .iter()
        .map(|a| quote(&format!("i:0#.f|membership|{a}")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Files the user authored, last edited or modified (FilesSource.LoadRankingAsync).
fn mine_kql(me: &Me) -> String {
    let c = claims(me);
    format!(
        "AuthorOWSUSER:({c}) OR EditorOWSUSER:({c}) OR ModifierAADIDs:{}",
        quote(&me.id)
    )
}

/// Files explicitly shared with the user (the "Shared with me" view), not authored by them.
fn shared_kql(me: &Me) -> String {
    let shared = me
        .addresses
        .iter()
        .map(|a| format!("SharedWithUsersOWSUSER:{}", quote(a)))
        .collect::<Vec<_>>()
        .join(" OR ");
    format!("({shared}) AND NOT (AuthorOWSUSER:({}))", claims(me))
}

// ---------------------------------------------------------------------------------------------
// Search API

struct SearchPage {
    files: Vec<Value>,
    more: bool,
    total: Option<u64>,
}

/// One `/search/query` page of driveItems. `newest_first` sorts like the companion.
async fn search_items(
    c: &GraphClient,
    query_string: &str,
    from: usize,
    size: usize,
    newest_first: bool,
) -> Result<SearchPage, GraphError> {
    let mut req = json!({
        "entityTypes": ["driveItem"],
        "query": { "queryString": query_string },
        "from": from,
        "size": size,
        "fields": SEARCH_FIELDS,
    });
    if newest_first {
        req["sortProperties"] = json!([
            { "name": "LastModifiedTime", "isDescending": true },
            { "name": "Created", "isDescending": true },
        ]);
    }
    let started = Instant::now();
    let v = c
        .post_json(
            Resource::Graph,
            "/search/query",
            &json!({ "requests": [req] }),
        )
        .await
        .map_err(not_permitted("file search"))?;
    let container = v.pointer("/value/0/hitsContainers/0");
    let files: Vec<Value> = container
        .and_then(|h| h.get("hits"))
        .and_then(Value::as_array)
        .map(|hits| {
            hits.iter()
                .filter_map(|hit| {
                    let mut f = item_summary(hit.get("resource")?)?;
                    if let Some(s) = hit.get("summary").and_then(Value::as_str).and_then(snippet) {
                        f["snippet"] = s.into();
                    }
                    Some(f)
                })
                .collect()
        })
        .unwrap_or_default();
    let more = container
        .and_then(|h| h.get("moreResultsAvailable"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let total = container
        .and_then(|h| h.get("total"))
        .and_then(Value::as_u64);
    tracing::debug!(target: "m365", hits = files.len(), more, total, ms = started.elapsed().as_millis() as u64, "files search");
    Ok(SearchPage { files, more, total })
}

/// A search hit's `summary` (`<c0>match</c0>` highlights, `<ddd/>` elisions) as plain text.
fn snippet(s: &str) -> Option<String> {
    let s = s
        .replace("<c0>", "")
        .replace("</c0>", "")
        .replace("<ddd/>", "…");
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    (!s.is_empty()).then_some(s)
}

/// `m365_files_search`.
pub async fn files_search(c: &GraphClient, args: FilesSearchArgs) -> Result<Value, GraphError> {
    let scope = args.scope.unwrap_or_default();
    let kinds = args.kinds.clone().unwrap_or_default();
    let q = build_query(&args.query, &kinds, scope).map_err(bad_arg)?;
    let limit = args.limit.unwrap_or(SEARCH_DEFAULT).clamp(1, SEARCH_MAX);
    let from = args.from.unwrap_or(0);
    if from > SEARCH_MAX_FROM {
        return Err(bad_arg(
            "Microsoft Search pages only through the first 10,000 results; narrow the query instead",
        ));
    }
    let newest_first = scope == SearchScope::Filename || args.query.trim().is_empty();
    let page = search_items(c, &q, from, limit, newest_first).await?;
    let next_from = from + page.files.len();
    let mut out = json!({
        "query": args.query,
        "scope": match scope { SearchScope::All => "all", SearchScope::Filename => "filename" },
        "order": if newest_first { "newest first" } else { "best match first" },
        "count": page.files.len(),
        "truncated": page.more,
        "files": page.files,
    });
    if !kinds.is_empty() {
        out["kinds"] = json!(kinds);
    }
    if let Some(t) = page.total {
        out["total"] = t.into();
    }
    if page.more {
        out["next_from"] = next_from.into();
        out["hint"] = format!(
            "more files match: add words to `query`, narrow `kinds`, use `scope: filename`, or pass \
             `from: {next_from}` for the next page"
        )
        .into();
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Recent / shared with me

fn list_envelope(files: Vec<Value>, truncated: bool, source: &str, hint: &str) -> Value {
    let mut out = json!({
        "source": source,
        "count": files.len(),
        "truncated": truncated,
        "files": files,
    });
    if truncated {
        out["hint"] = hint.into();
    }
    out
}

/// Items of a retired drive list, or `None` when it answered nothing or failed over HTTP (the
/// caller falls back to search). Token and network errors propagate.
async fn legacy_list(
    c: &GraphClient,
    path: &str,
    limit: usize,
) -> Result<Option<(Vec<Value>, bool)>, GraphError> {
    match c.paged(Resource::Graph, path, limit).await {
        Ok(p) => {
            let files = dedupe(p.items.iter().filter_map(item_summary).collect());
            if files.is_empty() {
                tracing::info!(target: "m365", path, "retired drive list returned no files; falling back to Microsoft Search");
                Ok(None)
            } else {
                Ok(Some((files, p.truncated)))
            }
        }
        Err(GraphError::Http { status, code, .. }) => {
            tracing::info!(target: "m365", path, status, code = code.as_deref().unwrap_or("-"), "retired drive list failed; falling back to Microsoft Search");
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// `m365_files_recent`.
pub async fn files_recent(c: &GraphClient, args: FilesListArgs) -> Result<Value, GraphError> {
    let limit = args.limit.unwrap_or(LIST_DEFAULT).clamp(1, LIST_MAX);
    if let Some((files, truncated)) = legacy_list(c, "/me/drive/recent", limit).await? {
        return Ok(list_envelope(
            files,
            truncated,
            "recent",
            "more recent files exist: use m365_files_search to find a specific one",
        ));
    }
    let me = me(c).await?;
    let q = format!("isDocument=true AND ({})", mine_kql(&me));
    let page = search_items(c, &q, 0, limit, true).await?;
    let mut out = list_envelope(
        page.files,
        page.more,
        "search",
        "more files exist: use m365_files_search with words from the name, or a larger `limit`",
    );
    out["note"] = "files you created or edited, newest first (Microsoft retired the recent-files \
                   list); files you only opened are not included"
        .into();
    Ok(out)
}

/// `m365_files_shared_with_me`.
pub async fn files_shared_with_me(
    c: &GraphClient,
    args: FilesListArgs,
) -> Result<Value, GraphError> {
    let limit = args.limit.unwrap_or(LIST_DEFAULT).clamp(1, LIST_MAX);
    if let Some((files, truncated)) = legacy_list(c, "/me/drive/sharedWithMe", limit).await? {
        return Ok(list_envelope(
            files,
            truncated,
            "shared_with_me",
            "more shared files exist: use m365_files_search to find a specific one",
        ));
    }
    let me = me(c).await?;
    let q = format!("isDocument=true AND {}", shared_kql(&me));
    let page = search_items(c, &q, 0, limit, true).await?;
    let mut out = list_envelope(
        page.files,
        page.more,
        "search",
        "more shared files exist: use m365_files_search with words from the name, or a larger `limit`",
    );
    out["note"] = "files people in your organization shared with you by name, newest first \
                   (Microsoft retired the shared-with-me list); files shared from other \
                   organizations or through links are not included"
        .into();
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// One item

fn item_path(args: &FileRefArgs) -> Result<String, GraphError> {
    let d = args.drive_id.trim();
    let i = args.item_id.trim();
    if d.is_empty() || i.is_empty() {
        return Err(bad_arg(
            "`drive_id` and `item_id` are both required; take them from an m365_files_* result",
        ));
    }
    Ok(format!("/drives/{}/items/{}", enc(d), enc(i)))
}

/// `m365_file_info`.
pub async fn file_info(c: &GraphClient, args: FileRefArgs) -> Result<Value, GraphError> {
    let base = item_path(&args)?;
    let v = c
        .get_json(Resource::Graph, &format!("{base}?$select={ITEM_SELECT}"))
        .await
        .map_err(not_permitted("reading this file's details"))?;
    let mut out = item_summary(&v)
        .ok_or_else(|| GraphError::Other("Microsoft returned the item without a name".into()))?;
    let src = v.get("remoteItem").filter(|r| r.is_object()).unwrap_or(&v);
    if let Some(p) = str_at(src, &["parentReference", "path"]).and_then(folder_path) {
        out["folder_path"] = p.into();
    }
    if let Some(d) = str_at(&v, &["description"])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out["description"] = d.into();
    }
    if let Some(p) = str_at(src, &["package", "type"]) {
        out["package"] = p.into();
    }
    if let Some(scope) = str_at(src, &["shared", "scope"]) {
        out["shared_scope"] = scope.into();
    }
    let is_folder = src.get("folder").is_some_and(Value::is_object);
    let size = src.get("size").and_then(Value::as_u64);
    out["downloadable"] = (!is_folder
        && src.get("package").is_none()
        && size.is_none_or(|s| s <= MAX_DOWNLOAD_BYTES))
    .into();
    if is_folder {
        let (d, i) = (
            out["drive_id"]
                .as_str()
                .unwrap_or(args.drive_id.trim())
                .to_owned(),
            out["item_id"]
                .as_str()
                .unwrap_or(args.item_id.trim())
                .to_owned(),
        );
        let path = format!(
            "/drives/{}/items/{}/children?$top=200&$select={CHILD_SELECT}",
            enc(&d),
            enc(&i)
        );
        let page = c
            .paged(Resource::Graph, &path, MAX_CHILDREN)
            .await
            .map_err(not_permitted("listing this folder"))?;
        let children = dedupe(page.items.iter().filter_map(item_summary).collect());
        out["children"] = json!({
            "count": children.len(),
            "truncated": page.truncated,
            "items": children,
        });
        if page.truncated {
            out["children"]["hint"] =
                "more than 200 items: use m365_files_search to find a specific file".into();
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Download

/// Deletes a partial download unless it was finished.
struct PartFile(Option<PathBuf>);

impl Drop for PartFile {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

enum Fetch {
    Saved(u64),
    TooBig(u64),
    Failed(String),
}

/// Fetches pre-authenticated download URLs: no token, no cookies.
static PLAIN_HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .connect_timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent(format!("theuth-m365/{}", platform::version::get()))
        .build()
        .expect("reqwest client")
});

/// `m365_file_download` into `dir` with the 100 MB cap.
pub async fn file_download(
    c: &GraphClient,
    args: FileRefArgs,
    dir: &Path,
) -> Result<Value, GraphError> {
    file_download_capped(c, args, dir, MAX_DOWNLOAD_BYTES).await
}

/// [`file_download`] with another cap (tests).
#[doc(hidden)]
pub async fn file_download_capped(
    c: &GraphClient,
    args: FileRefArgs,
    dir: &Path,
    cap: u64,
) -> Result<Value, GraphError> {
    let mut path = item_path(&args)?;
    let mut v = c
        .get_json(Resource::Graph, &path)
        .await
        .map_err(not_permitted("downloading this file"))?;
    // A shortcut ("Add to My files") points at the real item in another drive.
    if let (Some(d), Some(i)) = (
        str_at(&v, &["remoteItem", "parentReference", "driveId"]),
        str_at(&v, &["remoteItem", "id"]),
    ) {
        path = format!("/drives/{}/items/{}", enc(d), enc(i));
        v = c
            .get_json(Resource::Graph, &path)
            .await
            .map_err(not_permitted("downloading this file"))?;
    }
    let summary = item_summary(&v)
        .ok_or_else(|| GraphError::Other("Microsoft returned the item without a name".into()))?;
    let name = summary["name"].as_str().unwrap_or("file").to_owned();
    let web = summary
        .get("web_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let open_hint = if web.is_empty() {
        String::new()
    } else {
        format!(" Open it in the browser instead: {web}")
    };
    if v.get("folder").is_some_and(Value::is_object)
        || v.get("package").is_some_and(Value::is_object)
    {
        return Err(bad_arg(format!(
            "`{name}` is a folder or package, not a file; use m365_file_info to list its files and \
             download them one by one"
        )));
    }
    if let Some(size) = v.get("size").and_then(Value::as_u64).filter(|s| *s > cap) {
        return Err(bad_arg(format!(
            "`{name}` is {}; m365_file_download is limited to {}.{open_hint}",
            human_size(size),
            human_size(cap)
        )));
    }
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| GraphError::Other(format!("could not create {}: {e}", dir.display())))?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let part = dir.join(format!(".{id}.part"));
    let mut guard = PartFile(Some(part.clone()));
    let started = Instant::now();

    let mut fetched = Fetch::Failed("no pre-authenticated download URL".into());
    if let Some(u) = str_at(&v, &["@microsoft.graph.downloadUrl"]) {
        fetched = match download_url_allowed(c, u) {
            Some(url) => fetch_plain(url, &part, cap).await,
            None => Fetch::Failed("download URL on an unexpected scheme".into()),
        };
    }
    let mut via = "download_url";
    if let Fetch::Failed(why) = &fetched {
        tracing::info!(target: "m365", reason = %why, "pre-authenticated download unavailable; reading /content");
        via = "content";
        fetched = fetch_content(c, &format!("{path}/content"), &part, cap).await?;
    }
    let bytes = match fetched {
        Fetch::Saved(n) => n,
        Fetch::TooBig(n) => {
            return Err(bad_arg(format!(
                "`{name}` is larger than {} ({} or more); m365_file_download is limited to {}.{open_hint}",
                human_size(cap),
                human_size(n),
                human_size(cap)
            )));
        }
        Fetch::Failed(why) => return Err(GraphError::Other(why)),
    };
    let dest = dir.join(format!("{}-{}", &id[..8], safe_file_name(&name)));
    tokio::fs::rename(&part, &dest)
        .await
        .map_err(|e| GraphError::Other(format!("could not save {}: {e}", dest.display())))?;
    guard.0 = None;
    tracing::info!(target: "m365", bytes, via, ms = started.elapsed().as_millis() as u64, "file downloaded");

    let mut out = json!({
        "path": dest.to_string_lossy(),
        "name": name,
        "bytes": bytes,
    });
    for k in [
        "drive_id",
        "item_id",
        "kind",
        "mime_type",
        "web_url",
        "modified",
        "modified_by",
    ] {
        if let Some(x) = summary.get(k) {
            out[k] = x.clone();
        }
    }
    out["hint"] = "read it with read_file (PDF and Office documents render as Markdown); the copy \
                   is deleted after about a day"
        .into();
    Ok(out)
}

/// The pre-authenticated URL if it is https (or on the configured Graph origin, for tests and
/// private clouds) and carries no credentials. No token is ever sent to it.
fn download_url_allowed(c: &GraphClient, u: &str) -> Option<url::Url> {
    let url = url::Url::parse(u).ok()?;
    if !url.username().is_empty() || url.password().is_some() || url.host().is_none() {
        return None;
    }
    let graph = c.base(Resource::Graph);
    let same = url.scheme() == graph.scheme()
        && url.host_str() == graph.host_str()
        && url.port_or_known_default() == graph.port_or_known_default();
    (url.scheme() == "https" || same).then_some(url)
}

async fn fetch_plain(url: url::Url, part: &Path, cap: u64) -> Fetch {
    let host = url.host_str().unwrap_or("?").to_owned();
    let mut resp = match PLAIN_HTTP.get(url).send().await {
        Ok(r) => r,
        Err(e) => {
            let e = e.without_url();
            tracing::warn!(target: "m365", host, error = %e, "download request failed");
            return Fetch::Failed(format!("download failed: {e}"));
        }
    };
    if !resp.status().is_success() {
        tracing::warn!(target: "m365", host, status = resp.status().as_u16(), "download URL refused");
        return Fetch::Failed(format!("download URL answered {}", resp.status().as_u16()));
    }
    if let Some(n) = resp.content_length().filter(|n| *n > cap) {
        return Fetch::TooBig(n);
    }
    let mut file = match tokio::fs::File::create(part).await {
        Ok(f) => f,
        Err(e) => return Fetch::Failed(format!("could not write {}: {e}", part.display())),
    };
    let mut n: u64 = 0;
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                n += chunk.len() as u64;
                if n > cap {
                    return Fetch::TooBig(n);
                }
                if let Err(e) = file.write_all(&chunk).await {
                    return Fetch::Failed(format!("could not write {}: {e}", part.display()));
                }
            }
            Ok(None) => break,
            Err(e) => {
                let e = e.without_url();
                tracing::warn!(target: "m365", host, error = %e, bytes = n, "download interrupted");
                return Fetch::Failed(format!("download interrupted: {e}"));
            }
        }
    }
    if let Err(e) = file.flush().await {
        return Fetch::Failed(format!("could not write {}: {e}", part.display()));
    }
    Fetch::Saved(n)
}

/// `/content` through the authenticated client (Graph redirects to the file host; reqwest drops
/// the `Authorization` header on a cross-host redirect).
async fn fetch_content(
    c: &GraphClient,
    path: &str,
    part: &Path,
    cap: u64,
) -> Result<Fetch, GraphError> {
    let (_, bytes) = c
        .get_bytes(Resource::Graph, path, "*/*")
        .await
        .map_err(not_permitted("downloading this file"))?;
    let n = bytes.len() as u64;
    if n > cap {
        return Ok(Fetch::TooBig(n));
    }
    tokio::fs::write(part, &bytes)
        .await
        .map_err(|e| GraphError::Other(format!("could not write {}: {e}", part.display())))?;
    Ok(Fetch::Saved(n))
}

/// Delete downloads older than [`DOWNLOAD_RETENTION`] under `root` (`<root>/<session>/<file>`),
/// and session folders left empty. Best effort.
pub async fn prune_downloads(root: &Path) {
    let root = root.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        let Ok(sessions) = std::fs::read_dir(&root) else {
            return;
        };
        for s in sessions.flatten() {
            let dir = s.path();
            if !dir.is_dir() {
                continue;
            }
            if let Ok(files) = std::fs::read_dir(&dir) {
                for f in files.flatten() {
                    let old = f
                        .metadata()
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > DOWNLOAD_RETENTION);
                    if old && f.path().is_file() {
                        let _ = std::fs::remove_file(f.path());
                    }
                }
            }
            let _ = std::fs::remove_dir(&dir); // only succeeds when empty
        }
    })
    .await;
}

/// `name` safe as a file name on macOS, Windows and Linux, extension kept.
fn safe_file_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let s = s.trim().trim_matches('.').trim();
    if s.is_empty() {
        return "file".into();
    }
    if s.chars().count() <= 150 {
        return s.to_owned();
    }
    match s.rsplit_once('.') {
        Some((stem, ext)) if !ext.is_empty() && ext.chars().count() <= 12 => {
            format!(
                "{}.{ext}",
                stem.chars().take(140).collect::<String>().trim_end()
            )
        }
        _ => s.chars().take(150).collect(),
    }
}

fn human_size(n: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let n = n as f64;
    if n >= MB {
        format!("{:.1} MB", n / MB)
    } else {
        format!("{:.1} KB", n / 1024.0)
    }
}

// ---------------------------------------------------------------------------------------------
// Shaping

fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for p in path {
        cur = cur.get(*p)?;
    }
    cur.as_str()
}

/// `Name <email>`, `Name` or `email` from a Graph identitySet (`{user: {displayName, email}}`).
fn who(v: Option<&Value>) -> Option<String> {
    let v = v?;
    let id = ["user", "group", "application", "device"]
        .iter()
        .find_map(|k| v.get(*k).filter(|x| x.is_object()))?;
    let name = str_at(id, &["displayName"])
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mail = str_at(id, &["email"])
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (name, mail) {
        (Some(n), Some(m)) if !n.eq_ignore_ascii_case(m) => Some(format!("{n} <{m}>")),
        (Some(n), _) => Some(n.to_owned()),
        (None, Some(m)) => Some(m.to_owned()),
        (None, None) => None,
    }
}

/// https without credentials, or nothing.
fn safe_link(s: Option<&str>) -> Option<String> {
    let s = s?.trim();
    let u = url::Url::parse(s).ok()?;
    (u.scheme() == "https"
        && u.username().is_empty()
        && u.password().is_none()
        && u.host().is_some())
    .then(|| s.to_owned())
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Site and folder of a file's web URL: `contoso.sharepoint.com/sites/Finance/Shared Documents/Q3`.
fn location(web: &str) -> Option<String> {
    let u = url::Url::parse(web).ok()?;
    let host = u.host_str()?;
    let mut path = u.path().to_owned();
    if let Some(i) = path.find("/_layouts/") {
        path.truncate(i);
    } else if let Some(i) = path.rfind('/') {
        path.truncate(i);
    }
    let path = pct_decode(path.trim_end_matches('/'));
    Some(format!("{host}{path}"))
}

/// A `parentReference.path` (`/drives/b!x/root:/Reports/2026`) as `/Reports/2026`.
fn folder_path(p: &str) -> Option<String> {
    let rest = p.split_once("root:")?.1;
    let rest = pct_decode(rest);
    Some(if rest.is_empty() { "/".into() } else { rest })
}

/// The compact file every tool returns, from a driveItem (its `remoteItem` when it has one) or a
/// search hit's resource. `None` without a name or id.
fn item_summary(it: &Value) -> Option<Value> {
    let src = it.get("remoteItem").filter(|r| r.is_object()).unwrap_or(it);
    let pick = |path: &[&str]| str_at(src, path).or_else(|| str_at(it, path));
    let name = pick(&["name"]).map(str::trim).filter(|s| !s.is_empty())?;
    let item_id = str_at(src, &["id"]).filter(|s| !s.is_empty())?;
    let mut o = Map::new();
    o.insert("name".into(), name.into());
    if let Some(d) = str_at(src, &["parentReference", "driveId"]) {
        o.insert("drive_id".into(), d.into());
    }
    o.insert("item_id".into(), item_id.into());
    let folder = src
        .get("folder")
        .or_else(|| it.get("folder"))
        .filter(|f| f.is_object());
    if let Some(f) = folder {
        o.insert("kind".into(), "folder".into());
        if let Some(n) = f.get("childCount").and_then(Value::as_u64) {
            o.insert("child_count".into(), n.into());
        }
    } else if let Some((_, ext)) = name
        .rsplit_once('.')
        .filter(|(stem, e)| !stem.is_empty() && !e.is_empty() && e.len() <= 12)
    {
        o.insert("kind".into(), ext.to_lowercase().into());
    }
    if let Some(m) = pick(&["file", "mimeType"]) {
        o.insert("mime_type".into(), m.into());
    }
    if let Some(n) = src
        .get("size")
        .or_else(|| it.get("size"))
        .and_then(Value::as_u64)
    {
        o.insert("size".into(), n.into());
    }
    let web = safe_link(pick(&["webUrl"]));
    if let Some(l) = web.as_deref().and_then(location) {
        o.insert("location".into(), l.into());
    }
    if let Some(w) = web {
        o.insert("web_url".into(), w.into());
    }
    if let Some(t) = pick(&["lastModifiedDateTime"]).and_then(local_time) {
        o.insert("modified".into(), t.into());
    }
    if let Some(p) = who(src
        .get("lastModifiedBy")
        .or_else(|| it.get("lastModifiedBy")))
    {
        o.insert("modified_by".into(), p.into());
    }
    if let Some(t) = pick(&["createdDateTime"]).and_then(local_time) {
        o.insert("created".into(), t.into());
    }
    if let Some(p) = who(src.get("createdBy").or_else(|| it.get("createdBy"))) {
        o.insert("created_by".into(), p.into());
    }
    if let Some(shared) = src.get("shared").filter(|s| s.is_object()) {
        if let Some(p) = who(shared.get("sharedBy")).or_else(|| who(shared.get("owner"))) {
            o.insert("shared_by".into(), p.into());
        }
        if let Some(t) = str_at(shared, &["sharedDateTime"]).and_then(local_time) {
            o.insert("shared_at".into(), t.into());
        }
    }
    if let Some(t) = str_at(it, &["fileSystemInfo", "lastAccessedDateTime"]).and_then(local_time) {
        o.insert("last_opened".into(), t.into());
    }
    Some(Value::Object(o))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_scope_turns_words_into_name_prefixes() {
        let q = build_query(
            "Q3 budget-review q3",
            &["excel".into(), ".PDF".into()],
            SearchScope::Filename,
        )
        .unwrap();
        assert_eq!(
            q,
            "isDocument=true AND (FileName:Q3* AND FileName:budget* AND FileName:review*) AND \
             (filetype:xls OR filetype:xlsx OR filetype:xlsm OR filetype:xlsb OR filetype:csv OR \
             filetype:ods OR filetype:pdf)"
        );
    }

    #[test]
    fn all_scope_passes_kql_and_empty_means_everything() {
        assert_eq!(
            build_query("author:\"Ada\" plan", &[], SearchScope::All).unwrap(),
            "isDocument=true AND (author:\"Ada\" plan)"
        );
        assert_eq!(
            build_query("  ", &["docx".into()], SearchScope::Filename).unwrap(),
            "isDocument=true AND (*) AND (filetype:docx)"
        );
        assert!(build_query("--", &[], SearchScope::Filename).is_err());
        assert!(build_query("x", &["not a kind".into()], SearchScope::All).is_err());
        assert!(build_query(&"a".repeat(1001), &[], SearchScope::All).is_err());
    }

    #[test]
    fn mine_and_shared_filters_quote_claims() {
        let me = Me {
            id: "a1b2".into(),
            addresses: vec!["ada@contoso.com".into()],
        };
        assert_eq!(
            mine_kql(&me),
            "AuthorOWSUSER:(\"i:0#.f|membership|ada@contoso.com\") OR \
             EditorOWSUSER:(\"i:0#.f|membership|ada@contoso.com\") OR ModifierAADIDs:\"a1b2\""
        );
        assert_eq!(
            shared_kql(&me),
            "(SharedWithUsersOWSUSER:\"ada@contoso.com\") AND NOT \
             (AuthorOWSUSER:(\"i:0#.f|membership|ada@contoso.com\"))"
        );
        assert_eq!(quote("a\"b\\"), "\"a\\\"b\\\\\"");
    }

    #[test]
    fn locations_names_and_snippets() {
        assert_eq!(
            location("https://contoso.sharepoint.com/sites/Fin/Shared%20Documents/Q3/Budget.xlsx")
                .unwrap(),
            "contoso.sharepoint.com/sites/Fin/Shared Documents/Q3"
        );
        assert_eq!(
            location("https://contoso.sharepoint.com/sites/Fin/_layouts/15/Doc.aspx?sourcedoc=x")
                .unwrap(),
            "contoso.sharepoint.com/sites/Fin"
        );
        assert_eq!(
            folder_path("/drives/b!x/root:/Reports/Q%203").unwrap(),
            "/Reports/Q 3"
        );
        assert_eq!(folder_path("/drive/root:").unwrap(), "/");
        assert_eq!(safe_file_name("a/b:c?.docx"), "a_b_c_.docx");
        assert_eq!(safe_file_name(" .. "), "file");
        let long = format!("{}.pptx", "x".repeat(300));
        let s = safe_file_name(&long);
        assert!(s.ends_with(".pptx") && s.chars().count() <= 150);
        assert_eq!(
            snippet("the <c0>budget</c0> for <ddd/> Q3").unwrap(),
            "the budget for … Q3"
        );
        assert_eq!(pct_decode("a%20b%2"), "a b%2");
        assert_eq!(pct_decode("%E2%82%AC"), "€");
    }
}
