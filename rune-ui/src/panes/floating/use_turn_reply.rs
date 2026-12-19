//! Port of `crates/desktop/ui/src/components/chat/floating/useTurnReply.ts`:
//! tracks the latest assistant reply text and turn-running status for [`super::reply_bubble`],
//! strips surface/fence blocks, and builds compact single-line previews.

use crate::app::State;
use crate::session::EntryKind;

/// Duration (ms) after a turn finishes before the reply bubble collapses to a single-line preview.
pub const COLLAPSE_MS: u64 = 6_000;

/// Strip fenced surface blocks (` ```json-render `, ` ```whiteboard `, ` ```deck `, etc.) from
/// an assistant reply so the floating bubble shows only human-readable prose.
pub fn omit_surface_fences(raw: &str) -> String {
    let mut out = Vec::new();
    let mut in_fence = false;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            out.push(line);
        }
    }
    out.join("\n").trim().to_string()
}

/// Collapse multi-line reply text into a clean single-line preview string.
pub fn one_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Extract the latest non-empty assistant reply from a loaded session slice.
pub fn last_reply(s: &State, session_id: &str) -> Option<String> {
    let slice = s.session.slices.get(session_id)?;
    for entry in slice.entries.iter().rev() {
        if entry.removed {
            continue;
        }
        if let EntryKind::Assistant { text, .. } = &entry.kind {
            let cleaned = omit_surface_fences(text);
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }
    None
}

/// Synchronize `State::panes.floating_dock.active_turn_running` and `.reply_preview`
/// from the currently attached session's live state.
pub fn sync_turn_reply(s: &mut State) {
    let Some(session_id) = s.panes.floating_dock.session_id.clone() else {
        s.panes.floating_dock.active_turn_running = false;
        s.panes.floating_dock.reply_preview = None;
        return;
    };

    let was_running = s.panes.floating_dock.active_turn_running;
    let is_running = s
        .session
        .slices
        .get(&session_id)
        .map(|sl| sl.running)
        .unwrap_or_else(|| s.composer.running_sessions.contains(&session_id));

    s.panes.floating_dock.active_turn_running = is_running;

    let latest = last_reply(s, &session_id);
    if is_running {
        // Expand while actively streaming so the user sees the reply arrive.
        s.ui.close("floating/reply-collapsed");
        if let Some(text) = latest {
            s.panes.floating_dock.reply_preview = Some(text);
        }
    } else if was_running {
        // Turn just finished: keep the final reply visible for inspection.
        if let Some(text) = latest {
            s.panes.floating_dock.reply_preview = Some(text);
        }
    } else if s.panes.floating_dock.reply_preview.is_none()
        && let Some(text) = latest
    {
        s.panes.floating_dock.reply_preview = Some(text);
    }
}
