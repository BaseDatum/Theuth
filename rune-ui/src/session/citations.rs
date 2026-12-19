//! `theuth://` citation chips, References footer, inline `TaskKeyText`, and attachment chips.
//!
//! Lane: `session-transcript-messages`.
//! React sources:
//! - `crates/desktop/ui/src/lib/citations.ts`
//! - `crates/desktop/ui/src/lib/task-keys.ts`
//! - `crates/desktop/ui/src/components/chat/Citations.tsx`
//! - `crates/desktop/ui/src/components/chat/TaskKeyText.tsx`
//! - `crates/desktop/ui/src/components/chat/Attachments.tsx`
//! - `crates/desktop/ui/src/components/chat/AttachChip.tsx`

#![allow(dead_code, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use rune::{Color, Cursor, Cx, El, Side, Tx, col, el, row, text};

use crate::app::{Route, State};
use crate::icons;
use crate::session::AttachmentRef;
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{PopoverAnchor, PopoverProps, popover_with};
use crate::wire::methods::{CiteResolve, ResolveTaskKeys};
use crate::wire::types::{Citation, LocateStatus};

#[derive(Default)]
struct CitationCache {
    resolved: BTreeMap<String, Citation>,
    pending: BTreeSet<String>,
    inflight: BTreeSet<String>,
}

fn cite_cache() -> &'static Mutex<CitationCache> {
    static CACHE: OnceLock<Mutex<CitationCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(CitationCache::default()))
}

fn lookup_citation(href: &str) -> Option<Citation> {
    let mut g = cite_cache().lock().ok()?;
    if let Some(c) = g.resolved.get(href) {
        return Some(c.clone());
    }
    if !g.inflight.contains(href) && !g.pending.contains(href) {
        g.pending.insert(href.to_owned());
    }
    None
}

/// Dispatches batched `cite_resolve` RPC for any queued `theuth://` hrefs. Zero work when idle.
pub fn poll(s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    if s.conn != crate::rpc::ConnState::Open {
        return false;
    }
    let batch: Vec<String> = {
        let Ok(mut g) = cite_cache().lock() else {
            return false;
        };
        if g.pending.is_empty() {
            return false;
        }
        let mut out = Vec::with_capacity(g.pending.len().min(32));
        for href in std::mem::take(&mut g.pending) {
            g.inflight.insert(href.clone());
            out.push(href);
        }
        out
    };
    if batch.is_empty() {
        return false;
    }
    let batch_cb = batch.clone();
    s.rpc.call::<CiteResolve>((batch,), move |_s, res, tx| {
        if let Ok(mut g) = cite_cache().lock() {
            for h in &batch_cb {
                g.inflight.remove(h);
            }
            if let Ok(list) = res {
                for c in list {
                    g.resolved.insert(c.href.clone(), c);
                }
            }
        }
        tx.instant();
    });
    false
}

fn drift_note(c: &Citation) -> Option<&'static str> {
    if !c.available || matches!(c.status, LocateStatus::Missing) {
        Some("target unavailable or missing")
    } else if matches!(c.status, LocateStatus::Changed) {
        Some("source changed since this was cited")
    } else if matches!(c.status, LocateStatus::Moved) {
        Some("passage moved — opens the document")
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// `theuth://` citation grammar (`lib/citations.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CiteKind {
    Notes,
    Sources,
    Knowledge,
    Meetings,
    Sessions,
    Terminals,
    Whiteboards,
    Decks,
    Notebooks,
    Tasks,
    Items,
}

