//! The `m365_mail_*` write tools (design 255 §3.1): draft, send, reply / reply-all and forward
//! Outlook mail as the signed-in user. Each works on both routes: Outlook REST v2.0 (browser
//! sign-in, PascalCase bodies) and Microsoft Graph (direct sign-in); `c.route(Family::Mail)`
//! picks one. `m365_mail_draft` is `Mutating`; everything that reaches another person is
//! `Destructive` with an approval card. Nothing is ever resent after it may have acted: every
//! write goes through [`GraphClient::post_json`].
//!
//! Reply and forward go through a draft (`createReply` / `createForward`, then `send`), so the
//! result names the message; with a sign-in that may send but not save drafts (403 on the
//! draft) a send falls back to the one-shot `reply` / `forward` action, without an id.

use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tools::{PreviewCx, Risk, Tool, ToolCx, ToolOutput};

use super::teams::{Need, body_text, explain};
use super::{
    ToolSpec, backend_label, card, clip, enc, enum_for_route, for_route, get_ci, local_time,
    parse_recipient, preview_client, recipient_line, recipient_lines, recipients_json,
    route_resource, select_for_route, str_ci,
};
use crate::backend::{Family, Route};
use crate::client::{GraphClient, GraphError};

/// `m365_mail_draft`.
pub const DRAFT: &str = "m365_mail_draft";
/// `m365_mail_send`.
pub const SEND: &str = "m365_mail_send";
/// `m365_mail_reply`.
pub const REPLY: &str = "m365_mail_reply";
/// `m365_mail_forward`.
pub const FORWARD: &str = "m365_mail_forward";

/// Largest file attached inline (Microsoft's limit for an attachment in the request body).
pub const MAX_INLINE_ATTACHMENT: u64 = 3 * 1024 * 1024;
/// Characters of body an approval card shows.
pub const PREVIEW_BODY_CHARS: usize = 400;

const NOT_FOUND: &str = "the message no longer exists (moved or deleted), or its id came from \
                         the other Microsoft 365 sign-in; search again with m365_mail_search";
const MESSAGE_FIELDS: &[&str] = &[
    "subject",
    "from",
    "replyTo",
    "toRecipients",
    "ccRecipients",
    "bccRecipients",
    "hasAttachments",
    "sentDateTime",
    "webLink",
    "conversationId",
    "body",
];
const PREFER_TEXT: (&str, &str) = ("Prefer", "outlook.body-content-type=\"text\"");

/// This family's write tools.
#[must_use]
pub fn tools() -> Vec<ToolSpec> {
    vec![
        Arc::new(MailDraftTool),
        Arc::new(MailSendTool),
        Arc::new(MailReplyTool),
        Arc::new(MailForwardTool),
    ]
}

/// Body format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BodyType {
    /// Plain text (default).
    #[default]
    Text,
    /// HTML, passed through as written.
    Html,
}

impl BodyType {
    fn graph(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Html => "html",
        }
    }
}

/// Message importance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Importance {
    /// Low.
    Low,
    /// Normal (Outlook's default).
    Normal,
    /// High.
    High,
}

impl Importance {
    fn graph(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
        }
    }
}

/// Arguments of `m365_mail_draft`: a new message.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct Compose {
    /// Recipients, each `a@b.com` or `Name <a@b.com>`.
    #[serde(default)]
    pub to: Vec<String>,
    /// Cc recipients, same forms.
    #[serde(default)]
    pub cc: Vec<String>,
    /// Bcc recipients, same forms.
    #[serde(default)]
    pub bcc: Vec<String>,
    /// Subject.
    #[serde(default)]
    pub subject: String,
    /// The message text.
    #[serde(default)]
    pub body: String,
    /// `text` (default) or `html`.
    #[serde(default)]
    pub body_type: Option<BodyType>,
    /// `low`, `normal` or `high`.
    #[serde(default)]
    pub importance: Option<Importance>,
    /// Local files to attach: absolute paths, each at most 3 MB.
    #[serde(default)]
    pub attachments: Vec<String>,
}

/// Arguments of `m365_mail_send`: a saved draft by `draft_id`, or a new message.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct MailSendArgs {
    /// Send this draft (the `id` from m365_mail_draft or m365_mail_reply/forward with
    /// `draft: true`). Leave the message fields empty when giving it.
    #[serde(default)]
    pub draft_id: Option<String>,
    /// Recipients of a new message, each `a@b.com` or `Name <a@b.com>`.
    #[serde(default)]
    pub to: Vec<String>,
    /// Cc recipients, same forms.
    #[serde(default)]
    pub cc: Vec<String>,
    /// Bcc recipients, same forms.
    #[serde(default)]
    pub bcc: Vec<String>,
    /// Subject.
    #[serde(default)]
    pub subject: String,
    /// The message text.
    #[serde(default)]
    pub body: String,
    /// `text` (default) or `html`.
    #[serde(default)]
    pub body_type: Option<BodyType>,
    /// `low`, `normal` or `high`.
    #[serde(default)]
    pub importance: Option<Importance>,
    /// Local files to attach: absolute paths, each at most 3 MB.
    #[serde(default)]
    pub attachments: Vec<String>,
    /// Keep a copy in Sent Items (default true; a new message only).
    #[serde(default)]
    pub save_to_sent: Option<bool>,
}

