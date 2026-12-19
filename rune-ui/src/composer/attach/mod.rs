//! Attachment state, reference grammar, file picking, drag-and-drop, and browse/search RPC wiring.
//!
//! Ported from:
//! - `crates/desktop/ui/src/lib/attach.ts`
//! - `crates/desktop/ui/src/lib/attach-picker.ts`
//! - `crates/desktop/ui/src/lib/pastes.ts`
//! - `crates/desktop/ui/src/components/chat/Attachments.tsx`
//! - `crates/desktop/ui/src/components/chat/AttachChip.tsx`
//! - `crates/desktop/ui/src/components/chat/AttachPicker.tsx`
//! - `crates/desktop/ui/src/components/chat/HeldStrip.tsx`

pub mod attach_chip;
pub mod attach_picker;
pub mod attachments;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use rune::{El, FileDialogOptions, ImageLimits, Pixels, TextEdit, TextStyle, Tx};

use crate::app::State;
use crate::theme::font;

pub use attach_chip::{AttachChipProps, attach_chip, kind_icon};
pub use attach_picker::{
    AttachPickerTab, PickerMode, PickerRowData, SearchGroupData, SearchGroupState,
    SearchNoticeData, TaskMentionEntry, at_trigger, attach_picker, attach_picker_handle_key,
    is_key_like_query, rank_task_mentions, replace_at_with_text, strip_at,
};
pub use attachments::{
    AttachmentItem, ContextAttachmentView, LightboxItem, attachments, attachments_view,
};

// ---- Shared typography helpers (Tailwind v4 scale in app fonts) ---------------------------------

#[inline]
pub(crate) fn style_10(weight: f32) -> TextStyle {
    TextStyle::new(10.0, weight).lh(14.0).family(font::SANS)
}

#[inline]
pub(crate) fn style_11(weight: f32) -> TextStyle {
    TextStyle::new(11.0, weight).lh(15.0).family(font::SANS)
}

#[inline]
pub(crate) fn style_xs(weight: f32) -> TextStyle {
    TextStyle::new(12.0, weight).lh(16.0).family(font::SANS)
}

#[inline]
pub(crate) fn style_xs_mono(weight: f32) -> TextStyle {
    TextStyle::new(12.0, weight).lh(16.0).family(font::MONO)
}

#[inline]
pub(crate) fn style_sm(weight: f32) -> TextStyle {
    TextStyle::new(14.0, weight).lh(20.0).family(font::SANS)
}

#[inline]
pub(crate) fn style_sm_mono(weight: f32) -> TextStyle {
    TextStyle::new(14.0, weight).lh(20.0).family(font::MONO)
}

// ---- Reference kinds & marker grammar (`lib/attach.ts`) -----------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttachKind {
    Note,
    Knowledge,
    Artifact,
    Session,
    Meeting,
    Notebook,
    Source,
    Whiteboard,
    File,
    Terminal,
    Frontpage,
}

impl AttachKind {
    pub const ALL: &'static [AttachKind] = &[
        AttachKind::Note,
        AttachKind::Knowledge,
        AttachKind::Artifact,
        AttachKind::Session,
        AttachKind::Meeting,
        AttachKind::Notebook,
        AttachKind::Source,
        AttachKind::Whiteboard,
        AttachKind::File,
        AttachKind::Terminal,
        AttachKind::Frontpage,
    ];

    /// Wire token used in `[attached <kind> ...]`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Knowledge => "knowledge",
            Self::Artifact => "artifact",
            Self::Session => "session",
            Self::Meeting => "meeting",
            Self::Notebook => "notebook",
            Self::Source => "source",
            Self::Whiteboard => "whiteboard",
            Self::File => "file",
            Self::Terminal => "terminal",
            Self::Frontpage => "frontpage",
        }
    }

    /// User-facing word per kind (`KIND_LABEL` in `lib/attach.ts`: "Chat" in UI, `session` on wire).
    pub const fn label(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Knowledge => "Knowledge",
            Self::Artifact => "Artifact",
            Self::Session => "Chat",
            Self::Meeting => "Meeting",
            Self::Notebook => "Notebook",
            Self::Source => "Source",
            Self::Whiteboard => "Whiteboard",
            Self::File => "File",
            Self::Terminal => "Terminal",
            Self::Frontpage => "Front page",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "note" => Some(Self::Note),
            "knowledge" => Some(Self::Knowledge),
            "artifact" => Some(Self::Artifact),
            "session" => Some(Self::Session),
            "meeting" => Some(Self::Meeting),
            "notebook" => Some(Self::Notebook),
            "source" => Some(Self::Source),
            "whiteboard" => Some(Self::Whiteboard),
            "file" => Some(Self::File),
            "terminal" => Some(Self::Terminal),
            "frontpage" => Some(Self::Frontpage),
            _ => None,
        }
    }
}

