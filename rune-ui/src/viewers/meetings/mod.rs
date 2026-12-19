//! Meetings & Briefs (`/meetings`, `/meetings/$id`, `/meetings/new`, `/meetings/briefs`).
//!
//! Ports `crates/desktop/ui/src/components/meeting/*` and `components/briefs/*`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

pub mod actions;
pub mod bar;
pub mod brief_card;
pub mod brief_column;
pub mod brief_editor;
pub mod brief_search;
pub mod control_center;
pub mod detection_banner;
pub mod enroll_dialog;
pub mod event_switcher;
pub mod meeting_list;
pub mod project_chip;
pub mod review;
pub mod segment_menu;
pub mod start_form;
pub mod store;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use rune::{Cx, El, Key, KeyEvent, TextEdit, Tx};

use crate::app::{Route, State};
use crate::bg::wake_keys;
use crate::library::router::{LibraryRoute, ViewHost, parse_view_path};
use crate::wire;
use crate::wire::types::{
    Brief, CachedBrief, CaptureStatus, Degradation, Detection, EventRef, MeetingCalEvent,
    MeetingManifest, MeetingMeetingSettings, MeetingProfile, MeetingState, MeetingStatus,
    MeetingSummary, MeetingTranscript, MemoryMode, OracleDecision, Permissions, PostStage,
    ProcessInfo, Suggestion, Support, Template, Topic, Utterance,
};

/// Active `Upcoming` calendar prompt carried from `MeetingEvent::Upcoming`.
#[derive(Clone, Debug, PartialEq)]
pub struct UpcomingPrompt {
    pub event: EventRef,
    pub project: Option<String>,
    pub brief: Option<Vec<String>>,
}

/// Active `AppReleased` prompt carried from `MeetingEvent::AppReleased`.
#[derive(Clone, Debug, PartialEq)]
pub struct ReleasePrompt {
    pub meeting: String,
    pub app: ProcessInfo,
    pub released_for_s: u32,
}

/// Complete Meetings & Briefs state embedded on `State.viewers.meetings`.
///
/// All frozen `pub` fields from the seam contract are preserved verbatim.
pub struct MeetingsState {
    // --- Frozen seam fields ---
    pub list_loaded: bool,
    pub list_loading: bool,
    pub meetings: Vec<MeetingSummary>,
    pub briefs: Vec<Brief>,
    pub manifests: BTreeMap<String, MeetingManifest>,
    pub start_title: String,
    pub start_project: Option<String>,
    pub request_draft: String,
    pub brief_query: String,
    pub editing_brief_id: Option<String>,
    pub enroll_open: bool,

    // --- Live recording & detection store slice (`store/meeting.ts`) ---
    pub started: bool,
    pub status: Option<MeetingStatus>,
    pub live_state: MeetingState,
    pub active_meeting: Option<String>,
    pub active_session: Option<String>,
    pub elapsed_ms: u64,
    pub elapsed_at_ms: u64,
    pub last_tick_sec: u64,
    pub timer_armed: bool,
    pub mic_rms: f32,
    pub system_rms: f32,
    pub mic_muted: bool,
    pub degraded: Vec<Degradation>,
    pub capture: Option<CaptureStatus>,
    pub topics: Vec<Topic>,
    pub cursor: Option<String>,
    pub listening: bool,
    pub approval_waiting: bool,
    pub utterances: Vec<Utterance>,
    pub partial_mic: Option<Utterance>,
    pub partial_system: Option<Utterance>,
    pub post_stage: Option<PostStage>,
    pub post_pct: u8,
    pub activity: Option<String>,
    pub oracle_decisions: Vec<OracleDecision>,
    pub oracle_deciding: bool,
    pub detection: Option<Detection>,
    pub upcoming: Option<UpcomingPrompt>,
    pub release_prompt: Option<ReleasePrompt>,
    pub supported: Support,
    pub detection_busy: bool,
    pub detection_error: Option<String>,
    pub release_busy: bool,

    // --- Meetings index (`/meetings`) ---
    pub list_error: Option<String>,
    pub list_project_filter: String,
    pub list_search: TextEdit,
    pub list_delete_target: Option<String>,
    pub list_deleting: bool,
    pub list_context_menu: Option<String>,

