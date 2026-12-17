//! T-25 CONTACT DROPS: every paired contact may post a message, files or both to this
//! machine's built-in `~inbox` ([`INBOX_ROUTE`]) with no shared chat and no export. A post
//! is one `contact_mail` row and, once open, an Attention Inbox item (`contact_mail:<contact>:
//! <id>`), never a chat session. Its files ride design 199's path unchanged (offers, the
//! holder, the 5 GB cap, the egress gate on the sender): `in` rows whose exchange is
//! `mail:<id>`, fetched by the file service once the mail is open.
//!
//! The first-contact hold applies per contact as for any export (`first_contact["~inbox"]`:
//! absent or `ask` holds, `allow` lets through, `block` refuses). An open post answers the
//! sender at once with a receipt (its `send_message` reads `consumed`); a held one answers an
//! `AUTH_REQUIRED` task (`waiting: …`) the sender follows with `GetTask` until the owner
//! answers.

use std::collections::HashMap;

use a2a_types::{
    A2AError, Message as A2aMessage, Part, PartContent, Role, SendMessageRequest,
    SendMessageResponse, Task, TaskState, TaskStatus,
};
use chrono::Utc;
use kameo::message::{Context, Message};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::full::receipt_metadata;
use super::{ContactsHeldChanged, HeldContact, internal};
use crate::communication::files::ContactFile;
use crate::store::contact_mail::{MAIL_KEEP_MS, MailRow, mail_exchange};
use crate::supervisor::Agents;

/// T-25: the contact-only drop route (`/agents/~inbox/rpc`); never an export name (those are
/// `[a-z0-9_-]`), never listed in a card. `peer:<contact>/~inbox` addresses it.
pub const INBOX_ROUTE: &str = "~inbox";

/// One post as the Inbox shows it (`contact_mail_list`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ContactMail {
    /// Local id, 32 lowercase hex.
    pub id: String,
    /// The engine that holds it (and its files): this one.
    pub holder: String,
    /// The contact's display name.
    pub contact: String,
    /// The contact's machine, from its card (may be empty).
    pub machine: String,
    /// The message text (may be empty when only files came).
    pub text: String,
    /// `held` · `open` · `done`.
    pub state: String,
    /// When it arrived, ms since the epoch.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub created_ms: i64,
    /// Its files, in message order (cards of the 199 file rows).
    pub files: Vec<ContactFile>,
}

/// `ask` → `Result<SendMessageResponse, A2AError>`: a contact's `SendMessage` on `~inbox`
/// (the gate, the rate bounds and `validate_send` ran in the a2a layer).
#[derive(Clone, Debug)]
pub struct MailIntake {
    /// The contact's live binding.
    pub binding: Uuid,
    /// Its alias here.
    pub alias: String,
    /// Its machine, from its card.
    pub machine: String,
    /// The first-contact hold applies (no `allow` answer for `~inbox` yet).
    pub ask_first: bool,
    /// The request as decoded.
    pub request: SendMessageRequest,
}

/// `ask` → `Result<Task, A2AError>`: a contact's `GetTask` on `~inbox`: its own post `id`.
#[derive(Clone, Debug)]
pub struct MailTask {
    /// The contact's live binding.
    pub binding: Uuid,
    /// The post's task id (its mail id).
    pub id: String,
}

/// `ask` → `Result<Vec<ContactMail>, String>`: the open posts (`held: true`: the held ones),
/// oldest first.
#[derive(Clone, Copy, Debug)]
pub struct MailList {
    /// The held posts instead of the open ones.
    pub held: bool,
}

/// `ask` → `Result<(), String>`: the owner is done with post `id` (Dismiss): it leaves the
/// Inbox; its files stay until retention.
#[derive(Clone, Debug)]
pub struct MailDismiss(pub String);

/// The `AUTH_REQUIRED` line the sender's tools parse (`ContactRefusal::waiting`).
fn waiting_text() -> String {
    format!(
        "waiting: {}",
        super::super::ContactRefusal::NotAllowed {
            contact: mesh::self_name(),
            export: INBOX_ROUTE.to_owned(),
        }
    )
}

