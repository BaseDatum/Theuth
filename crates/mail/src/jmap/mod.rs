//! JMAP backend (RFC 8620/8621) on Stalwart's `jmap-client`: Fastmail, Stalwart, Cyrus.
//!
//! - Session: `<base>/.well-known/jmap` ([`AccountConfig::jmap_session_base`]); redirects are
//!   followed only to the base host and `api.` / `jmap.` / `mail.` / `www.` of the address domain.
//!   The mail account is the session's primary account for `urn:ietf:params:jmap:mail`.
//! - Paging: `Email/query` position cursors; `Email/get` by back-reference in the same request.
//! - Send: `Email/set` create in Drafts + `EmailSubmission/set` with `onSuccessUpdateEmail`
//!   moving it to Sent (whole `mailboxIds`/`keywords` replaced, never patched with `false`).
//! - Flags: read-modify-write of the whole `keywords` map, for the same reason.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, TimeZone, Utc};
use jmap_client::client::{Client, Credentials};
use jmap_client::core::error::{MethodErrorType, ProblemDetails};
use jmap_client::core::query::Filter as QFilter;
use jmap_client::email::{self, Email, EmailBodyPart, Header, HeaderValue, Property};
use jmap_client::mailbox::Role;
use jmap_client::{Get, Set};
use parking_lot::Mutex;

use crate::backend::{
    AccountHealth, Address, AttachmentMeta, Changes, Draft, Filter, Listing, MailBackend,
    MailError, MailResult, MailboxInfo, Message, Page, Summary,
};
use crate::config::{AccountConfig, AccountKind, AuthKind};

/// Body values above this many bytes are truncated by the server.
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Largest single attachment `send` uploads.
pub const MAX_ATTACHMENT_BYTES: u64 = 50 * 1024 * 1024;
/// Most changes one `Email/changes` call returns.
const MAX_CHANGES: usize = 500;
/// HTTP timeout for every JMAP request.
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

const MAIL_CAPABILITY: &str = "urn:ietf:params:jmap:mail";

/// A JMAP account.
pub struct JmapBackend {
    client: Client,
    address: String,
    display_name: Option<String>,
    mailboxes: Mutex<Option<Arc<Vec<MailboxInfo>>>>,
    identity: Mutex<Option<String>>,
}

/// Map a `jmap-client` error onto [`MailError`].
#[must_use]
pub fn map_err(e: jmap_client::Error) -> MailError {
    use jmap_client::Error as E;
    match e {
        E::Transport(t) => {
            if let Some(s) = t.status() {
                status_err(s.as_u16(), &t.to_string())
            } else {
                MailError::Network(t.to_string())
            }
        }
        E::Problem(p) => problem_err(&p),
        E::Server(s) => {
            let code = s
                .split_whitespace()
                .next()
                .and_then(|c| c.parse::<u16>().ok())
                .unwrap_or(0);
            status_err(code, &s)
        }
        E::Method(m) => {
            let name = match m.error() {
                MethodErrorType::CannotCalculateChanges => "cannotCalculateChanges",
                MethodErrorType::AccountNotFound => "accountNotFound",
                MethodErrorType::AccountReadOnly => "accountReadOnly",
                MethodErrorType::Forbidden => "forbidden",
                MethodErrorType::InvalidArguments => "invalidArguments",
                MethodErrorType::RequestTooLarge => "requestTooLarge",
                MethodErrorType::StateMismatch => "stateMismatch",
                MethodErrorType::UnknownMethod => "unknownMethod",
                MethodErrorType::ServerUnavailable => "serverUnavailable",
                _ => "serverFail",
            };
            MailError::Protocol(format!("{name}: {m}"))
        }
        E::Set(s) => {
            let text = s.to_string();
            if text.starts_with("notFound") {
                MailError::NotFound(text)
            } else {
                MailError::Protocol(text)
            }
        }
        E::Parse(p) => MailError::Protocol(format!("unreadable JMAP response: {p}")),
        E::Internal(s) => MailError::Protocol(s),
        #[allow(unreachable_patterns)]
        other => MailError::Other(other.to_string()),
    }
}

