//! Identity and metadata of a document (design 59 §4.1–§4.2) and the wire
//! types the RPC layer exports (§6.1).

use std::fmt;

use serde::{Deserialize, Serialize};

/// A document id: 26 lowercase base32 characters (§4.1). Bound documents (knowledge, artifact,
/// meeting note) render uuid v5 of the binding key under [`DocId::NAMESPACE`], so every engine of a
/// mesh mints the same id for the same thing (69 §5); notes, which have no natural key, render uuid v7.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(transparent)]
pub struct DocId(pub String);

const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

impl DocId {
    /// The v5 namespace every bound document's id is derived in (fixed; never changes).
    pub const NAMESPACE: uuid::Uuid = uuid::uuid!("7a6e7c1e-59d0-4d0c-9c2b-1f3a0d0c5e69");

    /// A fresh time-ordered id (notes).
    pub fn new() -> Self {
        Self::from_uuid(uuid::Uuid::now_v7())
    }

    /// The id of the document bound to `binding`: uuid v5 (namespace [`Self::NAMESPACE`], name =
    /// [`Binding::key`]) for bound kinds, so two engines agree without talking; a fresh v7 for the
    /// keyless bindings (`Note`, `Notebook`).
    pub fn for_binding(binding: &Binding) -> Self {
        if binding.keyless() {
            return Self::new();
        }
        Self::from_uuid(uuid::Uuid::new_v5(
            &Self::NAMESPACE,
            binding.key().as_bytes(),
        ))
    }

    /// Render `u` (16 bytes → 26 chars, RFC 4648 alphabet lowercased, no padding).
    pub fn from_uuid(u: uuid::Uuid) -> Self {
        let bytes = u.as_bytes();
        let mut out = String::with_capacity(26);
        let mut acc: u32 = 0;
        let mut bits = 0;
        for &b in bytes {
            acc = (acc << 8) | u32::from(b);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(ALPHABET[((acc >> bits) & 31) as usize] as char);
            }
        }
        if bits > 0 {
            out.push(ALPHABET[((acc << (5 - bits)) & 31) as usize] as char);
        }
        Self(out)
    }

    /// Validate a client-supplied id: 26 chars of the alphabet.
    pub fn parse(s: &str) -> Option<Self> {
        (s.len() == 26 && s.bytes().all(|b| ALPHABET.contains(&b))).then(|| Self(s.to_owned()))
    }

    /// The id as a path segment.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for DocId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for DocId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a document is (§4.2 `kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum DocKind {
    /// A knowledge concept; the derived file is `knowledge/<id>.md` and the first block is the frontmatter.
    Knowledge,
    /// A markdown artifact (step 5).
    Artifact,
    /// A meeting's note (step 5).
    MeetingNote,
    /// A free-standing note (step 3).
    Note,
    /// An agent's charter — the body of `agents/<name>.md` (67 §6.1); the roster copies each export into the file.
    AgentCharter,
    /// A task's thread (67 §7.1): comments, answers and the event log of one task. Owned by the task,
    /// so it never lists as a note.
    TaskThread,
    /// A board (71 §2.1): a note the agent draws for a reader — sections, anchored prose, `Excerpt`s and
    /// diagrams — bound like a note (`Binding::Note`, `documents/<id>/note.md`); its first block is the
    /// frontmatter carrying `root:`, the absolute repository root every `code:` link and `ref` resolves against.
    Board,
    /// A notebook (144 §3.1): the container over notes, sources, sessions and artifacts. Its body is the
    /// description the agent reads as a prompt block; its lists are `notebook_items` rows. Never lists
    /// among notes.
    Notebook,
    /// A source (144 §3.1): read-only derived markdown of something fetched (file, URL, meeting, pasted
    /// text, past session, MCP page, YouTube, audio, video) plus its insights. Bound by its origin key, so
    /// the same thing is one document everywhere. Written by `Principal::Helper`/`File` only.
    Source,
    /// A whiteboard (218 §2): a canvas the user arranges — cards, links, frames and Pencil ink in seven
    /// top-level `Y.Map`s, no XML fragment and no helper mirror. Bound keyless (`Binding::Whiteboard`);
    /// its derived file is the outline (`documents/<id>/whiteboard.md`). Never lists among notes.
    Whiteboard,
    /// A Deck (229): a collaborative live dashboard/document — stable-ID sections, order, aliases and
    /// read-only script metadata pointers in pure `yrs::Doc` root maps/arrays, no XML fragment and no
    /// helper mirror. Executable Monty state and runtime churn live in `crates/decks`.
    Deck,
}