    // --- Start form (`/meetings/new`) ---
    pub start_loaded: bool,
    pub start_title_edit: TextEdit,
    pub start_context_edit: TextEdit,
    pub start_process_pid: Option<u32>,
    pub start_event_id: Option<String>,
    pub start_model: Option<String>,
    pub start_effort: Option<String>,
    pub start_template: Option<String>,
    pub start_memory: Option<MemoryMode>,
    pub start_mic_enabled: bool,
    pub start_busy: bool,
    pub start_error: Option<String>,
    pub processes: Vec<ProcessInfo>,
    pub processes_loading: bool,
    pub permissions: Option<Permissions>,
    pub templates: Vec<Template>,
    pub settings: Option<MeetingMeetingSettings>,
    pub settings_loaded: bool,
    pub calendar_events: Vec<MeetingCalEvent>,
    pub calendar_loaded: bool,
    pub calendar_error: Option<String>,

    // --- Event switcher candidates cache ---
    pub switcher_candidates: Vec<MeetingCalEvent>,
    pub switcher_loading: bool,
    pub switcher_error: Option<String>,
    pub switcher_loaded_key: Option<String>,

    // --- Per-meeting detail caches (`/meetings/:id`) ---
    pub detail_loading: BTreeSet<String>,
    pub detail_errors: BTreeMap<String, String>,
    pub transcripts: BTreeMap<String, MeetingTranscript>,
    pub summaries: BTreeMap<String, String>,
    pub meeting_briefs: BTreeMap<String, Vec<Brief>>,
    pub live_logs: BTreeMap<String, Vec<Utterance>>,
    pub suggestions: BTreeMap<String, Vec<Suggestion>>,
    pub suggestions_loading: BTreeSet<String>,
    pub suggestions_dismissed: BTreeMap<String, BTreeSet<String>>,
    pub speakers: Vec<MeetingProfile>,
    pub speakers_loaded: bool,
    pub request_edit: TextEdit,
    pub request_busy: bool,
    pub briefs_panel_open: bool,
    pub briefs_panel_width: f32,
    pub note_panel_width: f32,
    pub center_top_ratio: f32,
    pub detail_delete_confirm: Option<String>,
    pub detail_rerun_confirm: Option<String>,
    pub detail_action_busy: Option<String>,
    pub inferred_chip_dismissed: BTreeSet<String>,
    pub project_chip_query: TextEdit,
    pub project_chip_creating: bool,
    pub drag_start_val: f32,

    // --- Review interaction state ---
    pub review_meeting: Option<String>,
    pub review_speaker_filter: Option<String>,
    pub review_search: TextEdit,
    pub review_selected: BTreeSet<u32>,
    pub review_anchor: Option<u32>,
    pub review_editing_seg: Option<u32>,
    pub review_edit_text: TextEdit,
    pub review_words_seg: Option<u32>,
    pub review_renaming_speaker: Option<String>,
    pub review_rename_text: TextEdit,
    pub review_enrolling_speaker: Option<String>,
    pub review_enroll_speaker_name: TextEdit,
    pub review_playing_seg: Option<u32>,
    pub review_playing_loading: Option<u32>,
    pub review_busy: bool,
    pub review_error: Option<String>,
    pub review_version: u64,

    // --- EnrollDialog modal state ---
    pub enroll_meeting_id: Option<String>,
    pub enroll_segments: Vec<u32>,
    pub enroll_speech_ms: u64,
    pub enroll_name: TextEdit,
    pub enroll_entity: TextEdit,
    pub enroll_busy: bool,
    pub enroll_error: Option<String>,
    pub enroll_conflict: Option<MeetingProfile>,

    // --- Briefs library & editor (`/meetings/briefs`) ---
    pub cached_briefs: Vec<CachedBrief>,
    pub cached_briefs_loaded: bool,
    pub cached_briefs_loading: bool,
    pub cached_briefs_error: Option<String>,
    pub brief_tags: Vec<String>,
    pub brief_tag_filter: Option<String>,
    pub brief_query_edit: TextEdit,
    pub brief_highlight_id: Option<String>,
    pub brief_editor_open: bool,
    pub brief_editor_title: TextEdit,
    pub brief_editor_bullets: TextEdit,
    pub brief_editor_aliases: TextEdit,
    pub brief_editor_tags: TextEdit,
    pub brief_editor_busy: bool,
    pub brief_editor_error: Option<String>,
}

