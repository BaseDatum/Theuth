//! The `m365_mail*` tools (CONTRACT.md §3): the signed-in user's Outlook mailbox, read-only.
//! On the browser sign-in through the Outlook REST API (`/api/v2.0`) — the API whose token
//! Outlook on the web itself holds, so it is always scoped for mail (a Graph token captured from
//! OWA need not carry `Mail.Read`); on the direct sign-in through Microsoft Graph
//! (`/me/messages`, `/me/mailFolders`; [`Family::Mail`], design 255 §6.2), whose answers are
//! reshaped by [`outlook_shape`] so both routes produce the same output. No send, move, delete or
//! mark-read: every request is a GET.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Duration, NaiveDateTime, TimeZone, Utc};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tools::{Risk, Tool, ToolCx, ToolOutput};

use super::calendar::outlook_shape;
use super::{ToolSpec, enc, finish, local_time, odata_str, parse_time_arg, query_time};
use crate::backend::{Family, Route};
use crate::client::{GraphClient, GraphError};
use crate::token::Resource;

/// Most messages `m365_mail_search` returns.
pub const MAX_TOP: usize = 50;
/// `m365_mail_search`'s default `top`.
pub const DEFAULT_TOP: usize = 25;
/// Most messages a search with client-side filters (`since`/`until`/`unread_only` next to a
/// `query`) reads before filtering.
pub const MAX_SEARCH_SCAN: usize = 250;
/// Most messages `m365_mail_thread` reads.
pub const MAX_THREAD: usize = 100;
/// Most folders `m365_mail_folders` lists.
pub const MAX_FOLDERS: usize = 1000;
/// Most child-folder requests one folder walk makes.
pub const MAX_FOLDER_REQUESTS: usize = 100;
/// Characters of body `m365_mail_read` returns.
pub const MAX_BODY_CHARS: usize = 30_000;
/// Characters of each message's own text `m365_mail_thread` returns.
pub const MAX_THREAD_BODY_CHARS: usize = 4_000;
/// Recipients listed per message in lists (the count is always complete).
pub const MAX_RECIPIENTS: usize = 10;
/// Largest attachment `m365_mail_attachment` saves.
pub const MAX_ATTACHMENT_BYTES: u64 = 25 * 1024 * 1024;

const LIST_SELECT: &str = "Subject,From,ToRecipients,ReceivedDateTime,IsRead,HasAttachments,BodyPreview,WebLink,ConversationId";
const READ_SELECT: &str = "Subject,From,ToRecipients,CcRecipients,BccRecipients,ReplyTo,\
ReceivedDateTime,SentDateTime,IsRead,HasAttachments,Importance,Categories,WebLink,ConversationId,Body";
const THREAD_SELECT: &str = "Subject,From,ToRecipients,CcRecipients,ReceivedDateTime,IsRead,\
HasAttachments,WebLink,UniqueBody,BodyPreview";
const FOLDER_SELECT: &str =
    "DisplayName,ParentFolderId,ChildFolderCount,UnreadItemCount,TotalItemCount";
const ATTACHMENT_SELECT: &str = "Name,Size,ContentType,IsInline";
const PREFER_TEXT: (&str, &str) = ("Prefer", "outlook.body-content-type=\"text\"");
/// Message ids that survive the user moving the message between tool calls (the client sends
/// it on every Graph request by itself).
const PREFER_IMMUTABLE: (&str, &str) = ("Prefer", "IdType=\"ImmutableId\"");

const GRAPH_LIST_SELECT: &str = "subject,from,toRecipients,receivedDateTime,isRead,hasAttachments,\
bodyPreview,webLink,conversationId";
const GRAPH_READ_SELECT: &str = "subject,from,toRecipients,ccRecipients,bccRecipients,replyTo,\
receivedDateTime,sentDateTime,isRead,hasAttachments,importance,categories,webLink,conversationId,body";
const GRAPH_THREAD_SELECT: &str = "subject,from,toRecipients,ccRecipients,receivedDateTime,isRead,\
hasAttachments,webLink,uniqueBody,bodyPreview";
const GRAPH_FOLDER_SELECT: &str =
    "displayName,parentFolderId,childFolderCount,unreadItemCount,totalItemCount";
const GRAPH_ATTACHMENT_SELECT: &str = "name,size,contentType,isInline";

/// Where this client reads mail: Outlook REST (browser sign-in) or Graph (direct sign-in), with
/// each route's spelling of paths, `$select` lists, filters and `Prefer` headers.
#[derive(Clone, Copy)]
struct Api {
    res: Resource,
    graph: bool,
}

impl Api {
    fn of(c: &GraphClient) -> Self {
        match c.route(Family::Mail) {
            Route::Graph => Self {
                res: Resource::Graph,
                graph: true,
            },
            Route::OutlookRest => Self {
                res: Resource::Outlook,
                graph: false,
            },
        }
    }

    /// `outlook` on Outlook REST, `graph` on Graph.
    fn pick(self, outlook: &'static str, graph: &'static str) -> &'static str {
        if self.graph { graph } else { outlook }
    }

    /// The `Prefer` headers a message read sends: plain-text bodies when `text`; the immutable
    /// id preference only on Outlook REST (the client adds it on Graph).
    fn prefer(self, text: bool) -> &'static [(&'static str, &'static str)] {
        match (self.graph, text) {
            (false, true) => &[PREFER_TEXT, PREFER_IMMUTABLE],
            (false, false) => &[PREFER_IMMUTABLE],
            (true, true) => &[PREFER_TEXT],
            (true, false) => &[],
        }
    }

    /// A Graph answer in the Outlook shape; an Outlook answer as it is.
    fn one(self, v: Value) -> Value {
        if self.graph { outlook_shape(v) } else { v }
    }

    /// [`Self::one`] for a page of items.
    fn all(self, items: Vec<Value>) -> Vec<Value> {
        if self.graph {
            items.into_iter().map(outlook_shape).collect()
        } else {
            items
        }
    }
}