impl DocKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Knowledge => "knowledge",
            Self::Artifact => "artifact",
            Self::MeetingNote => "meeting_note",
            Self::Note => "note",
            Self::AgentCharter => "agent_charter",
            Self::TaskThread => "task_thread",
            Self::Board => "board",
            Self::Notebook => "notebook",
            Self::Source => "source",
            Self::Whiteboard => "whiteboard",
            Self::Deck => "deck",
        }
    }

    /// Pure-Yjs document kinds (no XML fragment, no BlockNote helper mirror).
    pub fn is_pure_yjs(self) -> bool {
        matches!(self, Self::Whiteboard | Self::Deck)
    }

    /// A note or a board: owned by nobody else, so it is renamed and deleted directly, keeps the title it was
    /// created with, and lists among the notes.
    pub fn free_standing(self) -> bool {
        matches!(
            self,
            Self::Note | Self::Board | Self::Whiteboard | Self::Deck
        )
    }

    /// 184 §4.1: the kinds that get `DocMeta.home` at create (the rest stay unhomed, hub-served).
    pub fn homed(self) -> bool {
        matches!(
            self,
            Self::Note
                | Self::Board
                | Self::MeetingNote
                | Self::TaskThread
                | Self::Whiteboard
                | Self::Deck
        )
    }

    /// 184 §4.8: the one kind the user may move with "Move to ▸ machine".
    pub fn movable(self) -> bool {
        self == Self::Note
    }
}

impl fmt::Display for DocKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which owner-side thing a document is bound to (§3.1, §4.2 `binding`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Binding {
    /// A concept id (`facts/foo`).
    Knowledge(String),
    /// A markdown artifact by its `(session, name)`.
    Artifact {
        /// Owning session.
        session: String,
        /// Artifact name (`report.md`).
        name: String,
    },
    /// A meeting's note.
    MeetingNote(String),
    /// A note has no other owner.
    Note,
    /// An agent's charter by roster name (`ops`); the wizard binds the same way before the file exists.
    AgentCharter(String),
    /// A task's thread by task id.
    TaskThread(String),
    /// A notebook has no other owner (144 §3.1): keyless like a note, a fresh v7 id.
    Notebook,
    /// A source by its origin key (144 §4.1): `url:<canonical>`, `file:<sha256>`, `meeting:<id>`,
    /// `session:<id>`, `mcp:<server>/<tool>/<sha256(args)>`, `youtube:<video id>`, `text:<sha256>`.
    Source(String),
    /// A whiteboard has no other owner (218 §1): keyless, a fresh v7 id.
    Whiteboard,
    /// A Deck has no other owner (229): keyless, a fresh v7 id.
    Deck,
}

impl Binding {
    /// The index column: canonical JSON, so `Lookup` is one `WHERE binding = ?`.
    pub fn key(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// No natural key: several live documents share this binding (notes, notebooks), so `Lookup`
    /// and the id convergence of 69 §5 never apply to it.
    pub fn keyless(&self) -> bool {
        matches!(
            self,
            Self::Note | Self::Notebook | Self::Whiteboard | Self::Deck
        )
    }

    /// The kind a new document of this binding gets.
    pub fn kind(&self) -> DocKind {
        match self {
            Self::Knowledge(_) => DocKind::Knowledge,
            Self::Artifact { .. } => DocKind::Artifact,
            Self::MeetingNote(_) => DocKind::MeetingNote,
            Self::Note => DocKind::Note,
            Self::AgentCharter(_) => DocKind::AgentCharter,
            Self::TaskThread(_) => DocKind::TaskThread,
            Self::Notebook => DocKind::Notebook,
            Self::Source(_) => DocKind::Source,
            Self::Whiteboard => DocKind::Whiteboard,
            Self::Deck => DocKind::Deck,
        }
    }

    /// The derived markdown path relative to the data dir (§4.1): a concept file, a meeting's `notes.md`
    /// (renamed `summary.md` by the summary turn, §7.4), an artifact's stable export under `documents/`
    /// (the artifact store copies each settled export into a content-addressed blob + version row, §7.2),
    /// a note's `note.md`, a charter's `charter.md` (the roster splices it under the file's front matter).
    pub fn derived(&self, id: &DocId) -> String {
        match self {
            Self::Knowledge(c) => format!("knowledge/{c}.md"),
            Self::Artifact { .. } => format!("documents/{id}/artifact.md"),
            Self::MeetingNote(m) => format!("meetings/{m}/notes.md"),
            Self::Note => format!("documents/{id}/note.md"),
            Self::AgentCharter(_) => format!("documents/{id}/charter.md"),
            Self::TaskThread(_) => format!("documents/{id}/thread.md"),
            Self::Notebook => format!("documents/{id}/notebook.md"),
            Self::Source(_) => format!("documents/{id}/source.md"),
            Self::Whiteboard => format!("documents/{id}/whiteboard.md"),
            Self::Deck => format!("documents/{id}/deck.md"),
        }
    }
}

/// A member's capability (§8.1): `editor` (open, update, awareness, rename self) or `viewer` (open, awareness).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Open, update, awareness, `doc_set_name`.
    Editor,
    /// Open and awareness only; `doc_update` → `viewer_readonly`.
    Viewer,
}

/// Refusal reason (144 §3.1): an `ApplyUpdate`, `doc_insert` or `doc_replace` on a `DocKind::Source` from
/// anyone but `Principal::Helper`/`File` — the source is derived text; only ingest and the insight job
/// write it. Sits beside `viewer_readonly` (`share.rs` `admit`).
pub const SOURCE_READONLY: &str = "source_readonly";

/// A member admitted through a share link (§8.1, §8.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Member {
    /// X25519 static, base64url.
    #[serde(rename = "pub")]
    pub pub_: String,
    /// Display name (the link's preset, else self-chosen at join; the owner may override).
    pub name: String,
    /// Cursor colour, assigned by the harness from [`PALETTE`] at join (§8.5).
    #[serde(default)]
    pub color: String,
    /// Capability.
    pub role: Role,
    /// When admitted.
    pub added_ms: i64,
    /// The link they came through (`ShareLink::id`), so the owner can sweep a link's members.
    pub via: Option<String>,
    /// Last `doc_open`.
    pub last_seen_ms: i64,
}

