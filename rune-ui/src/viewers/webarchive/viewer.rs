//! Web Archive viewer UI (`Reader`, `Original page` via `crate::web`, `Screenshot` via
//! `rune_kit::media_viewer`, plus top bar, side rail, and delete confirmation dialog).
//!
//! Ports `crates/desktop/ui/src/routes/archives.$id.tsx` and
//! `crates/desktop/ui/src/components/webarchive/WebArchiveViewer.tsx`.
//!
//! Owned by lane `viewer-webarchive`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Instant;

use rune::{
    Align, Color, Cursor, Cx, El, ImageLimits, LoopSpec, Pixels, ScrollSpec, Side, Span,
    SurfaceFit, TextStyle, Tx, col, el, rich, row, spacer, text,
};
use rune_kit::media_viewer::{MediaViewer, MediaViewerState};
use rune_kit::{Markdown, MarkdownStyle};

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::new_chat::header::{MOBILE_BREAKPOINT, corner_pad_left, header_toggle};
use crate::new_chat::search_trigger::search_trigger;
use crate::new_chat::sidebar_toggle::sidebar_toggle;
use crate::theme::{font, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit::kit;
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_header, dialog_title,
    dialog_with,
};
use crate::ui::dropdown_menu::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, dropdown_menu_item, dropdown_menu_with,
};
use crate::ui::tooltip::tooltip;
use crate::viewers::webarchive::types::{
    DeleteTarget, FORMAT_PAGE_HTML, FORMAT_READER_HTML, FORMAT_READER_MD, FORMAT_SHOT, ToastTone,
    build_sandboxed_srcdoc, capture_source_label, decode_base64_bytes, format_archive_date,
    format_bytes, format_cache_key, is_format_usable, lookup_cached_format,
    reader_html_to_markdown, sanitize_reader_html_client, site_badge_color, site_initial,
    split_display_url,
};
use crate::viewers::webarchive::{
    ArchiveOpenRecord, ArchiveUiState, ArchiveViewerTab, active_formats, active_snapshot,
    confirm_delete, copy_archive_link, fetch_detail, fetch_format, navigate_back, on_web_loading,
    open_live_url, recapture, select_snapshot, select_tab, set_page_zoom_for_key, toggle_later,
};
use crate::web::{WebEvent, WebHeight, WebSandbox, WebSource, WebSpec, web_view};
use crate::wire::types::{ArtifactManifest, Formats, WebArchiveDetail, WebArchiveSnapshotRow};

thread_local! {
    /// Lightweight fallback decode cache used only when a headless fixture pre-seeds `formats["shot"]`
    /// without invoking `ensure_loaded` first.
    static HEADLESS_SHOT_CACHE: RefCell<HashMap<String, Option<Pixels>>> =
        RefCell::new(HashMap::new());
}

const RAIL_WIDTH: f32 = 268.0;

/// Top-level Web Archive viewer entry point (`archives.$id.tsx` + `WebArchiveViewer.tsx`).
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    archive_id: &str,
    snapshot_id: Option<&str>,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let inside_tile = host.is_tiled();
    let rec = s.viewers.webarchive.by_id.get(archive_id);
    let ui = s.viewers.webarchive.ui_for(archive_id);

    let mut root = col()
        .key(format!("webarchive/{archive_id}/root"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_page);

    if !inside_tile {
        root = root.child(render_route_header(s, cx, archive_id, host));
    }

    let body = match rec.and_then(|r| r.detail.as_ref()) {
        Some(detail) => {
            let record = rec.expect("detail came from rec");
            render_loaded_viewer(s, cx, archive_id, snapshot_id, host, record, detail, ui)
        }
        None => render_empty_or_error(cx, archive_id, snapshot_id, rec),
    };

    root.child(
        col()
            .key(format!("webarchive/{archive_id}/viewer-shell"))
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .fill(t.bg_layer_1)
            .child(body),
    )
}

