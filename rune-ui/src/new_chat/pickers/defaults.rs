//! Pure default-resolution, formatting, capability and peer-sync helpers for new-chat pickers.
//!
//! Ports logic from:
//! - `lib/cross-space.ts` (`resolveDefaultProject`, `activeSpaceDefaultProject`)
//! - `lib/lens.ts` (`MAIN_ID`, `MAIN_LENS`, `Lens`, `lastProject`, `rememberProject`)
//! - `lib/memoryDefaults.ts` (`MEMORY_MODE_LABELS`, `DEFAULT_MEMORY_DEFAULTS`, `defaultsFromEndless`)
//! - `lib/peer-sync.ts` (`BOOTSTRAPPING_LABEL`, `BOOTSTRAPPING_HINT`, `isPeerBootstrapping`, `bootstrappingLabel`)
//! - `lib/sessionCaps.ts` (`isHarnessSession`, `sessionCaps`, `NativeOnlyAction`)
//! - `components/chat/ProjectPicker.tsx` (`mergeActiveProjectNames`)
//! - `components/profiles/format.ts` (`formatTokens`, `profileDisplayName`)
//! - `components/tasks/helpers.ts` (`age`)
//! - `components/chat/HarnessCards.tsx` (`tilde`)

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::wire::types::{
    AgentEndlessConfig, MemoryDefaults, MemoryMode, PeerSync, Project, Workspace,
};

/// Stable id of the built-in Main space (everything: all active projects + Unfiled).
pub const MAIN_ID: &str = "main";

/// Poll cadence and copy for peer bootstrap sync (`lib/peer-sync.ts`).
pub const PEER_SYNC_BOOTSTRAPPING_MS: u64 = 3_000;
pub const PEER_SYNC_IDLE_MS: u64 = 30_000;
pub const BOOTSTRAPPING_LABEL: &str = "Syncing mesh history…";
pub const BOOTSTRAPPING_HINT: &str = "Finishing initial sync — ready for chats once history lands";

/// A Space lens over the user's projects (`projects: None` means Main: everything).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lens {
    pub id: String,
    pub name: String,
    pub archived: bool,
    /// `None` for Main (everything); otherwise the sorted list of project labels in this space.
    pub projects: Option<Vec<String>>,
    pub color: Option<String>,
    pub icon: Option<String>,
}

impl Lens {
    /// Synthesized Main lens — always first, always active, never a server row.
    pub fn main_lens() -> Self {
        Self {
            id: MAIN_ID.to_string(),
            name: "Main".to_string(),
            archived: false,
            projects: None,
            color: None,
            icon: None,
        }
    }

    pub fn from_workspace(w: &Workspace) -> Self {
        if w.id == MAIN_ID {
            Self {
                id: MAIN_ID.to_string(),
                name: "Main".to_string(),
                archived: false,
                projects: None,
                color: w.color.clone(),
                icon: None,
            }
        } else {
            Self {
                id: w.id.clone(),
                name: w.name.clone(),
                archived: w.status == "archived",
                projects: Some(w.projects.clone()),
                color: w.color.clone(),
                icon: w.icon.clone(),
            }
        }
    }
}

/// Convert server `Workspace` rows into ordered `Lens`es: Main first, then active, then archived.
pub fn to_ordered_lenses(workspaces: &[Workspace]) -> Vec<Lens> {
    let main = workspaces
        .iter()
        .find(|w| w.id == MAIN_ID)
        .map(Lens::from_workspace)
        .unwrap_or_else(Lens::main_lens);
    let mut active = Vec::new();
    let mut archived = Vec::new();
    for w in workspaces {
        if w.id == MAIN_ID {
            continue;
        }
        let lens = Lens::from_workspace(w);
        if lens.archived {
            archived.push(lens);
        } else {
            active.push(lens);
        }
    }
    let mut out = Vec::with_capacity(1 + active.len() + archived.len());
    out.push(main);
    out.extend(active);
    out.extend(archived);
    out
}

