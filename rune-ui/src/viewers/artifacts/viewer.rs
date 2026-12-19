//! Artifact list (`/artifacts`) and detail (`/artifacts/$callId`) viewers.
//!
//! Ports:
//! - `crates/desktop/ui/src/routes/artifacts.index.tsx`
//! - `crates/desktop/ui/src/routes/artifacts.$callId.tsx`
//! - `crates/desktop/ui/src/components/artifacts/Viewer.tsx`
//! - `crates/desktop/ui/src/components/artifacts/MermaidView.tsx`
//!
//! Reuses existing `rune-ui` renderers:
//! - `crate::session::artifact_card::view_html_page_uncapped` (`crate::web`)
//! - `crate::session::mermaid_card::view_fill`
//! - `crate::session::typst_card::{view_doc_pane_with_version, view_file_doc_pane}`
//! - `crate::session::model3d_card::{view_model, view_scene}`
//! - `crate::session::media_image::view`
//! - `crate::session::media_player::view`
//! - `crate::session::surface::openui::view_openui_fence`
//! - `crate::session::diagram_frame::{DiagramFrameConfig, view_frame_ext}`
//! - `crate::viewers::webarchive::view`
//! - `rune_kit::{Markdown, Table, TableColumn, Cell}`
//!
//! Owned by lane `viewer-artifacts`.

use std::borrow::Cow;
use std::path::Path;
use std::rc::Rc;

use rune::{
    Align, Color, Cursor, Cx, El, ScrollSpec, Side, Span, SurfaceFit, TextEdit, Tx, col, el, rich,
    row, text,
};
use rune_kit::{Cell, Markdown, Table, TableColumn};
use serde_json::json;

use crate::app::State;
use crate::composer_meta::money::{ago, fmt_bytes, now_ms};
use crate::icons;
use crate::library::origin;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::panes::lib_popout::is_popout_window;
use crate::session::artifact_card::view_html_page_uncapped;
use crate::session::artifact_panel::{kind_icon, kind_to_str};
use crate::session::diagram_frame::{DiagramFrameConfig, view_frame_ext};
use crate::session::mermaid_card;
use crate::session::model3d_card;
use crate::session::surface::openui::view_openui_fence;
use crate::session::typst_card;
use crate::session::{CardCtx, Entry, EntryKind, ToolStatus};
use crate::sidebar::session_tree::is_root_chat;
use crate::status::NoticeKind;
use crate::theme::{radius, sp, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit::kit;
use crate::ui::{
    BadgeContent, BadgeProps, BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant,
    CommandDialogProps, CommandGroupProps, CommandInputProps, CommandItemProps, CommandListProps,
    CommandProps, DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, InputProps, SelectEntry,
    SelectOption, SelectProps, SelectSize, badge_with, button_with, command, command_dialog,
    command_empty, command_group, command_input, command_item, command_list, command_score,
    command_separator, dropdown_menu_item, dropdown_menu_with, input_with, select_with, tooltip,
};
use crate::viewers::artifacts::{
    self, CSV_CAP, CachedPayload, DecodedPayload, KindFilter, ParsedCsv, SearchMatchState,
    archive_view, session_label,
};
use crate::wire::types::{Artifact, MatchRange, RpcComposeKind, TextMatch};

const ALL_KINDS: &[RpcComposeKind] = &[
    RpcComposeKind::Markdown,
    RpcComposeKind::Text,
    RpcComposeKind::Csv,
    RpcComposeKind::Html,
    RpcComposeKind::Svg,
    RpcComposeKind::Image,
    RpcComposeKind::Video,
    RpcComposeKind::Audio,
    RpcComposeKind::Pdf,
    RpcComposeKind::Mermaid,
    RpcComposeKind::Typst,
    RpcComposeKind::Model,
    RpcComposeKind::Scene,
    RpcComposeKind::Archive,
    RpcComposeKind::Webarchive,
    RpcComposeKind::App,
    RpcComposeKind::File,
];

fn icon_text_content(icon: El, label: &str, color: Color) -> ButtonContent {
    ButtonContent::Children(vec![
        icon,
        text(label)
            .font(text_xs(weight::MEDIUM))
            .color(color),
    ])
}

// ============================================================================
// 1. `/artifacts` Index List View
// ============================================================================

/// Frozen seam (`CONTRACT.md`): `/artifacts` index list view with search, kind filter chips,
/// virtualized rows, and hover-revealed actions.
pub fn view_list(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let t = tok(cx);
    let st = &s.viewers.artifacts;
    let now = now_ms();

    let visible_total = st.list.len();
    let items: Vec<Artifact> = artifacts::filtered_list(s).into_iter().cloned().collect();
    let filtered_count = items.len();

    // Header bar (44px)
    let host_lib = host.clone();
    let back_lib_btn = tooltip(
        button_with(
            cx,
            ButtonContent::El(icons::chevron_left(15.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key("artifacts:list:back-lib")
                .a11y_label("Back to Library"),
        )
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            navigate_in_host(s, &host_lib, "/library", tx);
        }),
        "Back to Library",
    );

    let header = row()
        .key("artifacts:list:header")
        .w_full()
        .h(44.0)
        .px(sp(4.0))
        .items_center()
        .justify_between()
        .gap(sp(2.0))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            row()
                .items_center()
                .gap(sp(2.0))
                .min_w(0.0)
                .child(back_lib_btn)
                .child(
                    text("Artifacts")
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(badge_with(
                    cx,
                    BadgeContent::Text(visible_total.to_string()),
                    BadgeProps::new(BadgeVariant::Secondary).key("artifacts:list:count"),
                )),
        )
        .child(
            row()
                .items_center()
                .gap(sp(1.5))
                .shrink_by(0.0)
                .child(
                    button_with(
                        cx,
                        icon_text_content(
                            icons::refresh_cw(13.0, t.fg_secondary),
                            "Refresh",
                            t.fg_secondary,
                        ),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key("artifacts:list:refresh")
                            .disabled(st.list_loading),
                    )
                    .press_on_return()
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        artifacts::refresh_list(s);
                    }),
                ),
        );

    // Search + kind filter chips bar
    let has_query = !st.list_search_edit.text.trim().is_empty();
    let search_row = row()
        .key("artifacts:list:search-row")
        .w_full()
        .items_center()
        .gap(sp(2.0))
        .child(
            el().grow(1.0).min_w(0.0).child(
                input_with(
                    cx,
                    "artifacts:list:search",
                    &st.list_search_edit,
                    InputProps::default()
                        .placeholder("Search artifacts by title, filename, MIME, or chat…")
                        .a11y_label("Search artifacts"),
                )
                .h(32.0)
                .on_edit(|s: &mut State| &mut s.viewers.artifacts.list_search_edit)
                .on_input_change(|s: &mut State, _tx: &mut Tx| {
                    s.viewers.artifacts.list_selected_idx = None;
                    s.viewers.artifacts.list_version =
                        s.viewers.artifacts.list_version.wrapping_add(1);
                }),
            ),
        )
        .child(if has_query {
            button_with(
                cx,
                ButtonContent::El(icons::x(13.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key("artifacts:list:search-clear")
                    .a11y_label("Clear search"),
            )
            .press_on_return()
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.viewers.artifacts.list_search_edit = TextEdit::default();
                s.viewers.artifacts.list_selected_idx = None;
                s.viewers.artifacts.list_version =
                    s.viewers.artifacts.list_version.wrapping_add(1);
            })
        } else {
            el()
        });

    let chips_row = build_kind_chips(s, cx, visible_total);

    let toolbar = col()
        .key("artifacts:list:toolbar")
        .w_full()
        .px(sp(4.0))
        .py(sp(3.0))
        .gap(sp(2.5))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(search_row)
        .child(chips_row);

    // Body: loading / error / empty / virtualized list
    let body = if st.list_loading && !st.list_loaded {
        view_list_skeleton(cx)
    } else if let Some(err) = st.list_error.as_deref() {
        col()
            .key("artifacts:list:error")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .gap(sp(3.0))
            .padding(sp(6.0))
            .child(
                text(format!("Could not load artifacts: {err}"))
                    .font(text_sm(weight::NORMAL))
                    .color(t.status_danger_fg)
                    .wrap(),
            )
            .child(
                button_with(
                    cx,
                    icon_text_content(
                        icons::refresh_cw(14.0, t.fg_primary),
                        "Retry",
                        t.fg_primary,
                    ),
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                        .key("artifacts:list:retry"),
                )
                .press_on_return()
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    artifacts::refresh_list(s);
                }),
            )
    } else if items.is_empty() {
        let is_filtered = has_query || st.kind_filter != KindFilter::All;
        col()
            .key("artifacts:list:empty")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .gap(sp(2.5))
            .padding(sp(8.0))
            .child(icons::file_text(28.0, t.fg_tertiary))
            .child(
                text(if is_filtered {
                    "No artifacts match your filter."
                } else {
                    "No artifacts yet."
                })
                .font(text_sm(weight::MEDIUM))
                .color(t.fg_secondary),
            )
            .child(if is_filtered {
                button_with(
                    cx,
                    ButtonContent::Text("Clear filters".into()),
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                        .key("artifacts:list:clear-filters"),
                )
                .press_on_return()
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.viewers.artifacts.list_search_edit = TextEdit::default();
                    s.viewers.artifacts.kind_filter = KindFilter::All;
                    s.viewers.artifacts.list_selected_idx = None;
                    s.viewers.artifacts.list_version =
                        s.viewers.artifacts.list_version.wrapping_add(1);
                })
            } else {
                text("Artifacts created or shown in chats appear here.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
            })
    } else {
        let selected_idx = st.list_selected_idx;
        let host_row = host.clone();
        let in_popout = is_popout_window(cx);
        let list_ver = st.list_version
            ^ ((filtered_count as u64) << 16)
            ^ (selected_idx.unwrap_or(usize::MAX) as u64);

        col()
            .key("artifacts:list:scroll")
            .w_full()
            .min_w(0.0)
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key("artifacts:list:vrows")
                    .w_full()
                    .min_w(0.0)
                    .growth(rune::GrowthSpec::default())
                    .virtual_rows::<State>(
                        filtered_count,
                        56.0,
                        {
                            let rows = items.clone();
                            move |_s: &State, i: usize| {
                                Cow::Owned(format!("art-row:{}", rows[i].call_id))
                            }
                        },
                        {
                            let rows = items;
                            move |s: &State, i: usize| {
                                render_list_row(
                                    s,
                                    t,
                                    in_popout,
                                    &rows[i],
                                    selected_idx == Some(i),
                                    now,
                                    &host_row,
                                )
                            }
                        },
                    )
                    .virtual_rows_version(list_ver)
                    .virtual_overscan(0.15, 0.15),
            )
    };

    col()
        .key("artifacts:list:root")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(t.bg_page)
        .child(header)
        .child(toolbar)
        .child(body)
}

fn build_kind_chips(s: &State, cx: &Cx<State>, visible_total: usize) -> El {
    let st = &s.viewers.artifacts;
    let active = st.kind_filter;

    let mut strip = row()
        .key("artifacts:list:chips")
        .w_full()
        .items_center()
        .gap(sp(1.5))
        .scroll_x();

    strip = strip.child(kind_chip(
        cx,
        "all",
        "All",
        visible_total,
        active == KindFilter::All,
        KindFilter::All,
    ));

    for &k in ALL_KINDS {
        let count = st.list.iter().filter(|a| a.kind == k).count();
        if count == 0 && active != KindFilter::Kind(k) {
            continue;
        }
        let label = kind_display_label(k);
        strip = strip.child(kind_chip(
            cx,
            kind_to_str(k),
            label,
            count,
            active == KindFilter::Kind(k),
            KindFilter::Kind(k),
        ));
    }

    el().w_full().min_w(0.0).child(strip)
}

