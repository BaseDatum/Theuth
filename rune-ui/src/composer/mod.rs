//! Composer lane (`rune-ui/src/composer/`).
//!
//! Ports `Composer.tsx`, `VoiceHold.tsx`, `composer-icons.ts`, `StopButton.tsx`,
//! `StopHoldMenu.tsx`, `SendGestureButton.tsx`, `QueuedChips.tsx`, and their helpers
//! (`composer-state.ts`, `drafts.ts`, `outbox.ts`, `pastes.ts`, `remote-start.ts`,
//! `send-parked.ts`, `stop-gesture.ts`, `hold.ts`, `send-gesture.ts`).
//!
//! Submodules `attach` and `slash` are owned by the `attach` lane (`CONTRACT.md`).

pub mod add_menu;
pub mod attach;
pub mod composer;
pub mod composer_icons;
pub mod composer_state;
pub mod drafts;
pub mod outbox;
pub mod pastes;
pub mod queued_chips;
pub mod remote_start;
pub mod send;
pub mod send_button;
pub mod slash;
pub mod stop_button;
pub mod voice_hold;

pub use composer::{composer, placeholder_for};

use std::collections::HashSet;
use std::time::Duration;

use rune::{TextEdit, Tx};

use crate::app::{Route, State};
use crate::composer::add_menu::AddMenuStep;
use crate::composer::drafts::{DraftStore, NEW_CHAT_DRAFT_KEY, QueuedInputItem};
use crate::composer::outbox::Outbox;
use crate::composer::remote_start::RemoteStartStore;
use crate::composer::send::drain_outbox;
use crate::composer::send_button::{SendGestureState, Tail};
use crate::composer::stop_button::{HoldPhase, StopAct, StopGestureState, StopVerb};
use crate::composer::voice_hold::VoiceHoldState;
use crate::rpc::ConnState;
use crate::wire::Event;
use crate::wire::types::{AgentEvent, CancelScope};

/// Mode in which `composer(s, cx, mode)` renders (`CONTRACT.md`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposerMode {
    NewChat,
    Session(String),
}

impl ComposerMode {
    pub fn draft_key(&self) -> &str {
        match self {
            Self::NewChat => NEW_CHAT_DRAFT_KEY,
            Self::Session(id) => id.as_str(),
        }
    }

    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::NewChat => None,
            Self::Session(id) => Some(id.as_str()),
        }
    }
}

