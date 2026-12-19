//! Composer metadata, model/effort picker, context ring & meter, approval shield, cost pill,
//! and Shake Context picker (`meta` lane).
//!
//! Ported from `crates/desktop/ui/src/components/chat/{ComposerMeta,ModelMenu,ModelPicker,
//! ModelCombobox,model-label,ContextMeter,CostPill,ContextPicker}.*`.

pub mod approvals_level;
pub mod composer_meta;
pub mod context_meter;
pub mod context_picker;
pub mod cost_pill;
pub mod model_combobox;
pub mod model_label;
pub mod model_menu;
pub mod model_picker;
pub mod model_search;
pub mod money;
pub mod shake;
pub mod subscription_limit;

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use rune::{TextEdit, Tx};

use crate::app::{Route, State};
use crate::wire::Event;
use crate::wire::methods;
use crate::wire::types::{
    AdvisorStatus, AgentContextTarget, AgentEndlessConfig, AgentEvent, AgentProviderInfo,
    AlwaysAskState, ApprovalsState, ConfigOption, ContextSnapshot, LogIndexStatus, LoginInfo,
    MemoryMode, ModelInfo, ObservedMeta, SessionCost, SessionKnowledgeHarvester, SessionMemory,
    UsageLimits,
};

pub use composer_meta::{
    CLEAR_CONFIRM_MS, COMPOSER_ICON, COMPOSER_ICON_BOX, COMPOSER_ICON_STROKE,
    PACE_BAR_HEIGHT_PX, PACE_BAR_WIDTH_PX, PACE_TICK_HEIGHT_PX, PACE_TICK_WIDTH_PX,
    ApprovalShieldViewProps, CompactPick, ContextAction, ContextButtonViewProps, MetaData,
    approval_shield, approval_shield_view, composer_meta, context_button, context_button_view,
    context_popover_body, context_ring, context_tone, format_log_index_state, format_tail,
    resolve_composer_meta, tail_tone, usage_pace_bar,
};
pub use context_meter::{
    ContextBand, ContextReading, EpochsContextReading, TailContextReading, band, context_meter,
    resolve_tail_marks, strip_log_hits, tail_reading,
};
pub use context_picker::{
    BUSY as CONTEXT_PICKER_BUSY, context_picker, open_context_picker,
};
pub use cost_pill::{
    COST_RULE, breakdown, cost_dialog, cost_pill, harness_tokens, k_tokens,
};
pub use model_combobox::{ModelComboboxProps, model_combobox, trigger_name};
pub use model_label::{
    LABEL_CHROME, LOCAL_TAG_WIDTH, ModelLabels, ModelStep, RESUME_ROOM, approx_text_width,
    model_labels, model_step, step_for_room,
};
pub use model_menu::{ComposerModelProps, composer_model};
pub use model_picker::{
    EffortProps, ModelPickerProps, OTHER, PickerMode, PickerView, Row, context_label,
    favorite_target, local_providers, local_tag, model_picker, quiet_model_trigger, stub_model,
    view_for, with_extra,
};
pub use shake::ShakeWord;

/// New-chat model/effort pick (148 R1): kept locally in the draft until first send creates the
/// session and navigation finishes; never mutates the engine's global defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DraftPick {
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// Active sub-view inside the `ComposerModel` popover (`ModelCommand`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModelMenuLevel {
    #[default]
    Model,
    Advisor,
    KnowledgeHarvester,
}

/// Interactive state of one `ModelPicker` instance (search field, drilled-in provider,
/// post-pick effort focus target, keyboard highlight index).
#[derive(Default)]
pub struct ModelPickerState {
    pub query: TextEdit,
    pub provider: Option<String>,
    /// Model id just picked that has effort levels: keeps the picker open and focuses its chips.
    pub chosen: Option<String>,
    /// Highlighted cmdk item index (0-based among selectable items, excluding lead rows).
    pub highlighted: usize,
}

impl ModelPickerState {
    pub fn reset(&mut self) {
        self.query.replace_text("");
        self.provider = None;
        self.chosen = None;
        self.highlighted = 0;
    }
}

