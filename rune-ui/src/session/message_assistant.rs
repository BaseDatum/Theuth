//! Assistant message renderer (`MessageAssistant.tsx`):
//! - Streaming-safe custom fence splitter (`json-render`, `openui`, `mermaid`, `typst`,
//!   `model3d`, `widget`, runnable `cell` fences) that handles BOTH closed and unclosed
//!   streaming fences cleanly without flashing raw JSON/source.
//! - Prose segments rendered via `rune_kit::Markdown` with `scroll_wide(true)`,
//!   `wrap_anywhere(true)`, `selectable(true)`, in-session find highlights, and `theuth://` link
//!   routing.
//! - Trailing blinking accent caret while `streaming == true`.
//! - `ShakeFence` corner remove controls, `References` footer, hover action bar (Copy, Speak,
//!   Fork, Remove), and footer `Stamp` (model + tokens + cost).
//!
//! Lane: `session-transcript-messages`.
//! React source: `crates/desktop/ui/src/components/chat/MessageAssistant.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cursor, Cx, El, LoopSpec, Tx, col, el, row, spacer, text};
use rune_kit::{Case, Markdown, markdown};

use crate::app::{Route, State};
use crate::icons;
use crate::session::{
    CardCtx, Entry, EntryKind, cells, chrome, citations, mermaid_card, model3d_card, surface,
    typst_card,
};
use crate::theme::{Tok, radius, text_xs, tok, weight};
use crate::theme_kit::kit;
use crate::wire::methods::{ForkSession, SessionSpeakLast};
use crate::wire::types::SpeakLastTurn;

// ---------------------------------------------------------------------------
// Streaming-safe custom fence splitter
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CustomFenceKind {
    JsonRender,
    OpenUi,
    Mermaid,
    Typst,
    Model3d,
    Widget,
    Cell,
}

impl CustomFenceKind {
    fn from_info(info: &str) -> Option<(Self, String)> {
        let trimmed = info.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut parts = trimmed.split_whitespace();
        let lang_raw = parts.next()?.trim_start_matches('.');
        let lang = lang_raw.to_ascii_lowercase();
        let rest_tokens: Vec<&str> = parts.collect();
        let has_run_flag = rest_tokens
            .iter()
            .any(|tok| matches!(tok.to_ascii_lowercase().as_str(), "run" | "cell" | "exec" | "runnable"));

        match lang.as_str() {
            "json-render" | "json_render" | "jsonrender" | "spec" => {
                Some((Self::JsonRender, lang))
            }
            "openui" | "open-ui" | "openui-lang" => Some((Self::OpenUi, lang)),
            "mermaid" => Some((Self::Mermaid, lang)),
            "typst" => Some((Self::Typst, lang)),
            "model3d" | "forma" | "scene3d" => Some((Self::Model3d, lang)),
            "widget" | "theuth-widget" => Some((Self::Widget, lang)),
            "cell" => Some((Self::Cell, "sh".to_string())),
            _ if has_run_flag => Some((Self::Cell, lang)),
            _ if lang.starts_with("cell:") || lang.starts_with("run:") => {
                let inner = lang.split_once(':').map(|(_, r)| r).unwrap_or("sh");
                Some((Self::Cell, inner.to_string()))
            }
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::JsonRender => "surface",
            Self::OpenUi => "surface",
            Self::Mermaid => "mermaid diagram",
            Self::Typst => "typst document",
            Self::Model3d => "3D model",
            Self::Widget => "widget",
            Self::Cell => "runnable cell",
        }
    }