/// Complete state owned by the `composer` lane, stored on `crate::app::State::composer`.
pub struct ComposerState {
    /// Active multi-line composer text editor (shared with `attach` and `slash` lanes).
    pub editor: TextEdit,
    /// In-memory draft store (text, pastes, unsent client ids, parked skills, prompt suffixes, reuse).
    pub drafts: DraftStore,
    /// Offline send queue held while disconnected (70 SEND-NEVER-LOSES).
    pub outbox: Outbox,
    /// Remote-session startup tracker (`Starting on <machine>…`).
    pub remote_start: RemoteStartStore,
    /// Whether the composer should claim focus on mount / after send (`lib/composer-focus.ts`).
    pub auto_focus: bool,
    /// External read-only lock (e.g. watching another owner's session).
    pub read_only: bool,
    /// True while a send / create_session RPC is in flight.
    pub busy: bool,
    /// Sessions currently executing a turn (tracked from `AgentEvent::TurnStarted` / `TurnFinished`).
    pub running_sessions: HashSet<String>,
    /// Number of running child/descendant agents for the active session (for Stop hold label).
    pub descendants: usize,
    /// Whether the active session exports skills/A2A (changes running placeholder copy).
    pub has_exports: bool,
    /// Display name of the remote machine owning the active session, if any.
    pub remote_runs_on: Option<String>,
    /// Optional refusal reason why the active session cannot fork a parallel stream.
    pub stream_refusal: Option<String>,
    /// Queued and held steers for the active session (`QueuedChips`).
    pub queued: Vec<QueuedInputItem>,
    /// True while a queue release/discard/withdraw RPC is in flight.
    pub queue_busy: bool,
    /// Last queue operation error shown under `QueuedChips`.
    pub queue_error: Option<String>,
    /// Inline status or error notice banner above the composer.
    pub status_notice: Option<String>,
    /// `+` Add popover open flag and current sub-step.
    pub add_menu_open: bool,
    pub add_menu_step: AddMenuStep,
    /// Stop button hold-to-stop-all gesture state (`lib/hold.ts`).
    pub stop_hold: HoldPhase,
    /// Suppresses the trailing click after a hold gesture completes on Stop.
    pub stop_swallow_press: bool,
    /// Keyboard Esc hold / triple-tap state (`lib/stop-gesture.ts`).
    pub stop_gesture: StopGestureState,
    /// Stop button chevron popover (`Stop & hold queued`) open state.
    pub stop_hold_menu_open: bool,
    /// Send button press-and-hold / drag-up-to-fork gesture state (`lib/send-gesture.ts`).
    pub send_gesture: SendGestureState,
    /// Suppresses the trailing click after a Send hold gesture completes.
    pub send_swallow_press: bool,
    /// Right-click / long-press send context menu open state.
    pub send_context_menu_open: bool,
    /// Previous tail state for `hands_off` arrive transition.
    pub prev_tail: Option<Tail>,
    /// Monotonic counter incremented on every submit (drives send animation pulse).
    pub send_pulse: u64,
    /// Clock deadline (`s`) while the 1.4 s `SendMark` send animation plays.
    pub send_playing_until: Option<f64>,
    /// Visual-only state for VoiceHold, MicButton, Talk controls, and Dictation bar.
    pub voice: VoiceHoldState,
    /// Whether mic/talk buttons are shown on the toolbar (true on desktop matching Tauri).
    pub can_dictate: bool,
    /// Last observed connection state for outbox reconnect drain.
    last_conn: Option<ConnState>,
    /// Whether `COMPOSER_STOP_HOLD` keyed wake is currently armed.
    pub(crate) stop_hold_wake_armed: bool,
    /// Whether `COMPOSER_SEND_ANIM` keyed wake is currently armed.
    pub(crate) send_anim_wake_armed: bool,
}

impl Default for ComposerState {
    fn default() -> Self {
        Self {
            editor: TextEdit::default(),
            drafts: DraftStore::default(),
            outbox: Outbox::default(),
            remote_start: RemoteStartStore::default(),
            auto_focus: true,
            read_only: false,
            busy: false,
            running_sessions: HashSet::new(),
            descendants: 0,
            has_exports: false,
            remote_runs_on: None,
            stream_refusal: None,
            queued: Vec::new(),
            queue_busy: false,
            queue_error: None,
            status_notice: None,
            add_menu_open: false,
            add_menu_step: AddMenuStep::Root,
            stop_hold: HoldPhase::Idle,
            stop_swallow_press: false,
            stop_gesture: StopGestureState::default(),
            stop_hold_menu_open: false,
            send_gesture: SendGestureState::default(),
            send_swallow_press: false,
            send_context_menu_open: false,
            prev_tail: None,
            send_pulse: 0,
            send_playing_until: None,
            voice: VoiceHoldState::default(),
            can_dictate: true,
            last_conn: None,
            stop_hold_wake_armed: false,
            send_anim_wake_armed: false,
        }
    }
}

impl ComposerState {
    /// True when the active session (if any) currently has a turn in flight.
    pub fn is_running(&self) -> bool {
        !self.running_sessions.is_empty()
    }

    /// True when `session` is still waiting for its initial remote-start ack (`remote_start.rs`).
    pub fn is_starting(&self, session: Option<&str>, now: f64) -> bool {
        session.is_some_and(|sid| self.remote_start.starting_machine(sid, now).is_some())
    }

