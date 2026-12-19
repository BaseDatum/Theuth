//! Port of `crates/desktop/ui/src/components/tiles/kinds/terminals.tsx` and
//! `crates/desktop/ui/src/components/chat/PoppedTerminalStub.tsx`:
//! renders a live PTY terminal (`view_pty_tile`), node shell terminal (`view_node_terminal`),
//! terminal history viewer (`view_history`), or terminals directory (`view_list`) inside a
//! [`TileFrame`], with terminal picker dropdown, Stop action (`CancelJob` / `TerminalCancel`),
//! and pop-out stub when the terminal is hosted in a secondary window.

use rune::{Align, Cx, El, Tx, col, el, row, text};
use serde_json::{Value, json};

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::panes::lib_popout;
use crate::panes::lib_tiles;
use crate::panes::tiles::host;
use crate::panes::tiles::open::normalize_view_path;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, TileFrameOptions};
use crate::panes::{PopoutTarget, TileRecord};
use crate::theme::{radius, text_sm, text_xs, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownMenuProps,
    button, button_with, dropdown_menu_radio_item, dropdown_menu_with, tooltip,
};
use crate::wire::methods::{CancelJob, TerminalCancel};
use crate::wire::types::TerminalInfo;

/// Resolved terminal surface mode for a `TileKind::Terminals` record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalTarget {
    /// Historical terminal transcript/commands/timeline (`/terminals/:id`).
    History {
        record_id: String,
        hash: Option<String>,
    },
    /// Unified live node shell terminal (`/terminal/:engine/:shell` or `JobTerminal` with
    /// `engine` / `ownerTerminal`).
    Node {
        engine: String,
        shell: String,
        session: Option<String>,
        label: Option<String>,
        owner_terminal: bool,
    },
    /// Session-scoped live PTY terminal (`TerminalsProps` / `JobTerminalProps` without engine).
    LivePty {
        pty_id: String,
        session: Option<String>,
        label: Option<String>,
    },
    /// Live + history terminals directory (`/terminals`).
    List,
}

fn non_empty_str<'a>(props: &'a Value, key: &str) -> Option<&'a str> {
    props
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn split_hash(raw: &str) -> (&str, Option<String>) {
    match raw.split_once('#') {
        Some((path, frag)) if !frag.trim().is_empty() => (path, Some(frag.trim().to_owned())),
        Some((path, _)) => (path, None),
        None => (raw, None),
    }
}

/// Resolve the [`TerminalTarget`] from a [`TileRecord`]'s props and key.
pub fn resolve_target(tile: &TileRecord) -> TerminalTarget {
    resolve_target_from_props(&tile.props, &tile.key)
}

