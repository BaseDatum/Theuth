//! Deck domain types, refresh interval presets, deep-link anchor types, and
//! runtime control availability derivation.
//!
//! Port of `crates/desktop/ui/src/components/decks/types.ts`.
//! Re-exports canonical wire types from `crate::wire::types` without duplicating
//! frozen seam definitions.

#![allow(dead_code)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

// Re-export wire deck types so sibling modules can import them cleanly from `deck::types`.
pub use crate::wire::types::{
    ArticleStatus, ArticleStatusBadge, BindStatus, DeckChanged, DeckDetail, DeckDocSnapshot,
    DeckFocus, DeckInvokeLimits, DeckMeshStatus, DeckMoveHomeResult, DeckPin, DeckRenderAnswer,
    DeckRenderId, DeckRenderRequested, DeckRenderResolved, DeckRenderSectionAnswer,
    DeckRenderSectionInput, DeckRuntimeEvent, DeckRuntimeStatus, DeckScriptRef, DeckSection,
    DeckSnapshot, DeckSourceEvent, DeckSourceStatus, DeckSummary, DeckTrustAuditEvent,
    DeckTrustState, DecksDeclaredAction, DecksDeclaredActionInput, DecksRuntimeState,
    DecksTriggerSpec, DecksTriggerSpecInput, ElementBindEntry, FpDeckHeader, FpEditionHeader,
    FpFeedInfo, FpItemCitation, FpItemSource, FpStoryHistoryEntry, FpStoryItem,
    FrontpageGetResult, FrontpageSearchResult, FrontpageSearchRow, IngestSourceAck, IngestStatus,
    InteractErrorCode, InteractResponse, LastErrorInfo, LiveFrame, MetricSample, MetricValue,
    PendingApproval, RecordBriefInput, RecordSentenceInput, RecordStoryInput, RuntimeControlOp,
    RuntimeSummary, RuntimeSummaryState, ScriptCheckResult, ScriptMode, ScriptRevision,
    ScriptStatus, ScriptTypeError, SectionBindReport, SectionKind, SectionRevision,
    SourceEventKind, SourceHealthState, TriggerOp, TriggerResetMode,
};

/// Frozen cadence enum used by the interval picker and deck refresh scheduler.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DeckRefreshInterval {
    #[default]
    Manual,
    Every1m,
    Every5m,
    Every15m,
    Every1h,
    Daily,
}

impl DeckRefreshInterval {
    pub const ALL: &'static [DeckRefreshInterval] = &[
        DeckRefreshInterval::Manual,
        DeckRefreshInterval::Every1m,
        DeckRefreshInterval::Every5m,
        DeckRefreshInterval::Every15m,
        DeckRefreshInterval::Every1h,
        DeckRefreshInterval::Daily,
    ];

    /// Interval duration in seconds, or `None` for manual refresh.
    pub const fn secs(self) -> Option<u64> {
        match self {
            Self::Manual => None,
            Self::Every1m => Some(60),
            Self::Every5m => Some(300),
            Self::Every15m => Some(900),
            Self::Every1h => Some(3_600),
            Self::Daily => Some(86_400),
        }
    }

    /// Map an arbitrary schedule interval (seconds) to the nearest preset.
    pub fn from_secs(secs: Option<u64>) -> Self {
        match secs {
            None | Some(0) => Self::Manual,
            Some(s) if s <= 90 => Self::Every1m,
            Some(s) if s <= 600 => Self::Every5m,
            Some(s) if s <= 1_800 => Self::Every15m,
            Some(s) if s <= 21_600 => Self::Every1h,
            Some(_) => Self::Daily,
        }
    }

    /// Human-readable cadence label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::Every1m => "Every 1m",
            Self::Every5m => "Every 5m",
            Self::Every15m => "Every 15m",
            Self::Every1h => "Every 1h",
            Self::Daily => "Daily",
        }
    }

    /// Short compact badge label.
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::Every1m => "1m",
            Self::Every5m => "5m",
            Self::Every15m => "15m",
            Self::Every1h => "1h",
            Self::Daily => "1d",
        }
    }
}

/// Monotonic ordering cursor `(run_epoch, seq)` for Deck live frames and snapshots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeckStreamOrder {
    pub run_epoch: u64,
    pub seq: u64,
}

