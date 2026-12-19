//! Keyboard shortcuts for the document block editor: formatting marks (`⌘B/I/U/E/⇧X/K`),
//! undo/redo (`⌘Z`/`⌘⇧Z`), indent/outdent (`Tab`/`Shift+Tab`), slash & `[[` popup navigation,
//! plain-paste tracking (`⌘⇧V`), and shortcut display formatting.
//!
//! Ports `crates/desktop/ui/src/components/editor/editorShortcuts.ts`.

use std::cell::RefCell;
use std::collections::HashMap;

use rune::{Key, KeyEvent, Tx};

use crate::app::State;
use crate::viewers::editor::{blocks, note_links};

/// Shortcut display formatter matching `formatEditorShortcut` in `editorShortcuts.ts`.
pub fn format_editor_shortcut(mac: bool, key: &str) -> String {
    let mod_str = if mac { "⌘" } else { "Ctrl+" };
    let shift_str = if mac { "⇧" } else { "Shift+" };
    let alt_str = if mac { "⌥" } else { "Alt+" };
    key.replace("Mod+", mod_str)
        .replace("Shift+", shift_str)
        .replace("Alt+", alt_str)
}

/// Detect `⌘⇧V` / `Ctrl+Shift+V` plain-text paste chord (`isPlainPasteKey`).
pub fn is_plain_paste_key(ev: &KeyEvent) -> bool {
    ev.mods.shift && (ev.is_command('v') || (ev.mods.ctrl && matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("v"))))
}

/// Short-window tracker so a paste immediately following `⌘⇧V` strips rich formatting
/// (`createPlainPasteTracker` in `editorShortcuts.ts`).
#[derive(Clone, Debug, Default)]
pub struct PlainPasteTracker {
    armed_until_s: f64,
}

impl PlainPasteTracker {
    pub const WINDOW_S: f64 = 0.5;

    pub fn arm(&mut self, now_s: f64) {
        self.armed_until_s = now_s + Self::WINDOW_S;
    }

    pub fn consume(&mut self, now_s: f64) -> bool {
        if now_s <= self.armed_until_s {
            self.armed_until_s = 0.0;
            true
        } else {
            false
        }
    }
}

/// Inline `⌘K` link prompt state per document (`LinkPopoverTrigger`).
#[derive(Clone, Debug, Default)]
pub struct LinkPromptState {
    pub open: bool,
    pub block_id: String,
    pub url_draft: String,
}

