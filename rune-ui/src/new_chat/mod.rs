//! New-chat route (`rune-ui/src/new_chat/`).
//!
//! Owns `NewChatState`, initial RPC queries (`start`), event refresh hook (`on_event`),
//! `new_chat_pane`, `header`, `eclipse_mark`, `link_banner`, `harness_cards`, and sub-components
//! rendered by the new-chat route. The `pickers` submodule is owned by the `pickers` lane.

pub mod eclipse_mark;
pub mod harness_cards;
pub mod header;
pub mod header_menu;
pub mod link_banner;
pub mod new_chat_pane;
pub mod node_update_banner;
pub mod pickers;
pub mod search_trigger;
pub mod session_menu;
pub mod sidebar_toggle;
pub mod unavailable;

pub use eclipse_mark::{eclipse_mark, mark};
pub use harness_cards::tilde;
pub use header::header;
pub use link_banner::{LinkFailure, LinkFailureAction, LinkFailureKind, failure_text, link_banner};
pub use new_chat_pane::new_chat_pane;
pub use node_update_banner::{NodeUpdateBannerState, NodeUpdateKind, NodeUpdateStep};

use crate::app::State;
use crate::wire::Event;
use crate::wire::methods;
use crate::wire::types::{
    AgentEndlessConfig, ApprovalsState, CommunicationState, MemoryDefaults, MemoryMode, MeshStatus,
    ModelInfo, PeerSync,
};

/// State owned by the `new-chat` lane, stored on `crate::app::State::new_chat`.
pub struct NewChatState {
    // RPC query caches (`start` + `refresh_*`).
    pub endless_settings: Option<AgentEndlessConfig>,
    pub endless_settings_loaded: bool,
    pub memory_defaults: Option<MemoryDefaults>,
    pub title_model: Option<ModelInfo>,
    pub mesh: Option<MeshStatus>,
    pub peer_sync: Vec<PeerSync>,
    pub approvals: Option<ApprovalsState>,
    pub communication: Option<CommunicationState>,
    pub pending_approvals_count: usize,

    // Engine capability flags (default `true` for modern engines; can be toggled from discovery).
    pub private_supported: bool,
    pub endless_supported: bool,
    pub log_supported: bool,
    pub search_supported: bool,
    pub session_menu_supported: bool,
    pub approvals_supported: bool,

    // Draft / private retention UI state (`NewChatPane.tsx` `CreateOptions`).
    pub private_session: bool,
    pub private_acknowledged: bool,
    pub opening: bool,

    // Draft overrides edited via the header `⋯` `SessionMenu` (`useDrafts().settings`).
    pub draft_approvals: Option<bool>,
    pub draft_communication: Option<bool>,

    // Header chrome / sidebar corner state (mirrors `useSidebar()` & `isPopout()`).
    pub sidebar_open: bool,
    pub sidebar_rail: bool,
    pub is_popout: bool,
    pub can_popout: bool,
    pub header_menu_open: bool,
    pub session_menu_open: bool,
    pub session_menu_approvals_sub_open: bool,

    // Link / update banner state (`LinkBanner`).
    pub link_failure: Option<LinkFailure>,
    pub node_update: Option<NodeUpdateBannerState>,

    // Optional notice for unported secondary surfaces (search, popout, sheets).
    pub status_notice: Option<String>,
}

impl Default for NewChatState {
    fn default() -> Self {
        Self {
            endless_settings: None,
            endless_settings_loaded: false,
            memory_defaults: None,
            title_model: None,
            mesh: None,
            peer_sync: Vec::new(),
            approvals: None,
            communication: None,
            pending_approvals_count: 0,
            private_supported: true,
            endless_supported: true,
            log_supported: true,
            search_supported: true,
            session_menu_supported: true,
            approvals_supported: true,
            private_session: false,
            private_acknowledged: false,
            opening: false,
            draft_approvals: None,
            draft_communication: None,
            sidebar_open: false,
            sidebar_rail: false,
            is_popout: false,
            can_popout: true,
            header_menu_open: false,
            session_menu_open: false,
            session_menu_approvals_sub_open: false,
            link_failure: None,
            node_update: None,
            status_notice: None,
        }
    }
}

pub(crate) fn copy_memory_mode(m: &MemoryMode) -> MemoryMode {
    match m {
        MemoryMode::Epochs => MemoryMode::Epochs,
        MemoryMode::Endless => MemoryMode::Endless,
        MemoryMode::Log => MemoryMode::Log,
    }
}

impl NewChatState {
    /// Default context mode for a new chat (`NewChatPane.tsx` line 1206):
    /// `memoryDefaults.chat ?? (endlessSupported && endlessSettings.default_chat ? Endless : Epochs)`.
    pub fn default_memory_mode(&self) -> MemoryMode {
        if let Some(defaults) = &self.memory_defaults {
            return copy_memory_mode(&defaults.chat);
        }
        if self.endless_supported
            && self
                .endless_settings
                .as_ref()
                .is_some_and(|cfg| cfg.default_chat)
        {
            MemoryMode::Endless
        } else {
            MemoryMode::Epochs
        }
    }

    /// Compactor label chain (`useCompactorLabel` in `lib/endless.ts`):
    /// `endless_settings.model` if set, else `"Same as title model · <id>"` if set, else
    /// `"Same as the session"`.
    pub fn compactor_label(&self) -> String {
        if let Some(model) = self
            .endless_settings
            .as_ref()
            .and_then(|c| c.model.as_deref())
            .filter(|m| !m.is_empty())
        {
            return model.to_owned();
        }
        match &self.title_model {
            Some(m) => format!("Same as title model · {}", m.id),
            None => "Same as the session".to_owned(),
        }
    }

