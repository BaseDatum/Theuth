//! Runtime functions (251 §2): `chat_share` (human-only, the same in-person card as
//! `share_publish`), `chat_share_list`, `chat_share_revoke`. They act on the calling session only.
//! The key is never returned to the model.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{PreviewCx, Risk, Tool, ToolCx, ToolOutput};

use crate::engine::{CreateReq, Engine};
use crate::model::{ChatShareCreatedBy, ChatShareMode, ChatShareState};

/// `chat_share` arguments.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShareArgs {
    /// `observe` (default) or `interact`.
    #[serde(default = "observe")]
    pub mode: ChatShareMode,
    /// `1h` | `8h` | `24h` (default) | `7d`.
    #[serde(default)]
    pub expiry: Option<share::Expiry>,
    /// Access key on (default true).
    #[serde(default)]
    pub key: Option<bool>,
    /// Interact only: `read_only` (default), `mutating` or `destructive`.
    #[serde(default)]
    pub ceiling: Option<Risk>,
    /// A note for the owner's list.
    #[serde(default)]
    pub label: Option<String>,
}

fn observe() -> ChatShareMode {
    ChatShareMode::Observe
}

/// `chat_share`.
pub struct ChatShareTool {
    /// The engine.
    pub engine: Arc<Engine>,
}

#[async_trait::async_trait]
impl Tool for ChatShareTool {
    const NAME: &'static str = "chat_share";
    const RISK: Risk = Risk::Destructive;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = true;
    const HUMAN_ONLY: bool = true;
    const APPROVAL_PREVIEW: bool = true;
    type Args = ShareArgs;

    fn description(&self) -> String {
        "Share THIS chat by link so someone without theuth can open it in a browser. `mode` \
         observe (read-only live view, default) | interact (they can also type; their turns run \
         under `ceiling` read_only (default) | mutating | destructive and every approval still \
         goes to the owner). `expiry` 1h | 8h | 24h (default) | 7d; `key` true (default) makes an \
         8-character access key that only the owner sees. Only the owner can approve it, in \
         person. Returns {id, url, mode, expires_ms, key_required}; never the key. Refused while \
         public sharing is off in Settings › Sharing."
            .into()
    }

    fn promotable(&self) -> bool {
        false
    }

    async fn approval_preview(
        &self,
        args: ShareArgs,
        _cx: PreviewCx,
    ) -> anyhow::Result<Option<serde_json::Map<String, serde_json::Value>>> {
        self.engine.precheck().await?;
        let mut card = serde_json::Map::new();
        card.insert("host".into(), self.engine.host().into());
        card.insert("mode".into(), args.mode.as_str().into());
        card.insert(
            "ceiling".into(),
            match args.mode {
                ChatShareMode::Observe => serde_json::Value::Null,
                ChatShareMode::Interact => args.ceiling.unwrap_or(Risk::ReadOnly).as_str().into(),
            },
        );
        card.insert(
            "expiry".into(),
            args.expiry.unwrap_or(share::Expiry::H24).label().into(),
        );
        card.insert("key".into(), args.key.unwrap_or(true).into());
        Ok(Some(card))
    }

    async fn call(&self, args: ShareArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let Some(consent) = share::engine::Consent::of_call() else {
            return Ok(ToolOutput::err(
                "chat_share: refused: this call carries no owner approval",
            ));
        };
        let approval_id = consent.approved_by().approval_id.clone();
        let req = CreateReq {
            session: cx.session,
            mode: args.mode,
            expiry: args.expiry,
            key: args.key,
            ceiling: match args.mode {
                ChatShareMode::Observe => None,
                ChatShareMode::Interact => args.ceiling,
            },
            label: args.label,
            created_by: ChatShareCreatedBy::Agent,
            call_id: Some(cx.call_id.clone()),
        };
        match self.engine.create(req, Some(consent), approval_id).await {
            Ok(c) => {
                let out = serde_json::json!({
                    "id": c.share.id,
                    "url": c.url,
                    "mode": c.share.mode,
                    "expires_ms": c.share.expires_ms,
                    "key_required": c.share.key_required,
                });
                let text = if c.share.key_required {
                    format!(
                        "shared at {} ({}); the owner has the access key",
                        c.url,
                        c.share.mode.as_str()
                    )
                } else {
                    format!("shared at {} ({}), no key", c.url, c.share.mode.as_str())
                };
                Ok(ToolOutput {
                    structured: Some(out),
                    ..ToolOutput::ok(text)
                })
            }
            Err(e) => Ok(ToolOutput::err(format!("chat_share: {e:#}"))),
        }
    }
}

/// No arguments.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListArgs {}

/// `chat_share_list`.
pub struct ChatShareListTool {
    /// The engine.
    pub engine: Arc<Engine>,
}

#[async_trait::async_trait]
impl Tool for ChatShareListTool {
    const NAME: &'static str = "chat_share_list";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "list[dict]";
    type Args = ListArgs;

    fn description(&self) -> String {
        "List this chat's live share links: id, mode, ceiling, expires_ms, viewers, key_required (no URLs)."
            .into()
    }

    async fn call(&self, _: ListArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let list = self.engine.list(Some(cx.session), false).await?;
        let rows: Vec<serde_json::Value> = list
            .iter()
            .filter(|s| s.state != ChatShareState::Ended)
            .map(|s| {
                serde_json::json!({
                    "id": s.id, "mode": s.mode, "ceiling": s.ceiling,
                    "expires_ms": s.expires_ms, "viewers": s.viewers,
                    "key_required": s.key_required,
                })
            })
            .collect();
        let text = if rows.is_empty() {
            "this chat is not shared".to_owned()
        } else {
            list.iter()
                .map(|s| format!("{} {} viewers={}", s.id, s.mode.as_str(), s.viewers))
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ok(ToolOutput {
            structured: Some(serde_json::Value::Array(rows)),
            ..ToolOutput::ok(text)
        })
    }
}

/// `chat_share_revoke` arguments.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeArgs {
    /// A share id of this chat, or `all`.
    pub id: String,
}

/// `chat_share_revoke`.
pub struct ChatShareRevokeTool {
    /// The engine.
    pub engine: Arc<Engine>,
}

#[async_trait::async_trait]
impl Tool for ChatShareRevokeTool {
    const NAME: &'static str = "chat_share_revoke";
    const RISK: Risk = Risk::Mutating;
    type Args = RevokeArgs;

    fn description(&self) -> String {
        "Stop sharing this chat: a share id from chat_share_list, or `all`. Open guest views close at once. Always allowed."
            .into()
    }

    async fn call(&self, args: RevokeArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let target = if args.id == "all" {
            format!("session:{}", cx.session)
        } else {
            // Only shares of the calling session.
            let mine = self.engine.list(Some(cx.session), false).await?;
            if !mine.iter().any(|s| s.id == args.id) {
                return Ok(ToolOutput::err(format!(
                    "chat_share_revoke: {} is not a live share of this chat",
                    args.id
                )));
            }
            args.id
        };
        let ended = self.engine.revoke(&target).await?;
        Ok(ToolOutput::ok(format!("stopped {} share(s)", ended.len())))
    }
}