/// Member colours (§8.5): the twelve are assigned round-robin by join order.
pub const PALETTE: [&str; 12] = [
    "#e0533d", "#d97706", "#65a30d", "#0d9488", "#0284c7", "#6d28d9", "#c026d3", "#db2777",
    "#b45309", "#15803d", "#1d4ed8", "#9333ea",
];

/// A share link (§8.2). `secret_hash_sealed` is what the harness holds — the §8.3 HMAC key,
/// `sha256(secret)`, sealed with the mesh data key (SEAL) so the replicated `meta.json` never
/// carries it in the clear; on the wire (`doc_members`, `doc_open`) it is blanked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ShareLink {
    /// `lnk_…`.
    pub id: String,
    /// Role every joiner gets.
    pub role: Role,
    /// base64url(nonce ‖ XChaCha20-Poly1305(mesh key, aad = link id, sha256(secret))); empty on
    /// the wire. Opened by `share.rs` at proof time; pre-SEAL plaintext `secret_hash` is sealed on
    /// load ([`crate::store::Store::parse_meta`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[cfg_attr(feature = "ts", ts(skip))]
    pub secret_hash_sealed: String,
    /// Preset display name for joiners.
    pub name: Option<String>,
    /// Created.
    pub created_ms: i64,
    /// Expiry, if any.
    pub expires_ms: Option<i64>,
    /// Revoked, if so.
    pub revoked_ms: Option<i64>,
}

impl ShareLink {
    /// Accepts joins at `now`: not revoked, not expired.
    pub fn live(&self, now: i64) -> bool {
        self.revoked_ms.is_none() && self.expires_ms.is_none_or(|e| e > now)
    }

    /// A copy for the wire: everything but the HMAC key.
    pub fn public(&self) -> Self {
        Self {
            secret_hash_sealed: String::new(),
            ..self.clone()
        }
    }
}

/// `doc_members` reply (§6.1): the owner's view of one document's sharing.
#[derive(
    Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Members {
    /// Members, join order.
    pub members: Vec<Member>,
    /// Links, creation order (revoked ones included until the owner forgets them).
    pub links: Vec<ShareLink>,
}