impl DeckStreamOrder {
    pub const fn new(run_epoch: u64, seq: u64) -> Self {
        Self { run_epoch, seq }
    }
}

/// Availability flags for Deck runtime transport controls (`Start`, `Pause`, `Resume`,
/// `Stop`, `Run once`, schedule editing), derived from `DeckRuntimeStatus` and script state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeckControlAvailability {
    pub can_start: bool,
    pub can_pause: bool,
    pub can_resume: bool,
    pub can_stop: bool,
    pub can_run_once: bool,
    pub can_edit_schedule: bool,
    pub disabled_reason: Option<String>,
}

/// Derive which runtime transport buttons should be enabled (`types.ts`).
pub fn derive_deck_control_availability(
    runtime: Option<&DeckRuntimeStatus>,
    has_approved_script: bool,
    busy: bool,
) -> DeckControlAvailability {
    if !has_approved_script {
        return DeckControlAvailability {
            disabled_reason: Some("Approve a script revision before running this Deck.".into()),
            ..Default::default()
        };
    }

    if let Some(rt) = runtime
        && let Some(mesh) = rt.mesh.as_ref()
        && !mesh.is_home
    {
        return DeckControlAvailability {
            disabled_reason: Some(format!(
                "Deck executes on home engine {}. Move home to control it locally.",
                mesh.home_engine_id
            )),
            ..Default::default()
        };
    }

    if busy {
        return DeckControlAvailability {
            disabled_reason: Some("Runtime control request in progress…".into()),
            ..Default::default()
        };
    }

    let state = runtime.map(|r| r.state).unwrap_or(DecksRuntimeState::Stopped);
    match state {
        DecksRuntimeState::Stopped | DecksRuntimeState::Error => DeckControlAvailability {
            can_start: true,
            can_pause: false,
            can_resume: false,
            can_stop: false,
            can_run_once: true,
            can_edit_schedule: true,
            disabled_reason: None,
        },
        DecksRuntimeState::Starting => DeckControlAvailability {
            can_start: false,
            can_pause: false,
            can_resume: false,
            can_stop: true,
            can_run_once: false,
            can_edit_schedule: false,
            disabled_reason: Some("Starting…".into()),
        },
        DecksRuntimeState::Streaming => DeckControlAvailability {
            can_start: false,
            can_pause: true,
            can_resume: false,
            can_stop: true,
            can_run_once: true,
            can_edit_schedule: true,
            disabled_reason: None,
        },
        DecksRuntimeState::ScheduledIdle => DeckControlAvailability {
            can_start: false,
            can_pause: true,
            can_resume: false,
            can_stop: true,
            can_run_once: true,
            can_edit_schedule: true,
            disabled_reason: None,
        },
        DecksRuntimeState::Paused => DeckControlAvailability {
            can_start: false,
            can_pause: false,
            can_resume: true,
            can_stop: true,
            can_run_once: true,
            can_edit_schedule: true,
            disabled_reason: None,
        },
        DecksRuntimeState::WaitingApproval => DeckControlAvailability {
            can_start: false,
            can_pause: false,
            can_resume: false,
            can_stop: true,
            can_run_once: false,
            can_edit_schedule: false,
            disabled_reason: Some("Waiting for tool approval.".into()),
        },
    }
}

/// Captured retry metadata when a `deck_interact` call fails with a retryable error
/// (e.g. `busy`, `timed_out`, or transient transport disconnect).
#[derive(Clone, Debug, PartialEq)]
pub struct DeckRetryRequest {
    pub action: String,
    pub args: Value,
    pub request_id: String,
    pub expected_rev: Option<u64>,
    pub timeout_ms: Option<u64>,
    pub error: String,
    pub error_code: Option<InteractErrorCode>,
}

/// Last interactive action outcome shown to the caller (private to caller).
#[derive(Clone, Debug, PartialEq)]
pub struct DeckLastActionResult {
    pub action: String,
    pub request_id: String,
    pub ok: bool,
    pub cached: bool,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub error_code: Option<InteractErrorCode>,
    pub run_epoch: u64,
    pub script_rev: u64,
    pub received_at_ms: i64,
}

