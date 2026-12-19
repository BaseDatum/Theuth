//! Knowledge dreaming status helpers (`statusBadge`, `changedByDreaming`) and left-rail
//! sync & document-count footer status bar.
//!
//! Ports `crates/desktop/ui/src/components/knowledge/status.ts` and `StatusBadge` from `Tree.tsx`.
//!
//! Owned by lane `viewer-knowledge`.

use rune::{Color, Cursor, Cx, El, TextStyle, Tx, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::theme::{font, text_px, tok, weight};
use crate::ui::tooltip::tooltip;
use crate::wire::types::{Meta, RpcComposeSource, RpcComposeStatus};

/// Canonical string label for a non-tidy [`RpcComposeStatus`].
pub fn status_str(status: RpcComposeStatus) -> &'static str {
    match status {
        RpcComposeStatus::Fresh => "fresh",
        RpcComposeStatus::Tidy => "tidy",
        RpcComposeStatus::Merged => "merged",
        RpcComposeStatus::Archived => "archived",
        RpcComposeStatus::Stale => "stale",
        RpcComposeStatus::Retired => "retired",
    }
}

/// Canonical string label for an [`RpcComposeSource`].
pub fn source_str(source: RpcComposeSource) -> &'static str {
    match source {
        RpcComposeSource::Harvest => "harvest",
        RpcComposeSource::Model => "model",
        RpcComposeSource::User => "user",
        RpcComposeSource::Sync => "sync",
        RpcComposeSource::Dreaming => "dreaming",
    }
}

/// The one badge a concept earns beside its type, or `None` for a plain tidy entry (`status.ts`):
/// `superseded` (`superseded_by` wins over status), then non-tidy status (`archived`, `merged`,
/// `stale`, `retired`, `fresh`), then `verified <YYYY-MM-DD>` for a tidy entry with a verification date.
pub fn status_badge_label(m: &Meta) -> Option<String> {
    if m.superseded_by.is_some() {
        return Some("superseded".to_owned());
    }
    if m.status != RpcComposeStatus::Tidy {
        return Some(status_str(m.status).to_owned());
    }
    if let Some(ref verified) = m.verified {
        let date: String = verified.chars().take(10).collect();
        if !date.is_empty() {
            return Some(format!("verified {date}"));
        }
    }
    None
}

/// Contract §3.4: `source: dreaming` or a status other than `tidy` (`changedByDreaming` in `status.ts`).
pub fn changed_by_dreaming(m: &Meta) -> bool {
    m.source == Some(RpcComposeSource::Dreaming) || m.status != RpcComposeStatus::Tidy
}

/// Compact 10 px secondary badge matching `<StatusBadge>` in `Tree.tsx` (`Badge variant="secondary" text-[10px]`).
pub fn status_badge(cx: &Cx<State>, meta: &Meta) -> Option<El> {
    status_badge_tok(*tok(cx), meta)
}

/// Token-based variant of [`status_badge`] for use inside virtualized rows.
pub fn status_badge_tok(t: crate::theme::Tok, meta: &Meta) -> Option<El> {
    let label = status_badge_label(meta)?;
    Some(
        el().px(6.0)
            .py(1.0)
            .radius(9999.0)
            .fill(t.secondary)
            .child(
                text(label)
                    .font(TextStyle::new(10.0, weight::MEDIUM).lh(14.0).family(font::SANS))
                    .color(t.secondary_foreground),
            ),
    )
}

/// Compact 10 px outline type badge matching `<Badge variant="outline" className="shrink-0 text-[10px]">` in `Tree.tsx`.
pub fn type_badge(cx: &Cx<State>, kind: &str) -> El {
    type_badge_tok(*tok(cx), kind)
}

/// Token-based variant of [`type_badge`] for use inside virtualized rows.
pub fn type_badge_tok(t: crate::theme::Tok, kind: &str) -> El {
    el().px(6.0)
        .py(1.0)
        .radius(9999.0)
        .fill(Color::TRANSPARENT)
        .border(1.0, t.border)
        .child(
            text(kind.to_owned())
                .font(TextStyle::new(10.0, weight::MEDIUM).lh(14.0).family(font::SANS))
                .color(t.foreground),
        )
}

/// Bottom footer status bar of the Knowledge Explorer left rail showing document count & sync state.
///
/// Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>) -> El`.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let k = &s.viewers.knowledge;
    let total = k.docs.len();
    let count_label = if k.dreaming_only {
        let shown = k
            .docs
            .iter()
            .filter(|c| changed_by_dreaming(&c.meta))
            .count();
        format!("{shown} / {total} docs")
    } else if total == 1 {
        "1 doc".to_owned()
    } else {
        format!("{total} docs")
    };

    let (sync_label, sync_color) = if k.syncing {
        ("Syncing…".to_owned(), t.fg_accent)
    } else if let Some(ref r) = k.last_sync {
        if r.added == 0 && r.updated == 0 && r.removed == 0 {
            ("Synced".to_owned(), t.fg_tertiary)
        } else {
            (
                format!("+{} ~{} -{}", r.added, r.updated, r.removed),
                t.status_success_fg,
            )
        }
    } else if k.list_loading && !k.list_loaded {
        ("Loading…".to_owned(), t.fg_tertiary)
    } else if k.list_error.is_some() {
        ("Sync error".to_owned(), t.danger)
    } else {
        ("Synced".to_owned(), t.fg_tertiary)
    };

    let sync_btn = row()
        .key("knowledge/status/sync")
        .role("button")
        .label("Sync from disk")
        .focusable(true)
        .press_on_return()
        .cursor(if k.syncing {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .items_center()
        .gap(4.0)
        .px(6.0)
        .py(2.0)
        .radius(6.0)
        .hover_fill(t.layer_2)
        .on_press(|st: &mut State, _tx: &mut Tx| {
            if !st.viewers.knowledge.syncing {
                super::run_sync(st, true);
            }
        })
        .child(icons::refresh_cw(11.0, sync_color))
        .child(
            text(sync_label)
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(sync_color),
        );

    row()
        .key("knowledge/status")
        .w_full()
        .h(32.0)
        .px(12.0)
        .items_center()
        .gap(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(
            text(count_label)
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(spacer())
        .child(tooltip(sync_btn, "Sync from disk"))
}