/// `doc_join` reply (§8.3).
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Joined {
    /// Capability.
    pub role: Role,
    /// Display name.
    pub name: String,
    /// Cursor colour.
    pub color: String,
}

/// `doc_link_create` reply (§8.2): the URL, returned once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct LinkCreated {
    /// `https://<relay>/d#1.<harness>.<doc>.<secret>`, or 184 §7.1 v2
    /// `https://<relay>/d#2.<home link id>.<mesh link id>.<doc>.<secret>`.
    pub url: String,
    /// The stored row (no hash).
    pub link: ShareLink,
    /// 184 §7.2: which front door the link names first, for the Share dialog's copy.
    #[serde(default)]
    pub via: LinkVia,
}

/// 184 §7.2 `LinkCreated.via`: `home` = the document's home (or this engine) is named first;
/// `mesh` = the mesh link id only (Link off on the home, or today's mesh-id choice).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LinkVia {
    /// The home's own link id (v2), or this engine's engine link id (v1).
    #[default]
    Home,
    /// The mesh link id (v1).
    Mesh,
}

/// `meta.json` (§4.2) and the wire `DocMeta` of `doc_open`.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct DocMeta {
    /// The id.
    pub id: DocId,
    /// What it is.
    pub kind: DocKind,
    /// Display title (knowledge: the frontmatter `title`; else the first heading).
    pub title: String,
    /// What it is bound to.
    pub binding: Binding,
    /// Derived markdown path relative to the data dir.
    pub derived: String,
    /// Name of the `Y.XmlFragment` the blocks live in.
    pub fragment: String,
    /// Members (§8); empty until step 7.
    #[serde(default)]
    pub members: Vec<Member>,
    /// Share links (§8); empty until step 7.
    #[serde(default)]
    pub links: Vec<ShareLink>,
    /// The agent's cursor colour in this document.
    pub agent: AgentStyle,
    /// sha256 (hex) of the derived file as last written or imported: the
    /// "our own write" check of §4.4, persisted so an unloaded document can
    /// tell its own export from a foreign edit.
    #[serde(default)]
    pub last_export: Option<String>,
    /// Block id → static of the member who last wrote it (§11: `doc_read` labels these blocks;
    /// an owner/agent/file write to the block clears it). Kept in `meta.json`, absent from older files.
    #[serde(default)]
    pub authors: std::collections::BTreeMap<String, String>,
    /// Created, unix ms.
    pub created_ms: i64,
    /// Last accepted update, unix ms.
    pub updated_ms: i64,
    /// 184 §4.1: the engine that made the document (task thread: its task's home); `None` =
    /// unhomed, served by the lease holder as before 184. Merged with `home_ms` (§9.1, W-a).
    #[serde(default)]
    pub home: Option<mesh::EngineId>,
    /// 184 §9.1: `home`'s own clock, unix ms; the greater `(home_ms, home)` wins the merge.
    #[serde(default)]
    pub home_ms: i64,
    /// 184 §4.4: the fence epoch of the last claim; with `served_by`, the greater pair wins.
    #[serde(default)]
    pub serve_epoch: i64,
    /// 184 §4.4: the engine whose claim set `serve_epoch`.
    #[serde(default)]
    pub served_by: Option<mesh::EngineId>,
    /// 184 (Z184-R2): revoked members by key → when (ms). A tombstone the merge keeps (greatest
    /// time wins), so a member revoked on one engine is not brought back by another engine's copy;
    /// a member whose `added_ms` is later (a fresh join) stays. Z184-R3: a join presenting a link
    /// made no later than the revoke is refused (`member_revoked`); a newer link admits the key.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub revoked: std::collections::BTreeMap<String, i64>,
}

/// `meta.json` `agent` (§4.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AgentStyle {
    /// CSS colour.
    pub color: String,
}

impl Default for AgentStyle {
    fn default() -> Self {
        Self {
            color: "#7c3aed".to_owned(),
        }
    }
}

/// One row of `doc_list` (§6.1).
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct DocSummary {
    /// The id.
    pub id: DocId,
    /// What it is.
    pub kind: DocKind,
    /// Title.
    pub title: String,
    /// Binding.
    pub binding: Binding,
    /// Created, unix ms.
    pub created_ms: i64,
    /// Last update, unix ms.
    pub updated_ms: i64,
    /// Approximate Yjs state size.
    pub bytes: i64,
    /// Project label the note or board is filed under (the sessions' vocabulary, one level); `None` = ungrouped.
    #[serde(default)]
    pub project: Option<String>,
}