fn kind_chip(
    cx: &Cx<State>,
    id: &str,
    label: &str,
    count: usize,
    selected: bool,
    target: KindFilter,
) -> El {
    let t = tok(cx);
    row()
        .key(format!("artifacts:chip:{id}"))
        .items_center()
        .gap(sp(1.0))
        .h(26.0)
        .px(sp(2.5))
        .shrink_by(0.0)
        .radius(radius::FULL)
        .border(
            1.0,
            if selected {
                t.fg_accent
            } else {
                t.border_subtle
            },
        )
        .fill(if selected {
            t.bg_layer_2
        } else {
            t.bg_layer_1
        })
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .child(
            text(label)
                .font(text_xs(if selected {
                    weight::MEDIUM
                } else {
                    weight::NORMAL
                }))
                .color(if selected {
                    t.fg_primary
                } else {
                    t.fg_secondary
                }),
        )
        .child(
            text(count.to_string())
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.viewers.artifacts.kind_filter = target;
            s.viewers.artifacts.list_selected_idx = None;
            s.viewers.artifacts.list_version = s.viewers.artifacts.list_version.wrapping_add(1);
        })
}

fn render_list_row(
    s: &State,
    t: &'static crate::theme::Tok,
    in_popout: bool,
    art: &Artifact,
    selected: bool,
    now: u64,
    host: &ViewHost,
) -> El {
    let kind_str = kind_to_str(art.kind);
    let title = if art.title.trim().is_empty() {
        art.name.clone()
    } else {
        art.title.clone()
    };

    let mut sub_parts = vec![
        art.name.clone(),
        kind_str.to_uppercase(),
        fmt_bytes(art.bytes),
    ];
    if !art.mime.is_empty() {
        sub_parts.push(art.mime.clone());
    }
    if art.version > 1 {
        sub_parts.push(format!("v{}", art.version));
    }

    let age_text = if art.created_at > 0 {
        ago((art.created_at as u64).saturating_mul(1_000), now)
    } else {
        String::new()
    };

    let call_open = art.call_id.clone();
    let host_open = host.clone();
    let art_popout = art.clone();
    let art_export = art.clone();

    let icon_btn = |key: String, a11y: &'static str, icon_el: El| {
        el().key(key)
            .size(24.0, 24.0)
            .center()
            .shrink_by(0.0)
            .radius(radius::MD)
            .fill(Color::TRANSPARENT)
            .hover_fill(t.accent)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .label(a11y)
            .child(icon_el)
    };

    let pop_btn = if !in_popout {
        tooltip(
            icon_btn(
                format!("art-row:pop:{}", art.call_id),
                "Open in new window",
                icons::app_window(13.0, t.fg_secondary),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                artifacts::popout_artifact(s, &art_popout, tx);
            }),
            "Open in new window",
        )
    } else {
        el()
    };

    let dl_btn = tooltip(
        icon_btn(
            format!("art-row:dl:{}", art.call_id),
            "Save as…",
            icons::download(13.0, t.fg_secondary),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            artifacts::export_artifact(s, &art_export, tx);
        }),
        "Save as…",
    );

    let actions = row()
        .items_center()
        .gap(sp(1.0))
        .shrink_by(0.0)
        .group_opacity(0.0, 1.0)
        .child(pop_btn)
        .child(dl_btn);

    row()
        .key(format!("art-row:item:{}", art.call_id))
        .w_full()
        .h(56.0)
        .px(sp(4.0))
        .items_center()
        .gap(sp(3.0))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .fill(if selected {
            t.bg_layer_2
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.bg_layer_1)
        .hover_group()
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .child(
            el().w(30.0)
                .h(30.0)
                .center()
                .shrink_by(0.0)
                .radius(radius::SM)
                .border(1.0, t.border_subtle)
                .fill(t.bg_layer_1)
                .child(kind_icon(kind_str, 15.0, t.fg_secondary)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(title)
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .truncate()
                        .min_w(0.0),
                )
                .child(
                    text(sub_parts.join(" · "))
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .truncate()
                        .min_w(0.0),
                ),
        )
        .child(session_label::view_with_tok(s, t, in_popout, &art.session))
        .child(actions)
        .child(
            text(age_text)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .w(68.0)
                .shrink_by(0.0),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            navigate_in_host(s, &host_open, &format!("/artifacts/{call_open}"), tx);
        })
}

fn view_list_skeleton(cx: &Cx<State>) -> El {
    let t = tok(cx);
    let mut list = col()
        .key("artifacts:list:skeleton")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(sp(4.0))
        .py(sp(3.0))
        .gap(sp(2.5));
    for i in 0..7 {
        list = list.child(
            row()
                .key(format!("artifacts:list:skel:{i}"))
                .w_full()
                .h(46.0)
                .items_center()
                .gap(sp(3.0))
                .child(el().size(30.0, 30.0).radius(radius::SM).fill(t.bg_layer_2))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(sp(1.5))
                        .child(el().h(13.0).w(220.0).radius(radius::SM).fill(t.bg_layer_2))
                        .child(
                            el().h(10.0)
                                .w(310.0)
                                .radius(radius::SM)
                                .fill(t.bg_layer_2.alpha(0.6)),
                        ),
                ),
        );
    }
    list
}

// ============================================================================
// 2. `/artifacts/$callId` Detail View
// ============================================================================

/// Frozen seam (`CONTRACT.md`): full artifact detail screen matching `Viewer.tsx`.
pub fn view_detail(s: &State, cx: &mut Cx<State>, call_id: &str, host: &ViewHost) -> El {
    let t = tok(cx);
    let in_popout = is_popout_window(cx);
    let back_band = origin::origin_back_band(s, cx, host);

    let artifact = artifacts::find_artifact(s, call_id);
    let detail_err = s.viewers.artifacts.detail_errors.get(call_id);

    // Loading / error states (`Viewer.tsx:241-261`)
    let Some(art) = artifact else {
        if let Some(err) = detail_err {
            return view_detail_error(cx, call_id, err, host, back_band);
        }
        return view_detail_loading(cx, call_id, host, back_band);
    };

    let versions = artifacts::versions_of(s, art);
    let (win_w, _win_h) = cx.window_size();
    // Details rail starts closed in solo popout windows (`Viewer.tsx:704`: `useState(!popped)`).
    let rail_default = !in_popout && win_w >= 1024.0 && !host.is_tiled();
    let rail_open = s
        .viewers
        .artifacts
        .rail_open_override
        .unwrap_or(rail_default);

    let header = view_detail_header(
        s,
        cx,
        art,
        &versions,
        rail_open,
        in_popout,
        back_band.is_some(),
        host,
    );

    let matched_banner = view_matched_banner(s, cx, art);
    let content_body = view_artifact_body(s, cx, art, host);

    let mut main_pane = col()
        .key(format!("artifact:main:{call_id}"))
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0);

    if let Some(banner) = matched_banner {
        main_pane = main_pane.child(banner);
    }
    main_pane = main_pane.child(content_body);

    let workspace_row = if rail_open {
        row()
            .key(format!("artifact:ws:{call_id}"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(main_pane)
            .child(view_details_rail(s, cx, art))
    } else {
        row()
            .key(format!("artifact:ws:{call_id}"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(main_pane)
    };

    let chat_picker_modal = view_chat_picker_dialog(s, cx, art);

    let mut root = col()
        .key(format!("artifact:detail:{call_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(t.bg_page);

    if let Some(band) = back_band {
        root = root.child(band);
    }
    root = root
        .child(header)
        .child(workspace_row)
        .child(chat_picker_modal);
    if let Some(send_modal) = crate::viewers::secrets::send_dialog::view(s, cx) {
        root = root.child(send_modal);
    }
    root
}

fn view_detail_loading(
    cx: &Cx<State>,
    call_id: &str,
    host: &ViewHost,
    back_band: Option<El>,
) -> El {
    let t = tok(cx);
    let host_back = host.clone();
    let mut root = col()
        .key(format!("artifact:loading:{call_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(t.bg_page);

    if let Some(band) = back_band {
        root = root.child(band);
    } else {
        root = root.child(
            row()
                .w_full()
                .h(44.0)
                .px(sp(4.0))
                .items_center()
                .gap(sp(2.0))
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(
                    button_with(
                        cx,
                        icon_text_content(
                            icons::chevron_left(14.0, t.fg_secondary),
                            "Library",
                            t.fg_secondary,
                        ),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("artifact:load-back:{call_id}")),
                    )
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        navigate_in_host(s, &host_back, "/library", tx);
                    }),
                )
                .child(
                    text("Loading artifact…")
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_tertiary),
                ),
        );
    }

    root.child(
        col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(sp(6.0))
            .py(sp(6.0))
            .child(
                col()
                    .w_full()
                    .max_w(768.0)
                    .gap(sp(3.0))
                    .child(el().h(20.0).w(240.0).radius(radius::SM).fill(t.bg_layer_2))
                    .child(
                        el().h(14.0)
                            .w_full()
                            .radius(radius::SM)
                            .fill(t.bg_layer_2.alpha(0.7)),
                    )
                    .child(
                        el().h(14.0)
                            .w(560.0)
                            .radius(radius::SM)
                            .fill(t.bg_layer_2.alpha(0.55)),
                    )
                    .child(el().h(220.0).w_full().radius(radius::MD).fill(t.bg_layer_1)),
            ),
    )
}

fn view_detail_error(
    cx: &Cx<State>,
    call_id: &str,
    err: &str,
    host: &ViewHost,
    back_band: Option<El>,
) -> El {
    let t = tok(cx);
    let host_back = host.clone();
    let cid_retry = call_id.to_owned();

    let mut root = col()
        .key(format!("artifact:error:{call_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(t.bg_page);

    if let Some(band) = back_band {
        root = root.child(band);
    }

    root.child(
        col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .gap(sp(3.0))
            .padding(sp(6.0))
            .child(icons::alert_triangle(24.0, t.status_danger_fg))
            .child(
                text(format!("Failed to load artifact: {err}"))
                    .font(text_sm(weight::MEDIUM))
                    .color(t.status_danger_fg)
                    .wrap(),
            )
            .child(
                row()
                    .items_center()
                    .gap(sp(2.0))
                    .child(
                        button_with(
                            cx,
                            icon_text_content(
                                icons::chevron_left(14.0, t.fg_primary),
                                "Back to Library",
                                t.fg_primary,
                            ),
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                                .key(format!("artifact:err-back:{call_id}")),
                        )
                        .press_on_return()
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            navigate_in_host(s, &host_back, "/library", tx);
                        }),
                    )
                    .child(
                        button_with(
                            cx,
                            icon_text_content(
                                icons::refresh_cw(14.0, t.fg_primary),
                                "Retry",
                                t.fg_primary,
                            ),
                            ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Sm)
                                .key(format!("artifact:err-retry:{call_id}")),
                        )
                        .press_on_return()
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            s.viewers.artifacts.detail_errors.remove(&cid_retry);
                            artifacts::ensure_loaded(s, &cid_retry);
                        }),
                    ),
            ),
    )
}

