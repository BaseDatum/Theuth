//! Notebook header actions (Ask, Context budget, Export, Delete).
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view(_s: &State, _cx: &mut Cx<State>, _notebook_id: &str) -> El {
    todo!("lane viewer-notebooks: HeaderActions")
}