impl Default for MeetingsState {
    fn default() -> Self {
        Self {
            list_loaded: false,
            list_loading: false,
            meetings: Vec::new(),
            briefs: Vec::new(),
            manifests: BTreeMap::new(),
            start_title: String::new(),
            start_project: None,
            request_draft: String::new(),
            brief_query: String::new(),
            editing_brief_id: None,
            enroll_open: false,

            started: false,
            status: None,
            live_state: MeetingState::Idle,
            active_meeting: None,
            active_session: None,
            elapsed_ms: 0,
            elapsed_at_ms: 0,
            last_tick_sec: 0,
            timer_armed: false,
            mic_rms: 0.0,
            system_rms: 0.0,
            mic_muted: false,
            degraded: Vec::new(),
            capture: None,
            topics: Vec::new(),
            cursor: None,
            listening: false,
            approval_waiting: false,
            utterances: Vec::new(),
            partial_mic: None,
            partial_system: None,
            post_stage: None,
            post_pct: 0,
            activity: None,
            oracle_decisions: Vec::new(),
            oracle_deciding: false,
            detection: None,
            upcoming: None,
            release_prompt: None,
            supported: Support::Full,
            detection_busy: false,
            detection_error: None,
            release_busy: false,

            list_error: None,
            list_project_filter: "__all__".to_owned(),
            list_search: TextEdit::default(),
            list_delete_target: None,
            list_deleting: false,
            list_context_menu: None,

            start_loaded: false,
            start_title_edit: TextEdit::default(),
            start_context_edit: TextEdit::default(),
            start_process_pid: None,
            start_event_id: None,
            start_model: None,
            start_effort: None,
            start_template: None,
            start_memory: None,
            start_mic_enabled: true,
            start_busy: false,
            start_error: None,
            processes: Vec::new(),
            processes_loading: false,
            permissions: None,
            templates: Vec::new(),
            settings: None,
            settings_loaded: false,
            calendar_events: Vec::new(),
            calendar_loaded: false,
            calendar_error: None,

            switcher_candidates: Vec::new(),
            switcher_loading: false,
            switcher_error: None,
            switcher_loaded_key: None,

            detail_loading: BTreeSet::new(),
            detail_errors: BTreeMap::new(),
            transcripts: BTreeMap::new(),
            summaries: BTreeMap::new(),
            meeting_briefs: BTreeMap::new(),
            live_logs: BTreeMap::new(),
            suggestions: BTreeMap::new(),
            suggestions_loading: BTreeSet::new(),
            suggestions_dismissed: BTreeMap::new(),
            speakers: Vec::new(),
            speakers_loaded: false,
            request_edit: TextEdit::default(),
            request_busy: false,
            briefs_panel_open: true,
            briefs_panel_width: 270.0,
            note_panel_width: 360.0,
            center_top_ratio: 0.55,
            detail_delete_confirm: None,
            detail_rerun_confirm: None,
            detail_action_busy: None,
            inferred_chip_dismissed: BTreeSet::new(),
            project_chip_query: TextEdit::default(),
            project_chip_creating: false,
            drag_start_val: 0.0,

            review_meeting: None,
            review_speaker_filter: None,
            review_search: TextEdit::default(),
            review_selected: BTreeSet::new(),
            review_anchor: None,
            review_editing_seg: None,
            review_edit_text: TextEdit::default(),
            review_words_seg: None,
            review_renaming_speaker: None,
            review_rename_text: TextEdit::default(),
            review_enrolling_speaker: None,
            review_enroll_speaker_name: TextEdit::default(),
            review_playing_seg: None,
            review_playing_loading: None,
            review_busy: false,
            review_error: None,
            review_version: 0,

            enroll_meeting_id: None,
            enroll_segments: Vec::new(),
            enroll_speech_ms: 0,
            enroll_name: TextEdit::default(),
            enroll_entity: TextEdit::default(),
            enroll_busy: false,
            enroll_error: None,
            enroll_conflict: None,

            cached_briefs: Vec::new(),
            cached_briefs_loaded: false,
            cached_briefs_loading: false,
            cached_briefs_error: None,
            brief_tags: Vec::new(),
            brief_tag_filter: None,
            brief_query_edit: TextEdit::default(),
            brief_highlight_id: None,
            brief_editor_open: false,
            brief_editor_title: TextEdit::default(),
            brief_editor_bullets: TextEdit::default(),
            brief_editor_aliases: TextEdit::default(),
            brief_editor_tags: TextEdit::default(),
            brief_editor_busy: false,
            brief_editor_error: None,
        }
    }
}