/// The task snapshot of `mail` a sender follows.
fn task_of(mail: &MailRow) -> Task {
    let (state, text, meta) = match mail.state.as_str() {
        "held" => (TaskState::AuthRequired, waiting_text(), None),
        "refused" => (
            TaskState::Rejected,
            format!(
                "{}",
                super::super::ContactRefusal::NotAContact {
                    contact: mesh::self_name()
                }
            ),
            None,
        ),
        _ => (
            TaskState::Completed,
            "received".to_owned(),
            Some(receipt_metadata()),
        ),
    };
    let mut status_msg = A2aMessage::new(Role::Agent, vec![Part::text(text)]);
    status_msg.task_id = Some(mail.id.clone());
    status_msg.context_id = Some(mail.id.clone());
    Task {
        id: mail.id.clone(),
        context_id: mail.id.clone(),
        status: TaskStatus {
            state,
            message: Some(status_msg),
            timestamp: Some(Utc::now()),
        },
        artifacts: None,
        history: None,
        metadata: meta,
    }
}

impl Message<MailIntake> for Agents {
    type Reply = Result<SendMessageResponse, A2AError>;

    async fn handle(&mut self, m: MailIntake, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.mail_intake(m).await
    }
}

impl Message<MailTask> for Agents {
    type Reply = Result<Task, A2AError>;

    async fn handle(&mut self, m: MailTask, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let contact = self.mail_contact(m.binding).await?;
        let mail = self
            .store
            .mail(&m.id)
            .await
            .map_err(internal)?
            .filter(|r| r.contact_id == contact)
            .ok_or_else(|| A2AError::task_not_found(&m.id))?;
        Ok(task_of(&mail))
    }
}

impl Message<MailList> for Agents {
    type Reply = Result<Vec<ContactMail>, String>;