/// This family's tools.
#[must_use]
pub fn tools() -> Vec<ToolSpec> {
    vec![
        Arc::new(MailSearchTool),
        Arc::new(MailReadTool),
        Arc::new(MailThreadTool),
        Arc::new(MailFoldersTool),
        Arc::new(MailAttachmentTool),
    ]
}

/// Arguments of `m365_mail_search`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct MailSearchArgs {
    /// Words to search for in subject, body, people and attachment names (Outlook search, KQL
    /// allowed: `subject:budget`, `hasattachment:true`). Omit to list the newest messages.
    #[serde(default)]
    pub query: Option<String>,
    /// A folder: a well-known name (`inbox`, `sentitems`, `drafts`, `deleteditems`, `junkemail`,
    /// `archive`), a folder name or path from `m365_mail_folders` (`Inbox/Projects`), or a folder
    /// id. Omit for the whole mailbox.
    #[serde(default)]
    pub folder: Option<String>,
    /// Sender: an email address (exact) or a name.
    #[serde(default)]
    pub from: Option<String>,
    /// Received at or after: a date (`2026-05-04`, local midnight), a local date-time
    /// (`2026-05-04T09:00`) or RFC 3339.
    #[serde(default)]
    pub since: Option<String>,
    /// Received before, same forms as `since`.
    #[serde(default)]
    pub until: Option<String>,
    /// Only unread messages.
    #[serde(default)]
    pub unread_only: Option<bool>,
    /// How many messages, newest first (default 25, max 50).
    #[serde(default)]
    pub top: Option<u32>,
}

/// Arguments of `m365_mail_read`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct MailReadArgs {
    /// The message `id` from `m365_mail_search` or `m365_mail_thread`.
    pub id: String,
}

/// Arguments of `m365_mail_thread`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct MailThreadArgs {
    /// The `conversation_id` of a message from `m365_mail_search` or `m365_mail_read`.
    pub conversation_id: String,
}

/// Arguments of `m365_mail_folders`: none.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct MailFoldersArgs {}

/// Arguments of `m365_mail_attachment`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct MailAttachmentArgs {
    /// The message `id`.
    pub message_id: String,
    /// The attachment `id` from `m365_mail_read`'s `attachments`.
    pub attachment_id: String,
}

/// `m365_mail_search`.
pub struct MailSearchTool;
/// `m365_mail_read`.
pub struct MailReadTool;
/// `m365_mail_thread`.
pub struct MailThreadTool;
/// `m365_mail_folders`.
pub struct MailFoldersTool;
/// `m365_mail_attachment`.
pub struct MailAttachmentTool;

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
impl Tool for MailSearchTool {
    const NAME: &'static str = "m365_mail_search";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = MailSearchArgs;

    fn description(&self) -> String {
        "Search or list the user's Microsoft 365 (Outlook) mail, newest first: id, subject, sender, \
         recipients, received time in the user's local zone with offset, unread, attachments, a \
         short preview, web link and conversation_id. Filter by `query` (Outlook search words, \
         KQL allowed), `folder` (inbox, sentitems, a folder name/path or id from \
         m365_mail_folders), `from` (address or name), `since`/`until` and `unread_only`; `top` up \
         to 50. `truncated: true` means more messages match: narrow the filters. Use \
         m365_mail_read for a full message and m365_mail_thread for the whole conversation. \
         Read-only."
            .into()
    }

    async fn call(&self, args: MailSearchArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(with_client(|c| async move { mail_search(&c, args).await }).await)
    }
}

#[async_trait::async_trait]
impl Tool for MailReadTool {
    const NAME: &'static str = "m365_mail_read";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = MailReadArgs;

    fn description(&self) -> String {
        "Read one Microsoft 365 (Outlook) email by `id` (from m365_mail_search or \
         m365_mail_thread): sender, to/cc, times, importance, categories, the body as plain text \
         (first 30,000 characters) and its attachments (id, name, size, type) — save one with \
         m365_mail_attachment. Does not mark the message read."
            .into()
    }

    async fn call(&self, args: MailReadArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(with_client(|c| async move { mail_read(&c, args).await }).await)
    }
}

#[async_trait::async_trait]
impl Tool for MailThreadTool {
    const NAME: &'static str = "m365_mail_thread";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = MailThreadArgs;

    fn description(&self) -> String {
        "Read a Microsoft 365 (Outlook) email conversation by `conversation_id` (from \
         m365_mail_search or m365_mail_read), oldest first, across all folders: each message's \
         sender, recipients, received time and its own new text without the quoted history \
         (first 4,000 characters each). Up to 100 messages."
            .into()
    }

    async fn call(&self, args: MailThreadArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(with_client(|c| async move { mail_thread(&c, args).await }).await)
    }
}

#[async_trait::async_trait]
impl Tool for MailFoldersTool {
    const NAME: &'static str = "m365_mail_folders";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = MailFoldersArgs;

    fn description(&self) -> String {
        "List the user's Microsoft 365 (Outlook) mail folders, subfolders included: id, name, \
         path (`Inbox/Projects`), unread and total counts. Pass a path or id as `folder` to \
         m365_mail_search."
            .into()
    }

    async fn call(&self, _: MailFoldersArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(with_client(|c| async move { mail_folders(&c).await }).await)
    }
}

#[async_trait::async_trait]
impl Tool for MailAttachmentTool {
    const NAME: &'static str = "m365_mail_attachment";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = MailAttachmentArgs;

    fn description(&self) -> String {
        "Save one attachment of a Microsoft 365 (Outlook) email to a local file and return its \
         path, name, size and type (`message_id` and `attachment_id` from m365_mail_read). Files up \
         to 25 MB; an attached email is saved as .eml; a cloud attachment returns its link instead \
         of a file. Read the saved file with your file tools."
            .into()
    }

    async fn call(&self, args: MailAttachmentArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let dir = attachment_dir(&cx);
        Ok(with_client(|c| async move { mail_attachment(&c, args, &dir).await }).await)
    }
}

