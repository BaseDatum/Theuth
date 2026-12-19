//! ArtifactPanel, ArtifactsCard, HtmlPage, and `components/artifacts/{Viewer,ArchiveView}`.
//! Lane: `session-artifacts`. React source: `crates/desktop/ui/src/components/chat/{ArtifactPanel,ArtifactsCard,HtmlPage}.tsx`, `components/artifacts/*`.

#![allow(dead_code, unused_variables)]

use rune::{Cx, El};

use crate::app::State;

pub fn view_panel(s: &State, cx: &mut Cx<State>, session_id: &str, call_id: &str) -> El {
    todo!("session-artifacts: render ArtifactPanel / Artifact tile body")
}

pub fn view_archive(s: &State, cx: &mut Cx<State>, archive_id: &str, snapshot_id: Option<&str>) -> El {
    todo!("session-artifacts: render ArchiveView body for Archive tile")
}
