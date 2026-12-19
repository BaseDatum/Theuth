//! Terminals directory page (`/terminals`) — Launch terminal on mesh nodes, Live Terminals,
//! and Terminal History.
//!
//! Ports:
//! - `crates/desktop/ui/src/routes/terminals.tsx`
//! - `crates/desktop/ui/src/components/cloud/TerminalsList.tsx`

use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, spacer, text};

use crate::app::{Route, State};
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::library::origin::{origin_back_band, set_origin};
use crate::library::router::{ViewHost, navigate_in_host};
use crate::panes::TileKind;
use crate::panes::tiles::open::open_surface_tile;
use crate::sidebar::create_terminal::{TerminalNode, terminal_nodes};
use crate::theme::{radius, text_lg, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_header, dialog_title,
    dialog_with,
};
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::types::{TerminalInfo, TerminalKind, TerminalOpener, TerminalRecord, TerminalState};

use super::format::{
    format_bytes, format_duration, format_relative_age, format_secs, kind_label,
    record_display_title, state_badge_label,
};
use super::store::{self, UserTerminal};

/// Top-level section filter on `/terminals`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ListFilterTab {
    #[default]
    All,
    Live,
    History,
}

/// Render `/terminals` (`TerminalsList.tsx` + Terminal History section + `+ New terminal` button).
pub fn view(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let t = tok(cx);
    let now = now_ms();
    let nodes = terminal_nodes(s.pickers.mesh.as_ref(), now);
    let merged_live = store::merge_live_terminals(
        &s.viewers.terminals.user_terminals,
        &s.viewers.terminals.live_terminals,
        s.pickers.mesh.as_ref(),
    );
    let agent_live: Vec<&TerminalInfo> = s
        .viewers
        .terminals
        .live_terminals
        .iter()
        .filter(|info| matches!(info.opener, TerminalOpener::Agent { .. }))
        .collect();
    let live_count = merged_live.len() + agent_live.len();
    let history_count = s.viewers.terminals.history_records.len();
    let active_tab = s.viewers.terminals.list_filter;

    let origin_band = origin_back_band(s, cx, host);

    // Header bar with title, filter pills, + New terminal, and Refresh.
    let local_node = nodes
        .iter()
        .find(|n| n.is_local)
        .cloned()
        .or_else(|| nodes.first().cloned());
    let launching_any = s.viewers.terminals.launch_pending_node.is_some();
    let host_new = host.clone();
    let new_term_btn = button_with(
        cx,
        vec![
            if launching_any {
                icons::loader_2(13.0, t.primary_foreground)
            } else {
                icons::plus(13.0, t.primary_foreground)
            },
            text("New terminal")
                .font(text_xs(weight::MEDIUM))
                .color(t.primary_foreground),
        ],
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key("terminals-list/new-terminal")
            .disabled(launching_any || local_node.is_none())
            .has_svg(true),
    )
    .help("Launch a new shell on this machine")
    .on_press(move |s: &mut State, tx: &mut Tx| {
        if let Some(ref node) = local_node {
            store::create_user_terminal(s, node, &host_new, tx);
        }
    });

    let refreshing =
        s.viewers.terminals.list_loading || s.viewers.terminals.history_list_loading;
    let refresh_btn = button_with(
        cx,
        vec![if refreshing {
            icons::loader_2(14.0, t.fg_secondary)
        } else {
            icons::refresh_cw(14.0, t.fg_secondary)
        }],
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
            .key("terminals-list/refresh")
            .disabled(refreshing)
            .has_svg(true),
    )
    .help("Refresh terminals")
    .on_press(|s: &mut State, tx: &mut Tx| {
        store::refresh(s);
        tx.instant();
    });

    let filter_tabs = row()
        .key("terminals-list/filter-tabs")
        .items_center()
        .gap(2.0)
        .padding(2.0)
        .radius(radius::MD)
        .fill(t.bg_layer_2.alpha(0.55))
        .child(render_filter_tab(
            cx,
            "All",
            None,
            active_tab == ListFilterTab::All,
            ListFilterTab::All,
        ))
        .child(render_filter_tab(
            cx,
            "Live",
            Some(live_count),
            active_tab == ListFilterTab::Live,
            ListFilterTab::Live,
        ))
        .child(render_filter_tab(
            cx,
            "History",
            Some(history_count),
            active_tab == ListFilterTab::History,
            ListFilterTab::History,
        ));

    let header = row()
        .key("terminals-list/header")
        .w_full()
        .h(52.0)
        .items_center()
        .gap(10.0)
        .px(20.0)
        .fill(t.bg_page)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icons::terminal(16.0, t.fg_secondary))
        .child(
            text("Terminals")
                .font(text_lg(weight::SEMIBOLD))
                .color(t.fg_primary),
        )
        .child(filter_tabs)
        .child(spacer())
        .child(refresh_btn)
        .child(new_term_btn);

    let mut content = col()
        .key("terminals-list/content")
        .w_full()
        .max_w(780.0)
        .gap(22.0)
        .px(20.0)
        .py(20.0);

    // Launch error banner (if any).
    if let Some(err_msg) = s.viewers.terminals.launch_error.as_deref() {
        let dismiss_btn = button_with(
            cx,
            vec![icons::x(13.0, t.danger)],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key("terminals-list/dismiss-error")
                .has_svg(true),
        )
        .on_press(|s: &mut State, tx: &mut Tx| {
            s.viewers.terminals.launch_error = None;
            tx.instant();
        });
        content = content.child(
            row()
                .key("terminals-list/launch-error")
                .w_full()
                .items_center()
                .gap(8.0)
                .px(12.0)
                .py(9.0)
                .radius(radius::MD)
                .fill(t.danger_bg)
                .border(1.0, t.danger_border.alpha(0.5))
                .child(icons::wifi_off(14.0, t.danger))
                .child(
                    text(err_msg)
                        .font(text_xs(weight::MEDIUM))
                        .color(t.danger)
                        .max_lines(3),
                )
                .child(spacer())
                .child(dismiss_btn),
        );
    }

    // Section 1 + 2: Launch on machine & Live Terminals (shown on All and Live tabs).
    if matches!(active_tab, ListFilterTab::All | ListFilterTab::Live) {
        content = content.child(render_launch_section(s, cx, &nodes, host));
        content = content.child(render_live_section(s, cx, &merged_live, &agent_live, host));
    }

    // Section 3: Terminal History (shown on All and History tabs).
    if matches!(active_tab, ListFilterTab::All | ListFilterTab::History) {
        content = content.child(render_history_section(s, cx, now as i64, host));
    }

    // End terminal confirmation modal (`End this terminal?`).
    let confirm_modal = render_confirm_end_dialog(s, cx);

    let scroller = col()
        .key("terminals-list/scroll")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::vertical())
        .items_center()
        .child(content);

    col()
        .key("terminals-list/root")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_page)
        .children(origin_band)
        .child(header)
        .child(scroller)
        .child(confirm_modal)
}

