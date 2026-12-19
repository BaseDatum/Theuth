//! Select-to-ask grammar, place resolution, and floating Ask action
//! (`lib/board-ask.ts` + `components/board/Ask.tsx`, Design 71 §2.9 / M10, M13).
//!
//! Composes `[board <docId> · block <blockId> · <path>:<a>-<b> | node <id> | step <n> | stale <k>]`
//! headers with `> ` quoted excerpts (capped at 4 KiB) and routes them into the
//! board's NoteChat composer.
//!
//! Owned by lane `viewer-board`.

use std::collections::BTreeMap;

use rune::{col, el, row, text, Cursor, Cx, El, TextStyle, Tx};

use crate::app::State;
use crate::icons;
use crate::theme::tok;
use crate::wire::types::{LocateStatus, Located};

use super::anchors::{
    format_anchor, intersect, Anchor, ElementKind, PinnedAnchor, RegisteredAnchor,
};
use super::blocks::{
    classify_code, excerpt_lines, plain_text, BlockKind, BoardExcerpt, CodeKind, DiagramKind,
    DocBlock,
};
use super::live::chip_text;

/// Maximum quote length in UTF-8 characters (`QUOTE_MAX = 4096` in `board-ask.ts`).
pub const QUOTE_MAX: usize = 4096;

/// Location specifier inside a `[board …]` ask header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardAt {
    Code {
        path: String,
        lines: Option<(u32, u32)>,
    },
    Node {
        id: String,
    },
    Step {
        n: u32,
    },
    Stale {
        count: usize,
    },
}

/// Parsed `[board <doc> · block <id> · <at>]` header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardRef {
    pub doc: String,
    pub block: Option<String>,
    pub at: Option<BoardAt>,
}

/// Parsed select-to-ask message body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardAsk {
    pub r#ref: BoardRef,
    pub quote: Option<String>,
    pub question: String,
}

/// A place on the board the reader points at (selection, pinned anchor, or stale list).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    pub block: Option<String>,
    pub at: Option<BoardAt>,
    pub quote: Option<String>,
}

/// Format a [`BoardAt`] as `path:a-b`, `path:a`, `path`, `node <id>`, `step <n>`, `stale <k>`.
pub fn format_at(at: &BoardAt) -> String {
    match at {
        BoardAt::Code { path, lines } => match lines {
            Some((a, b)) if a == b => format!("{path}:{a}"),
            Some((a, b)) => format!("{path}:{a}-{b}"),
            None => path.clone(),
        },
        BoardAt::Node { id } => format!("node {id}"),
        BoardAt::Step { n } => format!("step {n}"),
        BoardAt::Stale { count } => format!("stale {count}"),
    }
}

/// Format a [`BoardRef`] into `[board <doc> · block <id> · <at>]`.
pub fn format_header(r: &BoardRef) -> String {
    let mut fields = vec![format!("board {}", r.doc)];
    if let Some(ref b) = r.block {
        fields.push(format!("block {b}"));
    }
    if let Some(ref at) = r.at {
        fields.push(format_at(at));
    }
    format!("[{}]", fields.join(" · "))
}

fn parse_at(field: &str) -> Option<BoardAt> {
    if let Some(rest) = field.strip_prefix("node ") {
        return (!rest.is_empty()).then(|| BoardAt::Node {
            id: rest.to_owned(),
        });
    }
    if let Some(rest) = field.strip_prefix("step ") {
        let n: u32 = rest.parse().ok()?;
        return Some(BoardAt::Step { n });
    }
    if let Some(rest) = field.strip_prefix("stale ") {
        let count: usize = rest.parse().ok()?;
        return Some(BoardAt::Stale { count });
    }

    if field.contains("..") {
        return None;
    }

    // Try `path:a` or `path:a-b` from the last `:`.
    if let Some(colon) = field.rfind(':') {
        let path = &field[..colon];
        let tail = &field[colon + 1..];
        if !path.is_empty() && !tail.is_empty() {
            if let Some((a_str, b_str)) = tail.split_once('-') {
                if let (Ok(a), Ok(b)) = (a_str.parse::<u32>(), b_str.parse::<u32>()) {
                    return Some(BoardAt::Code {
                        path: path.to_owned(),
                        lines: Some((a, b)),
                    });
                }
            } else if let Ok(a) = tail.parse::<u32>() {
                return Some(BoardAt::Code {
                    path: path.to_owned(),
                    lines: Some((a, a)),
                });
            }
        }
    }

    if !field.is_empty()
        && !field.chars().any(char::is_whitespace)
        && !matches!(field, "block" | "node" | "step" | "stale")
    {
        return Some(BoardAt::Code {
            path: field.to_owned(),
            lines: None,
        });
    }
    None
}