/// Top back-navigation strip matching `crates/desktop/ui/src/routes/archives.$id.tsx`.
fn render_route_header(s: &State, cx: &mut Cx<State>, archive_id: &str, host: &ViewHost) -> El {
    let t = tok(cx);
    let is_mobile = cx.window_width() < MOBILE_BREAKPOINT;
    let corner = corner_pad_left(
        s.new_chat.sidebar_open,
        is_mobile,
        s.new_chat.sidebar_rail,
        s.new_chat.is_popout,
        false,
    );
    let leading_pad = cx.chrome_insets().leading.max(corner).max(12.0);
    let trailing_pad = cx.chrome_insets().trailing.max(12.0);
    let show_sidebar_lead = !s.new_chat.is_popout
        && header_toggle(
            s.new_chat.sidebar_open,
            is_mobile,
            s.new_chat.sidebar_rail,
        );

    let back_label = s
        .library
        .origin
        .as_ref()
        .map(|o| o.label.trim())
        .filter(|l| !l.is_empty())
        .unwrap_or("Library")
        .to_owned();

    let host_back = host.clone();
    let back_btn = button_with(
        cx,
        ButtonContent::Children(vec![
            icons::chevron_left(14.0, t.fg_secondary),
            text(back_label.clone())
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        ]),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .key(format!("webarchive/{archive_id}/origin-back"))
            .has_svg(true)
            .a11y_label(format!("Back to {back_label}")),
    )
    .h(28.0)
    .px(8.0)
    .gap(4.0)
    .on_press(move |st: &mut State, tx: &mut Tx| {
        navigate_back(st, &host_back, tx);
    });

    let mut header = row()
        .key(format!("webarchive/{archive_id}/route-header"))
        .w_full()
        .h(40.0)
        .pl(leading_pad)
        .pr(trailing_pad)
        .gap(8.0)
        .items_center()
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    if show_sidebar_lead {
        header = header.child(
            row()
                .key(format!("webarchive/{archive_id}/sidebar-lead"))
                .items_center()
                .gap(2.0)
                .child(search_trigger(s, cx))
                .child(sidebar_toggle(s, cx)),
        );
    }

    let mut drag_spacer = el()
        .key(format!("webarchive/{archive_id}/route-drag"))
        .grow(1.0)
        .min_w(0.0)
        .h_full();
    if !s.new_chat.is_popout {
        drag_spacer = drag_spacer.window_drag();
    }

    header
        .child(back_btn)
        .child(
            text("Web archive")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(drag_spacer)
}

/// Loading skeletons or error panel when `WebArchiveDetail` has not loaded yet.
fn render_empty_or_error(
    cx: &Cx<State>,
    archive_id: &str,
    snapshot_id: Option<&str>,
    rec: Option<&ArchiveOpenRecord>,
) -> El {
    let t = tok(cx);

    if let Some(err) = rec.and_then(|r| r.error.as_deref()) {
        let aid_retry = archive_id.to_owned();
        let snap_retry = rec
            .and_then(|r| r.selected_snapshot_id.clone())
            .or_else(|| snapshot_id.map(str::to_owned));
        return col()
            .key(format!("webarchive/{archive_id}/error"))
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .items_center()
            .justify_center()
            .gap(10.0)
            .padding(24.0)
            .child(icons::alert_triangle(22.0, t.status_danger_fg))
            .child(
                text("Could not load web archive.")
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                text(err)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.status_danger_fg)
                    .wrap()
                    .max_w(480.0),
            )
            .child(
                button_with(
                    cx,
                    ButtonContent::IconText {
                        icon: icons::refresh_cw(13.0, t.fg_primary),
                        text: "Retry".to_owned(),
                    },
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                        .key(format!("webarchive/{archive_id}/retry-detail"))
                        .has_svg(true),
                )
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    fetch_detail(st, aid_retry.clone(), snap_retry.clone());
                    tx.instant();
                }),
            );
    }

    // Loading skeleton matching WebArchiveViewer.tsx (`h-8 w-2/3`, `h-4 w-1/3`, `h-64 w-full`).
    col()
        .key(format!("webarchive/{archive_id}/loading-skeleton"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .padding(24.0)
        .gap(16.0)
        .child(
            el()
                .w(420.0)
                .max_w(600.0)
                .h(32.0)
                .radius(radius::SM)
                .fill(t.bg_layer_2),
        )
        .child(el().w(220.0).h(16.0).radius(radius::SM).fill(t.bg_layer_2))
        .child(
            el()
                .w_full()
                .h(256.0)
                .radius(radius::MD)
                .fill(t.bg_layer_2),
        )
}

/// Full loaded `WebArchiveViewer` layout (header bar, toast, format tab bar, split body + rail,
/// delete confirmation dialog).
#[allow(clippy::too_many_arguments)]
fn render_loaded_viewer(
    s: &State,
    cx: &mut Cx<State>,
    archive_id: &str,
    snapshot_id: Option<&str>,
    host: &ViewHost,
    rec: &ArchiveOpenRecord,
    detail: &WebArchiveDetail,
    ui: Option<&ArchiveUiState>,
) -> El {
    let t = tok(cx);
    let active_snap = active_snapshot(rec, snapshot_id);
    let formats = active_formats(rec, snapshot_id);
    let snap_id_opt = active_snap.map(|sn| sn.id.as_str());

    let display_url = detail
        .manifest
        .as_ref()
        .map(|m| m.final_url.as_str())
        .filter(|u| !u.is_empty())
        .unwrap_or(detail.item.url.as_str());

    let host_tag = match host {
        ViewHost::FullWindow => "win".to_owned(),
        ViewHost::Tile { tile_id, .. } => format!("tile-{tile_id}"),
    };
    let web_key = format!(
        "webarchive:{host_tag}:{archive_id}:{}",
        snap_id_opt.unwrap_or("latest")
    );

    let mut shell = col()
        .key(format!("webarchive/{archive_id}/viewer"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_layer_1);

    // 1. Top bar
    shell = shell.child(render_top_bar(
        s,
        cx,
        archive_id,
        rec,
        detail,
        active_snap,
        display_url,
        ui,
    ));

    // 2. Transient status toast banner (if active)
    if let Some((toast, _)) = ui.and_then(|u| u.toast.as_ref()) {
        shell = shell.child(render_toast_banner(cx, archive_id, toast.tone, &toast.message));
    }

    // 3. Format segmented tabs (`Reader`, `Original page`, `Screenshot`) + Page zoom controls
    shell = shell.child(render_format_tab_bar(
        cx,
        archive_id,
        rec,
        formats,
        ui,
        &web_key,
    ));

    // 4. Main content pane + collapsible right rail
    let content_el = match rec.active_tab {
        ArchiveViewerTab::Page => render_page_tab(
            cx,
            archive_id,
            rec,
            detail,
            formats,
            snap_id_opt,
            ui,
            &web_key,
        ),
        ArchiveViewerTab::Shot => render_shot_tab(
            cx,
            archive_id,
            rec,
            detail,
            formats,
            snap_id_opt,
            ui,
        ),
        ArchiveViewerTab::Reader
        | ArchiveViewerTab::Links
        | ArchiveViewerTab::Meta
        | ArchiveViewerTab::Text => render_reader_tab(
            cx,
            archive_id,
            rec,
            detail,
            formats,
            snap_id_opt,
            ui,
        ),
    };

    let mut body_row = row()
        .key(format!("webarchive/{archive_id}/body"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(
            col()
                .key(format!("webarchive/{archive_id}/main-pane"))
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .h_full()
                .fill(t.bg_page)
                .child(content_el),
        );

    let is_narrow = cx.window_width() < MOBILE_BREAKPOINT;
    if rec.show_meta_drawer && !is_narrow {
        body_row = body_row.child(render_side_rail(
            cx,
            archive_id,
            detail,
            active_snap,
            formats,
        ));
    }

    shell = shell.child(body_row);

    // 5. Delete confirmation modal dialog
    if let Some(target) = ui.and_then(|u| u.delete_confirm.clone()) {
        shell = shell.child(render_delete_dialog(
            cx,
            archive_id,
            &detail.item.title,
            target,
            ui.is_some_and(|u| u.deleting),
            host,
        ));
    }

    shell
}

/// Top bar: site monogram, clickable URL pill, snapshot switcher dropdown, offline badge,
/// Open live, Re-archive, Details rail toggle, and More dropdown menu.
#[allow(clippy::too_many_arguments)]
fn render_top_bar(
    s: &State,
    cx: &Cx<State>,
    archive_id: &str,
    rec: &ArchiveOpenRecord,
    detail: &WebArchiveDetail,
    active_snap: Option<&WebArchiveSnapshotRow>,
    display_url: &str,
    ui: Option<&ArchiveUiState>,
) -> El {
    let t = tok(cx);
    let item = &detail.item;
    let is_https = display_url.starts_with("https://");
    let parts = split_display_url(display_url, &item.site);
    let offline_here = active_snap
        .map(|sn| sn.offline_here)
        .unwrap_or(item.offline_here);
    let active_engine = active_snap
        .map(|sn| sn.engine.as_str())
        .unwrap_or(item.engine.as_str());
    let compact_w = cx.window_width() < 900.0;

    // Site monogram badge (24x24, radius 6)
    let site_badge = el()
        .key(format!("webarchive/{archive_id}/site-badge"))
        .size(24.0, 24.0)
        .radius(6.0)
        .fill(site_badge_color(t, &item.site))
        .center()
        .child(
            text(site_initial(&item.site))
                .font(text_px(11.0, 14.0, weight::BOLD))
                .color(t.fg_inverse),
        );

    // Clickable read-only URL pill highlighting the host in primary medium weight.
    let full_url_text = format!("{}{}{}", parts.proto, parts.host, parts.rest);
    let host_start = parts.proto.len();
    let host_end = host_start + parts.host.len();
    let url_spans = if host_end > host_start {
        vec![
            Span::new(host_start, host_end)
                .color(t.fg_primary)
                .weight(weight::MEDIUM),
        ]
    } else {
        Vec::new()
    };

    let aid_url = archive_id.to_owned();
    let url_to_open = display_url.to_owned();
    let mut url_pill = row()
        .key(format!("webarchive/{archive_id}/url-bar"))
        .role("button")
        .label(format!("Open live URL: {display_url}"))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .h(28.0)
        .grow(1.0)
        .min_w(0.0)
        .px(10.0)
        .gap(6.0)
        .items_center()
        .radius(radius::SM)
        .fill(t.bg_page)
        .hover_fill(t.bg_layer_2.alpha(0.65))
        .border(1.0, t.border_default)
        .on_press(move |st: &mut State, tx: &mut Tx| {
            open_live_url(st, &aid_url, &url_to_open, tx);
        });

    if is_https {
        url_pill = url_pill.child(icons::lock(12.0, t.fg_tertiary));
    }
    url_pill = url_pill.child(
        rich(full_url_text, url_spans)
            .font(text_px(11.5, 16.0, weight::NORMAL).family(font::MONO))
            .color(t.fg_secondary)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );
    let url_pill = tooltip(url_pill, display_url.to_owned());

    // Snapshot switcher dropdown
    let snap_menu = render_snapshot_dropdown(s, cx, archive_id, detail, active_snap);

    // Offline copy badge
    let (badge_bg, badge_fg, badge_text) = if offline_here {
        (
            t.status_success_bg,
            t.status_success_fg,
            if compact_w {
                "Offline".to_owned()
            } else {
                "Offline copy".to_owned()
            },
        )
    } else {
        (t.bg_layer_2, t.fg_secondary, format!("On {active_engine}"))
    };
    let offline_badge = row()
        .key(format!("webarchive/{archive_id}/offline-badge"))
        .h(22.0)
        .px(8.0)
        .gap(6.0)
        .items_center()
        .radius(radius::FULL)
        .fill(badge_bg)
        .child(el().size(6.0, 6.0).radius(radius::FULL).fill(badge_fg))
        .child(
            text(badge_text)
                .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                .color(badge_fg),
        );

    // Action cluster: Open live, Re-archive, Details rail toggle, More menu
    let aid_live = archive_id.to_owned();
    let live_url = display_url.to_owned();
    let open_live_content = if compact_w {
        ButtonContent::Icon(icons::external_link(14.0, t.fg_secondary))
    } else {
        ButtonContent::Children(vec![
            text("Open live")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
            icons::external_link(14.0, t.fg_secondary),
        ])
    };
    let open_live_btn = tooltip(
        button_with(
            cx,
            open_live_content,
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                .key(format!("webarchive/{archive_id}/open-live"))
                .has_svg(true)
                .a11y_label("Open live"),
        )
        .h(28.0)
        .px(if compact_w { 6.0 } else { 8.0 })
        .gap(4.0)
        .on_press(move |st: &mut State, tx: &mut Tx| {
            open_live_url(st, &aid_live, &live_url, tx);
        }),
        "Open original URL in browser",
    );

    let aid_recap = archive_id.to_owned();
    let recap_url = display_url.to_owned();
    let mut refresh_icon = icons::refresh_cw(12.0, t.fg_primary);
    if rec.recapturing {
        refresh_icon = refresh_icon.looping(LoopSpec::rotation(1.0).essential(true));
    }
    let rearchive_content = if compact_w {
        ButtonContent::Icon(refresh_icon)
    } else {
        ButtonContent::Children(vec![
            refresh_icon,
            text(if rec.recapturing {
                "Archiving…"
            } else {
                "Re-archive"
            })
            .font(text_xs(weight::MEDIUM))
            .color(t.fg_primary),
        ])
    };
    let rearchive_btn = tooltip(
        button_with(
            cx,
            rearchive_content,
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("webarchive/{archive_id}/rearchive"))
                .disabled(rec.recapturing)
                .has_svg(true)
                .a11y_label("Re-archive"),
        )
        .h(28.0)
        .px(if compact_w { 6.0 } else { 8.0 })
        .gap(4.0)
        .on_press(move |st: &mut State, tx: &mut Tx| {
            recapture(st, &aid_recap, recap_url.clone(), tx);
        }),
        "Capture a fresh snapshot",
    );

    let aid_rail = archive_id.to_owned();
    let rail_open = rec.show_meta_drawer;
    let rail_icon_color = if rail_open {
        t.fg_primary
    } else {
        t.fg_secondary
    };
    let mut rail_btn = button_with(
        cx,
        ButtonContent::Icon(icons::panel_right(16.0, rail_icon_color)),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
            .key(format!("webarchive/{archive_id}/toggle-rail"))
            .a11y_label(if rail_open {
                "Hide details"
            } else {
                "Show details"
            }),
    )
    .size(28.0, 28.0)
    .on_press(move |st: &mut State, tx: &mut Tx| {
        let r = st
            .viewers
            .webarchive
            .by_id
            .entry(aid_rail.clone())
            .or_default();
        r.show_meta_drawer = !r.show_meta_drawer;
        tx.instant();
    });
    if rail_open {
        rail_btn = rail_btn.fill(t.bg_layer_2);
    }
    let rail_btn = tooltip(
        rail_btn,
        if rail_open {
            "Hide details"
        } else {
            "Show details"
        },
    );

    let more_menu = render_more_actions_menu(s, cx, archive_id, detail, active_snap, ui);

    row()
        .key(format!("webarchive/{archive_id}/top-bar"))
        .w_full()
        .px(16.0)
        .py(8.0)
        .gap(8.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_default)
        .child(site_badge)
        .child(url_pill)
        .child(snap_menu)
        .child(offline_badge)
        .child(
            row()
                .key(format!("webarchive/{archive_id}/top-actions"))
                .items_center()
                .gap(4.0)
                .child(open_live_btn)
                .child(rearchive_btn)
                .child(rail_btn)
                .child(more_menu),
        )
}

/// Snapshot switcher dropdown listing every [`WebArchiveSnapshotRow`] (newest first).
fn render_snapshot_dropdown(
    s: &State,
    cx: &Cx<State>,
    archive_id: &str,
    detail: &WebArchiveDetail,
    active_snap: Option<&WebArchiveSnapshotRow>,
) -> El {
    let t = tok(cx);
    let menu_key = format!("webarchive/{archive_id}/snapshot-menu");
    let open = s.ui.is_open(&menu_key);
    let captured_ts = active_snap
        .map(|sn| sn.captured_at)
        .unwrap_or(detail.item.captured_at);
    let count = detail.snapshots.len();
    let label_text = if count > 1 {
        format!("{} ({count})", format_archive_date(captured_ts))
    } else {
        format_archive_date(captured_ts)
    };

    let trigger = button_with(
        cx,
        ButtonContent::Children(vec![
            text(label_text)
                .font(text_px(11.5, 16.0, weight::MEDIUM))
                .color(t.fg_secondary),
            icons::chevron_down(12.0, t.fg_tertiary),
        ]),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .key(format!("{menu_key}/trigger"))
            .has_svg(true)
            .a11y_label("Switch snapshot"),
    )
    .h(26.0)
    .px(8.0)
    .gap(4.0);

    let mut entries: Vec<DropdownEntry> = Vec::with_capacity(detail.snapshots.len() + 1);
    entries.push(DropdownEntry::Label(
        format!("Snapshots ({count})"),
        false,
    ));

    for (idx, snap) in detail.snapshots.iter().enumerate() {
        let is_selected = active_snap.is_some_and(|a| a.id == snap.id);
        let delta_label = if let Some(d) = snap.word_delta {
            if d >= 0 {
                format!("+{d}w")
            } else {
                format!("{d}w")
            }
        } else if idx + 1 == count {
            "first".to_owned()
        } else {
            format!("{}w", snap.words.unwrap_or(0))
        };

        let aid_pick = archive_id.to_owned();
        let snap_id_pick = snap.id.clone();
        let item_label = format!("{} · {}", format_archive_date(snap.captured_at), snap.engine);
        let mut props = DropdownMenuItemProps::default().trailing(
            text(delta_label)
                .font(text_px(10.5, 14.0, weight::NORMAL).family(font::MONO))
                .color(t.fg_tertiary),
        );
        if is_selected {
            props = props.icon(icons::check(13.0, t.fg_primary));
        } else {
            props = props.inset(true);
        }

        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/item/{}", snap.id),
            item_label,
            props,
            move |st: &mut State, tx: &mut Tx| {
                select_snapshot(st, &aid_pick, snap_id_pick.clone(), tx);
            },
        )));
    }

    dropdown_menu_with(
        cx,
        menu_key,
        open,
        trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(240.0)
            .max_height(320.0)
            .a11y_label("Archive snapshots"),
    )
}