    async fn handle(&mut self, m: MailList, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        self.mail_list(if m.held { "held" } else { "open" })
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

impl Message<MailDismiss> for Agents {
    type Reply = Result<(), String>;

    async fn handle(&mut self, m: MailDismiss, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let done = self
            .store
            .mail_to(&m.0, "open", "done")
            .await
            .map_err(|e| format!("{e:#}"))?;
        if !done {
            return Err(format!("no open post {}", m.0));
        }
        self.rt.publish(ContactsHeldChanged).await;
        Ok(())
    }
}

impl Agents {
    /// The contact record bound to `binding`, else `UNSUPPORTED_OPERATION`.
    async fn mail_contact(&self, binding: Uuid) -> Result<String, A2AError> {
        self.store
            .contact_of_binding(&format!("peer:{binding}"))
            .await
            .map_err(internal)?
            .map(|(id, _)| id)
            .ok_or_else(|| {
                A2AError::unsupported_operation("export unavailable: only contacts reach ~inbox")
            })
    }

    /// [`MailIntake`]: record the post once (a retry answers from the first), open it or
    /// hold it, and answer the sender.
    pub(crate) async fn mail_intake(
        &mut self,
        m: MailIntake,
    ) -> Result<SendMessageResponse, A2AError> {
        let msg = &m.request.message;
        let text = super::inbound_text(msg, |t| self.redact(t).into_owned())?;
        let contact = self.mail_contact(m.binding).await?;
        let files: Vec<&Part> = msg
            .parts
            .iter()
            .filter(|p| matches!(p.content, PartContent::Url(_)))
            .collect();
        if text.trim().is_empty() && files.is_empty() {
            return Err(A2AError::invalid_params("an empty post"));
        }
        let row = MailRow {
            id: Uuid::new_v4().simple().to_string(),
            contact_id: contact,
            alias: m.alias.clone(),
            machine: m
                .machine
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect(),
            message_id: msg.message_id.clone(),
            text,
            parts: serde_json::to_string(&files).map_err(|e| internal(e.into()))?,
            state: if m.ask_first { "held" } else { "open" }.to_owned(),
            created_ms: Utc::now().timestamp_millis(),
        };
        let (mail, new) = self.store.mail_insert(&row).await.map_err(internal)?;
        if new {
            if mail.state == "open" {
                self.mail_files(&mail).await.map_err(internal)?;
            }
            tracing::info!(contact = %m.alias, mail = %mail.id, state = %mail.state, "a2a: contact drop");
            self.rt.publish(ContactsHeldChanged).await;
        }
        Ok(match mail.state.as_str() {
            "held" | "refused" => SendMessageResponse::Task(task_of(&mail)),
            _ => {
                let mut ack = A2aMessage::new(Role::Agent, vec![Part::text("received")]);
                ack.metadata = Some(receipt_metadata());
                SendMessageResponse::Message(ack)
            }
        })
    }

    /// The `in` rows of an open post's files (once; the file service fetches them).
    async fn mail_files(&self, mail: &MailRow) -> anyhow::Result<()> {
        let parts: Vec<Part> = serde_json::from_str(&mail.parts)?;
        if parts.is_empty() {
            return Ok(());
        }
        let ex = mail_exchange(&mail.id);
        let rows = crate::communication::files::intake::in_rows(
            "",
            &ex,
            &mail.contact_id,
            &parts,
            Utc::now(),
        );
        if self.store.admit_in_files(&ex, &rows).await? {
            crate::communication::files::service::kick();
        }
        Ok(())
    }

    /// The posts in `state`, as cards.
    async fn mail_list(&self, state: &str) -> anyhow::Result<Vec<ContactMail>> {
        let r = crate::communication::files::holder::render(&self.store).await;
        let mut out = Vec::new();
        for mail in self.store.mail_in(state).await? {
            let rows = self.store.exchange_files(&mail_exchange(&mail.id)).await?;
            let files = rows.iter().map(|f| f.card(&r, &mail.alias)).collect();
            out.push(ContactMail {
                id: mail.id,
                holder: r.holder.clone(),
                contact: mail.alias,
                machine: mail.machine,
                text: mail.text,
                state: mail.state,
                created_ms: mail.created_ms,
                files,
            });
        }
        Ok(out)
    }

    /// `ContactsHeld`: one entry per contact with a held post (export `~inbox`, no session).
    pub(super) async fn mail_held(&self) -> Vec<HeldContact> {
        let held = match self.store.mail_in("held").await {
            Ok(h) => h,
            Err(e) => {
                tracing::warn!("a2a: held posts: {e:#}");
                return Vec::new();
            }
        };
        let mut by: HashMap<String, HeldContact> = HashMap::new();
        for m in held {
            by.entry(m.alias.clone())
                .and_modify(|h| h.waiting += 1)
                .or_insert_with(|| HeldContact {
                    contact: m.alias.clone(),
                    export: INBOX_ROUTE.to_owned(),
                    session: runtime::SessionId(Uuid::nil()),
                    task: m.id.clone(),
                    since_ms: m.created_ms.max(0) as u64,
                    waiting: 1,
                    preview: m.text.lines().next().unwrap_or_default().to_owned(),
                    machine: m.machine.clone(),
                });
        }
        by.into_values().collect()
    }

    /// `ContactRelease` for posts: `allow` opens every held post of `contact` (its files
    /// start downloading), else refuses them. The count released.
    pub(super) async fn mail_release(&mut self, contact: &str, allow: bool) -> usize {
        let held = match self.store.mail_in("held").await {
            Ok(h) => h,
            Err(e) => {
                tracing::warn!("a2a: held posts: {e:#}");
                return 0;
            }
        };
        let mut n = 0;
        for m in held.into_iter().filter(|m| m.alias == contact) {
            let to = if allow { "open" } else { "refused" };
            match self.store.mail_to(&m.id, "held", to).await {
                Ok(true) => {
                    n += 1;
                    if allow && let Err(e) = self.mail_files(&m).await {
                        tracing::warn!(mail = %m.id, "a2a: post files not recorded: {e:#}");
                    }
                }
                Ok(false) => {}
                Err(e) => tracing::warn!(mail = %m.id, "a2a: release post: {e:#}"),
            }
        }
        n
    }
}

/// Retention ([`MAIL_KEEP_MS`]): posts older than that go with their file rows; their saved
/// files and partials are removed. Run by the file service's pass.
pub async fn expire_mail(store: &crate::store::Store, root: &std::path::Path) {
    let before = Utc::now().timestamp_millis() - MAIL_KEEP_MS;
    match store.mail_expire(before).await {
        Ok(rows) => {
            for r in rows {
                if let Some(p) = r.path.as_deref() {
                    let _ = std::fs::remove_file(p);
                }
                let _ = std::fs::remove_file(
                    root.join(crate::communication::files::PARTIAL_DIR)
                        .join(&r.id),
                );
            }
        }
        Err(e) => tracing::warn!("a2a: post retention: {e:#}"),
    }
}
