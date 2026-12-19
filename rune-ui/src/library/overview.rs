//! Library overview strip — one tile per library tab with purpose copy & live item count.
//!
//! Ports `crates/desktop/ui/src/components/library/Overview.tsx`.
//!
//! INVARIANT: Secrets / Vault NEVER appear in the Library overview strip.
//!
//! Owned by lane `library-ui`.

use rune::{Color, Cursor, Cx, El, Tx, col, el, row, spacer, text};

use crate::app::{Route, State};
use crate::icons;
use crate::library::items;
use crate::library::router::{self, ViewHost};
use crate::library::sources_registry::LibraryItemType;
use crate::theme::{text_xs, tok, weight};
use crate::ui::control_ring_color;

struct OverviewTab {
    path: &'static str,
    label: &'static str,
    purpose: &'static str,
    item_type: LibraryItemType,
    extra_type: Option<LibraryItemType>,
}

/// Exact tab order & purpose copy from `LIBRARY_PURPOSE` in `Overview.tsx` (no Secrets/Vault).
const OVERVIEW_TABS: &[OverviewTab] = &[
    OverviewTab {
        path: "/artifacts",
        label: "Artifacts",
        purpose: "Pages, files and images agents made",
        item_type: LibraryItemType::Artifact,
        extra_type: None,
    },
    OverviewTab {
        path: "/knowledge",
        label: "Knowledge",
        purpose: "What agents learned, as linked notes",
        item_type: LibraryItemType::Knowledge,
        extra_type: None,
    },
    OverviewTab {
        path: "/skills",
        label: "Skills",
        purpose: "Playbooks agents follow for a task",
        item_type: LibraryItemType::Skill,
        extra_type: None,
    },
    OverviewTab {
        path: "/notes",
        label: "Notes",
        purpose: "Your notes and boards, shared with agents",
        item_type: LibraryItemType::Note,
        extra_type: Some(LibraryItemType::Board),
    },
    OverviewTab {
        path: "/whiteboards",
        label: "Whiteboards",
        purpose: "Visual canvases with cards, frames and marks",
        item_type: LibraryItemType::Whiteboard,
        extra_type: None,
    },
    OverviewTab {
        path: "/decks",
        label: "Decks",
        purpose: "Live dashboards with review-gated streams",
        item_type: LibraryItemType::Deck,
        extra_type: None,
    },
    OverviewTab {
        path: "/terminals",
        label: "Terminals",
        purpose: "Login shells across this machine and mesh peers",
        item_type: LibraryItemType::Terminal,
        extra_type: None,
    },
    OverviewTab {
        path: "/notebooks",
        label: "Notebooks",
        purpose: "Sources and chats around one topic",
        item_type: LibraryItemType::Notebook,
        extra_type: None,
    },
    OverviewTab {
        path: "/meetings",
        label: "Meetings",
        purpose: "Recordings, transcripts and briefs",
        item_type: LibraryItemType::Meeting,
        extra_type: Some(LibraryItemType::Brief),
    },
];

fn tab_icon(item_type: LibraryItemType, size: f32, color: Color) -> El {
    match item_type {
        LibraryItemType::Artifact => icons::file_text(size, color),
        LibraryItemType::Knowledge => icons::book_open(size, color),
        LibraryItemType::Skill => icons::sparkles(size, color),
        LibraryItemType::Note => icons::sticky_note(size, color),
        LibraryItemType::Whiteboard => icons::presentation(size, color),
        LibraryItemType::Deck => icons::layers(size, color),
        LibraryItemType::Terminal => icons::terminal(size, color),
        LibraryItemType::Notebook => icons::notebook(size, color),
        LibraryItemType::Meeting => icons::mic(size, color),
        _ => icons::file_text(size, color),
    }
}

fn current_tab_path(s: &State) -> Option<&str> {
    match &s.route {
        Route::View(path) => {
            let trimmed = path.trim_end_matches('/');
            OVERVIEW_TABS
                .iter()
                .find(|tab| tab.path == trimmed)
                .map(|tab| tab.path)
        }
        _ => None,
    }
}

/// Render the Library overview strip (`LibraryOverview` / `Strip` in `Overview.tsx`).
pub fn view(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let counts = items::counts_by_type(s);
    let current = current_tab_path(s);
    let ring = control_ring_color(t, dark, false);

    // Responsive auto-fit grid: `repeat(auto-fit, minmax(150px, 1fr))`.
    let avail_w = cx.window_width().max(320.0);
    let cols = ((avail_w - 24.0) / 168.0).floor().clamp(2.0, 5.0) as usize;

    let mut grid = el()
        .key("library/overview-grid")
        .w_full()
        .min_w(0.0)
        .equal_columns(cols)
        .gap(8.0);

    for tab in OVERVIEW_TABS {
        let here = current == Some(tab.path);
        let primary_count = counts.get(&tab.item_type).copied();
        let extra_count = tab.extra_type.and_then(|et| counts.get(&et).copied());
        let total_count = match (primary_count, extra_count) {
            (Some(a), Some(b)) => Some(a + b),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };

        let icon_color = if here { t.fg_accent } else { t.fg_tertiary };

        let mut header_row = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .child(tab_icon(tab.item_type, 14.0, icon_color).shrink_by(0.0))
            .child(
                text(tab.label)
                    .font(crate::theme::text_px(13.0, 18.0, weight::MEDIUM))
                    .color(t.fg_primary)
                    .truncate()
                    .min_w(0.0),
            );

        if let Some(n) = total_count {
            header_row = header_row.child(spacer()).child(
                text(n.to_string())
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .font_features([(*b"tnum", 1)])
                    .shrink_by(0.0),
            );
        }

        let target_path = tab.path;
        let host_nav = host.clone();
        let mut tile = col()
            .key(format!("library/overview-tile/{target_path}"))
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .px(12.0)
            .py(8.0)
            .radius(10.0)
            .border(1.0, if here { t.border_strong } else { t.border_subtle })
            .fill(if here { t.bg_elevated } else { Color::TRANSPARENT })
            .hover_fill(if here { t.bg_elevated } else { t.bg_layer_1 })
            .press_fill(t.bg_layer_2)
            .focus_ring(2.0, 0.0, ring)
            .cursor(Cursor::Pointer)
            .label(format!("{}: {}", tab.label, tab.purpose))
            .child(header_row)
            .child(
                text(tab.purpose)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .max_lines(2)
                    .min_w(0.0),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                router::navigate_in_host(s, &host_nav, target_path, tx);
            });

        if here {
            tile = tile.hover_border(t.border_strong);
        } else {
            tile = tile.hover_border(t.border_default);
        }

        grid = grid.child(tile);
    }

    el().key("library/overview")
        .w_full()
        .min_w(0.0)
        .shrink_by(0.0)
        .px(12.0)
        .py(10.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .label("Library overview")
        .child(grid)
}
