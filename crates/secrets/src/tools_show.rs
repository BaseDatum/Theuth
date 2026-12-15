//! The `secret_show` tool and in-memory `ShowGrant` store.
//!
//! `secret_show` presents a secret card to the owner by reference without ever returning the
//! secret value or its length to the agent. The agent receives only a metadata receipt carrying
//! `[secret_show:<card-uuid>]`; the desktop/mobile app fetches card metadata via
//! `secret_show_card` and fetches plaintext on demand via the owner-press-gated
//! `secret_show_reveal` RPC.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use ::tools::secrets::{SecretReadRef, SecretSourceKind};
use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use kameo::actor::ActorRef;
use kameo::message::{Context, Message};
use platform::time::now_ms;
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::connections::{Audit, ConnSettingsOf, GetExternals, GetSecretUxSettings};
use crate::external::{BACKENDS, ExtRef, Externals, parse_bare};
use crate::settings::SecretUxSettings;
use crate::tools_external::ExtCx;
use crate::vault::{self, Vault};
use crate::{SecretsActor, SecretsEvent};

/// Allowed Bitwarden field names for `secret_show.fields` (explicitly excludes `totp-seed`).
const ALLOWED_BW_FIELDS: &[&str] = &["username", "password", "totp", "notes", "uri"];

/// Default Bitwarden login fields when `fields` is omitted on a bare login item.
const DEFAULT_BW_LOGIN_FIELDS: &[&str] = &["username", "password", "totp"];

/// Keep expired grants around briefly so `secret_show_card` can return `expired: true`
/// before eviction; `secret_show_reveal` always enforces `now < expires_ms`.
const EXPIRED_GRACE_MS: u64 = 3_600_000;

/// Maximum number of active `secret_show` grants held in memory at once.
const MAX_SHOW_GRANTS: usize = 256;

/// Kind of field rendered on a `secret_show` card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SecretShowFieldKind {
    /// Non-masked field (e.g. Bitwarden username or URI; still fetched on demand, never in transcript).
    Plain,
    /// Masked secret field (fixed-width mask until owner presses Reveal).
    Secret,
    /// Live TOTP code with countdown ring.
    Totp,
}

/// One field row of a `secret_show` card (metadata only).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SecretShowFieldView {
    /// Field identifier passed back to `secret_show_reveal`.
    pub key: String,
    /// Display label.
    pub label: String,
    /// Rendering and reveal behavior.
    pub kind: SecretShowFieldKind,
}

/// Metadata view returned by `secret_show_card(card_id)`. Never carries values or lengths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SecretShowCardView {
    /// Card grant UUID.
    pub id: uuid::Uuid,
    /// Session that invoked `secret_show`.
    pub session: SessionId,
    /// Human title (vault secret name or external item name).
    pub title: String,
    /// Secondary line (reference / version / kind).
    pub subtitle: String,
    /// Secret store kind (`vault` | `bw` | `aws` | `external`).
    pub source_kind: SecretSourceKind,
    /// Source badge (`Vault · v3`, `Bitwarden · vw`, `AWS · prod`).
    pub source_badge: String,
    /// Reason the agent provided for showing this card.
    pub reason: String,
    /// Field rows available to reveal/copy on this card.
    pub fields: Vec<SecretShowFieldView>,
    /// Absolute Unix ms when the card was created.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub created_ms: u64,
    /// Absolute Unix ms when the card expires.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub expires_ms: u64,
    /// True once `now_ms >= expires_ms`.
    pub expired: bool,
    /// True when the tool call passed an explicit human approval gate.
    pub approved_by_you: bool,
    /// Whether reveal is allowed by the current vault/connection settings.
    pub allow_reveal: bool,
    /// Auto re-hide duration in seconds (`secrets.ux.reveal_timeout_secs`).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub reveal_timeout_secs: u64,
    /// Clipboard auto-clear duration in seconds (`secrets.ux.clipboard_clear_secs`).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub clipboard_clear_secs: u64,
}

/// TOTP countdown metadata accompanying a TOTP reveal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SecretShowTotp {
    /// Step period in seconds (from Bitwarden item when provided, default 30).
    pub period_secs: u32,
    /// Seconds remaining in the current TOTP window (`1..=period_secs`).
    pub remaining_secs: u32,
}

/// Why the owner pressed reveal/copy/totp on a `secret_show` card (for auditing & TOTP handling).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SecretShowPurpose {
    /// Reveal plaintext in the card temporarily.
    Reveal,
    /// Copy plaintext to clipboard without rendering it in the DOM.
    Copy,
    /// Fetch live TOTP code and countdown window.
    Totp,
}

impl fmt::Display for SecretShowPurpose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Reveal => "reveal",
            Self::Copy => "copy",
            Self::Totp => "totp",
        })
    }
}

/// Plaintext payload returned ONLY by `secret_show_reveal` on an authenticated owner press.
/// Zeroized on drop and redacted in `Debug`.
#[derive(Clone, Serialize, Deserialize, JsonSchema, kameo::Reply)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SecretShowReveal {
    /// Plaintext secret value (zeroized on drop; never logged or cached).
    pub value: String,
    /// Present when revealing a TOTP field; `null` otherwise.
    #[serde(default)]
    pub totp: Option<SecretShowTotp>,
}

impl fmt::Debug for SecretShowReveal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretShowReveal")
            .field("value", &"[REDACTED]")
            .field("totp", &self.totp)
            .finish()
    }
}

impl Drop for SecretShowReveal {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}