/// Complete read-only view of an open Deck's live runtime state (combining
/// frozen `DeckLiveEntry` fields with the sidecar runtime store in `store.rs`).
#[derive(Clone, Debug, Default)]
pub struct DeckLiveSnapshot {
    pub deck_id: String,
    pub has_synced: bool,
    pub data_version: u64,
    pub runtime: Option<DeckRuntimeStatus>,
    pub live_frame: Option<LiveFrame>,
    pub last_snapshot: Option<DeckSnapshot>,
    pub section_frames: BTreeMap<String, LiveFrame>,
    pub section_snapshots: BTreeMap<String, DeckSnapshot>,
    pub pending_approval: Option<PendingApproval>,
    pub last_result: Option<DeckLastActionResult>,
    pub retry_request: Option<DeckRetryRequest>,
    pub action_busy: bool,
    pub control_busy: bool,
    pub subscription_error: Option<String>,
    pub subscription_closed: Option<String>,
    pub pinned_snapshot: Option<DeckSnapshot>,
    pub pinned_snapshot_loading: bool,
    pub snapshots_list: Vec<DeckSnapshot>,
    pub snapshots_loading: bool,
    pub script_check_result: Option<ScriptCheckResult>,
    pub script_check_busy: bool,
    pub section_history: BTreeMap<String, Vec<SectionRevision>>,
    pub refresh_interval_secs: Option<u64>,
    pub next_refresh_at_ms: Option<i64>,
    pub mesh_status: Option<DeckMeshStatus>,
    pub last_frame_at: Option<String>,
}

/// Deep-link sub-route anchor inside a Deck (`/decks/$id/...` or `/frontpage/...`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DeckAnchor {
    /// Story detail view (`/decks/$id/story/st-xxxx` or `/frontpage/story/st-xxxx`).
    Story(String),
    /// Edition view (`/decks/$id/edition/12` or `/frontpage/edition/12`).
    Edition(u64),
    /// Source item view (`/decks/$id/item/it-xxxx` or `/frontpage/item/it-xxxx`).
    Item(String),
    /// Focus a specific section (`/decks/$id/section/s1`).
    Section(String),
    /// Open Deck / Front Page settings panel (`/frontpage/settings` or `/decks/$id/settings`).
    Settings,
}

/// Parsed `theuth://` or internal route Front Page deep link (`lib/deep-links.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedFrontpageLink {
    pub deck_id: Option<String>,
    pub anchor: DeckAnchor,
    /// Canonical `frontpage_get` ref string when applicable (e.g. `story:st-...`, `item:it-...`, `edition:42`).
    pub ref_id: Option<String>,
}

/// Structured reference payload for attaching a Front Page story, item, or edition
/// to a chat composer (`lib/attach.ts:frontpageRef`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontpageAttachInput {
    pub ref_id: String,
    pub title: String,
    pub meta: String,
}

/// Options for proposing a new Deck script revision (`deck_script_propose`).
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptProposeParams {
    pub code: String,
    pub declared_actions: Vec<DecksDeclaredActionInput>,
    pub mode: ScriptMode,
    pub interval_secs: Option<u64>,
    pub schedule_cron: Option<String>,
    pub change_summary: Option<String>,
    pub triggers: Option<Vec<DecksTriggerSpecInput>>,
}

/// Options for patching an existing Deck section (`deck_section_patch`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SectionPatchParams {
    pub expected_rev: Option<u64>,
    pub title: Option<String>,
    pub content: Option<String>,
    pub col_span: Option<u32>,
    pub data_key: Option<String>,
    pub summary: Option<String>,
    pub clear_data_key: Option<bool>,
    pub height: Option<u32>,
    pub clear_height: Option<bool>,
}

/// Options for adding a new Deck section (`deck_section_add`).
#[derive(Clone, Debug, PartialEq)]
pub struct SectionAddParams {
    pub kind: SectionKind,
    pub title: String,
    pub content: String,
    pub col_span: Option<u32>,
    pub data_key: Option<String>,
    pub position: Option<u64>,
    pub height: Option<u32>,
}

/// Options for pinning/unpinning a Deck in the sidebar (`deck_pin_set`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeckPinSetParams {
    pub pinned: bool,
    pub icon: Option<String>,
    pub label: Option<String>,
    pub color: Option<String>,
    pub order: Option<i64>,
}