/// Where `m365_mail_attachment` saves for this session:
/// `<resources>/artifacts/m365-mail/<session>`.
#[must_use]
pub fn attachment_dir(cx: &ToolCx) -> PathBuf {
    cx.resources
        .dir("artifacts")
        .join("m365-mail")
        .join(cx.session.to_string())
}

fn bad_arg(msg: impl Into<String>) -> GraphError {
    GraphError::Other(msg.into())
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

// ---------------------------------------------------------------------------------------------
// m365_mail_search

/// `m365_mail_search`.
pub async fn mail_search(c: &GraphClient, args: MailSearchArgs) -> Result<Value, GraphError> {
    let top = args
        .top
        .map_or(DEFAULT_TOP, |t| (t as usize).clamp(1, MAX_TOP));
    let since = non_empty(args.since.as_deref())
        .map(parse_time_arg)
        .transpose()
        .map_err(bad_arg)?;
    let until = non_empty(args.until.as_deref())
        .map(parse_time_arg)
        .transpose()
        .map_err(bad_arg)?;
    if let (Some(s), Some(u)) = (since, until)
        && u <= s
    {
        return Err(bad_arg("`until` must be after `since`"));
    }
    let unread = args.unread_only == Some(true);
    let query = non_empty(args.query.as_deref());
    let from = non_empty(args.from.as_deref());
    let from_address = from.filter(|f| is_address(f));
    let api = Api::of(c);
    let select = api.pick(LIST_SELECT, GRAPH_LIST_SELECT);

    let root = match non_empty(args.folder.as_deref()) {
        Some(f) => format!(
            "/me/{}/{}/messages",
            api.pick("MailFolders", "mailFolders"),
            enc(&resolve_folder(c, f).await?)
        ),
        None => "/me/messages".to_owned(),
    };

    // Outlook search cannot be combined with $filter or $orderby, so a query (or a sender given
    // by name, which only search matches) goes through $search with the date range as KQL
    // (by whole days) and the exact range / unread filter applied here; everything else is an
    // exact, ordered $filter.
    let (mut items, more) = if query.is_some() || (from.is_some() && from_address.is_none()) {
        let kql = search_kql(query, from, since, until);
        let post = since.is_some() || until.is_some() || unread;
        let scan = if post {
            (top * 4).clamp(100, MAX_SEARCH_SCAN)
        } else {
            top
        };
        let path = format!(
            "{root}?$search={}&$top={}&$select={select}",
            enc(&format!("\"{kql}\"")),
            scan.min(MAX_TOP)
        );
        tracing::debug!(target: "m365", mode = "search", scan, post, graph = api.graph, "mail search");
        let page = c
            .paged_with(api.res, &path, scan, api.prefer(false))
            .await?;
        let matched: Vec<Value> = api
            .all(page.items)
            .into_iter()
            .filter(|m| {
                let at = received(m);
                (!unread || m.get("IsRead").and_then(Value::as_bool) == Some(false))
                    && since.is_none_or(|s| at.is_some_and(|t| t >= s))
                    && until.is_none_or(|u| at.is_some_and(|t| t < u))
            })
            .collect();
        (matched, page.truncated)
    } else {
        // `$orderby` needs its property first in `$filter` (else InefficientFilter), hence the
        // open lower bound when no `since` is given.
        let received_at = api.pick("ReceivedDateTime", "receivedDateTime");
        let mut filter = format!(
            "{received_at} ge {}",
            query_time(since.unwrap_or(DateTime::<Utc>::UNIX_EPOCH))
        );
        if let Some(u) = until {
            filter.push_str(&format!(" and {received_at} lt {}", query_time(u)));
        }
        if unread {
            filter.push_str(api.pick(" and IsRead eq false", " and isRead eq false"));
        }
        if let Some(a) = from_address {
            filter.push_str(&format!(
                " and {} eq {}",
                api.pick("From/EmailAddress/Address", "from/emailAddress/address"),
                odata_str(a)
            ));
        }
        let path = format!(
            "{root}?$filter={}&$orderby={}&$top={top}&$select={select}",
            enc(&filter),
            enc(&format!("{received_at} desc"))
        );
        tracing::debug!(target: "m365", mode = "filter", top, graph = api.graph, "mail search");
        let page = c.paged_with(api.res, &path, top, api.prefer(false)).await?;
        (api.all(page.items), page.truncated)
    };
    // Search pages can repeat an item across page boundaries.
    dedupe(&mut items);
    items.sort_by_key(|m| std::cmp::Reverse(received(m)));
    let truncated = more || items.len() > top;
    let messages: Vec<Value> = items.iter().take(top).map(message_summary).collect();
    let mut out = json!({
        "count": messages.len(),
        "truncated": truncated,
        "messages": messages,
    });
    if truncated {
        out["hint"] = format!(
            "more messages match than the {top} returned: add or tighten query, from, since/until, \
             folder or unread_only (top is at most {MAX_TOP})"
        )
        .into();
    }
    Ok(out)
}

fn is_address(s: &str) -> bool {
    let s = s.trim();
    !s.contains(char::is_whitespace)
        && s.split_once('@')
            .is_some_and(|(l, d)| !l.is_empty() && d.contains('.'))
}

/// The KQL for a search: the user's words, `from:` and whole-day `received` bounds widened by a
/// day on each side (KQL dates are days in an unspecified zone; the exact bounds are applied to
/// the results). Double quotes are escaped for the quoted `$search` value.
fn search_kql(
    query: Option<&str>,
    from: Option<&str>,
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
) -> String {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let mut parts: Vec<String> = Vec::new();
    if let Some(q) = query {
        parts.push(esc(q));
    }
    if let Some(f) = from {
        if f.contains(char::is_whitespace) {
            parts.push(format!("from:\\\"{}\\\"", f.replace(['"', '\\'], "")));
        } else {
            parts.push(format!("from:{}", esc(f)));
        }
    }
    if let Some(s) = since {
        parts.push(format!(
            "received>={}",
            (s - Duration::days(1)).format("%Y-%m-%d")
        ));
    }
    if let Some(u) = until {
        parts.push(format!(
            "received<={}",
            (u + Duration::days(1)).format("%Y-%m-%d")
        ));
    }
    parts.join(" ")
}

const WELL_KNOWN: &[(&str, &[&str])] = &[
    ("inbox", &["inbox"]),
    (
        "sentitems",
        &["sentitems", "sent", "sent items", "sent mail"],
    ),
    ("drafts", &["drafts", "draft"]),
    (
        "deleteditems",
        &["deleteditems", "deleted", "deleted items", "trash", "bin"],
    ),
    ("junkemail", &["junkemail", "junk", "junk email", "spam"]),
    ("archive", &["archive"]),
    ("outbox", &["outbox"]),
];

/// A `folder` argument as a folder id or well-known name Outlook accepts in a path: well-known
/// names and their usual spellings as is, a name or path matched against the folder tree, and
/// anything else that looks like an id as is.
async fn resolve_folder(c: &GraphClient, folder: &str) -> Result<String, GraphError> {
    let lower = folder.to_lowercase();
    if let Some((wk, _)) = WELL_KNOWN
        .iter()
        .find(|(_, names)| names.contains(&lower.as_str()))
    {
        return Ok((*wk).to_owned());
    }
    if looks_like_id(folder) {
        return Ok(folder.to_owned());
    }
    let tree = folder_tree(c).await?;
    let want = lower.trim_matches('/');
    let hit = tree
        .folders
        .iter()
        .find(|f| f.path.to_lowercase() == want)
        .or_else(|| tree.folders.iter().find(|f| f.name.to_lowercase() == want));
    match hit {
        Some(f) => {
            tracing::debug!(target: "m365", "mail folder name resolved to an id");
            Ok(f.id.clone())
        }
        None => Err(bad_arg(format!(
            "no mail folder named `{folder}`; call m365_mail_folders for the names, paths and ids"
        ))),
    }
}

/// Outlook item ids are long base64 strings without spaces.
fn looks_like_id(s: &str) -> bool {
    s.len() >= 40 && !s.contains(char::is_whitespace)
}

// ---------------------------------------------------------------------------------------------
// m365_mail_read

/// `m365_mail_read`.
pub async fn mail_read(c: &GraphClient, args: MailReadArgs) -> Result<Value, GraphError> {
    let id = args.id.trim();
    if id.is_empty() {
        return Err(bad_arg("`id` is empty"));
    }
    let base = format!("/me/messages/{}", enc(id));
    let api = Api::of(c);
    let m = c
        .get_json_with(
            api.res,
            &format!(
                "{base}?$select={}",
                api.pick(READ_SELECT, GRAPH_READ_SELECT)
            ),
            api.prefer(true),
        )
        .await?;
    let m = api.one(m);
    let mut out = message_summary(&m);
    out.as_object_mut().map(|o| o.remove("preview"));
    for (key, field) in [
        ("cc", "CcRecipients"),
        ("bcc", "BccRecipients"),
        ("reply_to", "ReplyTo"),
    ] {
        let list = recipients(m.get(field));
        if !list.is_empty() {
            out[key] = list.into();
        }
    }
    if let Some(to) = m.get("ToRecipients") {
        out["to"] = recipients(Some(to)).into();
        out.as_object_mut().map(|o| o.remove("to_count"));
    }
    if let Some(s) = str_at(&m, &["SentDateTime"]).and_then(local_time) {
        out["sent"] = s.into();
    }
    if let Some(i) = str_at(&m, &["Importance"]).filter(|i| !i.eq_ignore_ascii_case("normal")) {
        out["importance"] = i.to_lowercase().into();
    }
    if let Some(cats) = m
        .get("Categories")
        .and_then(Value::as_array)
        .filter(|c| !c.is_empty())
    {
        out["categories"] = Value::Array(cats.clone());
    }
    if let Some((body, cut)) = body_text(m.get("Body"), MAX_BODY_CHARS) {
        out["body"] = body.into();
        if cut {
            out["body_truncated"] = true.into();
        }
    }
    if m.get("HasAttachments").and_then(Value::as_bool) == Some(true) {
        let page = c
            .paged(
                api.res,
                &format!(
                    "{base}/attachments?$select={}",
                    api.pick(ATTACHMENT_SELECT, GRAPH_ATTACHMENT_SELECT)
                ),
                100,
            )
            .await?;
        let list: Vec<Value> = api.all(page.items).iter().map(attachment_summary).collect();
        out["attachments"] = list.into();
        out["attachments_hint"] =
            "save one with m365_mail_attachment {message_id: id, attachment_id}".into();
    }
    Ok(out)
}

fn attachment_summary(a: &Value) -> Value {
    let mut o = Map::new();
    if let Some(id) = str_at(a, &["Id"]) {
        o.insert("id".into(), id.into());
    }
    o.insert(
        "name".into(),
        non_empty(str_at(a, &["Name"]))
            .unwrap_or("(unnamed)")
            .into(),
    );
    if let Some(s) = a.get("Size").and_then(Value::as_u64) {
        o.insert("size".into(), s.into());
    }
    if let Some(t) = non_empty(str_at(a, &["ContentType"])) {
        o.insert("content_type".into(), t.into());
    }
    match attachment_kind(a) {
        AttachmentKind::Item => {
            o.insert("kind".into(), "email".into());
        }
        AttachmentKind::Reference => {
            o.insert("kind".into(), "link".into());
        }
        AttachmentKind::File => {}
    }
    if a.get("IsInline").and_then(Value::as_bool) == Some(true) {
        o.insert("inline".into(), true.into());
    }
    Value::Object(o)
}

// ---------------------------------------------------------------------------------------------
// m365_mail_thread

/// `m365_mail_thread`.
pub async fn mail_thread(c: &GraphClient, args: MailThreadArgs) -> Result<Value, GraphError> {
    let id = args.conversation_id.trim();
    if id.is_empty() {
        return Err(bad_arg("`conversation_id` is empty"));
    }
    // No $orderby: Outlook refuses ConversationId filters ordered by date as too complex.
    let api = Api::of(c);
    let path = format!(
        "/me/messages?$filter={}&$top=50&$select={}",
        enc(&format!(
            "{} eq {}",
            api.pick("ConversationId", "conversationId"),
            odata_str(id)
        )),
        api.pick(THREAD_SELECT, GRAPH_THREAD_SELECT)
    );
    let page = c
        .paged_with(api.res, &path, MAX_THREAD, api.prefer(true))
        .await?;
    let mut items = api.all(page.items);
    dedupe(&mut items);
    items.sort_by_key(received);
    let messages: Vec<Value> = items
        .iter()
        .map(|m| {
            let mut s = message_summary(m);
            let text = body_text(m.get("UniqueBody"), MAX_THREAD_BODY_CHARS);
            if let Some(o) = s.as_object_mut() {
                o.remove("conversation_id");
                if let Some((body, cut)) = text {
                    o.remove("preview");
                    o.insert("body".into(), body.into());
                    if cut {
                        o.insert("body_truncated".into(), true.into());
                    }
                }
            }
            s
        })
        .collect();
    let subject = items
        .first()
        .and_then(|m| non_empty(str_at(m, &["Subject"])))
        .map(str::to_owned);
    let mut out = json!({
        "conversation_id": id,
        "count": messages.len(),
        "truncated": page.truncated,
        "messages": messages,
    });
    if let Some(s) = subject {
        out["subject"] = s.into();
    }
    if page.truncated {
        out["hint"] = format!(
            "the conversation has more than {MAX_THREAD} messages; only {MAX_THREAD} are shown \
             (not necessarily the newest): use m365_mail_search with the subject and since/until \
             for the rest"
        )
        .into();
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// m365_mail_folders

struct Folder {
    id: String,
    name: String,
    path: String,
    unread: Option<u64>,
    total: Option<u64>,
}

struct FolderTree {
    folders: Vec<Folder>,
    truncated: bool,
}

/// Every folder, breadth first: the top level, then each folder with children.
async fn folder_tree(c: &GraphClient) -> Result<FolderTree, GraphError> {
    let api = Api::of(c);
    let folders_path = api.pick("/me/MailFolders", "/me/mailFolders");
    let select = api.pick(FOLDER_SELECT, GRAPH_FOLDER_SELECT);
    let top = c
        .paged(
            api.res,
            &format!("{folders_path}?$top=100&$select={select}"),
            MAX_FOLDERS,
        )
        .await?;
    let top_items = api.all(top.items);
    let mut truncated = top.truncated;
    let mut folders = Vec::new();
    let mut queue = VecDeque::new();
    fn add(
        f: &Value,
        parent: Option<&str>,
        folders: &mut Vec<Folder>,
        queue: &mut VecDeque<(String, String)>,
    ) {
        let Some(id) = non_empty(str_at(f, &["Id"])) else {
            return;
        };
        let name = non_empty(str_at(f, &["DisplayName"]))
            .unwrap_or("(unnamed)")
            .to_owned();
        let path = match parent {
            Some(p) => format!("{p}/{name}"),
            None => name.clone(),
        };
        if f.get("ChildFolderCount")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 0
        {
            queue.push_back((id.to_owned(), path.clone()));
        }
        folders.push(Folder {
            id: id.to_owned(),
            name,
            path,
            unread: f.get("UnreadItemCount").and_then(Value::as_u64),
            total: f.get("TotalItemCount").and_then(Value::as_u64),
        });
    }
    for f in &top_items {
        add(f, None, &mut folders, &mut queue);
    }
    let mut requests = 0;
    while let Some((id, path)) = queue.pop_front() {
        if folders.len() >= MAX_FOLDERS || requests >= MAX_FOLDER_REQUESTS {
            truncated = true;
            break;
        }
        requests += 1;
        let room = MAX_FOLDERS - folders.len();
        let page = c
            .paged(
                api.res,
                &format!(
                    "{folders_path}/{}/{}?$top=100&$select={select}",
                    enc(&id),
                    api.pick("childfolders", "childFolders")
                ),
                room,
            )
            .await?;
        truncated |= page.truncated;
        for f in &api.all(page.items) {
            add(f, Some(&path), &mut folders, &mut queue);
        }
    }
    tracing::debug!(target: "m365", folders = folders.len(), requests, truncated, "mail folder tree");
    Ok(FolderTree { folders, truncated })
}

/// `m365_mail_folders`.
pub async fn mail_folders(c: &GraphClient) -> Result<Value, GraphError> {
    let tree = folder_tree(c).await?;
    let list: Vec<Value> = tree
        .folders
        .iter()
        .map(|f| {
            let mut o = Map::new();
            o.insert("id".into(), f.id.clone().into());
            o.insert("name".into(), f.name.clone().into());
            if f.path != f.name {
                o.insert("path".into(), f.path.clone().into());
            }
            if let Some(n) = f.unread {
                o.insert("unread".into(), n.into());
            }
            if let Some(n) = f.total {
                o.insert("total".into(), n.into());
            }
            Value::Object(o)
        })
        .collect();
    let mut out = json!({
        "count": list.len(),
        "truncated": tree.truncated,
        "folders": list,
    });
    if tree.truncated {
        out["hint"] = format!(
            "the mailbox has more folders than listed (cap {MAX_FOLDERS} folders / \
             {MAX_FOLDER_REQUESTS} subfolder reads); well-known names like inbox or sentitems \
             always work as `folder`"
        )
        .into();
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// m365_mail_attachment

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachmentKind {
    File,
    Item,
    Reference,
}

/// From `@odata.type`: `#Microsoft.OutlookServices.FileAttachment` (Outlook REST) or
/// `#microsoft.graph.fileAttachment` (Graph); unknown counts as a file.
fn attachment_kind(a: &Value) -> AttachmentKind {
    let t = str_at(a, &["@odata.type"])
        .unwrap_or_default()
        .to_ascii_lowercase();
    if t.ends_with("itemattachment") {
        AttachmentKind::Item
    } else if t.ends_with("referenceattachment") {
        AttachmentKind::Reference
    } else {
        AttachmentKind::File
    }
}

/// `m365_mail_attachment`: saves under `dir` (see [`attachment_dir`]).
pub async fn mail_attachment(
    c: &GraphClient,
    args: MailAttachmentArgs,
    dir: &Path,
) -> Result<Value, GraphError> {
    let mid = args.message_id.trim();
    let aid = args.attachment_id.trim();
    if mid.is_empty() || aid.is_empty() {
        return Err(bad_arg(
            "`message_id` and `attachment_id` are both required",
        ));
    }
    let base = format!("/me/messages/{}/attachments/{}", enc(mid), enc(aid));
    let api = Api::of(c);
    // Metadata first, so an oversized attachment is refused before its bytes are downloaded.
    let meta = c
        .get_json(
            api.res,
            &format!(
                "{base}?$select={}",
                api.pick(ATTACHMENT_SELECT, GRAPH_ATTACHMENT_SELECT)
            ),
        )
        .await?;
    let meta = api.one(meta);
    let kind = attachment_kind(&meta);
    let name = non_empty(str_at(&meta, &["Name"]))
        .unwrap_or("attachment")
        .to_owned();
    let size = meta.get("Size").and_then(Value::as_u64);
    let mut out = json!({ "name": name, "message_id": mid, "attachment_id": aid });
    if let Some(s) = size {
        out["size"] = s.into();
    }

    if kind == AttachmentKind::Reference {
        // Graph v1.0 reference attachments carry no `sourceUrl`: that route ends in the error below.
        let full = api.one(c.get_json(api.res, &base).await?);
        out["kind"] = "link".into();
        match safe_link(str_at(&full, &["SourceUrl"])) {
            Some(u) => out["url"] = u.into(),
            None => {
                return Err(bad_arg(
                    "this is a cloud attachment (a link to OneDrive/SharePoint) without a usable \
                     https link; open the message in Outlook on the web",
                ));
            }
        }
        out["hint"] = "a cloud attachment: the file lives at `url`, not in the email".into();
        return Ok(out);
    }
    if let Some(s) = size.filter(|s| *s > MAX_ATTACHMENT_BYTES) {
        return Err(too_large(s));
    }

    let (bytes, content_type, file_name) = match kind {
        AttachmentKind::Item => {
            let (ct, bytes) = c
                .get_bytes(api.res, &format!("{base}/$value"), "message/rfc822, */*")
                .await?;
            let ct = if ct.starts_with("application/octet-stream") {
                "message/rfc822".to_owned()
            } else {
                ct
            };
            let file = if name.to_lowercase().ends_with(".eml") {
                name.clone()
            } else {
                format!("{name}.eml")
            };
            (bytes, ct, file)
        }
        AttachmentKind::File | AttachmentKind::Reference => {
            let full = api.one(c.get_json(api.res, &base).await?);
            let b64 = str_at(&full, &["ContentBytes"]).ok_or_else(|| {
                bad_arg("Outlook returned the attachment without its content (ContentBytes)")
            })?;
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .map_err(|e| bad_arg(format!("attachment content is not valid base64: {e}")))?;
            let ct = non_empty(str_at(&full, &["ContentType"]))
                .or(non_empty(str_at(&meta, &["ContentType"])))
                .unwrap_or("application/octet-stream")
                .to_owned();
            (bytes, ct, name.clone())
        }
    };
    if bytes.len() as u64 > MAX_ATTACHMENT_BYTES {
        return Err(too_large(bytes.len() as u64));
    }

    let path = dir
        .join(short_hash(mid, aid))
        .join(safe_file_name(&file_name));
    let write = async {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&path, &bytes).await
    };
    write.await.map_err(|e| {
        tracing::warn!(target: "m365", error = %e, "saving a mail attachment failed");
        bad_arg(format!(
            "could not save the attachment to {}: {e}",
            path.display()
        ))
    })?;
    tracing::info!(target: "m365", bytes = bytes.len(), content_type = %content_type, "mail attachment saved");
    out["path"] = path.to_string_lossy().into_owned().into();
    out["size"] = (bytes.len() as u64).into();
    out["content_type"] = content_type.into();
    if kind == AttachmentKind::Item {
        out["kind"] = "email".into();
    }
    Ok(out)
}

fn too_large(size: u64) -> GraphError {
    bad_arg(format!(
        "the attachment is {:.1} MB, over the 25 MB limit for saving; open the message in Outlook \
         on the web to download it",
        size as f64 / (1024.0 * 1024.0)
    ))
}

/// A stable 16-hex-digit directory name per (message, attachment), so two attachments with the
/// same file name never overwrite each other.
fn short_hash(mid: &str, aid: &str) -> String {
    // FNV-1a: stable across runs and Rust versions, unlike `DefaultHasher`.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in mid.bytes().chain([0]).chain(aid.bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// An attachment name safe as one file name on macOS, Linux and Windows.
fn safe_file_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    s = s
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' '])
        .to_owned();
    if s.chars().count() > 150 {
        let (stem, ext) = match s.rsplit_once('.') {
            Some((st, e)) if e.len() <= 10 => (st.to_owned(), format!(".{e}")),
            _ => (s.clone(), String::new()),
        };
        s = stem
            .chars()
            .take(150 - ext.chars().count())
            .collect::<String>()
            + &ext;
    }
    let stem = s.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    if s.is_empty() {
        "attachment".to_owned()
    } else if reserved {
        format!("_{s}")
    } else {
        s
    }
}

// ---------------------------------------------------------------------------------------------
// Shared shaping

/// Drop repeats of an `Id` already seen, keeping the first.
fn dedupe(items: &mut Vec<Value>) {
    let mut seen = std::collections::HashSet::new();
    items.retain(|m| str_at(m, &["Id"]).is_none_or(|id| seen.insert(id.to_owned())));
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for p in path {
        cur = cur.get(*p)?;
    }
    cur.as_str()
}

/// `Name <address>`, `Name`, or `address` from `{EmailAddress: {Name, Address}}`.
fn person(v: Option<&Value>) -> Option<String> {
    let v = v?;
    let v = v.get("EmailAddress").unwrap_or(v);
    let name = non_empty(v.get("Name").and_then(Value::as_str));
    let addr = non_empty(v.get("Address").and_then(Value::as_str));
    match (name, addr) {
        (Some(n), Some(a)) if !n.eq_ignore_ascii_case(a) => Some(format!("{n} <{a}>")),
        (Some(n), _) => Some(n.to_owned()),
        (None, Some(a)) => Some(a.to_owned()),
        (None, None) => None,
    }
}

fn recipients(v: Option<&Value>) -> Vec<Value> {
    v.and_then(Value::as_array)
        .map(|l| {
            l.iter()
                .filter_map(|r| person(Some(r)))
                .map(Value::from)
                .collect()
        })
        .unwrap_or_default()
}

fn received(m: &Value) -> Option<DateTime<Utc>> {
    let s = str_at(m, &["ReceivedDateTime"])?.trim();
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
                .ok()
                .map(|n| Utc.from_utc_datetime(&n))
        })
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

/// The compact message the list tools return.
fn message_summary(m: &Value) -> Value {
    let mut o = Map::new();
    if let Some(id) = str_at(m, &["Id"]) {
        o.insert("id".into(), id.into());
    }
    o.insert(
        "subject".into(),
        non_empty(str_at(m, &["Subject"]))
            .unwrap_or("(no subject)")
            .into(),
    );
    if let Some(f) = person(m.get("From")) {
        o.insert("from".into(), f.into());
    }
    let to = recipients(m.get("ToRecipients"));
    if to.len() > MAX_RECIPIENTS {
        o.insert("to_count".into(), to.len().into());
    }
    if !to.is_empty() {
        o.insert(
            "to".into(),
            to.into_iter()
                .take(MAX_RECIPIENTS)
                .collect::<Vec<_>>()
                .into(),
        );
    }
    let cc = recipients(m.get("CcRecipients"));
    if !cc.is_empty() {
        if cc.len() > MAX_RECIPIENTS {
            o.insert("cc_count".into(), cc.len().into());
        }
        o.insert(
            "cc".into(),
            cc.into_iter()
                .take(MAX_RECIPIENTS)
                .collect::<Vec<_>>()
                .into(),
        );
    }
    if let Some(t) = str_at(m, &["ReceivedDateTime"]).and_then(local_time) {
        o.insert("received".into(), t.into());
    }
    if m.get("IsRead").and_then(Value::as_bool) == Some(false) {
        o.insert("unread".into(), true.into());
    }
    if m.get("HasAttachments").and_then(Value::as_bool) == Some(true) {
        o.insert("has_attachments".into(), true.into());
    }
    if let Some(p) = non_empty(str_at(m, &["BodyPreview"])) {
        o.insert(
            "preview".into(),
            p.split_whitespace().collect::<Vec<_>>().join(" ").into(),
        );
    }
    if let Some(l) = safe_link(str_at(m, &["WebLink"])) {
        o.insert("web_link".into(), l.into());
    }
    if let Some(c) = non_empty(str_at(m, &["ConversationId"])) {
        o.insert("conversation_id".into(), c.into());
    }
    Value::Object(o)
}

/// A `{ContentType, Content}` body as plain text (HTML converted here when Outlook ignored the
/// text preference), whitespace tidied, cut at `max` characters: `(text, was_cut)`.
fn body_text(body: Option<&Value>, max: usize) -> Option<(String, bool)> {
    let body = body?;
    let content = str_at(body, &["Content"])?;
    let html = str_at(body, &["ContentType"]).is_some_and(|t| t.eq_ignore_ascii_case("html"));
    let text = tidy(&if html {
        html_to_text(content)
    } else {
        content.to_owned()
    });
    if text.is_empty() {
        return None;
    }
    if text.chars().count() > max {
        let cut: String = text.chars().take(max).collect();
        Some((format!("{}…", cut.trim_end()), true))
    } else {
        Some((text, false))
    }
}

/// Trailing spaces off every line, at most one blank line in a row, no blank edges.
fn tidy(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank = 0;
    for line in s.replace("\r\n", "\n").replace('\r', "\n").lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        blank = 0;
        out.push_str(line);
    }
    out
}