    /// Whether a peer is still applying its initial bootstrap snapshot of our session log
    /// (`isPeerBootstrapping` in `lib/peer-sync.ts`).
    pub fn is_peer_bootstrapping(sync: &PeerSync) -> bool {
        if sync.held || sync.head == 0 {
            return false;
        }
        sync.acked.is_none_or(|a| a == 0)
    }

    /// Inline waiting note when the draft's target machine is still applying its initial mesh
    /// snapshot (`syncingTargetNote` in `NewChatPane.tsx`).
    pub fn syncing_target_note(&self, target_engine: Option<&str>, priv_mode: bool) -> Option<String> {
        if priv_mode {
            return None;
        }
        let engine_id = target_engine.filter(|id| !id.is_empty())?;
        let mesh = self.mesh.as_ref()?;
        let peer = mesh
            .peers
            .iter()
            .find(|p| p.id == engine_id && p.id != mesh.self_id && p.reachable)?;
        let sync = self.peer_sync.iter().find(|row| row.peer == peer.id)?;
        if !Self::is_peer_bootstrapping(sync) {
            return None;
        }
        let name = if peer.name.is_empty() {
            &peer.id[..peer.id.len().min(8)]
        } else {
            peer.name.as_str()
        };
        Some(format!(
            "Waiting for {name} to finish syncing mesh history…"
        ))
    }

    /// Display label for the draft Approvals submenu row in `SessionMenu`.
    pub fn effective_approvals_label(&self) -> &'static str {
        match self.draft_approvals {
            Some(true) => "On",
            Some(false) => "Off",
            None => match &self.approvals {
                Some(a) if a.global => "Default (On)",
                Some(_) => "Default (Off)",
                None => "Loading…",
            },
        }
    }

    /// Effective agent-messaging toggle for a draft (`draft_communication` override else global).
    pub fn effective_communication(&self) -> Option<bool> {
        self.draft_communication
            .or_else(|| self.communication.as_ref().map(|c| c.effective))
    }
}

/// Fetch `endless_settings_get()` (`queryKeys.endlessSettings`).
pub fn refresh_endless_settings(s: &mut State) {
    s.rpc.call::<methods::EndlessSettingsGet>((), |s, res, _tx| {
        s.new_chat.endless_settings_loaded = true;
        if let Ok(cfg) = res {
            s.new_chat.endless_settings = Some(cfg);
        }
    });
}

/// Fetch `memory_defaults_get()` (`memoryDefaultsQueryKeys.defaults`).
pub fn refresh_memory_defaults(s: &mut State) {
    s.rpc.call::<methods::MemoryDefaultsGet>((), |s, res, _tx| {
        if let Ok(defaults) = res {
            s.new_chat.memory_defaults = Some(defaults);
        }
    });
}

/// Fetch `title_model()` (`queryKeys.titleModel`, used for `compactor_label`).
pub fn refresh_title_model(s: &mut State) {
    s.rpc.call::<methods::TitleModel>((), |s, res, _tx| {
        if let Ok(model) = res {
            s.new_chat.title_model = model;
        }
    });
}

/// Fetch `mesh_status()` (`keys.mesh`) and `sessions_sync()` (`peerSyncQueryKey`).
pub fn refresh_mesh(s: &mut State) {
    s.rpc.call::<methods::MeshStatus>((), |s, res, _tx| {
        if let Ok(mesh) = res {
            s.new_chat.mesh = Some(mesh);
        }
    });
    s.rpc.call::<methods::SessionsSync>((), |s, res, _tx| {
        if let Ok(rows) = res {
            s.new_chat.peer_sync = rows;
        }
    });
}

/// Fetch `get_approvals(None)` for the new-chat draft `SessionMenu`.
pub fn refresh_approvals(s: &mut State) {
    s.rpc
        .call::<methods::GetApprovals>((None,), |s, res, _tx| {
            if let Ok(approvals) = res {
                s.new_chat.approvals = Some(approvals);
            }
        });
}

/// Fetch `get_communication(None)` for the new-chat draft `SessionMenu`.
pub fn refresh_communication(s: &mut State) {
    s.rpc
        .call::<methods::GetCommunication>((None,), |s, res, _tx| {
            if let Ok(comm) = res {
                s.new_chat.communication = Some(comm);
            }
        });
}

/// Kick off initial RPC queries for the new-chat route (called once from `on_ready`).
pub fn start(s: &mut State) {
    refresh_endless_settings(s);
    refresh_memory_defaults(s);
    refresh_title_model(s);
    refresh_mesh(s);
    refresh_approvals(s);
    refresh_communication(s);
}

/// Handle subscribed engine events (wired from `crate::app::on_event`).
/// Mirrors the `useInvalidateOn` subscriptions in `crates/desktop/ui/src/lib/rpc.ts` relevant
/// to the new-chat route.
pub fn on_event(s: &mut State, ev: &Event, _tx: &mut rune::Tx) {
    match ev {
        Event::MeshEvents(_) => refresh_mesh(s),
        Event::ToolsApprovalsChanged(_) => refresh_approvals(s),
        Event::ToolsApprovalRequested(_) => {
            s.new_chat.pending_approvals_count =
                s.new_chat.pending_approvals_count.saturating_add(1);
        }
        Event::ToolsApprovalResolved(_) => {
            s.new_chat.pending_approvals_count =
                s.new_chat.pending_approvals_count.saturating_sub(1);
        }
        Event::AgentCommunication(_) | Event::A2aChanged(_) => refresh_communication(s),
        Event::AgentLogin(_) => refresh_title_model(s),
        _ => {}
    }
}