/// What a `ShowGrant` resolves at reveal time.
#[derive(Clone, Debug)]
pub(crate) enum ShowTarget {
    Vault { name: String, back: u8 },
    External { backend: String, r#ref: ExtRef },
}

/// In-memory card grant stored on [`SecretsActor`]. Never persisted to disk or transcript.
#[derive(Clone, Debug)]
pub(crate) struct ShowGrant {
    pub(crate) id: uuid::Uuid,
    pub(crate) session: SessionId,
    pub(crate) target: ShowTarget,
    pub(crate) ref_display: String,
    pub(crate) title: String,
    pub(crate) subtitle: String,
    pub(crate) source_kind: SecretSourceKind,
    pub(crate) source_badge: String,
    pub(crate) reason: String,
    pub(crate) fields: Vec<SecretShowFieldView>,
    pub(crate) created_ms: u64,
    pub(crate) expires_ms: u64,
    pub(crate) approved_by_you: bool,
}

/// Snapshot handed to `reveal_show_card` so external network fetches run off the actor mailbox.
#[derive(Clone)]
pub(crate) struct ShowGrantSnapshot {
    pub(crate) grant: ShowGrant,
    pub(crate) ux: SecretUxSettings,
    pub(crate) external_timeout_secs: u64,
    pub(crate) conn_allow_reveal: Option<bool>,
    pub(crate) vault: Arc<Vault>,
    pub(crate) externals: Arc<Externals>,
}

/// `ask` → `(Uuid, u64)` (`(card_id, ttl_secs)`): create an in-memory `ShowGrant`, publish
/// `SecretsEvent::Shown`, and write an audit entry.
#[derive(Clone, Debug)]
pub(crate) struct CreateShowGrant {
    pub(crate) session: SessionId,
    pub(crate) target: ShowTarget,
    pub(crate) ref_display: String,
    pub(crate) title: String,
    pub(crate) subtitle: String,
    pub(crate) source_kind: SecretSourceKind,
    pub(crate) source_badge: String,
    pub(crate) reason: String,
    pub(crate) fields: Vec<SecretShowFieldView>,
    pub(crate) approved_by_you: bool,
}

impl Message<CreateShowGrant> for SecretsActor {
    type Reply = Result<(uuid::Uuid, u64), String>;

    async fn handle(
        &mut self,
        m: CreateShowGrant,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let now = now_ms();
        self.show_grants
            .retain(|_, g| g.expires_ms.saturating_add(EXPIRED_GRACE_MS) > now);
        if self.show_grants.len() >= MAX_SHOW_GRANTS {
            // Evict expired grants still in the grace window before refusing new live grants.
            self.show_grants.retain(|_, g| now < g.expires_ms);
        }
        if self.show_grants.len() >= MAX_SHOW_GRANTS {
            return Err(format!(
                "too many active secret cards ({MAX_SHOW_GRANTS} limit); wait for existing cards to expire"
            ));
        }
        let ttl_secs = self.connections.ux.card_ttl_secs;
        let id = uuid::Uuid::now_v7();
        let created_ms = now;
        let expires_ms = created_ms.saturating_add(ttl_secs.saturating_mul(1000));
        let event = SecretsEvent::Shown {
            id,
            session: m.session,
            title: m.title.clone(),
            source_label: m.source_badge.clone(),
            reason: m.reason.clone(),
            expires_ms,
        };
        let audit_line = format!(
            "shown card {} for {}",
            short_id(&id.to_string()),
            m.ref_display
        );
        self.show_grants.insert(
            id,
            ShowGrant {
                id,
                session: m.session,
                target: m.target,
                ref_display: m.ref_display,
                title: m.title,
                subtitle: m.subtitle,
                source_kind: m.source_kind,
                source_badge: m.source_badge,
                reason: m.reason,
                fields: m.fields,
                created_ms,
                expires_ms,
                approved_by_you: m.approved_by_you,
            },
        );
        self.rt.publish(event).await;
        self.append_audit(&audit_line);
        Ok((id, ttl_secs))
    }
}

/// `ask` → `Option<SecretShowCardView>`: read metadata for a `secret_show` card.
#[derive(Clone, Copy, Debug)]
pub struct GetShowCard(pub uuid::Uuid);

impl Message<GetShowCard> for SecretsActor {
    type Reply = Option<SecretShowCardView>;