/// Phase of the Shake Context modal (`ContextPicker.tsx`).
#[derive(Clone, Debug, Default)]
pub enum ContextPickerPhase {
    #[default]
    Closed,
    Loading,
    Pick {
        snap: ContextSnapshot,
        selected: BTreeSet<String>,
    },
    Review {
        snap: ContextSnapshot,
        selected: BTreeSet<String>,
    },
    Pending {
        snap: ContextSnapshot,
        selected: BTreeSet<String>,
    },
    Error {
        message: String,
        retry: bool,
    },
}

/// State of the Shake Context dialog (`ContextPicker.tsx`).
#[derive(Clone, Debug, Default)]
pub struct ContextPickerState {
    pub session: Option<String>,
    pub word: Option<ShakeWord>,
    pub targets: Option<Vec<AgentContextTarget>>,
    pub expected_revision: Option<String>,
    pub phase: ContextPickerPhase,
    pub open_categories: BTreeSet<String>,
    pub shown_per_group: HashMap<String, usize>,
    pub request_seq: u64,
}

impl ContextPickerState {
    pub fn is_open(&self) -> bool {
        !matches!(self.phase, ContextPickerPhase::Closed)
    }

    pub fn can_close(&self) -> bool {
        !matches!(self.phase, ContextPickerPhase::Pending { .. })
    }

    pub fn close(&mut self) {
        if self.can_close() {
            self.session = None;
            self.word = None;
            self.targets = None;
            self.expected_revision = None;
            self.phase = ContextPickerPhase::Closed;
            self.open_categories.clear();
            self.shown_per_group.clear();
        }
    }
}

/// Per-session cached metadata populated from RPCs and live events.
#[derive(Clone, Debug, Default)]
pub struct SessionMeta {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub agent: Option<String>,
    pub harness_model: Option<String>,
    pub watching: bool,
    pub memory_mode: Option<MemoryMode>,
    pub context_used: Option<u64>,
    pub context_estimated: bool,
    pub context_size: Option<u64>,
    pub prompt_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub running: bool,
    pub context_stale: bool,
    pub context_revision: Option<String>,
    pub observed: Option<ObservedMeta>,
    pub owner_label: Option<String>,
    pub owner_offline: bool,
    pub owner_old: bool,
    pub here: bool,
    pub cost: Option<SessionCost>,
    pub memory: Option<SessionMemory>,
    pub approvals: Option<ApprovalsState>,
    pub always_ask: Option<AlwaysAskState>,
    pub pending_approvals: Vec<String>,
    pub advisor: Option<AdvisorStatus>,
    pub knowledge_harvester: Option<SessionKnowledgeHarvester>,
    pub harness_options: Option<Vec<ConfigOption>>,
    pub harness_options_error: bool,
    pub pending_harness: HashMap<String, String>,
}

/// State owned by the `meta` lane, embedded on `crate::app::State` as `pub meta: MetaState`.
#[derive(Default)]
pub struct MetaState {
    // Engine-wide defaults and catalogs
    pub default_model: Option<String>,
    pub default_effort: Option<String>,
    pub favorite_models: Vec<String>,
    pub models: Vec<ModelInfo>,
    pub models_loading: bool,
    pub models_error: Option<String>,
    pub logins: Vec<LoginInfo>,
    pub providers: Vec<AgentProviderInfo>,
    pub usage_limits: Option<UsageLimits>,
    pub endless_settings: Option<AgentEndlessConfig>,
    pub log_index_status: Option<LogIndexStatus>,
    pub knowledge_harvester_default: Option<ModelInfo>,
    pub own_approvals: Option<ApprovalsState>,
    pub draft_approvals: Option<ApprovalsState>,
    pub draft_always_ask: Option<AlwaysAskState>,

    // New-chat draft settings (never flash back to default while send/navigate is in flight)
    pub draft_pick: DraftPick,
    pub draft_approvals_override: Option<bool>,
    pub draft_advisor: Option<(String, Option<String>)>,
    pub draft_knowledge_harvester: Option<(String, Option<String>)>,
    pub draft_harness: Option<String>,
    pub draft_engine: Option<String>,
    pub draft_private: bool,
    pub draft_opening: bool,
    pub harness_options_cache: HashMap<String, Vec<ConfigOption>>,

