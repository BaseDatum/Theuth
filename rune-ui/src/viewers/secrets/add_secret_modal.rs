//! Create / edit secret modal.
//!
//! Owned by lane `secrets-vault-detail`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

#[derive(Default)]
pub struct AddSecretModalState {
    pub open: bool,
    pub editing_key: Option<String>,
    pub name: String,
    pub kind: String,
    pub notes: String,
    pub destination: Option<String>,
    pub fields: Vec<(String, String, bool)>,
    pub saving: bool,
    pub error: Option<String>,
}

pub fn view(_s: &State, _cx: &mut Cx<State>) -> Option<El> {
    None
}
