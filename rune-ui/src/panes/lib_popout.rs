//! Port of `crates/desktop/ui/src/lib/popout.ts` (578 lines):
//! secondary native Rune windows (`SharedWindowSpec`) for popped-out chats, tiles, and web views.
//!
//! Secondary windows share `State`, run `crate::app::view` which routes non-`"main"` keys into
//! [`view_window`], render with `alone = true` (`tiled = false`, hiding redundant pop-out, close,
//! and sidebar-toggle chrome), and NEVER overwrite main-window persisted pane layouts.

use rune::{
    ColorScheme, Cx, El, SharedWindowSpec, SystemMaterial, Titlebar, Tx, WindowBackdrop,
    WindowOptions, col, el, text,
};

use crate::app::{State, TITLEBAR_HEIGHT, WINDOW_TITLE};
use crate::panes::lib_panes::{self, tile_leaf};
use crate::panes::lib_tiles;
use crate::panes::{PopoutTarget, TileKind};
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{text_base, text_sm, text_xs_mono, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, button};

const POPOUT_MIN_SIZE: (f32, f32) = (480.0, 360.0);

/// Whether popping a pane out into a secondary native window is supported.
pub fn can_popout() -> bool {
    true
}

/// True when the view is rendering inside a secondary pop-out window (key != `"main"`).
pub fn is_popout_window(cx: &Cx<State>) -> bool {
    cx.window_key().is_some_and(|k| k != "main")
}

/// Deterministic, safe window key matching `popoutLabel()` in `lib/popout.ts`.
pub fn popout_label(target: &PopoutTarget) -> String {
    let raw = match target {
        PopoutTarget::Session(id) => format!("popout-chat-{id}"),
        PopoutTarget::Tile(id) => format!("popout-tile-{id}"),
        PopoutTarget::Web { id, .. } => format!("popout-web-{id}"),
    };
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.len() <= 64 {
        clean
    } else {
        // Stable FNV-1a suffix so long IDs remain distinct within 64 chars.
        let mut h: u32 = 2_166_136_261;
        for b in raw.as_bytes() {
            h ^= u32::from(*b);
            h = h.wrapping_mul(16_777_619);
        }
        format!("{}-{:08x}", &clean[..55], h)
    }
}

/// Resolve the native titlebar text for a pop-out target.
pub fn popout_title(s: &State, target: &PopoutTarget) -> String {
    match target {
        PopoutTarget::Session(id) => {
            let found = s
                .session
                .slices
                .get(id)
                .map(|sl| sl.title.as_str())
                .filter(|t| !t.trim().is_empty())
                .or_else(|| {
                    s.sidebar
                        .store
                        .sessions
                        .iter()
                        .find(|sess| sess.id == *id)
                        .map(|sess| sess.title.as_str())
                        .filter(|t| !t.trim().is_empty())
                });
            match found {
                Some(title) => format!("{title} — {WINDOW_TITLE}"),
                None => format!("{WINDOW_TITLE} — {id}"),
            }
        }
        PopoutTarget::Tile(tile_id) => {
            if let Some(tile) = s.panes.tiles.get(tile_id) {
                let title = crate::panes::tiles::registry::tile_title(s, tile);
                if !title.is_empty() {
                    return format!("{title} — {WINDOW_TITLE}");
                }
            }
            format!("Tile — {WINDOW_TITLE}")
        }
        PopoutTarget::Web { id, url, title } => {
            let resolved = s
                .panes
                .web_views
                .get(id)
                .map(|w| w.title.as_str())
                .filter(|t| !t.trim().is_empty())
                .or_else(|| {
                    let trimmed = title.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed)
                    }
                })
                .or_else(|| crate::panes::web_frame::host_of(url));
            match resolved {
                Some(t) => format!("{t} — {WINDOW_TITLE}"),
                None => format!("Web — {WINDOW_TITLE}"),
            }
        }
    }
}

/// Initial logical window size for a pop-out target (matching `SIZES` in `lib/popout.ts`).
pub fn popout_size(s: &State, target: &PopoutTarget) -> (f32, f32) {
    match target {
        PopoutTarget::Session(_) => (900.0, 760.0),
        PopoutTarget::Web { .. } => (1080.0, 760.0),
        PopoutTarget::Tile(tile_id) => match s.panes.tiles.get(tile_id).map(|t| t.kind) {
            Some(
                TileKind::Artifact
                | TileKind::Diff
                | TileKind::File
                | TileKind::Codemap
                | TileKind::Browser
                | TileKind::Whiteboard
                | TileKind::TasksGraph
                | TileKind::Deck
                | TileKind::Window
                | TileKind::Vm,
            ) => (1080.0, 760.0),
            Some(
                TileKind::Media
                | TileKind::Diagram
                | TileKind::Context
                | TileKind::Prompt
                | TileKind::Memory
                | TileKind::Note,
            ) => (900.0, 740.0),
            Some(TileKind::Terminals | TileKind::Jobs) => (960.0, 720.0),
            _ => (960.0, 720.0),
        },
    }
}

/// Open (or focus if already open) a secondary native window for `target`.
/// Returns the deterministic window key stored in `State::panes.popouts`.
pub fn open_popout(s: &mut State, target: PopoutTarget, tx: &mut Tx) -> String {
    let win_key = popout_label(&target);
    if s.panes.popouts.contains_key(&win_key) {
        tx.focus_window(win_key.clone());
        return win_key;
    }

    let title = popout_title(s, &target);
    let size = popout_size(s, &target);

    if let PopoutTarget::Session(ref session_id) = target {
        crate::session::ensure_loaded(s, session_id);
        crate::composer_meta::fetch_for_session(s, session_id.clone());
    }

    s.panes.popouts.insert(win_key.clone(), target);

    let spec = SharedWindowSpec::<State>::new(win_key.clone(), title, size, crate::app::view)
        .min_size(POPOUT_MIN_SIZE)
        .color_scheme(ColorScheme::System)
        .titlebar(Titlebar::new(TITLEBAR_HEIGHT))
        .options(WindowOptions::default().transparent(true))
        .window_backdrop(WindowBackdrop::Blur)
        .on_open_failed(on_popout_open_failed)
        .on_close(on_popout_close);

    let _handle = tx.open_shared_window(spec);
    win_key
}