    // Session-scoped cache
    pub sessions: HashMap<String, SessionMeta>,

    // Open/ephemeral UI state
    pub model_menu_open: bool,
    pub model_menu_level: ModelMenuLevel,
    pub model_picker: ModelPickerState,
    pub combobox_open: Option<String>,
    pub combobox_pickers: HashMap<String, ModelPickerState>,
    pub context_menu_open: bool,
    pub context_compact_hint: Option<CompactPick>,
    pub context_clear_armed: bool,
    pub context_clear_armed_at_ms: Option<u64>,
    pub(crate) context_clear_wake_armed: bool,
    pub memory_panel_open: bool,
    pub shield_menu_open: bool,
    pub cost_dialog_open: bool,
    pub cost_harness_expanded: bool,
    pub context_picker: ContextPickerState,
    /// True while a voice note is recording so `composer_meta` keeps its 12 px height invisibly.
    pub voice_recording: bool,
    /// Last user-visible status or error notice raised by meta actions.
    pub last_notice: Option<String>,
}

impl MetaState {
    /// Contract seam (`CONTRACT.md`): the draft's explicit model selection (or `None` to use the
    /// engine default). Stays intact across `create_session`, `send_input`, and `navigate` until
    /// `spend_draft_pick()` is called after navigation completes.
    pub fn selected_model(&self) -> Option<String> {
        self.draft_pick.model.clone()
    }

    /// Contract seam (`CONTRACT.md`): the draft's explicit effort selection (or `None` to use
    /// the engine default).
    pub fn selected_effort(&self) -> Option<String> {
        self.draft_pick.effort.clone()
    }

    /// Effective model id displayed for `session` (`None` = new-chat draft).
    pub fn effective_model(&self, session: Option<&str>) -> Option<&str> {
        match session {
            Some(id) => self
                .sessions
                .get(id)
                .and_then(|sm| sm.model.as_deref())
                .or(self.default_model.as_deref()),
            None => self
                .draft_pick
                .model
                .as_deref()
                .or(self.default_model.as_deref()),
        }
    }

    /// Effective effort level displayed for `session` (`None` = new-chat draft).
    pub fn effective_effort(&self, session: Option<&str>) -> Option<&str> {
        match session {
            Some(id) => self.sessions.get(id).and_then(|sm| sm.effort.as_deref()),
            None => self
                .draft_pick
                .effort
                .as_deref()
                .or(self.default_effort.as_deref()),
        }
    }

    /// Clear the draft model/effort pick ONLY after navigation to the created session completes
    /// (`Composer.new-chat-model.test.ts`).
    pub fn spend_draft_pick(&mut self) {
        self.draft_pick = DraftPick::default();
        self.draft_approvals_override = None;
        self.draft_advisor = None;
        self.draft_knowledge_harvester = None;
        self.draft_opening = false;
    }

    /// Seed the newly created session's cache with the draft's chosen model and effort so the
    /// mounted chat route renders it immediately without flashing the engine default.
    pub fn seed_session_model(
        &mut self,
        session: String,
        model: Option<String>,
        effort: Option<String>,
    ) {
        let entry = self.sessions.entry(session).or_default();
        if let Some(m) = model.or_else(|| self.default_model.clone()) {
            entry.model = Some(m);
        }
        if effort.is_some() {
            entry.effort = effort;
        } else if entry.effort.is_none() {
            entry.effort = self.default_effort.clone();
        }
    }

    /// Sync new-chat target metadata (harness, target engine, private retention) when pickers change.
    pub fn sync_draft_target(
        &mut self,
        harness: Option<String>,
        engine: Option<String>,
        private: bool,
    ) {
        self.draft_harness = harness;
        self.draft_engine = engine;
        self.draft_private = private;
    }

    /// Current session id from the app's active route, or `None` on `Route::NewChat`.
    pub fn active_session(route: &Route) -> Option<&str> {
        match route {
            Route::NewChat | Route::View(_) => None,
            Route::Session(id) => Some(id.as_str()),
        }
    }

    /// Open the composer model picker (used by `/model`, `/effort`, and the `⋯` menu).
    pub fn open_model_menu(&mut self, advisor: bool) {
        self.model_menu_level = if advisor {
            ModelMenuLevel::Advisor
        } else {
            ModelMenuLevel::Model
        };
        self.model_picker.reset();
        self.model_menu_open = true;
    }