/// Top-right overflow menu (`Save for later`, `Copy archive link`, `Delete this snapshot`,
/// `Delete archive`).
fn render_more_actions_menu(
    s: &State,
    cx: &Cx<State>,
    archive_id: &str,
    detail: &WebArchiveDetail,
    active_snap: Option<&WebArchiveSnapshotRow>,
    ui: Option<&ArchiveUiState>,
) -> El {
    let t = tok(cx);
    let menu_key = format!("webarchive/{archive_id}/more-menu");
    let open = s.ui.is_open(&menu_key);
    let is_later = detail.item.later;
    let copied = ui
        .and_then(|u| u.copied_until)
        .is_some_and(|until| Instant::now() < until);

    let trigger = button_with(
        cx,
        ButtonContent::Icon(icons::more_horizontal(16.0, t.fg_secondary)),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
            .key(format!("{menu_key}/trigger"))
            .a11y_label("More archive actions"),
    )
    .size(28.0, 28.0);

    let aid_later = archive_id.to_owned();
    let later_item = dropdown_menu_item(
        cx,
        &menu_key,
        format!("{menu_key}/later"),
        if is_later {
            "Remove from Later"
        } else {
            "Save for later"
        },
        DropdownMenuItemProps::default().icon(icons::bookmark(14.0, t.fg_secondary)),
        move |st: &mut State, tx: &mut Tx| {
            toggle_later(st, &aid_later, !is_later, tx);
        },
    );

    let aid_copy = archive_id.to_owned();
    let copy_icon = if copied {
        icons::check(14.0, t.status_success_fg)
    } else {
        icons::copy(14.0, t.fg_secondary)
    };
    let copy_item = dropdown_menu_item(
        cx,
        &menu_key,
        format!("{menu_key}/copy-link"),
        if copied {
            "Copied archive link"
        } else {
            "Copy archive link"
        },
        DropdownMenuItemProps::default().icon(copy_icon),
        move |st: &mut State, tx: &mut Tx| {
            copy_archive_link(st, &aid_copy, tx);
        },
    );

    let mut entries = vec![
        DropdownEntry::Item(later_item),
        DropdownEntry::Item(copy_item),
        DropdownEntry::Separator,
    ];

    if let Some(snap) = active_snap
        && detail.snapshots.len() > 1
    {
        let aid_del_snap = archive_id.to_owned();
        let snap_del_id = snap.id.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/delete-snapshot"),
            "Delete this snapshot",
            DropdownMenuItemProps::default()
                .destructive()
                .icon(icons::trash_2(14.0, t.status_danger_fg)),
            move |st: &mut State, tx: &mut Tx| {
                st.viewers.webarchive.ui_mut(&aid_del_snap).delete_confirm =
                    Some(DeleteTarget::Snapshot(snap_del_id.clone()));
                tx.instant();
            },
        )));
    }

    let aid_del_all = archive_id.to_owned();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        format!("{menu_key}/delete-archive"),
        "Delete archive",
        DropdownMenuItemProps::default()
            .destructive()
            .icon(icons::trash_2(14.0, t.status_danger_fg)),
        move |st: &mut State, tx: &mut Tx| {
            st.viewers.webarchive.ui_mut(&aid_del_all).delete_confirm =
                Some(DeleteTarget::Archive);
            tx.instant();
        },
    )));

    dropdown_menu_with(
        cx,
        menu_key,
        open,
        trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(196.0)
            .a11y_label("More archive actions"),
    )
}

