//! Terminal History Viewer (`/terminals/:id`).
//!
//! Ports:
//! - `crates/desktop/ui/src/routes/terminals_.$id.tsx`
//! - `crates/desktop/ui/src/components/cloud/TerminalHistoryViewer.tsx`
//!
//! Reuses `rune_kit::ansi_log::{AnsiLog, AnsiLogView, AnsiPalette}` with `crate::theme_kit::kit(cx)`
//! for ANSI transcripts and `El::virtual_rows` for line-numbered plain transcripts.

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::time::Duration;

use rune::{Color, Cursor, Cx, El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, spacer, text};
use rune_kit::ansi_log::{AnsiLog, AnsiLogView, AnsiPalette};

use crate::app::State;
use crate::bg::{wake_keys, write_file_then};
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::library::origin::origin_back_band;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::status::NoticeKind;
use crate::theme::{
    Tok, radius, text_base_mono, text_px, text_sm, text_xs, text_xs_mono, tok, weight,
};
use crate::theme_kit;
use crate::ui::input::{InputProps, input_with};
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::types::{
    Actor, OscMarkKind, ReadStream, TerminalCommand, TerminalEvent, TerminalRecord, TerminalState,
};

use super::format::{
    format_bytes, format_clock, format_duration, format_key, kind_label, parse_terminal_hash,
    record_display_title, state_badge_label,
};
use super::store::{self, HISTORY_PAGE_LIMIT};
use super::{HistoryRecordState, HistoryTab};

const PLAIN_LINE_EST_HEIGHT: f32 = 20.0;
const COPY_FEEDBACK_MS: u64 = 1_800;

/// Build the Theuth warm-papyrus/soot ANSI 16-color palette for `AnsiLogView`.
fn theuth_ansi_palette(t: &Tok, kit: &rune_kit::Theme) -> AnsiPalette {
    AnsiPalette::from_theme(kit)
        .with_standard([
            t.ansi_black,
            t.ansi_red,
            t.ansi_green,
            t.ansi_yellow,
            t.ansi_blue,
            t.ansi_magenta,
            t.ansi_cyan,
            t.ansi_white,
        ])
        .with_bright([
            t.ansi_bright_black,
            t.ansi_bright_red,
            t.ansi_bright_green,
            t.ansi_bright_yellow,
            t.ansi_bright_blue,
            t.ansi_bright_magenta,
            t.ansi_bright_cyan,
            t.ansi_bright_white,
        ])
        .with_default_fg(t.fg_primary)
        .with_default_bg(t.bg_layer_1)
}