fn status_err(code: u16, text: &str) -> MailError {
    match code {
        401 | 403 => MailError::Auth(format!("HTTP {code}")),
        404 => MailError::NotFound(format!("JMAP endpoint ({text})")),
        _ => MailError::Protocol(text.to_owned()),
    }
}

fn problem_err(p: &ProblemDetails) -> MailError {
    let detail = p
        .detail()
        .or(p.title())
        .map_or_else(|| format!("{:?}", p.error()), str::to_owned);
    match p.status() {
        Some(s) => status_err(u16::try_from(s).unwrap_or(0), &detail),
        None => MailError::Protocol(detail),
    }
}

fn ts(t: Option<i64>) -> DateTime<Utc> {
    t.and_then(|s| Utc.timestamp_opt(s, 0).single())
        .unwrap_or_else(|| Utc.timestamp_opt(0, 0).single().unwrap_or_default())
}

fn addrs(list: Option<&[email::EmailAddress<Get>]>) -> Vec<Address> {
    list.unwrap_or_default()
        .iter()
        .map(|a| Address {
            name: a.name().map(str::to_owned).filter(|n| !n.trim().is_empty()),
            email: a.email().to_owned(),
        })
        .collect()
}

fn role_name(r: &Role) -> Option<String> {
    Some(
        match r {
            Role::Archive => "archive",
            Role::Drafts => "drafts",
            Role::Important => "important",
            Role::Inbox => "inbox",
            Role::Junk => "junk",
            Role::Sent => "sent",
            Role::Trash => "trash",
            Role::Other(o) => return Some(o.to_ascii_lowercase()),
            Role::None => return None,
        }
        .to_owned(),
    )
}

/// Order: inbox first, then by path (case-insensitive).
fn sort_mailboxes(v: &mut [MailboxInfo]) {
    v.sort_by(|a, b| {
        (a.role.as_deref() != Some("inbox"))
            .cmp(&(b.role.as_deref() != Some("inbox")))
            .then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
    });
}

/// Resolve a mailbox argument: id, full path, name, then role, case-insensitive.
#[must_use]
pub fn resolve_mailbox<'a>(boxes: &'a [MailboxInfo], arg: &str) -> Option<&'a MailboxInfo> {
    let arg = arg.trim().trim_matches('/');
    boxes
        .iter()
        .find(|m| m.id == arg)
        .or_else(|| boxes.iter().find(|m| m.path.eq_ignore_ascii_case(arg)))
        .or_else(|| boxes.iter().find(|m| m.name.eq_ignore_ascii_case(arg)))
        .or_else(|| {
            boxes.iter().find(|m| {
                m.role
                    .as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case(arg))
            })
        })
}

