//! Meeting live/post-meeting brief side column.
//!
//! Direct port of `crates/desktop/ui/src/components/meeting/BriefColumn.tsx`.
//!
//! Owned by lane `viewer-meetings`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Cx, El, ScrollSpec, col, row, spacer, text};

use crate::app::State;
use crate::library::router::ViewHost;
use crate::theme::{text_xs, tok, weight};
use crate::viewers::meetings::brief_card;

/// Frozen seam signature: renders the brief side column for `meeting_id`.
pub fn view(s: &State, cx: &mut Cx<State>, meeting_id: &str) -> El {
    view_with_host(s, cx, meeting_id, &ViewHost::FullWindow)
}

/// Host-aware brief side column rendered inside `ControlCenter`.
pub fn view_with_host(s: &State, cx: &mut Cx<State>, meeting_id: &str, host: &ViewHost) -> El {
    let t = tok(cx);
    let m = &s.viewers.meetings;
    let is_live = m.is_live_meeting(meeting_id);
    let briefs = if is_live && !m.briefs.is_empty() {
        m.briefs.as_slice()
    } else {
        m.meeting_briefs
            .get(meeting_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    };
    let cursor = if is_live { m.cursor.as_deref() } else { None };

    let header = row()
        .w_full()
        .items_center()
        .px(12.0)
        .py(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            text("Briefs")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.muted_foreground),
        )
        .child(spacer())
        .child(
            text(format!("{}", briefs.len()))
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        );

    let mut body = col()
        .key(format!("meetings/brief-column/list/{meeting_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .gap(8.0)
        .padding(10.0)
        .scroll(ScrollSpec::vertical());

    if briefs.is_empty() {
        body = body.child(
            text("No briefs yet.")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground)
                .padding(8.0),
        );
    } else {
        for brief in briefs {
            let is_cur = cursor == Some(brief.id.as_str());
            body = body.child(brief_card::view_meeting_brief(s, cx, brief, is_cur, host));
        }
    }

    col()
        .key(format!("meetings/brief-column/{meeting_id}"))
        .w(m.briefs_panel_width.clamp(190.0, 480.0))
        .h_full()
        .min_h(0.0)
        .fill(t.bg_layer_1.alpha(0.45))
        .border_sides([0.0, 1.0, 0.0, 0.0], t.border)
        .child(header)
        .child(body)
}