    /// True when the composer has non-whitespace text or any held attachment.
    pub fn is_filled(&self, attach: &attach::AttachState) -> bool {
        !self.editor.text.trim().is_empty() || attach.has_held()
    }

    /// Count of non-held live steers queued on the active session.
    pub fn live_steers_count(&self) -> usize {
        self.queued.iter().filter(|q| !q.held).count()
    }

    /// Replace the editor and draft text for `draft_key` and place the caret at the end.
    pub fn clear_editor_to(&mut self, draft_key: &str, text: &str) {
        self.drafts.set_text(draft_key, text.to_string());
        self.editor.replace_text(text);
        self.editor.set_caret(text.len());
    }

    /// Insert an optimistic queued chip (deduplicating by id).
    pub fn push_optimistic_queued(&mut self, item: QueuedInputItem) {
        if !self.queued.iter().any(|q| q.id == item.id) {
            self.queued.push(item);
        }
    }

    /// Remove a queued chip by id.
    pub fn remove_queued(&mut self, id: &str) {
        self.queued.retain(|q| q.id != id);
    }

    /// Swap the active draft into `self.editor` when switching routes (NewChat <-> Session).
    pub fn load_draft_for(&mut self, draft_key: &str) {
        let text = self.drafts.get(draft_key).text;
        let len = text.len();
        self.editor.replace_text(text);
        self.editor.set_caret(len);
    }
}

/// Lane lifecycle hook (`CONTRACT.md`): called once after frame 1 from `app::start_lanes`.
pub fn start(s: &mut State) {
    s.composer.last_conn = Some(s.conn);
    s.composer.outbox.sync_conn(s.conn);
}

/// Lane lifecycle hook (`CONTRACT.md`): handle live `subscribe_events` notifications.
pub fn on_event(s: &mut State, ev: &Event, tx: &mut Tx) {
    let active_sid = match &s.route {
        Route::Session(id) => Some(id.as_str()),
        Route::NewChat | Route::View(_) => None,
    };

    match ev {
        Event::AgentEvents(agent_ev) => match agent_ev {
            AgentEvent::TurnStarted { session, .. } => {
                s.composer.running_sessions.insert(session.clone());
                s.composer.remote_start.forget(session);
                tx.instant();
            }
            AgentEvent::TurnFinished { session, .. } => {
                s.composer.running_sessions.remove(session);
                s.composer.stop_gesture.reset();
                s.composer.stop_hold = HoldPhase::Idle;
                s.composer.stop_hold_menu_open = false;
                if s.composer.stop_hold_wake_armed {
                    s.composer.stop_hold_wake_armed = false;
                    tx.cancel_wake(crate::bg::wake_keys::COMPOSER_STOP_HOLD);
                }
                tx.instant();
            }
            AgentEvent::InputQueued {
                session,
                id,
                text,
                defer,
                ..
            } => {
                if active_sid == Some(session.as_str()) {
                    s.composer.push_optimistic_queued(QueuedInputItem {
                        id: id.clone(),
                        text: text.clone(),
                        defer: *defer,
                        held: false,
                        files: Vec::new(),
                    });
                    tx.instant();
                }
            }
            AgentEvent::InputInjected { session, id, .. }
            | AgentEvent::InputWithdrawn { session, id } => {
                if active_sid == Some(session.as_str()) {
                    s.composer.remove_queued(id);
                    tx.instant();
                }
            }
            AgentEvent::QueueHeld { session, ids } => {
                if active_sid == Some(session.as_str()) {
                    for q in &mut s.composer.queued {
                        if ids.iter().any(|id| id == &q.id) {
                            q.held = true;
                        }
                    }
                    tx.instant();
                }
            }
            AgentEvent::QueueReleased { session, ids } => {
                if active_sid == Some(session.as_str()) {
                    for q in &mut s.composer.queued {
                        if ids.iter().any(|id| id == &q.id) {
                            q.held = false;
                        }
                    }
                    tx.instant();
                }
            }
            _ => {}
        },
        Event::SessionsyncFollowState(fs) => {
            if fs.live {
                s.composer.remote_start.forget(&fs.session);
                tx.instant();
            }
        }
        _ => {}
    }
}