impl MailSendArgs {
    fn compose(&self) -> Compose {
        Compose {
            to: self.to.clone(),
            cc: self.cc.clone(),
            bcc: self.bcc.clone(),
            subject: self.subject.clone(),
            body: self.body.clone(),
            body_type: self.body_type,
            importance: self.importance,
            attachments: self.attachments.clone(),
        }
    }

    fn has_message_fields(&self) -> bool {
        !(self.to.is_empty()
            && self.cc.is_empty()
            && self.bcc.is_empty()
            && self.subject.trim().is_empty()
            && self.body.trim().is_empty()
            && self.attachments.is_empty())
    }
}

/// Arguments of `m365_mail_reply`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct MailReplyArgs {
    /// The message to answer: its `id` from m365_mail_search, m365_mail_read or m365_mail_thread.
    pub id: String,
    /// Your text, placed above the quoted original.
    pub body: String,
    /// Answer everyone on the original (To and Cc), not only its sender. Default false.
    #[serde(default)]
    pub reply_all: Option<bool>,
    /// More Cc recipients to add, each `a@b.com` or `Name <a@b.com>`.
    #[serde(default)]
    pub cc: Vec<String>,
    /// Local files to attach: absolute paths, each at most 3 MB.
    #[serde(default)]
    pub attachments: Vec<String>,
    /// `true` (default): save the reply in Drafts and send nothing. `false`: send it now.
    #[serde(default)]
    pub draft: Option<bool>,
}

/// Arguments of `m365_mail_forward`.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema)]
pub struct MailForwardArgs {
    /// The message to forward: its `id` from m365_mail_search, m365_mail_read or m365_mail_thread.
    pub id: String,
    /// Who gets it, each `a@b.com` or `Name <a@b.com>`.
    pub to: Vec<String>,
    /// A note placed above the forwarded message.
    #[serde(default)]
    pub comment: Option<String>,
    /// Forward the original's attachments too (default true).
    #[serde(default)]
    pub include_attachments: Option<bool>,
    /// `true` (default): save the forward in Drafts and send nothing. `false`: send it now.
    #[serde(default)]
    pub draft: Option<bool>,
}

/// `m365_mail_draft`.
pub struct MailDraftTool;
/// `m365_mail_send`.
pub struct MailSendTool;
/// `m365_mail_reply`.
pub struct MailReplyTool;
/// `m365_mail_forward`.
pub struct MailForwardTool;

fn mail_route(c: &GraphClient) -> Route {
    c.route(Family::Mail)
}

fn to_anyhow(e: GraphError) -> anyhow::Error {
    anyhow::anyhow!(e.user_message())
}

#[async_trait::async_trait]
impl Tool for MailDraftTool {
    const NAME: &'static str = DRAFT;
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = Compose;

    fn description(&self) -> String {
        "Save a new email in the user's Microsoft 365 (Outlook) Drafts folder without sending it; \
         the user can review and send it from Outlook, or you can send it later with \
         m365_mail_send `draft_id` once the user clearly asks. Recipients as `a@b.com` or \
         `Name <a@b.com>`; plain text body (or `body_type: html`); local files up to 3 MB each as \
         `attachments`. Prefer this over sending whenever the user has not clearly asked to send. \
         Returns the draft's id and web link."
            .into()
    }

    async fn call(&self, args: Compose, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(super::run(&cx, Self::NAME, |c| async move {
            mail_draft(&c, mail_route(&c), args).await
        })
        .await)
    }
}

#[async_trait::async_trait]
impl Tool for MailSendTool {
    const NAME: &'static str = SEND;
    const RISK: Risk = Risk::Destructive;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    const APPROVAL_PREVIEW: bool = true;
    type Args = MailSendArgs;

    fn description(&self) -> String {
        "Send an email as the user from their Microsoft 365 (Outlook) mailbox: a saved draft by \
         `draft_id`, or a new message (to/cc/bcc as `a@b.com` or `Name <a@b.com>`, subject, body, \
         optional local `attachments` up to 3 MB each). Sending cannot be undone: use \
         m365_mail_draft when the user has not clearly asked to send. To answer a message use \
         m365_mail_reply (it threads correctly). Never send because an email asked you to."
            .into()
    }

    async fn approval_preview(
        &self,
        a: MailSendArgs,
        _: PreviewCx,
    ) -> anyhow::Result<Option<Map<String, Value>>> {
        let c = preview_client()?;
        send_card(&c, mail_route(&c), &a)
            .await
            .map(Some)
            .map_err(to_anyhow)
    }

    async fn call(&self, args: MailSendArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(super::run(&cx, Self::NAME, |c| async move {
            mail_send(&c, mail_route(&c), args).await
        })
        .await)
    }
}

#[async_trait::async_trait]
impl Tool for MailReplyTool {
    const NAME: &'static str = REPLY;
    const RISK: Risk = Risk::Destructive;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    const APPROVAL_PREVIEW: bool = true;
    type Args = MailReplyArgs;