/// A MIME type from a file extension.
#[must_use]
pub fn mime_for(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "xml" => "application/xml",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "ics" => "text/calendar",
        "eml" => "message/rfc822",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

/// HTML to readable text (markdown flavoured) for `html_as_text`.
#[must_use]
pub fn html_to_text(html: &str) -> String {
    use html_to_markdown_rs::{ConversionOptions, PreprocessingOptions, PreprocessingPreset};
    let options = ConversionOptions {
        extract_metadata: false,
        skip_images: true,
        exclude_selectors: vec![
            "script".to_owned(),
            "style".to_owned(),
            "noscript".to_owned(),
            "head".to_owned(),
        ],
        preprocessing: PreprocessingOptions {
            enabled: false,
            preset: PreprocessingPreset::Minimal,
            remove_navigation: false,
            remove_forms: false,
        },
        ..ConversionOptions::default()
    };
    match html_to_markdown_rs::convert(html, options) {
        Ok(r) => r.content.unwrap_or_default().trim().to_owned(),
        Err(e) => {
            tracing::debug!(target: "mail", error = %e, "html conversion failed");
            String::new()
        }
    }
}

fn summary_props() -> Vec<Property> {
    vec![
        Property::Id,
        Property::ThreadId,
        Property::MailboxIds,
        Property::Keywords,
        Property::Size,
        Property::ReceivedAt,
        Property::From,
        Property::To,
        Property::Subject,
        Property::Preview,
        Property::HasAttachment,
    ]
}

/// `header:List-Unsubscribe` (raw form: servers refuse `asText` on `List-*` headers).
fn list_unsubscribe() -> Header {
    Header::as_raw("List-Unsubscribe", false)
}

fn summary_of(e: &Email<Get>) -> Summary {
    let kw = e.keywords();
    Summary {
        id: e.id().unwrap_or_default().to_owned(),
        thread_id: e.thread_id().map(str::to_owned),
        mailbox_ids: e.mailbox_ids().into_iter().map(str::to_owned).collect(),
        from: addrs(e.from()),
        to: addrs(e.to()),
        subject: e.subject().unwrap_or_default().to_owned(),
        received_at: ts(e.received_at()),
        preview: e.preview().unwrap_or_default().to_owned(),
        seen: kw.iter().any(|k| k.eq_ignore_ascii_case("$seen")),
        flagged: kw.iter().any(|k| k.eq_ignore_ascii_case("$flagged")),
        has_attachment: e.has_attachment(),
        size: e.size() as u64,
    }
}

fn body_text(e: &Email<Get>, parts: Option<&[EmailBodyPart<Get>]>, mime: &str) -> Option<String> {
    let mut out = String::new();
    for p in parts.unwrap_or_default() {
        let is = p
            .content_type()
            .is_some_and(|t| t.eq_ignore_ascii_case(mime));
        if !is {
            continue;
        }
        if let Some(v) = p.part_id().and_then(|id| e.body_value(id)) {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(v.value());
        }
    }
    (!out.trim().is_empty()).then(|| out.replace("\r\n", "\n"))
}

/// The [`Message`] for a full `Email/get` result.
#[must_use]
pub fn message_of(e: &Email<Get>) -> Message {
    let text = body_text(e, e.text_body(), "text/plain");
    let html_as_text = if text.is_none() {
        body_text(e, e.html_body(), "text/html")
            .map(|h| html_to_text(&h))
            .filter(|t| !t.is_empty())
    } else {
        None
    };
    let mut headers = Vec::new();
    if let Some(HeaderValue::AsText(v)) = e.header(&list_unsubscribe()) {
        let v = v.split_whitespace().collect::<Vec<_>>().join(" ");
        if !v.is_empty() {
            headers.push(("List-Unsubscribe".to_owned(), v));
        }
    }
    let attachments = e
        .attachments()
        .unwrap_or_default()
        .iter()
        .filter_map(|p| {
            Some(AttachmentMeta {
                part: p.blob_id()?.to_owned(),
                name: p.name().map(str::to_owned),
                mime: p
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_owned(),
                size: p.size() as u64,
                inline: p
                    .content_disposition()
                    .is_some_and(|d| d.eq_ignore_ascii_case("inline")),
            })
        })
        .collect();
    Message {
        summary: summary_of(e),
        cc: addrs(e.cc()),
        bcc: addrs(e.bcc()),
        reply_to: addrs(e.reply_to()),
        message_id: e.message_id().unwrap_or_default().to_vec(),
        in_reply_to: e.in_reply_to().unwrap_or_default().to_vec(),
        references: e.references().unwrap_or_default().to_vec(),
        sent_at: e.sent_at().map(|t| ts(Some(t))),
        headers,
        text,
        html_as_text,
        attachments,
    }
}

fn cursor_pos(page: &Page) -> MailResult<i32> {
    match page.cursor.as_deref() {
        None => Ok(0),
        Some(c) => c
            .trim()
            .parse::<i32>()
            .ok()
            .filter(|p| *p >= 0)
            .ok_or_else(|| MailError::Config(format!("cursor `{c}` is not from this account"))),
    }
}

fn filter_conditions(mailbox: Option<&str>, f: &Filter) -> Vec<email::query::Filter> {
    let mut c = Vec::new();
    if let Some(m) = mailbox {
        c.push(email::query::Filter::in_mailbox(m));
    }
    match f.unread {
        Some(true) => c.push(email::query::Filter::not_keyword("$seen")),
        Some(false) => c.push(email::query::Filter::has_keyword("$seen")),
        None => {}
    }
    if let Some(from) = f.from.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        c.push(email::query::Filter::from(from));
    }
    if let Some(t) = f.since {
        c.push(email::query::Filter::after(t.timestamp()));
    }
    if let Some(t) = f.until {
        c.push(email::query::Filter::before(t.timestamp()));
    }
    if let Some(a) = f.has_attachment {
        c.push(email::query::Filter::has_attachment(a));
    }
    c
}