/// One attached reference (`AttachRef` in `lib/attach.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachRef {
    pub kind: AttachKind,
    pub id: String,
    pub title: String,
    pub meta: String,
}

impl AttachRef {
    /// Identity for deduplication (`kind:id`).
    pub fn key(&self) -> String {
        format!("{}:{}", self.kind.as_str(), self.id)
    }

    /// Canonical leading marker line (`[attached <kind> <id> "<title>" · <meta>]`).
    pub fn marker(&self) -> String {
        let escaped = self.title.replace('\\', "\\\\").replace('"', "\\\"");
        if self.meta.is_empty() {
            format!("[attached {} {} \"{}\"]", self.kind.as_str(), self.id, escaped)
        } else {
            format!(
                "[attached {} {} \"{}\" · {}]",
                self.kind.as_str(),
                self.id,
                escaped,
                self.meta
            )
        }
    }

    /// Parse one marker line (`[attached ...]` or legacy `[doc ...]`).
    pub fn parse_line(line: &str) -> Option<Self> {
        if let Some(rest) = line.strip_prefix("[attached ").and_then(|s| s.strip_suffix(']')) {
            let mut parts = rest.splitn(3, ' ');
            let kind = AttachKind::parse(parts.next()?)?;
            let id = parts.next()?;
            if id.is_empty() {
                return None;
            }
            let after_id = parts.next()?;
            let after_open = after_id.strip_prefix('"')?;
            let (title, tail) = parse_quoted(after_open)?;
            let meta = if tail.is_empty() {
                String::new()
            } else if let Some(m) = tail.strip_prefix(" · ") {
                m.to_string()
            } else {
                return None;
            };
            return Some(Self {
                kind,
                id: id.to_string(),
                title,
                meta,
            });
        }
        if let Some(rest) = line.strip_prefix("[doc ").and_then(|s| s.strip_suffix(']')) {
            let (id, after_id) = rest.split_once(' ')?;
            if id.is_empty() {
                return None;
            }
            let after_open = after_id.strip_prefix('"')?;
            let (title, tail) = parse_quoted(after_open)?;
            if !tail.is_empty() {
                return None;
            }
            if let Some(concept) = id.strip_prefix("knowledge:") {
                return Some(Self {
                    kind: AttachKind::Knowledge,
                    id: concept.to_string(),
                    title,
                    meta: String::new(),
                });
            }
            return Some(Self {
                kind: AttachKind::Note,
                id: id.to_string(),
                title,
                meta: String::new(),
            });
        }
        None
    }
}

fn parse_quoted(s: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = s.char_indices();
    while let Some((idx, ch)) = chars.next() {
        if ch == '\\' {
            let (_, escaped) = chars.next()?;
            out.push(escaped);
        } else if ch == '"' {
            return Some((out, &s[idx + 1..]));
        } else {
            out.push(ch);
        }
    }
    None
}

/// Split leading marker lines from message body (`parse` in `lib/attach.ts`).
pub fn parse_markers(text: &str) -> (Vec<AttachRef>, String) {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut refs = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if let Some(r) = AttachRef::parse_line(lines[i]) {
            refs.push(r);
            i += 1;
        } else {
            break;
        }
    }
    (refs, lines[i..].join("\n"))
}

/// Prepend marker lines to body (`compose` in `lib/attach.ts`).
pub fn compose_markers(refs: &[AttachRef], body: &str) -> String {
    if refs.is_empty() {
        return body.to_string();
    }
    let mut out = refs
        .iter()
        .map(AttachRef::marker)
        .collect::<Vec<_>>()
        .join("\n");
    out.push('\n');
    out.push_str(body);
    out
}

/// `KB`/`MB`/`GB` with one decimal below 10 (`1.2 KB`, `84 KB`, `3.5 MB`); whole numbers drop `.0`.
pub fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let fmt = |v: f64, unit: &str| -> String {
        if v < 10.0 {
            let s = format!("{v:.1}");
            let trimmed = s.strip_suffix(".0").unwrap_or(&s);
            format!("{trimmed} {unit}")
        } else {
            format!("{} {unit}", v.round() as u64)
        }
    };
    let n = bytes as f64;
    if bytes < 1024 * 1024 {
        fmt(n / 1024.0, "KB")
    } else if bytes < 1024 * 1024 * 1024 {
        fmt(n / (1024.0 * 1024.0), "MB")
    } else {
        fmt(n / (1024.0 * 1024.0 * 1024.0), "GB")
    }
}