/// Resolve the [`TerminalTarget`] from raw props + optional tile key.
pub fn resolve_target_from_props(props: &Value, key: &str) -> TerminalTarget {
    let mode = non_empty_str(props, "mode");
    let explicit_session = non_empty_str(props, "session").map(str::to_owned);
    let explicit_label = non_empty_str(props, "label")
        .or_else(|| non_empty_str(props, "name"))
        .map(str::to_owned);
    let explicit_hash = non_empty_str(props, "hash").map(str::to_owned);

    // 1. Explicit list mode.
    if mode == Some("list") {
        return TerminalTarget::List;
    }

    // 2. Path-based routing (`/terminals`, `/terminals/:id#hash`, `/terminal/:engine/:shell`).
    if let Some(raw_path) = non_empty_str(props, "path") {
        let (path_only, path_hash) = split_hash(raw_path);
        let norm = normalize_view_path(path_only);
        let clean = norm.split('?').next().unwrap_or(&norm);
        if clean == "/terminals" {
            return TerminalTarget::List;
        }
        if let Some(rest) = clean.strip_prefix("/terminals/") {
            let rec_id = rest.split('/').next().unwrap_or("").trim();
            if !rec_id.is_empty() {
                return TerminalTarget::History {
                    record_id: lib_tiles::decode_uri_component(rec_id),
                    hash: explicit_hash.or(path_hash),
                };
            }
        }
        if let Some(rest) = clean.strip_prefix("/terminal/") {
            let mut parts = rest.split('/').filter(|p| !p.is_empty());
            if let (Some(eng), Some(shell)) = (parts.next(), parts.next()) {
                return TerminalTarget::Node {
                    engine: lib_tiles::decode_uri_component(eng),
                    shell: lib_tiles::decode_uri_component(shell),
                    session: explicit_session,
                    label: explicit_label,
                    owner_terminal: props
                        .get("ownerTerminal")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                };
            }
        }
    }

    // 3. Explicit history record props.
    if let Some(record_id) = non_empty_str(props, "recordId")
        .or_else(|| non_empty_str(props, "record_id"))
        .or_else(|| non_empty_str(props, "historyId"))
        .or_else(|| non_empty_str(props, "history_id"))
    {
        return TerminalTarget::History {
            record_id: record_id.to_owned(),
            hash: explicit_hash,
        };
    }

    // 4. Nested React `TerminalsProps.job = { session, job }`.
    let job_obj_ref = props.get("job").and_then(Value::as_object).and_then(|obj| {
        let j = obj
            .get("job")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let s = obj
            .get("session")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Some((j.to_owned(), s))
    });

    let engine_prop = non_empty_str(props, "engine").map(str::to_owned);
    let owner_terminal = props
        .get("ownerTerminal")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let shell_or_job = non_empty_str(props, "shell")
        .or_else(|| non_empty_str(props, "ptyId"))
        .or_else(|| non_empty_str(props, "pty_id"))
        .or_else(|| non_empty_str(props, "jobId"))
        .or_else(|| non_empty_str(props, "job_id"))
        .or_else(|| non_empty_str(props, "job"))
        .or_else(|| non_empty_str(props, "id"))
        .map(str::to_owned)
        .or_else(|| job_obj_ref.as_ref().map(|(j, _)| j.clone()))
        .or_else(|| {
            let trimmed = key.trim();
            if trimmed.is_empty() || trimmed == "list" || trimmed == "/terminals" {
                None
            } else if let Some(rest) = trimmed.strip_prefix("/terminals/") {
                let seg = rest.split('/').next().unwrap_or("").trim();
                if seg.is_empty() {
                    None
                } else {
                    Some(seg.to_owned())
                }
            } else {
                Some(trimmed.to_owned())
            }
        });

    if mode == Some("history")
        && let Some(rec_id) = shell_or_job
    {
        return TerminalTarget::History {
            record_id: rec_id,
            hash: explicit_hash,
        };
    }

    // 5. Unified node shell terminal when `engine` or `ownerTerminal` is specified.
    if (engine_prop.is_some() || owner_terminal)
        && let Some(shell) = shell_or_job
    {
        return TerminalTarget::Node {
            engine: engine_prop.unwrap_or_else(|| "local".to_owned()),
            shell,
            session: explicit_session.or_else(|| job_obj_ref.and_then(|(_, s)| s)),
            label: explicit_label,
            owner_terminal,
        };
    }

    // 6. Live session PTY terminal when an explicit pty/job id is present.
    if let Some(pty_id) = shell_or_job {
        return TerminalTarget::LivePty {
            pty_id,
            session: explicit_session.or_else(|| job_obj_ref.and_then(|(_, s)| s)),
            label: explicit_label,
        };
    }

    // 7. Default to the terminals directory list.
    TerminalTarget::List
}

fn find_live_terminal<'a>(
    s: &'a State,
    id: &str,
    engine: Option<&str>,
) -> Option<&'a TerminalInfo> {
    if let Some(eng) = engine
        && !eng.is_empty()
        && eng != "local"
        && let Some(exact) = s
            .viewers
            .terminals
            .live_terminals
            .iter()
            .find(|t| t.id == id && t.engine == eng)
    {
        return Some(exact);
    }
    s.viewers
        .terminals
        .live_terminals
        .iter()
        .find(|t| t.id == id)
}

fn live_terminal_label(info: &TerminalInfo) -> String {
    let base = info
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(info.id.as_str());
    if info.engine.trim().is_empty() {
        base.to_owned()
    } else {
        format!("{base} · {}", info.engine.trim())
    }
}