impl DocSummary {
    /// Attach the document's `docs.project` label (since `meta.json` / [`DocMeta`]
    /// does not store `project`; SQLite `docs.project` is truth).
    pub fn with_project(mut self, project: Option<String>) -> Self {
        self.project = project;
        self
    }
}

impl From<&DocMeta> for DocSummary {
    fn from(m: &DocMeta) -> Self {
        Self {
            id: m.id.clone(),
            kind: m.kind,
            title: m.title.clone(),
            binding: m.binding.clone(),
            created_ms: m.created_ms,
            updated_ms: m.updated_ms,
            bytes: 0,
            // `DocMeta` (`meta.json`) does not carry `project`; callers with store
            // access should prefer `Store::summary` or `.with_project(...)`.
            project: None,
        }
    }
}

/// Bus event (§7.3, `subscribe_events`): a document was created, exported (title/`updated_ms`
/// current), renamed or deleted — the notes list refreshes on it. Wire shape `{ "type": "DocumentChanged", … }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct DocumentChanged {
    /// Document.
    pub doc: DocId,
    /// What it is.
    pub kind: DocKind,
    /// Title after the change.
    pub title: String,
    /// Last update, unix ms.
    pub updated_ms: i64,
    /// Moved to the trash.
    pub deleted: bool,
}

impl wire::WireEvent for DocumentChanged {
    const TOPIC: &'static str = "document.changed";
    const VERSION: u32 = 1;
}

impl DocumentChanged {
    /// The event for `meta` as it stands.
    pub fn of(meta: &DocMeta, deleted: bool) -> Self {
        Self {
            doc: meta.id.clone(),
            kind: meta.kind,
            title: meta.title.clone(),
            updated_ms: meta.updated_ms,
            deleted,
        }
    }
}

/// 213 §4 bus event: `doc`'s members or links changed (create, revoke, join, role change); the
/// Settings › Sharing hub refetches `sharing_list` on it. Wire shape `{ "type": "DocumentSharing", "doc": … }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct DocumentSharing {
    /// Document.
    pub doc: DocId,
}

impl wire::WireEvent for DocumentSharing {
    const TOPIC: &'static str = "document.sharing";
    const VERSION: u32 = 1;
}

/// 184 §6.4 (W-p) bus event (`subscribe_events`): a replica batch from another engine touched
/// `cell_latest` rows of `doc`; an open note re-reads `cell_latest`. Wire shape
/// `{ "type": "CellLatestChanged", "doc": … }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[schemars(transform = wire::serde_type_tag::<Self>)]
#[serde(tag = "type")]
pub struct CellLatestChanged {
    /// Document.
    pub doc: DocId,
}

impl wire::WireEvent for CellLatestChanged {
    const TOPIC: &'static str = "document.cell-latest";
    const VERSION: u32 = 1;
}

/// One kept snapshot (§4.6).
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SnapshotInfo {
    /// File stem: `<ts>-<label>`; the argument of `doc_restore`.
    pub name: String,
    /// Label.
    pub label: String,
    /// Taken, unix ms.
    pub at_ms: i64,
    /// Bytes.
    pub bytes: i64,
}

/// Who applied an update (§3.1 `Principal`, §5.5). Persisted as a one-byte
/// tag (+ session id for the agent) before every update in `updates.log`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Principal {
    /// The owner, from one of their devices; `device` is the connection id, used to skip the sender in fan-out.
    Owner {
        /// RPC connection id.
        device: Option<u64>,
    },
    /// The agent, in a session (step 2).
    Agent {
        /// Session id.
        session: uuid::Uuid,
    },
    /// The helper's own transaction (import, edit).
    Helper,
    /// A share-link member (§8); `device` is their connection id (fan-out skip, awareness rate slot).
    Member {
        /// Their static key, base64url.
        pub_: String,
        /// RPC connection id.
        device: Option<u64>,
    },
    /// The derived file, or a store hook that stands for it.
    File,
}