    /// Close the composer model picker and reset its transient level/search state.
    pub fn close_model_menu(&mut self) {
        self.model_menu_open = false;
        self.model_menu_level = ModelMenuLevel::Model;
        self.model_picker.reset();
    }

    /// Close the context popover and disarm the two-tap Clear button.
    pub fn close_context_menu(&mut self) {
        self.context_menu_open = false;
        self.context_compact_hint = None;
        self.context_clear_armed = false;
        self.context_clear_armed_at_ms = None;
    }

    /// Arm the two-tap Clear confirmation for `CLEAR_CONFIRM_MS`.
    pub fn arm_clear(&mut self) {
        self.context_clear_armed = true;
        self.context_clear_armed_at_ms = Some(money::now_ms());
    }

    /// Disarm the two-tap Clear confirmation.
    pub fn disarm_clear(&mut self) {
        self.context_clear_armed = false;
        self.context_clear_armed_at_ms = None;
    }

    /// Cheap content signature of all `MetaState` fields rendered inside `composer` when no
    /// meta popup/dialog is open.
    pub(crate) fn composer_sig(&self, session: Option<&str>) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        0xC039_4E7Au64.hash(&mut h);
        self.default_model.hash(&mut h);
        self.default_effort.hash(&mut h);
        self.models.len().hash(&mut h);
        self.models_loading.hash(&mut h);
        self.models_error.hash(&mut h);
        self.providers.len().hash(&mut h);
        self.logins.len().hash(&mut h);
        self.favorite_models.len().hash(&mut h);
        self.voice_recording.hash(&mut h);
        self.last_notice.hash(&mut h);
        self.draft_pick.model.hash(&mut h);
        self.draft_pick.effort.hash(&mut h);
        self.draft_approvals_override.hash(&mut h);
        self.draft_advisor.hash(&mut h);
        self.draft_knowledge_harvester.hash(&mut h);
        self.draft_harness.hash(&mut h);
        self.draft_engine.hash(&mut h);
        self.draft_private.hash(&mut h);
        self.draft_opening.hash(&mut h);
        self.harness_options_cache.len().hash(&mut h);
        self.endless_settings.is_some().hash(&mut h);
        self.log_index_status.is_some().hash(&mut h);
        if let Some(a) = &self.own_approvals {
            (a.global, a.session, a.pin).hash(&mut h);
        }
        if let Some(a) = &self.draft_approvals {
            (a.global, a.session, a.pin).hash(&mut h);
        }
        if let Some(ul) = &self.usage_limits {
            ul.generated_at_ms.hash(&mut h);
            ul.providers.len().hash(&mut h);
            ul.budgets.len().hash(&mut h);
            // Refresh pace/reset labels once per minute.
            (money::now_ms() / 60_000).hash(&mut h);
        }
        if let Some(sid) = session
            && let Some(sm) = self.sessions.get(sid)
        {
            true.hash(&mut h);
            sm.model.hash(&mut h);
            sm.effort.hash(&mut h);
            sm.agent.hash(&mut h);
            sm.harness_model.hash(&mut h);
            sm.watching.hash(&mut h);
            sm.memory_mode.hash(&mut h);
            sm.context_used.hash(&mut h);
            sm.context_estimated.hash(&mut h);
            sm.context_size.hash(&mut h);
            sm.prompt_tokens.hash(&mut h);
            sm.cached_tokens.hash(&mut h);
            sm.running.hash(&mut h);
            sm.context_stale.hash(&mut h);
            sm.context_revision.hash(&mut h);
            sm.owner_label.hash(&mut h);
            sm.owner_offline.hash(&mut h);
            sm.owner_old.hash(&mut h);
            sm.here.hash(&mut h);
            if let Some(c) = &sm.cost {
                (
                    c.direct.calls,
                    c.direct.dispatched,
                    c.direct.returned.len(),
                    c.direct.unavailable,
                    c.descendants.calls,
                    c.descendants.dispatched,
                    c.children.len(),
                    c.delta_suspected,
                    c.remote_meter_gaps,
                )
                    .hash(&mut h);
            }
            if let Some(mem) = &sm.memory {
                (
                    mem.drafts,
                    mem.backfill.is_some(),
                    mem.backlog.is_some(),
                )
                    .hash(&mut h);
            }
            if let Some(a) = &sm.approvals {
                (a.global, a.session, a.pin).hash(&mut h);
            }
            sm.pending_approvals.len().hash(&mut h);
            sm.advisor.is_some().hash(&mut h);
            sm.knowledge_harvester.is_some().hash(&mut h);
            sm.harness_options.as_ref().map(|v| v.len()).hash(&mut h);
            sm.harness_options_error.hash(&mut h);
            sm.pending_harness.len().hash(&mut h);
        }
        h.finish()
    }
}

