//! Top-level Secrets Vault screen (`/secrets`, `/vault`, `/vault/environments`).
//!
//! Owned by lane `secrets-vault-list`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire;

pub fn start(_s: &mut State) {}

pub fn ensure_loaded(_s: &mut State) {
    todo!("lane secrets-vault-list: methods::SecretsVaultStatus + SecretsList + SecretsExternalList + SecretsSendList")
}

pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}

pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}

pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

pub fn view(_s: &State, _cx: &mut Cx<State>, _tab: &str, _host: &ViewHost) -> El {
    todo!("lane secrets-vault-list: VaultView (UnlockHost vs 2-pane split + Settings tab)")
}