/// Resolve the default project for a newly created item in `lens` (`lib/cross-space.ts`):
/// - Explicit `host_project` (if non-empty and not archived) always wins.
/// - Main (`projects == None`) -> `None` (Unfiled).
/// - Non-Main Space -> `last_project` if present in `lens.projects` and not archived,
///   else the first non-archived project in `lens.projects`, else `None`.
pub fn resolve_default_project(
    lens: &Lens,
    host_project: Option<&str>,
    last_project: Option<&str>,
    archived_projects: &BTreeSet<String>,
) -> Option<String> {
    let is_archived = |p: &str| archived_projects.contains(p);
    if let Some(host) = host_project.map(str::trim).filter(|s| !s.is_empty()) {
        if !is_archived(host) {
            return Some(host.to_string());
        }
    }
    if lens.id == MAIN_ID {
        return None;
    }
    let Some(projects) = &lens.projects else {
        return None;
    };
    let active_projects: Vec<&str> = projects
        .iter()
        .map(String::as_str)
        .filter(|p| !is_archived(p))
        .collect();
    if active_projects.is_empty() {
        return None;
    }
    if let Some(last) = last_project.map(str::trim).filter(|s| !s.is_empty()) {
        if active_projects.contains(&last) {
            return Some(last.to_string());
        }
    }
    active_projects.first().map(|s| (*s).to_string())
}

/// Resolve the default project from the active space lens and device-local `last_project_by_lens`.
pub fn active_space_default_project(
    lenses: &[Lens],
    active_lens_id: &str,
    last_project_by_lens: &BTreeMap<String, Option<String>>,
    host_project: Option<&str>,
    archived_projects: &BTreeSet<String>,
) -> Option<String> {
    let fallback = Lens::main_lens();
    let active = lenses
        .iter()
        .find(|l| l.id == active_lens_id)
        .or_else(|| lenses.first())
        .unwrap_or(&fallback);
    let last = last_project_by_lens
        .get(&active.id)
        .and_then(|v| v.as_deref());
    resolve_default_project(active, host_project, last, archived_projects)
}

/// Merge active project rows with extra labels while excluding archived project names so pickers
/// never resurrect them (`mergeActiveProjectNames` in `ProjectPicker.tsx`).
pub fn merge_active_project_names(
    project_rows: &[Project],
    extra_labels: &[Option<String>],
) -> Vec<String> {
    let mut archived = BTreeSet::new();
    let mut names = BTreeSet::new();
    for p in project_rows {
        if p.status == "archived" {
            archived.insert(p.name.as_str());
        } else {
            names.insert(p.name.clone());
        }
    }
    for raw in extra_labels {
        if let Some(label) = raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !archived.contains(label) {
                names.insert(label.to_string());
            }
        }
    }
    names.into_iter().collect()
}

/// Set of archived project names from `projects_list`.
pub fn archived_project_names(project_rows: &[Project]) -> BTreeSet<String> {
    project_rows
        .iter()
        .filter(|p| p.status == "archived")
        .map(|p| p.name.clone())
        .collect()
}

/// All 3 context modes in UI display order (`MEMORY_MODES` in `ModePicker.tsx`).
pub const MEMORY_MODES: [MemoryMode; 3] = [MemoryMode::Epochs, MemoryMode::Endless, MemoryMode::Log];

/// Exact one-word UI label for every context mode (`MEMORY_MODE_LABELS`).
pub fn memory_mode_label(mode: MemoryMode) -> &'static str {
    match mode {
        MemoryMode::Epochs => "Epochs",
        MemoryMode::Endless => "Fractal",
        MemoryMode::Log => "Log",
    }
}

