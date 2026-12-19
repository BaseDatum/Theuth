//! Vault destination picker (Local Vault vs External connections).
//!
//! Owned by lane `secrets-vault-detail`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _selected: Option<&str>) -> El {
    todo!("lane secrets-vault-detail: DestinationPicker")
}
