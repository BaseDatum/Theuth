//! Unified Library source registry trait & normalized row model.
//!
//! Ports `crates/desktop/ui/src/components/library/librarySources.ts` and
//! `crates/desktop/ui/src/components/library/requirements.ts`.
//!
//! INVARIANT: Secrets NEVER appear in `LibraryItemType`, the registry, type chips, counts,
//! omnibox tokens, or suggestions. Secrets live exclusively on `/secrets` & `/vault`.
//!
//! Owned by lane `library-core`.

use std::collections::BTreeSet;

use rune::{Color, Tx};

use crate::app::State;
use crate::panes::{DragPayload, DropEdge, TileKind};
use crate::theme::Tok;

/// Explicitly rejected type and sub-type names — secrets stay strictly isolated on `/secrets`.
const FORBIDDEN_TYPES: &[&str] = &["secret", "secrets"];

/// Capability requirements mirrored from `crates/desktop/ui/src/components/library/requirements.ts`.
pub mod requirements {
    pub const SKILLS_METHODS: &[&str] = &[
        "add_skill",
        "list_skills",
        "load_session",
        "load_skill",
        "remove_skill",
    ];
    pub const SKILLS_TOPICS: &[&str] = &["agent.events@1"];

    pub const SECRETS_METHODS: &[&str] = &[
        "delete_secret",
        "list_secrets",
        "restore_secret",
        "set_secret",
    ];
    pub const SECRETS_TOPICS: &[&str] = &["secrets.events@1"];

    pub const TOOLS_METHODS: &[&str] = &[
        "add_mcp_server",
        "list_mcp",
        "mcp_login",
        "mcp_logout",
        "mcp_status",
        "remove_mcp_server",
        "set_mcp_gate",
        "set_mcp_hidden",
        "set_mcp_home",
    ];
    pub const TOOLS_TOPICS: &[&str] = &["tools.mcp-progress@1"];
}

/// All 13 canonical unified library item types across the 14 registered sources (strictly excluding
/// secrets; live terminals and terminal history both share `LibraryItemType::Terminal` with distinct
/// `sub_type` values, matching `librarySources.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LibraryItemType {
    Artifact,
    Archive,
    Knowledge,
    Skill,
    Note,
    Board,
    Whiteboard,
    Deck,
    Terminal,
    Notebook,
    Ask,
    Meeting,
    Brief,
}