/// Kick off initial RPC fetches once the app is ready (`CONTRACT.md` lane lifecycle hook).
pub fn start(s: &mut State) {
    s.meta.models_loading = true;
    s.meta.models_error = None;

    s.rpc.call::<methods::Info>((), |s, res, tx| {
        if let Ok(info) = res {
            s.meta.default_model = Some(info.default_model);
            s.meta.default_effort = info.default_effort;
            s.meta.favorite_models = info.favorite_models;
            s.meta.own_approvals = Some(ApprovalsState {
                global: info.approvals.global,
                session: info.approvals.session,
                pin: info.approvals.pin,
            });
            tx.instant();
        }
    });

    let engine = s.meta.draft_engine.clone();
    fetch_for_engine(s, engine);

    s.rpc.call::<methods::GetAlwaysAsk>((None,), |s, res, tx| {
        if let Ok(always_ask) = res {
            s.meta.draft_always_ask = Some(always_ask);
            tx.instant();
        }
    });

    s.rpc.call::<methods::KnowledgeHarvesterModel>((), |s, res, tx| {
        if let Ok(model) = res {
            s.meta.knowledge_harvester_default = model;
            tx.instant();
        }
    });

    s.rpc.call::<methods::ListLogins>((), |s, res, tx| {
        if let Ok(logins) = res {
            s.meta.logins = logins;
            tx.instant();
        }
    });

    s.rpc.call::<methods::ListProviders>((), |s, res, tx| {
        if let Ok(providers) = res {
            s.meta.providers = providers;
            tx.instant();
        }
    });

    s.rpc.call::<methods::UsageLimits>((), |s, res, tx| {
        if let Ok(limits) = res {
            s.meta.usage_limits = Some(limits);
            tx.instant();
        }
    });
}

/// Fetch model catalog and default approvals for the target engine (`None` = local engine).
pub fn fetch_for_engine(s: &mut State, engine: Option<String>) {
    s.meta.models_loading = true;
    s.meta.models_error = None;
    s.rpc.call::<methods::ListModels>((engine,), |s, res, tx| {
        s.meta.models_loading = false;
        match res {
            Ok(models) => {
                s.meta.models = models;
                s.meta.models_error = None;
            }
            Err(err) => {
                s.meta.models_error = Some(err.to_string());
            }
        }
        tx.instant();
    });

    s.rpc.call::<methods::GetApprovals>((None,), |s, res, tx| {
        if let Ok(approvals) = res {
            s.meta.draft_approvals = Some(approvals);
            tx.instant();
        }
    });
}