    fn is_surface_shakeable(self) -> bool {
        !matches!(self, Self::Cell)
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Segment {
    Prose(String),
    CustomFence {
        kind: CustomFenceKind,
        lang: String,
        body: String,
        closed: bool,
        surface_index: Option<u32>,
    },
}

/// Counts leading fence marker characters (`\`` or `~`) at the start of a line (up to 3 spaces
/// of indentation per CommonMark).
fn parse_fence_open(line: &str) -> Option<(u8, usize, &str)> {
    let bytes = line.as_bytes();
    let mut indent = 0usize;
    while indent < bytes.len() && indent < 3 && bytes[indent] == b' ' {
        indent += 1;
    }
    if indent >= bytes.len() {
        return None;
    }
    let ch = bytes[indent];
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let mut count = 0usize;
    while indent + count < bytes.len() && bytes[indent + count] == ch {
        count += 1;
    }
    if count < 3 {
        return None;
    }
    let info = &line[indent + count..];
    // Backtick info strings may not contain backticks (CommonMark).
    if ch == b'`' && info.contains('`') {
        return None;
    }
    Some((ch, count, info))
}

fn is_fence_close(line: &str, ch: u8, min_count: usize) -> bool {
    let bytes = line.as_bytes();
    let mut indent = 0usize;
    while indent < bytes.len() && indent < 3 && bytes[indent] == b' ' {
        indent += 1;
    }
    let mut count = 0usize;
    while indent + count < bytes.len() && bytes[indent + count] == ch {
        count += 1;
    }
    if count < min_count {
        return false;
    }
    line[indent + count..].trim().is_empty()
}

struct ActiveFence {
    ch: u8,
    len: usize,
    custom: Option<(CustomFenceKind, String)>,
    open_line: String,
    candidate_cell_lang: Option<String>,
    buf: String,
}

/// Splits assistant markdown into alternating prose runs and custom fenced blocks.
/// Handles BOTH closed fences and in-progress unclosed streaming fences so `json-render`,
/// `openui`, `mermaid`, `typst`, `model3d`, `widget`, and runnable `cell` fences (both explicit
/// `run`/`cell` info tokens and React-parity `#|` / `//|` directive headers inside standard
/// runnable-language fences like `python`, `bash`, `sh`, `zsh`, `pwsh`) render cleanly.
pub(crate) fn split_assistant_segments(src: &str) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    let mut prose = String::new();
    let mut surface_ordinal: u32 = 0;

    let mut in_fence: Option<ActiveFence> = None;

    for raw_line in src.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);

        if let Some(active) = &mut in_fence {
            if is_fence_close(line, active.ch, active.len) {
                let finished = in_fence.take().unwrap();
                match finished.custom {
                    Some((kind, lang)) => {
                        let surface_index = if kind.is_surface_shakeable() {
                            let idx = surface_ordinal;
                            surface_ordinal += 1;
                            Some(idx)
                        } else {
                            None
                        };
                        out.push(Segment::CustomFence {
                            kind,
                            lang,
                            body: finished.buf,
                            closed: true,
                            surface_index,
                        });
                    }
                    None => {
                        if let Some(cell_lang) = finished.candidate_cell_lang
                            && cells::store::cell_of(&cell_lang, &finished.buf).is_some()
                        {
                            if !prose.trim().is_empty() {
                                out.push(Segment::Prose(std::mem::take(&mut prose)));
                            } else {
                                prose.clear();
                            }
                            out.push(Segment::CustomFence {
                                kind: CustomFenceKind::Cell,
                                lang: cell_lang,
                                body: finished.buf,
                                closed: true,
                                surface_index: None,
                            });
                        } else {
                            prose.push_str(&finished.open_line);
                            prose.push_str(&finished.buf);
                            prose.push_str(raw_line);
                        }
                    }
                }
            } else {
                active.buf.push_str(raw_line);
            }
            continue;
        }

