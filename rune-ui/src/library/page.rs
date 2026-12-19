//! Library page shell (`SectionBand` + `SectionRow` + `LibraryReadingColumn`).
//!
//! Ports `crates/desktop/ui/src/components/library/Page.tsx`, `SectionBand.tsx`,
//! and `SectionRow.tsx`.
//!
//! Owned by lane `library-ui`.

use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, spacer, text};

use crate::app::{Route, State};
use crate::icons;
use crate::library::origin;
use crate::library::router::{self, ViewHost};
use crate::new_chat::header::{MOBILE_BREAKPOINT, corner_pad_left, header_toggle};
use crate::new_chat::search_trigger::search_trigger;
use crate::new_chat::sidebar_toggle::sidebar_toggle;
use crate::panes::lib_popout::is_popout_window;
use crate::theme::{text_sm, tok, weight};

/// Left-edge sidebar toggle + search trigger shown when the page owns the top-left corner
/// of the main window (`SidebarLead` in `Page.tsx`).
pub fn sidebar_lead(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> Option<El> {
    if host.is_tiled() || is_popout_window(cx) {
        return None;
    }
    let is_mobile = cx.window_width() < MOBILE_BREAKPOINT;
    if !header_toggle(s.new_chat.sidebar_open, is_mobile, s.new_chat.sidebar_rail) {
        return None;
    }
    Some(
        row()
            .key("library/sidebar-lead")
            .items_center()
            .gap(4.0)
            .shrink_by(0.0)
            .child(sidebar_toggle(s, cx))
            .child(search_trigger(s, cx)),
    )
}

/// Left padding (in points) that clears macOS traffic lights when this header owns the
/// top-left corner of the main window (`cornerPad` in `lib/sidebar-corner.ts`).
pub fn header_left_pad(s: &State, cx: &Cx<State>, host: &ViewHost, compact: bool) -> f32 {
    if host.is_tiled() {
        return if compact { 8.0 } else { 12.0 };
    }
    let is_mobile = cx.window_width() < MOBILE_BREAKPOINT;
    let popped = is_popout_window(cx);
    corner_pad_left(
        s.new_chat.sidebar_open,
        is_mobile,
        s.new_chat.sidebar_rail,
        popped,
        compact,
    )
}

fn is_vault_context(s: &State, title: &str) -> bool {
    let route_vault = match &s.route {
        Route::View(path) => {
            path == "/secrets"
                || path == "/vault"
                || path.starts_with("/secrets/")
                || path.starts_with("/vault/")
        }
        _ => false,
    };
    route_vault || title.eq_ignore_ascii_case("Vault") || title.eq_ignore_ascii_case("Secrets")
}

/// Shared Library / Vault page chrome (`LibraryPage` in `Page.tsx`).
///
/// - When rendering `/secrets` or `/vault`, mounts the isolated `VaultBand` (no back link to
///   Library, preserving the strict Vault / Library boundary).
/// - For all other Library sub-pages and viewers, mounts `LibraryBackBand` (`← Library / <title>`)
///   restoring the last `/library` filter state via `s.library.origin`, followed by an optional
///   `SectionRow` (`h: 44px`) when `actions` is non-empty, above `body`.
pub fn page_shell(
    s: &State,
    cx: &mut Cx<State>,
    host: &ViewHost,
    title: &str,
    actions: Vec<El>,
    body: El,
) -> El {
    let t = tok(cx);
    let tiled = host.is_tiled();
    let popped = is_popout_window(cx);
    let pad_l = header_left_pad(s, cx, host, false);
    let band_h = if tiled { 40.0 } else { 44.0 };
    let vault = is_vault_context(s, title);

    let mut band = row()
        .key(if vault {
            "library/vault-band"
        } else {
            "library/back-band"
        })
        .w_full()
        .min_w(0.0)
        .h(band_h)
        .shrink_by(0.0)
        .items_center()
        .gap(8.0)
        .pl(pad_l.max(16.0))
        .pr(16.0)
        .fill(t.bg_page)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    if let Some(lead) = sidebar_lead(s, cx, host) {
        band = band.child(lead);
    }

    if vault {
        band = band.child(
            row()
                .items_center()
                .gap(8.0)
                .shrink_by(0.0)
                .child(icons::vault(16.0, t.fg_secondary))
                .child(
                    text(if title.is_empty() { "Vault" } else { title })
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary),
                ),
        );
    } else {
        let back_label = s
            .library
            .origin
            .as_ref()
            .map(|o| o.label.clone())
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| "Library".to_owned());
        let back_path = s
            .library
            .origin
            .as_ref()
            .map(|o| o.path.clone())
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| "/library".to_owned());
        let host_back = host.clone();

        let back_btn = row()
            .key("library/back-to-library")
            .items_center()
            .gap(6.0)
            .px(6.0)
            .py(4.0)
            .radius(6.0)
            .shrink_by(0.0)
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_2)
            .cursor(Cursor::Pointer)
            .label(format!("Back to {back_label}"))
            .child(icons::arrow_left(14.0, t.fg_tertiary))
            .child(
                text(back_label)
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_secondary),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                origin::clear_origin(s);
                router::navigate_in_host(s, &host_back, &back_path, tx);
            });

        band = band.child(back_btn);

        if !title.is_empty() {
            band = band
                .child(
                    text("/")
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary.alpha(0.55))
                        .shrink_by(0.0),
                )
                .child(
                    text(title)
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .truncate()
                        .min_w(0.0),
                );
        }
    }

    // Empty flex-1 spacer carries window drag on macOS full-window frames (never the whole band).
    let mut drag_spacer = spacer().h_full();
    if cfg!(target_os = "macos") && !tiled && !popped {
        drag_spacer = drag_spacer.window_drag();
    }
    band = band.child(drag_spacer);

    let mut page = col()
        .key(format!("library/page-shell/{title}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
        .fill(t.bg_page)
        .child(band);

    if !actions.is_empty() {
        let mut action_row = row()
            .key("library/section-row")
            .w_full()
            .min_w(0.0)
            .h(44.0)
            .shrink_by(0.0)
            .items_center()
            .gap(6.0)
            .px(16.0)
            .fill(t.bg_page)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(spacer());
        for action in actions {
            action_row = action_row.child(action);
        }
        page = page.child(action_row);
    }

    page.child(
        el().w_full()
            .min_w(0.0)
            .min_h(0.0)
            .grow(1.0)
            .child(body),
    )
}

/// Centered `max-w-3xl` (768 px) scrollable reading column (`LibraryReadingColumn` in `Page.tsx`).
pub fn reading_column(_cx: &mut Cx<State>, key: &str, content: El) -> El {
    col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
        .scroll(ScrollSpec::default())
        .items_center()
        .child(
            col()
                .w_full()
                .max_w(768.0)
                .min_w(0.0)
                .px(24.0)
                .py(16.0)
                .child(content),
        )
}