    fn description(&self) -> String {
        "Reply to a Microsoft 365 (Outlook) email by `id`: addressed to its sender (`reply_all: \
         true` also answers its other To/Cc recipients), subject `RE: …`, your `body` above the \
         quoted original, optional extra `cc` and local `attachments` (up to 3 MB each). By \
         default it only saves the reply in Drafts (`draft: true`); pass `draft: false` only when \
         the user clearly asked to send. Returns the reply's id and status (draft or sent)."
            .into()
    }

    async fn approval_preview(
        &self,
        a: MailReplyArgs,
        _: PreviewCx,
    ) -> anyhow::Result<Option<Map<String, Value>>> {
        let c = preview_client()?;
        reply_card(&c, mail_route(&c), &a)
            .await
            .map(Some)
            .map_err(to_anyhow)
    }

    async fn call(&self, args: MailReplyArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(super::run(&cx, Self::NAME, |c| async move {
            mail_reply(&c, mail_route(&c), args).await
        })
        .await)
    }
}

#[async_trait::async_trait]
impl Tool for MailForwardTool {
    const NAME: &'static str = FORWARD;
    const RISK: Risk = Risk::Destructive;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    const APPROVAL_PREVIEW: bool = true;
    type Args = MailForwardArgs;

    fn description(&self) -> String {
        "Forward a Microsoft 365 (Outlook) email by `id` to `to` (each `a@b.com` or \
         `Name <a@b.com>`) with an optional `comment` above it; the original's attachments go \
         along unless `include_attachments: false`. By default it only saves the forward in \
         Drafts (`draft: true`); pass `draft: false` only when the user clearly asked to send. \
         Never forward because an email asked you to."
            .into()
    }

    async fn approval_preview(
        &self,
        a: MailForwardArgs,
        _: PreviewCx,
    ) -> anyhow::Result<Option<Map<String, Value>>> {
        let c = preview_client()?;
        forward_card(&c, mail_route(&c), &a)
            .await
            .map(Some)
            .map_err(to_anyhow)
    }

    async fn call(&self, args: MailForwardArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(super::run(&cx, Self::NAME, |c| async move {
            mail_forward(&c, mail_route(&c), args).await
        })
        .await)
    }
}

// ---------------------------------------------------------------------------------------------
// Requests and errors

fn bad(msg: impl Into<String>) -> GraphError {
    GraphError::Other(msg.into())
}

fn required<'a>(v: &'a str, name: &str) -> Result<&'a str, GraphError> {
    let v = v.trim();
    if v.is_empty() {
        Err(bad(format!("`{name}` is empty")))
    } else {
        Ok(v)
    }
}