impl MeetingsState {
    /// Current recording clock in milliseconds, extrapolated while `Recording`.
    pub fn current_elapsed_ms(&self) -> u64 {
        if self.live_state == MeetingState::Recording && self.elapsed_at_ms > 0 {
            let now = store::wall_now_ms();
            self.elapsed_ms.saturating_add(now.saturating_sub(self.elapsed_at_ms))
        } else {
            self.elapsed_ms
        }
    }

    /// True when the given meeting is the live recording/paused/starting/stopping meeting.
    pub fn is_live_meeting(&self, meeting_id: &str) -> bool {
        self.active_meeting.as_deref() == Some(meeting_id)
            && matches!(
                self.live_state,
                MeetingState::Starting
                    | MeetingState::Recording
                    | MeetingState::Paused
                    | MeetingState::Stopping
            )
    }

    /// True while recording or paused (controls global bar visibility).
    pub fn has_live_bar(&self) -> bool {
        self.active_meeting.is_some()
            && matches!(
                self.live_state,
                MeetingState::Starting | MeetingState::Recording | MeetingState::Paused
            )
    }

    /// Bump virtual list version so `El::virtual_rows` refreshes when rows or selection change.
    pub fn bump_review(&mut self) {
        self.review_version = self.review_version.wrapping_add(1);
    }
}

/// Sync the 1-second `WakeKey::MEETING_TICK` timer with `live_state`.
///
/// Armed ONLY while `MeetingState::Recording`; cancelled immediately on pause/stop/idle.
pub fn sync_timer(s: &mut State, tx: &mut Tx) {
    let should_run = s.viewers.meetings.live_state == MeetingState::Recording;
    if should_run {
        if !s.viewers.meetings.timer_armed && !rune::is_headless() {
            s.viewers.meetings.timer_armed = true;
            s.viewers.meetings.last_tick_sec = s.viewers.meetings.current_elapsed_ms() / 1000;
            tx.wake_after_key(wake_keys::MEETING_TICK, Duration::from_secs(1));
        }
    } else if s.viewers.meetings.timer_armed {
        s.viewers.meetings.timer_armed = false;
        tx.cancel_wake(wake_keys::MEETING_TICK);
    }
}

/// Lifecycle startup hook (`viewers::start`). Hydrates live status + detection state.
pub fn start(s: &mut State) {
    if s.viewers.meetings.started {
        return;
    }
    s.viewers.meetings.started = true;
    store::fetch_status(s);
    store::fetch_detection(s);
}

/// Route-entry loader for `/meetings`, `/meetings/new`, and `/meetings/briefs`.
pub fn ensure_list_loaded(s: &mut State) {
    if !s.viewers.meetings.started {
        start(s);
    }
    if !s.viewers.meetings.list_loaded && !s.viewers.meetings.list_loading {
        store::fetch_list(s);
    }
    if !s.viewers.meetings.cached_briefs_loaded && !s.viewers.meetings.cached_briefs_loading {
        store::fetch_cached_briefs(s);
        store::fetch_brief_tags(s);
    }
    if matches!(&s.route, Route::View(p) if matches!(parse_view_path(p), LibraryRoute::MeetingNew)) {
        ensure_start_form_loaded(s);
    }
    if matches!(&s.route, Route::View(p) if matches!(parse_view_path(p), LibraryRoute::MeetingBriefs))
    {
        // Check `?highlight=<id>` query parameter when jumping from a cached brief link.
        if let Route::View(p) = &s.route {
            if let Some(hl) = extract_query_param(p, "highlight") {
                s.viewers.meetings.brief_highlight_id = Some(hl);
            }
        }
    }
}

/// Route-entry loader for `/meetings/new`.
pub fn ensure_start_form_loaded(s: &mut State) {
    if !s.viewers.meetings.start_loaded {
        s.viewers.meetings.start_loaded = true;
        store::fetch_processes(s);
        store::fetch_permissions(s);
        store::fetch_templates(s);
        store::fetch_settings(s);
        store::fetch_calendar_events_for_start(s);
    }
}

