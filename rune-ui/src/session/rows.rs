//! Transcript row folding: `Entry[]` + pending prompts -> `Row[]` (ToolRunCard runs, ActivityGroupCard groups, time gaps, prompt/group/batch/form interleaving).
//! Lane: `session-store`. React source: `crates/desktop/ui/src/components/chat/rows.ts`, `activity-key.ts`, `artifactGroups.ts`.

#![allow(dead_code, unused_variables)]

use crate::session::{Entry, PendingApproval, PendingAsk, PendingElementForm, PendingSecret, Row};

pub fn build_rows(
    entries: &[Entry],
    approvals: &[&PendingApproval],
    asks: &[&PendingAsk],
    secrets: &[&PendingSecret],
    forms: &[&PendingElementForm],
) -> Vec<Row> {
    todo!("session-store: fold runs, activity groups, time gaps, and prompts into Row list")
}