fn render_filter_tab(
    cx: &Cx<State>,
    label: &str,
    count: Option<usize>,
    active: bool,
    target: ListFilterTab,
) -> El {
    let t = tok(cx);
    let mut tab = row()
        .key(format!("terminals-list/tab/{label}"))
        .items_center()
        .gap(5.0)
        .px(10.0)
        .py(4.0)
        .radius(radius::SM)
        .fill(if active {
            t.bg_layer_1
        } else {
            Color::TRANSPARENT
        })
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.viewers.terminals.list_filter = target;
            tx.instant();
        })
        .child(
            text(label)
                .font(text_xs(if active {
                    weight::SEMIBOLD
                } else {
                    weight::MEDIUM
                }))
                .color(if active {
                    t.fg_primary
                } else {
                    t.fg_secondary
                }),
        );
    if let Some(n) = count {
        tab = tab.child(
            text(n.to_string())
                .font(text_px(10.5, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary),
        );
    }
    tab
}

/// Section 1: `Launch terminal on` (mesh nodes matching `TerminalsList.tsx`).
fn render_launch_section(
    s: &State,
    cx: &Cx<State>,
    nodes: &[TerminalNode],
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let pending_key = s.viewers.terminals.launch_pending_node.as_deref();

    let mut list = col()
        .key("terminals-list/nodes")
        .w_full()
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .clip_soft(0.0);

    for (idx, node) in nodes.iter().enumerate() {
        let is_pending = pending_key == Some(node.key_id.as_str());
        let disabled = !node.reachable || pending_key.is_some();
        let node_clone = node.clone();
        let host_clone = host.clone();

        let dot_or_spin = if is_pending {
            icons::loader_2(13.0, t.fg_accent)
        } else {
            el().w(7.0)
                .h(7.0)
                .radius(radius::FULL)
                .fill(if node.reachable {
                    t.success
                } else {
                    t.fg_tertiary.alpha(0.45)
                })
        };

        let mut item = row()
            .key(format!("terminals-list/node/{}", node.key_id))
            .w_full()
            .items_center()
            .gap(10.0)
            .px(14.0)
            .py(10.0)
            .border_sides(
                [if idx > 0 { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
                t.border_subtle,
            );
        if disabled {
            item = item.opacity(0.55);
        } else {
            item = item
                .hover_fill(t.bg_layer_2.alpha(0.65))
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    store::create_user_terminal(s, &node_clone, &host_clone, tx);
                });
        }

        item = item
            .child(dot_or_spin)
            .child(icons::server(14.0, t.fg_secondary))
            .child(
                text(node.name.clone())
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_primary)
                    .max_lines(1),
            )
            .child(spacer())
            .child(
                el().px(8.0)
                    .py(2.0)
                    .radius(radius::FULL)
                    .fill(t.bg_layer_2.alpha(0.65))
                    .child(
                        text(node.status.clone())
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(if node.reachable {
                                t.fg_secondary
                            } else {
                                t.fg_tertiary
                            }),
                    ),
            );
        if node.reachable {
            item = item.child(icons::plus(13.0, t.fg_tertiary));
        }

        list = list.child(item);
    }

    col()
        .key("terminals-list/section-launch")
        .w_full()
        .gap(8.0)
        .child(
            text("LAUNCH TERMINAL ON")
                .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                .color(t.fg_tertiary),
        )
        .child(list)
}

