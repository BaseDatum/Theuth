//! `/skills` and `/skills/$name` page & `TileKind::Skill` viewer.
//!
//! Ports `crates/desktop/ui/src/components/library/Skills.tsx`.
//!
//! Owned by lane `library-skills`.

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::wire;
use crate::wire::types::{SkillBody, SkillMeta};

#[derive(Default)]
pub struct SkillsState {
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub skills: Vec<SkillMeta>,
    pub selected_name: Option<String>,
    pub selected_content: Option<SkillBody>,
    pub content_loading: bool,
    pub query: String,
    pub syncing: bool,
    pub add_skill_open: bool,
    pub add_repo_open: bool,
    pub edit_mode: bool,
    pub draft_name: String,
    pub draft_description: String,
    pub draft_body: String,
    pub draft_always: bool,
    pub draft_repo_url: String,
}

pub fn start(_s: &mut State) {}
pub fn ensure_loaded(_s: &mut State, _name: Option<&str>) {
    todo!("lane library-skills: fetch list_skills and optionally load_skill(name)")
}
pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}
pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}
pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

pub fn view(
    _s: &State,
    _cx: &mut Cx<State>,
    _name: Option<&str>,
    _session: Option<&str>,
    _host: &ViewHost,
) -> El {
    todo!("lane library-skills: render Skills list + detail markdown viewer + add/edit/sync dialogs")
}