/// Compact dismissible toast bar rendered under the header when an action posts feedback.
fn render_toast_banner(cx: &Cx<State>, archive_id: &str, tone: ToastTone, message: &str) -> El {
    let t = tok(cx);
    let (bg, fg, border) = match tone {
        ToastTone::Info => (t.status_info_bg, t.status_info_fg, t.status_info_border),
        ToastTone::Success => (
            t.status_success_bg,
            t.status_success_fg,
            t.status_success_border,
        ),
        ToastTone::Error => (
            t.status_danger_bg,
            t.status_danger_fg,
            t.status_danger_border,
        ),
    };
    let aid_dismiss = archive_id.to_owned();
    row()
        .key(format!("webarchive/{archive_id}/toast"))
        .w_full()
        .px(16.0)
        .py(6.0)
        .gap(8.0)
        .items_center()
        .fill(bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], border.alpha(0.35))
        .child(
            text(message)
                .font(text_xs(weight::MEDIUM))
                .color(fg)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            button_with(
                cx,
                ButtonContent::Icon(icons::x(12.0, fg)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("webarchive/{archive_id}/toast-dismiss"))
                    .a11y_label("Dismiss notification"),
            )
            .size(20.0, 20.0)
            .on_press(move |st: &mut State, tx: &mut Tx| {
                st.viewers.webarchive.ui_mut(&aid_dismiss).toast = None;
                tx.instant();
            }),
        )
}

/// Format tab strip (`Reader` | `Original page` | `Screenshot`) with `Original page` zoom controls,
/// matching `WebArchiveViewer.tsx`.
fn render_format_tab_bar(
    cx: &Cx<State>,
    archive_id: &str,
    rec: &ArchiveOpenRecord,
    formats: Option<&Formats>,
    ui: Option<&ArchiveUiState>,
    web_key: &str,
) -> El {
    let t = tok(cx);
    let reader_available = formats.is_some_and(|f| {
        is_format_usable(Some(&f.reader_html)) || is_format_usable(Some(&f.reader_md))
    });
    let page_available = formats.is_some_and(|f| is_format_usable(Some(&f.page_html)));
    let shot_available = formats.is_some_and(|f| is_format_usable(Some(&f.shot)));

    let reader_size = formats.map_or(0, |f| {
        f.reader_html.bytes.unwrap_or(0) + f.reader_md.bytes.unwrap_or(0)
    });
    let page_size = formats.and_then(|f| f.page_html.bytes).unwrap_or(0);
    let shot_size = formats.and_then(|f| f.shot.bytes).unwrap_or(0);

    let reader_reason = formats
        .and_then(|f| f.reader_md.reason.as_deref().or(Some(f.reader_md.status.as_str())))
        .unwrap_or("off");
    let page_reason = formats
        .and_then(|f| f.page_html.reason.as_deref().or(Some(f.page_html.status.as_str())))
        .unwrap_or("off");
    let shot_reason = formats
        .and_then(|f| f.shot.reason.as_deref().or(Some(f.shot.status.as_str())))
        .unwrap_or("off");

    let tab_specs: [(ArchiveViewerTab, &str, bool, Option<String>, Option<&str>); 3] = [
        (
            ArchiveViewerTab::Reader,
            "Reader",
            reader_available,
            (reader_size > 0).then(|| format_bytes(reader_size)),
            (!reader_available).then_some(reader_reason),
        ),
        (
            ArchiveViewerTab::Page,
            "Original page",
            page_available,
            (page_size > 0).then(|| format_bytes(page_size)),
            (!page_available).then_some(page_reason),
        ),
        (
            ArchiveViewerTab::Shot,
            "Screenshot",
            shot_available,
            (shot_size > 0).then(|| format_bytes(shot_size)),
            (!shot_available).then_some(shot_reason),
        ),
    ];

    let effective_tab = match rec.active_tab {
        ArchiveViewerTab::Page => ArchiveViewerTab::Page,
        ArchiveViewerTab::Shot => ArchiveViewerTab::Shot,
        _ => ArchiveViewerTab::Reader,
    };

    let mut tabs_row = row()
        .key(format!("webarchive/{archive_id}/tab-list"))
        .role("tablist")
        .label("Archive formats")
        .items_end()
        .gap(4.0)
        .min_w(0.0)
        .scroll_x();

    for (tab, label, available, badge, reason) in tab_specs {
        let active = effective_tab == tab;
        let aid_tab = archive_id.to_owned();
        let label_color = if active {
            t.fg_primary
        } else {
            t.fg_secondary
        };
        let border_color = if active {
            t.fg_primary
        } else {
            Color::TRANSPARENT
        };

        let mut btn = row()
            .key(format!("webarchive/{archive_id}/tab/{tab:?}"))
            .role("tab")
            .label(label)
            .focusable(available)
            .press_on_return()
            .disabled(!available)
            .cursor(if available {
                Cursor::Pointer
            } else {
                Cursor::NotAllowed
            })
            .h(34.0)
            .px(10.0)
            .gap(6.0)
            .items_center()
            .border_sides([0.0, 0.0, 2.0, 0.0], border_color)
            .child(
                text(label)
                    .font(text_px(
                        12.5,
                        16.0,
                        if active {
                            weight::SEMIBOLD
                        } else {
                            weight::NORMAL
                        },
                    ))
                    .color(label_color),
            );

        if let Some(meta) = badge {
            btn = btn.child(
                text(meta)
                    .font(text_px(10.5, 14.0, weight::NORMAL).family(font::MONO))
                    .color(label_color.alpha(0.75)),
            );
        }

        if !available {
            btn = btn.opacity(0.45);
        } else {
            btn = btn
                .hover_fill(t.bg_layer_2.alpha(0.45))
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    select_tab(st, &aid_tab, tab, tx);
                });
        }

        if let Some(r) = reason {
            btn = tooltip(btn, format!("Unavailable ({r})"));
        }
        tabs_row = tabs_row.child(btn);
    }

    // Right side of tab strip: Page zoom controls only (`WebArchiveViewer.tsx` lines 649–675).
    let mut right_tools = row()
        .key(format!("webarchive/{archive_id}/tab-tools"))
        .items_center()
        .gap(4.0)
        .pb(6.0);

    if effective_tab == ArchiveViewerTab::Page && page_available {
        let page_zoom = ui.map_or(100, |u| u.page_zoom);
        let aid_out = archive_id.to_owned();
        let aid_in = archive_id.to_owned();
        let wk_out = web_key.to_owned();
        let wk_in = web_key.to_owned();

        right_tools = right_tools
            .child(
                button_with(
                    cx,
                    ButtonContent::Icon(icons::zoom_out(14.0, t.fg_secondary)),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                        .key(format!("webarchive/{archive_id}/page-zoom-out"))
                        .a11y_label("Zoom out"),
                )
                .size(24.0, 24.0)
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    let cur = st
                        .viewers
                        .webarchive
                        .ui_for(&aid_out)
                        .map_or(100, |u| u.page_zoom);
                    set_page_zoom_for_key(
                        st,
                        &aid_out,
                        Some(&wk_out),
                        cur.saturating_sub(15),
                        tx,
                    );
                }),
            )
            .child(
                row()
                    .w(40.0)
                    .justify_center()
                    .items_center()
                    .child(
                        text(format!("{page_zoom}%"))
                            .font(text_px(11.0, 14.0, weight::NORMAL).family(font::MONO))
                            .color(t.fg_secondary),
                    ),
            )
            .child(
                button_with(
                    cx,
                    ButtonContent::Icon(icons::zoom_in(14.0, t.fg_secondary)),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                        .key(format!("webarchive/{archive_id}/page-zoom-in"))
                        .a11y_label("Zoom in"),
                )
                .size(24.0, 24.0)
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    let cur = st
                        .viewers
                        .webarchive
                        .ui_for(&aid_in)
                        .map_or(100, |u| u.page_zoom);
                    set_page_zoom_for_key(
                        st,
                        &aid_in,
                        Some(&wk_in),
                        cur.saturating_add(15),
                        tx,
                    );
                }),
            );
    }

    row()
        .key(format!("webarchive/{archive_id}/format-tabs"))
        .w_full()
        .h(40.0)
        .px(16.0)
        .gap(8.0)
        .items_end()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_default)
        .child(tabs_row)
        .child(spacer())
        .child(right_tools)
}