impl LibraryItemType {
    pub const ALL: &'static [Self] = &[
        Self::Artifact,
        Self::Archive,
        Self::Knowledge,
        Self::Skill,
        Self::Note,
        Self::Board,
        Self::Whiteboard,
        Self::Deck,
        Self::Terminal,
        Self::Notebook,
        Self::Ask,
        Self::Meeting,
        Self::Brief,
    ];

    pub fn token(self) -> &'static str {
        match self {
            Self::Artifact => "artifact",
            Self::Archive => "archive",
            Self::Knowledge => "knowledge",
            Self::Skill => "skill",
            Self::Note => "note",
            Self::Board => "board",
            Self::Whiteboard => "whiteboard",
            Self::Deck => "deck",
            Self::Terminal => "terminal",
            Self::Notebook => "notebook",
            Self::Ask => "ask",
            Self::Meeting => "meeting",
            Self::Brief => "brief",
        }
    }

    pub fn plural(self) -> &'static str {
        match self {
            Self::Artifact => "Artifacts",
            Self::Archive => "Web Archives",
            Self::Knowledge => "Knowledge",
            Self::Skill => "Skills",
            Self::Note => "Notes",
            Self::Board => "Boards",
            Self::Whiteboard => "Whiteboards",
            Self::Deck => "Decks",
            Self::Terminal => "Terminals",
            Self::Notebook => "Notebooks",
            Self::Ask => "Asks",
            Self::Meeting => "Meetings",
            Self::Brief => "Briefs",
        }
    }

    pub fn singular(self) -> &'static str {
        match self {
            Self::Artifact => "Artifact",
            Self::Archive => "Web Archive",
            Self::Knowledge => "Knowledge",
            Self::Skill => "Skill",
            Self::Note => "Note",
            Self::Board => "Board",
            Self::Whiteboard => "Whiteboard",
            Self::Deck => "Deck",
            Self::Terminal => "Terminal",
            Self::Notebook => "Notebook",
            Self::Ask => "Ask",
            Self::Meeting => "Meeting",
            Self::Brief => "Brief",
        }
    }

    pub fn tint_color(self, t: &Tok) -> Color {
        match self {
            Self::Artifact => t.project_ochre,
            Self::Archive => t.project_faience,
            Self::Knowledge => t.project_malachite,
            Self::Skill => t.project_plum,
            Self::Note => t.project_sand,
            Self::Board => t.project_umber,
            Self::Whiteboard => t.project_lapis,
            Self::Deck => t.project_nile,
            Self::Terminal => t.project_slate,
            Self::Notebook => t.project_faience,
            Self::Ask => t.project_ochre,
            Self::Meeting => t.project_carnelian,
            Self::Brief => t.project_sand,
        }
    }

    /// Canonical registration sort index matching `LibraryItemType::ALL`.
    pub fn sort_index(self) -> usize {
        Self::ALL
            .iter()
            .position(|&t| t == self)
            .unwrap_or(usize::MAX)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LibrarySubType {
    pub value: &'static str,
    pub label: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowStatusTone {
    Ok,
    Warn,
    Error,
    Info,
    Active,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowAction {
    Open,
    OpenInPane(Option<DropEdge>),
    Popout,
    AttachToChat,
    CopyLink,
    Rename,
    Pin(bool),
    ArchiveToggle,
    Delete,
    Custom { id: String, label: String, danger: bool },
}

/// One normalized row in `UnifiedLibrary`.
#[derive(Clone, Debug)]
pub struct LibraryRow {
    pub key: String,
    pub id: String,
    pub item_type: LibraryItemType,
    pub sub_type: Option<String>,
    pub title: String,
    pub subtitle: Option<String>,
    pub meta: Option<String>,
    pub project: Option<String>,
    pub updated_ms: u64,
    pub search_text: String,
    pub status_label: Option<String>,
    pub status_tone: Option<RowStatusTone>,
    pub pinned: bool,
    pub route_path: String,
    pub tile_kind: Option<TileKind>,
    pub tile_props: serde_json::Value,
    pub drag_payload: Option<DragPayload>,
    pub attach_ref: Option<String>,
    pub can_popout: bool,
    pub can_delete: bool,
    pub thumbnail_b64: Option<String>,
    pub site: Option<String>,
    pub extra_actions: Vec<RowAction>,
}

/// Per-source load status.
#[derive(Clone, Debug, Default)]
pub struct LibrarySourceState {
    pub loading: bool,
    pub loaded: bool,
    pub error: Option<String>,
    pub rows: Vec<LibraryRow>,
}

/// Trait implemented by every source in `src/library/sources/*` (`LibrarySource` in React).
pub trait LibrarySource: Sync {
    fn source_id(&self) -> &'static str;
    fn item_type(&self) -> LibraryItemType;
    fn aliases(&self) -> &'static [&'static str];
    fn sub_types(&self) -> &'static [LibrarySubType] {
        &[]
    }
    /// True when rows of this source are global (not scoped to a specific project) so space-lens
    /// filtering keeps them unless a specific `project:` token is active.
    fn is_global(&self) -> bool {
        false
    }
    fn fetch(&self, s: &mut State);
    fn execute_action(&self, s: &mut State, row: &LibraryRow, action: RowAction, tx: &mut Tx);
}

/// Return all registered library sources (14 sources across `sources-a` and `sources-b`, NO secrets).
pub fn all_sources() -> &'static [&'static dyn LibrarySource] {
    crate::library::sources::ALL_SOURCES
}

/// Stable globally unique key for a [`LibraryRow`] (mirrors `rowKey` in `librarySources.ts`).
pub fn row_key(row: &LibraryRow) -> String {
    if !row.key.is_empty() {
        return row.key.clone();
    }
    match row.sub_type.as_deref().filter(|s| !s.is_empty()) {
        Some(sub) => format!("{}:{sub}:{}", row.item_type.token(), row.id),
        None => format!("{}:{}", row.item_type.token(), row.id),
    }
}

/// Look up a registered [`LibrarySource`] by its `source_id`.
pub fn source_by_id(source_id: &str) -> Option<&'static dyn LibrarySource> {
    all_sources()
        .iter()
        .copied()
        .find(|src| src.source_id() == source_id)
}

/// True if `raw` is a forbidden type/sub-type name (`secret` / `secrets`, case-insensitive).
pub fn is_forbidden_type_name(raw: &str) -> bool {
    let key = raw.trim().to_ascii_lowercase();
    FORBIDDEN_TYPES.iter().any(|&f| f == key)
}

