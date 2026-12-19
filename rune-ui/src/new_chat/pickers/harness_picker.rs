//! New-chat ACP harness picker (`theuth` native + configured `agents.yaml` ACP harnesses).
//!
//! Direct port of `HarnessRow`, `harnessRows`, `pickHarness`, and `HarnessBar` in
//! `crates/desktop/ui/src/components/chat/NewChatPane.tsx` (lines 790–946).

use rune::{Cx, El, TextStyle, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::defaults::is_harness_session;
use crate::new_chat::pickers::harness_glyph::harness_glyph;
use crate::new_chat::pickers::icon_picker_menu::{
    IconPickerMenuProps, icon_picker_menu, picker_item, picker_label,
};
use crate::theme;
use crate::wire::types::EntryInfo;

pub const HARNESS_MENU_KEY: &str = "new-chat/harness-picker";

/// One entry in the new-chat Harness picker: `id: None` is native theuth, otherwise an `agents.yaml` key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessRow {
    pub id: Option<String>,
    pub name: String,
    pub description: String,
    pub status: Option<String>,
}

/// Native theuth first, then every ACP harness entry configured on the target engine (`harnessRows`).
pub fn harness_rows(entries: &[EntryInfo]) -> Vec<HarnessRow> {
    let mut rows = Vec::with_capacity(entries.len() + 1);
    rows.push(HarnessRow {
        id: None,
        name: "theuth".to_string(),
        description: "Native theuth session".to_string(),
        status: None,
    });
    for e in entries {
        let desc = e
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                let mut parts = Vec::with_capacity(1 + e.args.len());
                parts.push(e.command.as_str());
                for a in &e.args {
                    parts.push(a.as_str());
                }
                parts.join(" ")
            });
        rows.push(HarnessRow {
            id: Some(e.name.clone()),
            name: e.name.clone(),
            description: desc,
            status: e.status.clone(),
        });
    }
    rows
}

/// Choose the draft's harness (`None` = native theuth). Selecting an external harness clears
/// native-only create choices (`pickHarness` in `NewChatPane.tsx`).
pub fn pick_harness(s: &mut State, harness: Option<String>) {
    let next = harness
        .as_deref()
        .filter(|h| is_harness_session(Some(h)))
        .map(|h| h.trim().to_string());
    let cur = s
        .pickers
        .harness
        .as_deref()
        .filter(|h| is_harness_session(Some(h)))
        .map(|h| h.trim().to_string());
    if cur == next {
        return;
    }
    if let Some(h) = next {
        s.pickers.harness = Some(h);
        s.pickers.private = false;
        s.pickers.memory_override = None;
        s.pickers.profiles.clear();
        s.pickers.stacked_measure.clear();
    } else {
        s.pickers.harness = None;
    }
    s.meta.draft_pick = Default::default();
    s.meta.sync_draft_target(
        s.pickers.normalized_harness(),
        s.pickers.engine.clone(),
        s.pickers.effective_private(),
    );
}

/// Compact borderless Harness picker for the new-chat control row (`HarnessBar`).
///
/// Hidden when the target engine has no configured ACP harnesses and none is picked.
pub fn harness_picker(s: &State, cx: &mut Cx<State>) -> El {
    let t = theme::tok(cx);
    let current = s.pickers.normalized_harness();
    if s.pickers.acp_entries.is_empty() && !is_harness_session(current.as_deref()) {
        return el().hidden(true);
    }

    let rows = harness_rows(&s.pickers.acp_entries);
    let chosen = rows
        .iter()
        .find(|r| r.id == current)
        .cloned()
        .unwrap_or_else(|| HarnessRow {
            id: current.clone(),
            name: current.clone().unwrap_or_else(|| "theuth".to_string()),
            description: String::new(),
            status: None,
        });

    let active = chosen.id.is_some();
    let open = s.ui.is_open(HARNESS_MENU_KEY);
    let icon_color = if active || open {
        t.foreground
    } else {
        t.fg_secondary
    };

    let mut items = Vec::with_capacity(rows.len() + 1);
    items.push(picker_label(cx, "Harness"));

    for r in &rows {
        let row_id = r.id.clone();
        let is_selected = r.id == current;

        let mut text_col = col().grow(1.0).min_w(0.0).child(
            text(r.name.clone())
                .font(TextStyle::new(14.0, 500.0).lh(20.0))
                .color(t.popover_foreground)
                .truncate(),
        );
        if !r.description.is_empty() {
            text_col = text_col.child(
                text(r.description.clone())
                    .font(TextStyle::new(12.0, 400.0).lh(16.0))
                    .color(t.fg_secondary)
                    .truncate(),
            );
        }

        let mut trailing = row().items_center().gap(6.0);
        if let Some(st) = &r.status {
            let is_ok = st == "ok";
            let status_color = if is_ok {
                t.status_success_fg
            } else {
                t.status_warning_fg
            };
            trailing = trailing.child(
                row()
                    .items_center()
                    .gap(4.0)
                    .child(
                        el().a11y_hidden()
                            .size(6.0, 6.0)
                            .radius(3.0)
                            .fill(status_color),
                    )
                    .child(
                        text(st.clone())
                            .font(TextStyle::new(12.0, 400.0).lh(16.0))
                            .color(status_color)
                            .max_w(112.0)
                            .truncate(),
                    ),
            );
        }
        if is_selected {
            trailing = trailing.child(icons::check(14.0, t.fg_tertiary));
        }

        let item_key = format!(
            "new-chat/harness-picker/item/{}",
            r.id.as_deref().unwrap_or("theuth")
        );
        items.push(picker_item(
            cx,
            item_key,
            HARNESS_MENU_KEY,
            false,
            false,
            true,
            10.0,
            move |s: &mut State, _tx: &mut Tx| {
                pick_harness(s, row_id.clone());
            },
            vec![
                el().mt(2.0).child(harness_glyph(
                    r.id.as_deref(),
                    16.0,
                    t.fg_secondary,
                )),
                text_col,
                trailing,
            ],
        ));
    }

    let label = format!("Harness: {}", chosen.name);
    let trigger = row()
        .items_center()
        .gap(4.0)
        .child(icons::cpu(16.0, icon_color).group_color(t.foreground))
        .child(harness_glyph(chosen.id.as_deref(), 12.0, icon_color));

    icon_picker_menu(
        s,
        cx,
        IconPickerMenuProps {
            key: HARNESS_MENU_KEY,
            aria_label: label.clone(),
            tooltip: label,
            active,
            disabled: false,
            // `w-[min(22rem,calc(100vw-2rem))]` -> 352px
            content_width: 352.0,
            content_padding: 4.0,
            trigger,
            header: None,
            footer: None,
            items,
        },
    )
}