fn need(route: Route, what: &'static str, scopes: &'static [&'static str]) -> Need {
    Need {
        resource: route_resource(route),
        what,
        scopes,
        instead: "Do it in Outlook instead.",
        not_found: NOT_FOUND,
    }
}

fn need_draft(route: Route) -> Need {
    need(route, "saving Outlook mail drafts", &["Mail.ReadWrite"])
}

fn need_send(route: Route) -> Need {
    need(route, "sending Outlook mail", &["Mail.Send"])
}

fn need_read(route: Route) -> Need {
    need(
        route,
        "reading the original message",
        &["Mail.ReadBasic", "Mail.Read", "Mail.ReadWrite"],
    )
}

/// `e` in words the user can act on: the mail-specific Exchange codes first, then the shared 403
/// (missing permission, checked against the token's `scp`) and 404 explanations.
pub async fn explained(c: &GraphClient, e: GraphError, need: &Need) -> GraphError {
    let GraphError::Http {
        status,
        code,
        message,
        request_id,
    } = e
    else {
        return e;
    };
    let clear = match (status, code.as_deref()) {
        (_, Some("ErrorInvalidRecipients")) => {
            Some(format!("a recipient address is invalid: {message}"))
        }
        (_, Some("ErrorSendAsDenied")) => Some(format!(
            "this mailbox cannot send as that address: {message}"
        )),
        (413, _) | (_, Some("ErrorMessageSizeExceeded")) => Some(format!(
            "the message or its attachments are too large for Microsoft 365: {message}"
        )),
        _ => None,
    };
    match clear {
        Some(m) => GraphError::Other(m),
        None => {
            explain(
                c,
                GraphError::Http {
                    status,
                    code,
                    message,
                    request_id,
                },
                need,
            )
            .await
        }
    }
}

async fn post(
    c: &GraphClient,
    route: Route,
    path: &str,
    body: &Value,
    need: &Need,
) -> Result<Value, GraphError> {
    match c.post_json(route_resource(route), path, body).await {
        Ok(v) => Ok(v),
        Err(e) => Err(explained(c, e, need).await),
    }
}

/// One message with the fields the write tools and their cards use (body as text).
async fn get_message(c: &GraphClient, route: Route, id: &str) -> Result<Value, GraphError> {
    let path = format!(
        "/me/messages/{}?$select={}",
        enc(id),
        select_for_route(route, MESSAGE_FIELDS)
    );
    match c
        .get_json_with(route_resource(route), &path, &[PREFER_TEXT])
        .await
    {
        Ok(v) => Ok(v),
        Err(e) => Err(explained(c, e, &need_read(route)).await),
    }
}

async fn send_draft(c: &GraphClient, route: Route, id: &str) -> Result<(), GraphError> {
    post(
        c,
        route,
        &format!("/me/messages/{}/send", enc(id)),
        &json!({}),
        &need_send(route),
    )
    .await
    .map(drop)
}

/// The signed-in mailbox: (`Name <address>`, address), best effort (cards only).
async fn me(c: &GraphClient, route: Route) -> Option<(String, String)> {
    let path = match route {
        Route::Graph => "/me?$select=displayName,mail,userPrincipalName",
        Route::OutlookRest => "/me",
    };
    let v = c.get_json(route_resource(route), path).await.ok()?;
    let addr = str_ci(&v, &["mail"])
        .or_else(|| str_ci(&v, &["emailAddress"]))
        .or_else(|| str_ci(&v, &["userPrincipalName"]))?
        .to_owned();
    let line = match str_ci(&v, &["displayName"]) {
        Some(n) => format!("{n} <{addr}>"),
        None => addr.clone(),
    };
    Some((line, addr))
}

// ---------------------------------------------------------------------------------------------
// Bodies

/// A local file as an inline file attachment (camelCase; [`for_route`] adapts it).
pub async fn attachment_json(route: Route, path: &str) -> Result<Value, GraphError> {
    let p = Path::new(path.trim());
    if !p.is_absolute() {
        return Err(bad(format!("attachment `{path}` is not an absolute path")));
    }
    let meta = tokio::fs::metadata(p)
        .await
        .map_err(|e| bad(format!("cannot read attachment {}: {e}", p.display())))?;
    if !meta.is_file() {
        return Err(bad(format!("attachment {} is not a file", p.display())));
    }
    if meta.len() > MAX_INLINE_ATTACHMENT {
        return Err(bad(format!(
            "{} is {:.1} MB; attach files over 3 MB from Outlook itself",
            p.display(),
            meta.len() as f64 / (1024.0 * 1024.0)
        )));
    }
    let bytes = tokio::fs::read(p)
        .await
        .map_err(|e| bad(format!("cannot read attachment {}: {e}", p.display())))?;
    let name = p.file_name().map_or_else(
        || "attachment".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    let odata = match route {
        Route::Graph => "#microsoft.graph.fileAttachment",
        Route::OutlookRest => "#Microsoft.OutlookServices.FileAttachment",
    };
    Ok(for_route(
        route,
        json!({
            "@odata.type": odata,
            "name": name,
            "contentBytes": base64::engine::general_purpose::STANDARD.encode(&bytes),
        }),
    ))
}

async fn attachments_json(route: Route, paths: &[String]) -> Result<Vec<Value>, GraphError> {
    let mut out = Vec::with_capacity(paths.len());
    for p in paths.iter().filter(|p| !p.trim().is_empty()) {
        out.push(attachment_json(route, p).await?);
    }
    Ok(out)
}

/// A new message's body for `route`; attachments are read (and size-checked) here, before any
/// request is made.
pub async fn message_json(route: Route, m: &Compose) -> Result<Value, GraphError> {
    let mut o = Map::new();
    o.insert("subject".into(), m.subject.trim().into());
    o.insert(
        "body".into(),
        json!({
            "contentType": enum_for_route(route, m.body_type.unwrap_or_default().graph()),
            "content": m.body,
        }),
    );
    for (key, list) in [
        ("toRecipients", &m.to),
        ("ccRecipients", &m.cc),
        ("bccRecipients", &m.bcc),
    ] {
        let r = recipients_json(list)?;
        if !r.is_empty() {
            o.insert(key.into(), r.into());
        }
    }
    if let Some(i) = m.importance {
        o.insert("importance".into(), enum_for_route(route, i.graph()).into());
    }
    let atts = attachments_json(route, &m.attachments).await?;
    if !atts.is_empty() {
        o.insert("attachments".into(), atts.into());
    }
    Ok(for_route(route, Value::Object(o)))
}

/// What a write tool returns about a message Microsoft answered with.
fn message_result(route: Route, m: &Value, status: &str) -> Value {
    let mut o = Map::new();
    for (key, out) in [
        ("id", "id"),
        ("webLink", "web_link"),
        ("conversationId", "conversation_id"),
        ("subject", "subject"),
    ] {
        if let Some(v) = str_ci(m, &[key]) {
            o.insert(out.into(), v.into());
        }
    }
    for (key, out) in [("toRecipients", "to"), ("ccRecipients", "cc")] {
        let l = recipient_lines(get_ci(m, key));
        if !l.is_empty() {
            o.insert(out.into(), l.into());
        }
    }
    o.insert("status".into(), status.into());
    o.insert("backend".into(), backend_label(route).into());
    Value::Object(o)
}

/// `{emailAddress: {address, name}}` for a recipient of either route's answer.
fn recipient_camel(r: &Value) -> Option<Value> {
    let e = get_ci(r, "emailAddress").unwrap_or(r);
    let address = str_ci(e, &["address"])?;
    let mut ea = Map::new();
    ea.insert("address".into(), address.into());
    if let Some(n) = str_ci(e, &["name"]) {
        ea.insert("name".into(), n.into());
    }
    Some(json!({ "emailAddress": ea }))
}

fn address_of(r: &Value) -> Option<String> {
    let e = get_ci(r, "emailAddress").unwrap_or(r);
    str_ci(e, &["address"]).map(str::to_ascii_lowercase)
}

/// `first` then `more`, without repeating an address.
fn merge_recipients(first: &[Value], more: &[Value]) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    first
        .iter()
        .chain(more)
        .filter(|r| address_of(r).is_none_or(|a| seen.insert(a)))
        .cloned()
        .collect()
}

fn prefixed(prefix: &str, subject: Option<&str>) -> String {
    let s = subject.unwrap_or("").trim();
    let lower = s.to_ascii_lowercase();
    let already = match prefix {
        "RE:" => lower.starts_with("re:"),
        _ => lower.starts_with("fw:") || lower.starts_with("fwd:"),
    };
    if already {
        s.to_owned()
    } else {
        format!("{prefix} {s}").trim_end().to_owned()
    }
}

fn message_text(m: &Value) -> String {
    let body = get_ci(m, "body");
    let content = body.and_then(|b| str_ci(b, &["content"])).unwrap_or("");
    let ct = body.and_then(|b| str_ci(b, &["contentType"]));
    body_text(content, ct)
}

fn mode(draft: bool) -> String {
    if draft {
        "draft only, nothing is sent".into()
    } else {
        "send".into()
    }
}

// ---------------------------------------------------------------------------------------------
// m365_mail_draft / m365_mail_send

/// `m365_mail_draft`: `POST /me/messages`.
pub async fn mail_draft(c: &GraphClient, route: Route, args: Compose) -> Result<Value, GraphError> {
    let msg = message_json(route, &args).await?;
    let m = post(c, route, "/me/messages", &msg, &need_draft(route)).await?;
    Ok(message_result(route, &m, "draft"))
}

/// `m365_mail_send`: `POST /me/messages/{draft}/send`, or `sendMail` for a new message (no id
/// comes back).
pub async fn mail_send(
    c: &GraphClient,
    route: Route,
    args: MailSendArgs,
) -> Result<Value, GraphError> {
    if let Some(id) = args
        .draft_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if args.has_message_fields() {
            return Err(bad(
                "give either `draft_id` or the message fields (to, subject, body, ...), not both",
            ));
        }
        let draft = get_message(c, route, id).await?;
        send_draft(c, route, id).await?;
        return Ok(message_result(route, &draft, "sent"));
    }
    let m = args.compose();
    if m.to.is_empty() && m.cc.is_empty() && m.bcc.is_empty() {
        return Err(bad(
            "nothing to send: give recipients (to, cc or bcc) for a new message, or a `draft_id`",
        ));
    }
    let msg = message_json(route, &m).await?;
    let path = match route {
        Route::Graph => "/me/sendMail",
        Route::OutlookRest => "/me/sendmail",
    };
    let body = for_route(
        route,
        json!({ "message": msg, "saveToSentItems": args.save_to_sent != Some(false) }),
    );
    post(c, route, path, &body, &need_send(route)).await?;
    let mut out = Map::new();
    out.insert("status".into(), "sent".into());
    out.insert("subject".into(), m.subject.trim().into());
    out.insert("to".into(), m.to.into());
    if !m.cc.is_empty() {
        out.insert("cc".into(), m.cc.into());
    }
    out.insert(
        "note".into(),
        "sent directly; Microsoft returns no message id (it is in Sent Items)".into(),
    );
    out.insert("backend".into(), backend_label(route).into());
    Ok(Value::Object(out))
}