/// HTML email as readable plain text: scripts, styles and comments dropped, block elements on
/// their own lines, list items as `- `, link targets kept after the link text, entities decoded.
#[must_use]
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut rest = html;
    let mut href: Option<String> = None;
    let mut link_text_start = 0;
    while let Some(lt) = rest.find('<') {
        push_text(&mut out, &rest[..lt]);
        rest = &rest[lt..];
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |i| &after[i + 3..]);
            continue;
        }
        let Some(gt) = rest.find('>') else {
            push_text(&mut out, rest);
            rest = "";
            break;
        };
        let tag = &rest[1..gt];
        rest = &rest[gt + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        match name.as_str() {
            "script" | "style" | "head" | "title" if !closing => {
                let end = format!("</{name}");
                let lower = rest.to_ascii_lowercase();
                rest = match lower.find(&end) {
                    Some(i) => rest[i..].find('>').map_or("", |j| &rest[i + j + 1..]),
                    None => "",
                };
            }
            "br" => out.push('\n'),
            "li" if !closing => {
                newline(&mut out);
                out.push_str("- ");
            }
            "p" | "div" | "tr" | "table" | "ul" | "ol" | "li" | "blockquote" | "section"
            | "article" | "header" | "footer" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "pre"
            | "center" | "dl" | "dt" | "dd" => {
                newline(&mut out);
                if matches!(
                    name.as_str(),
                    "p" | "h1" | "h2" | "h3" | "table" | "blockquote"
                ) {
                    out.push('\n');
                }
            }
            "hr" => {
                newline(&mut out);
                out.push_str("---\n");
            }
            "td" | "th" if closing => out.push(' '),
            "img" => {
                if let Some(alt) = attr(tag, "alt").filter(|a| !a.trim().is_empty()) {
                    out.push_str(&format!("[{}]", decode_entities(alt.trim())));
                }
            }
            "a" if !closing => {
                href = attr(tag, "href")
                    .map(decode_entities)
                    .filter(|h| h.starts_with("http://") || h.starts_with("https://"));
                link_text_start = out.len();
            }
            "a" => {
                if let Some(h) = href.take() {
                    let text = out.get(link_text_start..).unwrap_or_default();
                    if !text.contains(h.as_str()) {
                        out.push_str(&format!(" <{h}>"));
                    }
                }
            }
            _ => {}
        }
    }
    push_text(&mut out, rest);
    out
}