/// Resolve the display title for a `TileKind::Terminals` record.
pub fn resolved_title(s: &State, tile: &TileRecord) -> String {
    if let Some(override_title) = s
        .library
        .view_tile_titles
        .get(&tile.id)
        .map(String::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        return override_title.to_owned();
    }

    let prop_title = non_empty_str(&tile.props, "title");
    let tile_title = {
        let t = tile.title.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("terminals") || t.eq_ignore_ascii_case("terminal")
        {
            None
        } else {
            Some(t)
        }
    };

    match resolve_target(tile) {
        TerminalTarget::History { record_id, .. } => {
            if let Some(rec) = s
                .viewers
                .terminals
                .history_open
                .get(&record_id)
                .and_then(|st| st.record.as_ref())
                .or_else(|| {
                    s.viewers
                        .terminals
                        .history_records
                        .iter()
                        .find(|r| r.id == record_id)
                })
            {
                if let Some(name) = rec
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                {
                    return name.to_owned();
                }
                let cmd = rec.command.trim();
                if !cmd.is_empty() {
                    return cmd.to_owned();
                }
            }
            prop_title
                .or(tile_title)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Terminal · {record_id}"))
        }
        TerminalTarget::Node {
            engine,
            shell,
            label,
            ..
        } => {
            if let Some(lbl) = label.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
                return lbl.to_owned();
            }
            if let Some(info) = find_live_terminal(s, &shell, Some(&engine))
                && let Some(name) = info
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
            {
                return name.to_owned();
            }
            prop_title
                .or(tile_title)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Terminal · {shell}"))
        }
        TerminalTarget::LivePty { pty_id, label, .. } => {
            if let Some(lbl) = label.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
                return lbl.to_owned();
            }
            if let Some(info) = find_live_terminal(s, &pty_id, None)
                && let Some(name) = info
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
            {
                return name.to_owned();
            }
            prop_title
                .or(tile_title)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Terminal · {pty_id}"))
        }
        TerminalTarget::List => prop_title
            .or(tile_title)
            .map(str::to_owned)
            .unwrap_or_else(|| "Terminals".to_owned()),
    }
}

/// Dedupe key for a `TileKind::Terminals` open request.
pub fn dedupe_key(props: &Value) -> Option<String> {
    match resolve_target_from_props(props, "") {
        TerminalTarget::History { record_id, .. } => Some(format!("history:{record_id}")),
        TerminalTarget::Node { engine, shell, .. } => Some(format!("node:{engine}:{shell}")),
        TerminalTarget::LivePty { pty_id, .. } => Some(format!("pty:{pty_id}")),
        TerminalTarget::List => Some("list".to_owned()),
    }
}

/// Popout URL path for a `TileKind::Terminals` record.
pub fn popout_url(tile: &TileRecord) -> String {
    match resolve_target(tile) {
        TerminalTarget::History { record_id, hash } => {
            let enc = lib_tiles::encode_uri_component(&record_id);
            match hash {
                Some(h) if !h.is_empty() => format!("/terminals/{enc}#{h}"),
                _ => format!("/terminals/{enc}"),
            }
        }
        TerminalTarget::Node { engine, shell, .. } => {
            let eng = if engine.trim().is_empty() {
                "local"
            } else {
                engine.trim()
            };
            format!(
                "/terminal/{}/{}",
                lib_tiles::encode_uri_component(eng),
                lib_tiles::encode_uri_component(&shell),
            )
        }
        TerminalTarget::LivePty { pty_id, .. } => {
            format!("/terminal/local/{}", lib_tiles::encode_uri_component(&pty_id))
        }
        TerminalTarget::List => "/terminals".to_owned(),
    }
}

fn is_pinned_job_terminal(tile: &TileRecord) -> bool {
    tile.props
        .get("ownerTerminal")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || tile
            .props
            .get("endsOnClose")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        || non_empty_str(&tile.props, "engine").is_some()
}