/// Fetch session-scoped metadata (cost, approvals, always-ask, advisor, harvester, memory, harness
/// options) when navigating to `Route::Session(session)`.
pub fn fetch_for_session(s: &mut State, session: String) {
    let sid = session.clone();
    s.rpc.call::<methods::SessionCost>((sid.clone(),), move |s, res, tx| {
        if let Ok(cost) = res {
            s.meta.sessions.entry(sid).or_default().cost = Some(cost);
            tx.instant();
        }
    });

    let sid = session.clone();
    s.rpc.call::<methods::GetApprovals>((Some(sid.clone()),), move |s, res, tx| {
        if let Ok(approvals) = res {
            s.meta.sessions.entry(sid).or_default().approvals = Some(approvals);
            tx.instant();
        }
    });

    let sid = session.clone();
    s.rpc.call::<methods::GetAlwaysAsk>((Some(sid.clone()),), move |s, res, tx| {
        if let Ok(always_ask) = res {
            s.meta.sessions.entry(sid).or_default().always_ask = Some(always_ask);
            tx.instant();
        }
    });

    let sid = session.clone();
    s.rpc.call::<methods::AdvisorStatus>((sid.clone(),), move |s, res, tx| {
        if let Ok(status) = res {
            s.meta.sessions.entry(sid).or_default().advisor = Some(status);
            tx.instant();
        }
    });

    let sid = session.clone();
    s.rpc.call::<methods::SessionKnowledgeHarvester>((sid.clone(),), move |s, res, tx| {
        if let Ok(kh) = res {
            s.meta.sessions.entry(sid).or_default().knowledge_harvester = Some(kh);
            tx.instant();
        }
    });

    let is_tail = s
        .meta
        .sessions
        .get(&session)
        .and_then(|sm| sm.memory_mode.as_ref())
        .is_some_and(|m| matches!(m, MemoryMode::Endless | MemoryMode::Log));
    if is_tail {
        let sid = session.clone();
        s.rpc.call::<methods::SessionMemory>((sid.clone(),), move |s, res, tx| {
            if let Ok(mem) = res {
                let needs_settings = mem.tail_high == 0;
                s.meta.sessions.entry(sid).or_default().memory = Some(mem);
                if needs_settings && s.meta.endless_settings.is_none() {
                    s.rpc.call::<methods::EndlessSettingsGet>((), |s, res, tx| {
                        if let Ok(cfg) = res {
                            s.meta.endless_settings = Some(cfg);
                            tx.instant();
                        }
                    });
                }
                tx.instant();
            }
        });
        if matches!(
            s.meta.sessions.get(&session).and_then(|sm| sm.memory_mode.as_ref()),
            Some(MemoryMode::Log)
        ) {
            s.rpc.call::<methods::LogIndexStatus>((), |s, res, tx| {
                if let Ok(status) = res {
                    s.meta.log_index_status = Some(status);
                    tx.instant();
                }
            });
        }
    }

    let is_acp = s
        .meta
        .sessions
        .get(&session)
        .is_some_and(|sm| model_search::is_harness_session(sm.agent.as_deref()) && !sm.watching);
    if is_acp {
        let sid = session.clone();
        s.rpc.call::<methods::HarnessOptions>((sid.clone(),), move |s, res, tx| {
            let entry = s.meta.sessions.entry(sid).or_default();
            match res {
                Ok(opts) => {
                    if let Some(agent) = entry.agent.clone() {
                        if !opts.is_empty() {
                            s.meta.harness_options_cache.insert(agent, opts.clone());
                        }
                    }
                    entry.harness_options = Some(opts);
                    entry.harness_options_error = false;
                }
                Err(_) => {
                    entry.harness_options_error = true;
                }
            }
            tx.instant();
        });
    }
}

/// Frame-start poll hook: disarms the two-tap Clear confirmation after `CLEAR_CONFIRM_MS`.
/// Returns `true` ONLY when visible state actually changed (zero work at rest).
pub fn poll(s: &mut State, now_ms: u64, tx: &mut Tx) -> bool {
    if let Some(armed_at) = s.meta.context_clear_armed_at_ms {
        let elapsed = now_ms.saturating_sub(armed_at);
        if elapsed >= CLEAR_CONFIRM_MS {
            s.meta.disarm_clear();
            s.meta.context_clear_wake_armed = false;
            tx.cancel_wake(crate::bg::wake_keys::COMPOSER_META_CLEAR);
            return true;
        }
        let remaining = CLEAR_CONFIRM_MS.saturating_sub(elapsed).max(1);
        s.meta.context_clear_wake_armed = true;
        tx.wake_after_key(
            crate::bg::wake_keys::COMPOSER_META_CLEAR,
            Duration::from_millis(remaining),
        );
    } else if s.meta.context_clear_wake_armed {
        s.meta.context_clear_wake_armed = false;
        tx.cancel_wake(crate::bg::wake_keys::COMPOSER_META_CLEAR);
    }
    false
}