/// Alias matching the `lib_popout::open_window` seam name.
pub fn open_window(s: &mut State, target: PopoutTarget, tx: &mut Tx) -> String {
    open_popout(s, target, tx)
}

/// Open a secondary pop-out window and close the source leaf in the main window once registered.
///
/// For `PopoutTarget::Tile`, removes only the main-window leaf while preserving the `TileRecord`
/// in `State::panes.tiles` so the secondary window continues rendering it; the record is pruned
/// when the secondary window closes if it is no longer mounted in the main window.
pub fn pop_out_and_close(
    s: &mut State,
    target: PopoutTarget,
    source_leaf: Option<String>,
    tx: &mut Tx,
) -> String {
    let win_key = open_popout(s, target.clone(), tx);
    if !s.panes.popouts.contains_key(&win_key) {
        return win_key;
    }

    let leaf_to_close = source_leaf.or_else(|| match &target {
        PopoutTarget::Session(id) => Some(id.clone()),
        PopoutTarget::Tile(id) => Some(tile_leaf(id)),
        PopoutTarget::Web { id, .. } => Some(format!("web:{id}")),
    });

    if let Some(leaf) = leaf_to_close
        && s.panes.leaves.iter().any(|l| l == &leaf)
    {
        // Close the main-window leaf without recording an undo entry; never drop TileRecord here.
        lib_panes::close_leaves(s, &[leaf], false, true);
    }

    win_key
}

fn on_popout_open_failed(s: &mut State, err: &str, tx: &mut Tx) {
    if let Some(key) = tx.window_key() {
        s.panes.popouts.remove(key);
    }
    crate::status::store::push_notice(
        s,
        NoticeItem {
            id: format!("popout-err-{}", crate::composer_meta::money::now_ms() as u64),
            kind: NoticeKind::Error,
            text: "Couldn't open new window".into(),
            detail: Some(err.to_string()),
            created_ms: crate::composer_meta::money::now_ms() as u64,
            expires_ms: Some(crate::composer_meta::money::now_ms() as u64 + 6_000),
            action_label: None,
            cancel_label: None,
        },
    );
}

fn on_popout_close(s: &mut State, tx: &mut Tx) {
    let Some(key) = tx.window_key().map(str::to_owned) else {
        return;
    };
    let Some(target) = s.panes.popouts.remove(&key) else {
        return;
    };
    // If a popped tile is no longer open in the main window either, reclaim its TileRecord.
    if let PopoutTarget::Tile(tile_id) = target {
        let leaf = tile_leaf(&tile_id);
        let still_in_main = s.panes.leaves.iter().any(|l| l == &leaf);
        let still_popped = s
            .panes
            .popouts
            .values()
            .any(|t| matches!(t, PopoutTarget::Tile(other) if other == &tile_id));
        if !still_in_main && !still_popped {
            lib_tiles::close_tile(s, &tile_id);
        }
    }
}

/// Root view for secondary pop-out windows (invoked from `crate::app::view` when
/// `cx.window_key()` is not `"main"`).
pub fn view_window(s: &State, cx: &mut Cx<State>, win_key: &str) -> El {
    let t = tok(cx);
    let shell_bg = if !rune::is_headless() && !cx.system_reduced_transparency() {
        #[cfg(target_os = "macos")]
        {
            t.background.alpha(0.92)
        }
        #[cfg(not(target_os = "macos"))]
        {
            t.background
        }
    } else {
        t.background
    };

    let (title, body) = match s.panes.popouts.get(win_key) {
        Some(target @ PopoutTarget::Session(session_id)) => (
            popout_title(s, target),
            crate::session::view_live_session(s, cx, session_id, session_id, true, false),
        ),
        Some(target @ PopoutTarget::Tile(tile_id)) => (
            popout_title(s, target),
            crate::panes::tiles::registry::view_popped_tile(s, cx, tile_id),
        ),
        Some(target @ PopoutTarget::Web { id, url, title }) => (
            popout_title(s, target),
            crate::panes::web_frame::view_popped(s, cx, id, url, title),
        ),
        None => (
            WINDOW_TITLE.to_string(),
            view_missing_popout(cx, win_key),
        ),
    };

    el().key(format!("popout/{win_key}/window"))
        .role("window")
        .label(title)
        .w_full()
        .h_full()
        .system_material(SystemMaterial::Sidebar)
        .fill(shell_bg)
        .child(
            col()
                .key(format!("popout/{win_key}/body"))
                .w_full()
                .h_full()
                .min_h(0.0)
                .min_w(0.0)
                .child(body),
        )
}

fn view_missing_popout(cx: &mut Cx<State>, win_key: &str) -> El {
    let t = tok(cx);
    col()
        .key(format!("popout/{win_key}/missing"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .center()
        .padding(24.0)
        .gap(12.0)
        .child(
            text("This window has closed")
                .font(text_base(weight::MEDIUM))
                .color(t.foreground),
        )
        .child(
            text(win_key)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(
            text("The popped-out pane is no longer active.")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_secondary),
        )
        .child(
            button(cx, "Close window", ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("popout/{win_key}/close-btn"))
                .on_press(|_s: &mut State, tx: &mut Tx| {
                    tx.close_window();
                }),
        )
}