    async fn handle(&mut self, m: GetShowCard, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let now = now_ms();
        let grant = self.show_grants.get(&m.0)?;
        let expired = now >= grant.expires_ms;
        let allow_reveal = match &grant.target {
            ShowTarget::Vault { .. } => self.connections.ux.allow_vault_show,
            ShowTarget::External { r#ref, .. } => self
                .connections
                .conns
                .get(&r#ref.conn)
                .map(|c| c.settings.allow_reveal)
                .unwrap_or(false),
        };
        Some(SecretShowCardView {
            id: grant.id,
            session: grant.session,
            title: grant.title.clone(),
            subtitle: grant.subtitle.clone(),
            source_kind: grant.source_kind,
            source_badge: grant.source_badge.clone(),
            reason: grant.reason.clone(),
            fields: grant.fields.clone(),
            created_ms: grant.created_ms,
            expires_ms: grant.expires_ms,
            expired,
            approved_by_you: grant.approved_by_you,
            allow_reveal,
            reveal_timeout_secs: self.connections.ux.reveal_timeout_secs,
            clipboard_clear_secs: self.connections.ux.clipboard_clear_secs,
        })
    }
}

/// `ask` → `Option<ShowGrantSnapshot>`: fetch a grant snapshot for off-mailbox reveal resolution.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GetShowGrant(pub(crate) uuid::Uuid);

impl Message<GetShowGrant> for SecretsActor {
    type Reply = Option<ShowGrantSnapshot>;

    async fn handle(&mut self, m: GetShowGrant, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let grant = self.show_grants.get(&m.0)?.clone();
        let conn_allow_reveal = match &grant.target {
            ShowTarget::Vault { .. } => None,
            ShowTarget::External { r#ref, .. } => Some(
                self.connections
                    .conns
                    .get(&r#ref.conn)
                    .map(|c| c.settings.allow_reveal)
                    .unwrap_or(false),
            ),
        };
        Some(ShowGrantSnapshot {
            grant,
            ux: self.connections.ux.clone(),
            external_timeout_secs: self.connections.external.timeout_secs,
            conn_allow_reveal,
            vault: self.vault.clone(),
            externals: self.externals.clone(),
        })
    }
}

/// Owner-only reveal helper called by `CredentialsApi::secret_show_reveal`.
///
/// Enforces `press == true`, expiry, field allowlist, vault `show_source_allowed` + seal +
/// `allow_vault_show`, or external `ConnSettings.allow_reveal`, and audits every reveal without
/// ever logging the secret value or its length.
pub async fn reveal_show_card(
    actor: &ActorRef<SecretsActor>,
    press: bool,
    card_id: uuid::Uuid,
    field: Option<String>,
    purpose: SecretShowPurpose,
) -> Result<SecretShowReveal, (i32, String)> {
    if !press {
        return Err((
            rpc_core::UNAUTHORIZED,
            "reveal is an owner action in the desktop app".to_owned(),
        ));
    }
    let Some(snap) = actor
        .ask(GetShowGrant(card_id))
        .await
        .map_err(|e| (rpc_core::ASK_FAILED, e.to_string()))?
    else {
        return Err((
            rpc_core::ASK_FAILED,
            "secret card not found or expired".to_owned(),
        ));
    };
    let now = now_ms();
    if now >= snap.grant.expires_ms {
        return Err((rpc_core::ASK_FAILED, "secret card has expired".to_owned()));
    }
    let selected = match field.as_deref() {
        Some(f) => {
            if f == "totp-seed" {
                return Err((
                    rpc_core::ASK_FAILED,
                    "totp-seed cannot be revealed on a secret card".to_owned(),
                ));
            }
            snap.grant
                .fields
                .iter()
                .find(|fv| fv.key == f)
                .ok_or_else(|| {
                    (
                        rpc_core::ASK_FAILED,
                        format!("field {f:?} is not available on this secret card"),
                    )
                })?
        }
        None => {
            if snap.grant.fields.len() == 1 {
                &snap.grant.fields[0]
            } else {
                return Err((
                    rpc_core::ASK_FAILED,
                    "field is required for multi-field secret cards".to_owned(),
                ));
            }
        }
    };
    if purpose == SecretShowPurpose::Totp && selected.kind != SecretShowFieldKind::Totp {
        return Err((
            rpc_core::ASK_FAILED,
            format!("field {:?} is not a TOTP field", selected.key),
        ));
    }

    let (value, totp): (Zeroizing<String>, Option<SecretShowTotp>) = match &snap.grant.target {
        ShowTarget::Vault { name, back } => {
            if !snap.ux.allow_vault_show {
                return Err((
                    rpc_core::ASK_FAILED,
                    "showing local vault secrets is turned off (Settings › Security › Secrets)"
                        .to_owned(),
                ));
            }
            if let Some(sealed) = crate::sealed() {
                return Err((sealed.code(), sealed.to_string()));
            }
            snap.vault
                .show_source_allowed(name)
                .map_err(|e| (rpc_core::ASK_FAILED, e))?;
            if let Some(exp) = snap.vault.expires_ms(name)
                && exp <= now
            {
                return Err((rpc_core::ASK_FAILED, format!("{name} has expired")));
            }
            let val = snap.vault.get(name, *back).ok_or_else(|| {
                (
                    rpc_core::ASK_FAILED,
                    format!("{name}: secret not found or version unavailable"),
                )
            })?;
            (val, None)
        }
        ShowTarget::External { backend, r#ref } => {
            if snap.conn_allow_reveal != Some(true) {
                return Err((
                    rpc_core::ASK_FAILED,
                    format!(
                        "reveal is off for {} (Settings › Security › Secrets › {} › Allow reveal)",
                        r#ref.conn, r#ref.conn
                    ),
                ));
            }
            let b = snap.externals.get(backend, &r#ref.conn).ok_or_else(|| {
                (
                    rpc_core::ASK_FAILED,
                    format!("unknown connection {backend}/{} on this engine", r#ref.conn),
                )
            })?;
            let mut target_ref = r#ref.clone();
            if backend == "bw" {
                target_ref.key = Some(selected.key.clone());
            }
            let timeout = Duration::from_secs(snap.external_timeout_secs);
            if selected.kind == SecretShowFieldKind::Totp {
                let (code, period_secs) = tokio::time::timeout(timeout, b.totp(&target_ref))
                    .await
                    .map_err(|_| {
                        (
                            rpc_core::ASK_FAILED,
                            format!(
                                "{}: {backend} did not answer in {} s",
                                snap.grant.ref_display, snap.external_timeout_secs
                            ),
                        )
                    })?
                    .map_err(|e| {
                        (
                            rpc_core::ASK_FAILED,
                            format!("{}: {e}", snap.grant.ref_display),
                        )
                    })?;
                let period = period_secs.max(1);
                let now_secs = now_ms() / 1000;
                let elapsed = (now_secs % u64::from(period)) as u32;
                let remaining_secs = period - elapsed;
                (
                    code,
                    Some(SecretShowTotp {
                        period_secs: period,
                        remaining_secs,
                    }),
                )
            } else {
                let (val, _) = tokio::time::timeout(timeout, b.get(&target_ref))
                    .await
                    .map_err(|_| {
                        (
                            rpc_core::ASK_FAILED,
                            format!(
                                "{}: {backend} did not answer in {} s",
                                snap.grant.ref_display, snap.external_timeout_secs
                            ),
                        )
                    })?
                    .map_err(|e| {
                        (
                            rpc_core::ASK_FAILED,
                            format!("{}: {e}", snap.grant.ref_display),
                        )
                    })?;
                (val, None)
            }
        }
    };

    let _ = actor
        .ask(Audit(format!(
            "secret_show {purpose} card {} for {} (field: {})",
            short_id(&card_id.to_string()),
            snap.grant.ref_display,
            selected.key,
        )))
        .await;

    Ok(SecretShowReveal {
        value: value.as_str().to_owned(),
        totp,
    })
}

/// Arguments for `secret_show`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ShowArgs {
    /// Reference to show: vault `NAME` or `NAME:-N`, `aws/CONN/NAME[#key]`, or `bw/CONN/ITEM-ID[#field]`.
    #[serde(rename = "ref")]
    pub r#ref: String,
    /// Brief explanation shown on the card for the owner (why this secret is being presented).
    pub reason: String,
    /// Optional Bitwarden fields to include on one card (valid only for bare `bw/CONN/ITEM-ID`
    /// without `#key`): `username`, `password`, `totp`, `notes`, `uri`, `field:<name>`.
    #[serde(default)]
    pub fields: Option<Vec<String>>,
}

/// The `secret_show` tool: presents a secret card to the owner by reference without ever
/// returning the value or its length to the agent.
pub struct SecretShowTool {
    pub(crate) vault: Arc<Vault>,
    pub(crate) actor: ActorRef<SecretsActor>,
}

#[async_trait::async_trait]
impl Tool for SecretShowTool {
    const NAME: &'static str = "secret_show";
    const RISK: Risk = Risk::ReadOnly;
    const CONSUMES_SECRETS: bool = false;
    const CREDENTIALED: bool = true;
    const RETURNS: &'static str = "str";
    type Args = ShowArgs;

    fn credentialed(&self, _session: SessionId, _args: &ShowArgs) -> bool {
        true
    }

    fn description(&self) -> String {
        "Show a secret card to the owner in the desktop or mobile app by reference (vault `NAME` \
         or `NAME:-N`, `aws/CONN/NAME[#key]`, or `bw/CONN/ITEM-ID[#field]`, with optional `fields` \
         for bare Bitwarden logins). The owner can reveal or copy the value directly; neither the \
         value nor its length is ever returned to you or saved in the transcript."
            .into()
    }

    async fn call(&self, args: ShowArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        if args.r#ref != args.r#ref.trim() {
            return Ok(ToolOutput::err(
                "ref: must not have leading or trailing whitespace",
            ));
        }
        let raw_ref = args.r#ref.as_str();
        let reason = args.reason.trim();
        if raw_ref.is_empty() {
            return Ok(ToolOutput::err("ref: must not be empty"));
        }
        if reason.is_empty() {
            return Ok(ToolOutput::err("reason: must not be empty"));
        }

        let externals = match self.actor.ask(GetExternals).await {
            Ok(e) => e,
            Err(e) => return Ok(ToolOutput::err(format!("secrets actor unavailable: {e}"))),
        };
        let ux = match self.actor.ask(GetSecretUxSettings).await {
            Ok(u) => u,
            Err(e) => return Ok(ToolOutput::err(format!("secrets actor unavailable: {e}"))),
        };

        let is_external = raw_ref.split_once('/').is_some_and(|(backend, _)| {
            BACKENDS.contains(&backend) || externals.knows_backend(backend)
        });

        let grant_req = if is_external {
            match self
                .prepare_external(raw_ref, reason, args.fields, &externals, cx.session)
                .await
            {
                Ok(g) => g,
                Err(e) => return Ok(ToolOutput::err(e)),
            }
        } else {
            match self.prepare_vault(raw_ref, reason, args.fields, &ux, cx.session) {
                Ok(g) => g,
                Err(e) => return Ok(ToolOutput::err(e)),
            }
        };

        let title = grant_req.title.clone();
        let source_badge = grant_req.source_badge.clone();
        let (card_id, ttl_secs) = match self.actor.ask(grant_req).await {
            Ok(r) => r,
            Err(kameo::error::SendError::HandlerError(e)) => return Ok(ToolOutput::err(e)),
            Err(e) => return Ok(ToolOutput::err(format!("secrets actor unavailable: {e}"))),
        };

        Ok(ToolOutput::ok(format!(
            "Shown secret card for {title} ({source_badge}) — expires in {}; the value was not returned to you. [secret_show:{card_id}]",
            format_ttl(ttl_secs),
        )))
    }
}

impl SecretShowTool {
    fn prepare_vault(
        &self,
        raw_ref: &str,
        reason: &str,
        fields: Option<Vec<String>>,
        ux: &SecretUxSettings,
        session: SessionId,
    ) -> Result<CreateShowGrant, String> {
        if fields.is_some() {
            return Err(
                "fields is only valid for bare Bitwarden items (bw/<conn>/<item-id>)".to_owned(),
            );
        }
        let (name, back) = parse_vault_ref(raw_ref)?;
        // Always check reserved internal vault names first (Send secrets are allowed so the
        // owner can reveal and copy them on their own card).
        self.vault.show_source_allowed(name)?;
        if !vault::valid_name(name) {
            return Err(format!(
                "invalid secret name {name:?}; names are [A-Za-z0-9_.-]{{1,64}}"
            ));
        }
        if !ux.allow_vault_show {
            return Err(
                "showing local vault secrets is turned off (Settings › Security › Secrets)"
                    .to_owned(),
            );
        }
        if let Some(sealed) = crate::sealed() {
            return Err(sealed.to_string());
        }
        let info = self
            .vault
            .list()
            .into_iter()
            .find(|s| s.name == name)
            .ok_or_else(|| format!("unknown secret {name:?}"))?;
        if let Some(exp) = self.vault.expires_ms(name)
            && exp <= now_ms()
        {
            return Err(format!("{name} has expired"));
        }
        let ver = info
            .versions
            .get(usize::from(back))
            .ok_or_else(|| format!("{name} has no version -{back}"))?;
        let source_badge = format!("Vault · v{}", ver.v);
        let subtitle = if !info.note.is_empty() {
            info.note
        } else if back > 0 {
            format!("v{} (-{back})", ver.v)
        } else {
            format!("v{}", ver.v)
        };
        Ok(CreateShowGrant {
            session,
            target: ShowTarget::Vault {
                name: name.to_owned(),
                back,
            },
            ref_display: raw_ref.to_owned(),
            title: name.to_owned(),
            subtitle,
            source_kind: SecretSourceKind::Vault,
            source_badge,
            reason: reason.to_owned(),
            fields: vec![SecretShowFieldView {
                key: "value".to_owned(),
                label: "Value".to_owned(),
                kind: SecretShowFieldKind::Secret,
            }],
            approved_by_you: ::tools::approval::approved().is_some(),
        })
    }