impl JmapBackend {
    /// Fetch the JMAP session for `account` with `password` (the resolved vault secret).
    pub async fn connect(account: &AccountConfig, password: &str) -> MailResult<Self> {
        let base = account.jmap_session_base();
        let parsed = url::Url::parse(&base)
            .map_err(|e| MailError::Config(format!("JMAP session URL `{base}`: {e}")))?;
        let mut trusted: Vec<String> = parsed.host_str().map(str::to_owned).into_iter().collect();
        let domain = account.domain().to_ascii_lowercase();
        if !domain.is_empty() {
            trusted.push(domain.clone());
            for sub in ["api", "jmap", "mail", "www"] {
                trusted.push(format!("{sub}.{domain}"));
            }
        }
        let credentials = match account.auth {
            AuthKind::Basic => Credentials::basic(account.login(), password),
            AuthKind::Bearer => Credentials::bearer(password),
        };
        let invalid_certs = account
            .jmap
            .as_ref()
            .is_some_and(|j| j.accept_invalid_certs)
            && parsed.host_str().is_some_and(crate::config::is_loopback);
        let mut client = Client::new()
            .credentials(credentials)
            .timeout(TIMEOUT)
            .accept_invalid_certs(invalid_certs)
            .follow_redirects(trusted)
            .connect(&base)
            .await
            .map_err(map_err)?;
        let session = client.session();
        let mail_account = session
            .primary_accounts()
            .find(|(cap, _)| cap.as_str() == MAIL_CAPABILITY)
            .map(|(_, id)| id.clone())
            .ok_or_else(|| {
                MailError::Protocol(format!(
                    "the JMAP server at {base} offers no mail account ({MAIL_CAPABILITY})"
                ))
            })?;
        client.set_default_account_id(mail_account);
        tracing::info!(target: "mail", account = %account.name, api = %session.api_url(), "JMAP session ready");
        Ok(Self {
            client,
            address: account.address.clone(),
            display_name: account.display_name.clone(),
            mailboxes: Mutex::new(None),
            identity: Mutex::new(None),
        })
    }

    fn api_url(&self) -> String {
        self.client.session().api_url().to_owned()
    }

    async fn fetch_mailboxes(&self) -> MailResult<Arc<Vec<MailboxInfo>>> {
        let mut request = self.client.build();
        request.get_mailbox();
        let mut list = request
            .send_get_mailbox()
            .await
            .map_err(map_err)?
            .take_list();
        let by_id: BTreeMap<String, (String, Option<String>)> = list
            .iter()
            .map(|m| {
                (
                    m.id().unwrap_or_default().to_owned(),
                    (
                        m.name().unwrap_or_default().to_owned(),
                        m.parent_id().map(str::to_owned),
                    ),
                )
            })
            .collect();
        let path_of = |id: &str| {
            let mut parts = Vec::new();
            let mut cur = Some(id.to_owned());
            while let Some(c) = cur.take() {
                let Some((name, parent)) = by_id.get(&c) else {
                    break;
                };
                parts.push(name.clone());
                if parts.len() > 32 {
                    break;
                }
                cur = parent.clone();
            }
            parts.reverse();
            parts.join("/")
        };
        let mut out: Vec<MailboxInfo> = list
            .iter_mut()
            .map(|m| {
                let id = m.id().unwrap_or_default().to_owned();
                MailboxInfo {
                    path: path_of(&id),
                    name: m.name().unwrap_or_default().to_owned(),
                    role: role_name(&m.role()),
                    total: u32::try_from(m.total_emails()).ok(),
                    unread: u32::try_from(m.unread_emails()).ok(),
                    id,
                }
            })
            .collect();
        sort_mailboxes(&mut out);
        let out = Arc::new(out);
        *self.mailboxes.lock() = Some(out.clone());
        Ok(out)
    }