/// Resolve a `type:` token or alias (case-insensitive) to a [`LibraryItemType`].
///
/// Matches canonical token, plural label, singular label, and every alias registered across
/// `all_sources()` in registration order. Explicitly rejects `"secret"` and `"secrets"`.
pub fn resolve_type_alias(token: &str) -> Option<LibraryItemType> {
    let key = token.trim().to_ascii_lowercase();
    if key.is_empty() || FORBIDDEN_TYPES.iter().any(|&f| f == key) {
        return None;
    }

    for &src in all_sources() {
        let item_type = src.item_type();
        if item_type.token() == key
            || item_type.plural().eq_ignore_ascii_case(&key)
            || item_type.singular().eq_ignore_ascii_case(&key)
        {
            return Some(item_type);
        }
        for &alias in src.aliases() {
            let a = alias.trim();
            if a.is_empty() || is_forbidden_type_name(a) {
                continue;
            }
            if a.eq_ignore_ascii_case(&key) {
                return Some(item_type);
            }
        }
    }

    for &item_type in LibraryItemType::ALL {
        if item_type.token() == key
            || item_type.plural().eq_ignore_ascii_case(&key)
            || item_type.singular().eq_ignore_ascii_case(&key)
        {
            return Some(item_type);
        }
    }

    None
}

/// Collect merged, deduplicated sub-types declared by all sources contributing to `item_type`
/// in registration order (excluding any forbidden type names).
pub fn sub_types_for_type(item_type: LibraryItemType) -> Vec<LibrarySubType> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for &src in all_sources() {
        if src.item_type() != item_type {
            continue;
        }
        for &st in src.sub_types() {
            let val = st.value.trim().to_ascii_lowercase();
            if val.is_empty() || is_forbidden_type_name(&val) || !seen.insert(val) {
                continue;
            }
            out.push(st);
        }
    }
    out
}

/// Collect merged, deduplicated sub-types for a slice of [`LibraryItemType`]s in order.
pub fn sub_types_for_types(types: &[LibraryItemType]) -> Vec<LibrarySubType> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for &ty in types {
        for st in sub_types_for_type(ty) {
            let val = st.value.trim().to_ascii_lowercase();
            if seen.insert(val) {
                out.push(st);
            }
        }
    }
    out
}

/// Collect all deduplicated sub-types across every registered source in registration order.
pub fn all_sub_types() -> Vec<LibrarySubType> {
    sub_types_for_types(LibraryItemType::ALL)
}

/// Normalize a raw `sub:` token value (matching either `value` or `label`, case-insensitive)
/// against registered source `sub_types`. Returns `None` if unknown or forbidden.
pub fn resolve_sub_type(raw: &str) -> Option<String> {
    let key = raw.trim().to_ascii_lowercase();
    if key.is_empty() || FORBIDDEN_TYPES.iter().any(|&f| f == key) {
        return None;
    }
    let all = all_sub_types();
    if let Some(st) = all.iter().find(|st| st.value.eq_ignore_ascii_case(&key)) {
        return Some(st.value.to_ascii_lowercase());
    }
    all.iter()
        .find(|st| st.label.eq_ignore_ascii_case(&key))
        .map(|st| st.value.to_ascii_lowercase())
}

/// True when `row` belongs to a global source (e.g. `skills` or live/node `terminals`) so active
/// Space-lens project filtering keeps it unless an explicit `project:` filter token is applied.
pub fn is_row_global(row: &LibraryRow) -> bool {
    let sub_lower = row.sub_type.as_deref().map(|s| s.trim().to_ascii_lowercase());
    let mut matched_any = false;
    let mut all_matching_global = true;

    for &src in all_sources() {
        if src.item_type() != row.item_type {
            continue;
        }
        let subs = src.sub_types();
        if let Some(ref sub) = sub_lower
            && !subs.is_empty()
        {
            if subs.iter().any(|st| st.value.eq_ignore_ascii_case(sub)) {
                return src.is_global();
            }
            continue;
        }
        matched_any = true;
        if !src.is_global() {
            all_matching_global = false;
        }
    }

    matched_any && all_matching_global
}

/// Dispatch a [`RowAction`] on `row` to its owning [`LibrarySource`].
pub fn execute_row_action(s: &mut State, row: &LibraryRow, action: RowAction, tx: &mut Tx) {
    let sub_lower = row.sub_type.as_deref().map(|v| v.trim().to_ascii_lowercase());
    // Prefer a source matching both `item_type` and `sub_type` (e.g. live terminal vs history).
    if let Some(ref sub) = sub_lower
        && let Some(&src) = all_sources().iter().find(|src| {
            src.item_type() == row.item_type
                && src
                    .sub_types()
                    .iter()
                    .any(|st| st.value.eq_ignore_ascii_case(sub))
        })
    {
        src.execute_action(s, row, action, tx);
        return;
    }

    if let Some(&src) = all_sources()
        .iter()
        .find(|src| src.item_type() == row.item_type)
    {
        src.execute_action(s, row, action, tx);
    }
}