    async fn prepare_external(
        &self,
        raw_ref: &str,
        reason: &str,
        fields: Option<Vec<String>>,
        externals: &Arc<Externals>,
        session: SessionId,
    ) -> Result<CreateShowGrant, String> {
        let (backend, r) = parse_bare_with_back(raw_ref).ok_or_else(|| {
            format!("{raw_ref:?} is not a reference: aws/CONNECTION/NAME or bw/CONNECTION/ITEM-ID")
        })?;
        if r.key.as_deref() == Some("totp-seed") {
            return Err("totp-seed cannot be shown on a secret card".to_owned());
        }
        if backend != "bw" && fields.is_some() {
            return Err(
                "fields is only valid for bare Bitwarden items (bw/<conn>/<item-id>)".to_owned(),
            );
        }
        if backend == "bw" && fields.is_some() && r.key.is_some() {
            return Err("fields is only valid for bare Bitwarden items without #field".to_owned());
        }

        let ext_cx = ExtCx {
            actor: self.actor.clone(),
            vault: self.vault.clone(),
            externals: externals.clone(),
        };
        let why = format!("show secret card for {raw_ref}");
        let b = ext_cx.conn(&r.conn, &why).await?;
        if b.backend() != backend {
            return Err(format!(
                "{} is a {} connection, not {backend}",
                r.conn,
                b.backend()
            ));
        }

        let settings = self
            .actor
            .ask(ConnSettingsOf(r.conn.clone()))
            .await
            .map_err(|e| match e {
                kameo::error::SendError::HandlerError(msg) => format!("{raw_ref}: {msg}"),
                other => format!("secrets actor unavailable: {other}"),
            })?;
        if !settings.allow_reveal {
            return Err(format!(
                "reveal is off for {} (Settings › Security › Secrets › {} › Allow reveal)",
                r.conn, r.conn
            ));
        }

        // Metadata only — NEVER call `b.get` inside `secret_show`.
        let entry = ext_cx
            .bounded(raw_ref, backend, b.describe(&r))
            .await
            .map_err(|e| format!("{raw_ref}: {e}"))?;

        let (title, subtitle, source_kind, source_badge, card_fields) = if backend == "bw" {
            let selected_keys = resolve_bw_fields(&r, &entry.keys, &entry.kind, fields)?;
            let card_fields = selected_keys
                .into_iter()
                .map(|k| bw_field_view(&k))
                .collect();
            let title = if entry.name.is_empty() {
                short_id(&r.id)
            } else {
                entry.name
            };
            let subtitle = format!("bw/{}/{} · {}", r.conn, short_id(&r.id), entry.kind);
            (
                title,
                subtitle,
                SecretSourceKind::Bw,
                format!("Bitwarden · {}", r.conn),
                card_fields,
            )
        } else {
            let title = if entry.name.is_empty() {
                r.id.clone()
            } else {
                entry.name
            };
            let subtitle = match &r.key {
                Some(k) => format!("{backend}/{}/{}#{k}", r.conn, r.id),
                None => format!("{backend}/{}/{}", r.conn, r.id),
            };
            let source_kind = if backend == "aws" {
                SecretSourceKind::Aws
            } else {
                SecretSourceKind::External
            };
            let source_badge = if backend == "aws" {
                format!("AWS · {}", r.conn)
            } else {
                format!("{backend} · {}", r.conn)
            };
            let card_fields = match &r.key {
                Some(k) => vec![SecretShowFieldView {
                    key: k.clone(),
                    label: k.clone(),
                    kind: SecretShowFieldKind::Secret,
                }],
                None => vec![SecretShowFieldView {
                    key: "value".to_owned(),
                    label: "Value".to_owned(),
                    kind: SecretShowFieldKind::Secret,
                }],
            };
            (title, subtitle, source_kind, source_badge, card_fields)
        };

        Ok(CreateShowGrant {
            session,
            target: ShowTarget::External {
                backend: backend.to_owned(),
                r#ref: r,
            },
            ref_display: raw_ref.to_owned(),
            title,
            subtitle,
            source_kind,
            source_badge,
            reason: reason.to_owned(),
            fields: card_fields,
            approved_by_you: ::tools::approval::approved().is_some(),
        })
    }
}

/// Validate and resolve the requested Bitwarden fields against `entry_keys`.
fn resolve_bw_fields(
    r: &ExtRef,
    entry_keys: &[String],
    entry_kind: &str,
    fields: Option<Vec<String>>,
) -> Result<Vec<String>, String> {
    let check_allowed = |f: &str| -> Result<(), String> {
        if f == "totp-seed" {
            return Err("totp-seed cannot be shown on a secret card".to_owned());
        }
        let valid = ALLOWED_BW_FIELDS.contains(&f)
            || f.strip_prefix("field:").is_some_and(|n| !n.is_empty());
        if !valid {
            return Err(format!(
                "unsupported Bitwarden field {f:?}; allowed: username, password, totp, notes, uri, field:<name>"
            ));
        }
        Ok(())
    };

    if let Some(req) = fields {
        if req.is_empty() {
            return Err("fields: must not be empty".to_owned());
        }
        let mut out = Vec::new();
        for f in req {
            let f = f.trim().to_owned();
            check_allowed(&f)?;
            if !entry_keys.is_empty() && !entry_keys.iter().any(|k| k == &f) {
                return Err(format!(
                    "field {f:?} is not present on this item (available: {})",
                    entry_keys.join(", ")
                ));
            }
            if !out.contains(&f) {
                out.push(f);
            }
        }
        return Ok(out);
    }

    if let Some(k) = &r.key {
        check_allowed(k)?;
        if !entry_keys.is_empty() && !entry_keys.iter().any(|ek| ek == k) {
            return Err(format!(
                "field {k:?} is not present on this item (available: {})",
                entry_keys.join(", ")
            ));
        }
        return Ok(vec![k.clone()]);
    }

    // Bare Bitwarden item without `fields`: default for logins is username/password/totp
    // intersected with the item's keys.
    if entry_kind == "login" {
        let mut out: Vec<String> = DEFAULT_BW_LOGIN_FIELDS
            .iter()
            .filter(|k| entry_keys.iter().any(|ek| ek == *k))
            .map(|k| (*k).to_owned())
            .collect();
        if out.is_empty() {
            out = entry_keys
                .iter()
                .filter(|k| k.as_str() != "totp-seed")
                .cloned()
                .collect();
        }
        if out.is_empty() {
            out.push("password".to_owned());
        }
        Ok(out)
    } else {
        let mut out: Vec<String> = entry_keys
            .iter()
            .filter(|k| k.as_str() != "totp-seed")
            .cloned()
            .collect();
        if out.is_empty() {
            out.push("notes".to_owned());
        }
        Ok(out)
    }
}

fn bw_field_view(key: &str) -> SecretShowFieldView {
    match key {
        "username" => SecretShowFieldView {
            key: "username".to_owned(),
            label: "Username".to_owned(),
            kind: SecretShowFieldKind::Plain,
        },
        "password" => SecretShowFieldView {
            key: "password".to_owned(),
            label: "Password".to_owned(),
            kind: SecretShowFieldKind::Secret,
        },
        "totp" => SecretShowFieldView {
            key: "totp".to_owned(),
            label: "TOTP".to_owned(),
            kind: SecretShowFieldKind::Totp,
        },
        "notes" => SecretShowFieldView {
            key: "notes".to_owned(),
            label: "Notes".to_owned(),
            kind: SecretShowFieldKind::Secret,
        },
        "uri" => SecretShowFieldView {
            key: "uri".to_owned(),
            label: "URI".to_owned(),
            kind: SecretShowFieldKind::Plain,
        },
        other => {
            let label = other.strip_prefix("field:").unwrap_or(other).to_owned();
            SecretShowFieldView {
                key: other.to_owned(),
                label,
                kind: SecretShowFieldKind::Secret,
            }
        }
    }
}

/// Split an optional `:-N` (`1..=4`) version suffix from a vault reference.
pub(crate) fn parse_vault_ref(raw: &str) -> Result<(&str, u8), String> {
    if let Some((name, suffix)) = raw.rsplit_once(":-") {
        let back: u8 = suffix
            .parse()
            .map_err(|_| format!("{raw:?}: version offset must be :-1 through :-4"))?;
        if !(1..=4).contains(&back) {
            return Err(format!("{raw:?}: version offset must be :-1 through :-4"));
        }
        Ok((name, back))
    } else {
        Ok((raw, 0))
    }
}

/// Parse a bare external reference with optional `:-N` suffix (`1..=4`).
pub(crate) fn parse_bare_with_back(raw: &str) -> Option<(&str, ExtRef)> {
    let (base, back) = match raw.rsplit_once(":-") {
        Some((b, s)) => {
            let n: u8 = s.parse().ok()?;
            if !(1..=4).contains(&n) {
                return None;
            }
            (b, n)
        }
        None => (raw, 0),
    };
    let (backend, mut r) = parse_bare(base)?;
    r.back = back;
    Some((backend, r))
}

/// Short display id for a UUID or long external id: `3f1c…a92` (or full string if short).
pub(crate) fn short_id(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    if chars.len() <= 12 {
        return id.to_owned();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 3..].iter().collect();
    format!("{head}…{tail}")
}

/// Canonical `SecretReadRef` for a bare reference (vault or external), used by `Hook::secret_reads`.
pub(crate) fn bare_secret_read_ref(raw: &str, externals: &Externals) -> Option<SecretReadRef> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((backend, r)) = parse_bare_with_back(trimmed)
        && (BACKENDS.contains(&backend) || externals.knows_backend(backend))
    {
        return Some(external_secret_read_ref(backend, &r));
    }
    if trimmed.contains('/') {
        return None;
    }
    let (name, _) = parse_vault_ref(trimmed).ok()?;
    if !vault::valid_name(name) {
        return None;
    }
    Some(SecretReadRef {
        id: format!("vault:{name}"),
        label: name.to_owned(),
        source: SecretSourceKind::Vault,
        conn: None,
    })
}

/// Canonical `SecretReadRef` for an external reference.
pub(crate) fn external_secret_read_ref(backend: &str, r: &ExtRef) -> SecretReadRef {
    let id = format!("{backend}/{}/{}", r.conn, r.id);
    let (source, label) = match backend {
        "bw" => (
            SecretSourceKind::Bw,
            format!("bw/{}/{}", r.conn, short_id(&r.id)),
        ),
        "aws" => (SecretSourceKind::Aws, id.clone()),
        _ => (SecretSourceKind::External, id.clone()),
    };
    SecretReadRef {
        id,
        label,
        source,
        conn: Some(r.conn.clone()),
    }
}

fn format_ttl(secs: u64) -> String {
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use ::tools::{Tool, ToolCx};
    use kameo::actor::Spawn;
    use runtime::{Runtime, SessionId};

    use super::*;
    use crate::external::{
        ConnStatus, DeleteMode, DeleteOutcome, ExtEntry, ExtError, ExtVersion, ExternalBackend,
        ListPage, ListQuery, Location, RegisterExternal, Value,
    };
    use crate::vault::KeyStore;

    struct FakeBw {
        conn: &'static str,
        totp_period: u32,
    }

    #[async_trait::async_trait]
    impl ExternalBackend for FakeBw {
        fn backend(&self) -> &'static str {
            "bw"
        }
        fn conn(&self) -> &str {
            self.conn
        }
        fn status(&self) -> ConnStatus {
            ConnStatus::Ready
        }
        async fn probe(&self) -> Result<ConnStatus, ExtError> {
            Ok(ConnStatus::Ready)
        }
        async fn list(&self, _: ListQuery) -> Result<ListPage, ExtError> {
            Ok(ListPage::default())
        }
        async fn describe(&self, r: &ExtRef) -> Result<ExtEntry, ExtError> {
            Ok(ExtEntry {
                r#ref: format!("bw/{}/{}", self.conn, r.id),
                name: "GitHub — CI bot".into(),
                kind: "login".into(),
                keys: vec!["username".into(), "password".into(), "totp".into()],
                location: "Personal".into(),
                versions: vec![ExtVersion {
                    id: "1".into(),
                    stages: Vec::new(),
                    changed: None,
                }],
                recoverable_until: None,
                org_id: None,
                collection_ids: Vec::new(),
            })
        }
        async fn get(&self, r: &ExtRef) -> Result<(Zeroizing<String>, ExtVersion), ExtError> {
            let val = match r.key.as_deref() {
                Some("username") => "ci-bot@example.com",
                Some("password") => "super-secret-bw-pass-999",
                Some("totp") => "482917",
                _ => return Err(ExtError::NotFound),
            };
            Ok((
                Zeroizing::new(val.to_owned()),
                ExtVersion {
                    id: "1".into(),
                    stages: Vec::new(),
                    changed: None,
                },
            ))
        }
        async fn totp(&self, _: &ExtRef) -> Result<(Zeroizing<String>, u32), ExtError> {
            Ok((Zeroizing::new("482917".to_owned()), self.totp_period))
        }
        async fn create(
            &self,
            _: &Location,
            _: Value<'_>,
        ) -> Result<(ExtRef, ExtVersion), ExtError> {
            Err(ExtError::Unsupported("create".into()))
        }
        async fn update(
            &self,
            _: &ExtRef,
            _: Value<'_>,
            _: Option<&ExtVersion>,
        ) -> Result<ExtVersion, ExtError> {
            Err(ExtError::Unsupported("update".into()))
        }
        async fn delete(
            &self,
            _: &ExtRef,
            _: DeleteMode,
            _: Option<&ExtVersion>,
        ) -> Result<DeleteOutcome, ExtError> {
            Err(ExtError::Unsupported("delete".into()))
        }
        async fn restore(&self, _: &ExtRef) -> Result<ExtVersion, ExtError> {
            Err(ExtError::Unsupported("restore".into()))
        }
        async fn lock(&self) {}
    }