fn newline(out: &mut String) {
    let trimmed = out.trim_end_matches(' ').len();
    out.truncate(trimmed);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

/// HTML text: runs of whitespace collapse to one space, entities decoded.
fn push_text(out: &mut String, raw: &str) {
    if raw.is_empty() {
        return;
    }
    let decoded = decode_entities(raw);
    for (i, word) in decoded
        .split(|c: char| c.is_whitespace() && c != '\u{a0}')
        .enumerate()
    {
        if i > 0 && !out.is_empty() && !out.ends_with([' ', '\n']) {
            out.push(' ');
        }
        out.push_str(&word.replace('\u{a0}', " "));
    }
}

/// The value of attribute `name` in a tag's inner text (`a href="x" ...`).
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        from = at + name.len();
        let before_ok = at == 0 || lower.as_bytes()[at - 1].is_ascii_whitespace();
        let rest = tag[from..].trim_start();
        if !before_ok || !rest.starts_with('=') {
            continue;
        }
        let v = rest[1..].trim_start();
        return Some(match v.chars().next() {
            Some(q @ ('"' | '\'')) => v[1..].split(q).next().unwrap_or_default(),
            _ => v
                .split(|c: char| c.is_whitespace() || c == '>')
                .next()
                .unwrap_or_default(),
        });
    }
    None
}