/// Top header bar for the artifact detail viewer (`Viewer.tsx:297-390`).
#[allow(clippy::too_many_arguments)]
fn view_detail_header(
    s: &State,
    cx: &mut Cx<State>,
    art: &Artifact,
    versions: &[&Artifact],
    rail_open: bool,
    in_popout: bool,
    has_origin_band: bool,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let call_id = art.call_id.as_str();
    let title = if art.title.trim().is_empty() {
        art.name.clone()
    } else {
        art.title.clone()
    };

    // Meta line: `name · KIND · N pages · bytes` (`Viewer.tsx:215-221`)
    let mut meta_parts = vec![art.name.clone(), kind_to_str(art.kind).to_uppercase()];
    if let Some(pages) = art.pages {
        meta_parts.push(if pages == 1 {
            "1 page".to_owned()
        } else {
            format!("{pages} pages")
        });
    }
    meta_parts.push(fmt_bytes(art.bytes));
    let meta_str = meta_parts.join(" · ");

    let host_back = host.clone();
    let back_btn = if !has_origin_band && !in_popout {
        tooltip(
            button_with(
                cx,
                ButtonContent::El(icons::chevron_left(15.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("artifact:hdr:back:{call_id}"))
                    .a11y_label("Back to Library"),
            )
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                navigate_in_host(s, &host_back, "/library", tx);
            }),
            "Back to Library",
        )
    } else {
        el()
    };

    // Version dropdown when multi-version (`versions.len() > 1 || art.version > 1`)
    let version_select = if versions.len() > 1 || art.version > 1 {
        let entries: Vec<SelectEntry> = versions
            .iter()
            .map(|v| {
                SelectEntry::Option(SelectOption::new(
                    v.call_id.clone(),
                    format!("v{}", v.version),
                ))
            })
            .collect();
        let host_ver = host.clone();
        select_with(
            s,
            cx,
            format!("artifact:hdr:ver:{call_id}"),
            Some(call_id),
            entries,
            SelectProps::default()
                .size(SelectSize::Sm)
                .width(72.0)
                .a11y_label("Select artifact version"),
            move |s: &mut State, target_call_id: String, tx: &mut Tx| {
                if target_call_id != s.viewers.artifacts.active_call_id.as_deref().unwrap_or("") {
                    navigate_in_host(s, &host_ver, &format!("/artifacts/{target_call_id}"), tx);
                }
            },
        )
    } else {
        el()
    };

    // Reveal in Finder (desktop local files, `ArtifactCard.tsx:352-374`)
    let has_local_path = art
        .origin
        .as_deref()
        .filter(|p| !p.is_empty())
        .is_some()
        || !art.path.is_empty();
    let art_reveal = art.clone();
    let reveal_btn = if has_local_path {
        tooltip(
            button_with(
                cx,
                ButtonContent::El(icons::folder_open(14.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("artifact:hdr:reveal:{call_id}"))
                    .a11y_label("Reveal in Finder"),
            )
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                artifacts::reveal_in_finder(s, &art_reveal, tx);
            }),
            "Reveal in Finder",
        )
    } else {
        el()
    };

    // Popout window button (hidden when already solo popout, `Viewer.tsx:802`)
    let art_pop = art.clone();
    let popout_btn = if !in_popout {
        tooltip(
            button_with(
                cx,
                ButtonContent::El(icons::app_window(14.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("artifact:hdr:pop:{call_id}"))
                    .a11y_label("Open in new window"),
            )
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                artifacts::popout_artifact(s, &art_pop, tx);
            }),
            "Open in new window",
        )
    } else {
        el()
    };

    // More actions dropdown menu (`ArtifactCard.tsx:288-346`, `explorer = true`)
    let more_menu = view_artifact_menu(s, cx, art, true, host);

    // Details side-rail toggle (`PanelRight`, `Viewer.tsx:804-809`)
    let rail_next = !rail_open;
    let rail_btn = tooltip(
        button_with(
            cx,
            ButtonContent::El(icons::panel_right(
                14.0,
                if rail_open {
                    t.fg_primary
                } else {
                    t.fg_secondary
                },
            )),
            ButtonProps::new(
                if rail_open {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                },
                ButtonSize::IconXs,
            )
            .key(format!("artifact:hdr:rail:{call_id}"))
            .a11y_label(if rail_open {
                "Hide details"
            } else {
                "Show details"
            }),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.viewers.artifacts.rail_open_override = Some(rail_next);
        }),
        if rail_open {
            "Hide details"
        } else {
            "Show details"
        },
    );

    row()
        .key(format!("artifact:hdr:{call_id}"))
        .w_full()
        .h(if in_popout { 52.0 } else { 44.0 })
        .px(sp(4.0))
        .items_center()
        .justify_between()
        .gap(sp(3.0))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            row()
                .items_center()
                .gap(sp(2.0))
                .grow(1.0)
                .min_w(0.0)
                .child(back_btn)
                .child(
                    el().shrink_by(0.0)
                        .child(kind_icon(kind_to_str(art.kind), 15.0, t.fg_secondary)),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(1.0)
                        .child(
                            text(title)
                                .font(text_sm(weight::SEMIBOLD))
                                .color(t.fg_primary)
                                .truncate()
                                .min_w(0.0),
                        )
                        .child(
                            text(meta_str)
                                .font(text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.fg_tertiary)
                                .truncate()
                                .min_w(0.0),
                        ),
                ),
        )
        .child(
            row()
                .items_center()
                .gap(sp(1.5))
                .shrink_by(0.0)
                .child(version_select)
                .child(reveal_btn)
                .child(session_label::view(s, cx, &art.session))
                .child(popout_btn)
                .child(more_menu)
                .child(rail_btn),
        )
}

/// Action menu matching `ArtifactCard.tsx:288-346` (`ArtifactMenu`) exact items and order:
/// `Copy` (text kinds) · `Save as…` · `Open` (local) · `Open in explorer` (when not in explorer) ·
/// separator · `Attach to this chat` · `Attach to chat…` · `Add to whiteboard…` (boardable kinds) ·
/// `Send with Bitwarden…` (when Bitwarden connected) · separator · `Copy path`.
fn view_artifact_menu(
    s: &State,
    cx: &Cx<State>,
    art: &Artifact,
    in_explorer: bool,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let menu_key = format!("artifact:more-menu:{}", art.call_id);
    let open = s.ui.is_open(&menu_key);

    let trigger = button_with(
        cx,
        ButtonContent::El(icons::more_horizontal(15.0, t.fg_secondary)),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("{menu_key}/trigger"))
            .a11y_label("More"),
    )
    .press_on_return();

    let mut entries: Vec<DropdownEntry> = Vec::new();

    if artifacts::is_text_kind(art.kind) {
        let art_copy = art.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/copy"),
            "Copy",
            DropdownMenuItemProps::default(),
            move |s: &mut State, tx: &mut Tx| {
                artifacts::copy_artifact_text(s, &art_copy, tx);
            },
        )));
    }

    let art_save = art.clone();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        format!("{menu_key}/save"),
        "Save as…",
        DropdownMenuItemProps::default(),
        move |s: &mut State, tx: &mut Tx| {
            artifacts::export_artifact(s, &art_save, tx);
        },
    )));

    if !art.path.is_empty() {
        let path_open = art.path.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/open"),
            "Open",
            DropdownMenuItemProps::default(),
            move |s: &mut State, tx: &mut Tx| {
                if let Err(err) = tx.open_path(Path::new(&path_open)) {
                    artifacts::push_toast(
                        s,
                        NoticeKind::Error,
                        format!("Could not open file: {err:?}"),
                    );
                }
            },
        )));
    }

    if !in_explorer {
        let cid_exp = art.call_id.clone();
        let host_exp = host.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/explorer"),
            "Open in explorer",
            DropdownMenuItemProps::default(),
            move |s: &mut State, tx: &mut Tx| {
                navigate_in_host(s, &host_exp, &format!("/artifacts/{cid_exp}"), tx);
            },
        )));
    }

    entries.push(DropdownEntry::Separator);

    let art_attach_this = art.clone();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        format!("{menu_key}/attach-this"),
        "Attach to this chat",
        DropdownMenuItemProps::default(),
        move |s: &mut State, tx: &mut Tx| {
            let sess = (!session_label::is_export_session(&art_attach_this.session))
                .then(|| art_attach_this.session.clone());
            artifacts::attach_artifact_to_chat(s, &art_attach_this, sess.as_deref(), false, tx);
        },
    )));

    let cid_picker = art.call_id.clone();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        format!("{menu_key}/attach-chat"),
        "Attach to chat…",
        DropdownMenuItemProps::default(),
        move |s: &mut State, _tx: &mut Tx| {
            s.viewers.artifacts.chat_picker_call_id = Some(cid_picker.clone());
            s.viewers.artifacts.chat_picker_query = TextEdit::default();
        },
    )));

    if artifacts::is_boardable_kind(art.kind) {
        let art_wb = art.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/whiteboard"),
            "Add to whiteboard…",
            DropdownMenuItemProps::default(),
            move |s: &mut State, _tx: &mut Tx| {
                artifacts::add_artifact_to_whiteboard(s, &art_wb);
            },
        )));
    }

    let has_bitwarden = s
        .viewers
        .secrets
        .connections
        .iter()
        .any(|c| c.backend == "bw");
    if has_bitwarden {
        let art_bw = art.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/send-bw"),
            "Send with Bitwarden…",
            DropdownMenuItemProps::default(),
            move |s: &mut State, _tx: &mut Tx| {
                crate::viewers::secrets::send_dialog::open_for_file(
                    s,
                    format!("artifact:{}", art_bw.id),
                    format!("artifact {}", art_bw.name),
                    Some(art_bw.bytes),
                    None,
                );
            },
        )));
    }

    entries.push(DropdownEntry::Separator);

    let path_copy = art.path.clone();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        format!("{menu_key}/copy-path"),
        "Copy path",
        DropdownMenuItemProps::default(),
        move |s: &mut State, tx: &mut Tx| {
            tx.copy(path_copy.clone());
            artifacts::push_toast(s, NoticeKind::Info, "Path copied");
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
            .min_width(192.0),
    )
}

/// Matched-text context banner (`Viewer.tsx:884-944`: `Matched` + `Marked`).
fn view_matched_banner(s: &State, cx: &Cx<State>, art: &Artifact) -> Option<El> {
    let t = tok(cx);
    let call_id = art.call_id.as_str();

    if let Some(q) = s
        .viewers
        .artifacts
        .search_match_query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    {
        let key = (call_id.to_owned(), q.to_owned());
        match s.viewers.artifacts.search_matches.get(&key) {
            Some(SearchMatchState::Loading) => {
                return Some(
                    row()
                        .key(format!("artifact:match:loading:{call_id}"))
                        .w_full()
                        .px(sp(5.0))
                        .py(sp(2.0))
                        .items_center()
                        .gap(sp(2.0))
                        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                        .fill(t.bg_layer_1)
                        .child(icons::search(13.0, t.fg_tertiary))
                        .child(
                            text(format!("Locating match for \"{q}\"…"))
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_tertiary),
                        ),
                );
            }
            Some(SearchMatchState::Error(err)) => {
                let cid_r = call_id.to_owned();
                let q_r = q.to_owned();
                return Some(
                    row()
                        .key(format!("artifact:match:err:{call_id}"))
                        .w_full()
                        .px(sp(5.0))
                        .py(sp(2.0))
                        .items_center()
                        .justify_between()
                        .gap(sp(2.0))
                        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                        .fill(t.bg_layer_1)
                        .child(
                            text(format!("Could not load match context: {err}"))
                                .font(text_xs(weight::NORMAL))
                                .color(t.status_danger_fg)
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        )
                        .child(
                            button_with(
                                cx,
                                ButtonContent::Text("Retry".into()),
                                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                                    .key(format!("artifact:match:retry:{call_id}")),
                            )
                            .press_on_return()
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                s.viewers
                                    .artifacts
                                    .search_matches
                                    .remove(&(cid_r.clone(), q_r.clone()));
                                artifacts::ensure_search_match_loaded(s, &cid_r, &q_r);
                            }),
                        ),
                );
            }
            Some(SearchMatchState::Loaded(ctx)) => {
                return Some(render_text_match_card(cx, call_id, &ctx.r#match));
            }
            None => {}
        }
    }

    s.viewers
        .artifacts
        .search_hits
        .get(call_id)
        .map(|hit| render_text_match_card(cx, call_id, &hit.r#match))
}

fn render_text_match_card(cx: &Cx<State>, call_id: &str, m: &TextMatch) -> El {
    let t = tok(cx);
    let spans = match_ranges_to_spans(&m.snippet, &m.ranges, t.status_warning_bg, t.fg_primary);

    col()
        .key(format!("artifact:match:card:{call_id}"))
        .w_full()
        .px(sp(5.0))
        .py(sp(2.5))
        .gap(sp(1.0))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1)
        .child(
            row()
                .items_center()
                .justify_between()
                .gap(sp(2.0))
                .child(
                    row()
                        .items_center()
                        .gap(sp(1.5))
                        .child(icons::search(12.0, t.fg_tertiary))
                        .child(
                            text("Matched text")
                                .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                                .color(t.fg_secondary),
                        )
                        .child(if !m.field.is_empty() {
                            text(format!("in {}", m.field))
                                .font(text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.fg_tertiary)
                        } else {
                            el()
                        }),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::El(icons::x(12.0, t.fg_tertiary)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .key(format!("artifact:match:dismiss:{call_id}"))
                            .a11y_label("Dismiss matched text"),
                    )
                    .press_on_return()
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.viewers.artifacts.search_match_query = None;
                    }),
                ),
        )
        .child(
            rich(m.snippet.clone(), spans)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_primary)
                .wrap(),
        )
}

