//! Attention inbox source for pending/changed webhook endpoints (design doc 231 §2).
//!
//! Any new or modified `<data_dir>/events/<name>.yaml` whose bytes lack a valid MAC'd grant
//! remains inactive (404) and files an attention card `"Approve webhook endpoint <name>"`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};

use roster::attention::{AttentionItem, AttentionKind, RegisterSource, Source};

/// One pending approval card for a webhook endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalCard {
    /// Endpoint name (file stem).
    pub name: String,
    /// Endpoint URL id (if parsed).
    pub endpoint_id: String,
    /// Verification scheme name (if parsed).
    pub scheme: String,
    /// Vault secret name (if parsed; never the secret value).
    pub secret: String,
    /// Configured `allow_ips` CIDR allowlist strings (empty means any IP).
    pub allow_ips: Vec<String>,
    /// Lowercase hex SHA-256 of the file bytes.
    pub sha256: String,
    /// `true` if a prior grant existed for a different hash (file was edited after approval).
    pub changed: bool,
    /// Optional parse/validation error if the YAML is malformed.
    pub error: Option<String>,
    /// Unix ms when the card was filed.
    pub at_ms: u64,
}

/// Thread-safe holder of currently pending webhook approval cards.
#[derive(Default)]
pub struct Inbox {
    cards: BTreeMap<String, ApprovalCard>,
}

/// Shared inbox between [`crate::service::WebhookService`] and the registered attention [`Source`].
pub type SharedInbox = Arc<Mutex<Inbox>>;

impl Inbox {
    /// Replace all pending cards with `cards`.
    pub fn replace_all(&mut self, cards: BTreeMap<String, ApprovalCard>) {
        self.cards = cards;
    }

    /// Snapshot current cards (for tests and inspection).
    pub fn cards(&self) -> Vec<ApprovalCard> {
        self.cards.values().cloned().collect()
    }

    fn items(&self) -> Vec<AttentionItem> {
        self.cards.values().map(card_item).collect()
    }
}

/// Build the [`AttentionItem`] for a pending/changed endpoint card.
pub fn card_item(card: &ApprovalCard) -> AttentionItem {
    let short_hash = &card.sha256[..card.sha256.len().min(8)];
    let id = format!("webhook:{}:{short_hash}", card.name);
    let title = format!("Approve webhook endpoint {}", card.name);
    let allow_ips = if card.allow_ips.is_empty() {
        "any".to_owned()
    } else {
        card.allow_ips.join(", ")
    };
    let detail = if let Some(err) = &card.error {
        format!("Invalid endpoint file: {err}")
    } else if card.changed {
        format!(
            "Endpoint file changed ({} · /e/{} · secret {} · allow_ips: {allow_ips}) · open Settings › Sharing › Events to approve",
            card.scheme, card.endpoint_id, card.secret
        )
    } else {
        format!(
            "New endpoint ({} · /e/{} · secret {} · allow_ips: {allow_ips}) · open Settings › Sharing › Events to approve",
            card.scheme, card.endpoint_id, card.secret
        )
    };
    AttentionItem {
        waiting_since_ms: None,
        expires_ms: None,
        ..AttentionItem::new(id, AttentionKind::Approval, title, Some(detail), card.at_ms)
    }
}

struct WebhookItems(Weak<Mutex<Inbox>>);

#[async_trait::async_trait]
impl Source for WebhookItems {
    async fn items(&self) -> Vec<AttentionItem> {
        let Some(inbox) = self.0.upgrade() else {
            return Vec::new();
        };
        inbox.lock().map(|i| i.items()).unwrap_or_default()
    }
}

/// Register the attention [`Source`] with the attention actor once it answers.
pub async fn register(rt: runtime::Runtime, inbox: SharedInbox) {
    let Some(attention) = rt
        .lookup_when::<roster::attention::Attention>(roster::attention::ATTENTION_ACTOR)
        .await
    else {
        return;
    };
    let source: Arc<dyn Source> = Arc::new(WebhookItems(Arc::downgrade(&inbox)));
    if let Err(e) = attention.tell(RegisterSource(source)).await {
        tracing::warn!(error = %e, "webhooks: attention source not registered");
    }
}
