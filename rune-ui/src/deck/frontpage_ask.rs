//! "Ask about this story / item / edition" flow for Front Page.
//!
//! Port of `crates/desktop/ui/src/components/decks/frontpage-ask.ts`.
//!
//! Design invariant (D15): NEVER auto-send! Always opens or focuses a chat pane,
//! attaches the [`AttachRef`] chip + optional seed prompt to the composer draft,
//! and leaves the user in control to edit or press Enter.

#![allow(dead_code)]

use rune::Tx;

use crate::app::State;
use crate::composer::attach::AttachRef;
use crate::composer::drafts::NEW_CHAT_DRAFT_KEY;
use crate::composer::pastes;
use crate::deck::frontpage_rpc::{frontpage_ref, frontpage_ref_from_get_result};
use crate::deck::types::FrontpageAttachInput;
use crate::panes::{DRAFT_TYPE, DropEdge, lib_panes};

/// Default seed prompt text when asking about an attached Front Page item/story (`frontpage-ask.ts`).
pub const FRONTPAGE_ASK_PROMPT: &str = "Tell me more about this.";

/// Options controlling how [`ask_about_frontpage`] opens and seeds the target chat pane.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AskAboutFrontpageOptions {
    /// Optional explicit prompt text to seed into the composer (defaults to empty if `None`,
    /// preserving any existing user draft text).
    pub prompt: Option<String>,
    /// Optional pane leaf ID of the deck/frontpage pane to split beside when opening a new draft.
    pub source_leaf: Option<String>,
    /// Optional project scope for a newly created draft pane.
    pub project: Option<String>,
    /// When `true`, always open a fresh draft pane beside the deck instead of reusing an open chat pane.
    pub force_new_draft: bool,
}

/// Which pane was targeted by [`ask_about_frontpage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskTargetKind {
    ReusedChat,
    ReusedDraft,
    CreatedDraft,
}

/// Outcome returned by [`ask_about_frontpage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskAboutFrontpageResult {
    pub leaf_id: String,
    pub draft_key: String,
    pub target_kind: AskTargetKind,
    pub attached_ref: Option<AttachRef>,
}

/// Frozen seam: open/focus a chat pane seeded with `question` and (when loaded)
/// an attachment chip referencing the current Front Page story/item/edition.
/// Never auto-sends.
pub fn ask(s: &mut State, question: &str, tx: &mut Tx) {
    let attached = s
        .deck
        .frontpage
        .as_ref()
        .and_then(frontpage_ref_from_get_result)
        .unwrap_or_else(|| {
            frontpage_ref(&FrontpageAttachInput {
                ref_id: "latest".to_string(),
                title: "Front Page".to_string(),
                meta: String::new(),
            })
        });

    let trimmed = question.trim();
    let prompt = if trimmed.is_empty() {
        Some(FRONTPAGE_ASK_PROMPT.to_string())
    } else {
        Some(trimmed.to_string())
    };

    let _ = ask_about_frontpage(
        s,
        Some(attached),
        AskAboutFrontpageOptions {
            prompt,
            source_leaf: lib_panes::active_pane_leaf(s),
            project: None,
            force_new_draft: false,
        },
        tx,
    );
}

/// Full port of `askAboutFrontpage` (`frontpage-ask.ts`):
///
/// 1. Finds an existing open chat/draft leaf in the active workspace unless `force_new_draft` is set.
/// 2. If found, reveals & selects that leaf; otherwise creates a fresh draft pane split to the
///    right of `source_leaf` (or the active pane).
/// 3. Attaches `attach_ref` to the target draft's `Pastes` (deduplicated) and seeds prompt text
///    only when the draft has no existing user text (never clobbers an in-progress draft).
/// 4. Mirrors into the live `s.composer.editor` & `s.attach` when the target pane is focused.
/// 5. Never calls send (D15).
pub fn ask_about_frontpage(
    s: &mut State,
    attach_ref: Option<AttachRef>,
    opts: AskAboutFrontpageOptions,
    _tx: &mut Tx,
) -> AskAboutFrontpageResult {
    let existing_chat_leaves = lib_panes::chat_leaves(s);

    let (leaf_id, target_kind) = if !opts.force_new_draft
        && let Some(existing) = pick_best_chat_leaf(s, &existing_chat_leaves)
    {
        let kind = if lib_panes::is_draft(&existing) {
            AskTargetKind::ReusedDraft
        } else {
            AskTargetKind::ReusedChat
        };
        lib_panes::reveal_view(s, &existing);
        lib_panes::select_leaf(s, &existing);
        (existing, kind)
    } else {
        let new_leaf = lib_panes::new_draft_id();
        let params = lib_panes::draft_params(opts.project.as_deref());
        let anchor_leaf = opts
            .source_leaf
            .clone()
            .or_else(|| lib_panes::active_pane_leaf(s));

        let target = anchor_leaf.as_deref().unwrap_or("");
        lib_panes::place_view(
            s,
            target,
            new_leaf.clone(),
            DropEdge::Right,
            DRAFT_TYPE,
            params,
            Some("New chat".to_string()),
        );
        lib_panes::select_leaf(s, &new_leaf);
        (new_leaf, AskTargetKind::CreatedDraft)
    };

    let draft_key = if lib_panes::is_draft(&leaf_id) {
        NEW_CHAT_DRAFT_KEY.to_string()
    } else {
        leaf_id.clone()
    };

    // Update persistent composer draft (never clobbering existing typed text).
    let mut draft = s.composer.drafts.get(&draft_key);
    let floor = pastes::shelf_floor(s.composer.drafts.shelf_mut(&draft_key));

    if let Some(ref r) = attach_ref {
        let paste_ref = pastes::AttachRef {
            kind: r.kind.as_str().to_string(),
            id: r.id.clone(),
            title: r.title.clone(),
            subtitle: if r.meta.is_empty() {
                None
            } else {
                Some(r.meta.clone())
            },
            marker: r.marker(),
        };
        let _ = pastes::attach_ref(paste_ref, &mut draft.pastes, floor);
    }

    if let Some(prompt_text) = opts.prompt.as_deref().map(str::trim).filter(|p| !p.is_empty())
        && draft.text.trim().is_empty()
    {
        draft.text = prompt_text.to_string();
    }

    let final_text = draft.text.clone();
    s.composer.drafts.set(&draft_key, draft);

    // Sync active composer editor & attachment shelf if the target leaf is now focused.
    let is_focused = s.panes.focused.as_deref() == Some(leaf_id.as_str());
    if is_focused {
        if let Some(ref r) = attach_ref {
            s.attach.add_ref(r.clone());
        }
        if s.composer.editor.text.trim().is_empty() && !final_text.trim().is_empty() {
            let caret = final_text.len();
            s.composer.editor.replace_text(final_text);
            s.composer.editor.set_caret(caret);
        }
    }

    AskAboutFrontpageResult {
        leaf_id,
        draft_key,
        target_kind,
        attached_ref: attach_ref,
    }
}

/// Prefer the currently focused chat/draft leaf if any, otherwise prefer a live session
/// leaf over an empty draft, otherwise the first available chat leaf.
fn pick_best_chat_leaf(s: &State, leaves: &[String]) -> Option<String> {
    if leaves.is_empty() {
        return None;
    }
    if let Some(focused) = s.panes.focused.as_deref()
        && leaves.iter().any(|l| l == focused)
    {
        return Some(focused.to_string());
    }
    if let Some(session_leaf) = leaves.iter().find(|l| !lib_panes::is_draft(l)) {
        return Some(session_leaf.clone());
    }
    leaves.first().cloned()
}
