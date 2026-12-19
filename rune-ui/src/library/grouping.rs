//! Skill grouping & ACP harness command splitting (`components/library/grouping.ts`).
//!
//! Owned by lane `library-core`.

use crate::wire::types::{HarnessCommand, SkillMeta};

pub const LOCAL_GROUP: &str = "Local";

#[derive(Clone, Debug)]
pub struct SkillGroup {
    pub source: String,
    pub skills: Vec<SkillMeta>,
}

#[derive(Clone, Debug, Default)]
pub struct HarnessSplit {
    pub skills: Vec<(String, String)>,
    pub commands: Vec<HarnessCommand>,
}

pub fn group_skills(_skills: &[SkillMeta], _query: &str) -> Vec<SkillGroup> {
    todo!("lane library-core: group skills Local-first then repos alphabetically")
}

pub fn split_harness_commands(_cmds: &[HarnessCommand], _query: &str) -> HarnessSplit {
    todo!("lane library-core: split skill:<name> vs harness commands")
}

pub fn is_editable(_skill: &SkillMeta) -> bool {
    todo!("lane library-core: local .md skill check (repo == None && !ends_with SKILL.md)")
}

pub fn repo_dir(_skill: &SkillMeta) -> Option<String> {
    todo!("lane library-core: resolve cloned repo directory from skill.path")
}