/// Convert `MatchRange` (Unicode scalar offsets) into UTF-8 byte-offset `rune::Span`s.
fn match_ranges_to_spans(
    snippet: &str,
    ranges: &[MatchRange],
    bg: Color,
    fg: Color,
) -> Vec<Span> {
    if ranges.is_empty() || snippet.is_empty() {
        return Vec::new();
    }
    let mut scalar_to_byte: Vec<usize> = snippet.char_indices().map(|(b, _)| b).collect();
    scalar_to_byte.push(snippet.len());
    let max_scalar = scalar_to_byte.len() - 1;

    let mut out = Vec::with_capacity(ranges.len());
    for r in ranges {
        let s_idx = (r.start as usize).min(max_scalar);
        let e_idx = (r.end as usize).min(max_scalar);
        if e_idx > s_idx {
            let b0 = scalar_to_byte[s_idx];
            let b1 = scalar_to_byte[e_idx];
            out.push(
                Span::new(b0, b1)
                    .bg(bg, 1.0)
                    .color(fg)
                    .weight(weight::SEMIBOLD),
            );
        }
    }
    out
}

// ============================================================================
// 3. Kind-dispatched Artifact Body
// ============================================================================

fn view_artifact_body(s: &State, cx: &mut Cx<State>, art: &Artifact, host: &ViewHost) -> El {
    let call_id = art.call_id.as_str();

    match art.kind {
        RpcComposeKind::Archive => archive_view::view(s, cx, call_id),
        RpcComposeKind::Webarchive => crate::viewers::webarchive::view(s, cx, call_id, None, host),
        RpcComposeKind::Typst => view_typst_body(s, cx, art),
        RpcComposeKind::Model => view_model_body(s, cx, art),
        RpcComposeKind::Video | RpcComposeKind::Audio => view_media_player_body(s, cx, art),
        RpcComposeKind::File if artifacts::is_media_mime(&art.mime) => {
            view_media_player_body(s, cx, art)
        }
        RpcComposeKind::Image => view_image_body(s, cx, art),
        RpcComposeKind::Markdown => view_markdown_body(s, cx, art),
        RpcComposeKind::Text => view_text_code_body(s, cx, art),
        RpcComposeKind::Csv => view_csv_body(s, cx, art),
        RpcComposeKind::Html => view_html_body(s, cx, art),
        RpcComposeKind::Svg => view_svg_body(s, cx, art),
        RpcComposeKind::Mermaid => view_mermaid_body(s, cx, art),
        RpcComposeKind::Scene => view_scene_body(s, cx, art),
        RpcComposeKind::Pdf => view_pdf_body(s, cx, art),
        RpcComposeKind::App => view_app_body(s, cx, art),
        RpcComposeKind::File => view_binary_fallback(cx, art),
    }
}

fn view_payload_loading(cx: &Cx<State>, art: &Artifact) -> El {
    let t = tok(cx);
    col()
        .key(format!("artifact:payload-load:{}", art.call_id))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(sp(6.0))
        .py(sp(6.0))
        .gap(sp(3.0))
        .child(
            text(format!("Loading {}…", art.name))
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(
            col()
                .max_w(720.0)
                .gap(sp(2.0))
                .child(el().h(16.0).w(280.0).radius(radius::SM).fill(t.bg_layer_2))
                .child(
                    el().h(14.0)
                        .w_full()
                        .radius(radius::SM)
                        .fill(t.bg_layer_2.alpha(0.65)),
                )
                .child(
                    el().h(14.0)
                        .w(520.0)
                        .radius(radius::SM)
                        .fill(t.bg_layer_2.alpha(0.5)),
                ),
        )
}

fn view_payload_error(cx: &Cx<State>, art: &Artifact, err: &str) -> El {
    let t = tok(cx);
    let art_retry = art.clone();
    let art_dl = art.clone();
    col()
        .key(format!("artifact:payload-err:{}", art.call_id))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .gap(sp(3.0))
        .padding(sp(6.0))
        .child(icons::alert_triangle(22.0, t.status_danger_fg))
        .child(
            text(format!("Could not read artifact bytes: {err}"))
                .font(text_sm(weight::NORMAL))
                .color(t.status_danger_fg)
                .wrap(),
        )
        .child(
            row()
                .items_center()
                .gap(sp(2.0))
                .child(
                    button_with(
                        cx,
                        icon_text_content(
                            icons::refresh_cw(14.0, t.fg_primary),
                            "Retry",
                            t.fg_primary,
                        ),
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                            .key(format!("artifact:payload-retry:{}", art.call_id)),
                    )
                    .press_on_return()
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.viewers.artifacts.payload_cache.remove(&art_retry.call_id);
                        artifacts::ensure_payload_for_artifact(s, &art_retry);
                    }),
                )
                .child(
                    button_with(
                        cx,
                        icon_text_content(
                            icons::download(14.0, t.fg_primary),
                            "Save as…",
                            t.fg_primary,
                        ),
                        ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Sm)
                            .key(format!("artifact:payload-dl:{}", art.call_id)),
                    )
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        artifacts::export_artifact(s, &art_dl, tx);
                    }),
                ),
        )
}

/// Reusable segmented `Preview | Source` (or `Page | Source`, `Model | Source`, etc.) bar.
fn view_mode_bar(
    cx: &Cx<State>,
    call_id: &str,
    primary_label: &str,
    secondary_label: &str,
    show_source: bool,
    extra_right: El,
    on_toggle_source: impl Fn(&mut State, bool) + 'static,
) -> El {
    let t = tok(cx);
    let cb = Rc::new(on_toggle_source);
    let cb1 = Rc::clone(&cb);
    let cb2 = cb;

    row()
        .key(format!("artifact:modebar:{call_id}"))
        .w_full()
        .h(36.0)
        .px(sp(4.0))
        .items_center()
        .justify_between()
        .gap(sp(2.0))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1.alpha(0.5))
        .child(
            row()
                .items_center()
                .gap(sp(1.0))
                .padding(2.0)
                .radius(radius::SM)
                .border(1.0, t.border_subtle)
                .fill(t.bg_page)
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text(primary_label.to_owned()),
                        ButtonProps::new(
                            if !show_source {
                                ButtonVariant::Secondary
                            } else {
                                ButtonVariant::Ghost
                            },
                            ButtonSize::Xs,
                        )
                        .key(format!("artifact:mode:{call_id}:primary")),
                    )
                    .press_on_return()
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        cb1(s, false);
                    }),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text(secondary_label.to_owned()),
                        ButtonProps::new(
                            if show_source {
                                ButtonVariant::Secondary
                            } else {
                                ButtonVariant::Ghost
                            },
                            ButtonSize::Xs,
                        )
                        .key(format!("artifact:mode:{call_id}:source")),
                    )
                    .press_on_return()
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        cb2(s, true);
                    }),
                ),
        )
        .child(extra_right)
}

