//! Syntax-highlighted code block (`rune_kit::CodeView` / `CodeEditor`), language picker,
//! clipboard copy, and live diagram preview (`mermaid`, `json-render`, `typst`).
//!
//! Ports `crates/desktop/ui/src/components/editor/CodeBlock.tsx`
//! and `crates/desktop/ui/src/components/editor/codeLanguages.ts`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use rune::{Cursor, Cx, El, Key, KeyEvent, TextStyle, Tx, col, row, text};
use rune_kit::CodeView;

use crate::app::State;
use crate::icons;
use crate::session::{mermaid_card, surface, typst_card};
use crate::theme::{font, radius, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit;
use crate::ui::{ButtonSize, ButtonVariant, SelectOption, button, select};
use crate::viewers::editor::blocks::{self, DocBlock, DocBlockKind};

/// Diagram renderer kinds supported inline by code blocks (`diagramOf` in `codeLanguages.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagramKind {
    Mermaid,
    JsonRender,
    Typst,
}

/// Supported language catalog matching `codeLanguages.ts`.
pub const CODE_LANGUAGES: &[(&str, &str)] = &[
    ("text", "Plain Text"),
    ("mermaid", "Mermaid"),
    ("json-render", "UI Spec (json-render)"),
    ("typst", "Typst"),
    ("rust", "Rust"),
    ("typescript", "TypeScript"),
    ("tsx", "TSX"),
    ("javascript", "JavaScript"),
    ("jsx", "JSX"),
    ("python", "Python"),
    ("bash", "Bash"),
    ("sh", "Shell"),
    ("json", "JSON"),
    ("yaml", "YAML"),
    ("toml", "TOML"),
    ("sql", "SQL"),
    ("html", "HTML"),
    ("css", "CSS"),
    ("markdown", "Markdown"),
    ("go", "Go"),
    ("c", "C"),
    ("cpp", "C++"),
    ("java", "Java"),
    ("swift", "Swift"),
    ("diff", "Diff"),
];

/// Map a language alias to its canonical key (`canonicalLanguage`).
pub fn canonical_language(raw: &str) -> &str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "plain" | "plaintext" | "txt" | "text" => "text",
        "mmd" | "mermaid" => "mermaid",
        "json-render" | "json_render" | "jsonrender" | "spec" => "json-render",
        "typ" | "typst" => "typst",
        "rs" | "rust" => "rust",
        "ts" | "typescript" => "typescript",
        "tsx" => "tsx",
        "js" | "javascript" => "javascript",
        "jsx" => "jsx",
        "py" | "python" => "python",
        "sh" | "zsh" | "shell" => "sh",
        "bash" => "bash",
        "json" | "jsonc" => "json",
        "yml" | "yaml" => "yaml",
        "toml" => "toml",
        "sql" => "sql",
        "html" | "xml" => "html",
        "css" | "scss" => "css",
        "md" | "markdown" => "markdown",
        "go" | "golang" => "go",
        "c" => "c",
        "cc" | "cxx" | "cpp" | "c++" => "cpp",
        "java" => "java",
        "swift" => "swift",
        "diff" | "patch" => "diff",
        _ => "text",
    }
}

/// Detect whether `lang` renders as a live diagram/visual card (`diagramOf`).
pub fn diagram_of(lang: &str) -> Option<DiagramKind> {
    match canonical_language(lang) {
        "mermaid" => Some(DiagramKind::Mermaid),
        "json-render" => Some(DiagramKind::JsonRender),
        "typst" => Some(DiagramKind::Typst),
        _ => None,
    }
}

pub fn language_label(lang: &str) -> &'static str {
    let canon = canonical_language(lang);
    CODE_LANGUAGES
        .iter()
        .find(|(id, _)| *id == canon)
        .map(|(_, label)| *label)
        .unwrap_or("Plain Text")
}