thread_local! {
    static PLAIN_PASTE: RefCell<PlainPasteTracker> = RefCell::new(PlainPasteTracker::default());
    static LINK_PROMPTS: RefCell<HashMap<String, LinkPromptState>> = RefCell::new(HashMap::new());
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn consume_plain_paste() -> bool {
    let now = now_secs();
    PLAIN_PASTE.with(|t| t.borrow_mut().consume(now))
}

pub fn link_prompt_state(doc_id: &str) -> LinkPromptState {
    LINK_PROMPTS.with(|m| m.borrow().get(doc_id).cloned().unwrap_or_default())
}

pub fn set_link_prompt(s: &mut State, doc_id: &str, state: LinkPromptState, tx: &mut Tx) {
    LINK_PROMPTS.with(|m| {
        m.borrow_mut().insert(doc_id.to_owned(), state);
    });
    let rev = s.ui.highlighted_index("editor-link-prompt-rev");
    s.ui.set_highlighted_index("editor-link-prompt-rev", rev.wrapping_add(1));
    tx.instant();
}

pub fn close_link_prompt(s: &mut State, doc_id: &str, tx: &mut Tx) {
    set_link_prompt(s, doc_id, LinkPromptState::default(), tx);
}

/// Find the currently focused editor document ID (if any).
pub fn active_editor_doc_id(s: &State) -> Option<String> {
    s.viewers
        .editor
        .docs
        .iter()
        .find(|(_, inst)| inst.focused_block_id.is_some())
        .map(|(id, _)| id.clone())
}

/// Apply an inline formatting mark toggle (`**`, `*`, `<u>..</u>`, `` ` ``, `~~`, `==`)
/// to the focused block's active selection range (or whole block text if collapsed).
pub fn toggle_mark_on_focused(
    s: &mut State,
    doc_id: &str,
    mark: &str,
    open: &str,
    close: &str,
    tx: &mut Tx,
) -> bool {
    let (block_id, sel_range) = match s.viewers.editor.docs.get(doc_id) {
        Some(inst) => match &inst.focused_block_id {
            Some(bid) => (bid.clone(), inst.selection_range),
            None => return false,
        },
        None => return false,
    };

    let flat = blocks::flatten_blocks(&blocks::cached_blocks(s, doc_id));
    let Some(block) = flat.iter().find(|b| b.id == block_id) else {
        return false;
    };
    if !blocks::is_text_editable_kind(&block.kind) {
        return false;
    }

    let effective_range = match sel_range {
        Some((a, b)) if a != b => Some((a, b)),
        _ => None,
    };
    let (next_text, next_range) =
        blocks::toggle_inline_mark_in_text(&block.text, effective_range, open, close);

    if let Some(inst) = s.viewers.editor.docs.get_mut(doc_id) {
        inst.selection_range = Some(next_range);
        match mark {
            "bold" => inst.active_marks.bold = !inst.active_marks.bold,
            "italic" => inst.active_marks.italic = !inst.active_marks.italic,
            "strike" => inst.active_marks.strike = !inst.active_marks.strike,
            "code" => inst.active_marks.code = !inst.active_marks.code,
            "highlight" => inst.active_marks.highlight = !inst.active_marks.highlight,
            _ => {}
        }
    }

    blocks::update_block_text(s, doc_id, &block_id, next_text, tx);
    true
}

/// Frozen seam (`CONTRACT.md`): window-level editor shortcut handler invoked by `editor::on_key`.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    // 1. Lightbox Escape dismissal takes highest priority.
    if s.viewers.editor.lightbox.open && matches!(k.key, Key::Escape) {
        s.viewers.editor.lightbox.open = false;
        tx.instant();
        return true;
    }

    // 2. Find active editor document.
    let Some(doc_id) = active_editor_doc_id(s) else {
        return false;
    };
    let focused_block = s
        .viewers
        .editor
        .docs
        .get(&doc_id)
        .and_then(|d| d.focused_block_id.clone());

    // 3. Plain-paste chord tracking (`⌘⇧V`).
    if is_plain_paste_key(k) {
        let now = now_secs();
        PLAIN_PASTE.with(|t| t.borrow_mut().arm(now));
        return false; // Let OS paste proceed; paste handler checks `consume_plain_paste()`.
    }

    // 4. `[[` note-link popover keyboard navigation.
    if note_links::handle_popup_key(s, &doc_id, &k.key, tx) {
        return true;
    }

    // 5. `/` slash-command popover keyboard navigation.
    let slash_open = s
        .viewers
        .editor
        .docs
        .get(&doc_id)
        .map(|d| d.slash_menu_open)
        .unwrap_or(false);
    if slash_open {
        let query = s
            .viewers
            .editor
            .docs
            .get(&doc_id)
            .map(|d| d.slash_query.clone())
            .unwrap_or_default();
        let items = blocks::filter_slash_items(&query);
        let len = items.len();

        match &k.key {
            Key::Escape => {
                if let Some(inst) = s.viewers.editor.docs.get_mut(&doc_id) {
                    inst.slash_menu_open = false;
                    inst.slash_query.clear();
                    inst.slash_index = 0;
                }
                tx.instant();
                return true;
            }
            Key::Down if len > 0 => {
                if let Some(inst) = s.viewers.editor.docs.get_mut(&doc_id) {
                    inst.slash_index = (inst.slash_index + 1) % len;
                }
                tx.instant();
                return true;
            }
            Key::Up if len > 0 => {
                if let Some(inst) = s.viewers.editor.docs.get_mut(&doc_id) {
                    inst.slash_index = if inst.slash_index == 0 {
                        len - 1
                    } else {
                        inst.slash_index - 1
                    };
                }
                tx.instant();
                return true;
            }
            Key::Enter | Key::Tab if len > 0 => {
                let idx = s
                    .viewers
                    .editor
                    .docs
                    .get(&doc_id)
                    .map(|d| d.slash_index.min(len - 1))
                    .unwrap_or(0);
                let cmd_id = items[idx].id;
                if let Some(bid) = focused_block {
                    blocks::apply_slash_command(s, &doc_id, &bid, cmd_id, tx);
                }
                return true;
            }
            _ => {}
        }
    }

    // 6. Undo / Redo (`⌘Z` / `⌘⇧Z` / `⌘Y`)
    if k.is_command('z') {
        if k.mods.shift {
            return blocks::redo(s, &doc_id, tx);
        }
        return blocks::undo(s, &doc_id, tx);
    }
    if k.is_command('y') {
        return blocks::redo(s, &doc_id, tx);
    }

    // 7. Inline formatting shortcuts (`⌘B`, `⌘I`, `⌘U`, `⌘E`, `⌘⇧X`, `⌘⇧H`, `⌘K`)
    if k.is_command('b') && !k.mods.shift {
        return toggle_mark_on_focused(s, &doc_id, "bold", "**", "**", tx);
    }
    if k.is_command('i') && !k.mods.shift {
        return toggle_mark_on_focused(s, &doc_id, "italic", "*", "*", tx);
    }
    if k.is_command('u') && !k.mods.shift {
        return toggle_mark_on_focused(s, &doc_id, "underline", "<u>", "</u>", tx);
    }
    if k.is_command('e') && !k.mods.shift {
        return toggle_mark_on_focused(s, &doc_id, "code", "`", "`", tx);
    }
    if k.is_command('x') && k.mods.shift {
        return toggle_mark_on_focused(s, &doc_id, "strike", "~~", "~~", tx);
    }
    if k.is_command('h') && k.mods.shift {
        return toggle_mark_on_focused(s, &doc_id, "highlight", "==", "==", tx);
    }
    if k.is_command('k') && !k.mods.shift {
        if let Some(bid) = focused_block {
            set_link_prompt(
                s,
                &doc_id,
                LinkPromptState {
                    open: true,
                    block_id: bid,
                    url_draft: String::new(),
                },
                tx,
            );
            return true;
        }
    }

    // 8. Block-type shortcuts (`⌘⌥1/2/3/0`, `⌘⇧7/8/9`)
    if let Some(ref bid) = focused_block {
        if k.mods.alt && k.is_command('1') {
            blocks::set_block_kind(s, &doc_id, bid, blocks::DocBlockKind::Heading(1), tx);
            return true;
        }
        if k.mods.alt && k.is_command('2') {
            blocks::set_block_kind(s, &doc_id, bid, blocks::DocBlockKind::Heading(2), tx);
            return true;
        }
        if k.mods.alt && k.is_command('3') {
            blocks::set_block_kind(s, &doc_id, bid, blocks::DocBlockKind::Heading(3), tx);
            return true;
        }
        if k.mods.alt && k.is_command('0') {
            blocks::set_block_kind(s, &doc_id, bid, blocks::DocBlockKind::Paragraph, tx);
            return true;
        }
        if k.mods.shift && k.is_command('7') {
            blocks::set_block_kind(s, &doc_id, bid, blocks::DocBlockKind::NumberedListItem, tx);
            return true;
        }
        if k.mods.shift && k.is_command('8') {
            blocks::set_block_kind(s, &doc_id, bid, blocks::DocBlockKind::BulletListItem, tx);
            return true;
        }
        if k.mods.shift && k.is_command('9') {
            blocks::set_block_kind(
                s,
                &doc_id,
                bid,
                blocks::DocBlockKind::CheckListItem { checked: false },
                tx,
            );
            return true;
        }

        // 9. Tab / Shift+Tab indent / outdent (when not in code block)
        if matches!(k.key, Key::Tab) && !k.mods.cmd && !k.mods.ctrl {
            let is_code = blocks::flatten_blocks(&blocks::cached_blocks(s, &doc_id))
                .iter()
                .find(|b| &b.id == bid)
                .map(|b| matches!(b.kind, blocks::DocBlockKind::CodeBlock { .. }))
                .unwrap_or(false);
            if !is_code {
                if k.mods.shift {
                    blocks::outdent_block(s, &doc_id, bid, tx);
                } else {
                    blocks::indent_block(s, &doc_id, bid, tx);
                }
                return true;
            }
        }
    }

    // 10. Escape dismisses inline link prompt.
    if matches!(k.key, Key::Escape) && link_prompt_state(&doc_id).open {
        close_link_prompt(s, &doc_id, tx);
        return true;
    }

    false
}
