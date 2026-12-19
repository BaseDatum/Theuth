//! Unified Secrets Vault list item types and client-side vault/send defaults.
//!
//! Ports `crates/desktop/ui/src/components/library/secrets/types.ts` and keeps the frozen
//! [`VaultListItem`] seam type.
//!
//! Owned by lane `secrets-vault-list`.

use serde::{Deserialize, Serialize};

use crate::wire::types::{ConnSettings, ExternalSettings, WriteScope};

/// Unified Secrets Vault list item enum (frozen seam).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaultListItem {
    Local {
        key: String,
        title: String,
        kind: String,
    },
    External {
        conn_id: String,
        key: String,
        title: String,
    },
    Send {
        id: String,
        title: String,
    },
}

/// The placeholder namespaces of the external backends theuth ships
/// (`ConnInfo.backend` is a plain string on the wire).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Backend {
    #[serde(rename = "aws")]
    Aws,
    #[serde(rename = "bw")]
    Bw,
}

impl Backend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Aws => "aws",
            Self::Bw => "bw",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "aws" => Some(Self::Aws),
            "bw" => Some(Self::Bw),
            _ => None,
        }
    }
}

/// `SendPassword` (untagged): a vault secret, or asked on a masked card after Create.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SendPassword {
    From { from: String },
    Ask { ask: bool },
}

/// §12.5 `create_send(conn, args)`: `SendCreateArgs` without `connection`.
/// Exactly one of `source` / `file` is set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendArgs {
    pub source: Option<String>,
    pub file: Option<String>,
    pub as_file: Option<String>,
    pub file_name: Option<String>,
    pub name: Option<String>,
    pub expires: Option<String>,
    pub delete: Option<String>,
    pub max_access_count: Option<u32>,
    pub password: Option<SendPassword>,
    pub hide_email: Option<bool>,
    pub notes: Option<String>,
}

/// Source passed when launching `SendDialog` from a local secret, external secret, or local file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendSource {
    Local {
        name: String,
    },
    External {
        conn: String,
        r#ref: String,
        label: String,
    },
    File {
        file: String,
        label: String,
        bytes: Option<u64>,
    },
}

/// D20 defaults: what a new external secret connection starts with (`CONN_DEFAULTS` in `types.ts`).
pub fn conn_defaults() -> ConnSettings {
    ConnSettings {
        send_owner_only: true,
        allow_permanent_delete: false,
        delete_recovery_days: 30,
        remember_unlock: false,
        lock_after_idle_secs: 900,
        lock_on_sleep: true,
        agent_may_request_login: false,
        expose_password_history: false,
        expose_totp_seed: false,
        write_scope: WriteScope::Personal,
        mcp_config_refs: false,
        manage_all_sends: false,
        send_link_to_agent: false,
        allow_reveal: true,
    }
}

/// Harness-wide D20 defaults shown before the engine answers (`EXTERNAL_DEFAULTS` in `types.ts`).
pub fn external_defaults() -> ExternalSettings {
    ExternalSettings {
        copy_link_needs_press: true,
        timeout_secs: 20,
    }
}