/// Parse a `[board …]` header line, returning `None` if malformed or containing unknown fields.
pub fn parse_header(line: &str) -> Option<BoardRef> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?;
    let mut parts = inner.split(" · ");
    let first = parts.next()?;
    let doc = first.strip_prefix("board ")?;
    if doc.is_empty() || doc.chars().any(char::is_whitespace) {
        return None;
    }
    let mut out = BoardRef {
        doc: doc.to_owned(),
        block: None,
        at: None,
    };
    for field in parts {
        if field.is_empty() {
            continue;
        }
        if let Some(bid) = field.strip_prefix("block ") {
            if out.block.is_some() || bid.is_empty() || bid.chars().any(char::is_whitespace) {
                return None;
            }
            out.block = Some(bid.to_owned());
            continue;
        }
        let at = parse_at(field)?;
        if out.at.is_some() {
            return None;
        }
        out.at = Some(at);
    }
    Some(out)
}

/// Compose a `[board …]` message with `> ` quoted lines (capped at `QUOTE_MAX`), blank line, and question.
pub fn compose_ask(r: &BoardRef, quote: Option<&str>, question: &str) -> String {
    let mut lines = vec![format_header(r)];
    if let Some(q) = quote.filter(|s| !s.is_empty()) {
        let capped: String = if q.chars().count() > QUOTE_MAX {
            let mut s: String = q.chars().take(QUOTE_MAX - 1).collect();
            s.push('…');
            s
        } else {
            q.to_owned()
        };
        for l in capped.split('\n') {
            lines.push(format!("> {l}"));
        }
    }
    lines.push(String::new());
    lines.push(question.to_owned());
    lines.join("\n")
}

/// Parse the body of a user message as a [`BoardAsk`], or `None` if line 0 is not a `[board …]` header.
pub fn parse_ask(body: &str) -> Option<BoardAsk> {
    let lines: Vec<&str> = body.split('\n').collect();
    let r = parse_header(*lines.first()?)?;
    let mut quote = Vec::new();
    let mut i = 1usize;
    while i < lines.len() {
        if let Some(stripped) = lines[i].strip_prefix("> ") {
            quote.push(stripped);
            i += 1;
        } else {
            break;
        }
    }
    let question = lines[i..].join("\n").trim().to_owned();
    Some(BoardAsk {
        r#ref: r,
        quote: (!quote.is_empty()).then(|| quote.join("\n")),
        question,
    })
}

/// Extract lines `[a, b]` (1-based inclusive) from an excerpt block (`rowsText` in `Ask.tsx`).
pub fn rows_text(e: &BoardExcerpt, lines: (u32, u32)) -> String {
    let all = excerpt_lines(&e.props.text);
    let (start, _) = e.line_range();
    let a = lines.0.saturating_sub(start) as usize;
    let b = lines.1.saturating_sub(start) as usize;
    if a >= all.len() {
        return String::new();
    }
    let end = (b + 1).min(all.len());
    all[a..end].join("\n")
}