/// `Reader` tab: editorial serif typography (`660 px` measure) rendered with `rune_kit::Markdown`,
/// live search highlights via `rune_kit::markdown::find`, clickable `http(s)` links, and
/// loading/error/unavailable fallbacks.
fn render_reader_tab(
    cx: &Cx<State>,
    archive_id: &str,
    rec: &ArchiveOpenRecord,
    detail: &WebArchiveDetail,
    formats: Option<&Formats>,
    snap_id: Option<&str>,
    ui: Option<&ArchiveUiState>,
) -> El {
    let t = tok(cx);
    let k = kit(cx);
    let item = &detail.item;
    let manifest = detail.manifest.as_ref();
    let title = manifest
        .map(|m| m.title.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(item.title.as_str());

    let mut meta_parts: Vec<String> = Vec::new();
    if let Some(byline) = manifest
        .and_then(|m| m.byline.as_deref())
        .filter(|s| !s.trim().is_empty())
    {
        meta_parts.push(format!("By {}", byline.trim()));
    }
    if let Some(published) = manifest
        .and_then(|m| m.published.as_deref())
        .filter(|s| !s.is_empty())
    {
        let date_str: String = published.chars().take(10).collect();
        meta_parts.push(date_str);
    }
    if let Some(mins) = manifest.map(|m| m.reading_min).filter(|&m| m > 0) {
        meta_parts.push(format!("{mins} min read"));
    }
    if item.credentialed {
        meta_parts.push("captured from your signed-in session".to_owned());
    }
    let meta_line = meta_parts.join(" · ");

    // Resolve Markdown source: prefer `reader_md`, fall back to sanitized `reader_html` converted
    // to Markdown so `rune_kit::Markdown` always handles layout, links, selection, and highlights.
    let md_payload = lookup_cached_format(&rec.formats, snap_id, FORMAT_READER_MD);
    let html_payload = lookup_cached_format(&rec.formats, snap_id, FORMAT_READER_HTML);

    let md_key = format_cache_key(snap_id, FORMAT_READER_MD);
    let html_key = format_cache_key(snap_id, FORMAT_READER_HTML);
    let is_loading = ui.is_some_and(|u| {
        u.loading_formats.contains(&md_key) || u.loading_formats.contains(&html_key)
    });
    let format_err = ui.and_then(|u| {
        u.format_errors
            .get(&md_key)
            .or_else(|| u.format_errors.get(&html_key))
            .cloned()
    });

    let resolved_md: Option<String> = if let Some(p) = md_payload.filter(|p| !p.data.trim().is_empty()) {
        Some(p.data.clone())
    } else {
        html_payload
            .filter(|p| !p.data.trim().is_empty())
            .map(|p| reader_html_to_markdown(&sanitize_reader_html_client(&p.data)))
    };

    let article_body = if let Some(md_src) = resolved_md {
        let md_style = MarkdownStyle::from_kit(&k)
            .text(t.fg_primary)
            .muted(t.fg_secondary)
            .link(t.fg_accent)
            .link_hover(t.fg_accent_hover)
            .inline_code_bg(t.bg_layer_2)
            .code_block(t.bg_layer_2, t.border_default)
            .code_block_radius(8.0)
            .quote(t.border_strong, 2.0, 14.0, t.fg_secondary)
            .rule(t.border_default)
            .body_font(TextStyle::new(16.5, weight::NORMAL).lh(27.2).family(font::SERIF))
            .heading_font(1, TextStyle::new(24.0, weight::BOLD).lh(30.0).family(font::SERIF))
            .heading_font(2, TextStyle::new(20.0, weight::BOLD).lh(27.0).family(font::SERIF))
            .heading_font(3, TextStyle::new(18.0, weight::BOLD).lh(25.0).family(font::SERIF))
            .code_block_font(text_xs_mono(weight::NORMAL))
            .paragraph_margin(0.0, 14.0);

        let aid_link = archive_id.to_owned();
        Markdown::new(md_src)
            .key(format!(
                "webarchive/{archive_id}/reader-md/{}",
                snap_id.unwrap_or("latest")
            ))
            .selectable(true)
            .scroll_wide(true)
            .wrap_anywhere(true)
            .on_link_key(archive_id)
            .on_link_tx::<State>(move |st, href, tx| {
                open_live_url(st, &aid_link, href, tx);
            })
            .render(&md_style)
    } else if is_loading {
        col()
            .key(format!("webarchive/{archive_id}/reader-loading"))
            .w_full()
            .gap(12.0)
            .child(el().w_full().h(16.0).radius(radius::SM).fill(t.bg_layer_2))
            .child(el().w(560.0).max_w(600.0).h(16.0).radius(radius::SM).fill(t.bg_layer_2))
            .child(el().w(480.0).max_w(520.0).h(16.0).radius(radius::SM).fill(t.bg_layer_2))
    } else if let Some(err) = format_err {
        let retry_fmt = if formats.is_some_and(|f| is_format_usable(Some(&f.reader_md))) {
            FORMAT_READER_MD
        } else {
            FORMAT_READER_HTML
        };
        render_format_error(cx, archive_id, snap_id, retry_fmt, "Reader view failed to load", &err)
    } else {
        render_format_unavailable(
            cx,
            archive_id,
            "Reader view is unavailable for this snapshot.",
            formats.and_then(|f| f.reader_md.reason.as_deref()),
        )
    };

    let mut article = col()
        .key(format!("webarchive/{archive_id}/reader-article"))
        .w_full()
        .max_w(660.0)
        .min_w(0.0)
        .px(28.0)
        .py(28.0)
        .child(
            text(item.site.to_uppercase())
                .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                .color(t.fg_tertiary),
        )
        .child(
            text(title)
                .font(TextStyle::new(30.0, weight::BOLD).lh(35.4).family(font::SERIF))
                .color(t.fg_primary)
                .wrap()
                .selectable(true)
                .pt(8.0)
                .pb(10.0),
        );

    if !meta_line.is_empty() {
        article = article.child(
            text(meta_line)
                .font(text_px(12.5, 18.0, weight::NORMAL))
                .color(t.fg_secondary)
                .wrap()
                .pb(20.0),
        );
    }

    article = article.child(article_body);

    col()
        .key(format!("webarchive/{archive_id}/reader-scroll"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .items_center()
        .scroll(ScrollSpec::default())
        .child(article)
}

/// `Original page` (`Page`) tab: sandboxed archived HTML hosted via `crate::web::web_view`
/// (`WebSandbox::Artifact`, strict CSP, zero scripts/network). Unmounting when leaving the tab
/// or closing the route/tile automatically releases the native `wry::WebView` surface.
#[allow(clippy::too_many_arguments)]
fn render_page_tab(
    cx: &mut Cx<State>,
    archive_id: &str,
    rec: &ArchiveOpenRecord,
    detail: &WebArchiveDetail,
    formats: Option<&Formats>,
    snap_id: Option<&str>,
    ui: Option<&ArchiveUiState>,
    web_key: &str,
) -> El {
    let t = tok(cx);
    let page_payload = lookup_cached_format(&rec.formats, snap_id, FORMAT_PAGE_HTML);
    let cache_key = format_cache_key(snap_id, FORMAT_PAGE_HTML);
    let is_loading = ui.is_some_and(|u| u.loading_formats.contains(&cache_key));
    let format_err = ui.and_then(|u| u.format_errors.get(&cache_key).cloned());

    if let Some(payload) = page_payload.filter(|p| !p.data.trim().is_empty()) {
        if rune::is_headless() {
            // Headless tests have no native OS WebView; render a faithful sandbox preview summary.
            return col()
                .key(format!("webarchive/{archive_id}/page-headless"))
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .items_center()
                .justify_center()
                .gap(10.0)
                .padding(28.0)
                .child(icons::globe(24.0, t.fg_accent))
                .child(
                    text(format!("Archived HTML: {}", detail.item.title))
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .wrap(),
                )
                .child(
                    text(format!(
                        "{} · strict CSP sandbox (scripts & network disabled)",
                        format_bytes(payload.bytes.max(payload.data.len() as u64))
                    ))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap(),
                );
        }

        let sandboxed_html = build_sandboxed_srcdoc(&payload.data);
        let spec = WebSpec {
            key: web_key.to_owned(),
            source: WebSource::Html {
                html: sandboxed_html,
                base_url: None,
            },
            height: WebHeight::Fill,
            themed: false,
            sandbox: WebSandbox::Artifact,
            transparent: false,
        };

        let aid_ev = archive_id.to_owned();
        let wk_ev = web_key.to_owned();
        let surface = web_view(&spec, cx, move |st: &mut State, ev: WebEvent, tx: &mut Tx| {
            match ev {
                WebEvent::LinkClicked(href) => {
                    open_live_url(st, &aid_ev, &href, tx);
                }
                WebEvent::Loading(loading) => {
                    on_web_loading(st, &aid_ev, &wk_ev, loading);
                }
                _ => {}
            }
        });

        return col()
            .key(format!("webarchive/{archive_id}/page-surface-wrap"))
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .child(surface);
    }

    if is_loading {
        return col()
            .key(format!("webarchive/{archive_id}/page-loading"))
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .padding(24.0)
            .child(
                el()
                    .w_full()
                    .h(384.0)
                    .radius(radius::MD)
                    .fill(t.bg_layer_2),
            );
    }

    if let Some(err) = format_err {
        return render_format_error(
            cx,
            archive_id,
            snap_id,
            FORMAT_PAGE_HTML,
            "Single-file page failed to load",
            &err,
        );
    }

    render_format_unavailable(
        cx,
        archive_id,
        "Single-file page is unavailable for this snapshot.",
        formats.and_then(|f| f.page_html.reason.as_deref()),
    )
}

/// `Screenshot` (`Shot`) tab: zoom/pan screenshot rendered via `rune_kit::media_viewer::MediaViewer`,
/// with the 16 384 px truncation notice banner when applicable.
fn render_shot_tab(
    cx: &Cx<State>,
    archive_id: &str,
    rec: &ArchiveOpenRecord,
    detail: &WebArchiveDetail,
    formats: Option<&Formats>,
    snap_id: Option<&str>,
    ui: Option<&ArchiveUiState>,
) -> El {
    let t = tok(cx);
    let k = kit(cx);
    let shot_payload = lookup_cached_format(&rec.formats, snap_id, FORMAT_SHOT);
    let cache_key = format_cache_key(snap_id, FORMAT_SHOT);
    let is_loading = ui.is_some_and(|u| u.loading_formats.contains(&cache_key) || u.shot_decoding);
    let format_err = ui.and_then(|u| {
        u.format_errors
            .get(&cache_key)
            .cloned()
            .or_else(|| u.shot_decode_error.clone())
    });

    let shot_truncated = shot_payload
        .and_then(|p| p.truncated)
        .or_else(|| formats.and_then(|f| f.shot.truncated))
        .unwrap_or(false);

    // Resolve decoded Pixels: prefer state-decoded `ui.shot_pixels`, with a headless fallback
    // for fixture records that seeded `formats["shot"]` directly without running `ensure_loaded`.
    let pixels_opt: Option<Pixels> = ui
        .and_then(|u| u.shot_pixels.clone())
        .or_else(|| {
            shot_payload
                .filter(|p| !p.data.is_empty() && rune::is_headless())
                .and_then(|p| decode_shot_headless_cached(&cache_key, &p.data))
        });

    let mut wrap = col()
        .key(format!("webarchive/{archive_id}/shot-root"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0);

    if shot_truncated {
        wrap = wrap.child(
            row()
                .key(format!("webarchive/{archive_id}/shot-truncated"))
                .w_full()
                .px(16.0)
                .py(8.0)
                .justify_center()
                .child(
                    row()
                        .px(12.0)
                        .py(6.0)
                        .gap(6.0)
                        .items_center()
                        .radius(radius::SM)
                        .fill(t.status_warning_bg)
                        .border(1.0, t.status_warning_border.alpha(0.4))
                        .child(icons::alert_triangle(13.0, t.status_warning_fg))
                        .child(
                            text("Screenshot truncated at 16 384 px height cap.")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.status_warning_fg),
                        ),
                ),
        );
    }

    if let Some(px) = pixels_opt {
        let stage_key = format!("webarchive/{archive_id}/shot-stage");
        let (win_w, win_h) = cx.window_size();
        let fallback_w = (win_w
            - if rec.show_meta_drawer && win_w >= MOBILE_BREAKPOINT {
                RAIL_WIDTH
            } else {
                0.0
            }
            - 32.0)
            .max(240.0);
        let fallback_h = (win_h - 160.0).max(240.0);
        let viewport = cx
            .layout_size(&stage_key)
            .filter(|[w, h]| *w > 16.0 && *h > 16.0)
            .unwrap_or([fallback_w, fallback_h]);

        let default_mv = MediaViewerState::new();
        let mv_state = ui.map(|u| &u.shot_viewer).unwrap_or(&default_mv);
        let aid_lens = archive_id.to_owned();
        let primary_el = el()
            .key(format!("webarchive/{archive_id}/shot-img"))
            .w_full()
            .h_full()
            .pixels_fit(&px, SurfaceFit::Fit);

        let viewer = MediaViewer::new(
            move |st: &mut State| &mut st.viewers.webarchive.ui_mut(&aid_lens).shot_viewer,
            primary_el,
        )
        .key(format!("webarchive/{archive_id}/shot-media-viewer"))
        .label(format!("Screenshot of {}", detail.item.title))
        .show_badges(false)
        .read_only(true)
        .build(mv_state, viewport, &k);

        return wrap.child(
            col()
                .key(stage_key)
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .padding(12.0)
                .child(
                    col()
                        .w_full()
                        .grow(1.0)
                        .min_w(0.0)
                        .min_h(0.0)
                        .radius(radius::SM)
                        .border(1.0, t.border_default)
                        .clip_rounded(radius::SM)
                        .child(viewer),
                ),
        );
    }

    if is_loading {
        return wrap.child(
            col()
                .key(format!("webarchive/{archive_id}/shot-loading"))
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .items_center()
                .padding(24.0)
                .child(
                    el()
                        .w_full()
                        .max_w(768.0)
                        .h(384.0)
                        .radius(radius::MD)
                        .fill(t.bg_layer_2),
                ),
        );
    }

    if let Some(err) = format_err {
        return wrap.child(render_format_error(
            cx,
            archive_id,
            snap_id,
            FORMAT_SHOT,
            "Screenshot failed to load",
            &err,
        ));
    }

    wrap.child(render_format_unavailable(
        cx,
        archive_id,
        "Screenshot is unavailable for this snapshot.",
        formats.and_then(|f| f.shot.reason.as_deref()),
    ))
}

fn decode_shot_headless_cached(cache_key: &str, b64: &str) -> Option<Pixels> {
    HEADLESS_SHOT_CACHE.with(|cell| {
        let mut map = cell.borrow_mut();
        if let Some(cached) = map.get(cache_key) {
            return cached.clone();
        }
        let decoded = decode_base64_bytes(b64)
            .ok()
            .and_then(|raw| rune::raster_rgba_contain(&raw, 2400, 4096, ImageLimits::new()).ok())
            .map(|(w, h, rgba)| Pixels::from_rgba(w, h, rgba));
        map.insert(cache_key.to_owned(), decoded.clone());
        decoded
    })
}

/// Collapsible 268 px right side rail matching `WebArchiveViewer.tsx` (`railContent`):
/// Snapshot definition list (Captured, From, Hash, Tags, Project), Formats status rows,
/// Snapshot history rows, Outbound links quick list, and security footnote.
fn render_side_rail(
    cx: &Cx<State>,
    archive_id: &str,
    detail: &WebArchiveDetail,
    active_snap: Option<&WebArchiveSnapshotRow>,
    formats: Option<&Formats>,
) -> El {
    let t = tok(cx);
    let item = &detail.item;
    let manifest: Option<&ArtifactManifest> = detail.manifest.as_ref();

    let captured_str = format!(
        "{} · {}",
        format_archive_date(
            active_snap
                .map(|sn| sn.captured_at)
                .unwrap_or(item.captured_at)
        ),
        active_snap
            .map(|sn| sn.engine.as_str())
            .unwrap_or(item.engine.as_str())
    );
    let source_str = format!(
        "{}{}",
        active_snap
            .map(|sn| capture_source_label(&sn.source))
            .unwrap_or("url"),
        if active_snap
            .map(|sn| sn.credentialed)
            .unwrap_or(item.credentialed)
        {
            " (signed in)"
        } else {
            ""
        }
    );

    let mut snap_dl = col()
        .w_full()
        .gap(5.0)
        .child(rail_dl_row(cx, "Captured", &captured_str, true, false))
        .child(rail_dl_row(cx, "From", &source_str, false, false));

    if let Some(snap) = active_snap {
        let short_hash: String = snap.id.chars().take(12).collect();
        snap_dl = snap_dl.child(rail_dl_row(cx, "Hash", &short_hash, false, true));
    }

    let tags_value = if item.tags.is_empty() {
        text("—")
            .font(text_xs(weight::NORMAL))
            .color(t.fg_tertiary)
    } else {
        let joined = item
            .tags
            .iter()
            .map(|tg| format!("#{tg}"))
            .collect::<Vec<_>>()
            .join(" ");
        text(joined)
            .font(text_xs(weight::NORMAL))
            .color(t.fg_accent)
            .wrap()
            .grow(1.0)
            .min_w(0.0)
    };

    snap_dl = snap_dl
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_start()
                .child(
                    text("Tags")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w(68.0),
                )
                .child(tags_value),
        )
        .child(rail_dl_row(
            cx,
            "Project",
            item.project.as_deref().filter(|p| !p.is_empty()).unwrap_or("—"),
            false,
            false,
        ));

    let mut rail = col()
        .key(format!("webarchive/{archive_id}/rail-content"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .padding(14.0)
        .gap(16.0)
        .scroll(ScrollSpec::default())
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(rail_heading(cx, "SNAPSHOT"))
                .child(snap_dl),
        );

    // Formats block
    if let Some(fmts) = formats {
        let reader_bytes = fmts.reader_html.bytes.unwrap_or(0) + fmts.reader_md.bytes.unwrap_or(0);
        let mut fmt_col = col()
            .w_full()
            .gap(4.0)
            .child(rail_heading(cx, "FORMATS"))
            .child(rail_format_row(
                cx,
                &fmts.reader_md.status,
                "Reader (md + html)",
                if reader_bytes > 0 {
                    format_bytes(reader_bytes)
                } else {
                    "—".to_owned()
                },
            ))
            .child(rail_format_row(
                cx,
                &fmts.page_html.status,
                "Single-file page",
                fmts.page_html
                    .bytes
                    .filter(|&b| b > 0)
                    .map(format_bytes)
                    .unwrap_or_else(|| "—".to_owned()),
            ))
            .child(rail_format_row(
                cx,
                &fmts.shot.status,
                "Screenshot",
                fmts.shot
                    .bytes
                    .filter(|&b| b > 0)
                    .map(format_bytes)
                    .unwrap_or_else(|| fmts.shot.status.clone()),
            ));

        if let Some(skipped) = manifest.and_then(|m| m.skipped.as_deref())
            && !skipped.is_empty()
        {
            let plural = if skipped.len() == 1 { "" } else { "s" };
            let first_kind = skipped.first().map(|s| s.kind.clone()).unwrap_or_default();
            fmt_col = fmt_col.child(rail_format_row(
                cx,
                "skipped:size",
                &format!("{} skipped asset{plural}", skipped.len()),
                first_kind,
            ));
        }

        rail = rail.child(fmt_col);
    }

    // Snapshot history block
    let snap_count = detail.snapshots.len();
    let mut snaps_col = col()
        .w_full()
        .gap(4.0)
        .child(rail_heading(cx, &format!("SNAPSHOTS · {snap_count}")));

    for (idx, snap) in detail.snapshots.iter().enumerate() {
        let selected = active_snap.is_some_and(|a| a.id == snap.id);
        let aid_snap = archive_id.to_owned();
        let snap_id_pick = snap.id.clone();

        let delta_el = if let Some(delta) = snap.word_delta {
            let delta_color = if delta >= 0 {
                t.status_success_fg
            } else {
                t.status_danger_fg
            };
            let delta_str = if delta >= 0 {
                format!("+{delta}")
            } else {
                delta.to_string()
            };
            row()
                .gap(4.0)
                .items_center()
                .child(
                    text(delta_str)
                        .font(text_px(11.0, 15.0, weight::NORMAL).family(font::MONO))
                        .color(delta_color),
                )
                .child(
                    text("words")
                        .font(text_px(11.0, 15.0, weight::NORMAL).family(font::MONO))
                        .color(t.fg_secondary),
                )
        } else {
            let fallback = if idx + 1 == snap_count {
                "first capture".to_owned()
            } else {
                format!("{} words", snap.words.unwrap_or(0))
            };
            text(fallback)
                .font(text_px(11.0, 15.0, weight::NORMAL).family(font::MONO))
                .color(t.fg_secondary)
        };

        snaps_col = snaps_col.child(
            row()
                .key(format!("webarchive/{archive_id}/rail-snap/{}", snap.id))
                .role("button")
                .label(format!(
                    "Snapshot {} via {}",
                    format_archive_date(snap.captured_at),
                    snap.engine
                ))
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .w_full()
                .px(8.0)
                .py(6.0)
                .gap(8.0)
                .items_start()
                .radius(radius::SM)
                .fill(if selected {
                    t.bg_layer_2
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.bg_layer_2.alpha(0.65))
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    select_snapshot(st, &aid_snap, snap_id_pick.clone(), tx);
                })
                .child(
                    el()
                        .pt(5.0)
                        .child(
                            el()
                                .size(8.0, 8.0)
                                .radius(radius::FULL)
                                .fill(if selected {
                                    t.fg_primary
                                } else {
                                    t.fg_tertiary
                                }),
                        ),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(1.0)
                        .child(
                            text(format!(
                                "{} · {}",
                                format_archive_date(snap.captured_at),
                                snap.engine
                            ))
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary)
                            .truncate(),
                        )
                        .child(delta_el),
                ),
        );
    }
    rail = rail.child(snaps_col);

    // Outbound links quick list (up to 12 items + "View all" jump to Links tab)
    if let Some(links) = manifest.and_then(|m| m.links.as_deref())
        && !links.is_empty()
    {
        let mut links_col = col()
            .w_full()
            .gap(4.0)
            .child(rail_heading(
                cx,
                &format!("OUTBOUND LINKS · {}", links.len()),
            ));

        let mut list_inner = col().w_full().max_h(160.0).gap(2.0).scroll(ScrollSpec::default());
        for (idx, lnk) in links.iter().take(12).enumerate() {
            let aid_lnk = archive_id.to_owned();
            let url_lnk = lnk.url.clone();
            let label = if lnk.text.trim().is_empty() {
                lnk.url.as_str()
            } else {
                lnk.text.as_str()
            };
            list_inner = list_inner.child(
                row()
                    .key(format!("webarchive/{archive_id}/rail-link/{idx}"))
                    .role("button")
                    .label(format!("Open {label}"))
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .px(4.0)
                    .py(3.0)
                    .gap(6.0)
                    .items_center()
                    .radius(4.0)
                    .hover_fill(t.bg_layer_2)
                    .on_press(move |st: &mut State, tx: &mut Tx| {
                        open_live_url(st, &aid_lnk, &url_lnk, tx);
                    })
                    .child(icons::external_link(11.0, t.fg_accent))
                    .child(
                        text(label)
                            .font(text_px(11.5, 15.0, weight::NORMAL))
                            .color(t.fg_accent)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
        }
        links_col = links_col.child(list_inner);
        rail = rail.child(links_col);
    }

    // Security footnote pinned at bottom
    rail = rail.child(spacer()).child(
        text(
            "Archived pages never run scripts or reach the network. Links open the live site in a new tile.",
        )
        .font(text_px(11.5, 17.0, weight::NORMAL))
        .color(t.fg_tertiary)
        .wrap(),
    );

    col()
        .key(format!("webarchive/{archive_id}/side-rail"))
        .w(RAIL_WIDTH)
        .h_full()
        .min_h(0.0)
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 0.0, 1.0], t.border_default)
        .child(rail)
}

/// Delete confirmation modal dialog (`Archive` or single `Snapshot`).
fn render_delete_dialog(
    cx: &Cx<State>,
    archive_id: &str,
    archive_title: &str,
    target: DeleteTarget,
    deleting: bool,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let dialog_key = format!("webarchive/{archive_id}/delete-dialog");
    let title_key = format!("{dialog_key}/title");
    let desc_key = format!("{dialog_key}/desc");

    let (title, description, confirm_label) = match &target {
        DeleteTarget::Archive => (
            "Delete web archive?",
            format!(
                "This permanently removes \"{archive_title}\" and all of its captured snapshots from your library."
            ),
            if deleting {
                "Deleting…"
            } else {
                "Delete archive"
            },
        ),
        DeleteTarget::Snapshot(sid) => {
            let short: String = sid.chars().take(12).collect();
            (
                "Delete this snapshot?",
                format!(
                    "Snapshot {short} of \"{archive_title}\" will be permanently removed. Other snapshots will remain."
                ),
                if deleting {
                    "Deleting…"
                } else {
                    "Delete snapshot"
                },
            )
        }
    };

    let aid_cancel = archive_id.to_owned();
    let aid_close = archive_id.to_owned();
    let aid_confirm = archive_id.to_owned();
    let target_confirm = target;
    let host_confirm = host.clone();

    let content = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some(&title_key), title),
            dialog_description(cx, Some(&desc_key), description),
        ]))
        .child(dialog_footer(
            cx,
            vec![
                button_with(
                    cx,
                    ButtonContent::Text("Cancel".to_owned()),
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                        .key(format!("{dialog_key}/cancel"))
                        .disabled(deleting),
                )
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    st.viewers.webarchive.ui_mut(&aid_cancel).delete_confirm = None;
                    tx.instant();
                }),
                button_with(
                    cx,
                    ButtonContent::IconText {
                        icon: icons::trash_2(13.0, t.primary_foreground),
                        text: confirm_label.to_owned(),
                    },
                    ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                        .key(format!("{dialog_key}/confirm"))
                        .disabled(deleting)
                        .has_svg(true),
                )
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    confirm_delete(
                        st,
                        &aid_confirm,
                        target_confirm.clone(),
                        host_confirm.clone(),
                        tx,
                    );
                }),
            ],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        dialog_key,
        true,
        content,
        DialogProps::default()
            .max_width(420.0)
            .title_key(title_key)
            .description_key(desc_key)
            .on_close(move |st: &mut State, tx: &mut Tx| {
                if let Some(u) = st.viewers.webarchive.ui.get_mut(&aid_close)
                    && !u.deleting
                {
                    u.delete_confirm = None;
                    tx.instant();
                }
            }),
    )
}