/// File extension (lowercased, without dot) or empty string.
pub fn file_ext(path: &str) -> String {
    let base = file_name(path);
    match base.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < base.len() => base[dot + 1..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// File basename after `/` or `\`.
pub fn file_name(path: &str) -> &str {
    let slash = path.rfind('/');
    let back = path.rfind('\\');
    match (slash, back) {
        (Some(a), Some(b)) => &path[a.max(b) + 1..],
        (Some(a), None) => &path[a + 1..],
        (None, Some(b)) => &path[b + 1..],
        (None, None) => path,
    }
}

/// Matches `IMAGE = /\.(png|jpe?g|gif|webp|bmp)$/i` from `Attachments.tsx` / `AttachChip.tsx`.
pub fn is_image_path(path: &str) -> bool {
    matches!(
        file_ext(path).as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
    )
}

/// Matches `/\.pdf$/i` from `Attachments.tsx` / `AttachChip.tsx`.
pub fn is_pdf_path(path: &str) -> bool {
    file_ext(path) == "pdf"
}

/// Concise metadata for a local file attachment: `"pdf · 420 KB"` or `"14 KB"` when extensionless.
pub fn file_meta(name: &str, size_bytes: Option<u64>) -> String {
    let ext = file_ext(name);
    let size = size_bytes.map(format_size).unwrap_or_default();
    match (ext.is_empty(), size.is_empty()) {
        (false, false) => format!("{ext} · {size}"),
        (false, true) => ext,
        (true, false) => size,
        (true, true) => String::new(),
    }
}

/// Canonical space-free `attachments/<name>` id (`normalizeFileAttachId` in `lib/attach.ts`).
pub fn normalize_file_attach_id(path: &str) -> String {
    let cleaned = path.trim().replace('\\', "/");
    let mut rel = if let Some(idx) = cleaned.rfind("/attachments/") {
        cleaned[idx + 1..].to_string()
    } else {
        cleaned
            .trim_start_matches("./")
            .trim_start_matches('/')
            .to_string()
    };
    if !rel.starts_with("attachments/") {
        let base = file_name(&rel);
        rel = format!("attachments/{base}");
    }
    rel.split_whitespace().collect::<Vec<_>>().join("_")
}

/// Clean peer-message or schedule-fire wrapper titles (`cleanTitle` in `lib/attach.ts`).
pub fn clean_title(title: &str) -> String {
    let t = title.trim();
    if let Some(rest) = t.strip_prefix("<schedule name=\"") {
        let end = rest.find('"').unwrap_or(rest.len());
        let name = rest[..end].trim_end_matches('…').trim();
        if !name.is_empty() {
            return name.to_string();
        }
    }
    if let Some(rest) = t.strip_prefix("<message from=\"") {
        let end = rest.find('"').unwrap_or(rest.len());
        let from = &rest[..end];
        let who = from
            .strip_prefix("peer:")
            .filter(|w| !w.is_empty())
            .unwrap_or("another agent");
        let first = t.find('>').and_then(|gt| {
            let body = t[gt + 1..].split("</message>").next().unwrap_or("");
            body.lines().map(str::trim).find(|l| !l.is_empty())
        });
        return match first {
            Some(line) => format!("Message from {who}: {line}"),
            None => format!("Message from {who}"),
        };
    }
    title.to_string()
}

/// Token stand-in for held pasted text block `n`: `⟦paste n⟧` (`token` in `lib/pastes.ts`).
pub fn paste_token(n: u64) -> String {
    format!("\u{27E6}paste {n}\u{27E7}")
}

/// Line count matching Rust `str::lines()` (`lineCount` in `lib/pastes.ts`).
pub fn paste_line_count(s: &str) -> usize {
    let raw = s.split('\n').count();
    if s.ends_with('\n') {
        raw.saturating_sub(1)
    } else {
        raw
    }
}

/// Detail label for a pasted text block (`69 lines` or `401 chars`).
pub fn paste_text_label(text: &str) -> String {
    let lines = paste_line_count(text);
    if lines > 1 {
        format!("{lines} lines")
    } else {
        format!("{} chars", text.chars().count())
    }
}

/// Remove `⟦paste n⟧` from `text`, collapsing blank lines as `untoken` in `lib/pastes.ts`.
pub fn untoken(text: &str, key: u64) -> String {
    let tok = paste_token(key);
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        if l.trim() != tok {
            out.push(l.replace(&tok, ""));
        } else if out.last().map(String::as_str) == Some("") && lines.get(i + 1) == Some(&"") {
            i += 1;
        }
        i += 1;
    }
    out.join("\n")
}

// ---- Local image thumbnail decoding (blocking I/O; call off the UI thread via `crate::bg::spawn_then*`)

/// Decode a local raster image file into `Pixels`, scaled to fit `max_side × max_side`.
///
/// Performs blocking filesystem I/O and image decoding — invoke from a background worker
/// (e.g. `crate::bg::spawn_then` / `spawn_then_if`), never directly on the UI thread.
pub fn decode_local_image(path: &Path, max_side: u32) -> Option<(u32, u32, Pixels)> {
    let bytes = std::fs::read(path).ok()?;
    let (w, h, rgba) =
        rune::raster_rgba_contain(&bytes, max_side, max_side, ImageLimits::new()).ok()?;
    let pixels = Pixels::from_rgba(w, h, rgba);
    Some((w, h, pixels))
}

// ---- Held items, uploads, and AttachState -------------------------------------------------------

/// One item held above the composer (`Paste` in `lib/pastes.ts`).
#[derive(Clone)]
pub enum HeldItem {
    /// Large pasted text block represented inline by `⟦paste n⟧`.
    Text { text: String },
    /// Attached local/engine file path; `width`/`height` 0 when unknown (PDFs, non-images).
    File {
        path: String,
        name: String,
        width: u32,
        height: u32,
        size_bytes: Option<u64>,
        pixels: Option<Pixels>,
        image_failed: bool,
    },
    /// Attached theuth reference (`[attached <kind> <id> ...]`).
    Ref(AttachRef),
}

impl HeldItem {
    pub fn detail_label(&self) -> String {
        match self {
            Self::Text { text } => paste_text_label(text),
            Self::Ref(r) => r.title.clone(),
            Self::File {
                name,
                width,
                height,
                size_bytes,
                ..
            } => {
                if *width > 0 && *height > 0 {
                    format!("{width}×{height}")
                } else if let Some(b) = size_bytes {
                    format_size(*b)
                } else {
                    name.clone()
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadStatus {
    Uploading,
    Error(String),
}

/// An in-flight file upload tile shown in the held strip (`UploadTile` in `HeldStrip.tsx`).
#[derive(Clone)]
pub struct UploadItem {
    pub id: String,
    pub name: String,
    pub path: Option<PathBuf>,
    pub preview: Option<Pixels>,
    pub status: UploadStatus,
}

/// State of the `AttachPicker` popover.
pub struct AttachPickerState {
    pub open: bool,
    pub mode: PickerMode,
    pub tab: AttachPickerTab,
    pub search: TextEdit,
    pub debounced_query: String,
    pub selected: Vec<AttachRef>,
    pub highlighted_key: String,
    pub preview_open: bool,
    pub show_archived: bool,
    pub everywhere: bool,
    pub active_lens_name: Option<String>,
    pub search_limits: BTreeMap<String, usize>,
    pub recents: Vec<AttachRef>,
    pub in_this_chat: Vec<AttachRef>,
    pub notes: Vec<PickerRowData>,
    pub knowledge: Vec<PickerRowData>,
    pub artifacts: Vec<PickerRowData>,
    pub sessions: Vec<PickerRowData>,
    pub meetings: Vec<PickerRowData>,
    pub terminals: Vec<PickerRowData>,
    pub tasks_and_items: Vec<TaskMentionEntry>,
    pub search_groups: Vec<SearchGroupData>,
    pub loading_browse: bool,
    pub loading_search: bool,
    pub search_error: Option<String>,
    /// `@` start offset dismissed with Escape; stays literal until edited past.
    pub at_dismissed_start: Option<usize>,
    /// Monotonic query sequence number for ignoring stale RPC responses.
    pub search_seq: u64,
}

impl Default for AttachPickerState {
    fn default() -> Self {
        Self {
            open: false,
            mode: PickerMode::Menu,
            tab: AttachPickerTab::All,
            search: TextEdit::default(),
            debounced_query: String::new(),
            selected: Vec::new(),
            highlighted_key: String::new(),
            preview_open: true,
            show_archived: false,
            everywhere: false,
            active_lens_name: None,
            search_limits: BTreeMap::new(),
            recents: Vec::new(),
            in_this_chat: Vec::new(),
            notes: Vec::new(),
            knowledge: Vec::new(),
            artifacts: Vec::new(),
            sessions: Vec::new(),
            meetings: Vec::new(),
            terminals: Vec::new(),
            tasks_and_items: Vec::new(),
            search_groups: Vec::new(),
            loading_browse: false,
            loading_search: false,
            search_error: None,
            at_dismissed_start: None,
            search_seq: 0,
        }
    }
}

/// Owned lane state for attachments, held strip, drag-and-drop, lightbox, and `AttachPicker`.
pub struct AttachState {
    /// Held items keyed by arrival order from 1 (keys are never reused within a composer).
    pub held: Vec<(u64, HeldItem)>,
    pub next_key: u64,
    /// Shelved text blocks removed by undo/chip ✕ so redo restores them (`Shelf` in `lib/pastes.ts`).
    pub shelf: BTreeMap<u64, String>,
    /// Pinned reference (e.g. chat under a note); leads every message and is not removable.
    pub pinned: Option<AttachRef>,
    /// In-flight uploads shown as `UploadTile`s.
    pub uploads: Vec<UploadItem>,
    /// True while OS files are dragged over the composer drop target.
    pub drag_over: bool,
    /// Live preview of OS paths currently dragged over the composer.
    pub dragging_paths: Vec<PathBuf>,
    /// Which `AttachChip` popover is open (by chip scope+key).
    pub open_chip_popover: Option<String>,
    /// Open image/PDF lightbox modal.
    pub lightbox: Option<LightboxItem>,
    /// Open pasted-text review dialog `(held_key, editor)`.
    pub text_editor: Option<(u64, TextEdit)>,
    /// Attach picker state (`+` menu or quiet `@` mode).
    pub picker: AttachPickerState,
    /// Active session id (when on `Route::Session`), `None` in New Chat.
    pub session: Option<String>,
    /// Non-blocking status/error note (e.g. copy feedback or file dialog error).
    pub status_notice: Option<String>,
}

impl Default for AttachState {
    fn default() -> Self {
        Self {
            held: Vec::new(),
            next_key: 1,
            shelf: BTreeMap::new(),
            pinned: None,
            uploads: Vec::new(),
            drag_over: false,
            dragging_paths: Vec::new(),
            open_chip_popover: None,
            lightbox: None,
            text_editor: None,
            picker: AttachPickerState::default(),
            session: None,
            status_notice: None,
        }
    }
}

impl AttachState {
    /// Seam required by `CONTRACT.md`: returns the file paths to pass as `files` to `steer` / `send_input`.
    pub fn files(&self) -> Vec<String> {
        self.held
            .iter()
            .filter_map(|(_, item)| match item {
                HeldItem::File { path, .. } => Some(path.clone()),
                _ => None,
            })
            .collect()
    }

    /// All currently held references (excluding pinned).
    pub fn refs(&self) -> Vec<AttachRef> {
        self.held
            .iter()
            .filter_map(|(_, item)| match item {
                HeldItem::Ref(r) => Some(r.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn has_held(&self) -> bool {
        !self.held.is_empty() || self.pinned.is_some() || !self.uploads.is_empty()
    }

    pub fn is_uploading(&self) -> bool {
        self.uploads
            .iter()
            .any(|u| matches!(u.status, UploadStatus::Uploading))
    }

    /// Expand pinned + held references into leading marker lines, expand `⟦paste n⟧` tokens
    /// into their held text blocks, and collect attached file paths in arrival order.
    pub fn expand_text(&self, body: &str) -> (String, Vec<String>) {
        let mut files = Vec::new();
        let mut refs = Vec::new();
        if let Some(pinned) = &self.pinned {
            refs.push(pinned.clone());
        }
        for (_, item) in &self.held {
            match item {
                HeldItem::File { path, .. } => files.push(path.clone()),
                HeldItem::Ref(r) => refs.push(r.clone()),
                HeldItem::Text { .. } => {}
            }
        }
        let mut expanded = body.to_string();
        for (k, item) in &self.held {
            if let HeldItem::Text { text } = item {
                expanded = expanded.replace(&paste_token(*k), text);
            }
        }
        (compose_markers(&refs, &expanded), files)
    }

    fn alloc_key(&mut self) -> u64 {
        let shelf_max = self.shelf.keys().copied().max().unwrap_or(0);
        let held_max = self.held.iter().map(|(k, _)| *k).max().unwrap_or(0);
        let k = self.next_key.max(shelf_max + 1).max(held_max + 1);
        self.next_key = k + 1;
        k
    }

    /// Hold a local file path (from native file dialog or OS drag-and-drop).
    ///
    /// Inserts the held item immediately without touching the filesystem on the UI thread, then
    /// reads file size and decodes an image thumbnail off-thread via [`crate::bg::spawn_then_if`].
    pub fn add_file_path(&mut self, path: PathBuf) {
        let path_str = path.to_string_lossy().to_string();
        let name = file_name(&path_str).to_string();
        let is_img = is_image_path(&path_str);
        let k = self.alloc_key();
        self.held.push((
            k,
            HeldItem::File {
                path: path_str,
                name,
                width: 0,
                height: 0,
                size_bytes: None,
                pixels: None,
                image_failed: false,
            },
        ));
        if !rune::is_headless() {
            crate::bg::spawn_then_if(
                "theuth-attach-decode",
                move || {
                    let size_bytes = std::fs::metadata(&path).ok().map(|m| m.len());
                    let img = if is_img {
                        decode_local_image(&path, 512)
                    } else {
                        None
                    };
                    (size_bytes, img)
                },
                move |s, (size_bytes, img), tx| {
                    let Some((_, HeldItem::File {
                        width,
                        height,
                        size_bytes: slot_size,
                        pixels,
                        image_failed,
                        ..
                    })) = s.attach.held.iter_mut().find(|(id, _)| *id == k)
                    else {
                        return false;
                    };
                    let mut changed = false;
                    if *slot_size != size_bytes {
                        *slot_size = size_bytes;
                        changed = true;
                    }
                    if is_img {
                        match img {
                            Some((w, h, px)) => {
                                *width = w;
                                *height = h;
                                *pixels = Some(px);
                                *image_failed = false;
                                changed = true;
                            }
                            None => {
                                if !*image_failed {
                                    *image_failed = true;
                                    changed = true;
                                }
                            }
                        }
                    }
                    if changed {
                        tx.instant();
                    }
                    changed
                },
            );
        }
    }

    pub fn add_file_paths(&mut self, paths: &[PathBuf]) {
        for p in paths {
            self.add_file_path(p.clone());
        }
    }

    /// Hold a reference; attaching the same `kind:id` twice is a no-op (`attachRef` in `lib/pastes.ts`).
    pub fn add_ref(&mut self, r: AttachRef) {
        let target_key = r.key();
        let exists = self
            .held
            .iter()
            .any(|(_, item)| matches!(item, HeldItem::Ref(existing) if existing.key() == target_key));
        if exists {
            return;
        }
        let k = self.alloc_key();
        self.held.push((k, HeldItem::Ref(r)));
    }

    pub fn add_refs(&mut self, refs: &[AttachRef]) {
        for r in refs {
            self.add_ref(r.clone());
        }
    }

    /// Tokenize a large paste (> 5 lines or > 400 chars) into a held `TextCard` + inline `⟦paste n⟧`.
    pub fn tokenize_paste(&mut self, pasted: &str) -> String {
        let normalized = pasted.replace("\r\n", "\n").replace('\r', "\n");
        if paste_line_count(&normalized) <= 5 && normalized.chars().count() <= 400 {
            return normalized;
        }
        let k = self.alloc_key();
        let trailing_nl = normalized.ends_with('\n');
        let body = if trailing_nl {
            normalized[..normalized.len() - 1].to_string()
        } else {
            normalized
        };
        self.held.push((k, HeldItem::Text { text: body }));
        if trailing_nl {
            format!("{}\n", paste_token(k))
        } else {
            paste_token(k)
        }
    }

    /// Reconcile held pasted text blocks against the current composer text via the shelf.
    pub fn reconcile_text(&mut self, text: &str) {
        let mut gone = Vec::new();
        for (k, item) in &self.held {
            if let HeldItem::Text { text: body } = item
                && !text.contains(&paste_token(*k))
            {
                gone.push((*k, body.clone()));
            }
        }
        if !gone.is_empty() {
            let gone_keys: HashSet<u64> = gone.iter().map(|(k, _)| *k).collect();
            self.held.retain(|(k, _)| !gone_keys.contains(k));
            for (k, body) in gone {
                self.shelf.insert(k, body);
            }
        }
        let back: Vec<(u64, String)> = self
            .shelf
            .iter()
            .filter(|(k, _)| text.contains(&paste_token(**k)))
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        for (k, body) in back {
            self.shelf.remove(&k);
            self.held.push((k, HeldItem::Text { text: body }));
        }
    }

    /// Remove held item `key`; if it was a text block, also returns `Some(key)` so the caller can `untoken`.
    pub fn remove_held(&mut self, key: u64) -> bool {
        let mut was_text = false;
        if let Some(pos) = self.held.iter().position(|(k, _)| *k == key) {
            let (_, removed) = self.held.remove(pos);
            if let HeldItem::Text { text } = removed {
                self.shelf.insert(key, text);
                was_text = true;
            }
        }
        was_text
    }

    /// Replace the text of held paste `key`.
    pub fn update_held_text(&mut self, key: u64, new_text: String) {
        if let Some((_, HeldItem::Text { text })) = self.held.iter_mut().find(|(k, _)| *k == key) {
            *text = new_text;
        }
    }

    /// Clear held items after submit, recording sent references into `picker.recents` (capped at 20).
    pub fn clear_held(&mut self) {
        let sent_refs = self.refs();
        if !sent_refs.is_empty() {
            let mut next = Vec::with_capacity(20);
            let mut seen = HashSet::new();
            for r in sent_refs.into_iter().chain(self.picker.recents.drain(..)) {
                let k = r.key();
                if seen.insert(k) {
                    next.push(r);
                    if next.len() >= 20 {
                        break;
                    }
                }
            }
            self.picker.recents = next;
        }
        self.held.clear();
        self.shelf.clear();
        self.uploads.clear();
        self.open_chip_popover = None;
        self.text_editor = None;
    }

    pub fn cancel_upload(&mut self, id: &str) {
        self.uploads.retain(|u| u.id != id);
    }

    pub fn retry_upload(&mut self, id: &str) {
        if let Some(u) = self.uploads.iter_mut().find(|u| u.id == id) {
            u.status = UploadStatus::Uploading;
        }
    }

    /// Open `AttachPicker` from the `+` menu (`picking = 'menu'`).
    pub fn open_picker_menu(&mut self, tx: &mut Tx) {
        self.picker.open = true;
        self.picker.mode = PickerMode::Menu;
        self.picker.tab = AttachPickerTab::All;
        self.picker.search.replace_text("");
        self.picker.debounced_query.clear();
        self.picker.selected.clear();
        self.picker.highlighted_key.clear();
        self.picker.everywhere = false;
        self.picker.search_limits.clear();
        self.picker.search_error = None;
        tx.focus("composer/attach-picker-search", false);
    }

    /// Open `AttachPicker` in quiet `@` mode (`picking = 'at'`).
    pub fn open_picker_at(&mut self, start: usize, word: String) {
        self.picker.open = true;
        self.picker.mode = PickerMode::At { start, word };
        self.picker.tab = AttachPickerTab::All;
        self.picker.highlighted_key.clear();
        self.picker.search_limits.clear();
        self.picker.search_error = None;
    }

    /// Close `AttachPicker` and reset transient selection/search state.
    pub fn close_picker(&mut self) {
        self.picker.open = false;
        self.picker.mode = PickerMode::Menu;
        self.picker.tab = AttachPickerTab::All;
        self.picker.search.replace_text("");
        self.picker.debounced_query.clear();
        self.picker.selected.clear();
        self.picker.highlighted_key.clear();
        self.picker.everywhere = false;
        self.picker.search_limits.clear();
        self.picker.search_error = None;
    }

    /// Sync quiet `@` trigger from composer text + caret byte offset.
    /// Returns `true` if the attach picker is currently active.
    pub fn on_composer_text_changed(&mut self, text: &str, caret: usize) -> bool {
        let trigger = at_trigger(text, caret);
        match trigger {
            None => {
                self.picker.at_dismissed_start = None;
                if matches!(self.picker.mode, PickerMode::At { .. }) && self.picker.open {
                    self.close_picker();
                }
                self.picker.open
            }
            Some((start, word)) => {
                if self.picker.at_dismissed_start == Some(start) {
                    return self.picker.open;
                }
                let word_owned = word.to_string();
                let was_open = self.picker.open;
                self.picker.mode = PickerMode::At {
                    start,
                    word: word_owned.clone(),
                };
                self.picker.debounced_query = word_owned;
                self.picker.highlighted_key.clear();
                if !was_open {
                    self.picker.open = true;
                    self.picker.tab = AttachPickerTab::All;
                }
                true
            }
        }
    }
}

// ---- Native file dialog & drag-and-drop (`examples/drop-files`) ---------------------------------

/// Open Rune's native multi-file dialog (`Tx::open_files`) and attach all chosen files.
pub fn pick_files_native(tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "Attach files".into(),
        ..Default::default()
    };
    tx.open_files(options, |s: &mut State, result, _tx| match result {
        Ok(Some(files)) => {
            s.attach.add_file_paths(&files);
            s.attach.status_notice = None;
        }
        Ok(None) => {}
        Err(e) => {
            s.attach.status_notice = Some(format!("File dialog error: {e}"));
        }
    });
}

/// Wire Rune's OS file drop handlers (`on_drop_files` + `on_drop_hover`) onto the composer box.
/// The composer lane can wrap its outer container with `attach::attach_drop_handlers(box_el)`.
pub fn attach_drop_handlers(container: El) -> El {
    container
        .on_drop_files(|s: &mut State, files: &[PathBuf], _tx: &mut Tx| {
            s.attach.drag_over = false;
            s.attach.dragging_paths.clear();
            s.attach.add_file_paths(files);
        })
        .on_drop_hover(|s: &mut State, over: bool, tx: &mut Tx| {
            s.attach.drag_over = over;
            if over {
                match tx.drag_paths() {
                    Some(paths) => paths.clone_into(&mut s.attach.dragging_paths),
                    None => s.attach.dragging_paths.clear(),
                }
            } else {
                s.attach.dragging_paths.clear();
            }
        })
}

// ---- Lane lifecycle & RPC fetchers (`CONTRACT.md`) ----------------------------------------------

/// Called once from `on_ready`. Pre-warms attach picker sources are fetched lazily on picker open.
pub fn start(_s: &mut State) {}

/// Handle subscribed engine events relevant to attachments.
pub fn on_event(_s: &mut State, _ev: &crate::wire::Event, _tx: &mut Tx) {}

/// Kick off parallel RPC browse fetches when the attach picker opens.
/// Isolated here so any wire type adjustments during integration touch only this block.
pub fn load_browse_sources(s: &mut State) {
    s.attach.picker.loading_browse = true;

    s.rpc
        .call::<crate::wire::methods::ListSessions>((), |s, res, _tx| {
            s.attach.picker.loading_browse = false;
            if let Ok(sessions) = res {
                s.attach.picker.sessions = sessions
                    .into_iter()
                    .map(|row| {
                        let title = if row.title.trim().is_empty() {
                            format!("Untitled chat · {}", row.created_at)
                        } else {
                            clean_title(&row.title)
                        };
                        let project = row.project.clone();
                        let archived = row.archived;
                        let meta = format!(
                            "chat · {} · updated {}{}",
                            project.as_deref().unwrap_or("no project"),
                            row.updated_at,
                            if archived { " · archived" } else { "" }
                        );
                        PickerRowData {
                            key: format!("session:{}", row.id),
                            attach_ref: AttachRef {
                                kind: AttachKind::Session,
                                id: row.id,
                                title,
                                meta,
                            },
                            artifact_kind: None,
                            artifact_preview_path: None,
                            badges: project.into_iter().collect(),
                            archived,
                            mention: None,
                        }
                    })
                    .collect();
            }
        });

    s.rpc.call::<crate::wire::methods::KnowledgeList>(
        (None, None, None, Some(30), None),
        |s, res, _tx| {
            if let Ok(items) = res {
                s.attach.picker.knowledge = items
                    .into_iter()
                    .map(|m| {
                        let title = if m.title.is_empty() {
                            m.id.clone()
                        } else {
                            m.title
                        };
                        let mut parts = Vec::new();
                        if !m.r#type.is_empty() {
                            parts.push(m.r#type);
                        }
                        parts.push(m.id.clone());
                        if let Some(ts) = m.timestamp.filter(|t| !t.is_empty()) {
                            parts.push(ts);
                        }
                        PickerRowData {
                            key: format!("knowledge:{}", m.id),
                            attach_ref: AttachRef {
                                kind: AttachKind::Knowledge,
                                id: m.id,
                                title,
                                meta: parts.join(" · "),
                            },
                            artifact_kind: None,
                            artifact_preview_path: None,
                            badges: Vec::new(),
                            archived: false,
                            mention: None,
                        }
                    })
                    .collect();
            }
        },
    );

    s.rpc
        .call::<crate::wire::methods::MeetingList>((Some(30), None), |s, res, _tx| {
            if let Ok(meetings) = res {
                s.attach.picker.meetings = meetings
                    .into_iter()
                    .map(|m| {
                        let title = m
                            .title
                            .filter(|t| !t.is_empty())
                            .unwrap_or_else(|| {
                                if !m.process_name.is_empty() {
                                    m.process_name
                                } else {
                                    format!("Meeting · {}", m.started_at)
                                }
                            });
                        let mut parts = vec![m.started_at];
                        if let Some(dur) = m.duration_ms {
                            let mins = ((dur as f64 / 60_000.0).round() as u64).max(1);
                            parts.push(format!("{mins} min"));
                        }
                        PickerRowData {
                            key: format!("meeting:{}", m.id),
                            attach_ref: AttachRef {
                                kind: AttachKind::Meeting,
                                id: m.id,
                                title,
                                meta: parts.join(" · "),
                            },
                            artifact_kind: None,
                            artifact_preview_path: None,
                            badges: Vec::new(),
                            archived: false,
                            mention: None,
                        }
                    })
                    .collect();
            }
        });
}

/// Run a scoped `search` RPC for the picker's current query and tab.
pub fn run_search(s: &mut State, query: String) {
    let trimmed = query.trim().to_string();
    s.attach.picker.debounced_query = trimmed.clone();
    s.attach.picker.search_error = None;
    if trimmed.is_empty() {
        s.attach.picker.loading_search = false;
        s.attach.picker.search_groups.clear();
        return;
    }
    s.attach.picker.search_seq = s.attach.picker.search_seq.wrapping_add(1);
    let seq = s.attach.picker.search_seq;
    s.attach.picker.loading_search = true;

    s.rpc.call::<crate::wire::methods::Search>(
        (trimmed, None, Some(10), None),
        move |s, res, _tx| {
            if s.attach.picker.search_seq != seq {
                return;
            }
            s.attach.picker.loading_search = false;
            match res {
                Ok(_resp) => {
                    // Wire SearchResponse -> SearchGroupData conversion is documented in notes/attach.md
                    // because SearchGroup/SearchHit enum variants come from generated wire types.
                    s.attach.picker.search_error = None;
                }
                Err(e) => {
                    s.attach.picker.search_error = Some(format!("{e:?}"));
                }
            }
        },
    );
}