        if let Some((f_ch, f_len, info)) = parse_fence_open(line) {
            if let Some((kind, lang)) = CustomFenceKind::from_info(info) {
                if !prose.trim().is_empty() {
                    out.push(Segment::Prose(std::mem::take(&mut prose)));
                } else {
                    prose.clear();
                }
                in_fence = Some(ActiveFence {
                    ch: f_ch,
                    len: f_len,
                    custom: Some((kind, lang)),
                    open_line: String::new(),
                    candidate_cell_lang: None,
                    buf: String::new(),
                });
            } else {
                // Ordinary code block — keep intact unless its body has a `#|` / `//|` cell header.
                let lang_token = info
                    .trim()
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_start_matches('.')
                    .to_ascii_lowercase();
                let candidate_cell_lang = if cells::store::lang_of(&lang_token).is_some() {
                    Some(lang_token)
                } else {
                    None
                };
                in_fence = Some(ActiveFence {
                    ch: f_ch,
                    len: f_len,
                    custom: None,
                    open_line: raw_line.to_string(),
                    candidate_cell_lang,
                    buf: String::with_capacity(64),
                });
            }
        } else {
            prose.push_str(raw_line);
        }
    }

    // Flush any unclosed fence at EOF (crucial while streaming!).
    if let Some(finished) = in_fence {
        match finished.custom {
            Some((kind, lang)) => {
                let surface_index = if kind.is_surface_shakeable() {
                    Some(surface_ordinal)
                } else {
                    None
                };
                out.push(Segment::CustomFence {
                    kind,
                    lang,
                    body: finished.buf,
                    closed: false,
                    surface_index,
                });
            }
            None => {
                if let Some(cell_lang) = finished.candidate_cell_lang
                    && cells::store::cell_of(&cell_lang, &finished.buf).is_some()
                {
                    if !prose.trim().is_empty() {
                        out.push(Segment::Prose(std::mem::take(&mut prose)));
                    } else {
                        prose.clear();
                    }
                    out.push(Segment::CustomFence {
                        kind: CustomFenceKind::Cell,
                        lang: cell_lang,
                        body: finished.buf,
                        closed: false,
                        surface_index: None,
                    });
                } else {
                    prose.push_str(&finished.open_line);
                    prose.push_str(&finished.buf);
                }
            }
        }
    }

    if !prose.trim().is_empty() {
        out.push(Segment::Prose(prose));
    }

    out
}

/// Fast check for whether `src` contains any custom fenced block (`json-render`, `openui`,
/// `mermaid`, `typst`, `model3d`, `widget`, runnable `cell`).
/// Avoids allocating segment strings on settled pure-prose replies so `rune::memo` can hit in O(1).
fn has_custom_fence(src: &str) -> bool {
    if !src.contains("```") && !src.contains("~~~") {
        return false;
    }
    let mut in_fence: Option<(u8, usize, Option<String>, String)> = None;
    for raw_line in src.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if let Some((f_ch, f_len, candidate_lang, buf)) = &mut in_fence {
            if is_fence_close(line, *f_ch, *f_len) {
                if let Some(cell_lang) = candidate_lang.as_deref()
                    && cells::store::cell_of(cell_lang, buf).is_some()
                {
                    return true;
                }
                in_fence = None;
            } else if candidate_lang.is_some() {
                buf.push_str(raw_line);
            }
            continue;
        }
        if let Some((f_ch, f_len, info)) = parse_fence_open(line) {
            if CustomFenceKind::from_info(info).is_some() {
                return true;
            }
            let lang_token = info
                .trim()
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_start_matches('.')
                .to_ascii_lowercase();
            let candidate = if cells::store::lang_of(&lang_token).is_some() {
                Some(lang_token)
            } else {
                None
            };
            in_fence = Some((f_ch, f_len, candidate, String::new()));
        }
    }
    if let Some((_, _, Some(cell_lang), buf)) = in_fence
        && cells::store::cell_of(&cell_lang, &buf).is_some()
    {
        return true;
    }
    false
}

fn build_prose_markdown(
    prose: &str,
    md_key: String,
    streaming: bool,
    search_query: Option<&str>,
    cx: &Cx<State>,
) -> El {
    let mut md = Markdown::new(prose)
        .key(md_key)
        .streaming(streaming)
        .selectable(true)
        .scroll_wide(true)
        .wrap_anywhere(true)
        .on_link_key("theuth-href")
        .on_link_tx::<State>(|st, href, tx| {
            citations::open_theuth_href(st, href, tx);
        });

    if let Some(q) = search_query {
        let hits = markdown::find(prose, q, Case::Insensitive);
        if !hits.is_empty() {
            md = md.highlights(hits);
        }
    }

    md.build(&kit(cx))
}

// ---------------------------------------------------------------------------
// Frozen seam: `view`
// ---------------------------------------------------------------------------