/// Frame-start poll hook (call from `app::poll`): advances Esc-hold progress ring, 1.4 s send
/// animation expiry, voice-hold visual timers, remote-start expiry, and offline outbox drain on
/// reconnect. Returns `true` ONLY when visible state actually changed.
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    // 1. Outbox reconnect drain when connection transitions to Open.
    if s.composer.last_conn != Some(s.conn) {
        s.composer.last_conn = Some(s.conn);
        if s.composer.outbox.sync_conn(s.conn) {
            drain_outbox(s, tx);
            changed = true;
        }
    }

    // 2. Keyboard Esc-hold progress ring (`0.7 s` hold triggers `StopVerb::Tree`).
    if s.composer.stop_gesture.is_held() {
        let prev_ring = s.composer.stop_gesture.ring;
        let verb = s.composer.stop_gesture.step(StopAct::Tick { t: now });
        if (s.composer.stop_gesture.ring - prev_ring).abs() > 0.005 {
            changed = true;
        }
        if let Some(v) = verb {
            changed = true;
            s.composer.stop_hold_wake_armed = false;
            tx.cancel_wake(crate::bg::wake_keys::COMPOSER_STOP_HOLD);
            if let Route::Session(sid) = s.route.clone() {
                let scope = match v {
                    StopVerb::Root => CancelScope::Root,
                    StopVerb::Tree => CancelScope::Tree,
                };
                send::cancel_session(
                    s,
                    sid,
                    scope,
                    crate::wire::types::CancelReason::Stop,
                    false,
                    tx,
                );
            }
        } else if s.composer.stop_gesture.is_held() {
            s.composer.stop_hold_wake_armed = true;
            tx.wake_after_key(
                crate::bg::wake_keys::COMPOSER_STOP_HOLD,
                Duration::from_millis(50),
            );
        } else {
            s.composer.stop_hold_wake_armed = false;
            tx.cancel_wake(crate::bg::wake_keys::COMPOSER_STOP_HOLD);
        }
    } else if s.composer.stop_hold_wake_armed {
        s.composer.stop_hold_wake_armed = false;
        tx.cancel_wake(crate::bg::wake_keys::COMPOSER_STOP_HOLD);
    }

    // 3. 1.4 s SendMark send-animation expiry.
    if let Some(until) = s.composer.send_playing_until {
        if now >= until {
            s.composer.send_playing_until = None;
            s.composer.send_anim_wake_armed = false;
            tx.cancel_wake(crate::bg::wake_keys::COMPOSER_SEND_ANIM);
            changed = true;
        } else {
            s.composer.send_anim_wake_armed = true;
            tx.wake_after_key(
                crate::bg::wake_keys::COMPOSER_SEND_ANIM,
                Duration::from_secs_f64((until - now).max(0.05)),
            );
        }
    } else if s.composer.send_anim_wake_armed {
        s.composer.send_anim_wake_armed = false;
        tx.cancel_wake(crate::bg::wake_keys::COMPOSER_SEND_ANIM);
    }

    // 4. Voice-hold visual timer / cancel auto-reset.
    let voice_recording = s.composer.voice.stage != voice_hold::VoiceStage::Idle;
    if s.meta.voice_recording != voice_recording {
        s.meta.voice_recording = voice_recording;
        changed = true;
    }
    if s.composer.voice.poll(now, tx) {
        changed = true;
    }

    // 5. Remote-start 30 s expiry sweep.
    if s.composer.remote_start.prune_expired(now) {
        changed = true;
    }

    changed
}