impl CiteKind {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "notes" => Some(Self::Notes),
            "sources" => Some(Self::Sources),
            "knowledge" => Some(Self::Knowledge),
            "meetings" => Some(Self::Meetings),
            "sessions" => Some(Self::Sessions),
            "terminals" => Some(Self::Terminals),
            "whiteboards" => Some(Self::Whiteboards),
            "decks" => Some(Self::Decks),
            "notebooks" => Some(Self::Notebooks),
            "tasks" => Some(Self::Tasks),
            "items" => Some(Self::Items),
            _ => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Notes => "note",
            Self::Sources => "source",
            Self::Knowledge => "knowledge",
            Self::Meetings => "meeting",
            Self::Sessions => "chat",
            Self::Terminals => "terminal",
            Self::Whiteboards => "whiteboard",
            Self::Decks => "deck",
            Self::Notebooks => "notebook",
            Self::Tasks => "task",
            Self::Items => "item",
        }
    }

    pub(crate) fn icon(self, size: f32, color: Color) -> El {
        match self {
            Self::Notes => icons::sticky_note(size, color),
            Self::Sources => icons::file_text(size, color),
            Self::Knowledge => icons::book_open(size, color),
            Self::Meetings => icons::mic(size, color),
            Self::Sessions => icons::message_square(size, color),
            Self::Terminals => icons::terminal(size, color),
            Self::Whiteboards => icons::presentation(size, color),
            Self::Decks => icons::layout_dashboard(size, color),
            Self::Notebooks => icons::folder_kanban(size, color),
            Self::Tasks | Self::Items => icons::check_square(size, color),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cite {
    pub href: String,
    pub kind: CiteKind,
    pub id: String,
    pub locator: Option<String>,
    pub sha8: Option<String>,
}

fn is_time_locator(loc: &str) -> bool {
    let Some(rest) = loc.strip_prefix('@') else {
        return false;
    };
    let parts: Vec<&str> = rest.split(':').collect();
    match parts.as_slice() {
        [mm, ss] => {
            (1..=2).contains(&mm.len())
                && ss.len() == 2
                && mm.bytes().all(|b| b.is_ascii_digit())
                && ss.bytes().all(|b| b.is_ascii_digit())
        }
        [hh, mm, ss] => {
            !hh.is_empty()
                && (1..=2).contains(&mm.len())
                && ss.len() == 2
                && hh.bytes().all(|b| b.is_ascii_digit())
                && mm.bytes().all(|b| b.is_ascii_digit())
                && ss.bytes().all(|b| b.is_ascii_digit())
        }
        _ => false,
    }
}

fn is_block_locator(loc: &str) -> bool {
    let Some(rest) = loc.strip_prefix('#') else {
        return false;
    };
    !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_turn_locator(loc: &str) -> bool {
    let Some(rest) = loc.strip_prefix('#') else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

fn is_terminal_locator(loc: &str) -> bool {
    if let Some(rest) = loc.strip_prefix("#cmd-") {
        return !rest.is_empty()
            && !rest.starts_with('0')
            && rest.bytes().all(|b| b.is_ascii_digit());
    }
    if let Some(rest) = loc.strip_prefix("#L") {
        return !rest.is_empty()
            && !rest.starts_with('0')
            && rest.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

/// Parses `theuth://<kind>/<id><locator>?s=<sha8>`. Returns `None` for any other scheme, kind,
/// or malformed locator/query.
pub(crate) fn parse_theuth_href(href: &str) -> Option<Cite> {
    let rest = href.strip_prefix("theuth://")?;
    let (kind_str, after_kind) = rest.split_once('/')?;
    let kind = CiteKind::parse(kind_str)?;

    let (path, sha8) = match after_kind.split_once('?') {
        Some((p, q)) => {
            if q.is_empty() {
                (p, None)
            } else if let Some(hex) = q.strip_prefix("s=") {
                if hex.len() == 8 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                    (p, Some(hex.to_string()))
                } else {
                    return None;
                }
            } else {
                return None;
            }
        }
        None => (after_kind, None),
    };

    if path.is_empty() {
        return None;
    }

    if kind == CiteKind::Knowledge {
        if path.contains('#') || path.contains('@') {
            return None;
        }
        return Some(Cite {
            href: href.to_string(),
            kind,
            id: path.to_string(),
            locator: None,
            sha8,
        });
    }

    let (id, locator) = match path.find(['#', '@']) {
        Some(idx) => (&path[..idx], Some(&path[idx..])),
        None => (path, None),
    };
    if id.is_empty() || id.contains('/') {
        return None;
    }
    if let Some(loc) = locator {
        let ok = match kind {
            CiteKind::Sessions => is_turn_locator(loc),
            CiteKind::Meetings => is_time_locator(loc),
            CiteKind::Notes | CiteKind::Whiteboards | CiteKind::Decks | CiteKind::Notebooks => {
                is_block_locator(loc)
            }
            CiteKind::Terminals => is_terminal_locator(loc),
            CiteKind::Tasks | CiteKind::Items => false,
            CiteKind::Sources => is_block_locator(loc) || is_time_locator(loc),
            CiteKind::Knowledge => false,
        };
        if !ok {
            return None;
        }
    }

    Some(Cite {
        href: href.to_string(),
        kind,
        id: id.to_string(),
        locator: locator.map(str::to_string),
        sha8,
    })
}

/// Every valid `theuth://` citation link destination in `markdown`, unique, in reading order.
/// Task and item key links render inline rather than as numbered footnotes.
pub(crate) fn collect_citations(markdown: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = markdown;
    while let Some(idx) = rest.find("](theuth://") {
        let after = &rest[idx + 2..];
        let end = after
            .find(|c: char| c == ')' || c.is_whitespace())
            .unwrap_or(after.len());
        let href = &after[..end];
        if let Some(cite) = parse_theuth_href(href)
            && cite.kind != CiteKind::Tasks
            && cite.kind != CiteKind::Items
            && !out.iter().any(|h| h == href)
        {
            out.push(href.to_string());
        }
        rest = &after[end..];
    }
    out
}

/// Human-readable locator shown in References rows: `#b12`, `@41:12`, `turn 7`, `cmd 3`, `line 42`.
pub(crate) fn locator_label(cite: &Cite) -> String {
    let Some(loc) = cite.locator.as_deref() else {
        return String::new();
    };
    if cite.kind == CiteKind::Sessions {
        return format!("turn {}", loc.trim_start_matches('#'));
    }
    if cite.kind == CiteKind::Terminals {
        if let Some(n) = loc.strip_prefix("#cmd-") {
            return format!("cmd {n}");
        }
        if let Some(n) = loc.strip_prefix("#L") {
            return format!("line {n}");
        }
    }
    loc.to_string()
}

/// Route a `theuth://` link click inside Rune. Sessions navigate in-app; other schemes open
/// via the host URL handler.
pub(crate) fn open_theuth_href(s: &mut State, href: &str, tx: &mut Tx) {
    if let Some(cite) = parse_theuth_href(href) {
        if cite.kind == CiteKind::Sessions {
            crate::app::navigate(s, Route::Session(cite.id), tx);
            return;
        }
        let _ = tx.open_url(&cite.href);
        return;
    }
    let _ = tx.open_url(href);
}

// ---------------------------------------------------------------------------
// Frozen seam: `view_citation_chip`
// ---------------------------------------------------------------------------

/// Renders a `theuth://` citation pill (either an inline task/item chip or a numbered citation
/// pill with hover/popover inspection and click routing).
pub fn view_citation_chip(s: &State, cx: &mut Cx<State>, uri: &str, label: &str) -> El {
    let t = tok(cx);
    let parsed = parse_theuth_href(uri);
    let is_task_or_item = parsed
        .as_ref()
        .is_some_and(|c| matches!(c.kind, CiteKind::Tasks | CiteKind::Items));

    let safe_key = format!("cite-chip/{}", key_hash(uri));
    let popover_key = format!("session/cite-pop/{}", key_hash(uri));
    let uri_owned = uri.to_string();

    if is_task_or_item {
        let display = if label.trim().is_empty() {
            parsed.as_ref().map(|c| c.id.as_str()).unwrap_or(uri)
        } else {
            label
        };
        let uri_click = uri_owned.clone();
        return row()
            .key(safe_key)
            .role("button")
            .label(format!("Open {display}"))
            .items_center()
            .gap(4.0)
            .px(6.0)
            .py(1.0)
            .radius(radius::SM)
            .fill(t.bg_layer_2.alpha(0.7))
            .hover_fill(t.bg_layer_3)
            .border(1.0, t.border_subtle)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .help(format!("Open {display} ({uri})"))
            .child(icons::check_square(11.0, t.fg_accent))
            .child(
                text(display)
                    .font(text_xs_mono(weight::MEDIUM))
                    .color(t.fg_accent),
            )
            .on_press(move |st: &mut State, tx: &mut Tx| {
                open_theuth_href(st, &uri_click, tx);
            });
    }

    let kind = parsed.as_ref().map(|c| c.kind);
    let resolved = if parsed.is_some() {
        lookup_citation(uri)
    } else {
        None
    };
    let resolved_title = resolved
        .as_ref()
        .map(|c| c.title.trim())
        .filter(|title| !title.is_empty());
    let display = if !label.trim().is_empty() {
        label.to_owned()
    } else if let Some(title) = resolved_title {
        title.to_owned()
    } else {
        parsed
            .as_ref()
            .map(|c| c.id.clone())
            .unwrap_or_else(|| "ref".to_owned())
    };
    let loc = parsed.as_ref().map(locator_label).unwrap_or_default();
    let drift = resolved.as_ref().and_then(drift_note);
    let is_dead = resolved
        .as_ref()
        .is_some_and(|c| !c.available || matches!(c.status, LocateStatus::Missing));
    let tip = match (&parsed, resolved_title) {
        (Some(c), Some(title)) if !loc.is_empty() => format!("{} · {title} · {loc}", c.kind.label()),
        (Some(c), Some(title)) => format!("{} · {title}", c.kind.label()),
        (Some(c), None) if !loc.is_empty() => format!("{} · {} · {loc}", c.kind.label(), c.id),
        (Some(c), None) => format!("{} · {}", c.kind.label(), c.id),
        (None, _) => uri.to_string(),
    };
    let tip = match drift {
        Some(note) => format!("{tip} ({note})"),
        None => tip,
    };

    let trigger_key = format!("{safe_key}/trigger");
    let open = s.ui.is_open(&popover_key);
    let uri_click = uri_owned.clone();
    let pop_key_toggle = popover_key.clone();

    let mut pill = row()
        .key(trigger_key.clone())
        .role("button")
        .label(format!("Citation {display}"))
        .items_center()
        .gap(4.0)
        .h(18.0)
        .px(6.0)
        .radius(radius::FULL)
        .fill(if is_dead {
            t.status_danger_bg.alpha(0.6)
        } else {
            t.bg_layer_2.alpha(0.85)
        })
        .hover_fill(t.bg_layer_3)
        .border(1.0, if is_dead { t.status_danger_fg.alpha(0.4) } else { t.border_subtle })
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .help(tip.clone())
        .on_press(move |st: &mut State, tx: &mut Tx| {
            if !is_dead && parse_theuth_href(&uri_click).is_some() {
                open_theuth_href(st, &uri_click, tx);
            } else {
                st.ui.toggle(&pop_key_toggle);
            }
        });

    if let Some(k) = kind {
        pill = pill.child(k.icon(10.0, if is_dead { t.status_danger_fg } else { t.fg_secondary }));
    }
    pill = pill.child(
        text(display)
            .font(text_px(11.0, 14.0, weight::MEDIUM))
            .color(if is_dead { t.status_danger_fg } else { t.fg_primary }),
    );
    if !loc.is_empty() {
        pill = pill.child(
            text(loc)
                .font(text_px(10.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    let copy_uri = uri_owned.clone();
    let mut popover_body = col()
        .gap(6.0)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(
                    kind.map(|k| k.icon(13.0, t.fg_secondary))
                        .unwrap_or_else(|| icons::link_2(13.0, t.fg_secondary)),
                )
                .child(
                    text(tip)
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_primary)
                        .wrap(),
                ),
        );
    if let Some(snippet) = resolved.as_ref().and_then(|c| c.text.as_deref()).filter(|s| !s.trim().is_empty()) {
        popover_body = popover_body.child(
            text(snippet.to_owned())
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        );
    }
    popover_body = popover_body
        .child(
            text(uri)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap_anywhere(),
        )
        .child(
            row()
                .items_center()
                .gap(8.0)
                .child(
                    row()
                        .key(format!("{safe_key}/copy"))
                        .role("button")
                        .label("Copy citation link")
                        .items_center()
                        .gap(4.0)
                        .px(8.0)
                        .py(4.0)
                        .radius(radius::SM)
                        .fill(t.bg_layer_2)
                        .hover_fill(t.bg_layer_3)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .child(icons::copy(11.0, t.fg_secondary))
                        .child(
                            text("Copy link")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_primary),
                        )
                        .on_press(move |_st: &mut State, tx: &mut Tx| {
                            tx.copy(copy_uri.clone());
                        }),
                ),
        );

    popover_with(
        cx,
        popover_key,
        open,
        pill,
        popover_body,
        PopoverProps::default()
            .side(Side::Top)
            .width(Some(280.0))
            .padding(10.0)
            .wire_trigger_toggle(false)
            .anchor(PopoverAnchor::Key(trigger_key)),
    )
}

/// Compact `References` footer rendered beneath an assistant reply containing `theuth://` links
/// (`Citations.tsx`: `References` component).
pub(crate) fn view_references_footer(
    _s: &State,
    cx: &mut Cx<State>,
    key_prefix: &str,
    hrefs: &[String],
) -> El {
    if hrefs.is_empty() {
        return el().key(format!("{key_prefix}/refs-empty"));
    }
    let t = tok(cx);
    let mut list = col()
        .key(format!("{key_prefix}/refs"))
        .w_full()
        .min_w(0.0)
        .mt(10.0)
        .pt(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .gap(4.0)
        .child(
            text("REFERENCES")
                .font(text_px(10.0, 14.0, weight::SEMIBOLD))
                .color(t.fg_tertiary),
        );

    for (idx, href) in hrefs.iter().enumerate() {
        let Some(cite) = parse_theuth_href(href) else {
            continue;
        };
        let n = idx + 1;
        let resolved = lookup_citation(href);
        let row_title = resolved
            .as_ref()
            .map(|c| c.title.trim())
            .filter(|title| !title.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| cite.id.clone());
        let drift = resolved.as_ref().and_then(drift_note);
        let loc = locator_label(&cite);
        let href_click = href.clone();

        let mut item = row()
            .key(format!("{key_prefix}/ref-{idx}"))
            .role("button")
            .label(format!("Open reference {n}: {row_title}"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .px(6.0)
            .py(3.0)
            .radius(radius::SM)
            .hover_fill(t.bg_layer_2.alpha(0.55))
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .child(
                el()
                    .size(18.0, 16.0)
                    .center()
                    .radius(radius::FULL)
                    .fill(t.bg_layer_2)
                    .child(
                        text(format!("{n}"))
                            .font(text_px(10.0, 12.0, weight::MEDIUM))
                            .color(t.fg_secondary),
                    ),
            )
            .child(cite.kind.icon(12.0, t.fg_tertiary))
            .child(
                text(row_title)
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_primary)
                    .truncate()
                    .min_w(0.0)
                    .grow(1.0),
            )
            .child(
                text(cite.kind.label())
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            );

        if let Some(note) = drift {
            item = item.child(
                text(note)
                    .font(text_px(10.0, 14.0, weight::NORMAL))
                    .color(t.status_warning_fg),
            );
        }

        if !loc.is_empty() {
            item = item.child(
                text(loc)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }

        item = item
            .child(icons::external_link(11.0, t.fg_tertiary))
            .on_press(move |st: &mut State, tx: &mut Tx| {
                open_theuth_href(st, &href_click, tx);
            });

        list = list.child(item);
    }

    list
}

// ---------------------------------------------------------------------------
// Task key scanning & frozen seam `view_task_key_text` (`lib/task-keys.ts`, `TaskKeyText.tsx`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TaskKeySegment<'a> {
    Text(&'a str),
    Key(&'a str),
}

fn is_task_key_token(word: &str) -> bool {
    let Some((prefix, num)) = word.split_once('-') else {
        return false;
    };
    if prefix.is_empty() || prefix.len() > 6 || num.is_empty() || num.len() > 6 {
        return false;
    }
    let bytes = prefix.as_bytes();
    if !bytes[0].is_ascii_uppercase() {
        return false;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return false;
    }
    num.bytes().all(|b| b.is_ascii_digit()) && !num.starts_with('0')
}

/// Scans `text` for task/item key tokens like `T-42`, `ENG-103`, ignoring inline backticks and
/// URLs.
pub(crate) fn split_task_keys(text_in: &str) -> Vec<TaskKeySegment<'_>> {
    if text_in.is_empty() {
        return Vec::new();
    }
    let bytes = text_in.as_bytes();
    let mut out = Vec::new();
    let mut seg_start = 0usize;
    let mut i = 0usize;
    let mut in_code = false;

    while i < bytes.len() {
        if bytes[i] == b'`' {
            in_code = !in_code;
            i += 1;
            continue;
        }
        if in_code {
            i += 1;
            continue;
        }
        let prev_ok = i == 0
            || (!bytes[i - 1].is_ascii_alphanumeric()
                && bytes[i - 1] != b'/'
                && bytes[i - 1] != b'-');
        if prev_ok && bytes[i].is_ascii_uppercase() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                i += 1;
            }
            let cand = &text_in[start..i];
            let next_ok =
                i == bytes.len() || (!bytes[i].is_ascii_alphanumeric() && bytes[i] != b'/');
            if next_ok && is_task_key_token(cand) {
                if start > seg_start {
                    out.push(TaskKeySegment::Text(&text_in[seg_start..start]));
                }
                out.push(TaskKeySegment::Key(cand));
                seg_start = i;
            }
            continue;
        }
        i += 1;
    }

    if seg_start < text_in.len() {
        out.push(TaskKeySegment::Text(&text_in[seg_start..]));
    }
    if out.is_empty() {
        out.push(TaskKeySegment::Text(text_in));
    }
    out
}

/// Renders text with task/item key tokens (`T-42`, `ENG-12`, etc.) styled as clickable accent
/// mono chips that resolve via `ResolveTaskKeys` and open the target.
pub fn view_task_key_text(_s: &State, cx: &mut Cx<State>, src: &str) -> El {
    let t = tok(cx);
    let segments = split_task_keys(src);
    let has_keys = segments
        .iter()
        .any(|seg| matches!(seg, TaskKeySegment::Key(_)));

    if !has_keys {
        return text(src)
            .font(text_sm(weight::NORMAL))
            .color(t.fg_primary)
            .wrap()
            .selectable(true);
    }

    let mut container = row()
        .key(format!("task-key-text/{}", key_hash(src)))
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .items_center()
        .gap(2.0);

    for (idx, seg) in segments.into_iter().enumerate() {
        match seg {
            TaskKeySegment::Text(chunk) => {
                container = container.child(
                    text(chunk)
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_primary)
                        .wrap()
                        .selectable(true),
                );
            }
            TaskKeySegment::Key(key_tok) => {
                let key_owned = key_tok.to_string();
                container = container.child(
                    row()
                        .key(format!("task-key/{idx}/{key_tok}"))
                        .role("button")
                        .label(format!("Open task {key_tok}"))
                        .items_center()
                        .gap(3.0)
                        .px(5.0)
                        .py(1.0)
                        .radius(radius::SM)
                        .fill(t.bg_layer_2.alpha(0.75))
                        .hover_fill(t.bg_layer_3)
                        .border(1.0, t.border_subtle)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .help(format!("Open {key_tok}"))
                        .child(
                            text(key_tok)
                                .font(text_xs_mono(weight::MEDIUM))
                                .color(t.fg_accent),
                        )
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            let target_key = key_owned.clone();
                            let fallback_uri = format!("theuth://tasks/{target_key}");
                            st.rpc.call::<ResolveTaskKeys>(
                                (vec![target_key.clone()],),
                                move |_st, res, tx| {
                                    let uri = match res {
                                        Ok(map) => match map.get(&target_key) {
                                            Some(resolved) if resolved.kind == "item" => {
                                                format!("theuth://items/{target_key}")
                                            }
                                            _ => fallback_uri.clone(),
                                        },
                                        Err(_) => fallback_uri.clone(),
                                    };
                                    let _ = tx.open_url(&uri);
                                },
                            );
                        }),
                );
            }
        }
    }

    container
}

// ---------------------------------------------------------------------------
// Attachment chips (`Attachments.tsx` + `AttachChip.tsx`)
// ---------------------------------------------------------------------------

pub(crate) fn is_image_attachment(att: &AttachmentRef) -> bool {
    if let Some(mime) = att.mime.as_deref()
        && mime.starts_with("image/")
    {
        return true;
    }
    let lower = att.name.to_ascii_lowercase();
    lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".gif")
        || lower.ends_with(".webp")
        || lower.ends_with(".svg")
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Renders a compact attachment chip matching `AttachChip.tsx`.
pub(crate) fn view_attach_chip(t: &Tok, key: String, att: &AttachmentRef) -> El {
    let is_img = is_image_attachment(att);
    let icon = if is_img {
        icons::image(12.0, t.fg_secondary)
    } else {
        icons::paperclip(12.0, t.fg_secondary)
    };
    let size_text = att.size.map(format_bytes);
    let path_copy = att.path.clone().unwrap_or_else(|| att.name.clone());

    let mut chip = row()
        .key(key)
        .role("button")
        .label(format!("Attachment {}", att.name))
        .items_center()
        .gap(5.0)
        .max_w(220.0)
        .px(8.0)
        .py(4.0)
        .radius(radius::MD)
        .fill(t.bg_layer_2.alpha(0.8))
        .hover_fill(t.bg_layer_3)
        .border(1.0, t.border_subtle)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .help(path_copy.clone())
        .child(icon)
        .child(
            text(att.name.clone())
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate()
                .min_w(0.0),
        );

    if let Some(sz) = size_text {
        chip = chip.child(
            text(sz)
                .font(text_px(10.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    chip.on_press(move |_st: &mut State, tx: &mut Tx| {
        tx.copy(path_copy.clone());
    })
}

/// Renders an attachment row for user messages (`Attachments.tsx`).
pub(crate) fn view_attachments(t: &Tok, key_prefix: &str, attachments: &[AttachmentRef]) -> El {
    let mut wrap = row()
        .key(format!("{key_prefix}/attachments"))
        .flex_wrap()
        .gap(6.0)
        .mb(6.0);
    for (idx, att) in attachments.iter().enumerate() {
        wrap = wrap.child(view_attach_chip(t, format!("{key_prefix}/att-{idx}"), att));
    }
    wrap
}

// ---------------------------------------------------------------------------
// Deterministic string hash for unique element keys
// ---------------------------------------------------------------------------

pub(crate) fn key_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