/// Route-entry loader for `/meetings/:id`.
pub fn ensure_loaded(s: &mut State, meeting_id: &str) {
    if !s.viewers.meetings.started {
        start(s);
    }
    if !s.viewers.meetings.speakers_loaded {
        store::fetch_speakers(s);
    }
    if s.viewers.meetings.review_meeting.as_deref() != Some(meeting_id) {
        s.viewers.meetings.review_meeting = Some(meeting_id.to_owned());
        s.viewers.meetings.review_selected.clear();
        s.viewers.meetings.review_anchor = None;
        s.viewers.meetings.review_editing_seg = None;
        s.viewers.meetings.review_words_seg = None;
        s.viewers.meetings.review_renaming_speaker = None;
        s.viewers.meetings.review_enrolling_speaker = None;
        s.viewers.meetings.review_speaker_filter = None;
        s.viewers.meetings.review_search.clear();
        s.viewers.meetings.review_error = None;
        store::stop_segment_audio(s);
        s.viewers.meetings.bump_review();
    }
    if let Some(session_id) = s
        .viewers
        .meetings
        .manifests
        .get(meeting_id)
        .map(|m| m.session.clone())
    {
        if !session_id.is_empty() {
            crate::session::ensure_loaded(s, &session_id);
        }
    } else if !s.viewers.meetings.detail_loading.contains(meeting_id) {
        store::fetch_meeting_bundle(s, meeting_id);
    }
}

/// Wire event handler (`viewers::on_event`).
pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    store::handle_event(s, ev, tx);
    sync_timer(s, tx);
}

/// Periodic timer hook (`viewers::poll`).
///
/// Re-arms `WakeKey::MEETING_TICK` strictly while `MeetingState::Recording`, and returns `true`
/// ONLY when the displayed elapsed second actually changed.
pub fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    if s.viewers.meetings.live_state != MeetingState::Recording {
        if s.viewers.meetings.timer_armed {
            s.viewers.meetings.timer_armed = false;
            tx.cancel_wake(wake_keys::MEETING_TICK);
        }
        return false;
    }
    let sec = s.viewers.meetings.current_elapsed_ms() / 1000;
    if !rune::is_headless() {
        s.viewers.meetings.timer_armed = true;
        tx.wake_after_key(wake_keys::MEETING_TICK, Duration::from_secs(1));
    }
    if sec != s.viewers.meetings.last_tick_sec {
        s.viewers.meetings.last_tick_sec = sec;
        true
    } else {
        false
    }
}

/// Keyboard shortcut handler (`viewers::on_key`).
pub fn on_key(s: &mut State, k: &KeyEvent, _tx: &mut Tx) -> bool {
    if k.key == Key::Escape {
        // Close any active inline review mode or local confirm dialog.
        let m = &mut s.viewers.meetings;
        if m.enroll_open {
            m.enroll_open = false;
            m.enroll_conflict = None;
            m.enroll_error = None;
            return true;
        }
        if m.brief_editor_open {
            m.brief_editor_open = false;
            m.editing_brief_id = None;
            m.brief_editor_error = None;
            return true;
        }
        if m.list_delete_target.is_some() {
            m.list_delete_target = None;
            return true;
        }
        if m.detail_delete_confirm.is_some() {
            m.detail_delete_confirm = None;
            return true;
        }
        if m.detail_rerun_confirm.is_some() {
            m.detail_rerun_confirm = None;
            return true;
        }
        if m.review_editing_seg.is_some() {
            m.review_editing_seg = None;
            m.bump_review();
            return true;
        }
        if m.review_renaming_speaker.is_some() {
            m.review_renaming_speaker = None;
            return true;
        }
        if m.review_enrolling_speaker.is_some() {
            m.review_enrolling_speaker = None;
            return true;
        }
        if m.review_words_seg.is_some() {
            m.review_words_seg = None;
            m.bump_review();
            return true;
        }
        if !m.review_selected.is_empty() {
            m.review_selected.clear();
            m.review_anchor = None;
            m.bump_review();
            return true;
        }
        if m.review_playing_seg.is_some() || m.review_playing_loading.is_some() {
            store::stop_segment_audio(s);
            return true;
        }
    }
    false
}

pub fn view_list(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    meeting_list::view(s, cx, host)
}

pub fn view_detail(s: &State, cx: &mut Cx<State>, meeting_id: &str, host: &ViewHost) -> El {
    control_center::view(s, cx, meeting_id, host)
}

pub fn view_new(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    start_form::view(s, cx, host)
}

pub fn view_briefs(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    brief_search::view(s, cx, host)
}

fn extract_query_param(path: &str, key: &str) -> Option<String> {
    let (_, query) = path.split_once('?')?;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        if k == key && !v.is_empty() {
            return Some(v.to_owned());
        }
    }
    None
}
