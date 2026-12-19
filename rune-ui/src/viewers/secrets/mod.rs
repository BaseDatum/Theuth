//! Secrets Vault screen (`/secrets`, `/vault`, `/vault/environments`) and vault unlock/unseal
//! flows (`components/library/Secrets.tsx`, `components/library/secrets/*`, `components/vault/*`).
//!
//! INVARIANT: Secrets NEVER appear in `/library`, its type chips, counts, tokens, or suggestions.
//!
//! - `secrets-vault-list`: `vault_view`, `vault_list_pane`, `vault_filter`, `labels`, `types`, `sso`
//! - `secrets-vault-detail`: `vault_detail_pane`, `reveal`, `add_secret_modal`, `send_dialog`, `destination_picker`
//! - `secrets-vault-conn`: `add_connection`, `conn_settings`, `settings_tab`, `unlock_card`, `unlock_host`, `vault_settings`, `password_form`, `unseal`

#![allow(dead_code, unused_imports, unused_variables)]

// Owned by lane `secrets-vault-list`
pub mod labels;
pub mod sso;
pub mod types;
pub mod vault_filter;
pub mod vault_list_pane;
pub mod vault_view;

// Owned by lane `secrets-vault-detail`
pub mod add_secret_modal;
pub mod destination_picker;
pub mod reveal;
pub mod send_dialog;
pub mod vault_detail_pane;

// Owned by lane `secrets-vault-conn`
pub mod add_connection;
pub mod conn_settings;
pub mod password_form;
pub mod settings_tab;
pub mod unlock_card;
pub mod unlock_host;
pub mod unseal;
pub mod vault_settings;

use std::collections::BTreeMap;

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire;
use crate::wire::types::{
    ConnInfo, SecretInfo, SendRecord, UnlockDevice, UnsealRequestView, VaultStatus,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VaultTab {
    #[default]
    Secrets,
    Environments,
    Settings,
}

/// Revealed plaintext secret held transiently in memory with an auto-hide deadline.
#[derive(Clone, Debug)]
pub struct RevealedSecret {
    pub value: String,
    pub expires_at_ms: f64,
}

#[derive(Default)]
pub struct SecretsVaultState {
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub active_tab: VaultTab,
    pub vault_status: Option<VaultStatus>,
    pub unseal_requests: Vec<UnsealRequestView>,
    pub unlock_devices: Vec<UnlockDevice>,
    pub items: Vec<SecretInfo>,
    pub connections: Vec<ConnInfo>,
    pub sends: Vec<SendRecord>,
    pub selected_key: Option<String>,
    pub selected_connection: Option<String>,
    pub query: String,
    pub category_filter: Option<String>,
    pub connection_filter: Option<String>,
    pub show_archived: bool,
    /// Ephemeral revealed values keyed by secret name; cleared on expiry or route leave.
    pub revealed: BTreeMap<String, RevealedSecret>,
    pub add_secret: add_secret_modal::AddSecretModalState,
    pub send_dialog: send_dialog::SendDialogState,
    pub add_conn: add_connection::AddConnectionState,
    pub conn_settings_open: Option<String>,
    pub password_unlock_open: bool,
    pub password_draft: String,
    pub password_busy: bool,
    pub password_error: Option<String>,
    pub list: vault_list_pane::VaultListState,
    pub sso: sso::SsoState,
}

pub fn start(s: &mut State) {
    vault_view::start(s);
}
pub fn ensure_loaded(s: &mut State) {
    vault_view::ensure_loaded(s);
}
pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    vault_view::on_event(s, ev, tx);
}
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    vault_view::poll(s, now, tx) | reveal::poll(s, now, tx) | unseal::poll(s, now, tx)
}
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    vault_view::on_key(s, k, tx)
}

pub fn view(s: &State, cx: &mut Cx<State>, tab: &str, host: &ViewHost) -> El {
    vault_view::view(s, cx, tab, host)
}
