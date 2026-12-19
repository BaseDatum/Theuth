//! Unified Library source registry trait & normalized row model.
//!
//! Ports `crates/desktop/ui/src/components/library/librarySources.ts`.
//!
//! INVARIANT: Secrets NEVER appear in `LibraryItemType`, the registry, type chips, counts,
//! omnibox tokens, or suggestions. Secrets live exclusively on `/secrets` & `/vault`.
//!
//! Owned by lane `library-core`.

use rune::{Color, Tx};

use crate::app::State;
use crate::panes::{DragPayload, DropEdge, TileKind};
use crate::theme::Tok;

/// All 12 first-class unified library item types (strictly excluding secrets).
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

/// Resolve a `type:` token or alias (case-insensitive) to a [`LibraryItemType`].
pub fn resolve_type_alias(_token: &str) -> Option<LibraryItemType> {
    todo!("lane library-core: resolve type token & aliases across all_sources()")
}
