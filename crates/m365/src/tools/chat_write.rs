//! `m365_chat_send` (design 255 §3.3): post a message to a Teams chat as the user. Microsoft
//! Graph on both sign-ins (Outlook on the web's Graph token carries `Chat.ReadWrite`; the direct
//! sign-in asks for `ChatMessage.Send`). `Destructive` with an approval card.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tools::{PreviewCx, Risk, Tool, ToolCx, ToolOutput};

use super::teams::{Need, explain};
use super::{ToolSpec, card, clip, enc, get_ci, local_time, preview_client, str_ci};
use crate::client::{GraphClient, GraphError};
use crate::token::Resource;

/// `m365_chat_send`.
pub const CHAT_SEND: &str = "m365_chat_send";
/// Characters of text an approval card shows.
pub const PREVIEW_TEXT_CHARS: usize = 400;
/// Member names a card lists for a chat without a topic.
pub const CARD_MEMBERS: usize = 8;

/// What sending needs, for explaining a 403 / 404.
pub const NEED_CHAT_SEND: Need = Need {
    resource: Resource::Graph,
    what: "sending Teams chat messages",
    scopes: &["ChatMessage.Send", "Chat.ReadWrite", "Chat.ReadWrite.All"],
    instead: "Send it in Teams instead.",
    not_found: "no chat with that id is visible to this account, or you are not a member of it \
                (chat ids come from m365_chats or a meeting's chat_id from m365_meeting_lookup)",
};
const NEED_CHAT_READ: Need = Need {
    resource: Resource::Graph,
    what: "reading the chat's topic and members",
    scopes: &["Chat.ReadBasic", "Chat.Read", "Chat.ReadWrite"],
    instead: "Send it in Teams instead.",
    not_found: NEED_CHAT_SEND.not_found,
};

/// This family's write tools.
#[must_use]
pub fn tools() -> Vec<ToolSpec> {
    vec![Arc::new(ChatSendTool)]
}

/// Message format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContentType {
    /// Plain text (default).
    #[default]
    Text,
    /// HTML.
    Html,
}

/// Message importance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChatImportance {
    /// Normal (default).
    #[default]
    Normal,
    /// High.
    High,
    /// Urgent: members are notified repeatedly.
    Urgent,
}

impl ChatImportance {
    fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::High => "high",
            Self::Urgent => "urgent",
        }
    }
}

/// Arguments of `m365_chat_send`.
#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct ChatSendArgs {
    /// The chat's `id` from m365_chats (or a meeting's `chat_id` from m365_meeting_lookup).
    pub chat_id: String,
    /// The message.
    pub text: String,
    /// `text` (default) or `html`.
    #[serde(default)]
    pub content_type: Option<ContentType>,
    /// `normal` (default), `high` or `urgent`.
    #[serde(default)]
    pub importance: Option<ChatImportance>,
}

/// `m365_chat_send`.
pub struct ChatSendTool;

#[async_trait::async_trait]
impl Tool for ChatSendTool {
    const NAME: &'static str = CHAT_SEND;
    const RISK: Risk = Risk::Destructive;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    const APPROVAL_PREVIEW: bool = true;
    type Args = ChatSendArgs;

    fn description(&self) -> String {
        "Post a message as the user to a Microsoft Teams chat by `chat_id` (from m365_chats): \
         plain `text` (or `content_type: html`), optional `importance` (normal, high, urgent). \
         Everyone in the chat sees it at once and it cannot be unsent from here: post only what \
         the user clearly asked to send. Returns the message id, time and link."
            .into()
    }

    async fn approval_preview(
        &self,
        a: ChatSendArgs,
        _: PreviewCx,
    ) -> anyhow::Result<Option<Map<String, Value>>> {
        let c = preview_client()?;
        chat_send_card(&c, &a)
            .await
            .map(Some)
            .map_err(|e| anyhow::anyhow!(e.user_message()))
    }

    async fn call(&self, args: ChatSendArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        Ok(super::run(
            &cx,
            Self::NAME,
            |c| async move { chat_send(&c, args).await },
        )
        .await)
    }
}

fn checked(a: &ChatSendArgs) -> Result<(&str, &str), GraphError> {
    let id = a.chat_id.trim();
    if id.is_empty() {
        return Err(GraphError::Other("`chat_id` is empty".into()));
    }
    if a.text.trim().is_empty() {
        return Err(GraphError::Other("`text` is empty".into()));
    }
    Ok((id, a.text.as_str()))
}

/// `m365_chat_send`: `POST /chats/{id}/messages {body: {contentType, content}, importance}`.
pub async fn chat_send(c: &GraphClient, args: ChatSendArgs) -> Result<Value, GraphError> {
    let (id, text) = checked(&args)?;
    let content_type = match args.content_type.unwrap_or_default() {
        ContentType::Text => "text",
        ContentType::Html => "html",
    };
    let body = json!({
        "body": { "contentType": content_type, "content": text },
        "importance": args.importance.unwrap_or_default().as_str(),
    });
    let m = match c
        .post_json(
            Resource::Graph,
            &format!("/chats/{}/messages", enc(id)),
            &body,
        )
        .await
    {
        Ok(m) => m,
        Err(e) => return Err(explain(c, e, &NEED_CHAT_SEND).await),
    };
    let mut o = Map::new();
    if let Some(mid) = str_ci(&m, &["id"]) {
        o.insert("id".into(), mid.into());
    }
    o.insert("chat_id".into(), id.into());
    if let Some(t) = str_ci(&m, &["createdDateTime"]).and_then(local_time) {
        o.insert("created".into(), t.into());
    }
    if let Some(u) = str_ci(&m, &["webUrl"]) {
        o.insert("web_url".into(), u.into());
    }
    Ok(Value::Object(o))
}

/// `m365_chat_send`'s approval card: chat (topic, or member names), text (first 400
/// characters), importance.
pub async fn chat_send_card(
    c: &GraphClient,
    a: &ChatSendArgs,
) -> Result<Map<String, Value>, GraphError> {
    let (id, text) = checked(a)?;
    let ch = match c
        .get_json(
            Resource::Graph,
            &format!("/chats/{}?$expand=members", enc(id)),
        )
        .await
    {
        Ok(v) => v,
        Err(e) => return Err(explain(c, e, &NEED_CHAT_READ).await),
    };
    let chat = match str_ci(&ch, &["topic"]) {
        Some(t) => t.to_owned(),
        None => {
            let names: Vec<&str> = get_ci(&ch, "members")
                .and_then(Value::as_array)
                .map(|ms| {
                    ms.iter()
                        .filter_map(|m| {
                            str_ci(m, &["displayName"]).or_else(|| str_ci(m, &["email"]))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let more = names.len().saturating_sub(CARD_MEMBERS);
            let mut s = names
                .iter()
                .take(CARD_MEMBERS)
                .copied()
                .collect::<Vec<_>>()
                .join(", ");
            if more > 0 {
                s.push_str(&format!(" and {more} more"));
            }
            s
        }
    };
    let importance = a.importance.unwrap_or_default();
    Ok(card(&[
        ("chat", chat),
        ("text", clip(text.trim(), PREVIEW_TEXT_CHARS)),
        (
            "importance",
            if importance == ChatImportance::Normal {
                String::new()
            } else {
                importance.as_str().to_owned()
            },
        ),
    ]))
}