/// Section 2: `Live Terminals` (merged owner terminals + running agent PTYs).
fn render_live_section(
    s: &State,
    cx: &mut Cx<State>,
    merged_owner: &[UserTerminal],
    agent_live: &[&TerminalInfo],
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let total = merged_owner.len() + agent_live.len();

    let header_row = row()
        .w_full()
        .items_center()
        .justify_between()
        .child(
            text(format!("LIVE TERMINALS ({total})"))
                .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                .color(t.fg_tertiary),
        );

    if total == 0 {
        let empty = col()
            .key("terminals-list/live-empty")
            .w_full()
            .items_center()
            .gap(6.0)
            .px(16.0)
            .py(22.0)
            .radius(radius::LG)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(icons::terminal(18.0, t.fg_tertiary))
            .child(
                text("No live terminals yet")
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                text("Pick a machine above or click + New terminal to open a shell.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        return col()
            .key("terminals-list/section-live")
            .w_full()
            .gap(8.0)
            .child(header_row)
            .child(empty);
    }

    let mut list = col()
        .key("terminals-list/live-list")
        .w_full()
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .clip_soft(0.0);

    let mut row_idx = 0usize;

    for term in merged_owner {
        let key = store::terminal_key(&term.engine, &term.shell);
        let ending = s.viewers.terminals.ending_keys.contains(&key);
        let is_running = term.live && term.state == "running";
        let dot_color = if is_running {
            t.success
        } else if term.exit_code.is_some_and(|c| c != 0) {
            t.danger
        } else {
            t.fg_tertiary
        };

        let path_open = store::terminal_path(&term.engine, &term.shell);
        let host_open = host.clone();
        let path_btn = path_open.clone();
        let host_btn = host.clone();
        let term_pop = term.clone();
        let host_pop = host.clone();
        let term_end = term.clone();

        let mut meta_line = row().items_center().gap(8.0).min_w(0.0);
        meta_line = meta_line.child(
            text(term.engine_name.clone())
                .font(text_px(11.0, 15.0, weight::MEDIUM))
                .color(t.fg_tertiary),
        );
        meta_line = meta_line.child(
            text(term.shell.clone())
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary),
        );
        if !term.cwd.trim().is_empty() {
            meta_line = meta_line.child(
                text(term.cwd.clone())
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .max_lines(1),
            );
        }
        if !term.command.trim().is_empty() {
            meta_line = meta_line.child(
                text(term.command.clone())
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_secondary)
                    .max_lines(1),
            );
        }
        if term.secs > 0 {
            meta_line = meta_line.child(
                text(format_secs(term.secs))
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }

        let open_btn = button_with(
            cx,
            vec![
                icons::external_link(12.0, t.fg_secondary),
                text("Open")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            ],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("terminals-list/open/{key}"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            set_origin(s, "/terminals", "Terminals");
            navigate_in_host(s, &host_btn, &path_btn, tx);
        });

        let popout_btn = button_with(
            cx,
            vec![icons::app_window(12.0, t.fg_secondary)],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("terminals-list/popout/{key}"))
                .has_svg(true),
        )
        .help("Open in new window")
        .on_press(move |s: &mut State, tx: &mut Tx| {
            store::popout_terminal(s, &term_pop, &host_pop, tx);
        });

        let close_btn = button_with(
            cx,
            vec![if ending {
                icons::loader_2(12.0, t.fg_tertiary)
            } else {
                icons::power(12.0, t.danger)
            }],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("terminals-list/end/{key}"))
                .disabled(ending)
                .has_svg(true),
        )
        .help("Close terminal")
        .on_press(move |s: &mut State, tx: &mut Tx| {
            store::request_end_terminal(s, term_end.clone(), tx);
        });

        let hover_actions = row()
            .items_center()
            .gap(4.0)
            .group_opacity(0.0, 1.0)
            .child(open_btn)
            .child(popout_btn)
            .child(close_btn);

        let item = row()
            .key(format!("terminals-list/live-row/{key}"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(10.0)
            .px(14.0)
            .py(10.0)
            .border_sides(
                [if row_idx > 0 { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
                t.border_subtle,
            )
            .hover_group()
            .hover_fill(t.bg_layer_2.alpha(0.55))
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                set_origin(s, "/terminals", "Terminals");
                navigate_in_host(s, &host_open, &path_open, tx);
            })
            .child(el().w(7.0).h(7.0).radius(radius::FULL).fill(dot_color))
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        row()
                            .items_center()
                            .gap(6.0)
                            .child(
                                text(term.name.clone())
                                    .font(text_sm(weight::MEDIUM))
                                    .color(t.fg_primary)
                                    .max_lines(1),
                            )
                            .child(
                                el().px(6.0)
                                    .py(1.0)
                                    .radius(radius::FULL)
                                    .fill(if is_running {
                                        t.status_success_bg
                                    } else {
                                        t.bg_layer_2
                                    })
                                    .child(
                                        text(term.state.clone())
                                            .font(text_px(10.5, 14.0, weight::MEDIUM))
                                            .color(if is_running {
                                                t.status_success_fg
                                            } else {
                                                t.fg_tertiary
                                            }),
                                    ),
                            ),
                    )
                    .child(meta_line),
            )
            .child(hover_actions);

        list = list.child(item);
        row_idx += 1;
    }

    // Live Agent PTYs (opened by sessions via `start()` / `show_pty()`).
    for info in agent_live {
        let session_id = match &info.opener {
            TerminalOpener::Agent { session } => session.clone(),
            TerminalOpener::Owner => String::new(),
        };
        let label = info
            .name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if info.command.trim().is_empty() {
                    info.id.clone()
                } else {
                    info.command.clone()
                }
            });
        let is_running = info.state == "running";
        let sid_open = session_id.clone();
        let job_open = info.id.clone();
        let eng_open = info.engine.clone();
        let title_open = label.clone();
        let host_open = host.clone();

        let row_el = row()
            .key(format!("terminals-list/agent-pty/{}/{}", info.engine, info.id))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(10.0)
            .px(14.0)
            .py(10.0)
            .border_sides(
                [if row_idx > 0 { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
                t.border_subtle,
            )
            .hover_group()
            .hover_fill(t.bg_layer_2.alpha(0.55))
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                let pty_key = format!("{sid_open}/{job_open}");
                let _ = open_surface_tile(
                    s,
                    TileKind::Terminals,
                    &sid_open,
                    Some(&pty_key),
                    &title_open,
                    serde_json::json!({
                        "pty_id": pty_key,
                        "session": sid_open,
                        "job": job_open,
                        "engine": eng_open,
                        "title": title_open,
                    }),
                    None,
                    tx,
                );
                if matches!(host_open, ViewHost::FullWindow) && !sid_open.is_empty() {
                    crate::app::navigate(s, Route::Session(sid_open.clone()), tx);
                }
            })
            .child(
                el().w(7.0)
                    .h(7.0)
                    .radius(radius::FULL)
                    .fill(if is_running {
                        t.project_lapis
                    } else {
                        t.fg_tertiary
                    }),
            )
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        row()
                            .items_center()
                            .gap(6.0)
                            .child(
                                text(label)
                                    .font(text_sm(weight::MEDIUM))
                                    .color(t.fg_primary)
                                    .max_lines(1),
                            )
                            .child(
                                el().px(6.0)
                                    .py(1.0)
                                    .radius(radius::FULL)
                                    .fill(t.bg_layer_2)
                                    .child(
                                        text("Agent PTY")
                                            .font(text_px(10.5, 14.0, weight::MEDIUM))
                                            .color(t.fg_secondary),
                                    ),
                            ),
                    )
                    .child(
                        row()
                            .items_center()
                            .gap(8.0)
                            .child(
                                text(info.cwd.clone())
                                    .font(text_xs_mono(weight::NORMAL))
                                    .color(t.fg_tertiary)
                                    .max_lines(1),
                            )
                            .child(
                                text(format_secs(info.secs))
                                    .font(text_px(11.0, 15.0, weight::NORMAL))
                                    .color(t.fg_tertiary),
                            ),
                    ),
            )
            .child(
                row()
                    .items_center()
                    .gap(4.0)
                    .group_opacity(0.0, 1.0)
                    .child(icons::external_link(12.0, t.fg_secondary)),
            );

        list = list.child(row_el);
        row_idx += 1;
    }

    col()
        .key("terminals-list/section-live")
        .w_full()
        .gap(8.0)
        .child(header_row)
        .child(list)
}

