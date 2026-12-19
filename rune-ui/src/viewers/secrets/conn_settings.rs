//! Per-connection settings & sync/test actions for external secret providers.
//!
//! Owned by lane `secrets-vault-conn`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _conn_id: &str) -> El {
    todo!("lane secrets-vault-conn: ConnSettings")
}