/// Compact uppercase format status pill matching `StatusTag` in `WebArchiveViewer.tsx`.
fn status_tag(cx: &Cx<State>, status: &str) -> El {
    let t = tok(cx);
    let (bg, fg, label) = if status == "ok" {
        (t.status_success_bg, t.status_success_fg, "OK")
    } else if status == "partial" {
        (t.status_warning_bg, t.status_warning_fg, "PART")
    } else if status.starts_with("skipped:") {
        (t.status_warning_bg, t.status_warning_fg, "SKIP")
    } else if status.starts_with("failed:") {
        (t.status_danger_bg, t.status_danger_fg, "FAIL")
    } else {
        (t.bg_layer_2, t.fg_secondary, status)
    };

    el()
        .h(18.0)
        .px(6.0)
        .radius(4.0)
        .fill(bg)
        .center()
        .child(
            text(label.to_uppercase())
                .font(text_px(10.0, 12.0, weight::SEMIBOLD))
                .color(fg),
        )
}

fn rail_heading(cx: &Cx<State>, label: &str) -> El {
    let t = tok(cx);
    text(label)
        .font(text_px(11.0, 14.0, weight::SEMIBOLD))
        .color(t.fg_tertiary)
}

fn rail_dl_row(cx: &Cx<State>, dt: &str, dd: &str, medium: bool, mono: bool) -> El {
    let t = tok(cx);
    let dd_font = if mono {
        text_px(11.0, 16.0, weight::NORMAL).family(font::MONO)
    } else if medium {
        text_xs(weight::MEDIUM)
    } else {
        text_xs(weight::NORMAL)
    };
    let dd_color = if mono { t.fg_secondary } else { t.fg_primary };

    row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(
            text(dt)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .w(68.0),
        )
        .child(
            text(dd)
                .font(dd_font)
                .color(dd_color)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
}

fn rail_format_row(cx: &Cx<State>, status: &str, label: &str, size_or_note: String) -> El {
    let t = tok(cx);
    row()
        .w_full()
        .py(2.0)
        .gap(8.0)
        .items_center()
        .child(status_tag(cx, status))
        .child(
            text(label)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_primary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            text(size_or_note)
                .font(text_px(11.0, 14.0, weight::NORMAL).family(font::MONO))
                .color(t.fg_secondary),
        )
}

fn render_format_unavailable(
    cx: &Cx<State>,
    archive_id: &str,
    message: &str,
    reason: Option<&str>,
) -> El {
    let t = tok(cx);
    let mut box_el = col()
        .key(format!("webarchive/{archive_id}/format-unavailable"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .items_center()
        .justify_center()
        .gap(6.0)
        .padding(24.0)
        .child(icons::info(18.0, t.fg_tertiary))
        .child(
            text(message)
                .font(text_sm(weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        );

    if let Some(r) = reason.filter(|r| !r.trim().is_empty()) {
        box_el = box_el.child(
            text(format!("Reason: {r}"))
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap(),
        );
    }
    box_el
}

fn render_format_error(
    cx: &Cx<State>,
    archive_id: &str,
    snap_id: Option<&str>,
    format: &'static str,
    heading: &str,
    err: &str,
) -> El {
    let t = tok(cx);
    let aid_retry = archive_id.to_owned();
    let snap_retry = snap_id.map(str::to_owned);
    col()
        .key(format!("webarchive/{archive_id}/format-error/{format}"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .items_center()
        .justify_center()
        .gap(8.0)
        .padding(24.0)
        .child(icons::alert_triangle(20.0, t.status_danger_fg))
        .child(
            text(heading)
                .font(text_sm(weight::MEDIUM))
                .color(t.fg_primary),
        )
        .child(
            text(err)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.status_danger_fg)
                .wrap()
                .max_w(440.0),
        )
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::refresh_cw(12.0, t.fg_primary),
                    text: "Retry".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("webarchive/{archive_id}/retry-fmt/{format}"))
                    .has_svg(true),
            )
            .on_press(move |st: &mut State, tx: &mut Tx| {
                let cache_key = format_cache_key(snap_retry.as_deref(), format);
                let ui = st.viewers.webarchive.ui_mut(&aid_retry);
                ui.format_errors.remove(&cache_key);
                ui.shot_decode_error = None;
                fetch_format(st, &aid_retry, format, snap_retry.clone());
                tx.instant();
            }),
        )
}
