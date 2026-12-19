//! Secret Send dialog (expiring share link create & revoke).
//!
//! Owned by lane `secrets-vault-detail`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

#[derive(Default)]
pub struct SendDialogState {
    pub open: bool,
    pub secret_key: Option<String>,
    pub expires_hours: u32,
    pub max_views: Option<u32>,
    pub password: String,
    pub created_url: Option<String>,
    pub busy: bool,
    pub error: Option<String>,
}

pub fn view(_s: &State, _cx: &mut Cx<State>) -> Option<El> {
    None
}