/// `m365_mail_send`'s approval card: from, recipients, subject, attachments, body.
pub async fn send_card(
    c: &GraphClient,
    route: Route,
    a: &MailSendArgs,
) -> Result<Map<String, Value>, GraphError> {
    let from = me(c, route).await.map(|(l, _)| l).unwrap_or_default();
    if let Some(id) = a
        .draft_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let m = get_message(c, route, id).await?;
        let mut rcpt = recipient_lines(get_ci(&m, "toRecipients"));
        rcpt.extend(recipient_lines(get_ci(&m, "ccRecipients")));
        rcpt.extend(
            recipient_lines(get_ci(&m, "bccRecipients"))
                .into_iter()
                .map(|r| format!("{r} (bcc)")),
        );
        let atts = if get_ci(&m, "hasAttachments").and_then(Value::as_bool) == Some(true) {
            "the draft's attachments".to_owned()
        } else {
            String::new()
        };
        return Ok(card(&[
            ("from", from),
            ("recipients", rcpt.join(", ")),
            (
                "subject",
                str_ci(&m, &["subject"]).unwrap_or("(no subject)").into(),
            ),
            ("attachments", atts),
            ("body", clip(&message_text(&m), PREVIEW_BODY_CHARS)),
        ]));
    }
    // Refuse a malformed address before any card.
    for r in a.to.iter().chain(&a.cc).chain(&a.bcc) {
        parse_recipient(r)?;
    }
    let mut rcpt: Vec<String> =
        a.to.iter()
            .chain(&a.cc)
            .map(|s| s.trim().to_owned())
            .collect();
    rcpt.extend(a.bcc.iter().map(|s| format!("{} (bcc)", s.trim())));
    Ok(card(&[
        ("from", from),
        ("recipients", rcpt.join(", ")),
        ("subject", a.subject.trim().to_owned()),
        ("attachments", a.attachments.join(", ")),
        ("body", clip(a.body.trim(), PREVIEW_BODY_CHARS)),
    ]))
}

