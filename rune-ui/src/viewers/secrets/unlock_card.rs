//! Vault unlock card (master password, Touch ID / device unlock, unseal requests).
//!
//! Owned by lane `secrets-vault-conn`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>) -> El {
    todo!("lane secrets-vault-conn: UnlockCard")
}
