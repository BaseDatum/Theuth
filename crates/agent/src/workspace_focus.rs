//! Process-wide in-memory workspace focus hint (design 233 §7.1).
//!
//! Desktop and companion clients call `workspace_focus` whenever the user switches
//! Spaces or changes their last-used project inside a Space. Zero-friction meeting
//! filing (`meeting_start`) consults [`focused_last_project`] so meetings started from
//! the menu bar / island inside an active Space inherit its project without prompting.

use std::sync::LazyLock;

use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use parking_lot::RwLock;
use rpc_core::Server;

use crate::store::workspaces::MAIN_WORKSPACE_ID;

/// Most recently reported workspace focus from any connected owner client.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceFocus {
    /// Active workspace id (`None` or `"main"` for Main).
    pub workspace: Option<String>,
    /// Most recently used project label in that workspace.
    pub last_project: Option<String>,
}

static FOCUS: LazyLock<RwLock<WorkspaceFocus>> =
    LazyLock::new(|| RwLock::new(WorkspaceFocus::default()));

fn clean(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
}

/// Store the most recent client workspace focus in process memory.
pub fn set_focus(workspace: Option<String>, last_project: Option<String>) {
    let focus = WorkspaceFocus {
        workspace: clean(workspace),
        last_project: clean(last_project),
    };
    *FOCUS.write() = focus;
}

/// Snapshot the currently recorded focus.
pub fn current_focus() -> WorkspaceFocus {
    FOCUS.read().clone()
}

/// The focused Space's last-used active project, or `None` when unset, in Main,
/// or when that project is currently archived (checked via [`tools::project_gate`]).
pub fn focused_last_project() -> Option<String> {
    let focus = FOCUS.read().clone();
    let workspace = focus.workspace.as_deref()?;
    if workspace.eq_ignore_ascii_case(MAIN_WORKSPACE_ID) {
        return None;
    }
    let project = focus.last_project?;
    if tools::project_gate::is_project_archived(&project) {
        return None;
    }
    Some(project)
}

/// Engine-side workspace focus RPC (design 233).
#[rpc_core_macros::rpc_descriptors(owner = "agent", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait WorkspaceFocusApi {
    /// Update the engine's in-memory hint of the client's active workspace and
    /// last-used project (consumed by zero-friction meeting filing).
    #[method(name = "workspace_focus")]
    async fn workspace_focus(
        &self,
        workspace: Option<String>,
        last_project: Option<String>,
    ) -> RpcResult<()>;
}

#[async_trait]
impl WorkspaceFocusApiServer for Server {
    async fn workspace_focus(
        &self,
        workspace: Option<String>,
        last_project: Option<String>,
    ) -> RpcResult<()> {
        set_focus(workspace, last_project);
        Ok(())
    }
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(WorkspaceFocusApiServer::into_rpc(server), rpc_descriptors())
        .expect("agent RPC descriptors")
}

#[cfg(test)]
pub(crate) static ARCHIVE_TEST_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn focus_hint_stores_trims_skips_main_and_archived() {
        let _g = ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        set_focus(None, None);
        assert_eq!(focused_last_project(), None);

        // Unfocused / Main (workspace: None) returns None even if last_project is set.
        set_focus(None, Some("Alpha".into()));
        assert_eq!(focused_last_project(), None);

        set_focus(Some(" ws-1 ".into()), Some(" Alpha ".into()));
        assert_eq!(
            current_focus(),
            WorkspaceFocus {
                workspace: Some("ws-1".into()),
                last_project: Some("Alpha".into()),
            }
        );
        assert_eq!(focused_last_project(), Some("Alpha".into()));

        // Archived project is ignored.
        tools::project_gate::set_archived_projects(["Alpha".to_owned()]);
        assert_eq!(focused_last_project(), None);

        // Unarchiving makes it visible again.
        tools::project_gate::set_archived_projects(Vec::<String>::new());
        assert_eq!(focused_last_project(), Some("Alpha".into()));

        // Reserved Main workspace (any case) returns None even if last_project is passed.
        set_focus(Some("main".into()), Some("Alpha".into()));
        assert_eq!(focused_last_project(), None);
        set_focus(Some("MAIN".into()), Some("Alpha".into()));
        assert_eq!(focused_last_project(), None);
        set_focus(Some(" Main ".into()), Some("Alpha".into()));
        assert_eq!(focused_last_project(), None);

        // Blank/control workspace normalizes to None -> returns None.
        set_focus(Some("   ".into()), Some("Alpha".into()));
        assert_eq!(focused_last_project(), None);

        // Non-Main space with no last_project returns None.
        set_focus(Some("ws-1".into()), None);
        assert_eq!(focused_last_project(), None);

        // Reset.
        set_focus(None, None);
    }
}