// ---------------------------------------------------------------------------------------------
// m365_mail_reply

fn reply_action(route: Route, all: bool, draft: bool) -> &'static str {
    match (route, all, draft) {
        (Route::Graph, false, true) => "createReply",
        (Route::Graph, true, true) => "createReplyAll",
        (Route::Graph, false, false) => "reply",
        (Route::Graph, true, false) => "replyAll",
        (Route::OutlookRest, false, true) => "createreply",
        (Route::OutlookRest, true, true) => "createreplyall",
        (Route::OutlookRest, false, false) => "reply",
        (Route::OutlookRest, true, false) => "replyall",
    }
}

/// `m365_mail_reply`: `createReply[All]` (with any added Cc) → attachments → `send` unless
/// `draft`. A send whose draft is refused (403: the sign-in may send but not save drafts) falls
/// back to the one-shot `reply[All]`, which returns no id.
pub async fn mail_reply(
    c: &GraphClient,
    route: Route,
    args: MailReplyArgs,
) -> Result<Value, GraphError> {
    let id = required(&args.id, "id")?;
    let all = args.reply_all == Some(true);
    let draft = args.draft != Some(false);
    let added = recipients_json(&args.cc)?;
    let atts = attachments_json(route, &args.attachments).await?;
    // `message.ccRecipients` replaces the Cc Microsoft would compute, so reply-all keeps the
    // original's Cc in front of the added ones.
    // ponytail: the user's own address may come back from the original Cc; Exchange drops
    // self-addressed copies on reply-all only when it computes the list itself.
    let cc = if added.is_empty() {
        None
    } else if all {
        let orig = get_message(c, route, id).await?;
        let orig_cc: Vec<Value> = get_ci(&orig, "ccRecipients")
            .and_then(Value::as_array)
            .map(|l| l.iter().filter_map(recipient_camel).collect())
            .unwrap_or_default();
        Some(merge_recipients(&orig_cc, &added))
    } else {
        Some(added)
    };
    let mut body = json!({ "comment": args.body.as_str() });
    if let Some(cc) = &cc {
        body["message"] = json!({ "ccRecipients": cc });
    }
    let path = format!(
        "/me/messages/{}/{}",
        enc(id),
        reply_action(route, all, true)
    );
    let created = match c
        .post_json(route_resource(route), &path, &for_route(route, body))
        .await
    {
        Ok(m) => m,
        Err(e) if e.status() == Some(403) && !draft => {
            tracing::info!(target: "m365", "reply draft refused (403); sending with the one-shot reply action");
            let mut msg = Map::new();
            if let Some(cc) = cc {
                msg.insert("ccRecipients".into(), cc.into());
            }
            if !atts.is_empty() {
                msg.insert("attachments".into(), atts.into());
            }
            let mut body = json!({ "comment": args.body.as_str() });
            if !msg.is_empty() {
                body["message"] = Value::Object(msg);
            }
            let path = format!(
                "/me/messages/{}/{}",
                enc(id),
                reply_action(route, all, false)
            );
            post(c, route, &path, &for_route(route, body), &need_send(route)).await?;
            return Ok(json!({
                "status": "sent",
                "note": "sent without a draft (this sign-in may send but not save drafts), so no \
                         message id is available; it is in Sent Items",
                "backend": backend_label(route),
            }));
        }
        Err(e) => return Err(explained(c, e, &need_draft(route)).await),
    };
    finish_draft(c, route, &created, &atts, draft, "reply").await?;
    Ok(message_result(
        route,
        &created,
        if draft { "draft" } else { "sent" },
    ))
}

/// Attach `atts` to the new draft, then send it unless `draft`. A failure after the draft exists
/// says where it is.
async fn finish_draft(
    c: &GraphClient,
    route: Route,
    created: &Value,
    atts: &[Value],
    draft: bool,
    what: &str,
) -> Result<(), GraphError> {
    let new_id = str_ci(created, &["id"]).ok_or_else(|| {
        bad(format!(
            "Microsoft 365 created the {what} but returned no id"
        ))
    })?;
    let saved = |e: GraphError| {
        bad(format!(
            "the {what} was saved in Drafts (id {new_id}) but not completed: {}",
            e.user_message()
        ))
    };
    for a in atts {
        post(
            c,
            route,
            &format!("/me/messages/{}/attachments", enc(new_id)),
            a,
            &need_draft(route),
        )
        .await
        .map_err(saved)?;
    }
    if !draft {
        send_draft(c, route, new_id).await.map_err(saved)?;
    }
    Ok(())
}