/// `&amp;`, `&#39;`, `&#x2019;` and the named entities mail uses most; unknown ones stay as is.
fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest[1..].find(';').map(|j| j + 1).filter(|j| *j <= 10);
        let decoded = end.and_then(|j| {
            let ent = &rest[1..j];
            let ch = if let Some(num) = ent.strip_prefix('#') {
                let n = match num.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16).ok(),
                    None => num.parse().ok(),
                };
                n.and_then(char::from_u32).map(String::from)
            } else {
                named_entity(ent).map(str::to_owned)
            };
            ch.map(|c| (c, j))
        });
        match decoded {
            Some((c, j)) => {
                out.push_str(&c);
                rest = &rest[j + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn named_entity(e: &str) -> Option<&'static str> {
    Some(match e {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{a0}",
        "ndash" => "–",
        "mdash" => "—",
        "hellip" => "…",
        "lsquo" => "‘",
        "rsquo" => "’",
        "ldquo" => "“",
        "rdquo" => "”",
        "bull" => "•",
        "middot" => "·",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "euro" => "€",
        "pound" => "£",
        "times" => "×",
        "zwnj" | "zwj" | "shy" => "",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_becomes_readable_text() {
        let html = r#"<html><head><style>p{color:red}</style><title>x</title></head><body>
            <!-- tracking --><div>Hi&nbsp;Ada,</div><p>The <b>Q3   budget</b> is
            <a href="https://contoso.sharepoint.com/b?x=1&amp;y=2">here</a>.</p>
            <ul><li>one</li><li>two &amp; three</li></ul><script>alert(1)</script>
            <table><tr><td>A</td><td>B</td></tr></table>Thanks&#8217;<br>Bob<img src="x" alt="logo"></body></html>"#;
        let t = tidy(&html_to_text(html));
        assert_eq!(
            t,
            "Hi Ada,\n\nThe Q3 budget is here <https://contoso.sharepoint.com/b?x=1&y=2>.\n\n- one\n- two & three\n\nA B\n\nThanks’\nBob[logo]"
        );
    }

    #[test]
    fn links_whose_text_is_the_url_are_not_repeated() {
        let t = html_to_text(
            r#"<a href="https://x.test/a">https://x.test/a</a> <a href="mailto:a@b.c">mail</a>"#,
        );
        assert_eq!(t, "https://x.test/a mail");
    }

    #[test]
    fn kql_escapes_quotes_and_widens_days() {
        let s = parse_time_arg("2026-05-04T12:00:00Z").unwrap();
        let u = parse_time_arg("2026-05-10T12:00:00Z").unwrap();
        assert_eq!(
            search_kql(Some("say \"hi\""), Some("Ada Lovelace"), Some(s), Some(u)),
            r#"say \"hi\" from:\"Ada Lovelace\" received>=2026-05-03 received<=2026-05-11"#
        );
        assert_eq!(search_kql(None, Some("ada"), None, None), "from:ada");
    }

    #[test]
    fn file_names_are_safe_everywhere() {
        assert_eq!(safe_file_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(safe_file_name("a:b?.pdf"), "a_b_.pdf");
        assert_eq!(safe_file_name("CON.txt"), "_CON.txt");
        assert_eq!(safe_file_name("..."), "attachment");
        let long = format!("{}.pdf", "x".repeat(400));
        let s = safe_file_name(&long);
        assert!(s.ends_with(".pdf") && s.chars().count() == 150);
        assert_eq!(short_hash("m", "a"), short_hash("m", "a"));
        assert_ne!(short_hash("m", "a"), short_hash("m", "b"));
    }

    #[test]
    fn addresses_and_ids_are_told_apart() {
        assert!(is_address("ada@contoso.com"));
        assert!(!is_address("Ada Lovelace"));
        assert!(!is_address("ada@localhost"));
        assert!(looks_like_id(
            "AAMkAGI2THVSAAA=AAMkAGI2THVSAAA=AAMkAGI2THVSAAA="
        ));
        assert!(!looks_like_id("Projects"));
    }

    #[test]
    fn bodies_are_cut_on_characters() {
        let b = json!({"ContentType": "Text", "Content": "é".repeat(20)});
        let (t, cut) = body_text(Some(&b), 5).unwrap();
        assert!(cut);
        assert_eq!(t, "ééééé…");
    }
}