impl Principal {
    /// Log tag byte (§5.5).
    pub fn tag(&self) -> u8 {
        match self {
            Self::Owner { .. } => 1,
            Self::Agent { .. } => 2,
            Self::Helper => 3,
            Self::Member { .. } => 4,
            Self::File => 5,
        }
    }

    /// The connection an update came from, when it came from a connection.
    pub fn conn(&self) -> Option<u64> {
        match self {
            Self::Owner { device } | Self::Member { device, .. } => *device,
            _ => None,
        }
    }

    /// The member's static key, when the principal is a member.
    pub fn member(&self) -> Option<&str> {
        match self {
            Self::Member { pub_, .. } => Some(pub_),
            _ => None,
        }
    }
}

/// Who authored an update, as clients see it (§6.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "who", rename_all = "snake_case")]
pub enum Who {
    /// The owner (any device).
    Owner,
    /// The agent.
    Agent {
        /// Session id.
        session: String,
    },
    /// A member.
    Member {
        /// Static key.
        #[serde(rename = "pub")]
        pub_: String,
        /// Display name.
        name: String,
    },
    /// The derived file (a `sed`, `knowledge_put`, git pull, restore).
    File,
}

impl From<&Principal> for Who {
    fn from(p: &Principal) -> Self {
        match p {
            Principal::Owner { .. } => Self::Owner,
            Principal::Agent { session } => Self::Agent {
                session: session.to_string(),
            },
            Principal::Member { pub_, .. } => Self::Member {
                pub_: pub_.clone(),
                name: String::new(),
            },
            // A helper transaction always stands for an import (step 1) or an agent edit (step 2, stamped Agent).
            Principal::Helper | Principal::File => Self::File,
        }
    }
}

/// One item of `doc_subscribe` (§6.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type")]
pub enum DocEvent {
    /// An accepted update (base64 v1) from someone else.
    Update {
        /// base64 v1 update.
        update: String,
        /// Author.
        by: Who,
    },
    /// The agent (or, later, a member) wrote these blocks in the update that follows (§5.5, §6.4);
    /// the UI keys the reveal and the hover attribution on it. Sent before the matching `Update`.
    Authored {
        /// Block ids the transaction inserted or replaced.
        blocks: Vec<String>,
        /// Author.
        by: Who,
    },
    /// An awareness update (base64 y-protocols) from someone else.
    Awareness {
        /// base64 awareness update.
        state: String,
    },
    /// The derived file was rewritten.
    Exported,
    /// A snapshot was written.
    Snapshot {
        /// Its label.
        label: String,
    },
    /// Sharing changed (§8): a join, rename, role change, revoke, link created or revoked. The owner's
    /// list is live on it; members see it too (names and colours of the room).
    Members {
        /// Members, join order.
        members: Vec<Member>,
        /// Links (no hash).
        links: Vec<ShareLink>,
    },
    /// The title changed (`doc_rename`, §7.3). Every subscriber gets it — members too: a guest's page
    /// chrome has no bus, and `DocumentChanged` stays owner-side.
    Meta {
        /// The new title.
        title: String,
    },
    /// 184 §10.3: who serves the document changed `dual` (two servers, §4.4); sent when `dual`
    /// changes. `server` is the engine answering this subscription.
    Server {
        /// The serving engine.
        server: mesh::EngineId,
        /// The other engine also serving it during a partition (§4.4), if any.
        dual: Option<mesh::EngineId>,
    },
    /// The subscription ends.
    Closed {
        /// Why: `deleted`, `unloaded`, `slow`, `demoted` (re-open read-only, §8.1), `revoked` (§8.4),
        /// `hub_moved`, 184 `server_moved` (the document's server moved, §4.3, §4.5).
        reason: String,
    },
}