/// Section 3: `Terminal History` (persisted `TerminalRecord` list with duration, exit badge,
/// Open, Pin, and Delete).
fn render_history_section(
    s: &State,
    cx: &mut Cx<State>,
    now: i64,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let records = &s.viewers.terminals.history_records;

    let header_row = row()
        .w_full()
        .items_center()
        .justify_between()
        .child(
            text(format!("TERMINAL HISTORY ({})", records.len()))
                .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                .color(t.fg_tertiary),
        );

    if s.viewers.terminals.history_list_loading && records.is_empty() {
        return col()
            .key("terminals-list/section-history")
            .w_full()
            .gap(8.0)
            .child(header_row)
            .child(
                row()
                    .w_full()
                    .center()
                    .gap(8.0)
                    .py(22.0)
                    .radius(radius::LG)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .child(icons::loader_2(14.0, t.fg_tertiary))
                    .child(
                        text("Loading terminal history…")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
    }

    if let Some(err) = s.viewers.terminals.history_list_error.as_deref()
        && records.is_empty()
    {
        return col()
            .key("terminals-list/section-history")
            .w_full()
            .gap(8.0)
            .child(header_row)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .px(14.0)
                    .py(12.0)
                    .radius(radius::LG)
                    .fill(t.danger_bg)
                    .border(1.0, t.danger_border.alpha(0.45))
                    .child(
                        text(err)
                            .font(text_xs(weight::NORMAL))
                            .color(t.danger),
                    ),
            );
    }

    if records.is_empty() {
        return col()
            .key("terminals-list/section-history")
            .w_full()
            .gap(8.0)
            .child(header_row)
            .child(
                col()
                    .key("terminals-list/history-empty")
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .px(16.0)
                    .py(22.0)
                    .radius(radius::LG)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .child(icons::history(18.0, t.fg_tertiary))
                    .child(
                        text("No recorded terminal sessions yet")
                            .font(text_sm(weight::MEDIUM))
                            .color(t.fg_secondary),
                    )
                    .child(
                        text("Completed and running shells appear here with full transcripts and command timelines.")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
    }

    let mut list = col()
        .key("terminals-list/history-list")
        .w_full()
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .clip_soft(0.0);

    for (idx, rec) in records.iter().enumerate() {
        list = list.child(render_history_row(s, cx, rec, idx > 0, now, host));
    }

    col()
        .key("terminals-list/section-history")
        .w_full()
        .gap(8.0)
        .child(header_row)
        .child(list)
}

fn render_history_row(
    s: &State,
    cx: &mut Cx<State>,
    rec: &TerminalRecord,
    top_border: bool,
    now: i64,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let title = record_display_title(rec);
    let badge = state_badge_label(rec);
    let (badge_bg, badge_fg) = match rec.state {
        TerminalState::Running => (t.project_lapis.alpha(0.18), t.project_lapis),
        TerminalState::Lost => (t.bg_layer_2, t.fg_tertiary),
        TerminalState::Settled => {
            if rec.exit_code == Some(0) {
                (t.status_success_bg, t.status_success_fg)
            } else {
                (t.danger_bg, t.danger)
            }
        }
    };

    let cwd = rec
        .last_cwd
        .as_deref()
        .filter(|c| !c.trim().is_empty())
        .unwrap_or(&rec.cwd);
    let duration = format_duration(rec.started_ms, rec.ended_ms, now);
    let age = format_relative_age(rec.started_ms, now);
    let size = format_bytes(rec.disk_bytes);
    let machine = store::node_display_name(s, &rec.engine);

    let rid_open = rec.id.clone();
    let host_open = host.clone();
    let rid_btn = rec.id.clone();
    let host_btn = host.clone();
    let rid_pin = rec.id.clone();
    let next_pin = !rec.pinned;
    let rid_del = rec.id.clone();
    let host_del = host.clone();

    let open_btn = button_with(
        cx,
        vec![
            icons::external_link(12.0, t.fg_secondary),
            text("Open")
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_secondary),
        ],
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("terminals-list/hist-open/{}", rec.id))
            .has_svg(true),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        set_origin(s, "/terminals", "Terminals");
        navigate_in_host(s, &host_btn, &format!("/terminals/{rid_btn}"), tx);
    });

    let pin_btn = button_with(
        cx,
        vec![if rec.pinned {
            icons::pin_off(12.0, t.fg_accent)
        } else {
            icons::pin(12.0, t.fg_secondary)
        }],
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("terminals-list/hist-pin/{}", rec.id))
            .has_svg(true),
    )
    .help(if rec.pinned { "Unpin record" } else { "Pin record" })
    .on_press(move |s: &mut State, tx: &mut Tx| {
        store::toggle_history_pin(s, &rid_pin, next_pin, tx);
    });

    let del_btn = button_with(
        cx,
        vec![icons::trash_2(12.0, t.danger)],
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("terminals-list/hist-del/{}", rec.id))
            .has_svg(true),
    )
    .help("Delete terminal history")
    .on_press(move |s: &mut State, tx: &mut Tx| {
        store::delete_history_record(s, &rid_del, &host_del, false, tx);
    });

    let kind_icon = match rec.kind {
        TerminalKind::AgentPty | TerminalKind::ShellJob => icons::bot(14.0, t.fg_secondary),
        TerminalKind::OwnerPty => icons::terminal(14.0, t.fg_secondary),
    };

    let mut title_row = row()
        .items_center()
        .gap(6.0)
        .min_w(0.0)
        .child(
            text(title)
                .font(text_sm(weight::MEDIUM))
                .color(t.fg_primary)
                .max_lines(1),
        )
        .child(
            el().px(6.0)
                .py(1.0)
                .radius(radius::FULL)
                .fill(badge_bg)
                .child(
                    text(badge)
                        .font(text_px(10.5, 14.0, weight::MEDIUM))
                        .color(badge_fg),
                ),
        )
        .child(
            el().px(6.0)
                .py(1.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2.alpha(0.75))
                .child(
                    text(kind_label(rec.kind))
                        .font(text_px(10.5, 14.0, weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        );
    if rec.pinned {
        title_row = title_row.child(icons::pin(11.0, t.fg_accent));
    }

    let mut meta_row = row().items_center().gap(8.0).min_w(0.0);
    if !cwd.trim().is_empty() {
        meta_row = meta_row.child(
            text(cwd)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary)
                .max_lines(1),
        );
    }
    meta_row = meta_row
        .child(
            text(machine)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(
            text(duration)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(
            text(size)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(
            text(age)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );

    let hover_actions = row()
        .items_center()
        .gap(4.0)
        .group_opacity(0.0, 1.0)
        .child(open_btn)
        .child(pin_btn)
        .child(del_btn);

    row()
        .key(format!("terminals-list/hist-row/{}", rec.id))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(10.0)
        .px(14.0)
        .py(10.0)
        .border_sides(
            [if top_border { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
            t.border_subtle,
        )
        .hover_group()
        .hover_fill(t.bg_layer_2.alpha(0.55))
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            set_origin(s, "/terminals", "Terminals");
            navigate_in_host(s, &host_open, &format!("/terminals/{rid_open}"), tx);
        })
        .child(kind_icon)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(title_row)
                .child(meta_row),
        )
        .child(hover_actions)
}

/// Confirmation dialog shown before closing a live running shell (`TerminalsList.tsx`).
fn render_confirm_end_dialog(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let pending = s.viewers.terminals.confirm_end.clone();
    let open = pending.is_some();
    let name = pending
        .as_ref()
        .map(|u| u.name.clone())
        .unwrap_or_default();
    let term_confirm = pending.clone();

    let body = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some("terminals-list/confirm-end-title"),
                "End this terminal?",
            ),
            dialog_description(
                cx,
                Some("terminals-list/confirm-end-desc"),
                format!(
                    "Closing {name} will terminate the running shell process. Its recorded transcript will remain in Terminal History."
                ),
            ),
        ]))
        .child(dialog_footer(
            cx,
            vec![
                button_with(
                    cx,
                    vec![text("Cancel")
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)],
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Default)
                        .key("terminals-list/confirm-end-cancel"),
                )
                .on_press(|s: &mut State, tx: &mut Tx| {
                    s.viewers.terminals.confirm_end = None;
                    tx.instant();
                }),
                button_with(
                    cx,
                    vec![
                        icons::power(14.0, t.primary_foreground),
                        text("End terminal")
                            .font(text_sm(weight::MEDIUM))
                            .color(t.primary_foreground),
                    ],
                    ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Default)
                        .key("terminals-list/confirm-end-ok")
                        .has_svg(true),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if let Some(ref term) = term_confirm {
                        store::end_live_terminal(s, term, tx);
                    }
                }),
            ],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        "terminals-list/confirm-end-dialog",
        open,
        body,
        DialogProps::default()
            .max_width(420.0)
            .title_key("terminals-list/confirm-end-title")
            .description_key("terminals-list/confirm-end-desc")
            .on_close(|s: &mut State, tx: &mut Tx| {
                s.viewers.terminals.confirm_end = None;
                tx.instant();
            }),
    )
}