    async fn setup() -> (tempfile::TempDir, Arc<Vault>, ActorRef<SecretsActor>) {
        let dir = tempfile::tempdir().unwrap();
        let vault = Arc::new(Vault::open(dir.path(), KeyStore::File).await.unwrap());
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let actor = SecretsActor::spawn(SecretsActor::new(
            vault.clone(),
            rt,
            Duration::from_secs(30),
        ));
        (dir, vault, actor)
    }

    fn cx(session: SessionId) -> ToolCx {
        ToolCx {
            session,
            call_id: "call-1".into(),
            quiet: false,
            resources: ::tools::SessionResources::durable_arc(std::path::Path::new("/tmp")),
            cancel: ::tools::CancellationToken::new(),
            promote_after: None,
        }
    }

    #[tokio::test]
    async fn agent_receipt_contains_no_value_or_length_and_reveal_requires_press() {
        let (_dir, vault, actor) = setup().await;
        let secret_val = "v3ry-s3cr3t-p@ssw0rd-42!";
        vault
            .set("prod.db.pass", secret_val, Some("Prod DB"), "user")
            .await
            .unwrap();

        let tool = SecretShowTool {
            vault: vault.clone(),
            actor: actor.clone(),
        };
        let out = tool
            .call(
                ShowArgs {
                    r#ref: "prod.db.pass".into(),
                    reason: "Paste into psql prompt".into(),
                    fields: None,
                },
                cx(SessionId::new()),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "unexpected error: {}", out.content);
        let marker = "[secret_show:";
        let marker_idx = out.content.find(marker).expect("receipt marker");
        let start = marker_idx + marker.len();
        let end = out.content[start..].find(']').expect("closing bracket") + start;
        let card_id: uuid::Uuid = out.content[start..end].parse().expect("valid uuid");
        assert!(
            !out.content.contains(secret_val),
            "receipt leaked secret value"
        );
        // Check the receipt text outside the random UUIDv7 for the secret's byte length.
        let non_uuid = format!("{}{}", &out.content[..start], &out.content[end..]);
        assert!(
            !non_uuid.contains(&secret_val.len().to_string()),
            "receipt leaked secret length"
        );

        let card = actor
            .ask(GetShowCard(card_id))
            .await
            .unwrap()
            .expect("card");
        assert_eq!(card.title, "prod.db.pass");
        assert!(!card.expired);
        assert!(card.allow_reveal);

        // Refused without human press.
        let denied = reveal_show_card(&actor, false, card_id, None, SecretShowPurpose::Reveal)
            .await
            .unwrap_err();
        assert_eq!(denied.0, rpc_core::UNAUTHORIZED);

        // Allowed with human press.
        let revealed = reveal_show_card(&actor, true, card_id, None, SecretShowPurpose::Reveal)
            .await
            .unwrap();
        assert_eq!(revealed.value, secret_val);
        assert!(revealed.totp.is_none());
    }

