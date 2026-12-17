//! T-25 CONTACT DROPS, this side: the owner's compose on a contact's card (`contact_send`),
//! the Inbox's posts (`contact_mail_list`) and Dismiss (`contact_mail_dismiss`). A drop goes
//! to the contact's built-in `~inbox` with no session on either side; its files are offered
//! through design 199's path (the egress gate, the 5 GB cap, the holder) under the exchange
//! `drop:<request id>`. The receiving side is `agent::communication::network::mail`.

use std::path::PathBuf;

use a2a_types::SendMessageResponse;
use agent::communication::files::{ContactFile, send};
use agent::communication::network::mail::{ContactMail, MailDismiss, MailList};
use agent::communication::network::{RemoteSendError, is_receipt};
use kameo::message::{Context, Message};
use kameo::reply::DelegatedReply;
use serde::{Deserialize, Serialize};

use crate::A2aActor;

/// What `contact_send` did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ContactSent {
    /// `consumed`: it is in their Inbox. `held`: it waits for their first-contact answer
    /// (delivered when they press Allow).
    pub state: String,
    /// The offered files as their cards show them (sending until their receipt).
    pub files: Vec<ContactFile>,
}

/// `ask` → `Result<ContactSent, String>`: `contact_send(contact, text, files)`.
#[derive(Clone, Debug)]
pub struct ContactSend {
    /// The contact's alias.
    pub contact: String,
    /// The message (may be empty when files go).
    pub text: String,
    /// Absolute paths on this machine.
    pub files: Vec<PathBuf>,
}

/// `ask` → `Result<Vec<ContactMail>, String>`: the open `~inbox` posts here.
#[derive(Clone, Copy, Debug)]
pub struct ContactMailList;

/// `ask` → `Result<(), String>`: Dismiss post `id`.
#[derive(Clone, Debug)]
pub struct ContactMailDismiss(pub String);

impl Message<ContactSend> for A2aActor {
    type Reply = DelegatedReply<Result<ContactSent, String>>;

    async fn handle(
        &mut self,
        m: ContactSend,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let c = self.ctx.clone();
        super::off_mailbox(ctx, async move { c.contact_send(m).await })
    }
}

impl Message<ContactMailList> for A2aActor {
    type Reply = DelegatedReply<Result<Vec<ContactMail>, String>>;

    async fn handle(
        &mut self,
        _: ContactMailList,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let c = self.ctx.clone();
        super::off_mailbox(ctx, async move {
            let agents = c.agents()?;
            c.ask(&agents, MailList { held: false }).await
        })
    }
}

impl Message<ContactMailDismiss> for A2aActor {
    type Reply = DelegatedReply<Result<(), String>>;

    async fn handle(
        &mut self,
        m: ContactMailDismiss,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let c = self.ctx.clone();
        super::off_mailbox(ctx, async move {
            let agents = c.agents()?;
            c.ask(&agents, MailDismiss(m.0)).await
        })
    }
}

impl crate::Ctx {
    /// The `~inbox` posts here (`held`: those waiting for a first-contact answer), oldest
    /// first; empty without an agent.
    pub(crate) async fn mail_list(&self, held: bool) -> Vec<ContactMail> {
        let Ok(agents) = self.agents() else {
            return Vec::new();
        };
        match self.ask(&agents, MailList { held }).await {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("a2a: contact posts: {e}");
                Vec::new()
            }
        }
    }

    /// `contact_send`: one drop to `contact`'s `~inbox`, no session. Its files pass the
    /// egress gate and are offered before anything leaves; a refusal fails the offers.
    pub(crate) async fn contact_send(&self, m: ContactSend) -> Result<ContactSent, String> {
        let ContactSend {
            contact,
            text,
            files,
        } = m;
        if text.trim().is_empty() && files.is_empty() {
            return Err("nothing to send: write a message or attach a file".into());
        }
        let client = {
            let live = self.shared.read().clone();
            match live.staged.contacts.get(&contact) {
                Some(f) if f.blocked => return Err(format!("{contact} is blocked")),
                Some(_) => {}
                None => return Err(format!("{contact} is not a contact")),
            }
            self.state.lock().clients.get(&contact).cloned()
        }
        .ok_or_else(|| format!("{contact} is not reachable yet; try again in a moment"))?;
        let agents = self.agents()?;
        let request_id = send::local_id();
        let offers = match files.is_empty() {
            true => Vec::new(),
            false => send::stage_drop(&agents, &contact, &files, &request_id, &text).await?,
        };
        let r = agent::communication::files::holder::render(
            &agents
                .ask(agent::DurableStore)
                .await
                .map_err(|e| e.to_string())?,
        )
        .await;
        let cards: Vec<ContactFile> = offers.iter().map(|f| f.card(&r, &contact)).collect();
        match client.send_drop(&request_id, &text, &cards).await {
            Ok(SendMessageResponse::Message(m)) if is_receipt(m.metadata.as_ref()) => {
                Ok(ContactSent {
                    state: "consumed".into(),
                    files: cards,
                })
            }
            Ok(SendMessageResponse::Task(t))
                if t.status.state == a2a_types::TaskState::AuthRequired =>
            {
                Ok(ContactSent {
                    state: "held".into(),
                    files: cards,
                })
            }
            Ok(other) => {
                let why = format!("{contact} answered unexpectedly: {other:?}");
                send::fail_drop(&agents, &offers, &why).await;
                Err(why)
            }
            Err(RemoteSendError::Refused(why)) => {
                send::fail_drop(&agents, &offers, &why).await;
                Err(why)
            }
            // The drop may have arrived: its offers stay until their receipt or deadline.
            Err(RemoteSendError::Unknown(why)) => Err(why),
        }
    }
}