/// One-line mode summary shared by `ModeInfo` and `ModePicker`'s default tooltips (`MEMORY_MODE_SUMMARIES`).
pub fn memory_mode_summary(mode: MemoryMode) -> &'static str {
    match mode {
        MemoryMode::Epochs => "Classic context windows, folded into a summary when full.",
        MemoryMode::Endless => "Older turns summarised into a zoomable tree.",
        MemoryMode::Log => "Older turns kept verbatim in a searchable local log.",
    }
}

/// Engine defaults when neither `agent.memory_default` nor legacy `agent.endless.default_*` is set.
pub fn default_memory_defaults() -> MemoryDefaults {
    MemoryDefaults {
        chat: MemoryMode::Epochs,
        desk: MemoryMode::Endless,
        meeting: MemoryMode::Epochs,
        subagent: None,
    }
}

/// Map legacy `agent.endless.default_*` booleans into 3-way `MemoryDefaults` (`defaultsFromEndless`).
pub fn defaults_from_endless(cfg: &AgentEndlessConfig) -> MemoryDefaults {
    MemoryDefaults {
        chat: if cfg.default_chat {
            MemoryMode::Endless
        } else {
            MemoryMode::Epochs
        },
        desk: if cfg.default_desk {
            MemoryMode::Endless
        } else {
            MemoryMode::Epochs
        },
        meeting: if cfg.default_meeting {
            MemoryMode::Endless
        } else {
            MemoryMode::Epochs
        },
        subagent: None,
    }
}

/// Actions refused on external ACP harness sessions (`lib/sessionCaps.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeOnlyAction {
    Undo,
    Redo,
    Regenerate,
    EditTurn,
    Compact,
    Clear,
    Fork,
    ContextItems,
    RemoveContext,
    Advisor,
    SessionMemory,
    Budget,
    Toolset,
    PinTitle,
    Talk,
    Harvest,
    PrivateRetention,
    CellPromote,
    Share,
}

/// Whether `agent` names an external ACP harness (a non-empty string after trimming).
pub fn is_harness_session(agent: Option<&str>) -> bool {
    agent.is_some_and(|s| !s.trim().is_empty())
}

/// Standard tooltip / refusal copy for a native-only control on an external harness session.
pub fn not_available_reason(agent: &str) -> String {
    format!("not available for {} sessions", agent.trim())
}

/// Capability view for a session's `agent` (`sessionCaps` in `lib/sessionCaps.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionCaps {
    pub harness: Option<String>,
    pub native: bool,
    pub reason: Option<String>,
}

impl SessionCaps {
    pub fn can(&self, _action: NativeOnlyAction) -> bool {
        self.native
    }

    pub fn why(&self, _action: NativeOnlyAction) -> Option<&str> {
        self.reason.as_deref()
    }
}

pub fn session_caps(agent: Option<&str>) -> SessionCaps {
    let harness = agent
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let native = harness.is_none();
    let reason = harness.as_deref().map(not_available_reason);
    SessionCaps {
        harness,
        native,
        reason,
    }
}

/// Whether `sync` describes a peer still applying its initial bootstrap snapshot (`isPeerBootstrapping`).
pub fn is_peer_bootstrapping(sync: Option<&PeerSync>) -> bool {
    let Some(sync) = sync else { return false };
    if sync.held {
        return false;
    }
    if sync.head == 0 {
        return false;
    }
    sync.acked.is_none() || sync.acked == Some(0)
}

/// Concise user-facing label for a bootstrapping peer (`bootstrappingLabel`).
pub fn bootstrapping_label(_sync: Option<&PeerSync>) -> &'static str {
    BOOTSTRAPPING_LABEL
}

/// Index `sessions_sync()` rows by mesh peer id (`peerSyncById`).
pub fn peer_sync_by_id(rows: &[PeerSync]) -> BTreeMap<&str, &PeerSync> {
    rows.iter().map(|r| (r.peer.as_str(), r)).collect()
}