/// Resolve a pinned anchor to a [`Place`] (`placeOfPin` in `Ask.tsx`).
pub fn place_of_pin(
    pinned: &PinnedAnchor,
    registry: &BTreeMap<String, RegisteredAnchor>,
    blocks: &[DocBlock],
    excerpts: &[BoardExcerpt],
) -> Place {
    let reg = registry.get(&pinned.by);
    let code = match &pinned.anchor {
        Anchor::Code { path, lines } => Some(BoardAt::Code {
            path: path.clone(),
            lines: *lines,
        }),
        Anchor::Block { .. } => None,
    };

    if let Some(reg) = reg {
        if reg.kind == ElementKind::Unit {
            let unit_id = pinned
                .by
                .rsplit(':')
                .next()
                .unwrap_or(&pinned.by)
                .to_owned();
            let block = blocks.iter().find(|b| b.id == reg.block_id);
            let at = block
                .and_then(|b| match &b.kind {
                    BlockKind::CodeBlock { language, content } => {
                        match classify_code(language, &plain_text(content)) {
                            CodeKind::Diagram(d) => match d.kind {
                                DiagramKind::Graph | DiagramKind::GraphDelta => {
                                    Some(BoardAt::Node {
                                        id: unit_id.clone(),
                                    })
                                }
                                _ => unit_id
                                    .parse::<u32>()
                                    .ok()
                                    .map(|idx| BoardAt::Step { n: idx + 1 })
                                    .or_else(|| {
                                        Some(BoardAt::Node {
                                            id: unit_id.clone(),
                                        })
                                    }),
                            },
                            _ => None,
                        }
                    }
                    _ => None,
                })
                .or(code);
            let formatted = format_anchor(&pinned.anchor);
            let quote = match pinned.claim.as_deref().filter(|c| !c.is_empty()) {
                Some(c) => format!("{c} · {formatted}"),
                None => formatted,
            };
            return Place {
                block: Some(reg.block_id.clone()),
                at,
                quote: Some(quote),
            };
        }

        if reg.kind == ElementKind::Excerpt {
            if let Some(BoardAt::Code {
                lines: Some(_), ..
            }) = &code
            {
                if let Some(e) = excerpts.iter().find(|x| x.block_id == reg.block_id) {
                    let rows = intersect(&pinned.anchor, e.line_range());
                    let quote = rows
                        .map(|r| rows_text(e, r))
                        .or_else(|| pinned.claim.clone());
                    return Place {
                        block: Some(reg.block_id.clone()),
                        at: code,
                        quote,
                    };
                }
            }
        }

        return Place {
            block: Some(reg.block_id.clone()),
            at: code,
            quote: pinned.claim.clone(),
        };
    }

    Place {
        block: None,
        at: code,
        quote: pinned.claim.clone(),
    }
}

/// Build the M12 `"Ask to refresh"` place listing every stale anchor (`placeOfStale` in `Ask.tsx`).
pub fn place_of_stale(stale: &[(&str, &Located)]) -> Place {
    let quote = stale
        .iter()
        .map(|(key, loc)| {
            let display_key = if let Some(rest) = key.strip_prefix("excerpt:") {
                format!("Excerpt block {rest}")
            } else {
                (*key).to_owned()
            };
            let status_txt = chip_text(loc).unwrap_or_else(|| match loc.status {
                LocateStatus::Same => "same".to_owned(),
                LocateStatus::Changed => "changed".to_owned(),
                LocateStatus::Moved => "moved".to_owned(),
                LocateStatus::Missing => "missing".to_owned(),
            });
            format!("{display_key} · {status_txt}")
        })
        .collect::<Vec<_>>()
        .join("\n");

    Place {
        block: None,
        at: Some(BoardAt::Stale { count: stale.len() }),
        quote: (!quote.is_empty()).then_some(quote),
    }
}

/// Compose a `[board …]` ask draft, seed the NoteChat composer, and open the chat panel (`askBoard`).
pub fn ask_board(s: &mut State, doc_id: &str, place: Place, tx: &mut Tx) {
    let r = BoardRef {
        doc: doc_id.to_owned(),
        block: place.block,
        at: place.at,
    };
    let composed = compose_ask(&r, place.quote.as_deref(), "");
    {
        let ui = s.viewers.board.ui_mut(doc_id);
        ui.ask_draft = composed.clone();
        ui.selection = None;
        ui.selection_dragging = false;
    }
    // Prefill the note's bound composer draft and open the NoteChat panel.
    let linked_sid = {
        let note_ui = s.viewers.notes.by_id.entry(doc_id.to_owned()).or_default();
        note_ui.chat_draft = rune::TextEdit::new(&composed);
        note_ui.chat_open = true;
        note_ui.linked_session_id.clone()
    };
    s.composer
        .clear_editor_to(&format!("note:{doc_id}"), &composed);
    if let Some(sid) = linked_sid {
        s.composer.clear_editor_to(&sid, &composed);
    }
    tx.focus_when_shown(format!("notes/{doc_id}/chat/input"), false);
}

/// Compute the AskFloat `(left, top)` position relative to `host_key` from Rune's live
/// text-selection bounding rects (`Cx::selection_rects` + `Cx::window_layout`), matching
/// `Ask.tsx`'s placement at the bottom-right edge of the selection bounding box (`+8px` below).
/// Returns `None` when no live selection rects are available (e.g. headless programmatic selection).
pub fn selection_anchor_in_host(cx: &Cx<State>, host_key: &str) -> Option<(f32, f32)> {
    let rects = cx.selection_rects();
    if rects.is_empty() {
        return None;
    }
    let host = cx.window_layout(host_key)?;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for r in rects {
        if r[2] > 0.0 || r[3] > 0.0 {
            max_x = max_x.max(r[0] + r[2]);
            max_y = max_y.max(r[1] + r[3]);
        }
    }
    if !max_x.is_finite() || !max_y.is_finite() {
        return None;
    }
    let left = (max_x - host[0]).clamp(8.0, (host[2] - 88.0).max(8.0));
    let top = (max_y - host[1] + 8.0).clamp(8.0, (host[3] - 36.0).max(8.0));
    Some((left, top))
}