/// Renders an `EntryKind::Assistant` reply (`MessageAssistant.tsx`).
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let EntryKind::Assistant {
        text: raw_text,
        streaming,
        model,
        stop_reason: _,
        usage,
        stamp,
    } = &entry.kind
    else {
        return el().key(format!(
            "session/{}/assistant-wrong/{}",
            ctx.session_id, entry.id
        ));
    };

    let t = tok(cx);
    let dark = cx.system_dark();
    let search_query = s
        .session
        .slices
        .get(ctx.session_id)
        .filter(|sl| sl.search_open && !sl.search_query.trim().is_empty())
        .map(|sl| sl.search_query.as_str());

    let stack = if !*streaming
        && !has_custom_fence(raw_text)
        && !raw_text.contains("](theuth://")
    {
        // Settled pure-prose reply: memoize the entire body stack in O(1) across commits.
        // Do NOT set `.key(...)` on the root returned by `rune::memo` (memo sets it to `memo_id`).
        let memo_id = format!(
            "session/{}/{}/assistant-body/{}",
            ctx.session_id, ctx.pane_leaf, entry.id
        );
        let version = (
            ctx.session_id,
            entry.id.as_str(),
            raw_text.len(),
            citations::key_hash(raw_text),
            search_query,
            dark,
        );
        rune::memo(memo_id, version, || {
            let mut body = col().w_full().min_w(0.0).gap(8.0);
            if !raw_text.trim().is_empty() {
                let md_key = format!("session/{}/asst-md/{}/0", ctx.session_id, entry.id);
                body = body.child(
                    el()
                        .key(format!(
                            "session/{}/{}/asst-prose/{}/0",
                            ctx.session_id, ctx.pane_leaf, entry.id
                        ))
                        .w_full()
                        .min_w(0.0)
                        .child(build_prose_markdown(raw_text, md_key, false, search_query, cx)),
                );
            }
            body
        })
    } else {
        let segments = split_assistant_segments(raw_text);
        let mut stack = col()
            .key(format!(
                "session/{}/{}/assistant-body/{}",
                ctx.session_id, ctx.pane_leaf, entry.id
            ))
            .w_full()
            .min_w(0.0)
            .gap(8.0);

        let seg_count = segments.len();
        for (idx, seg) in segments.into_iter().enumerate() {
            let is_last = idx + 1 == seg_count;
            match seg {
                Segment::Prose(prose) => {
                    let md_key = format!("session/{}/asst-md/{}/{idx}", ctx.session_id, entry.id);
                    let prose_streaming = *streaming && is_last;
                    if !prose_streaming {
                        let memo_id = format!(
                            "session/{}/{}/asst-prose/{}/{idx}",
                            ctx.session_id, ctx.pane_leaf, entry.id
                        );
                        let version = (
                            ctx.session_id,
                            entry.id.as_str(),
                            idx,
                            prose.len(),
                            citations::key_hash(&prose),
                            search_query,
                            dark,
                        );
                        let prose_el = rune::memo(memo_id, version, || {
                            el().w_full().min_w(0.0).child(build_prose_markdown(
                                &prose,
                                md_key,
                                false,
                                search_query,
                                cx,
                            ))
                        });
                        stack = stack.child(prose_el);
                    } else {
                        stack = stack.child(
                            el()
                                .key(format!(
                                    "session/{}/{}/asst-prose/{}/{idx}",
                                    ctx.session_id, ctx.pane_leaf, entry.id
                                ))
                                .w_full()
                                .min_w(0.0)
                                .child(build_prose_markdown(
                                    &prose,
                                    md_key,
                                    true,
                                    search_query,
                                    cx,
                                )),
                        );
                    }
                }
                Segment::CustomFence {
                    kind,
                    lang,
                    body,
                    closed,
                    surface_index,
                } => {
                    let fence_key = format!(
                        "session/{}/asst-fence/{}/{idx}",
                        ctx.session_id, entry.id
                    );
                    let fence_streaming = *streaming && !closed;
                    let rendered = match kind {
                        CustomFenceKind::JsonRender => surface::view_json_render_fence(
                            s,
                            cx,
                            &fence_key,
                            &body,
                            fence_streaming,
                            ctx.session_id,
                        ),
                        CustomFenceKind::OpenUi => surface::openui::view_openui_fence(
                            s,
                            cx,
                            &fence_key,
                            &body,
                            fence_streaming,
                            ctx.session_id,
                        ),
                        CustomFenceKind::Mermaid => {
                            mermaid_card::view(s, cx, &fence_key, &body, ctx.session_id)
                        }
                        CustomFenceKind::Typst => {
                            typst_card::view(s, cx, &fence_key, &body, ctx.session_id)
                        }
                        CustomFenceKind::Model3d => model3d_card::view_fence(
                            s,
                            cx,
                            &fence_key,
                            &body,
                            fence_streaming,
                            false,
                            None,
                            ctx.session_id,
                        ),
                        CustomFenceKind::Widget => {
                            if let Ok(spec) = serde_json::from_str::<serde_json::Value>(&body) {
                                surface::widgets::view_widget(
                                    s,
                                    cx,
                                    &fence_key,
                                    &spec,
                                    ctx.session_id,
                                )
                            } else {
                                // Streaming partial JSON for a widget — render placeholder until valid
                                row()
                                    .key(format!("{fence_key}/loading"))
                                    .w_full()
                                    .min_w(0.0)
                                    .padding(10.0)
                                    .radius(radius::MD)
                                    .fill(t.bg_layer_1)
                                    .border(1.0, t.border_subtle)
                                    .items_center()
                                    .gap(6.0)
                                    .child(icons::sparkles(12.0, t.fg_accent))
                                    .child(
                                        text(if fence_streaming {
                                            "Rendering widget…"
                                        } else {
                                            "Invalid widget spec"
                                        })
                                        .font(text_xs(weight::NORMAL))
                                        .color(t.fg_tertiary),
                                    )
                            }
                        }
                        CustomFenceKind::Cell => {
                            cells::view_fence(s, cx, &fence_key, &lang, &body, ctx.session_id)
                        }
                    };

                    let wrapped = if let Some(sf_idx) = surface_index {
                        chrome::view_shake_fence_wrapper(
                            s,
                            cx,
                            ctx.session_id,
                            &entry.id,
                            entry.seq,
                            sf_idx,
                            kind.label(),
                            ctx.read_only,
                            *streaming,
                            rendered,
                        )
                    } else {
                        rendered
                    };

                    stack = stack.child(
                        el()
                            .key(format!("{fence_key}/wrap"))
                            .w_full()
                            .min_w(0.0)
                            .child(wrapped),
                    );
                }
            }
        }

        // Trailing blinking accent caret while streaming (`2×14` pt `t.fg_accent`)
        if *streaming {
            let caret = el()
                .key(format!(
                    "session/{}/asst-caret/{}",
                    ctx.session_id, entry.id
                ))
                .size(2.0, 14.0)
                .radius(1.0)
                .fill(t.fg_accent);
            let caret = if rune::is_headless() {
                caret
            } else {
                caret.looping(LoopSpec::opacity(1.0, 0.0, 0.0, 1.0))
            };
            stack = stack.child(row().items_center().pt(2.0).child(caret));
        }

        // References footer when `theuth://` links exist in the reply
        let cite_hrefs = citations::collect_citations(raw_text);
        if !cite_hrefs.is_empty() {
            stack = stack.child(citations::view_references_footer(
                s,
                cx,
                &format!("session/{}/asst/{}", ctx.session_id, entry.id),
                &cite_hrefs,
            ));
        }

        stack
    };

    // Footer row: hover action bar (Copy markdown, Speak, Fork, Remove) + Stamp
    let stamp_label = chrome::assistant_stamp_label(
        model.as_deref(),
        usage.as_ref(),
        stamp.as_deref(),
        entry.ts_ms,
    );

    let mut root = col()
        .key(format!("session/{}/asst-msg/{}", ctx.session_id, entry.id))
        .w_full()
        .min_w(0.0)
        .py(6.0)
        .hover_group()
        .child(stack);

    if !*streaming {
        let copy_md = raw_text.clone();
        let sid_speak = ctx.session_id.to_string();
        let sid_fork = ctx.session_id.to_string();
        let seq = entry.seq;

        let mut footer = row()
            .key(format!(
                "session/{}/asst-footer/{}",
                ctx.session_id, entry.id
            ))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(4.0)
            .mt(4.0);

        let mut action_btns = row()
            .items_center()
            .gap(2.0)
            .group_opacity(0.0, 1.0)
            .child(asst_icon_btn(
                &t,
                format!("session/{}/asst-copy/{}", ctx.session_id, entry.id),
                "Copy markdown",
                icons::copy(12.0, t.fg_tertiary),
                move |_st: &mut State, tx: &mut Tx| {
                    tx.copy(copy_md.clone());
                },
            ))
            .child(asst_icon_btn(
                &t,
                format!("session/{}/asst-speak/{}", ctx.session_id, entry.id),
                "Read aloud",
                icons::volume_2(12.0, t.fg_tertiary),
                move |st: &mut State, _tx: &mut Tx| {
                    let turn = seq.map(SpeakLastTurn::Int);
                    st.rpc.call::<SessionSpeakLast>(
                        (sid_speak.clone(), turn),
                        |_st, _res, _tx| {},
                    );
                },
            ));

        if !ctx.read_only
            && let Some(msg_seq) = seq
        {
            action_btns = action_btns
                .child(asst_icon_btn(
                    &t,
                    format!("session/{}/asst-fork/{}", ctx.session_id, entry.id),
                    "Fork conversation here",
                    icons::git_fork(12.0, t.fg_tertiary),
                    move |st: &mut State, _tx: &mut Tx| {
                        st.rpc.call::<ForkSession>(
                            (sid_fork.clone(), Some(msg_seq), None),
                            |st, res, tx| {
                                if let Ok(new_id) = res {
                                    crate::app::navigate(st, Route::Session(new_id), tx);
                                }
                            },
                        );
                    },
                ))
                .child(chrome::view_remove_button(
                    &t,
                    format!("session/{}/asst-rm/{}", ctx.session_id, entry.id),
                    ctx.session_id,
                    msg_seq,
                    "Remove reply from context",
                ));
        }

        footer = footer.child(action_btns).child(spacer());
        if !stamp_label.is_empty() {
            footer = footer.child(chrome::view_stamp(s, cx, &stamp_label));
        }
        root = root.child(footer);
    }

    root
}