thread_local! {
    /// Block keys currently showing source editor instead of live diagram preview.
    static EDITING_SOURCE: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// Timestamp (epoch secs) until which a block's Copy button shows "Copied".
    static COPIED_UNTIL: RefCell<HashMap<String, f64>> = RefCell::new(HashMap::new());
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn block_key(doc_id: &str, block_id: &str) -> String {
    format!("{doc_id}::{block_id}")
}

fn is_editing_source(k: &str) -> bool {
    EDITING_SOURCE.with(|s| s.borrow().contains(k))
}

fn set_editing_source(s: &mut State, k: &str, editing: bool, tx: &mut Tx) {
    EDITING_SOURCE.with(|set| {
        if editing {
            set.borrow_mut().insert(k.to_owned());
        } else {
            set.borrow_mut().remove(k);
        }
    });
    let rev = s.ui.highlighted_index("editor-code-rev");
    s.ui.set_highlighted_index("editor-code-rev", rev.wrapping_add(1));
    tx.instant();
}

fn is_copied(k: &str) -> bool {
    let now = now_secs();
    COPIED_UNTIL.with(|m| m.borrow().get(k).copied().map(|u| now < u).unwrap_or(false))
}

fn mark_copied(s: &mut State, k: &str, tx: &mut Tx) {
    let until = now_secs() + 1.6;
    COPIED_UNTIL.with(|m| {
        m.borrow_mut().insert(k.to_owned(), until);
    });
    let rev = s.ui.highlighted_index("editor-code-rev");
    s.ui.set_highlighted_index("editor-code-rev", rev.wrapping_add(1));
    tx.instant();
}

/// Frozen seam (`CONTRACT.md`): render code block or live diagram card with language picker and copy.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, block: &DocBlock, editable: bool) -> El {
    let _rev = s.ui.highlighted_index("editor-code-rev");
    let t = tok(cx);
    let raw_lang = match &block.kind {
        DocBlockKind::CodeBlock { language } => language.as_str(),
        _ => "text",
    };
    let canon_lang = canonical_language(raw_lang);
    let diagram = diagram_of(canon_lang);
    let bkey = block_key(doc_id, &block.id);
    let editing_src = is_editing_source(&bkey);
    let copied = is_copied(&bkey);
    let is_focused = s
        .viewers
        .editor
        .docs
        .get(doc_id)
        .and_then(|d| d.focused_block_id.as_deref())
        == Some(block.id.as_str());

    // 1. Live diagram preview when diagram language & not editing source & non-empty
    if let Some(dk) = diagram {
        if !editing_src && !block.text.trim().is_empty() {
            return view_diagram_preview(s, cx, doc_id, block, dk, editable, &bkey, copied);
        }
    }

    // 2. Code card with language picker, Preview toggle (for diagrams), Copy, and CodeView/editor
    let mut header = row()
        .key(format!("editor-code-hdr-{doc_id}-{}", block.id))
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .px(10.0)
        .py(6.0)
        .bg(t.bg_layer_2);

    if editable {
        let opts: Vec<SelectOption> = CODE_LANGUAGES
            .iter()
            .map(|(id, label)| SelectOption::new(*id, *label))
            .collect();
        let d_lang = doc_id.to_owned();
        let b_lang = block.id.clone();
        header = header.child(select(
            s,
            cx,
            format!("editor-code-lang-{doc_id}-{}", block.id),
            Some(canon_lang),
            opts,
            move |s2, next_lang, tx| {
                blocks::update_code_language(s2, &d_lang, &b_lang, next_lang, tx);
            },
        ));
    } else {
        header = header.child(text(
            language_label(canon_lang),
            text_xs_mono(weight::MEDIUM),
            t.fg_secondary,
        ));
    }

    let mut actions = row().items_center().gap(4.0);

    if diagram.is_some() && !block.text.trim().is_empty() {
        let bk_prev = bkey.clone();
        actions = actions.child(
            button(cx, "Preview", ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("editor-code-preview-{doc_id}-{}", block.id))
                .on_press(move |s2: &mut State, tx: &mut Tx| {
                    set_editing_source(s2, &bk_prev, false, tx);
                }),
        );
    }

    let copy_text = block.text.clone();
    let bk_copy = bkey.clone();
    actions = actions.child(
        button(
            cx,
            row()
                .items_center()
                .gap(4.0)
                .child(if copied {
                    icons::check(12.0, t.status_success_fg)
                } else {
                    icons::copy(12.0, t.fg_secondary)
                })
                .child(text(
                    if copied { "Copied" } else { "Copy" },
                    text_xs(weight::NORMAL),
                    if copied {
                        t.status_success_fg
                    } else {
                        t.fg_secondary
                    },
                )),
            ButtonVariant::Ghost,
            ButtonSize::Xs,
        )
        .key(format!("editor-code-copy-{doc_id}-{}", block.id))
        .on_press(move |s2: &mut State, tx: &mut Tx| {
            tx.copy(copy_text.clone());
            mark_copied(s2, &bk_copy, tx);
        }),
    );

    header = header.child(actions);

    let kit = theme_kit::kit(cx);
    let code_style = TextStyle::new(12.5, weight::NORMAL)
        .lh(19.0)
        .family(font::MONO);

    let code_display = if block.text.is_empty() && editable {
        col()
            .w_full()
            .px(12.0)
            .py(10.0)
            .child(text(
                "Type code…",
                text_xs_mono(weight::NORMAL),
                t.fg_tertiary,
            ))
    } else {
        let cv = CodeView::new(&block.text)
            .language(canon_lang)
            .style(code_style)
            .line_numbers(true)
            .wrap(false)
            .selectable(true)
            .plain()
            .pad_y(8.0)
            .build(&kit);
        col().w_full().min_w(0.0).child(cv)
    };

    let body_key = format!("editor-code-body-{doc_id}-{}", block.id);
    let mut body = col()
        .key(body_key.clone())
        .w_full()
        .min_w(0.0)
        .child(code_display);

    if editable {
        let d_press = doc_id.to_owned();
        let b_press = block.id.clone();
        let bk_focus = body_key.clone();
        let d_key = doc_id.to_owned();
        let b_key = block.id.clone();
        let d_paste = doc_id.to_owned();
        let b_paste = block.id.clone();
        let cur_text_key = block.text.clone();
        let cur_text_paste = block.text.clone();
        let bk_esc = bkey.clone();
        let is_diagram = diagram.is_some();

        body = body
            .focusable(true)
            .cursor(Cursor::Text)
            .on_press(move |s2: &mut State, tx: &mut Tx| {
                let inst = s2.viewers.editor.docs.entry(d_press.clone()).or_default();
                inst.focused_block_id = Some(b_press.clone());
                tx.focus(bk_focus.clone(), false);
            })
            .on_paste(move |s2: &mut State, pasted: &str, tx: &mut Tx| {
                let mut next = cur_text_paste.clone();
                next.push_str(pasted);
                blocks::update_block_text(s2, &d_paste, &b_paste, next, tx);
            })
            .on_key(move |s2: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
                Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                    let mut next = cur_text_key.clone();
                    next.push_str(ch);
                    blocks::update_block_text(s2, &d_key, &b_key, next, tx);
                    true
                }
                Key::Enter => {
                    let mut next = cur_text_key.clone();
                    next.push('\n');
                    blocks::update_block_text(s2, &d_key, &b_key, next, tx);
                    true
                }
                Key::Tab => {
                    let mut next = cur_text_key.clone();
                    next.push_str("  ");
                    blocks::update_block_text(s2, &d_key, &b_key, next, tx);
                    true
                }
                Key::Backspace => {
                    let mut next = cur_text_key.clone();
                    if next.pop().is_some() {
                        blocks::update_block_text(s2, &d_key, &b_key, next, tx);
                    }
                    true
                }
                Key::Escape => {
                    if is_diagram {
                        set_editing_source(s2, &bk_esc, false, tx);
                    }
                    tx.blur();
                    true
                }
                _ => false,
            });
    }

    let mut card = col()
        .key(format!("editor-code-{doc_id}-{}", block.id))
        .w_full()
        .min_w(0.0)
        .radius(radius::LG)
        .bg(t.bg_layer_1)
        .border(1.0, if is_focused { t.ring } else { t.border_subtle })
        .clip_rounded(radius::LG)
        .child(header)
        .child(body);

    if is_focused && editable {
        card = card.child(
            row()
                .w_full()
                .px(10.0)
                .py(4.0)
                .bg(t.bg_layer_2)
                .items_center()
                .justify_between()
                .child(text(
                    "Editing code block · Esc to finish",
                    text_xs(weight::NORMAL),
                    t.fg_tertiary,
                ))
                .child(text(
                    format!("{} lines", block.text.lines().count().max(1)),
                    text_xs_mono(weight::NORMAL),
                    t.fg_tertiary,
                )),
        );
    }

    card
}