/// Render the floating `"Ask"` pill beside an active text selection inside the board reader.
pub fn view_ask_float(s: &State, cx: &mut Cx<State>, doc_id: &str) -> Option<El> {
    let ui = s.viewers.board.by_doc.get(doc_id)?;
    if ui.selection_dragging {
        return None;
    }
    let place = ui.selection.as_ref()?.clone();
    let t = tok(cx);
    let doc_id_owned = doc_id.to_owned();
    let tip = match place.at.as_ref() {
        Some(at) => format!("Ask about {} (⌘⇧A)", format_at(at)),
        None => "Ask about this selection (⌘⇧A)".to_owned(),
    };

    Some(
        row()
            .key(format!("board-ask-float-{doc_id}"))
            .items_center()
            .gap(6.0)
            .px(12.0)
            .py(6.0)
            .radius(9999.0)
            .fill(t.bg_elevated)
            .border(1.0, t.border_strong)
            .shadow(4.0, 14.0, t.fg_primary.alpha(0.14))
            .cursor(Cursor::Pointer)
            .hover_fill(t.fg_accent.alpha(0.10))
            .help(tip)
            .label("Ask about selection")
            .child(icons::message_square_quote(13.0, t.fg_accent))
            .child(
                text("Ask")
                    .font(TextStyle::new(12.0, 500.0).lh(15.0).mono())
                    .color(t.fg_primary),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                ask_board(s, &doc_id_owned, place.clone(), tx);
            }),
    )
}

/// Frozen public seam: render the Ask control for `doc_id` (floating selection ask if a selection
/// is active, otherwise a compact Ask-the-board pill or active draft preview).
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    if let Some(float_el) = view_ask_float(s, cx, doc_id) {
        return float_el;
    }

    let t = tok(cx);
    let ui = s.viewers.board.by_doc.get(doc_id);
    let draft = ui.map(|u| u.ask_draft.as_str()).unwrap_or("");
    let busy = ui.map(|u| u.ask_busy).unwrap_or(false);
    let doc_id_owned = doc_id.to_owned();

    let trigger = row()
        .key(format!("board-ask-btn-{doc_id}"))
        .items_center()
        .gap(6.0)
        .px(10.0)
        .py(5.0)
        .radius(6.0)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .cursor(Cursor::Pointer)
        .hover_fill(t.bg_layer_3)
        .help("Ask about this board (⌘⇧A)")
        .child(icons::message_square_quote(13.0, t.fg_secondary))
        .child(
            text(if busy { "Asking…" } else { "Ask board" })
                .font(TextStyle::new(11.5, 500.0).lh(15.0).mono())
                .color(t.fg_primary),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let place = current_default_place(s, &doc_id_owned);
            ask_board(s, &doc_id_owned, place, tx);
        });

    if draft.is_empty() {
        return trigger;
    }

    col()
        .w_full()
        .gap(6.0)
        .child(trigger)
        .child(
            el()
                .w_full()
                .padding(8.0)
                .radius(6.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(
                    text(draft.to_owned())
                        .font(TextStyle::new(11.0, 400.0).lh(16.0).mono())
                        .color(t.fg_secondary)
                        .max_lines(4),
                ),
        )
}

/// Resolve the default Ask target for `⌘⇧A` (selection -> pinned anchor -> whole board).
pub fn current_default_place(s: &State, doc_id: &str) -> Place {
    if let Some(ui) = s.viewers.board.by_doc.get(doc_id) {
        if let Some(ref sel) = ui.selection {
            return sel.clone();
        }
        if let Some(pinned) = ui.effective_pinned() {
            let blocks = s
                .doc_sync
                .channels
                .get(doc_id)
                .map(|ch| super::blocks::memoized_blocks(doc_id, &ch.doc, ch.revision))
                .unwrap_or_default();
            let excerpts = super::blocks::excerpts_of(&blocks);
            return place_of_pin(&pinned, &ui.anchors.registry, &blocks, &excerpts);
        }
    }
    Place::default()
}
