//! Terminal history search types and `Agents` handler (`SearchTerminals`, design doc 232 §3.1 & contract §5).

use kameo::message::{Context, Message};
use runtime::SessionId;
use search::{MatchRange, SearchPage};
use serde::{Deserialize, Serialize};

use crate::rpc_terminals::{
    TerminalKind, TerminalRecordId, TerminalState, TerminalStoreBackend, VisibilityScope,
    backend_for,
};
use crate::supervisor::Agents;

/// One ranked terminal history search hit (contract §5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TerminalSearchHit {
    /// Stable terminal ULID.
    pub id: TerminalRecordId,
    /// `theuth://terminals/<id>[#cmd-<seq>]`
    pub href: String,
    /// Kind of terminal (`agent_pty`, `owner_pty`, `shell_job`).
    pub kind: TerminalKind,
    /// Owning mesh engine id (`""` on a lone engine).
    pub engine: String,
    /// Owning session for `AgentPty` / `ShellJob`; `None` for `OwnerPty`.
    pub session_id: Option<SessionId>,
    /// Optional terminal label.
    pub name: Option<String>,
    /// Command line or login shell program.
    pub command: String,
    /// Initial working directory.
    pub cwd: String,
    /// Lifecycle state (`running`, `settled`, `lost`).
    pub state: TerminalState,
    /// Settlement string (`exited 0`, `killed`, `timeout`, `lost`).
    pub exit: Option<String>,
    /// Start timestamp, unix ms.
    pub started_ms: i64,
    /// End timestamp, unix ms.
    pub ended_ms: Option<i64>,
    /// Pin exemption flag.
    pub pinned: bool,
    /// Whether agents are permitted to read or search this terminal.
    pub agent_visible: bool,
    /// Matched command seq if the best match fell inside a segmented command.
    pub command_seq: Option<u32>,
    /// True if full transcript files reside on this engine; false if replicated summary only.
    pub is_local_transcript: bool,
    /// Matched snippet text.
    pub snippet: String,
    /// Highlight ranges in Unicode scalars inside `snippet`.
    pub ranges: Vec<MatchRange>,
}

/// `ask` → `Result<SearchPage<TerminalSearchHit>, String>`: the Terminals group of unified search
/// (design doc 232 §3.1). When `agent_only == true` (`SearchScope::Agent`), private `OwnerPty`
/// records with `agent_visible == false` are strictly excluded.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchTerminals {
    /// Search query (at most 1024 Unicode scalars; blank returns an empty ready page).
    pub query: String,
    /// Hits per page; `None` → `::search::DEFAULT_LIMIT` (10), clamped to `1..=50`.
    pub limit: Option<u32>,
    /// True when invoked from an agent tool (`SearchScope::Agent`); false for owner RPCs.
    pub agent_only: bool,
}

/// Execute a terminal history search against `backend`, enforcing query validation and `agent_only`.
pub(crate) async fn search_terminals_with(
    backend: &dyn TerminalStoreBackend,
    query: &str,
    limit: Option<u32>,
    agent_only: bool,
) -> Result<SearchPage<TerminalSearchHit>, String> {
    ::search::validate_query(query)?;
    let lim = ::search::limit(limit);
    if query.trim().is_empty() {
        return Ok(SearchPage::ready(Vec::new(), lim));
    }
    let scope = if agent_only {
        VisibilityScope::Agent
    } else {
        VisibilityScope::Owner
    };
    let mut page = backend
        .terminal_search(query, lim, scope)
        .await
        .map_err(|e| e.to_string())?;
    // Defense in depth: never let an unshared owner terminal slip through under Agent scope.
    if agent_only {
        page.hits.retain(|h| h.agent_visible);
    }
    // Strict cell exclusion (171 §12.1): never surface cell kernels in search results.
    page.hits.retain(|h| {
        !h.name
            .as_deref()
            .is_some_and(|n| n.starts_with(tools::jobs::CELL_PREFIX))
            && !h.command.ends_with(tools::jobs::CELL_COMMAND)
    });
    Ok(page)
}

impl Message<SearchTerminals> for Agents {
    type Reply = Result<SearchPage<TerminalSearchHit>, String>;

    async fn handle(
        &mut self,
        m: SearchTerminals,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let backend = backend_for(self.store.clone());
        search_terminals_with(backend.as_ref(), &m.query, m.limit, m.agent_only).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc_terminals::test_support::{FakeTerminalStore, sample_record};
    use crate::rpc_terminals::TerminalCommand;

    const ID_PRIV_OWNER: &str = "01JXYZ00000000000000000011";
    const ID_SHARED_OWNER: &str = "01JXYZ00000000000000000012";
    const ID_AGENT_PTY: &str = "01JXYZ00000000000000000013";

    #[tokio::test]
    async fn search_respects_owner_vs_agent_visibility_scope() {
        let store = FakeTerminalStore::new("eng-a");
        let sess = SessionId::new();

        let priv_owner = sample_record(
            ID_PRIV_OWNER,
            TerminalKind::OwnerPty,
            "eng-a",
            None,
            Some("main"),
            false,
            1000,
        );
        let shared_owner = sample_record(
            ID_SHARED_OWNER,
            TerminalKind::OwnerPty,
            "eng-a",
            None,
            Some("shared"),
            true,
            2000,
        );
        let agent_pty = sample_record(
            ID_AGENT_PTY,
            TerminalKind::AgentPty,
            "eng-a",
            Some(sess),
            Some("j1"),
            true,
            3000,
        );
        let cmd = TerminalCommand {
            id: "01JXYZ00000000000000000099".to_owned(),
            terminal_id: TerminalRecordId::parse(ID_AGENT_PTY).unwrap(),
            seq: 2,
            command_text: Some("cargo test needle".to_owned()),
            cwd: Some("/repo".to_owned()),
            exit_code: Some(0),
            started_ms: 3010,
            ended_ms: Some(3050),
            raw_start: 0,
            raw_end: Some(20),
            plain_start: 0,
            plain_end: Some(20),
            output_preview: "test result: needle ok".to_owned(),
        };

        store.insert(priv_owner, "secret needle in private owner shell", "", vec![], vec![]);
        store.insert(shared_owner, "needle in shared owner shell", "", vec![], vec![]);
        store.insert(agent_pty, "needle in agent pty", "", vec![cmd], vec![]);

        // Owner scope sees all 3 terminals.
        let owner_page = search_terminals_with(&store, "needle", None, false)
            .await
            .unwrap();
        let owner_ids: Vec<&str> = owner_page.hits.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(owner_ids, vec![ID_AGENT_PTY, ID_SHARED_OWNER, ID_PRIV_OWNER]);
        assert_eq!(owner_page.hits[0].command_seq, Some(2));
        assert_eq!(
            owner_page.hits[0].href,
            format!("theuth://terminals/{ID_AGENT_PTY}#cmd-2")
        );

        // Agent scope hides the private OwnerPty (`agent_visible = false`) and surfaces the shared one.
        let agent_page = search_terminals_with(&store, "needle", None, true)
            .await
            .unwrap();
        let agent_ids: Vec<&str> = agent_page.hits.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(agent_ids, vec![ID_AGENT_PTY, ID_SHARED_OWNER]);
        assert!(agent_page.hits.iter().all(|h| h.agent_visible));

        // Blank query returns empty ready page.
        let blank = search_terminals_with(&store, "   ", None, true)
            .await
            .unwrap();
        assert!(blank.hits.is_empty());
        assert_eq!(blank.state, search::PageState::Ready);
    }
}