    #[tokio::test]
    async fn send_source_secrets_are_shown_and_revealed_without_leaking_to_agent() {
        let (_dir, vault, actor) = setup().await;
        let cases = [
            (
                "send.jeff.gw-ai-key",
                "https://vault.example/#/send/abc123/def456",
            ),
            (
                "send-personal-3fa9c2d1",
                "https://vault.example/#/send/default/link99",
            ),
            ("send.jeff.gw-ai-key-password", "correct-horse-send-pw-42"),
        ];
        for (name, val) in cases {
            vault
                .set(
                    name,
                    val,
                    Some("Bitwarden Send on bw/personal"),
                    crate::tools_send::SEND_SOURCE,
                )
                .await
                .unwrap();
        }

        let tool = SecretShowTool {
            vault: vault.clone(),
            actor: actor.clone(),
        };
        for (name, secret_val) in cases {
            let out = tool
                .call(
                    ShowArgs {
                        r#ref: name.into(),
                        reason: "Copy Send link for recipient".into(),
                        fields: None,
                    },
                    cx(SessionId::new()),
                )
                .await
                .unwrap();
            assert!(!out.is_error, "{name} should be showable: {}", out.content);
            let marker = "[secret_show:";
            let marker_idx = out.content.find(marker).expect("receipt marker");
            let start = marker_idx + marker.len();
            let end = out.content[start..].find(']').expect("closing bracket") + start;
            let card_id: uuid::Uuid = out.content[start..end].parse().expect("valid uuid");
            assert!(
                !out.content.contains(secret_val),
                "receipt leaked Send secret value for {name}"
            );
            let non_uuid = format!("{}{}", &out.content[..start], &out.content[end..]);
            assert!(
                !non_uuid.contains(&secret_val.len().to_string()),
                "receipt leaked Send secret length for {name}"
            );

            let card = actor
                .ask(GetShowCard(card_id))
                .await
                .unwrap()
                .expect("card");
            assert_eq!(card.title, name);
            assert!(!card.expired);
            assert!(card.allow_reveal);

            // Refused without human press.
            let denied = reveal_show_card(&actor, false, card_id, None, SecretShowPurpose::Reveal)
                .await
                .unwrap_err();
            assert_eq!(denied.0, rpc_core::UNAUTHORIZED);

            // Allowed with human press.
            let revealed = reveal_show_card(&actor, true, card_id, None, SecretShowPurpose::Reveal)
                .await
                .unwrap();
            assert_eq!(revealed.value, secret_val);
            assert!(revealed.totp.is_none());
        }
    }

