//! External secret provider SSO/OAuth helper & banner.
//!
//! Owned by lane `secrets-vault-list`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_banner(_s: &State, _cx: &mut Cx<State>) -> Option<El> {
    None
}