    /// The mailbox `arg` names (cached list, refreshed once on a miss).
    async fn mailbox(&self, arg: &str) -> MailResult<MailboxInfo> {
        let cached = self.mailboxes.lock().clone();
        if let Some(boxes) = cached
            && let Some(m) = resolve_mailbox(&boxes, arg)
        {
            return Ok(m.clone());
        }
        let boxes = self.fetch_mailboxes().await?;
        resolve_mailbox(&boxes, arg).cloned().ok_or_else(|| {
            MailError::NotFound(format!(
                "mailbox `{arg}`; known: {}",
                boxes
                    .iter()
                    .map(|m| m.path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })
    }

    async fn role(&self, role: &str) -> Option<MailboxInfo> {
        self.mailbox(role)
            .await
            .ok()
            .filter(|m| m.role.as_deref() == Some(role))
    }

    async fn query(
        &self,
        conditions: Vec<email::query::Filter>,
        page: &Page,
    ) -> MailResult<Listing> {
        let position = cursor_pos(page)?;
        let limit = page.limit.clamp(1, 100) as usize;
        let mut request = self.client.build();
        let q = request.query_email();
        if !conditions.is_empty() {
            q.filter(QFilter::and(conditions));
        }
        q.sort([email::query::Comparator::received_at().descending()])
            .position(position)
            .limit(limit)
            .calculate_total(true);
        let reference = q.result_reference();
        request
            .get_email()
            .ids_ref(reference)
            .properties(summary_props());
        let mut responses = request
            .send()
            .await
            .map_err(map_err)?
            .unwrap_method_responses();
        if responses.len() != 2 {
            return Err(MailError::Protocol(format!(
                "expected 2 method responses, got {}",
                responses.len()
            )));
        }
        let mut got = responses
            .pop()
            .expect("len 2")
            .unwrap_get_email()
            .map_err(map_err)?;
        let q = responses
            .pop()
            .expect("len 2")
            .unwrap_query_email()
            .map_err(map_err)?;
        let ids = q.ids().to_vec();
        let mut by_id: std::collections::HashMap<String, Email<Get>> = got
            .take_list()
            .into_iter()
            .filter_map(|e| Some((e.id()?.to_owned(), e)))
            .collect();
        let items: Vec<Summary> = ids
            .iter()
            .filter_map(|id| by_id.remove(id))
            .map(|e| summary_of(&e))
            .collect();
        let total = q.total().map(|t| t as u64);
        let end = i64::from(q.position().max(position)) + ids.len() as i64;
        let more = match total {
            Some(t) => (end as u64) < t,
            None => ids.len() == limit,
        };
        Ok(Listing {
            items,
            next_cursor: (more && !ids.is_empty()).then(|| end.to_string()),
            total,
        })
    }

    async fn identity_id(&self) -> MailResult<String> {
        if let Some(id) = self.identity.lock().clone() {
            return Ok(id);
        }
        let mut request = self.client.build();
        request.get_identity();
        let list = request
            .send_get_identity()
            .await
            .map_err(map_err)?
            .take_list();
        let me = self.address.to_ascii_lowercase();
        let wildcard = me
            .rsplit_once('@')
            .map(|(_, d)| format!("*@{d}"))
            .unwrap_or_default();
        let pick = list
            .iter()
            .find(|i| i.email().is_some_and(|e| e.eq_ignore_ascii_case(&me)))
            .or_else(|| list.iter().find(|i| i.email().is_some_and(|e| e.eq_ignore_ascii_case(&wildcard))))
            .and_then(|i| i.id())
            .map(str::to_owned)
            .ok_or_else(|| {
                MailError::Config(format!(
                    "the JMAP server has no sending identity for {}; add one in the mail provider's settings",
                    self.address
                ))
            })?;
        *self.identity.lock() = Some(pick.clone());
        Ok(pick)
    }

    async fn upload_attachments(&self, draft: &Draft) -> MailResult<Vec<EmailBodyPart<Set>>> {
        let mut parts = Vec::new();
        for path in &draft.attachments {
            let meta = tokio::fs::metadata(path)
                .await
                .map_err(|e| MailError::NotFound(format!("attachment {}: {e}", path.display())))?;
            if meta.len() > MAX_ATTACHMENT_BYTES {
                return Err(MailError::Config(format!(
                    "attachment {} is {} bytes; the limit is {MAX_ATTACHMENT_BYTES}",
                    path.display(),
                    meta.len()
                )));
            }
            let bytes = tokio::fs::read(path)
                .await
                .map_err(|e| MailError::Other(format!("read {}: {e}", path.display())))?;
            let mime = mime_for(path);
            let up = self
                .client
                .upload(None, bytes, Some(mime))
                .await
                .map_err(map_err)?;
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "attachment".into());
            parts.push(
                EmailBodyPart::new()
                    .blob_id(up.blob_id())
                    .name(name)
                    .content_type(mime),
            );
        }
        Ok(parts)
    }

    /// Fill `e` (an `Email/set` create) from `draft`.
    fn fill(
        &self,
        e: &mut Email<Set>,
        draft: &Draft,
        mailbox: &str,
        attachments: Vec<EmailBodyPart<Set>>,
    ) {
        let from = match self
            .display_name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
        {
            Some(n) => email::EmailAddress::from((n, self.address.as_str())),
            None => email::EmailAddress::from(self.address.as_str()),
        };
        let conv = |l: &[Address]| -> Vec<email::EmailAddress> {
            l.iter()
                .map(|a| match a.name.as_deref() {
                    Some(n) => email::EmailAddress::from((n, a.email.as_str())),
                    None => email::EmailAddress::from(a.email.as_str()),
                })
                .collect()
        };
        e.mailbox_ids([mailbox])
            .keywords(["$draft", "$seen"])
            .from([from])
            .subject(draft.subject.clone());
        if !draft.to.is_empty() {
            e.to(conv(&draft.to));
        }
        if !draft.cc.is_empty() {
            e.cc(conv(&draft.cc));
        }
        if !draft.bcc.is_empty() {
            e.bcc(conv(&draft.bcc));
        }
        if let Some(r) = &draft.in_reply_to {
            e.in_reply_to([r.clone()]);
        }
        if !draft.references.is_empty() {
            e.references(draft.references.clone());
        }
        e.body_value("t".into(), draft.text.as_str());
        e.text_body(EmailBodyPart::new().part_id("t").content_type("text/plain"));
        if let Some(h) = &draft.html {
            e.body_value("h".into(), h.as_str());
            e.html_body(EmailBodyPart::new().part_id("h").content_type("text/html"));
        }
        for a in attachments {
            e.attachment(a);
        }
    }

    async fn drafts_mailbox(&self) -> MailResult<MailboxInfo> {
        if let Some(m) = self.role("drafts").await {
            return Ok(m);
        }
        self.mailbox("Drafts").await.map_err(|_| {
            MailError::NotFound("the account has no Drafts mailbox (role drafts)".into())
        })
    }
}

#[async_trait::async_trait]
impl MailBackend for JmapBackend {
    fn kind(&self) -> AccountKind {
        AccountKind::Jmap
    }

    async fn mailboxes(&self) -> MailResult<Vec<MailboxInfo>> {
        Ok(self.fetch_mailboxes().await?.as_ref().clone())
    }

    async fn list(&self, mailbox: &str, filter: &Filter, page: &Page) -> MailResult<Listing> {
        let m = self.mailbox(mailbox).await?;
        self.query(filter_conditions(Some(&m.id), filter), page)
            .await
    }

    async fn search(&self, query_text: &str, page: &Page) -> MailResult<Listing> {
        self.query(vec![email::query::Filter::text(query_text)], page)
            .await
    }

    async fn get(&self, id: &str) -> MailResult<Message> {
        let mut request = self.client.build();
        let mut props = summary_props();
        props.extend([
            Property::Cc,
            Property::Bcc,
            Property::ReplyTo,
            Property::MessageId,
            Property::InReplyTo,
            Property::References,
            Property::SentAt,
            Property::BodyValues,
            Property::TextBody,
            Property::HtmlBody,
            Property::Attachments,
            Property::Header(list_unsubscribe()),
        ]);
        let g = request.get_email().ids([id]).properties(props);
        g.arguments()
            .fetch_text_body_values(true)
            .fetch_html_body_values(true)
            .max_body_value_bytes(MAX_BODY_BYTES);
        let mut resp = request.send_get_email().await.map_err(map_err)?;
        let e = resp
            .pop()
            .ok_or_else(|| MailError::NotFound(format!("message {id}")))?;
        Ok(message_of(&e))
    }

    async fn attachment(&self, id: &str, part: &str) -> MailResult<Vec<u8>> {
        let m = self.get(id).await?;
        if !m.attachments.iter().any(|a| a.part == part) {
            return Err(MailError::NotFound(format!(
                "message {id} has no attachment part {part}"
            )));
        }
        self.client.download(part).await.map_err(map_err)
    }

    async fn send(&self, draft: &Draft) -> MailResult<String> {
        if draft.recipients().next().is_none() {
            return Err(MailError::Config("no recipients".into()));
        }
        let identity = self.identity_id().await?;
        let drafts = self.drafts_mailbox().await?;
        let sent = self.role("sent").await.unwrap_or_else(|| drafts.clone());
        let attachments = self.upload_attachments(draft).await?;
        let mut request = self.client.build();
        let e = request.set_email().create_with_id("mail");
        self.fill(e, draft, &drafts.id, attachments);
        let sub = request.set_email_submission();
        sub.create_with_id("sub")
            .email_id("#mail")
            .identity_id(identity);
        sub.arguments()
            .on_success_update_email("sub")
            .mailbox_ids([sent.id.as_str()])
            .keywords(["$seen"]);
        let mut responses = request
            .send()
            .await
            .map_err(map_err)?
            .unwrap_method_responses();
        if responses.len() < 2 {
            return Err(MailError::Protocol(format!(
                "expected Email/set and EmailSubmission/set responses, got {}",
                responses.len()
            )));
        }
        let mut email_set = responses.remove(0).unwrap_set_email().map_err(map_err)?;
        let created = email_set.created("mail").map_err(map_err)?;
        let id = created.id().unwrap_or_default().to_owned();
        let mut sub_set = responses
            .remove(0)
            .unwrap_set_email_submission()
            .map_err(map_err)?;
        sub_set.created("sub").map_err(|e| {
            let e = map_err(e);
            MailError::Protocol(format!(
                "the server kept the message as a draft but refused to send it: {e}"
            ))
        })?;
        tracing::info!(target: "mail", recipients = draft.recipients().count(), "JMAP message submitted");
        Ok(id)
    }

    async fn save_draft(&self, draft: &Draft) -> MailResult<String> {
        let drafts = self.drafts_mailbox().await?;
        let attachments = self.upload_attachments(draft).await?;
        let mut request = self.client.build();
        let e = request.set_email().create_with_id("draft");
        self.fill(e, draft, &drafts.id, attachments);
        let mut set = request.send_set_email().await.map_err(map_err)?;
        let created = set.created("draft").map_err(map_err)?;
        Ok(created.id().unwrap_or_default().to_owned())
    }

    async fn move_to(&self, ids: &[String], mailbox: &str) -> MailResult<()> {
        let m = self.mailbox(mailbox).await?;
        self.set_mailbox(ids, &m.id).await
    }

    async fn set_flags(
        &self,
        ids: &[String],
        seen: Option<bool>,
        flagged: Option<bool>,
    ) -> MailResult<()> {
        if ids.is_empty() || (seen.is_none() && flagged.is_none()) {
            return Ok(());
        }
        let mut request = self.client.build();
        request
            .get_email()
            .ids(ids.iter().map(String::as_str))
            .properties([Property::Id, Property::Keywords]);
        let mut got = request.send_get_email().await.map_err(map_err)?;
        let not_found = got.not_found().to_vec();
        if !not_found.is_empty() {
            return Err(MailError::NotFound(format!(
                "messages {}",
                not_found.join(", ")
            )));
        }
        let mut request = self.client.build();
        let set = request.set_email();
        for e in got.take_list() {
            let Some(id) = e.id() else { continue };
            let mut kw: Vec<String> = e.keywords().into_iter().map(str::to_owned).collect();
            for (name, want) in [("$seen", seen), ("$flagged", flagged)] {
                match want {
                    Some(true) if !kw.iter().any(|k| k.eq_ignore_ascii_case(name)) => {
                        kw.push(name.to_owned());
                    }
                    Some(false) => kw.retain(|k| !k.eq_ignore_ascii_case(name)),
                    _ => {}
                }
            }
            set.update(id).keywords(kw);
        }
        let resp = request.send_set_email().await.map_err(map_err)?;
        resp.unwrap_update_errors().map_err(map_err)
    }

    async fn delete(&self, ids: &[String]) -> MailResult<()> {
        let trash = self.role("trash").await.ok_or_else(|| {
            MailError::NotFound("the account has no Trash mailbox (role trash)".into())
        })?;
        self.set_mailbox(ids, &trash.id).await
    }

    async fn changes(&self, since_state: Option<&str>) -> MailResult<Changes> {
        let Some(since) = since_state.map(str::trim).filter(|s| !s.is_empty()) else {
            let mut request = self.client.build();
            request
                .get_email()
                .ids(Vec::<String>::new())
                .properties([Property::Id]);
            let mut r = request.send_get_email().await.map_err(map_err)?;
            return Ok(Changes {
                new_state: r.take_state(),
                ..Changes::default()
            });
        };
        let mut r = self
            .client
            .email_changes(since, Some(MAX_CHANGES))
            .await
            .map_err(map_err)?;
        Ok(Changes {
            created: r.take_created(),
            updated: r.take_updated(),
            destroyed: r.take_destroyed(),
            has_more: r.has_more_changes(),
            new_state: r.take_new_state(),
        })
    }

    async fn test(&self) -> AccountHealth {
        let server = self.api_url();
        match self.fetch_mailboxes().await {
            Ok(b) => AccountHealth {
                ok: true,
                kind: AccountKind::Jmap,
                server,
                mailboxes: u32::try_from(b.len()).unwrap_or(u32::MAX),
                error: None,
            },
            Err(e) => AccountHealth::failed(AccountKind::Jmap, server, &e),
        }
    }
}

impl JmapBackend {
    async fn set_mailbox(&self, ids: &[String], mailbox_id: &str) -> MailResult<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut request = self.client.build();
        let set = request.set_email();
        for id in ids {
            set.update(id).mailbox_ids([mailbox_id]);
        }
        let resp = request.send_set_email().await.map_err(map_err)?;
        resp.unwrap_update_errors().map_err(map_err)
    }
}