/// Handle live subscription events (`CONTRACT.md` lane lifecycle hook).
///
/// Matches typed [`Event`] / [`AgentEvent`] variants directly with zero JSON re-serialization on
/// the UI thread.
pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    match ev {
        Event::ToolsApprovalsChanged(ac) => {
            match &ac.session {
                Some(session) => {
                    s.meta
                        .sessions
                        .entry(session.clone())
                        .or_default()
                        .approvals = Some(ac.state.clone());
                }
                None => {
                    s.meta.own_approvals = Some(ac.state.clone());
                    s.meta.draft_approvals = Some(ac.state.clone());
                }
            }
            tx.instant();
        }
        Event::AgentEvents(agent_ev) => match agent_ev {
            AgentEvent::DefaultModelChanged { model } => {
                s.meta.default_model = Some(model.clone());
                tx.instant();
            }
            AgentEvent::DefaultEffortChanged { effort } => {
                s.meta.default_effort = effort.clone();
                tx.instant();
            }
            AgentEvent::FavoriteModelsChanged { models } => {
                s.meta.favorite_models = models.clone();
                tx.instant();
            }
            AgentEvent::ModelChanged { session, model } => {
                s.meta.sessions.entry(session.clone()).or_default().model = Some(model.clone());
                tx.instant();
            }
            AgentEvent::EffortChanged { session, effort } => {
                s.meta.sessions.entry(session.clone()).or_default().effort = effort.clone();
                tx.instant();
            }
            AgentEvent::HarnessModelChanged { session, model } => {
                let sid = session.clone();
                s.meta
                    .sessions
                    .entry(sid.clone())
                    .or_default()
                    .harness_model = Some(model.clone());
                s.rpc
                    .call::<methods::HarnessOptions>((sid.clone(),), move |s, res, tx| {
                        if let Ok(opts) = res {
                            s.meta.sessions.entry(sid).or_default().harness_options = Some(opts);
                            tx.instant();
                        }
                    });
                tx.instant();
            }
            AgentEvent::AdvisorChanged { session, status } => {
                s.meta.sessions.entry(session.clone()).or_default().advisor =
                    Some(status.clone());
                tx.instant();
            }
            AgentEvent::ContextChanged {
                session, revision, ..
            } => {
                let entry = s.meta.sessions.entry(session.clone()).or_default();
                entry.context_stale = true;
                entry.context_revision = Some(revision.clone());
                tx.instant();
            }
            AgentEvent::TurnStarted { session, .. } => {
                s.meta.sessions.entry(session.clone()).or_default().running = true;
                tx.instant();
            }
            AgentEvent::TurnFinished { session, usage, .. } => {
                let sid = session.clone();
                let entry = s.meta.sessions.entry(sid.clone()).or_default();
                entry.running = false;
                entry.pending_harness.clear();
                let prompt = u64::from(usage.prompt);
                entry.prompt_tokens = Some(prompt);
                entry.context_used = Some(prompt);
                entry.context_estimated = false;
                entry.cached_tokens = Some(u64::from(usage.cached));
                let sid_cost = sid.clone();
                s.rpc
                    .call::<methods::SessionCost>((sid_cost.clone(),), move |s, res, tx| {
                        if let Ok(cost) = res {
                            s.meta.sessions.entry(sid_cost).or_default().cost = Some(cost);
                            tx.instant();
                        }
                    });
                let is_tail = entry
                    .memory_mode
                    .as_ref()
                    .is_some_and(|m| matches!(m, MemoryMode::Endless | MemoryMode::Log));
                if is_tail {
                    let sid_mem = sid.clone();
                    s.rpc
                        .call::<methods::SessionMemory>((sid_mem.clone(),), move |s, res, tx| {
                            if let Ok(mem) = res {
                                s.meta.sessions.entry(sid_mem).or_default().memory = Some(mem);
                                tx.instant();
                            }
                        });
                }
                tx.instant();
            }
            AgentEvent::Compacted { session, .. } => {
                let sid = session.clone();
                s.rpc
                    .call::<methods::SessionMemory>((sid.clone(),), move |s, res, tx| {
                        if let Ok(mem) = res {
                            s.meta.sessions.entry(sid).or_default().memory = Some(mem);
                            tx.instant();
                        }
                    });
            }
            _ => {}
        },
        _ => {}
    }
}