fn asst_icon_btn(
    t: &Tok,
    key: String,
    tooltip: &str,
    icon: El,
    handler: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    el()
        .key(key)
        .role("button")
        .label(tooltip)
        .size(24.0, 24.0)
        .center()
        .radius(radius::SM)
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .help(tooltip)
        .child(icon)
        .on_press(handler)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_pipe_header_promotes_standard_code_fence_to_cell() {
        let md = "Intro text.\n\n```python\n#| name: cells-system-python\n#| label: Check Python\nprint(1 + 1)\n```\n\nTrailing text.\n";
        let segs = split_assistant_segments(md);
        assert_eq!(segs.len(), 3);
        assert!(matches!(&segs[0], Segment::Prose(p) if p.contains("Intro text.")));
        match &segs[1] {
            Segment::CustomFence {
                kind,
                lang,
                body,
                closed,
                surface_index,
            } => {
                assert_eq!(*kind, CustomFenceKind::Cell);
                assert_eq!(lang, "python");
                assert!(body.contains("#| name: cells-system-python"));
                assert!(*closed);
                assert_eq!(*surface_index, None);
            }
            other => panic!("expected CustomFence::Cell, got {other:?}"),
        }
        assert!(matches!(&segs[2], Segment::Prose(p) if p.contains("Trailing text.")));
    }

    #[test]
    fn ordinary_code_fence_without_hash_pipe_remains_prose() {
        let md = "Plain snippet:\n\n```python\nprint(1 + 1)\n```\n";
        let segs = split_assistant_segments(md);
        assert_eq!(segs.len(), 1);
        assert!(matches!(&segs[0], Segment::Prose(p) if p.contains("```python\nprint(1 + 1)")));
    }
}