fn build_terminal_switcher(
    s: &State,
    cx: &mut Cx<State>,
    tile: &TileRecord,
    target: &TerminalTarget,
) -> El {
    let t = tok(cx);
    let menu_key = format!("tile/{}/terminal-select", tile.id);
    let open = s.ui.is_open(&menu_key);

    let current_id = match target {
        TerminalTarget::Node { shell, .. } => Some(shell.as_str()),
        TerminalTarget::LivePty { pty_id, .. } => Some(pty_id.as_str()),
        TerminalTarget::List | TerminalTarget::History { .. } => None,
    };
    let current_engine = match target {
        TerminalTarget::Node { engine, .. } => Some(engine.as_str()),
        _ => None,
    };

    let trigger_label = match target {
        TerminalTarget::List => "All terminals".to_owned(),
        TerminalTarget::Node {
            engine,
            shell,
            label,
            ..
        } => {
            if let Some(lbl) = label.as_deref().filter(|l| !l.trim().is_empty()) {
                lbl.trim().to_owned()
            } else if let Some(info) = find_live_terminal(s, shell, Some(engine)) {
                live_terminal_label(info)
            } else {
                shell.clone()
            }
        }
        TerminalTarget::LivePty { pty_id, label, .. } => {
            if let Some(lbl) = label.as_deref().filter(|l| !l.trim().is_empty()) {
                lbl.trim().to_owned()
            } else if let Some(info) = find_live_terminal(s, pty_id, None) {
                live_terminal_label(info)
            } else {
                pty_id.clone()
            }
        }
        TerminalTarget::History { record_id, .. } => format!("History · {record_id}"),
    };

    let trigger_row = row()
        .items_center()
        .gap(6.0)
        .max_w(180.0)
        .child(
            text(trigger_label)
                .font(text_xs(weight::MEDIUM))
                .color(t.foreground)
                .truncate()
                .min_w(0.0)
                .grow(1.0),
        )
        .child(icons::chevron_down(12.0, t.fg_secondary));

    let trigger = button_with(
        cx,
        ButtonContent::El(trigger_row),
        ButtonProps::default()
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Xs)
            .key(format!("{menu_key}/trigger"))
            .a11y_label("Switch terminal"),
    );

    let mut entries: Vec<DropdownEntry> = Vec::new();

    // "All terminals" item returns the tile to list mode.
    let list_tid = tile.id.clone();
    entries.push(DropdownEntry::Item(dropdown_menu_radio_item(
        cx,
        &menu_key,
        "all-terminals",
        "All terminals",
        matches!(target, TerminalTarget::List),
        false,
        move |s: &mut State, _tx: &mut Tx| {
            lib_tiles::set_tile_props(s, &list_tid, json!({ "mode": "list" }));
            lib_tiles::set_tile_title(s, &list_tid, "Terminals".to_owned());
            crate::viewers::terminals::ensure_list_loaded(s);
        },
    )));

    if !s.viewers.terminals.live_terminals.is_empty() {
        entries.push(DropdownEntry::Separator);
    }

    let host_sess = host::host_session_of(s, tile).unwrap_or_default().to_owned();
    for info in &s.viewers.terminals.live_terminals {
        let is_selected = current_id == Some(info.id.as_str())
            && match current_engine {
                Some(eng) if !eng.is_empty() && eng != "local" && !info.engine.is_empty() => {
                    eng == info.engine
                }
                _ => true,
            };

        let mut item_label = live_terminal_label(info);
        if info.state != "running" && !info.state.trim().is_empty() {
            item_label.push_str(&format!(" ({})", info.state.trim()));
        }

        let pick_tid = tile.id.clone();
        let pick_id = info.id.clone();
        let pick_engine = info.engine.clone();
        let pick_name = info
            .name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| info.id.clone());
        let pick_sess = host_sess.clone();
        let item_key = format!("term/{}/{}", info.engine, info.id);

        entries.push(DropdownEntry::Item(dropdown_menu_radio_item(
            cx,
            &menu_key,
            item_key,
            item_label,
            is_selected,
            false,
            move |s: &mut State, tx: &mut Tx| {
                let next_props = if !pick_engine.trim().is_empty() {
                    json!({
                        "engine": pick_engine,
                        "shell": pick_id,
                        "session": pick_sess,
                        "label": pick_name,
                    })
                } else {
                    json!({
                        "ptyId": pick_id,
                        "job": {
                            "session": pick_sess,
                            "job": pick_id,
                        },
                        "label": pick_name,
                    })
                };
                lib_tiles::set_tile_props(s, &pick_tid, next_props);
                lib_tiles::set_tile_title(s, &pick_tid, pick_name.clone());
                if !pick_engine.trim().is_empty() {
                    crate::viewers::terminals::ensure_node_terminal(
                        s,
                        &pick_engine,
                        &pick_id,
                        tx,
                    );
                }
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
            .align(Align::End)
            .min_width(200.0)
            .a11y_label("Live terminals"),
    )
}

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let t = tok(cx);
    let target = resolve_target(tile);
    let title = resolved_title(s, tile);
    let host_session = host::host_session_of(s, tile).unwrap_or_default().to_owned();

    // Subtitle metadata for node/job terminals (matching React `meta={engine ? `${label} · ${engine}` : label}`).
    let subtitle = match &target {
        TerminalTarget::Node { engine, label, .. } => {
            let eng = engine.trim();
            match (label.as_deref().map(str::trim).filter(|l| !l.is_empty()), eng) {
                (Some(lbl), e) if !e.is_empty() && lbl != title => Some(format!("{lbl} · {e}")),
                (_, e) if !e.is_empty() => Some(e.to_owned()),
                (Some(lbl), _) if lbl != title => Some(lbl.to_owned()),
                _ => None,
            }
        }
        TerminalTarget::LivePty { pty_id, label, .. } => {
            if label.as_deref().is_some_and(|l| !l.trim().is_empty()) && pty_id != &title {
                Some(pty_id.clone())
            } else {
                None
            }
        }
        TerminalTarget::History { .. } | TerminalTarget::List => None,
    };

    // If this terminal tile is currently popped out into a secondary window, show the stub
    // matching `PoppedTerminalStub.tsx` inside the main-window pane plus a header Focus action.
    let pop_key = lib_popout::popout_label(&PopoutTarget::Tile(tile.id.clone()));
    if ctx.tiled && s.panes.popouts.contains_key(&pop_key) {
        let focus_win_key = pop_key.clone();
        let focus_btn = button_with(
            cx,
            ButtonContent::IconText {
                icon: icons::external_link(12.0, t.fg_secondary),
                text: "Focus window".to_owned(),
            },
            ButtonProps::default()
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Xs)
                .key(format!("tile/{}/header-focus-window", tile.id))
                .a11y_label("Bring popped terminal window to front"),
        )
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            tx.focus_window(focus_win_key.clone());
        });

        let body = popped_terminal_stub(cx, &tile.id, &title, pop_key);
        return tile_frame::view_with_options(
            s,
            cx,
            tile,
            ctx.is_first_panel,
            ctx.tiled,
            vec![focus_btn],
            body,
            TileFrameOptions {
                title_override: Some(title),
                subtitle_override: subtitle,
                on_back: None,
                hide_popout: false,
            },
        );
    }

    // Build header controls (TerminalSelect dropdown + Stop button matching `terminals.tsx`).
    let mut actions: Vec<El> = Vec::new();
    let pinned_job = is_pinned_job_terminal(tile);

    if !matches!(target, TerminalTarget::History { .. })
        && !pinned_job
        && !s.viewers.terminals.live_terminals.is_empty()
    {
        actions.push(build_terminal_switcher(s, cx, tile, &target));
    }

    match &target {
        TerminalTarget::Node {
            engine,
            shell,
            session,
            owner_terminal,
            ..
        } => {
            let stop_sess = session
                .clone()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| host_session.clone());
            let stop_shell = shell.clone();
            let stop_engine = {
                let e = engine.trim();
                if e.is_empty() || e == "local" {
                    None
                } else {
                    Some(e.to_owned())
                }
            };
            let close_on_stop = *owner_terminal
                || tile
                    .props
                    .get("endsOnClose")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                || pinned_job;
            let stop_tid = tile.id.clone();

            let stop_btn = button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::square(12.0, t.fg_secondary),
                    text: "Stop".to_owned(),
                },
                ButtonProps::default()
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .key(format!("tile/{}/stop-terminal", tile.id))
                    .a11y_label("Close terminal"),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let tid = stop_tid.clone();
                s.rpc.call::<TerminalCancel>(
                    (stop_sess.clone(), stop_shell.clone(), stop_engine.clone()),
                    move |s, _res, _tx| {
                        if close_on_stop {
                            lib_tiles::close_tile(s, &tid);
                        }
                    },
                );
            });
            let tip = if close_on_stop {
                "Stop and close this terminal"
            } else {
                "Close terminal process"
            };
            actions.push(tooltip(stop_btn, tip));
        }
        TerminalTarget::LivePty {
            pty_id, session, ..
        } => {
            let stop_sess = session
                .clone()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| host_session.clone());
            let stop_pty = pty_id.clone();
            let close_on_stop = tile
                .props
                .get("endsOnClose")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let stop_tid = tile.id.clone();

            let stop_btn = button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::square(12.0, t.fg_secondary),
                    text: "Stop".to_owned(),
                },
                ButtonProps::default()
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .key(format!("tile/{}/stop-pty", tile.id))
                    .a11y_label("Close terminal"),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let tid = stop_tid.clone();
                s.rpc.call::<CancelJob>(
                    (stop_sess.clone(), stop_pty.clone()),
                    move |s, _res, _tx| {
                        if close_on_stop {
                            lib_tiles::close_tile(s, &tid);
                        }
                    },
                );
            });
            let tip = if close_on_stop {
                "Stop and close this terminal"
            } else {
                "Close terminal process"
            };
            actions.push(tooltip(stop_btn, tip));
        }
        TerminalTarget::History { .. } | TerminalTarget::List => {}
    }

    let view_host = ViewHost::Tile {
        tile_id: tile.id.clone(),
        host_session,
        is_first_panel: ctx.is_first_panel,
        tiled: ctx.tiled,
    };

    let viewer_body = match &target {
        TerminalTarget::History { record_id, hash } => {
            crate::viewers::terminals::view_history(s, cx, record_id, hash.as_deref(), &view_host)
        }
        TerminalTarget::Node { engine, shell, .. } => {
            crate::viewers::terminals::view_node_terminal(s, cx, engine, shell, &view_host)
        }
        TerminalTarget::LivePty { pty_id, .. } => {
            crate::viewers::terminals::view_pty_tile(s, cx, pty_id, &view_host)
        }
        TerminalTarget::List => crate::viewers::terminals::view_list(s, cx, &view_host),
    };

    let body = col()
        .key(format!("tile/{}/terminals-body", tile.id))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(viewer_body);

    tile_frame::view_with_options(
        s,
        cx,
        tile,
        ctx.is_first_panel,
        ctx.tiled,
        actions,
        body,
        TileFrameOptions {
            title_override: Some(title),
            subtitle_override: subtitle,
            on_back: None,
            hide_popout: false,
        },
    )
}

/// Port of `PoppedTerminalStub.tsx`: centered stub shown when a terminal is hosted in another
/// window, offering a button to bring that window to the front.
pub fn popped_terminal_stub(
    cx: &mut Cx<State>,
    tile_id: &str,
    title: &str,
    window_key: String,
) -> El {
    let t = tok(cx);
    col()
        .key(format!("tile/{tile_id}/popped-terminal-stub"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .padding(24.0)
        .gap(12.0)
        .child(
            el().size(40.0, 40.0)
                .radius(radius::LG)
                .fill(t.muted)
                .center()
                .child(icons::terminal(20.0, t.fg_secondary)),
        )
        .child(
            text(format!("{title} is open in another window"))
                .font(text_sm(weight::MEDIUM))
                .color(t.foreground),
        )
        .child(
            text("Only one window can attach to an interactive terminal at a time.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(
            button(cx, "Bring to front", ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("tile/{tile_id}/focus-popped-terminal"))
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    tx.focus_window(window_key.clone());
                }),
        )
}