/// Syntax-highlighted source code viewer using memoized fenced `rune_kit::Markdown`.
fn view_highlighted_code(cx: &Cx<State>, key: &str, lang: &str, code: &str, hash: u64) -> El {
    let dark = cx.system_dark();
    let lang_owned = lang.to_owned();
    let code_len = code.len();
    let rendered = rune::memo(
        format!("artifact:code:{key}"),
        (hash, code_len, dark, lang_owned.clone()),
        || {
            let k = kit(cx);
            let fence = format!("```{lang_owned}\n{code}\n```");
            Markdown::new(fence).selectable(true).build(&k)
        },
    );

    col()
        .key(format!("artifact:code-scroll:{key}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .px(sp(5.0))
        .py(sp(4.0))
        .child(el().w_full().min_w(0.0).child(rendered))
}

/// `RpcComposeKind::Markdown`: rendered prose with `Preview | Source` toggle.
fn view_markdown_body(s: &State, cx: &mut Cx<State>, art: &Artifact) -> El {
    let call_id = art.call_id.as_str();
    match s.viewers.artifacts.payload_cache.get(call_id) {
        None | Some(CachedPayload::Loading) => view_payload_loading(cx, art),
        Some(CachedPayload::Error(err)) => view_payload_error(cx, art, err),
        Some(CachedPayload::Ready(DecodedPayload::Text {
            text: md_src,
            content_hash,
            ..
        })) => {
            let show_source = s.viewers.artifacts.source_view_calls.contains(call_id);
            let cid = call_id.to_owned();
            let bar = view_mode_bar(
                cx,
                call_id,
                "Preview",
                "Source",
                show_source,
                el(),
                move |s, src| {
                    if src {
                        s.viewers.artifacts.source_view_calls.insert(cid.clone());
                    } else {
                        s.viewers.artifacts.source_view_calls.remove(&cid);
                    }
                },
            );

            let body = if show_source {
                view_highlighted_code(
                    cx,
                    &format!("md-src:{call_id}"),
                    "markdown",
                    md_src,
                    *content_hash,
                )
            } else {
                let dark = cx.system_dark();
                let rendered = rune::memo(
                    format!("artifact:md:{call_id}"),
                    (*content_hash, md_src.len(), dark),
                    || {
                        let k = kit(cx);
                        let (fm_entries, body_md) = split_yaml_frontmatter(md_src);
                        let md_el = Markdown::new(body_md.to_owned()).selectable(true).build(&k);
                        if fm_entries.is_empty() {
                            md_el
                        } else {
                            col()
                                .w_full()
                                .min_w(0.0)
                                .gap(sp(5.0))
                                .child(view_frontmatter_card(cx, call_id, &fm_entries))
                                .child(md_el)
                        }
                    },
                );
                col()
                    .key(format!("artifact:md-scroll:{call_id}"))
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .items_center()
                    .px(sp(6.0))
                    .py(sp(6.0))
                    .child(el().w_full().max_w(768.0).min_w(0.0).child(rendered))
            };

            col()
                .key(format!("artifact:md-wrap:{call_id}"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(bar)
                .child(body)
        }
        Some(CachedPayload::Ready(_)) => view_binary_fallback(cx, art),
    }
}

/// `RpcComposeKind::Text`: syntax-highlighted code or plain text viewer.
fn view_text_code_body(s: &State, cx: &mut Cx<State>, art: &Artifact) -> El {
    let t = tok(cx);
    let call_id = art.call_id.as_str();
    match s.viewers.artifacts.payload_cache.get(call_id) {
        None | Some(CachedPayload::Loading) => view_payload_loading(cx, art),
        Some(CachedPayload::Error(err)) => view_payload_error(cx, art, err),
        Some(CachedPayload::Ready(DecodedPayload::Text {
            text: body,
            content_hash,
            ..
        })) => {
            let lang = artifacts::ext_of(&art.name)
                .map(str::to_ascii_lowercase)
                .unwrap_or_else(|| "text".to_owned());
            let line_count = body.lines().count().max(1);
            let code_view =
                view_highlighted_code(cx, &format!("txt:{call_id}"), &lang, body, *content_hash);
            let footer = row()
                .w_full()
                .h(26.0)
                .px(sp(4.0))
                .items_center()
                .justify_between()
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .fill(t.bg_layer_1.alpha(0.5))
                .child(
                    text(format!("{line_count} lines · {lang}"))
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(
                    text(fmt_bytes(art.bytes))
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                );
            col()
                .key(format!("artifact:txt-wrap:{call_id}"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(code_view)
                .child(footer)
        }
        Some(CachedPayload::Ready(_)) => view_binary_fallback(cx, art),
    }
}

/// `RpcComposeKind::Csv`: pre-parsed CSV/TSV rendered via `rune_kit::Table` + `Source` toggle.
fn view_csv_body(s: &State, cx: &mut Cx<State>, art: &Artifact) -> El {
    let t = tok(cx);
    let call_id = art.call_id.as_str();
    match s.viewers.artifacts.payload_cache.get(call_id) {
        None | Some(CachedPayload::Loading) => view_payload_loading(cx, art),
        Some(CachedPayload::Error(err)) => view_payload_error(cx, art, err),
        Some(CachedPayload::Ready(DecodedPayload::Csv {
            raw,
            parsed,
            content_hash,
        })) => {
            let show_source = s.viewers.artifacts.source_view_calls.contains(call_id);
            let cid = call_id.to_owned();
            let count_label = if parsed.truncated {
                format!("Showing {CSV_CAP} of {} rows", parsed.total_rows)
            } else if parsed.total_rows == 1 {
                "1 row".to_owned()
            } else {
                format!("{} rows", parsed.total_rows)
            };

            let bar = view_mode_bar(
                cx,
                call_id,
                "Table",
                "Source",
                show_source,
                text(format!("{} columns · {count_label}", parsed.headers.len()))
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
                move |s, src| {
                    if src {
                        s.viewers.artifacts.source_view_calls.insert(cid.clone());
                    } else {
                        s.viewers.artifacts.source_view_calls.remove(&cid);
                    }
                },
            );

            let body = if show_source {
                view_highlighted_code(cx, &format!("csv-src:{call_id}"), "csv", raw, *content_hash)
            } else if parsed.headers.is_empty() {
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .center()
                    .padding(sp(6.0))
                    .child(
                        text("Empty spreadsheet.")
                            .font(text_sm(weight::NORMAL))
                            .color(t.fg_tertiary),
                    )
            } else {
                render_csv_table(s, cx, call_id, parsed)
            };

            col()
                .key(format!("artifact:csv-wrap:{call_id}"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(bar)
                .child(body)
        }
        Some(CachedPayload::Ready(_)) => view_binary_fallback(cx, art),
    }
}

fn render_csv_table(s: &State, cx: &Cx<State>, call_id: &str, parsed: &ParsedCsv) -> El {
    let k = kit(cx);
    let cid = call_id.to_owned();
    let cid_id = call_id.to_owned();
    let cid_cell = call_id.to_owned();

    let mut table = Table::new_static(
        move |st: &State| match st.viewers.artifacts.payload_cache.get(&cid) {
            Some(CachedPayload::Ready(DecodedPayload::Csv { parsed, .. })) => parsed.rows.len(),
            _ => 0,
        },
        move |_st: &State, i: usize| Cow::Owned(format!("csv:{cid_id}:r{i}")),
    )
    .key(format!("artifact:csv-tbl:{call_id}"));

    for (idx, col_name) in parsed.headers.iter().enumerate() {
        let title = if col_name.trim().is_empty() {
            format!("Col {}", idx + 1)
        } else {
            col_name.clone()
        };
        table = table.column(TableColumn::new(idx.to_string(), title));
    }

    let tbl_el = table
        .cell(move |st: &State, row_idx: usize, col_id: &str| {
            let col_idx = col_id.parse::<usize>().unwrap_or(0);
            match st.viewers.artifacts.payload_cache.get(&cid_cell) {
                Some(CachedPayload::Ready(DecodedPayload::Csv { parsed, .. })) => {
                    let val = parsed
                        .rows
                        .get(row_idx)
                        .and_then(|r| r.get(col_idx))
                        .map(String::as_str)
                        .unwrap_or("");
                    Cell::text(val)
                }
                _ => Cell::text(""),
            }
        })
        .build(s, &k);

    el().key(format!("artifact:csv-box:{call_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(sp(3.0))
        .child(tbl_el)
}

/// `RpcComposeKind::Html`: `Page | Source` toggle delegating to `view_html_page_uncapped` (`crate::web`).
fn view_html_body(s: &State, cx: &mut Cx<State>, art: &Artifact) -> El {
    let call_id = art.call_id.as_str();
    match s.viewers.artifacts.payload_cache.get(call_id) {
        None | Some(CachedPayload::Loading) => view_payload_loading(cx, art),
        Some(CachedPayload::Error(err)) => view_payload_error(cx, art, err),
        Some(CachedPayload::Ready(DecodedPayload::Text {
            text: html,
            content_hash,
            ..
        })) => {
            let show_source = s.viewers.artifacts.source_view_calls.contains(call_id);
            let cid = call_id.to_owned();
            let bar = view_mode_bar(
                cx,
                call_id,
                "Page",
                "Source",
                show_source,
                el(),
                move |s, src| {
                    if src {
                        s.viewers.artifacts.source_view_calls.insert(cid.clone());
                    } else {
                        s.viewers.artifacts.source_view_calls.remove(&cid);
                    }
                },
            );

            let body = if show_source {
                view_highlighted_code(
                    cx,
                    &format!("html-src:{call_id}"),
                    "html",
                    html,
                    *content_hash,
                )
            } else {
                let title = if art.title.trim().is_empty() {
                    art.name.as_str()
                } else {
                    art.title.as_str()
                };
                let path = (!art.path.is_empty()).then_some(art.path.as_str());
                el().key(format!("artifact:html-page:{call_id}"))
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .child(view_html_page_uncapped(
                        s,
                        cx,
                        &format!("art-html:{call_id}"),
                        title,
                        html,
                        path,
                        &art.session,
                    ))
            };

            col()
                .key(format!("artifact:html-wrap:{call_id}"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(bar)
                .child(body)
        }
        Some(CachedPayload::Ready(_)) => view_binary_fallback(cx, art),
    }
}

/// `RpcComposeKind::Svg`: desktop `Zoom` bar + `DiagramFrameConfig` (`view_frame_ext`) + `Source` toggle.
fn view_svg_body(s: &State, cx: &mut Cx<State>, art: &Artifact) -> El {
    let t = tok(cx);
    let call_id = art.call_id.as_str();
    match s.viewers.artifacts.payload_cache.get(call_id) {
        None | Some(CachedPayload::Loading) => view_payload_loading(cx, art),
        Some(CachedPayload::Error(err)) => view_payload_error(cx, art, err),
        Some(CachedPayload::Ready(DecodedPayload::Svg {
            svg,
            pixels,
            content_hash,
        })) => {
            let show_source = s.viewers.artifacts.source_view_calls.contains(call_id);
            let zoom = s
                .viewers
                .artifacts
                .svg_zoom_by_call
                .get(call_id)
                .copied()
                .unwrap_or(1.0);
            let zoom_pct = (zoom * 100.0).round() as u32;

            let cid_minus = call_id.to_owned();
            let cid_reset = call_id.to_owned();
            let cid_plus = call_id.to_owned();
            let zoom_controls = if !show_source {
                row()
                    .items_center()
                    .gap(sp(1.0))
                    .child(
                        button_with(
                            cx,
                            ButtonContent::El(icons::zoom_out(13.0, t.fg_secondary)),
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                                .key(format!("artifact:svg:zout:{call_id}"))
                                .disabled(zoom <= 0.5)
                                .a11y_label("Zoom out"),
                        )
                        .press_on_return()
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            let cur = s
                                .viewers
                                .artifacts
                                .svg_zoom_by_call
                                .get(&cid_minus)
                                .copied()
                                .unwrap_or(1.0);
                            s.viewers
                                .artifacts
                                .svg_zoom_by_call
                                .insert(cid_minus.clone(), (cur - 0.25).clamp(0.5, 5.0));
                        }),
                    )
                    .child(tooltip(
                        button_with(
                            cx,
                            ButtonContent::Text(format!("{zoom_pct}%")),
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                                .key(format!("artifact:svg:zreset:{call_id}")),
                        )
                        .press_on_return()
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            s.viewers
                                .artifacts
                                .svg_zoom_by_call
                                .insert(cid_reset.clone(), 1.0);
                        }),
                        "Reset zoom",
                    ))
                    .child(
                        button_with(
                            cx,
                            ButtonContent::El(icons::zoom_in(13.0, t.fg_secondary)),
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                                .key(format!("artifact:svg:zin:{call_id}"))
                                .disabled(zoom >= 5.0)
                                .a11y_label("Zoom in"),
                        )
                        .press_on_return()
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            let cur = s
                                .viewers
                                .artifacts
                                .svg_zoom_by_call
                                .get(&cid_plus)
                                .copied()
                                .unwrap_or(1.0);
                            s.viewers
                                .artifacts
                                .svg_zoom_by_call
                                .insert(cid_plus.clone(), (cur + 0.25).clamp(0.5, 5.0));
                        }),
                    )
            } else {
                el()
            };

            let cid = call_id.to_owned();
            let bar = view_mode_bar(
                cx,
                call_id,
                "Preview",
                "Source",
                show_source,
                zoom_controls,
                move |s, src| {
                    if src {
                        s.viewers.artifacts.source_view_calls.insert(cid.clone());
                    } else {
                        s.viewers.artifacts.source_view_calls.remove(&cid);
                    }
                },
            );

            let body = if show_source {
                view_highlighted_code(cx, &format!("svg-src:{call_id}"), "xml", svg, *content_hash)
            } else {
                let stage_el = match pixels {
                    Some(px) => {
                        let base_edge = 520.0 * zoom;
                        el().key(format!("artifact:svg-img:{call_id}"))
                            .w(base_edge)
                            .h(base_edge)
                            .pixels_fit(px, SurfaceFit::Fit)
                    }
                    None => col().center().padding(sp(6.0)).child(
                        text("SVG could not be rasterized — switch to Source to inspect markup.")
                            .font(text_sm(weight::NORMAL))
                            .color(t.fg_tertiary)
                            .wrap(),
                    ),
                };

                let frame_key = format!("art-svg:{call_id}");
                let mut cfg = DiagramFrameConfig::new(&frame_key, &art.name, &art.session);
                cfg.name = &art.name;
                cfg.svg = Some(svg.as_str());
                cfg.fill = true;

                el().key(format!("artifact:svg-frame:{call_id}"))
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .child(view_frame_ext(s, cx, cfg, stage_el))
            };

            col()
                .key(format!("artifact:svg-wrap:{call_id}"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(bar)
                .child(body)
        }
        Some(CachedPayload::Ready(_)) => view_binary_fallback(cx, art),
    }
}

/// `RpcComposeKind::Image`: reuses `crate::session::media_image::view`.
fn view_image_body(s: &State, cx: &mut Cx<State>, art: &Artifact) -> El {
    let call_id = art.call_id.as_str();
    let (win_w, _win_h) = cx.window_size();
    let pane_w = (win_w - 300.0).max(420.0);

    let width = art.media.as_ref().and_then(|m| m.width);
    let height = art.media.as_ref().and_then(|m| m.height);
    let compare_to = art.media.as_ref().and_then(|m| m.compare_to.clone());

    let synthetic = Entry {
        id: format!("art-img:{call_id}"),
        seq: None,
        ts_ms: (art.created_at.max(0) as u64).saturating_mul(1_000),
        removed: false,
        kind: EntryKind::Tool {
            call_id: call_id.to_owned(),
            name: "show".to_owned(),
            input: json!({
                "path": art.path,
                "title": art.title,
            }),
            output: Some(json!({
                "path": art.path,
                "title": if art.title.is_empty() { &art.name } else { &art.title },
                "name": art.name,
                "mime": art.mime,
                "bytes": art.bytes,
                "artifact_id": art.id,
                "width": width,
                "height": height,
                "compare_to": compare_to,
            })),
            status: ToolStatus::Done,
            started_ms: 0,
            ended_ms: Some(0),
            meta: json!({}),
        },
    };
    let card_ctx = CardCtx {
        session_id: &art.session,
        pane_leaf: "artifact-viewer",
        read_only: true,
        compact: false,
        wide: true,
        pane_width: pane_w,
    };

    let media_card = crate::session::media_image::view(s, cx, &card_ctx, &synthetic);

    col()
        .key(format!("artifact:img-scroll:{call_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .items_center()
        .px(sp(6.0))
        .py(sp(5.0))
        .child(el().w_full().max_w(860.0).child(media_card))
}

/// `RpcComposeKind::Video` / `RpcComposeKind::Audio`: reuses `crate::session::media_player::view`.
fn view_media_player_body(s: &State, cx: &mut Cx<State>, art: &Artifact) -> El {
    let call_id = art.call_id.as_str();
    let (win_w, _win_h) = cx.window_size();
    let pane_w = (win_w - 300.0).max(420.0);

    let media_kind = if art.kind == RpcComposeKind::Audio
        || art.mime.to_ascii_lowercase().starts_with("audio/")
    {
        "audio"
    } else {
        "video"
    };
    let meta = art.media.as_ref();

    let synthetic = Entry {
        id: format!("art-media:{call_id}"),
        seq: None,
        ts_ms: (art.created_at.max(0) as u64).saturating_mul(1_000),
        removed: false,
        kind: EntryKind::Tool {
            call_id: call_id.to_owned(),
            name: "show".to_owned(),
            input: json!({
                "path": art.path,
                "title": art.title,
            }),
            output: Some(json!({
                "path": art.path,
                "title": if art.title.is_empty() { &art.name } else { &art.title },
                "name": art.name,
                "mime": art.mime,
                "media_kind": media_kind,
                "bytes": art.bytes,
                "artifact_id": art.id,
                "duration_ms": meta.and_then(|m| m.duration_ms),
                "fps": meta.and_then(|m| m.fps),
                "width": meta.and_then(|m| m.width),
                "height": meta.and_then(|m| m.height),
                "captions": meta.and_then(|m| m.captions.as_ref()),
                "inline_playback": true,
            })),
            status: ToolStatus::Done,
            started_ms: 0,
            ended_ms: Some(0),
            meta: json!({}),
        },
    };
    let card_ctx = CardCtx {
        session_id: &art.session,
        pane_leaf: "artifact-viewer",
        read_only: true,
        compact: false,
        wide: true,
        pane_width: pane_w,
    };

    col()
        .key(format!("artifact:media-scroll:{call_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .items_center()
        .px(sp(6.0))
        .py(sp(5.0))
        .child(
            el().w_full()
                .max_w(860.0)
                .child(crate::session::media_player::view(
                    s, cx, &card_ctx, &synthetic,
                )),
        )
}

/// `RpcComposeKind::Mermaid`: reuses `crate::session::mermaid_card::view_fill` (`MermaidView.tsx`).
fn view_mermaid_body(s: &State, cx: &mut Cx<State>, art: &Artifact) -> El {
    let call_id = art.call_id.as_str();
    match s.viewers.artifacts.payload_cache.get(call_id) {
        None | Some(CachedPayload::Loading) => view_payload_loading(cx, art),
        Some(CachedPayload::Error(err)) => view_payload_error(cx, art, err),
        Some(CachedPayload::Ready(DecodedPayload::Text { text: src, .. })) => {
            el().key(format!("artifact:mermaid:{call_id}"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(mermaid_card::view_fill(
                    s,
                    cx,
                    &format!("art-mmd:{call_id}"),
                    src,
                    &art.session,
                    Some(&art.name),
                ))
        }
        Some(CachedPayload::Ready(_)) => view_binary_fallback(cx, art),
    }
}

/// `RpcComposeKind::Typst`: reuses `crate::session::typst_card`.
fn view_typst_body(s: &State, cx: &mut Cx<State>, art: &Artifact) -> El {
    let title = if art.title.trim().is_empty() {
        art.name.as_str()
    } else {
        art.title.as_str()
    };

    let pane = if art.id.is_empty() {
        if let Some(orig) = art.origin.as_deref().filter(|p| !p.is_empty()) {
            typst_card::view_file_doc_pane(
                s,
                cx,
                Path::new(orig),
                title,
                (!session_label::is_export_session(&art.session)).then_some(art.session.as_str()),
            )
        } else {
            typst_card::view_doc_pane_with_version(
                s,
                cx,
                &art.call_id,
                title,
                Some(art.version),
                &art.session,
            )
        }
    } else {
        typst_card::view_doc_pane_with_version(
            s,
            cx,
            &art.id,
            title,
            Some(art.version),
            &art.session,
        )
    };

    el().key(format!("artifact:typst:{}", art.call_id))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(pane)
}

/// `RpcComposeKind::Model`: `Model | Source` toggle (when `a.source.is_some()`), delegating to `model3d_card::view_model`.
fn view_model_body(s: &State, cx: &mut Cx<State>, art: &Artifact) -> El {
    let call_id = art.call_id.as_str();
    let has_source = art.source.as_deref().is_some_and(|id| !id.is_empty());
    let show_source = has_source && s.viewers.artifacts.source_view_calls.contains(call_id);

    let body = if show_source {
        match s.viewers.artifacts.source_payload_cache.get(call_id) {
            None | Some(CachedPayload::Loading) => view_payload_loading(cx, art),
            Some(CachedPayload::Error(err)) => view_payload_error(cx, art, err),
            Some(CachedPayload::Ready(DecodedPayload::Text {
                text: fp_src,
                content_hash,
                ..
            })) => view_highlighted_code(
                cx,
                &format!("model-src:{call_id}"),
                "rust",
                fp_src,
                *content_hash,
            ),
            Some(CachedPayload::Ready(_)) => view_binary_fallback(cx, art),
        }
    } else {
        let art_ref = if art.id.is_empty() {
            art.call_id.as_str()
        } else {
            art.id.as_str()
        };
        el().key(format!("artifact:model:{call_id}"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(model3d_card::view_model(
                s,
                cx,
                art_ref,
                &art.name,
                art.preview.as_deref(),
                &art.session,
            ))
    };

    if !has_source {
        return body;
    }

    let cid = call_id.to_owned();
    let art_src = art.clone();
    let bar = view_mode_bar(
        cx,
        call_id,
        "Model",
        "Source",
        show_source,
        el(),
        move |s, src| {
            if src {
                s.viewers.artifacts.source_view_calls.insert(cid.clone());
                artifacts::ensure_source_payload_loaded(s, &art_src);
            } else {
                s.viewers.artifacts.source_view_calls.remove(&cid);
            }
        },
    );

    col()
        .key(format!("artifact:model-wrap:{call_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(bar)
        .child(body)
}

/// `RpcComposeKind::Scene`: `Scene | Source` toggle delegating to `model3d_card::view_scene`.
fn view_scene_body(s: &State, cx: &mut Cx<State>, art: &Artifact) -> El {
    let call_id = art.call_id.as_str();
    match s.viewers.artifacts.payload_cache.get(call_id) {
        None | Some(CachedPayload::Loading) => view_payload_loading(cx, art),
        Some(CachedPayload::Error(err)) => view_payload_error(cx, art, err),
        Some(CachedPayload::Ready(DecodedPayload::Text {
            text: json_src,
            content_hash,
            ..
        })) => {
            let show_source = s.viewers.artifacts.source_view_calls.contains(call_id);
            let cid = call_id.to_owned();
            let bar = view_mode_bar(
                cx,
                call_id,
                "Scene",
                "Source",
                show_source,
                el(),
                move |s, src| {
                    if src {
                        s.viewers.artifacts.source_view_calls.insert(cid.clone());
                    } else {
                        s.viewers.artifacts.source_view_calls.remove(&cid);
                    }
                },
            );

            let body = if show_source {
                view_highlighted_code(
                    cx,
                    &format!("scene-src:{call_id}"),
                    "json",
                    json_src,
                    *content_hash,
                )
            } else {
                let art_ref = if art.id.is_empty() {
                    art.call_id.as_str()
                } else {
                    art.id.as_str()
                };
                el().key(format!("artifact:scene:{call_id}"))
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .child(model3d_card::view_scene(
                        s,
                        cx,
                        art_ref,
                        &art.name,
                        json_src,
                        &art.session,
                    ))
            };

            col()
                .key(format!("artifact:scene-wrap:{call_id}"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(bar)
                .child(body)
        }
        Some(CachedPayload::Ready(_)) => view_binary_fallback(cx, art),
    }
}

/// `RpcComposeKind::App`: `App | Source` toggle delegating to `openui::view_openui_fence`.
fn view_app_body(s: &State, cx: &mut Cx<State>, art: &Artifact) -> El {
    let call_id = art.call_id.as_str();
    match s.viewers.artifacts.payload_cache.get(call_id) {
        None | Some(CachedPayload::Loading) => view_payload_loading(cx, art),
        Some(CachedPayload::Error(err)) => view_payload_error(cx, art, err),
        Some(CachedPayload::Ready(DecodedPayload::Text {
            text: src,
            content_hash,
            ..
        })) => {
            let show_source = s.viewers.artifacts.source_view_calls.contains(call_id);
            let cid = call_id.to_owned();
            let bar = view_mode_bar(
                cx,
                call_id,
                "App",
                "Source",
                show_source,
                el(),
                move |s, src_on| {
                    if src_on {
                        s.viewers.artifacts.source_view_calls.insert(cid.clone());
                    } else {
                        s.viewers.artifacts.source_view_calls.remove(&cid);
                    }
                },
            );

            let body = if show_source {
                view_highlighted_code(
                    cx,
                    &format!("app-src:{call_id}"),
                    "openui",
                    src,
                    *content_hash,
                )
            } else {
                col()
                    .key(format!("artifact:app-scroll:{call_id}"))
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .px(sp(5.0))
                    .py(sp(4.0))
                    .child(view_openui_fence(
                        s,
                        cx,
                        &format!("art-app:{call_id}"),
                        src,
                        false,
                        &art.session,
                    ))
            };

            col()
                .key(format!("artifact:app-wrap:{call_id}"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(bar)
                .child(body)
        }
        Some(CachedPayload::Ready(_)) => view_binary_fallback(cx, art),
    }
}

/// `RpcComposeKind::Pdf`: multi-page PDF viewer over off-thread opened `PdfPreview`.
fn view_pdf_body(s: &State, cx: &mut Cx<State>, art: &Artifact) -> El {
    let t = tok(cx);
    let call_id = art.call_id.as_str();
    match s.viewers.artifacts.payload_cache.get(call_id) {
        None | Some(CachedPayload::Loading) => view_payload_loading(cx, art),
        Some(CachedPayload::Error(err)) => view_payload_error(cx, art, err),
        Some(CachedPayload::Ready(DecodedPayload::Pdf {
            page_count,
            first_page,
            ..
        })) => {
            let count = *page_count;
            if count == 0 {
                return view_binary_fallback(cx, art);
            }
            let cur = s
                .viewers
                .artifacts
                .pdf_page_by_call
                .get(call_id)
                .copied()
                .unwrap_or(0)
                .min(count - 1);

            let pixels = if cur == 0 {
                first_page.as_ref().or_else(|| {
                    s.viewers
                        .artifacts
                        .pdf_page_pixels
                        .get(&(call_id.to_owned(), 0))
                })
            } else {
                s.viewers
                    .artifacts
                    .pdf_page_pixels
                    .get(&(call_id.to_owned(), cur))
            };

            let cid_prev = call_id.to_owned();
            let cid_next = call_id.to_owned();
            let art_dl = art.clone();

            let nav_bar = row()
                .key(format!("artifact:pdf-nav:{call_id}"))
                .w_full()
                .h(36.0)
                .px(sp(4.0))
                .items_center()
                .justify_between()
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .fill(t.bg_layer_1.alpha(0.5))
                .child(
                    row()
                        .items_center()
                        .gap(sp(1.5))
                        .child(
                            button_with(
                                cx,
                                ButtonContent::El(icons::chevron_left(14.0, t.fg_primary)),
                                ButtonProps::new(ButtonVariant::Outline, ButtonSize::IconXs)
                                    .key(format!("artifact:pdf:prev:{call_id}"))
                                    .disabled(cur == 0)
                                    .a11y_label("Previous page"),
                            )
                            .press_on_return()
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                let prev = cur.saturating_sub(1);
                                s.viewers
                                    .artifacts
                                    .pdf_page_by_call
                                    .insert(cid_prev.clone(), prev);
                                artifacts::ensure_pdf_page_rasterized(s, &cid_prev, prev);
                            }),
                        )
                        .child(
                            text(format!("Page {} of {count}", cur + 1))
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_secondary),
                        )
                        .child(
                            button_with(
                                cx,
                                ButtonContent::El(icons::chevron_right(14.0, t.fg_primary)),
                                ButtonProps::new(ButtonVariant::Outline, ButtonSize::IconXs)
                                    .key(format!("artifact:pdf:next:{call_id}"))
                                    .disabled(cur + 1 >= count)
                                    .a11y_label("Next page"),
                            )
                            .press_on_return()
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                let next = (cur + 1).min(count - 1);
                                s.viewers
                                    .artifacts
                                    .pdf_page_by_call
                                    .insert(cid_next.clone(), next);
                                artifacts::ensure_pdf_page_rasterized(s, &cid_next, next);
                            }),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        icon_text_content(
                            icons::download(13.0, t.fg_secondary),
                            "Save PDF…",
                            t.fg_secondary,
                        ),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("artifact:pdf:dl:{call_id}")),
                    )
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        artifacts::export_artifact(s, &art_dl, tx);
                    }),
                );

            let stage = match pixels {
                Some(px) => el()
                    .key(format!("artifact:pdf-page:{call_id}:{cur}"))
                    .w_full()
                    .max_w(820.0)
                    .h(980.0)
                    .radius(radius::SM)
                    .border(1.0, t.border_subtle)
                    .fill(t.bg_layer_1)
                    .pixels_fit(px, SurfaceFit::Fit),
                None => col()
                    .w_full()
                    .max_w(820.0)
                    .h(480.0)
                    .center()
                    .radius(radius::SM)
                    .border(1.0, t.border_subtle)
                    .fill(t.bg_layer_1)
                    .child(
                        text(format!("Rendering page {}…", cur + 1))
                            .font(text_sm(weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            };

            col()
                .key(format!("artifact:pdf-wrap:{call_id}"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(nav_bar)
                .child(
                    col()
                        .w_full()
                        .grow(1.0)
                        .min_h(0.0)
                        .scroll(ScrollSpec::default())
                        .items_center()
                        .px(sp(6.0))
                        .py(sp(5.0))
                        .child(stage),
                )
        }
        Some(CachedPayload::Ready(_)) => view_binary_fallback(cx, art),
    }
}

/// Binary / unknown file fallback download card (`Viewer.tsx:861-880`).
fn view_binary_fallback(cx: &Cx<State>, art: &Artifact) -> El {
    let t = tok(cx);
    let art_dl = art.clone();
    let art_open = art.clone();
    let has_path = !art.path.is_empty() || art.origin.as_deref().is_some_and(|p| !p.is_empty());

    col()
        .key(format!("artifact:bin:{}", art.call_id))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .padding(sp(6.0))
        .child(
            col()
                .max_w(420.0)
                .w_full()
                .items_center()
                .gap(sp(3.0))
                .padding(sp(6.0))
                .radius(radius::LG)
                .border(1.0, t.border_subtle)
                .fill(t.bg_layer_1)
                .child(
                    el().size(48.0, 48.0)
                        .center()
                        .radius(radius::MD)
                        .border(1.0, t.border_subtle)
                        .fill(t.bg_page)
                        .child(kind_icon(kind_to_str(art.kind), 24.0, t.fg_secondary)),
                )
                .child(
                    col()
                        .items_center()
                        .gap(sp(1.0))
                        .w_full()
                        .child(
                            text(art.name.clone())
                                .font(text_sm(weight::SEMIBOLD))
                                .color(t.fg_primary)
                                .truncate()
                                .min_w(0.0),
                        )
                        .child(
                            text(format!("{} · {}", art.mime, fmt_bytes(art.bytes)))
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_tertiary),
                        ),
                )
                .child(
                    row()
                        .items_center()
                        .gap(sp(2.0))
                        .child(
                            button_with(
                                cx,
                                icon_text_content(
                                    icons::download(14.0, t.fg_primary),
                                    "Save as…",
                                    t.fg_primary,
                                ),
                                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                                    .key(format!("artifact:bin:dl:{}", art.call_id)),
                            )
                            .press_on_return()
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                artifacts::export_artifact(s, &art_dl, tx);
                            }),
                        )
                        .child(if has_path {
                            button_with(
                                cx,
                                icon_text_content(
                                    icons::external_link(14.0, t.fg_secondary),
                                    "Open",
                                    t.fg_secondary,
                                ),
                                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                                    .key(format!("artifact:bin:open:{}", art.call_id)),
                            )
                            .press_on_return()
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                let p = art_open
                                    .origin
                                    .as_deref()
                                    .filter(|p| !p.is_empty())
                                    .unwrap_or(&art_open.path);
                                if let Err(err) = tx.open_path(Path::new(p)) {
                                    artifacts::push_toast(
                                        s,
                                        NoticeKind::Error,
                                        format!("Could not open file: {err:?}"),
                                    );
                                }
                            })
                        } else {
                            el()
                        }),
                ),
        )
}

// ============================================================================
// 4. Right `Details` Side Rail (`Viewer.tsx:961-1019`)
// ============================================================================

fn view_details_rail(s: &State, cx: &Cx<State>, art: &Artifact) -> El {
    let t = tok(cx);
    let call_id = art.call_id.as_str();

    let mut rows_col = col()
        .w_full()
        .gap(sp(2.5))
        .child(rail_kv(cx, "Name", art.name.clone(), false))
        .child(rail_kv(
            cx,
            "Kind",
            kind_to_str(art.kind).to_owned(),
            false,
        ))
        .child(rail_kv(cx, "MIME", art.mime.clone(), true))
        .child(rail_kv(cx, "Size", fmt_bytes(art.bytes), false));

    if let Some(pages) = art.pages {
        rows_col = rows_col.child(rail_kv(cx, "Pages", pages.to_string(), false));
    }

    rows_col = rows_col
        .child(rail_kv(cx, "Version", format!("v{}", art.version), false))
        .child(rail_kv(
            cx,
            "Created",
            artifacts::format_unix_date(art.created_at),
            false,
        ))
        .child(rail_custom(
            cx,
            "Session",
            session_label::inline_link(s, cx, &format!("rail:{call_id}"), &art.session),
        ));

    if let Some(proj) = art.project.as_deref().filter(|p| !p.is_empty()) {
        rows_col = rows_col.child(rail_kv(cx, "Project", proj.to_owned(), false));
    }
    if let Some(src) = art.source.as_deref().filter(|p| !p.is_empty()) {
        rows_col = rows_col.child(rail_copyable(
            cx,
            &format!("rail:src:{call_id}"),
            "Source",
            src,
        ));
    }
    if let Some(orig) = art.origin.as_deref().filter(|p| !p.is_empty()) {
        rows_col = rows_col.child(rail_copyable(
            cx,
            &format!("rail:orig:{call_id}"),
            "Origin",
            orig,
        ));
    }
    if !art.path.is_empty() {
        rows_col = rows_col.child(rail_copyable(
            cx,
            &format!("rail:blob:{call_id}"),
            "Blob",
            &art.path,
        ));
    }

    col()
        .key(format!("artifact:rail:{call_id}"))
        .w(260.0)
        .shrink_by(0.0)
        .min_h(0.0)
        .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
        .fill(t.bg_layer_1.alpha(0.35))
        .scroll(ScrollSpec::default())
        .px(sp(4.0))
        .py(sp(4.0))
        .gap(sp(3.0))
        .child(
            text("DETAILS")
                .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                .color(t.fg_tertiary),
        )
        .child(rows_col)
}

fn rail_kv(cx: &Cx<State>, label: &str, value: String, mono: bool) -> El {
    let t = tok(cx);
    rail_custom(
        cx,
        label,
        text(value)
            .font(if mono {
                text_xs_mono(weight::NORMAL)
            } else {
                text_xs(weight::NORMAL)
            })
            .color(t.fg_primary)
            .wrap(),
    )
}

fn rail_custom(cx: &Cx<State>, label: &str, value_el: El) -> El {
    let t = tok(cx);
    row()
        .w_full()
        .items_start()
        .gap(sp(2.0))
        .child(
            text(label)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .w(68.0)
                .shrink_by(0.0),
        )
        .child(el().grow(1.0).min_w(0.0).child(value_el))
}

fn rail_copyable(cx: &Cx<State>, key: &str, label: &str, value: &str) -> El {
    let t = tok(cx);
    let val_owned = value.to_owned();
    let label_owned = label.to_owned();
    let copy_btn = tooltip(
        button_with(
            cx,
            ButtonContent::El(icons::copy(12.0, t.fg_tertiary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("{key}:copy"))
                .a11y_label(format!("Copy {label}")),
        )
        .shrink_by(0.0)
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            tx.copy(val_owned.clone());
            artifacts::push_toast(s, NoticeKind::Info, format!("{label_owned} copied"));
        }),
        format!("Copy {label}"),
    );

    rail_custom(
        cx,
        label,
        row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(sp(1.0))
            .child(
                tooltip(
                    text(value.to_owned())
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_primary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                    value.to_owned(),
                ),
            )
            .child(copy_btn),
    )
}

// ============================================================================
// 5. Attach-to-Chat Picker Dialog & Helpers (`ArtifactCard.tsx:278`)
// ============================================================================

fn view_chat_picker_dialog(s: &State, cx: &Cx<State>, art: &Artifact) -> El {
    let call_id = art.call_id.as_str();
    if s.viewers.artifacts.chat_picker_call_id.as_deref() != Some(call_id) {
        return el().key(format!("artifact:chat-picker-closed:{call_id}"));
    }

    let t = tok(cx);
    let cmd_key = format!("artifact:chat-picker-cmd:{call_id}");
    let query = s.viewers.artifacts.chat_picker_query.text.trim().to_owned();

    let sessions = &s.sidebar.store.sessions;
    let mut ranked: Vec<(&crate::wire::types::SessionSummary, f32)> = sessions
        .iter()
        .filter(|sess| is_root_chat(sess, sessions))
        .filter_map(|sess| {
            let label = if sess.title.trim().is_empty() {
                "Untitled chat"
            } else {
                sess.title.as_str()
            };
            if query.is_empty() {
                Some((sess, 1.0))
            } else {
                let score_title = command_score(label, &query);
                let score_proj = sess
                    .project
                    .as_deref()
                    .map(|p| command_score(p, &query))
                    .unwrap_or(0.0);
                let best = score_title.max(score_proj);
                if best > 0.0 { Some((sess, best)) } else { None }
            }
        })
        .collect();
    if !query.is_empty() {
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    }
    ranked.truncate(40);

    let mut item_values: Vec<String> = vec!["__new_chat__".to_owned()];
    for (sess, _) in &ranked {
        item_values.push(sess.id.clone());
    }

    let art_new = art.clone();
    let art_select = art.clone();

    let new_chat_row = row()
        .w_full()
        .items_center()
        .gap(8.0)
        .child(icons::message_square_plus(14.0, t.fg_accent))
        .child(
            text("New chat")
                .font(text_sm(weight::MEDIUM))
                .color(t.foreground)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    let mut list_children: Vec<El> = vec![command_group(
        cx,
        CommandGroupProps::default(),
        vec![command_item(
            s,
            cx,
            &cmd_key,
            "__new_chat__",
            new_chat_row,
            CommandItemProps::default().default_selected(true),
            move |st: &mut State, tx: &mut Tx| {
                st.viewers.artifacts.chat_picker_call_id = None;
                st.viewers.artifacts.chat_picker_query = TextEdit::default();
                artifacts::attach_artifact_to_chat(st, &art_new, None, true, tx);
            },
        )],
    )];

    if !ranked.is_empty() {
        list_children.push(command_separator(cx));
        let mut chat_items: Vec<El> = Vec::with_capacity(ranked.len());
        for (sess, _) in &ranked {
            let title = if sess.title.trim().is_empty() {
                "Untitled chat".to_owned()
            } else {
                sess.title.clone()
            };
            let proj = sess.project.clone();
            let sid = sess.id.clone();
            let art_item = art.clone();

            let mut item_row = row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(icons::message_square(13.0, t.fg_tertiary))
                .child(
                    text(title)
                        .font(text_sm(weight::NORMAL))
                        .color(t.foreground)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );
            if let Some(p) = proj {
                item_row = item_row.child(
                    text(p)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                );
            }

            chat_items.push(command_item(
                s,
                cx,
                &cmd_key,
                sess.id.clone(),
                item_row,
                CommandItemProps::default(),
                move |st: &mut State, tx: &mut Tx| {
                    st.viewers.artifacts.chat_picker_call_id = None;
                    st.viewers.artifacts.chat_picker_query = TextEdit::default();
                    artifacts::attach_artifact_to_chat(st, &art_item, Some(&sid), true, tx);
                },
            ));
        }
        list_children.push(command_group(
            cx,
            CommandGroupProps::default().heading("Recent chats"),
            chat_items,
        ));
    } else if !query.is_empty() {
        list_children.push(command_empty(cx, "No matching chats"));
    }

    let cmd_el = command(
        cx,
        &cmd_key,
        CommandProps::default()
            .item_values(item_values)
            .on_select(move |st: &mut State, val: &str, tx: &mut Tx| {
                st.viewers.artifacts.chat_picker_call_id = None;
                st.viewers.artifacts.chat_picker_query = TextEdit::default();
                if val == "__new_chat__" {
                    artifacts::attach_artifact_to_chat(st, &art_select, None, true, tx);
                } else {
                    artifacts::attach_artifact_to_chat(st, &art_select, Some(val), true, tx);
                }
            }),
        vec![
            command_input(
                cx,
                &cmd_key,
                &s.viewers.artifacts.chat_picker_query,
                CommandInputProps::default()
                    .placeholder("Search chats to attach artifact…")
                    .autofocus(true)
                    .height(44.0)
                    .a11y_label("Search chats"),
                |st: &mut State| &mut st.viewers.artifacts.chat_picker_query,
            ),
            command_list(
                &cmd_key,
                CommandListProps::default().max_height(Some(320.0)),
                list_children,
            ),
        ],
    );

    command_dialog(
        cx,
        format!("artifact:chat-picker-dialog:{call_id}"),
        true,
        cmd_el,
        CommandDialogProps::default()
            .title("Attach to chat")
            .description("Choose a chat to attach this artifact to.")
            .max_width(480.0)
            .on_close(|st: &mut State, _tx: &mut Tx| {
                st.viewers.artifacts.chat_picker_call_id = None;
                st.viewers.artifacts.chat_picker_query = TextEdit::default();
            }),
    )
}

fn kind_display_label(k: RpcComposeKind) -> &'static str {
    match k {
        RpcComposeKind::Markdown => "Markdown",
        RpcComposeKind::Text => "Code / Text",
        RpcComposeKind::Csv => "CSV / TSV",
        RpcComposeKind::Image => "Images",
        RpcComposeKind::Video => "Video",
        RpcComposeKind::Audio => "Audio",
        RpcComposeKind::Svg => "SVG",
        RpcComposeKind::Pdf => "PDF",
        RpcComposeKind::Html => "HTML",
        RpcComposeKind::App => "Apps",
        RpcComposeKind::Archive => "Archives",
        RpcComposeKind::Mermaid => "Mermaid",
        RpcComposeKind::Model => "3D Models",
        RpcComposeKind::Scene => "3D Scenes",
        RpcComposeKind::Typst => "Typst",
        RpcComposeKind::Webarchive => "Web Archives",
        RpcComposeKind::File => "Files",
    }
}

/// Split leading YAML frontmatter (`---\n...\n---`) from a markdown document into ordered
/// `(key, value)` pairs and the remaining markdown body.
///
/// If no valid leading YAML key-value frontmatter block is present, returns `(Vec::new(), raw)`
/// untouched so body horizontal rules are never misinterpreted.
fn split_yaml_frontmatter(raw: &str) -> (Vec<(String, String)>, &str) {
    let trimmed_bom = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let split = crate::viewers::knowledge::frontmatter::strip_frontmatter(trimmed_bom);
    let Some(fm_block) = split.frontmatter else {
        return (Vec::new(), raw);
    };

    let entries = parse_frontmatter_entries(fm_block);
    if entries.is_empty() {
        return (Vec::new(), raw);
    }

    (entries, split.body.trim_start_matches(['\r', '\n']))
}

fn unquote_yaml_scalar(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].to_owned()
    } else if let Some(inner) = t.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        inner
            .split(',')
            .map(|part| {
                let p = part.trim();
                if p.len() >= 2
                    && ((p.starts_with('"') && p.ends_with('"'))
                        || (p.starts_with('\'') && p.ends_with('\'')))
                {
                    p[1..p.len() - 1].to_owned()
                } else {
                    p.to_owned()
                }
            })
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        t.to_owned()
    }
}

fn parse_frontmatter_entries(fm: &str) -> Vec<(String, String)> {
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut active_block_list = false;

    for raw_line in fm.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // Indented continuation or block list item belongs to the previous key.
        let is_indented = line.starts_with(' ') || line.starts_with('\t');
        if is_indented || (active_block_list && trimmed.starts_with("- ")) {
            if let Some((_, val)) = entries.last_mut() {
                if let Some(item) = trimmed.strip_prefix("- ") {
                    let clean = unquote_yaml_scalar(item);
                    if !clean.is_empty() {
                        if !val.is_empty() {
                            val.push_str(", ");
                        }
                        val.push_str(&clean);
                    }
                    active_block_list = true;
                } else {
                    let clean = unquote_yaml_scalar(trimmed);
                    if !clean.is_empty() {
                        if !val.is_empty() {
                            val.push(' ');
                        }
                        val.push_str(&clean);
                    }
                }
                continue;
            }
        }

        active_block_list = false;
        let Some((k_raw, v_raw)) = line.split_once(':') else {
            // Non-YAML line at top level: abort parsing so arbitrary prose isn't treated as YAML.
            return Vec::new();
        };
        let key = k_raw.trim();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            return Vec::new();
        }

        let v_trimmed = v_raw.trim();
        let val = if v_trimmed.is_empty() || matches!(v_trimmed, "|" | ">" | "|-" | ">-" | "|+" | ">+") {
            active_block_list = v_trimmed.is_empty();
            String::new()
        } else {
            unquote_yaml_scalar(v_trimmed)
        };
        entries.push((key.to_owned(), val));
    }

    entries.retain(|(_, v)| !v.is_empty());
    entries
}

/// Render parsed YAML frontmatter key/value pairs as a compact bordered metadata block.
fn view_frontmatter_card(
    cx: &mut Cx<State>,
    call_id: &str,
    entries: &[(String, String)],
) -> El {
    let t = tok(cx);
    let mut card = col()
        .key(format!("artifact:md-fm:{call_id}"))
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1.alpha(0.55))
        .border(1.0, t.border_subtle)
        .clip_soft(radius::MD);

    for (idx, (key, val)) in entries.iter().enumerate() {
        let mut r = row()
            .key(format!("artifact:md-fm:{call_id}:{idx}:{key}"))
            .w_full()
            .min_w(0.0)
            .px(sp(3.5))
            .py(sp(2.0))
            .gap(sp(3.0))
            .items_start();
        if idx > 0 {
            r = r.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle.alpha(0.6));
        }
        r = r
            .child(
                text(key.as_str())
                    .font(text_xs_mono(weight::MEDIUM))
                    .color(t.fg_tertiary)
                    .w(108.0)
                    .shrink_by(0.0)
                    .truncate(),
            )
            .child(
                text(val.as_str())
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
            );
        card = card.child(r);
    }
    card
}

#[cfg(test)]
mod tests {
    use super::split_yaml_frontmatter;

    #[test]
    fn splits_standard_skill_frontmatter() {
        let src = "---\nname: rune\ndescription: Build, port, theme, and verify native Rust GPU UI apps.\n---\n\n# Rune UI Framework\n\nBody text.";
        let (entries, body) = split_yaml_frontmatter(src);
        assert_eq!(
            entries,
            vec![
                ("name".to_owned(), "rune".to_owned()),
                (
                    "description".to_owned(),
                    "Build, port, theme, and verify native Rust GPU UI apps.".to_owned()
                ),
            ]
        );
        assert_eq!(body, "# Rune UI Framework\n\nBody text.");
    }

    #[test]
    fn handles_crlf_bom_lists_and_folded_values() {
        let src = "\u{feff}---\r\nname: \"rune\"\r\ntags:\r\n  - gpu\r\n  - layout\r\nsummary: >\r\n  First line\r\n  second line\r\n---\r\n\r\nHello";
        let (entries, body) = split_yaml_frontmatter(src);
        assert_eq!(
            entries,
            vec![
                ("name".to_owned(), "rune".to_owned()),
                ("tags".to_owned(), "gpu, layout".to_owned()),
                ("summary".to_owned(), "First line second line".to_owned()),
            ]
        );
        assert_eq!(body, "Hello");
    }

    #[test]
    fn ignores_body_horizontal_rules_and_unclosed_fences() {
        let no_fm = "# Heading\n\n---\n\nParagraph";
        let (entries, body) = split_yaml_frontmatter(no_fm);
        assert!(entries.is_empty());
        assert_eq!(body, no_fm);

        let unclosed = "---\nname: rune\n# Missing close";
        let (entries2, body2) = split_yaml_frontmatter(unclosed);
        assert!(entries2.is_empty());
        assert_eq!(body2, unclosed);

        let non_yaml = "---\nJust a regular paragraph between rules.\n---\nNext";
        let (entries3, body3) = split_yaml_frontmatter(non_yaml);
        assert!(entries3.is_empty());
        assert_eq!(body3, non_yaml);
    }
}