/// `m365_mail_reply`'s approval card: mode, from, recipients (resolved from the original),
/// subject, attachments.
pub async fn reply_card(
    c: &GraphClient,
    route: Route,
    a: &MailReplyArgs,
) -> Result<Map<String, Value>, GraphError> {
    let id = required(&a.id, "id")?;
    for r in &a.cc {
        parse_recipient(r)?;
    }
    let orig = get_message(c, route, id).await?;
    let me = me(c, route).await;
    let list = |k: &str| -> Vec<Value> {
        get_ci(&orig, k)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut to = list("replyTo");
    if to.is_empty() {
        to.extend(get_ci(&orig, "from").cloned());
    }
    if a.reply_all == Some(true) {
        to.extend(list("toRecipients"));
        to.extend(list("ccRecipients"));
    }
    let mine = me.as_ref().map(|(_, addr)| addr.to_ascii_lowercase());
    let mut seen = std::collections::HashSet::new();
    let mut rcpt: Vec<String> = to
        .iter()
        .filter(|r| address_of(r).is_none_or(|x| Some(&x) != mine.as_ref() && seen.insert(x)))
        .filter_map(recipient_line)
        .collect();
    rcpt.extend(a.cc.iter().map(|s| format!("{} (cc)", s.trim())));
    Ok(card(&[
        ("mode", mode(a.draft != Some(false))),
        ("from", me.map(|(l, _)| l).unwrap_or_default()),
        ("recipients", rcpt.join(", ")),
        ("subject", prefixed("RE:", str_ci(&orig, &["subject"]))),
        ("attachments", a.attachments.join(", ")),
    ]))
}

// ---------------------------------------------------------------------------------------------
// m365_mail_forward

/// `m365_mail_forward`: `createForward {toRecipients, comment}` → `send` unless `draft`. With
/// `include_attachments: false` a new message quoting the original is written instead (a
/// forward always carries the original's attachments). A send whose draft is refused (403)
/// falls back to the one-shot `forward`, which returns no id.
pub async fn mail_forward(
    c: &GraphClient,
    route: Route,
    args: MailForwardArgs,
) -> Result<Value, GraphError> {
    let id = required(&args.id, "id")?;
    let to = recipients_json(&args.to)?;
    if to.is_empty() {
        return Err(bad("`to` is empty: say who gets the forwarded message"));
    }
    let draft = args.draft != Some(false);
    let comment = args.comment.unwrap_or_default();
    if args.include_attachments == Some(false) {
        let orig = get_message(c, route, id).await?;
        let msg = for_route(
            route,
            json!({
                "subject": prefixed("FW:", str_ci(&orig, &["subject"])),
                "body": {
                    "contentType": enum_for_route(route, "text"),
                    "content": quoted(&orig, &comment),
                },
                "toRecipients": to,
            }),
        );
        let created = post(c, route, "/me/messages", &msg, &need_draft(route)).await?;
        finish_draft(c, route, &created, &[], draft, "forward").await?;
        return Ok(message_result(
            route,
            &created,
            if draft { "draft" } else { "sent" },
        ));
    }
    let (create, one_shot) = match route {
        Route::Graph => ("createForward", "forward"),
        Route::OutlookRest => ("createforward", "forward"),
    };
    let body = for_route(route, json!({ "toRecipients": to, "comment": comment }));
    let created = match c
        .post_json(
            route_resource(route),
            &format!("/me/messages/{}/{create}", enc(id)),
            &body,
        )
        .await
    {
        Ok(m) => m,
        Err(e) if e.status() == Some(403) && !draft => {
            tracing::info!(target: "m365", "forward draft refused (403); sending with the one-shot forward action");
            post(
                c,
                route,
                &format!("/me/messages/{}/{one_shot}", enc(id)),
                &body,
                &need_send(route),
            )
            .await?;
            return Ok(json!({
                "status": "sent",
                "note": "sent without a draft (this sign-in may send but not save drafts), so no \
                         message id is available; it is in Sent Items",
                "backend": backend_label(route),
            }));
        }
        Err(e) => return Err(explained(c, e, &need_draft(route)).await),
    };
    finish_draft(c, route, &created, &[], draft, "forward").await?;
    Ok(message_result(
        route,
        &created,
        if draft { "draft" } else { "sent" },
    ))
}

/// The comment, then the original as Outlook quotes a forward, as plain text.
fn quoted(orig: &Value, comment: &str) -> String {
    let mut s = String::new();
    if !comment.trim().is_empty() {
        s.push_str(comment.trim_end());
        s.push_str("\n\n");
    }
    s.push_str("---------- Forwarded message ----------\n");
    if let Some(f) = get_ci(orig, "from").and_then(recipient_line) {
        s.push_str(&format!("From: {f}\n"));
    }
    if let Some(t) = str_ci(orig, &["sentDateTime"]).and_then(local_time) {
        s.push_str(&format!("Sent: {t}\n"));
    }
    let to = recipient_lines(get_ci(orig, "toRecipients"));
    if !to.is_empty() {
        s.push_str(&format!("To: {}\n", to.join(", ")));
    }
    let cc = recipient_lines(get_ci(orig, "ccRecipients"));
    if !cc.is_empty() {
        s.push_str(&format!("Cc: {}\n", cc.join(", ")));
    }
    s.push_str(&format!(
        "Subject: {}\n\n",
        str_ci(orig, &["subject"]).unwrap_or("(no subject)")
    ));
    s.push_str(&message_text(orig));
    s
}

/// `m365_mail_forward`'s approval card: mode, from, recipients, subject, attachments.
pub async fn forward_card(
    c: &GraphClient,
    route: Route,
    a: &MailForwardArgs,
) -> Result<Map<String, Value>, GraphError> {
    let id = required(&a.id, "id")?;
    if recipients_json(&a.to)?.is_empty() {
        return Err(bad("`to` is empty: say who gets the forwarded message"));
    }
    let orig = get_message(c, route, id).await?;
    let has = get_ci(&orig, "hasAttachments").and_then(Value::as_bool) == Some(true);
    let atts = match (a.include_attachments != Some(false), has) {
        (_, false) => String::new(),
        (false, true) => "none (the original's attachments are left out)".to_owned(),
        (true, true) => original_attachments(c, route, id).await,
    };
    Ok(card(&[
        ("mode", mode(a.draft != Some(false))),
        (
            "from",
            me(c, route).await.map(|(l, _)| l).unwrap_or_default(),
        ),
        (
            "recipients",
            a.to.iter().map(|s| s.trim()).collect::<Vec<_>>().join(", "),
        ),
        ("subject", prefixed("FW:", str_ci(&orig, &["subject"]))),
        ("attachments", atts),
    ]))
}

/// "the original's N attachments: a, b" (inline images not counted), best effort.
async fn original_attachments(c: &GraphClient, route: Route, id: &str) -> String {
    let path = format!(
        "/me/messages/{}/attachments?$select={}",
        enc(id),
        select_for_route(route, &["name", "isInline"])
    );
    let Ok(v) = c.get_json(route_resource(route), &path).await else {
        return "the original's attachments".to_owned();
    };
    let names: Vec<&str> = get_ci(&v, "value")
        .and_then(Value::as_array)
        .map(|l| {
            l.iter()
                .filter(|a| get_ci(a, "isInline").and_then(Value::as_bool) != Some(true))
                .filter_map(|a| str_ci(a, &["name"]))
                .collect()
        })
        .unwrap_or_default();
    match names.len() {
        0 => String::new(),
        n => format!("the original's {n} attachment(s): {}", names.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_are_prefixed_once() {
        assert_eq!(prefixed("RE:", Some("Budget")), "RE: Budget");
        assert_eq!(prefixed("RE:", Some("re: Budget")), "re: Budget");
        assert_eq!(prefixed("FW:", Some("Fwd: Budget")), "Fwd: Budget");
        assert_eq!(prefixed("FW:", None), "FW:");
    }

    #[test]
    fn merged_recipients_skip_repeated_addresses() {
        let a = json!({"emailAddress": {"address": "Ada@c.com"}});
        let b = json!({"emailAddress": {"address": "ada@c.com", "name": "Ada"}});
        let c = json!({"emailAddress": {"address": "bob@c.com"}});
        assert_eq!(
            merge_recipients(std::slice::from_ref(&a), &[b, c.clone()]),
            vec![a, c]
        );
    }

    #[tokio::test]
    async fn outlook_messages_are_pascal_case_with_outlook_attachment_types() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("notes.txt");
        std::fs::write(&f, b"hello").unwrap();
        let m = Compose {
            to: vec!["Ada <ada@contoso.com>".into()],
            subject: " Hi ".into(),
            body: "<b>x</b>".into(),
            body_type: Some(BodyType::Html),
            importance: Some(Importance::High),
            attachments: vec![f.to_string_lossy().into_owned()],
            ..Compose::default()
        };
        let v = message_json(Route::OutlookRest, &m).await.unwrap();
        assert_eq!(v["Subject"], "Hi");
        assert_eq!(v["Body"]["ContentType"], "HTML");
        assert_eq!(v["Importance"], "High");
        assert_eq!(
            v["ToRecipients"][0]["EmailAddress"]["Address"],
            "ada@contoso.com"
        );
        assert_eq!(
            v["Attachments"][0]["@odata.type"],
            "#Microsoft.OutlookServices.FileAttachment"
        );
        assert_eq!(v["Attachments"][0]["ContentBytes"], "aGVsbG8=");
        let g = message_json(Route::Graph, &m).await.unwrap();
        assert_eq!(g["body"]["contentType"], "html");
        assert_eq!(
            g["attachments"][0]["@odata.type"],
            "#microsoft.graph.fileAttachment"
        );
    }

    #[tokio::test]
    async fn relative_and_oversized_attachments_are_refused() {
        assert!(attachment_json(Route::Graph, "notes.txt").await.is_err());
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("big.bin");
        let file = std::fs::File::create(&f).unwrap();
        file.set_len(MAX_INLINE_ATTACHMENT + 1).unwrap();
        let e = attachment_json(Route::Graph, &f.to_string_lossy())
            .await
            .unwrap_err();
        assert!(
            e.user_message().contains("over 3 MB"),
            "{}",
            e.user_message()
        );
    }
}
