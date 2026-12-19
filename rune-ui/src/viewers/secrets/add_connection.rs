//! Add External Secret Connection wizard.
//!
//! Owned by lane `secrets-vault-conn`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

#[derive(Default)]
pub struct AddConnectionState {
    pub open: bool,
    pub provider: String,
    pub label: String,
    pub server_url: String,
    pub email: String,
    pub password: String,
    pub busy: bool,
    pub error: Option<String>,
}

pub fn view(_s: &State, _cx: &mut Cx<State>) -> Option<El> {
    None
}