    #[tokio::test]
    async fn reserved_vault_names_are_refused() {
        let (_dir, vault, actor) = setup().await;
        vault
            .set_if_version("mesh/device_key", "raw-key-bytes", "mesh", None)
            .await
            .unwrap();
        vault
            .set_if_version("oauth/google", "oauth-token-1234", "oauth", None)
            .await
            .unwrap();
        let tool = SecretShowTool {
            vault: vault.clone(),
            actor: actor.clone(),
        };
        for forbidden in ["mesh/device_key", "oauth/google", "share/pw", "plugins/foo"] {
            let out = tool
                .call(
                    ShowArgs {
                        r#ref: forbidden.into(),
                        reason: "test".into(),
                        fields: None,
                    },
                    cx(SessionId::new()),
                )
                .await
                .unwrap();
            assert!(
                out.is_error,
                "{forbidden} should be refused: {}",
                out.content
            );
        }
    }

    #[tokio::test]
    async fn bitwarden_totp_uses_backend_period_and_rejects_totp_seed() {
        let (_dir, vault, _actor) = setup().await;
        let mut cfg = crate::SecretsConfig::default();
        cfg.connections.insert(
            "vw".into(),
            crate::settings::ConnectionConfig {
                backend: "bw".into(),
                settings: crate::settings::ConnSettings::default(),
                other: [
                    ("server".into(), serde_yaml::Value::String("us".into())),
                    (
                        "email".into(),
                        serde_yaml::Value::String("ci@example.com".into()),
                    ),
                ]
                .into_iter()
                .collect(),
            },
        );
        let rt = Runtime::new(figment::Figment::new(), _dir.path().to_path_buf());
        let actor = SecretsActor::spawn(
            SecretsActor::new(vault.clone(), rt, Duration::from_secs(30)).with_config(&cfg, None),
        );
        actor
            .ask(RegisterExternal(Arc::new(FakeBw {
                conn: "vw",
                totp_period: 60,
            })))
            .await
            .unwrap();

        let tool = SecretShowTool {
            vault: vault.clone(),
            actor: actor.clone(),
        };
        // Reject totp-seed in ref or fields.
        let err = tool
            .call(
                ShowArgs {
                    r#ref: "bw/vw/3f1c0000-0000-0000-0000-000000000a92#totp-seed".into(),
                    reason: "test".into(),
                    fields: None,
                },
                cx(SessionId::new()),
            )
            .await
            .unwrap();
        assert!(err.is_error);

        let err2 = tool
            .call(
                ShowArgs {
                    r#ref: "bw/vw/3f1c0000-0000-0000-0000-000000000a92".into(),
                    reason: "test".into(),
                    fields: Some(vec!["totp-seed".into()]),
                },
                cx(SessionId::new()),
            )
            .await
            .unwrap();
        assert!(err2.is_error);

        // Bare login item defaults to username/password/totp and returns custom 60s period on TOTP reveal.
        let out = tool
            .call(
                ShowArgs {
                    r#ref: "bw/vw/3f1c0000-0000-0000-0000-000000000a92".into(),
                    reason: "Sign in to GitHub".into(),
                    fields: None,
                },
                cx(SessionId::new()),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let marker = "[secret_show:";
        let start = out.content.find(marker).unwrap() + marker.len();
        let end = out.content[start..].find(']').unwrap() + start;
        let card_id: uuid::Uuid = out.content[start..end].parse().unwrap();

        let revealed = reveal_show_card(
            &actor,
            true,
            card_id,
            Some("totp".into()),
            SecretShowPurpose::Totp,
        )
        .await
        .unwrap();
        assert_eq!(revealed.value, "482917");
        let totp = revealed.totp.expect("totp metadata");
        assert_eq!(totp.period_secs, 60);
        assert!((1..=60).contains(&totp.remaining_secs));
    }

    #[tokio::test]
    async fn ref_with_surrounding_whitespace_is_rejected() {
        let (_dir, vault, actor) = setup().await;
        vault
            .set("prod.db.pass", "secret-val-1234", None, "user")
            .await
            .unwrap();
        let tool = SecretShowTool { vault, actor };
        for bad in [" prod.db.pass", "prod.db.pass ", " aws/prod/db"] {
            let out = tool
                .call(
                    ShowArgs {
                        r#ref: bad.into(),
                        reason: "test".into(),
                        fields: None,
                    },
                    cx(SessionId::new()),
                )
                .await
                .unwrap();
            assert!(out.is_error, "{bad:?} should be rejected: {}", out.content);
        }
    }

    #[tokio::test]
    async fn external_allow_reveal_off_fails_early_at_card_creation() {
        let (dir, vault, _actor) = setup().await;
        let mut cfg = crate::SecretsConfig::default();
        cfg.connections.insert(
            "vw".into(),
            crate::settings::ConnectionConfig {
                backend: "bw".into(),
                settings: crate::settings::ConnSettings {
                    allow_reveal: false,
                    ..Default::default()
                },
                other: [
                    ("server".into(), serde_yaml::Value::String("us".into())),
                    (
                        "email".into(),
                        serde_yaml::Value::String("ci@example.com".into()),
                    ),
                ]
                .into_iter()
                .collect(),
            },
        );
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let actor = SecretsActor::spawn(
            SecretsActor::new(vault.clone(), rt, Duration::from_secs(30)).with_config(&cfg, None),
        );
        actor
            .ask(RegisterExternal(Arc::new(FakeBw {
                conn: "vw",
                totp_period: 30,
            })))
            .await
            .unwrap();

        let tool = SecretShowTool { vault, actor };
        let out = tool
            .call(
                ShowArgs {
                    r#ref: "bw/vw/3f1c0000-0000-0000-0000-000000000a92".into(),
                    reason: "Sign in".into(),
                    fields: None,
                },
                cx(SessionId::new()),
            )
            .await
            .unwrap();
        assert!(out.is_error, "allow_reveal=false should fail early");
        assert!(
            out.content.contains("reveal is off"),
            "unexpected error: {}",
            out.content
        );
    }

    #[tokio::test]
    async fn show_grants_map_is_capped_at_max_show_grants() {
        let (_dir, vault, actor) = setup().await;
        vault
            .set("prod.db.pass", "secret-val-1234", None, "user")
            .await
            .unwrap();
        let tool = SecretShowTool {
            vault: vault.clone(),
            actor: actor.clone(),
        };
        let session = SessionId::new();
        for i in 0..MAX_SHOW_GRANTS {
            let out = tool
                .call(
                    ShowArgs {
                        r#ref: "prod.db.pass".into(),
                        reason: format!("card {i}"),
                        fields: None,
                    },
                    cx(session),
                )
                .await
                .unwrap();
            assert!(!out.is_error, "card {i} should succeed: {}", out.content);
        }
        let overflow = tool
            .call(
                ShowArgs {
                    r#ref: "prod.db.pass".into(),
                    reason: "overflow".into(),
                    fields: None,
                },
                cx(session),
            )
            .await
            .unwrap();
        assert!(overflow.is_error, "grant past cap must be refused");
        assert!(
            overflow.content.contains("too many active secret cards"),
            "unexpected error: {}",
            overflow.content
        );
    }
}