/// Reply to `doc_open` (§6.1): the state missing from the client's vector, chunked ≤ 48 KiB base64.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct DocOpen {
    /// Metadata.
    pub meta: DocMeta,
    /// base64 chunks of one v1 update; concatenate the decoded bytes, apply once.
    pub state: Vec<String>,
    /// base64 awareness update with every known state (may be empty).
    pub awareness: String,
    /// 184 §10.3: the engine serving the document (`None` from a pre-184 engine).
    #[serde(default)]
    pub server: Option<mesh::EngineId>,
    /// 184 §4.4: the other engine also serving it during a partition, if any.
    #[serde(default)]
    pub dual: Option<mesh::EngineId>,
    /// 184 §4.7: the server's base64 v1 state vector after it answered; the client pushes
    /// `encodeStateAsUpdate(doc, sv)` on every (re)open. `""` from a pre-184 engine: no push.
    #[serde(default)]
    pub sv: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doc_id_is_26_base32_chars_and_round_trips_the_alphabet() {
        let id = DocId::new();
        assert_eq!(id.0.len(), 26);
        assert!(DocId::parse(id.as_str()).is_some());
        assert!(DocId::parse("ABC").is_none());
        assert!(DocId::parse(&"1".repeat(26)).is_none());
        // Known vector: all-zero uuid → 26 × 'a'.
        assert_eq!(DocId::from_uuid(uuid::Uuid::nil()).0, "a".repeat(26));
        // v7 ids sort by time. Their base32 renderings do NOT sort as strings (the alphabet is
        // a–z then 2–7, and '2' < 'a' in ASCII), so compare the ids, not the text.
        let a = DocId::new();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = DocId::new();
        assert!(a.as_str() != b.as_str());
        assert!(DocId::parse(a.as_str()).is_some() && DocId::parse(b.as_str()).is_some());
    }

    #[test]
    fn bound_ids_are_deterministic_and_notes_are_not() {
        let k = Binding::Knowledge("facts/foo".into());
        let a = DocId::for_binding(&k);
        assert_eq!(a, DocId::for_binding(&k));
        assert!(DocId::parse(a.as_str()).is_some());
        assert_ne!(
            a,
            DocId::for_binding(&Binding::Knowledge("facts/bar".into()))
        );
        assert_ne!(
            a,
            DocId::for_binding(&Binding::MeetingNote("facts/foo".into()))
        );
        assert_ne!(
            DocId::for_binding(&Binding::Note),
            DocId::for_binding(&Binding::Note)
        );
        let c = Binding::AgentCharter("ops".into());
        assert_eq!(
            DocId::for_binding(&c),
            DocId::for_binding(&Binding::AgentCharter("ops".into()))
        );
        assert_ne!(
            DocId::for_binding(&c),
            DocId::for_binding(&Binding::AgentCharter("ops2".into()))
        );
        assert_ne!(
            DocId::for_binding(&c),
            DocId::for_binding(&Binding::Knowledge("ops".into()))
        );
    }

    #[test]
    fn binding_key_and_derived_paths() {
        let b = Binding::Knowledge("facts/foo".into());
        assert_eq!(b.key(), r#"{"knowledge":"facts/foo"}"#);
        assert_eq!(b.kind(), DocKind::Knowledge);
        let id = DocId::from_uuid(uuid::Uuid::nil());
        assert_eq!(b.derived(&id), "knowledge/facts/foo.md");
        assert_eq!(
            Binding::Note.derived(&id),
            format!("documents/{id}/note.md")
        );
        assert_eq!(
            Binding::Artifact {
                session: "s".into(),
                name: "r.md".into()
            }
            .derived(&id),
            format!("documents/{id}/artifact.md")
        );
        assert_eq!(
            Binding::MeetingNote("m1".into()).derived(&id),
            "meetings/m1/notes.md"
        );
        let c = Binding::AgentCharter("ops".into());
        assert_eq!(c.key(), r#"{"agent_charter":"ops"}"#);
        assert_eq!(c.kind(), DocKind::AgentCharter);
        assert_eq!(c.derived(&id), format!("documents/{id}/charter.md"));
        let t = Binding::TaskThread("01a0".into());
        assert_eq!(t.key(), r#"{"task_thread":"01a0"}"#);
        assert_eq!(t.kind(), DocKind::TaskThread);
        assert_eq!(t.kind().to_string(), "task_thread");
        assert_eq!(t.derived(&id), format!("documents/{id}/thread.md"));
    }

    #[test]
    fn wire_shapes() {
        assert_eq!(
            serde_json::to_string(&Who::Agent {
                session: "s".into()
            })
            .unwrap(),
            r#"{"who":"agent","session":"s"}"#
        );
        assert_eq!(
            serde_json::to_string(&DocEvent::Exported).unwrap(),
            r#"{"type":"Exported"}"#
        );
        assert_eq!(Principal::File.tag(), 5);
        assert_eq!(Who::from(&Principal::Helper), Who::File);
    }
}