/// `3s` / `12m` / `5h` / `3d` since `ms` (`age` in `components/tasks/helpers.ts`).
pub fn age(ms: u64, now_ms: u64) -> String {
    let diff_ms = now_ms.saturating_sub(ms);
    let s = ((diff_ms as f64) / 1000.0).round().max(0.0) as u64;
    if s < 60 {
        return format!("{s}s");
    }
    let m = ((s as f64) / 60.0).round() as u64;
    if m < 60 {
        return format!("{m}m");
    }
    let h = ((m as f64) / 60.0).round() as u64;
    if h < 48 {
        return format!("{h}h");
    }
    let d = ((h as f64) / 24.0).round() as u64;
    format!("{d}d")
}

/// `/home/sky/x` and `/Users/sky/x` as `~/x` (`tilde` in `HarnessCards.tsx`).
pub fn tilde(path: &str) -> String {
    for prefix in ["/Users/", "/home/"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            if let Some(slash) = rest.find('/') {
                return format!("~{}", &rest[slash..]);
            }
            if !rest.is_empty() {
                return "~".to_string();
            }
        }
    }
    path.to_string()
}

/// Format an engine-measured token count (`formatTokens` in `components/profiles/format.ts`):
/// `14200` -> `14.2k tok`, `842` -> `842 tok`, `1200000` -> `1.2M tok`.
pub fn format_tokens(n: u64) -> String {
    if n < 1_000 {
        return format!("{n} tok");
    }
    if n < 1_000_000 {
        let scaled = ((n as f64 / 1_000.0) * 10.0).round() / 10.0;
        if scaled >= 1_000.0 {
            let m = scaled.round() / 1_000.0;
            return format!("{}M tok", fmt_clean_float(m));
        }
        return format!("{}k tok", fmt_clean_float(scaled));
    }
    let scaled = ((n as f64 / 1_000_000.0) * 10.0).round() / 10.0;
    format!("{}M tok", fmt_clean_float(scaled))
}

fn fmt_clean_float(v: f64) -> String {
    if (v - v.round()).abs() < 1e-6 {
        format!("{}", v.round() as u64)
    } else {
        format!("{v:.1}")
    }
}

/// Human-readable display name for a profile slug (`profileDisplayName` in `components/profiles/format.ts`):
/// `coding` -> `Coding`, `docs-and-slides` -> `Docs and slides`, `3d-modeling` -> `3D modeling`.
pub fn profile_display_name(name: &str) -> String {
    let words: String = name
        .chars()
        .map(|c| if c == '_' || c == '-' { ' ' } else { c })
        .collect();
    // Collapse runs of whitespace like JS `.replace(/[_-]+/g, ' ').trim()`.
    let collapsed = words.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return name.to_string();
    }
    // Handle leading `<digits><single ascii letter>` word boundary (e.g. `3d modeling` -> `3D modeling`).
    let mut chars: Vec<char> = collapsed.chars().collect();
    let mut i = 0;
    while i < chars.len() && chars[i].is_ascii_digit() {
        i += 1;
    }
    if i > 0
        && i < chars.len()
        && chars[i].is_ascii_alphabetic()
        && (i + 1 == chars.len() || !chars[i + 1].is_ascii_alphanumeric())
    {
        chars[i] = chars[i].to_ascii_uppercase();
    } else if let Some(first) = chars.first_mut() {
        *first = first.to_ascii_uppercase();
    }
    chars.into_iter().collect()
}

/// Current unix epoch in milliseconds (used by `machine_rows` for offline age).
pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

static VIEW_SEQ: AtomicU64 = AtomicU64::new(1);

/// Mint a process-local, memory-only private view id (mirrors `VIEW` in `lib/private.ts`,
/// never persisted to disk).
pub fn mint_view_id() -> String {
    let seq = VIEW_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = now_epoch_ms();
    let pid = std::process::id();
    format!("view-{pid:08x}-{ts:012x}-{seq:04x}")
}