/// Render `/terminals/:id` (`TerminalHistoryViewer.tsx`).
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    record_id: &str,
    hash: Option<&str>,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let origin_band = origin_back_band(s, cx, host);
    let st = s
        .viewers
        .terminals
        .history_open
        .get(record_id)
        .cloned()
        .unwrap_or_default();

    // Derive initial tab/highlight from URL fragment when the user hasn't clicked a tab yet.
    let parsed_hash = hash.map(parse_terminal_hash).unwrap_or_default();
    let effective_tab = if st.applied_hash.is_some() {
        st.active_tab
    } else {
        parsed_hash.tab.unwrap_or(st.active_tab)
    };
    let highlight_line = st.highlight_line.or(parsed_hash.line);
    let highlight_cmd = st.highlight_cmd.or(parsed_hash.command_seq);

    // Loading state.
    if st.loading && st.record.is_none() {
        return col()
            .key(format!("term-hist/loading/{record_id}"))
            .w_full()
            .h_full()
            .fill(t.bg_page)
            .children(origin_band)
            .child(
                col()
                    .w_full()
                    .grow(1.0)
                    .center()
                    .gap(10.0)
                    .child(icons::loader_2(18.0, t.fg_tertiary))
                    .child(
                        text("Loading terminal record…")
                            .font(text_sm(weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
    }

    // Error / not found state.
    let Some(ref record) = st.record else {
        let host_back = host.clone();
        let rid_retry = record_id.to_owned();
        let err_msg = st
            .error
            .as_deref()
            .unwrap_or("Terminal record not found.");
        return col()
            .key(format!("term-hist/error/{record_id}"))
            .w_full()
            .h_full()
            .fill(t.bg_page)
            .children(origin_band)
            .child(
                col()
                    .w_full()
                    .grow(1.0)
                    .center()
                    .gap(12.0)
                    .padding(24.0)
                    .child(icons::terminal(24.0, t.fg_tertiary))
                    .child(
                        text(err_msg)
                            .font(text_sm(weight::MEDIUM))
                            .color(t.fg_secondary),
                    )
                    .child(
                        row()
                            .items_center()
                            .gap(8.0)
                            .child(
                                button_with(
                                    cx,
                                    vec![
                                        icons::arrow_left(13.0, t.fg_primary),
                                        text("Back to Terminals")
                                            .font(text_xs(weight::MEDIUM))
                                            .color(t.fg_primary),
                                    ],
                                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                                        .key(format!("term-hist/back/{record_id}"))
                                        .has_svg(true),
                                )
                                .on_press(move |s: &mut State, tx: &mut Tx| {
                                    navigate_in_host(s, &host_back, "/terminals", tx);
                                }),
                            )
                            .child(
                                button_with(
                                    cx,
                                    vec![
                                        icons::refresh_cw(13.0, t.fg_primary),
                                        text("Retry")
                                            .font(text_xs(weight::MEDIUM))
                                            .color(t.fg_primary),
                                    ],
                                    ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Sm)
                                        .key(format!("term-hist/retry/{record_id}"))
                                        .has_svg(true),
                                )
                                .on_press(move |s: &mut State, tx: &mut Tx| {
                                    store::fetch_history_all(s, &rid_retry);
                                    tx.instant();
                                }),
                            ),
                    ),
            );
    };

    let now = if st.now_ms > 0 {
        st.now_ms
    } else {
        now_ms() as i64
    };
    let remote_offline = st
        .read_page
        .as_ref()
        .is_some_and(|p| p.partial_remote_offline)
        || st.events_remote_offline;

    let header = render_header(s, cx, record_id, record, &st, effective_tab, host);
    let metadata = render_metadata_bar(s, cx, record, now);
    let offline_banner = if remote_offline {
        Some(
            row()
                .key(format!("term-hist/offline/{record_id}"))
                .w_full()
                .items_center()
                .gap(8.0)
                .px(16.0)
                .py(8.0)
                .fill(t.project_ochre.alpha(0.14))
                .border_sides([0.0, 0.0, 1.0, 0.0], t.project_ochre.alpha(0.4))
                .child(icons::wifi_off(14.0, t.project_ochre))
                .child(
                    text("Owning machine is currently offline — showing the replicated plain-text summary. Full raw logs and events will be available when it reconnects.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_primary)
                        .max_lines(2),
                ),
        )
    } else {
        None
    };

    let tabs_bar = render_tabs_bar(cx, record_id, &st, effective_tab);

    let tab_body = match effective_tab {
        HistoryTab::Transcript => {
            render_transcript_tab(s, cx, record_id, &st, highlight_line)
        }
        HistoryTab::Commands => {
            render_commands_tab(cx, record_id, &st, highlight_cmd, now)
        }
        HistoryTab::Timeline => render_events_tab(cx, record_id, &st),
    };

    col()
        .key(format!("term-hist/root/{record_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_page)
        .children(origin_band)
        .child(header)
        .child(metadata)
        .children(offline_banner)
        .child(tabs_bar)
        .child(
            col()
                .key(format!("term-hist/body/{record_id}"))
                .w_full()
                .min_w(0.0)
                .grow(1.0)
                .min_h(0.0)
                .child(tab_body),
        )
}

#[allow(clippy::too_many_arguments)]
fn render_header(
    _s: &State,
    cx: &mut Cx<State>,
    record_id: &str,
    record: &TerminalRecord,
    st: &HistoryRecordState,
    effective_tab: HistoryTab,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let title = record_display_title(record);
    let state_label = state_badge_label(record);
    let (badge_bg, badge_fg) = match record.state {
        TerminalState::Running => (t.project_lapis.alpha(0.18), t.project_lapis),
        TerminalState::Lost => (t.bg_layer_2, t.fg_tertiary),
        TerminalState::Settled => {
            if record.exit_code == Some(0) {
                (t.status_success_bg, t.status_success_fg)
            } else {
                (t.danger_bg, t.danger)
            }
        }
    };

    let show_cmd_subtitle = !record.command.trim().is_empty() && record.command.trim() != title;
    let now_u = now_ms();
    let link_copied = st.copied_link_until_ms.is_some_and(|u| u > now_u);

    let mut actions = row().items_center().gap(6.0);

    // Jump to live terminal (when running OwnerPty / AgentPty).
    if store::can_jump_live(record) {
        let rec_jump = record.clone();
        let host_jump = host.clone();
        actions = actions.child(
            button_with(
                cx,
                vec![
                    icons::terminal(12.0, t.primary_foreground),
                    text("Jump to live")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.primary_foreground),
                ],
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                    .key(format!("term-hist/jump-live/{record_id}"))
                    .has_svg(true),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                store::jump_to_live_terminal(s, &rec_jump, &host_jump, tx);
            }),
        );
    }

    // Pin / Unpin button.
    {
        let rid_pin = record_id.to_owned();
        let next_pin = !record.pinned;
        actions = actions.child(
            button_with(
                cx,
                vec![
                    if record.pinned {
                        icons::pin_off(12.0, t.fg_accent)
                    } else {
                        icons::pin(12.0, t.fg_secondary)
                    },
                    text(if record.pinned { "Pinned" } else { "Pin" })
                        .font(text_xs(weight::MEDIUM))
                        .color(if record.pinned {
                            t.fg_accent
                        } else {
                            t.fg_secondary
                        }),
                ],
                ButtonProps::new(
                    if record.pinned {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Outline
                    },
                    ButtonSize::Xs,
                )
                .key(format!("term-hist/pin/{record_id}"))
                .disabled(st.pin_busy)
                .has_svg(true),
            )
            .help(if record.pinned {
                "Unpin from retention protection"
            } else {
                "Pin to exempt from retention eviction"
            })
            .on_press(move |s: &mut State, tx: &mut Tx| {
                store::toggle_history_pin(s, &rid_pin, next_pin, tx);
            }),
        );
    }

    // Copy link button.
    {
        let rid_copy = record_id.to_owned();
        let suffix = match effective_tab {
            HistoryTab::Transcript => "",
            HistoryTab::Commands => "#commands",
            HistoryTab::Timeline => "#timeline",
        };
        let link = format!("/terminals/{record_id}{suffix}");
        actions = actions.child(
            button_with(
                cx,
                vec![
                    if link_copied {
                        icons::check(12.0, t.status_success_fg)
                    } else {
                        icons::copy(12.0, t.fg_secondary)
                    },
                    text(if link_copied { "Copied" } else { "Copy link" })
                        .font(text_xs(weight::MEDIUM))
                        .color(if link_copied {
                            t.status_success_fg
                        } else {
                            t.fg_secondary
                        }),
                ],
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("term-hist/copy-link/{record_id}"))
                    .has_svg(true),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.copy(link.clone());
                if let Some(entry) = s.viewers.terminals.history_open.get_mut(&rid_copy) {
                    entry.copied_link_until_ms = Some(now_ms().saturating_add(COPY_FEEDBACK_MS));
                }
                tx.wake_after_key(
                    wake_keys::TERMINAL_POLL,
                    Duration::from_millis(COPY_FEEDBACK_MS),
                );
                tx.instant();
            }),
        );
    }

    // Export transcript button (writes to ~/Downloads/terminal-<id>.txt off-thread).
    {
        let rid_exp = record_id.to_owned();
        let export_text = if !st.transcript_text.is_empty() {
            st.transcript_text.clone()
        } else {
            record.plain_summary.clone()
        };
        actions = actions.child(
            button_with(
                cx,
                vec![
                    icons::external_link(12.0, t.fg_secondary),
                    text("Export")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                ],
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("term-hist/export/{record_id}"))
                    .has_svg(true),
            )
            .help("Export transcript to ~/Downloads")
            .on_press(move |s: &mut State, tx: &mut Tx| {
                export_transcript(s, &rid_exp, &export_text, tx);
            }),
        );
    }

    // Delete button.
    {
        let rid_del = record_id.to_owned();
        let host_del = host.clone();
        actions = actions.child(
            button_with(
                cx,
                vec![icons::trash_2(12.0, t.danger)],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("term-hist/delete/{record_id}"))
                    .disabled(st.delete_busy)
                    .has_svg(true),
            )
            .help("Delete terminal history")
            .on_press(move |s: &mut State, tx: &mut Tx| {
                store::delete_history_record(s, &rid_del, &host_del, true, tx);
            }),
        );
    }

    let mut state_pill = row()
        .items_center()
        .gap(5.0)
        .px(7.0)
        .py(2.0)
        .radius(radius::FULL)
        .fill(badge_bg);
    if record.state == TerminalState::Running {
        state_pill = state_pill.child(
            el().w(6.0)
                .h(6.0)
                .radius(radius::FULL)
                .fill(t.project_lapis),
        );
    }
    state_pill = state_pill.child(
        text(state_label)
            .font(text_px(11.0, 14.0, weight::MEDIUM))
            .color(badge_fg),
    );

    let mut title_block = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(3.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .flex_wrap()
                .child(icons::terminal(15.0, t.fg_secondary))
                .child(
                    text(title)
                        .font(text_base_mono(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .max_lines(1),
                )
                .child(state_pill)
                .child(
                    el().px(7.0)
                        .py(2.0)
                        .radius(radius::FULL)
                        .fill(t.bg_layer_2)
                        .child(
                            text(kind_label(record.kind))
                                .font(text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.fg_secondary),
                        ),
                ),
        );

    if show_cmd_subtitle {
        title_block = title_block.child(
            text(record.command.clone())
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary)
                .max_lines(1),
        );
    }

    row()
        .key(format!("term-hist/header/{record_id}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(12.0)
        .px(18.0)
        .py(12.0)
        .fill(t.bg_page)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(title_block)
        .child(actions)
}

fn render_metadata_bar(s: &State, cx: &Cx<State>, record: &TerminalRecord, now: i64) -> El {
    let t = tok(cx);
    let cwd = record
        .last_cwd
        .as_deref()
        .filter(|c| !c.trim().is_empty())
        .unwrap_or(&record.cwd);
    let machine = store::node_display_name(s, &record.engine);
    let duration = format_duration(record.started_ms, record.ended_ms, now);
    let mut size_str = format_bytes(record.disk_bytes);
    if record.raw_compressed {
        size_str.push_str(" · zstd");
    }

    let mut bar = row()
        .key(format!("term-hist/meta/{}", record.id))
        .w_full()
        .items_center()
        .flex_wrap()
        .gap(12.0)
        .px(18.0)
        .py(8.0)
        .fill(t.bg_layer_1.alpha(0.6))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    if !cwd.trim().is_empty() {
        bar = bar.child(
            row()
                .items_center()
                .gap(5.0)
                .child(icons::folder(12.0, t.fg_tertiary))
                .child(
                    text(cwd)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .max_lines(1),
                ),
        );
    }

    bar = bar
        .child(
            row()
                .items_center()
                .gap(5.0)
                .child(icons::server(12.0, t.fg_tertiary))
                .child(
                    text(machine)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        )
        .child(
            row()
                .items_center()
                .gap(5.0)
                .child(icons::clock(12.0, t.fg_tertiary))
                .child(
                    text(duration)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        )
        .child(
            text(size_str)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary),
        );

    if record.raw_truncated_bytes > 0 {
        bar = bar.child(
            text(format!(
                "{} dropped from middle",
                format_bytes(record.raw_truncated_bytes)
            ))
            .font(text_xs(weight::MEDIUM))
            .color(t.project_ochre),
        );
    }

    let vis_chip = if record.agent_visible && !record.visible_sessions.is_empty() {
        let n = record.visible_sessions.len();
        row()
            .items_center()
            .gap(4.0)
            .px(7.0)
            .py(2.0)
            .radius(radius::FULL)
            .fill(t.bg_layer_2.alpha(0.7))
            .child(icons::eye(11.0, t.fg_secondary))
            .child(
                text(format!(
                    "Visible to {n} {}",
                    if n == 1 { "session" } else { "sessions" }
                ))
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_secondary),
            )
    } else {
        row()
            .items_center()
            .gap(4.0)
            .px(7.0)
            .py(2.0)
            .radius(radius::FULL)
            .fill(t.bg_layer_2.alpha(0.7))
            .child(icons::eye_off(11.0, t.fg_tertiary))
            .child(
                text("Owner only")
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    };

    bar.child(spacer()).child(vis_chip)
}

fn render_tabs_bar(
    cx: &Cx<State>,
    record_id: &str,
    st: &HistoryRecordState,
    active: HistoryTab,
) -> El {
    let t = tok(cx);
    let make_tab = |label: String, tab: HistoryTab| -> El {
        let is_active = active == tab;
        let rid = record_id.to_owned();
        row()
            .key(format!("term-hist/tab/{record_id}/{tab:?}"))
            .items_center()
            .px(12.0)
            .py(8.0)
            .border_sides(
                [0.0, 0.0, if is_active { 2.0 } else { 0.0 }, 0.0],
                t.fg_accent,
            )
            .hover_fill(t.bg_layer_1.alpha(0.6))
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                let entry = s
                    .viewers
                    .terminals
                    .history_open
                    .entry(rid.clone())
                    .or_default();
                entry.active_tab = tab;
                entry.applied_hash = Some(format!("{tab:?}"));
                tx.instant();
            })
            .child(
                text(label)
                    .font(text_xs(if is_active {
                        weight::SEMIBOLD
                    } else {
                        weight::MEDIUM
                    }))
                    .color(if is_active {
                        t.fg_primary
                    } else {
                        t.fg_secondary
                    }),
            )
    };

    row()
        .key(format!("term-hist/tabs/{record_id}"))
        .w_full()
        .items_center()
        .gap(4.0)
        .px(14.0)
        .fill(t.bg_page)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(make_tab("Transcript".to_owned(), HistoryTab::Transcript))
        .child(make_tab(
            format!("Commands ({})", st.commands.len()),
            HistoryTab::Commands,
        ))
        .child(make_tab(
            format!("Events ({})", st.events.len()),
            HistoryTab::Timeline,
        ))
}

/// Tab 1: Transcript (search/grep filter, Plain/ANSI toggle with `rune_kit::ansi_log`,
/// virtualized plain lines with line numbers & `#L42` highlight, and pagination controls).
fn render_transcript_tab(
    s: &State,
    cx: &mut Cx<State>,
    record_id: &str,
    st: &HistoryRecordState,
    highlight_line: Option<u32>,
) -> El {
    let t = tok(cx);
    let now_u = now_ms();
    let copied = st.copied_transcript_until_ms.is_some_and(|u| u > now_u);

    // Search/grep box.
    let rid_edit = record_id.to_owned();
    let rid_change = record_id.to_owned();
    let rid_key = record_id.to_owned();
    let grep_input = input_with(
        cx,
        format!("term-hist/grep/{record_id}"),
        &st.grep_input,
        InputProps::default()
            .placeholder("Filter lines or /regex/… (Enter)")
            .a11y_label("Filter transcript lines"),
    )
    .h(30.0)
    .on_edit(move |s: &mut State| {
        &mut s
            .viewers
            .terminals
            .history_open
            .entry(rid_edit.clone())
            .or_default()
            .grep_input
    })
    .on_input_change(move |s: &mut State, _tx: &mut Tx| {
        if let Some(entry) = s.viewers.terminals.history_open.get_mut(&rid_change) {
            entry.search_query = entry.grep_input.text.clone();
        }
    })
    .on_key_preview(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
        if ev.key == Key::Enter {
            if let Some(entry) = s.viewers.terminals.history_open.get_mut(&rid_key) {
                entry.grep_applied = entry.grep_input.text.clone();
                entry.offset = None;
            }
            store::fetch_history_read(s, &rid_key);
            tx.instant();
            return true;
        }
        false
    });

    let mut toolbar = row()
        .key(format!("term-hist/transcript-bar/{record_id}"))
        .w_full()
        .items_center()
        .flex_wrap()
        .gap(8.0)
        .px(16.0)
        .py(8.0)
        .fill(t.bg_layer_1.alpha(0.45))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    // Removable command filter chip (`cmd #N`).
    if let Some(seq) = st.command_filter {
        let rid_clr_cmd = record_id.to_owned();
        toolbar = toolbar.child(
            row()
                .key(format!("term-hist/cmd-chip/{record_id}/{seq}"))
                .items_center()
                .gap(5.0)
                .px(8.0)
                .py(3.0)
                .radius(radius::FULL)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border.alpha(0.4))
                .child(
                    text(format!("cmd #{seq}"))
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_accent),
                )
                .child(
                    el().cursor(Cursor::Pointer)
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            if let Some(entry) =
                                s.viewers.terminals.history_open.get_mut(&rid_clr_cmd)
                            {
                                entry.command_filter = None;
                                entry.offset = None;
                            }
                            store::fetch_history_read(s, &rid_clr_cmd);
                            tx.instant();
                        })
                        .child(icons::x(11.0, t.fg_accent)),
                ),
        );
    }

    toolbar = toolbar.child(
        row()
            .items_center()
            .gap(6.0)
            .w(280.0)
            .min_w(160.0)
            .child(icons::search(13.0, t.fg_tertiary))
            .child(el().grow(1.0).min_w(0.0).child(grep_input)),
    );

    if !st.grep_input.text.is_empty() || !st.grep_applied.is_empty() {
        let rid_clr = record_id.to_owned();
        toolbar = toolbar.child(
            button_with(
                cx,
                vec![text("Clear")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary)],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("term-hist/grep-clear/{record_id}")),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if let Some(entry) = s.viewers.terminals.history_open.get_mut(&rid_clr) {
                    entry.grep_input.replace_text("");
                    entry.grep_input.set_caret(0);
                    entry.grep_applied.clear();
                    entry.search_query.clear();
                    entry.offset = None;
                }
                store::fetch_history_read(s, &rid_clr);
                tx.instant();
            }),
        );
    }

    // Plain / ANSI segmented switch.
    let rid_plain = record_id.to_owned();
    let rid_raw = record_id.to_owned();
    let is_plain = st.stream == ReadStream::Plain;
    let stream_toggle = row()
        .key(format!("term-hist/stream-toggle/{record_id}"))
        .items_center()
        .gap(2.0)
        .padding(2.0)
        .radius(radius::SM)
        .fill(t.bg_layer_2.alpha(0.6))
        .child(
            el().key(format!("term-hist/stream-plain/{record_id}"))
                .px(8.0)
                .py(3.0)
                .radius(6.0)
                .fill(if is_plain {
                    t.bg_layer_1
                } else {
                    Color::TRANSPARENT
                })
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    store::set_history_stream(s, &rid_plain, ReadStream::Plain);
                    tx.instant();
                })
                .child(
                    text("Plain")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(if is_plain {
                            t.fg_primary
                        } else {
                            t.fg_tertiary
                        }),
                ),
        )
        .child(
            el().key(format!("term-hist/stream-raw/{record_id}"))
                .px(8.0)
                .py(3.0)
                .radius(6.0)
                .fill(if !is_plain {
                    t.bg_layer_1
                } else {
                    Color::TRANSPARENT
                })
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    store::set_history_stream(s, &rid_raw, ReadStream::Raw);
                    tx.instant();
                })
                .child(
                    text("ANSI")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(if !is_plain {
                            t.fg_primary
                        } else {
                            t.fg_tertiary
                        }),
                ),
        );

    let copy_body = st.transcript_text.clone();
    let rid_cp = record_id.to_owned();
    let copy_btn = button_with(
        cx,
        vec![
            if copied {
                icons::check(12.0, t.status_success_fg)
            } else {
                icons::copy(12.0, t.fg_secondary)
            },
            text(if copied { "Copied" } else { "Copy" })
                .font(text_xs(weight::MEDIUM))
                .color(if copied {
                    t.status_success_fg
                } else {
                    t.fg_secondary
                }),
        ],
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("term-hist/copy-text/{record_id}"))
            .disabled(st.transcript_text.is_empty())
            .has_svg(true),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        tx.copy(copy_body.clone());
        if let Some(entry) = s.viewers.terminals.history_open.get_mut(&rid_cp) {
            entry.copied_transcript_until_ms = Some(now_ms().saturating_add(COPY_FEEDBACK_MS));
        }
        tx.wake_after_key(
            wake_keys::TERMINAL_POLL,
            Duration::from_millis(COPY_FEEDBACK_MS),
        );
        tx.instant();
    });

    toolbar = toolbar
        .child(spacer())
        .child(stream_toggle)
        .child(copy_btn);

    let mut body = col()
        .key(format!("term-hist/transcript-body/{record_id}"))
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0);

    // Optional notice from page (e.g. truncation sentinel or offline summary).
    if let Some(notice) = st
        .read_page
        .as_ref()
        .and_then(|p| p.notice.as_deref())
        .filter(|n| !n.trim().is_empty())
    {
        body = body.child(
            row()
                .w_full()
                .px(16.0)
                .py(6.0)
                .fill(t.bg_layer_2.alpha(0.45))
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(
                    text(notice)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        );
    }

    // Earlier page button (`start > 0`).
    if let Some(page) = st.read_page.as_ref()
        && page.start > 0
    {
        let prev_offset = page.start.saturating_sub(u64::from(HISTORY_PAGE_LIMIT));
        let rid_prev = record_id.to_owned();
        body = body.child(
            row()
                .w_full()
                .justify_center()
                .py(6.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(
                    button_with(
                        cx,
                        vec![text(format!(
                            "Load earlier output ({} before)",
                            format_bytes(page.start)
                        ))
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_accent)],
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("term-hist/load-earlier/{record_id}"))
                            .disabled(st.read_loading),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        if let Some(entry) = s.viewers.terminals.history_open.get_mut(&rid_prev) {
                            entry.offset = Some(prev_offset);
                        }
                        store::fetch_history_read(s, &rid_prev);
                        tx.instant();
                    }),
                ),
        );
    }

    // Main transcript surface.
    let transcript_el = if st.read_loading && st.transcript_text.is_empty() {
        col()
            .w_full()
            .grow(1.0)
            .center()
            .gap(8.0)
            .child(icons::loader_2(16.0, t.fg_tertiary))
            .child(
                text("Loading transcript…")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    } else if let Some(err) = st.read_error.as_deref() {
        col()
            .w_full()
            .grow(1.0)
            .center()
            .padding(20.0)
            .child(
                text(err)
                    .font(text_xs(weight::MEDIUM))
                    .color(t.danger),
            )
    } else if st.transcript_text.is_empty() {
        col()
            .w_full()
            .grow(1.0)
            .center()
            .padding(24.0)
            .child(
                text(if st.grep_applied.is_empty() {
                    "No output recorded."
                } else {
                    "No lines match this filter."
                })
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
            )
    } else if st.stream == ReadStream::Raw {
        // ANSI SGR mode via `rune_kit::ansi_log::AnsiLogView` (preserving all escape colors).
        let kit = theme_kit::kit(cx);
        let palette = theuth_ansi_palette(&t, &kit);
        let log = AnsiLog::parse(&st.transcript_text);
        el().key(format!("term-hist/ansi-log/{record_id}"))
            .w_full()
            .min_w(0.0)
            .grow(1.0)
            .min_h(0.0)
            .fill(t.bg_layer_1)
            .child(
                AnsiLogView::new(&log)
                    .style(text_xs_mono(weight::NORMAL))
                    .palette(palette)
                    .wrap(true)
                    .selectable(true)
                    .scroll_bar()
                    .pad_x(16.0)
                    .pad_y(12.0)
                    .label(format!("Terminal ANSI transcript ({record_id})"))
                    .build(&kit),
            )
    } else {
        // Plain mode: virtualized line-numbered rows via `El::virtual_rows`.
        let line_count = st.transcript_text.lines().count().max(1);
        let mut h = DefaultHasher::new();
        record_id.hash(&mut h);
        st.transcript_text.len().hash(&mut h);
        st.transcript_text.hash(&mut h);
        highlight_line.hash(&mut h);
        cx.system_dark().hash(&mut h);
        let v_ver = h.finish();

        let rid_k = record_id.to_owned();
        let rid_b = record_id.to_owned();
        let tok_copy = t;
        col()
            .key(format!("term-hist/plain-scroll/{record_id}"))
            .w_full()
            .min_w(0.0)
            .grow(1.0)
            .min_h(0.0)
            .fill(t.bg_layer_1)
            .scroll(ScrollSpec::vertical())
            .child(
                col()
                    .key(format!("term-hist/plain-rows/{record_id}"))
                    .w_full()
                    .min_w(0.0)
                    .py(10.0)
                    .virtual_rows::<State>(
                        line_count,
                        PLAIN_LINE_EST_HEIGHT,
                        move |_s: &State, i: usize| {
                            Cow::Owned(format!("term-hist/line/{rid_k}/{i}"))
                        },
                        move |s: &State, i: usize| {
                            let line_text = s
                                .viewers
                                .terminals
                                .history_open
                                .get(&rid_b)
                                .and_then(|st| st.transcript_text.lines().nth(i))
                                .unwrap_or("");
                            let line_no = (i + 1) as u32;
                            let is_hi = highlight_line == Some(line_no);
                            row()
                                .w_full()
                                .min_w(0.0)
                                .items_start()
                                .gap(12.0)
                                .px(14.0)
                                .py(1.0)
                                .fill(if is_hi {
                                    tok_copy.status_warning_bg
                                } else {
                                    Color::TRANSPARENT
                                })
                                .child(
                                    el().w(44.0)
                                        .justify_end()
                                        .child(
                                            text(line_no.to_string())
                                                .font(text_xs_mono(weight::NORMAL))
                                                .color(if is_hi {
                                                    tok_copy.fg_accent
                                                } else {
                                                    tok_copy.fg_tertiary.alpha(0.75)
                                                }),
                                        ),
                                )
                                .child(
                                    el().grow(1.0)
                                        .min_w(0.0)
                                        .child(
                                            text(if line_text.is_empty() { " " } else { line_text })
                                                .font(text_xs_mono(weight::NORMAL))
                                                .color(tok_copy.fg_primary)
                                                .wrap()
                                                .selectable(true),
                                        ),
                                )
                        },
                    )
                    .virtual_rows_version(v_ver)
                    .virtual_overscan(0.2, 0.2),
            )
    };

    body = body.child(transcript_el);

    // Next page button (`!eof`).
    if let Some(page) = st.read_page.as_ref()
        && !page.eof
    {
        let next_offset = page.end;
        let remaining = page.total_bytes.saturating_sub(page.end);
        let rid_next = record_id.to_owned();
        body = body.child(
            row()
                .w_full()
                .justify_center()
                .py(6.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(
                    button_with(
                        cx,
                        vec![text(format!(
                            "Load next output ({} remaining)",
                            format_bytes(remaining)
                        ))
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_accent)],
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("term-hist/load-next/{record_id}"))
                            .disabled(st.read_loading),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        if let Some(entry) = s.viewers.terminals.history_open.get_mut(&rid_next) {
                            entry.offset = Some(next_offset);
                        }
                        store::fetch_history_read(s, &rid_next);
                        tx.instant();
                    }),
                ),
        );
    }

    let _ = s;
    col()
        .key(format!("term-hist/transcript-tab/{record_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(toolbar)
        .child(body)
}

/// Tab 2: Commands (`TerminalCommand` timeline with exit codes, durations, output previews,
/// and `View output` jump-to-command-span).
fn render_commands_tab(
    cx: &mut Cx<State>,
    record_id: &str,
    st: &HistoryRecordState,
    highlight_cmd: Option<u32>,
    now: i64,
) -> El {
    let t = tok(cx);

    if st.commands_loading && st.commands.is_empty() {
        return col()
            .w_full()
            .h_full()
            .center()
            .gap(8.0)
            .child(icons::loader_2(16.0, t.fg_tertiary))
            .child(
                text("Loading commands…")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    }

    if let Some(err) = st.commands_error.as_deref() {
        return col()
            .w_full()
            .h_full()
            .center()
            .padding(24.0)
            .child(text(err).font(text_xs(weight::MEDIUM)).color(t.danger));
    }

    if st.commands.is_empty() {
        let rid_tl = record_id.to_owned();
        return col()
            .key(format!("term-hist/commands-empty/{record_id}"))
            .w_full()
            .h_full()
            .center()
            .gap(10.0)
            .padding(24.0)
            .child(icons::list_tree(22.0, t.fg_tertiary))
            .child(
                text("No segmented commands recorded")
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                text("OSC 133 shell integration marks were not emitted for this terminal. You can still inspect every keystroke and mark in the Events timeline.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .max_w(440.0),
            )
            .child(
                button_with(
                    cx,
                    vec![text("View events timeline")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_primary)],
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                        .key(format!("term-hist/goto-timeline/{record_id}")),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    let entry = s
                        .viewers
                        .terminals
                        .history_open
                        .entry(rid_tl.clone())
                        .or_default();
                    entry.active_tab = HistoryTab::Timeline;
                    entry.applied_hash = Some("Timeline".to_owned());
                    tx.instant();
                }),
            );
    }

    let mut list = col()
        .key(format!("term-hist/commands-list/{record_id}"))
        .w_full()
        .max_w(860.0)
        .gap(10.0)
        .padding(16.0);

    for cmd in &st.commands {
        let selected = st.selected_command_seq == Some(cmd.seq)
            || highlight_cmd == Some(cmd.seq);
        list = list.child(render_command_card(cx, record_id, cmd, selected, now));
    }

    col()
        .key(format!("term-hist/commands-scroll/{record_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec::vertical())
        .items_center()
        .child(list)
}

fn render_command_card(
    cx: &mut Cx<State>,
    record_id: &str,
    cmd: &TerminalCommand,
    selected: bool,
    now: i64,
) -> El {
    let t = tok(cx);
    let cmd_text = cmd
        .command_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("(unnamed command)");
    let dur = format_duration(cmd.started_ms, cmd.ended_ms, now);

    let (exit_label, exit_bg, exit_fg) = match cmd.exit_code {
        Some(0) => ("exit 0".to_owned(), t.status_success_bg, t.status_success_fg),
        Some(code) => (format!("exit {code}"), t.danger_bg, t.danger),
        None => {
            if cmd.ended_ms.is_none() {
                ("running".to_owned(), t.project_lapis.alpha(0.18), t.project_lapis)
            } else {
                ("interrupted".to_owned(), t.bg_layer_2, t.fg_tertiary)
            }
        }
    };

    let rid_view = record_id.to_owned();
    let seq = cmd.seq;
    let view_out_btn = button_with(
        cx,
        vec![
            icons::terminal(11.0, t.fg_accent),
            text("View output")
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_accent),
        ],
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("term-hist/cmd-out/{record_id}/{seq}"))
            .has_svg(true),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        {
            let entry = s
                .viewers
                .terminals
                .history_open
                .entry(rid_view.clone())
                .or_default();
            entry.selected_command_seq = Some(seq);
            entry.command_filter = Some(seq);
            entry.offset = None;
            entry.active_tab = HistoryTab::Transcript;
            entry.applied_hash = Some("Transcript".to_owned());
        }
        store::fetch_history_read(s, &rid_view);
        tx.instant();
    });

    let mut card = col()
        .key(format!("term-hist/cmd-card/{record_id}/{}", cmd.id))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .padding(12.0)
        .radius(radius::MD)
        .fill(if selected {
            t.status_warning_bg.alpha(0.65)
        } else {
            t.bg_layer_1
        })
        .border(
            1.0,
            if selected {
                t.fg_accent.alpha(0.65)
            } else {
                t.border_subtle
            },
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .child(
                    el().px(6.0)
                        .py(1.0)
                        .radius(radius::SM)
                        .fill(t.bg_layer_2)
                        .child(
                            text(format!("#{}", cmd.seq))
                                .font(text_xs_mono(weight::SEMIBOLD))
                                .color(t.fg_secondary),
                        ),
                )
                .child(
                    el().grow(1.0)
                        .min_w(0.0)
                        .child(
                            text(cmd_text)
                                .font(text_xs_mono(weight::MEDIUM))
                                .color(t.fg_primary)
                                .max_lines(2),
                        ),
                )
                .child(
                    el().px(7.0)
                        .py(1.0)
                        .radius(radius::FULL)
                        .fill(exit_bg)
                        .child(
                            text(exit_label)
                                .font(text_px(10.5, 14.0, weight::MEDIUM))
                                .color(exit_fg),
                        ),
                )
                .child(
                    text(dur)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(view_out_btn),
        );

    if let Some(cwd) = cmd.cwd.as_deref().filter(|c| !c.trim().is_empty()) {
        card = card.child(
            row()
                .items_center()
                .gap(5.0)
                .child(icons::folder(11.0, t.fg_tertiary))
                .child(
                    text(cwd)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .max_lines(1),
                ),
        );
    }

    let preview = cmd.output_preview.trim();
    if !preview.is_empty() {
        card = card.child(
            el().w_full()
                .min_w(0.0)
                .px(10.0)
                .py(8.0)
                .radius(radius::SM)
                .fill(t.bg_page.alpha(0.75))
                .border(1.0, t.border_subtle)
                .child(
                    text(preview)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .max_lines(6),
                ),
        );
    }

    card
}

/// Tab 3: Events / Timeline (`TerminalEvent` chronological audit log).
fn render_events_tab(cx: &Cx<State>, record_id: &str, st: &HistoryRecordState) -> El {
    let t = tok(cx);

    if st.events_loading && st.events.is_empty() {
        return col()
            .w_full()
            .h_full()
            .center()
            .gap(8.0)
            .child(icons::loader_2(16.0, t.fg_tertiary))
            .child(
                text("Loading events…")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    }

    if let Some(err) = st.events_error.as_deref() {
        return col()
            .w_full()
            .h_full()
            .center()
            .padding(24.0)
            .child(text(err).font(text_xs(weight::MEDIUM)).color(t.danger));
    }

    if st.events.is_empty() {
        return col()
            .key(format!("term-hist/events-empty/{record_id}"))
            .w_full()
            .h_full()
            .center()
            .gap(8.0)
            .padding(24.0)
            .child(icons::history(20.0, t.fg_tertiary))
            .child(
                text("No timeline events recorded for this terminal.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    }

    let mut list = col()
        .key(format!("term-hist/events-list/{record_id}"))
        .w_full()
        .max_w(860.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .clip_soft(0.0);

    for (idx, ev) in st.events.iter().enumerate() {
        list = list.child(render_event_row(cx, record_id, idx, ev));
    }

    col()
        .key(format!("term-hist/events-scroll/{record_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec::vertical())
        .items_center()
        .padding(16.0)
        .child(list)
}

fn render_event_row(
    cx: &Cx<State>,
    record_id: &str,
    idx: usize,
    ev: &TerminalEvent,
) -> El {
    let t = tok(cx);

    let (at_ms, raw_offset, detail) = match ev {
        TerminalEvent::Input {
            actor,
            at_ms,
            keys,
            raw_offset,
            suppressed_echo_off,
            text: input_text,
        } => {
            let actor_badge = match actor {
                Actor::Owner => row()
                    .items_center()
                    .gap(4.0)
                    .px(6.0)
                    .py(1.0)
                    .radius(radius::FULL)
                    .fill(t.bg_layer_2)
                    .child(icons::user(11.0, t.fg_secondary))
                    .child(
                        text("Owner")
                            .font(text_px(10.5, 14.0, weight::MEDIUM))
                            .color(t.fg_secondary),
                    ),
                Actor::Session { id, .. } => {
                    let short: String = id.chars().take(8).collect();
                    row()
                        .items_center()
                        .gap(4.0)
                        .px(6.0)
                        .py(1.0)
                        .radius(radius::FULL)
                        .fill(t.project_lapis.alpha(0.18))
                        .child(icons::bot(11.0, t.project_lapis))
                        .child(
                            text(format!("Agent {short}"))
                                .font(text_px(10.5, 14.0, weight::MEDIUM))
                                .color(t.project_lapis),
                        )
                }
            };

            let mut content = row().items_center().flex_wrap().gap(6.0).child(actor_badge);
            if *suppressed_echo_off {
                content = content.child(
                    row()
                        .items_center()
                        .gap(4.0)
                        .px(7.0)
                        .py(2.0)
                        .radius(radius::SM)
                        .fill(t.bg_layer_2.alpha(0.8))
                        .child(icons::lock(11.0, t.fg_tertiary))
                        .child(
                            text("echo off (hidden input)")
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_tertiary),
                        ),
                );
            } else {
                if let Some(txt) = input_text.as_deref().filter(|s| !s.is_empty()) {
                    content = content.child(
                        text(txt)
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_primary)
                            .max_lines(2),
                    );
                }
                if let Some(klist) = keys.as_ref() {
                    for k in klist {
                        content = content.child(
                            el().px(5.0)
                                .py(1.0)
                                .radius(4.0)
                                .fill(t.bg_layer_2)
                                .border(1.0, t.border_default)
                                .child(
                                    text(format_key(k))
                                        .font(text_px(10.5, 14.0, weight::MEDIUM))
                                        .color(t.fg_secondary),
                                ),
                        );
                    }
                }
            }
            (*at_ms, *raw_offset, content)
        }
        TerminalEvent::Cwd {
            at_ms,
            cwd,
            raw_offset,
        } => {
            let content = row()
                .items_center()
                .gap(6.0)
                .child(icons::folder(12.0, t.fg_tertiary))
                .child(
                    text(format!("cd {cwd}"))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .max_lines(1),
                );
            (*at_ms, *raw_offset, content)
        }
        TerminalEvent::Resize {
            at_ms,
            cols,
            raw_offset,
            rows,
        } => {
            let content = text(format!("resize {cols}×{rows}"))
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary);
            (*at_ms, *raw_offset, content)
        }
        TerminalEvent::Mark {
            at_ms,
            exit_code,
            kind,
            raw_offset,
        } => {
            let label = match kind {
                OscMarkKind::Ready => "OSC 133 · Prompt ready".to_owned(),
                OscMarkKind::PromptEnd => "OSC 133 · Prompt end".to_owned(),
                OscMarkKind::Start => "OSC 133 · Command start".to_owned(),
                OscMarkKind::End => match exit_code {
                    Some(code) => format!("OSC 133 · Command end (exit {code})"),
                    None => "OSC 133 · Command end".to_owned(),
                },
            };
            let content = text(label)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary);
            (*at_ms, *raw_offset, content)
        }
        TerminalEvent::Exit {
            at_ms,
            exit,
            raw_offset,
        } => {
            let is_ok = exit == "exited 0";
            let content = row()
                .items_center()
                .gap(6.0)
                .child(icons::power(12.0, if is_ok { t.status_success_fg } else { t.danger }))
                .child(
                    el().px(7.0)
                        .py(1.0)
                        .radius(radius::FULL)
                        .fill(if is_ok {
                            t.status_success_bg
                        } else {
                            t.danger_bg
                        })
                        .child(
                            text(exit.clone())
                                .font(text_px(10.5, 14.0, weight::MEDIUM))
                                .color(if is_ok {
                                    t.status_success_fg
                                } else {
                                    t.danger
                                }),
                        ),
                );
            (*at_ms, *raw_offset, content)
        }
    };

    row()
        .key(format!("term-hist/event/{record_id}/{idx}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(10.0)
        .px(14.0)
        .py(8.0)
        .border_sides(
            [if idx > 0 { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
            t.border_subtle,
        )
        .child(
            text(format_clock(at_ms))
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(el().grow(1.0).min_w(0.0).child(detail))
        .child(
            text(format!("@{}", format_bytes(raw_offset)))
                .font(text_px(10.5, 14.0, weight::NORMAL))
                .color(t.fg_tertiary.alpha(0.75)),
        )
}

/// Export transcript text to `~/Downloads/terminal-<id>.txt` off the UI thread.
fn export_transcript(s: &mut State, record_id: &str, text_body: &str, tx: &mut Tx) {
    if rune::is_headless() {
        tx.copy(text_body.to_owned());
        store::notify(s, NoticeKind::Done, "Copied transcript to clipboard");
        return;
    }
    let clean_id: String = record_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let filename = format!("terminal-{clean_id}.txt");
    let path = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join("Downloads").join(&filename))
        .unwrap_or_else(|| PathBuf::from(&filename));
    let display_path = path.display().to_string();
    let bytes = text_body.as_bytes().to_vec();

    write_file_then(path, bytes, move |s, res, _tx| match res {
        Ok(()) => {
            store::notify(s, NoticeKind::Done, format!("Exported to {display_path}"));
        }
        Err(err) => {
            store::notify(
                s,
                NoticeKind::Error,
                format!("Failed to export transcript: {err}"),
            );
        }
    });
    tx.instant();
}