#[allow(clippy::too_many_arguments)]
fn view_diagram_preview(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    block: &DocBlock,
    kind: DiagramKind,
    editable: bool,
    bkey: &str,
    copied: bool,
) -> El {
    let t = tok(cx);
    let card_key = format!("editor-diag-{doc_id}-{}", block.id);
    let rendered = match kind {
        DiagramKind::Mermaid => mermaid_card::view(s, cx, &card_key, &block.text, ""),
        DiagramKind::Typst => typst_card::view(s, cx, &card_key, &block.text, ""),
        DiagramKind::JsonRender => {
            surface::view_json_render_fence(s, cx, &card_key, &block.text, false, "")
        }
    };

    let kind_label = match kind {
        DiagramKind::Mermaid => "Mermaid",
        DiagramKind::Typst => "Typst",
        DiagramKind::JsonRender => "UI Spec",
    };

    let mut toolbar = row()
        .w_full()
        .items_center()
        .justify_between()
        .px(10.0)
        .py(5.0)
        .bg(t.bg_layer_2)
        .child(text(kind_label, text_xs_mono(weight::MEDIUM), t.fg_secondary));

    let mut right = row().items_center().gap(4.0).group_opacity(0.65, 1.0);
    if editable {
        let bk_ed = bkey.to_owned();
        right = right.child(
            button(
                cx,
                row()
                    .items_center()
                    .gap(4.0)
                    .child(icons::code(12.0, t.fg_secondary))
                    .child(text("Edit source", text_xs(weight::NORMAL), t.fg_secondary)),
                ButtonVariant::Ghost,
                ButtonSize::Xs,
            )
            .key(format!("editor-diag-edit-{doc_id}-{}", block.id))
            .on_press(move |s2: &mut State, tx: &mut Tx| {
                set_editing_source(s2, &bk_ed, true, tx);
            }),
        );
    }

    let copy_src = block.text.clone();
    let bk_cp = bkey.to_owned();
    right = right.child(
        button(
            cx,
            row()
                .items_center()
                .gap(4.0)
                .child(if copied {
                    icons::check(12.0, t.status_success_fg)
                } else {
                    icons::copy(12.0, t.fg_secondary)
                })
                .child(text(
                    if copied { "Copied" } else { "Copy" },
                    text_xs(weight::NORMAL),
                    if copied {
                        t.status_success_fg
                    } else {
                        t.fg_secondary
                    },
                )),
            ButtonVariant::Ghost,
            ButtonSize::Xs,
        )
        .key(format!("editor-diag-copy-{doc_id}-{}", block.id))
        .on_press(move |s2: &mut State, tx: &mut Tx| {
            tx.copy(copy_src.clone());
            mark_copied(s2, &bk_cp, tx);
        }),
    );

    toolbar = toolbar.child(right);

    col()
        .key(format!("editor-code-{doc_id}-{}", block.id))
        .w_full()
        .min_w(0.0)
        .radius(radius::LG)
        .bg(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .clip_rounded(radius::LG)
        .hover_group()
        .child(toolbar)
        .child(col().w_full().min_w(0.0).p(8.0).child(rendered))
}
