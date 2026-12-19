//! Vault unseal request polling (`WakeKey::VAULT_UNSEAL_POLL`) and device approval.
//!
//! Owned by lane `secrets-vault-conn`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::Tx;

use crate::app::State;

pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}
